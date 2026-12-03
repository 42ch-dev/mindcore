//! The `route_recall` operation: the frame's deterministic substrate, then one
//! router call over the authorized soft candidates.
//!
//! The substrate is [`crate::frame::assemble_session`] step for step — admission,
//! one snapshot, suppression, hard-rule loading with its halt, ranking, anchor
//! checks, packing and the release re-verification — so the pack's hard part is
//! the frame's. Hard rules are fixed and non-selectable: the envelope is built
//! from `M2` alone, and a halt answers the halted frame with no router call.
//!
//! A dropped route is never silent: the pack is the un-routed authorized pack and
//! [`RoutedPack::route_degrade`] names exactly one cause.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    decision_schema, validate_recall_decision, DecisionRefusal, EphemeralShortIdCodec, Epistemic,
    RecallEnvelopeRequest, RecallGroup, RecallRecord, RouteGroupKind, Selection, PROMPT_SKELETON,
};
use crate::frame::{assemble_session, FrameRequest, FrameSession, MindFrame};
use crate::frame_binding::FrameItem;
use crate::workflows::{before_deadline, deadline_after, task_prompt};
use crate::{CognitiveTaskKind, DomainLens, MindCapabilities, SpiError};

/// The serving identity of one router.
///
/// Equality covers all four fields: two builds of one model differ, and so does
/// one model behind a changed prompt, schema or validator. No field names a
/// consumer or a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouterIdentity {
    pub provider_id: String,
    pub model_id: String,
    pub model_version: String,
    /// The digest of the routing contract the router was prompted under; the
    /// validator refuses a decision that carries another one.
    pub contract_digest: String,
}

/// What a router advertises about its input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouterCapabilities {
    /// The largest prompt, in the frame's tokeniser units, the router accepts.
    /// The kernel trims the ranked candidates before the call.
    pub max_input_tokens: usize,
    /// Whether the provider takes the instantiated decision schema. The
    /// validator runs either way.
    pub supports_grammar_constrained_json: bool,
}

/// One routing call handed to the provider: the fixed skeleton (plus a lens's
/// guidance), the envelope and the schema this call instantiates.
pub struct RoutingPrompt<'a> {
    pub system_prompt: &'a str,
    pub envelope: &'a str,
    pub output_schema: &'a Value,
    pub timeout: Duration,
}

/// The optional active-recall router capability. Object-safe; hosts pass a
/// `&dyn ActiveRecallRouter` in [`MindCapabilities::router`].
///
/// A router is a provider like [`Reasoner`](crate::Reasoner): it holds no
/// per-Mind state, receives no hard rule and is never reachable from
/// `assemble_mind_frame`. It answers with raw text; the kernel validates it.
#[async_trait]
pub trait ActiveRecallRouter: Send + Sync {
    fn identity(&self) -> &RouterIdentity;

    fn capabilities(&self) -> RouterCapabilities;

    /// Answer one routing call. The kernel validates the reply and drops the
    /// whole route when it fails.
    async fn route(&self, prompt: RoutingPrompt<'_>) -> Result<String, SpiError>;
}

/// Why a route was dropped. Closed: a dropped route names exactly one of these,
/// and the pack is the un-routed authorized one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteDegrade {
    /// The provider refused or failed.
    ProviderFailed,
    /// The call outlived the request's timeout.
    DeadlineExceeded,
    /// The reply was not one complete decision the validator could read.
    InvalidOutput,
    /// The reply parsed but a contract check refused it.
    DecisionRefused,
    /// The envelope could not be brought under the router's `max_input_tokens`.
    EnvelopeOverBudget,
}

/// The released route: what the router decided about this turn.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    /// The identity of the router that answered.
    pub router: RouterIdentity,
    /// One compact paragraph on the turn; never a verdict the kernel records.
    pub intent: String,
    pub epistemic: Epistemic,
    /// Hints to the main model, never constraints.
    pub directives: Vec<String>,
}

/// One routed pack: the frame plus, on success, the route over its soft part.
///
/// `frame.m2` holds the items the route selected, in selection order; on a drop
/// or a halt it holds the un-routed candidates in the substrate's order.
/// `frame.m1` and `frame.m1_proc` are the frame's, byte-identical for the same
/// inputs, snapshot and `now`.
#[derive(Debug, Clone)]
pub struct RoutedPack {
    pub frame: MindFrame,
    /// The released route; absent whenever the route was dropped or never attempted.
    pub route: Option<Route>,
    /// The one named cause when a route was dropped after the flags.
    pub route_degrade: Option<RouteDegrade>,
}

/// The `route_recall` input: the frame request the substrate runs, its `now` and
/// the host-named routing context.
pub struct RouteRecallRequest<'a> {
    /// The frame's own request; the pack's hard part is this frame's.
    pub frame: FrameRequest<'a>,
    /// The assembly instant the frame records in its watermark.
    pub now: DateTime<Utc>,
    /// The whole route's hang guard.
    pub timeout: Duration,
    /// The host-named envelope context beside the ranked candidates.
    pub routing: RecallEnvelopeRequest<'a>,
}

/// The router this call runs on, or the named refusal of the deep path: a
/// deployment that cannot serve a route says so instead of serving the fast path
/// silently.
pub(crate) fn required_router<'a>(
    caps: &'a MindCapabilities<'_>,
) -> Result<&'a dyn ActiveRecallRouter, SpiError> {
    caps.router.ok_or(SpiError::RouterUnavailable)
}

/// Assemble the substrate and run one router call on an authenticated session.
pub(crate) async fn route_session(
    session: &dyn FrameSession,
    request: &RouteRecallRequest<'_>,
    lens: Option<&dyn DomainLens>,
    router: &dyn ActiveRecallRouter,
) -> Result<RoutedPack, SpiError> {
    let identity = router.identity().clone();
    let capabilities = router.capabilities();
    let system_prompt = task_prompt(PROMPT_SKELETON, CognitiveTaskKind::Route, lens);
    let frame = assemble_session(session, &request.frame, request.now, None).await?;
    // The halt is the substrate's: nothing is ranked, so no envelope is built
    // and the router is never called.
    if frame.completeness_flags.overflow_halt {
        return Ok(RoutedPack {
            frame,
            route: None,
            route_degrade: None,
        });
    }
    let tokenizer = request.frame.tokenizer;
    let ranked_prefix = request.routing.ranked_prefix;
    let mut groups = request.routing.groups.clone();
    groups.push(RecallGroup {
        prefix: ranked_prefix,
        kind: RouteGroupKind::Text,
        records: ranked_records(&frame),
    });
    let mut envelope = RecallEnvelopeRequest {
        active_holder_label: request.routing.active_holder_label,
        addressed_to_label: request.routing.addressed_to_label,
        mind_vitals: request.routing.mind_vitals.clone(),
        already_injected: request.routing.already_injected.clone(),
        groups,
        recent_turns: request.routing.recent_turns.clone(),
        current_input: request.routing.current_input,
        budget: request.routing.budget,
        ranked_prefix,
    };
    // Trimming: the ranked candidates go first, lowest rank last. A host-named
    // group is never trimmed, so an envelope only they exceed drops the route.
    let mut codec = EphemeralShortIdCodec::default();
    let wire = loop {
        let encoded = codec.encode(envelope.clone()).map_err(|refusal| {
            SpiError::InvalidInput(format!("ROUTING_ENVELOPE_REFUSED: {refusal:?}"))
        })?;
        let wire = serde_json::to_string(&encoded)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        if (tokenizer)(&system_prompt).saturating_add((tokenizer)(&wire))
            <= capabilities.max_input_tokens
        {
            break wire;
        }
        let Some(ranked) = envelope.groups.last_mut() else {
            return Ok(dropped(frame, RouteDegrade::EnvelopeOverBudget));
        };
        if ranked.records.pop().is_none() {
            return Ok(dropped(frame, RouteDegrade::EnvelopeOverBudget));
        }
    };
    let schema = decision_schema(codec.table(), &envelope.budget);
    let prompt = RoutingPrompt {
        system_prompt: &system_prompt,
        envelope: &wire,
        output_schema: &schema,
        timeout: request.timeout,
    };
    let output = match before_deadline(deadline_after(request.timeout), router.route(prompt)).await
    {
        Ok(output) => output,
        Err(SpiError::DeadlineExceeded) => {
            return Ok(dropped(frame, RouteDegrade::DeadlineExceeded))
        }
        Err(_) => return Ok(dropped(frame, RouteDegrade::ProviderFailed)),
    };
    let decision = match validate_recall_decision(
        &output,
        codec.table(),
        &envelope.budget,
        &identity.contract_digest,
    ) {
        Ok(decision) => decision,
        Err(DecisionRefusal::InvalidOutput) => {
            return Ok(dropped(frame, RouteDegrade::InvalidOutput))
        }
        Err(_) => return Ok(dropped(frame, RouteDegrade::DecisionRefused)),
    };
    let selected = select(&frame.m2, ranked_prefix, &decision.selections);
    let mut m2_tokens = 0usize;
    for item in &selected {
        let serialized = serde_json::to_string(item)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        m2_tokens = m2_tokens.saturating_add((tokenizer)(&serialized));
    }
    let mut frame = frame;
    frame.m2 = selected;
    frame.completeness_flags.token_meter.m2 = m2_tokens;
    Ok(RoutedPack {
        frame,
        route: Some(Route {
            router: identity,
            intent: decision.intent,
            epistemic: decision.epistemic,
            directives: decision.directives,
        }),
        route_degrade: None,
    })
}

fn dropped(frame: MindFrame, reason: RouteDegrade) -> RoutedPack {
    RoutedPack {
        frame,
        route: None,
        route_degrade: Some(reason),
    }
}

/// The ranked soft group: every packed soft candidate, replaced by its stable
/// identity and a summary. The envelope carries no rules — `M1` is not read.
fn ranked_records(frame: &MindFrame) -> Vec<RecallRecord> {
    frame
        .m2
        .iter()
        .map(|item| match item {
            FrameItem::Memory {
                record_id,
                body,
                version,
                anchor,
            } => RecallRecord {
                record_id: record_id.clone(),
                revision: *version,
                anchor: anchor.clone(),
                summary: summary_text(body),
                subitems: None,
            },
            FrameItem::Knowledge {
                collection,
                entry_id,
                section_id,
            } => RecallRecord {
                record_id: knowledge_id(collection, entry_id, section_id),
                revision: frame.watermark.knowledge_rev,
                anchor: serde_json::json!([collection, entry_id, section_id]),
                summary: format!("{entry_id}: {section_id}"),
                subitems: None,
            },
        })
        .collect()
}

/// The identity a knowledge item carries on a pack: the triple the frame's own
/// flags name it by.
fn knowledge_id(collection: &str, entry_id: &str, section_id: &str) -> String {
    serde_json::json!([collection, entry_id, section_id]).to_string()
}

fn summary_text(body: &Value) -> String {
    match body {
        Value::String(text) => text.clone(),
        body => body
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    }
}

/// Resolve the decision's ranked handles back to the packed items, in selection
/// order. A handle is `<prefix><n>`, so it names the n-th ranked candidate; the
/// validator has already refused any handle outside the table.
fn select(items: &[FrameItem], prefix: &str, selections: &[Selection]) -> Vec<FrameItem> {
    let mut chosen = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for selection in selections {
        let index = selection
            .id
            .strip_prefix(prefix)
            .and_then(|index| index.parse::<usize>().ok());
        if let Some(index) = index {
            if seen.insert(index) {
                if let Some(item) = items.get(index) {
                    chosen.push(item.clone());
                }
            }
        }
    }
    chosen
}

#[cfg(test)]
mod tests;
