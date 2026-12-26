//! The `route_recall` operation: the frame's deterministic substrate, then one
//! router call over the authorized soft candidates.
//!
//! The substrate is [`crate::frame::assemble_session`] step for step — admission,
//! one snapshot, suppression, hard-rule loading with its halt, ranking, anchor
//! checks, packing and the release re-verification — so the pack's hard part is
//! the frame's. Hard rules are fixed and non-selectable: the envelope is built
//! from `M2` alone, and a halt answers the halted frame with no router call.
//!
//! The assembly's release re-verification runs again after the provider call, so
//! a frame grant revoked while the router ran refuses the release instead of
//! releasing admitted content, on a route that succeeded and on one that was
//! dropped alike. When the pack carries host-named selections, the same release
//! checkpoint revalidates each selected record's liveness, authorization, and
//! revision before releasing the pack.
//!
//! A dropped route is never silent: the pack is the un-routed authorized pack and
//! [`RoutedPack::route_degrade`] names exactly one cause.
//!
//! Every group in the envelope is selectable. The pack delivers the ranked
//! candidates as its soft part (`M2`) and the host-named records the route
//! selected on [`RoutedPack::host_selections`], and [`RoutedPack::delivery`]
//! preserves the decision's order across both kinds.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    decision_schema, validate_recall_decision, DecisionRefusal, EphemeralShortIdCodec, Epistemic,
    RecallEnvelopeRequest, RecallGroup, RecallRecord, RouteGroupKind, Selection, PROMPT_SKELETON,
};
use crate::frame::{assemble_session_releasing, FrameRequest, FrameSession, MindFrame};
use crate::frame_binding::FrameItem;
use crate::workflows::{before_deadline, deadline_after, task_prompt};
use crate::{CognitiveTaskKind, DomainLens, HostServices, MindCapabilities, SpiError};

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
    /// Every byte the provider is sent counts: the fixed prompt, the envelope
    /// and, on a grammar-constrained router, the instantiated decision schema.
    /// The kernel trims the ranked candidates before the call.
    pub max_input_tokens: usize,
    /// Whether the provider takes the instantiated decision schema. When it
    /// does, the schema is sent and counts against `max_input_tokens`; the
    /// validator runs either way.
    pub supports_grammar_constrained_json: bool,
}

/// One routing call handed to the provider: the fixed skeleton (plus a lens's
/// guidance), the envelope and — when the router takes one — the schema this
/// call instantiates.
pub struct RoutingPrompt<'a> {
    pub system_prompt: &'a str,
    pub envelope: &'a str,
    pub output_schema: Option<&'a Value>,
    pub timeout: Duration,
}

/// The optional active-recall router capability. Object-safe; hosts pass a
/// `&dyn ActiveRecallRouter` in [`MindCapabilities::router`].
///
/// A router is a provider like [`Reasoner`](crate::Reasoner): it holds no
/// per-Mind state, receives no hard rule and is never reachable from
/// `assemble_mind_frame`. It answers with raw text; the kernel validates it.
/// Every group in the envelope is selectable content: a ranked handle names a
/// packed soft candidate, a host-named handle a record the caller already
/// admitted, and both are delivered (see [`RoutedPack`]).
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

/// One record the route selected from a host-named group.
///
/// The caller admitted these records when it built the request; the kernel kept
/// their identity, revision, anchor and summary in this call's handle table and
/// resolves the selected ones back here, in selection order.
#[derive(Debug, Clone, PartialEq)]
pub struct HostSelection {
    /// The group prefix the record was named under.
    pub prefix: String,
    /// Stable id of the admitted record.
    pub record_id: String,
    /// The revision the caller admitted.
    pub revision: u64,
    /// The record's provenance anchor, as the caller admitted it. Release
    /// revalidation verifies that the selected record is still live, still
    /// authorized for the principal, and still at `revision`.
    pub anchor: Value,
    /// What the main model is shown in place of the record.
    pub summary: String,
    /// The sub-item indices the route chose, in selection order; empty when it
    /// named none.
    pub subitems: Vec<usize>,
}

/// One delivered selection, in the decision's order.
///
/// The pack keeps two arrays — the frame's soft part and the host selections —
/// and this index is the one ordered view across them, so `[H0, R1]` and
/// `[R1, H0]` stay different routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    /// The ranked soft item at this index of [`RoutedPack::frame`]'s `m2`.
    Ranked(usize),
    /// The host-named record at this index of [`RoutedPack::host_selections`].
    Host(usize),
}

/// One routed pack: the frame plus, on success, the route over its soft part.
///
/// `frame.m2` holds the ranked items the route selected, in selection order; on a
/// drop or a halt it holds the un-routed candidates in the substrate's order.
/// `host_selections` holds the host-named records it selected, in selection
/// order, and `delivery` is the decision's order across both. `frame.m1` and
/// `frame.m1_proc` are the frame's, byte-identical for the same inputs, snapshot
/// and `now`.
///
/// Both selections come from one decision: a route that selects from both kinds
/// carries both, and a selection the kernel cannot resolve drops the whole route
/// rather than releasing a partial one.
#[derive(Debug, Clone)]
pub struct RoutedPack {
    pub frame: MindFrame,
    /// The released route; absent whenever the route was dropped or never attempted.
    pub route: Option<Route>,
    /// The records the route selected from the host-named groups, in selection
    /// order; empty on a drop or a halt.
    pub host_selections: Vec<HostSelection>,
    /// The decision's selections in its own order across both arrays; empty on a
    /// drop or a halt.
    pub delivery: Vec<Delivered>,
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
    /// The router call's hang guard, not the whole route's: assembly and
    /// authorization run outside it, and only the provider call is bounded.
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
///
/// The assembly's release re-verification runs again after the provider call,
/// so a frame grant revoked, expired or narrowed while the router ran refuses the
/// release instead of releasing admitted content. When the pack carries
/// host-named selections, the same release checkpoint revalidates each selected
/// record's liveness, authorization and revision (empty `host_selections` skips
/// per-item lookup). The halted frame is the one path without a second check:
/// its own release check ran inside the assembly and no provider call followed
/// it.
pub(crate) async fn route_session(
    session: &dyn FrameSession,
    request: &RouteRecallRequest<'_>,
    lens: Option<&dyn DomainLens>,
    router: &dyn ActiveRecallRouter,
    services: &HostServices,
) -> Result<RoutedPack, SpiError> {
    let (frame, release) =
        assemble_session_releasing(session, &request.frame, request.now, None).await?;
    if frame.completeness_flags.overflow_halt {
        return Ok(RoutedPack {
            frame,
            route: None,
            host_selections: Vec::new(),
            delivery: Vec::new(),
            route_degrade: None,
        });
    }
    let pack = routed(frame, request, lens, router, services).await?;
    release
        .revalidate_with_hosts(session, &request.frame, &pack.host_selections)
        .await?;
    Ok(pack)
}

/// Build the envelope, call the router and release the route.
async fn routed(
    frame: MindFrame,
    request: &RouteRecallRequest<'_>,
    lens: Option<&dyn DomainLens>,
    router: &dyn ActiveRecallRouter,
    services: &HostServices,
) -> Result<RoutedPack, SpiError> {
    let identity = router.identity().clone();
    let capabilities = router.capabilities();
    let grammar_constrained = capabilities.supports_grammar_constrained_json;
    let system_prompt = task_prompt(PROMPT_SKELETON, CognitiveTaskKind::Route, lens);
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
    // Trimming measures every byte the provider is sent: the fixed prompt, the
    // envelope and, on a grammar-constrained router, the instantiated schema. The
    // ranked candidates go first, lowest rank last; a host-named group is never
    // trimmed, so an envelope only they exceed drops the route.
    let mut codec = EphemeralShortIdCodec::default();
    let (wire, schema, sent) = loop {
        let encoded = codec.encode(envelope.clone()).map_err(|refusal| {
            SpiError::InvalidInput(format!("ROUTING_ENVELOPE_REFUSED: {refusal:?}"))
        })?;
        let wire = serde_json::to_string(&encoded)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        let schema = decision_schema(codec.table(), &envelope.budget);
        let mut input = (tokenizer)(&system_prompt).saturating_add((tokenizer)(&wire));
        if grammar_constrained {
            let instantiated = serde_json::to_string(&schema)
                .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
            input = input.saturating_add((tokenizer)(&instantiated));
        }
        if input <= capabilities.max_input_tokens {
            break (wire, schema, encoded);
        }
        // Trimming never empties the ranked group: a ranked set that cannot fit
        // even one candidate is over budget, not an empty route.
        let Some(ranked) = envelope.groups.last_mut() else {
            return Ok(dropped(frame, RouteDegrade::EnvelopeOverBudget));
        };
        if ranked.records.len() <= 1 {
            return Ok(dropped(frame, RouteDegrade::EnvelopeOverBudget));
        }
        ranked.records.pop();
    };
    // What this call sent, and what the pack can carry: a ranked handle names its
    // packed item, a host-named handle the record the caller admitted.
    let mut deliverable = std::collections::BTreeMap::new();
    for (group, source) in sent.groups.iter().zip(envelope.groups.iter()) {
        let ranked = group.prefix == ranked_prefix;
        for (index, item) in group.items.iter().enumerate() {
            let selection = if ranked {
                Deliverable::Ranked(index)
            } else {
                Deliverable::Host {
                    prefix: group.prefix.as_str(),
                    record: &source.records[index],
                }
            };
            deliverable.insert(item.handle.as_str(), selection);
        }
    }
    let prompt = RoutingPrompt {
        system_prompt: &system_prompt,
        envelope: &wire,
        output_schema: grammar_constrained.then_some(&schema),
        timeout: request.timeout,
    };
    // The deadline is checked before the call and again before a ready result is
    // accepted: an expired route never answers success, however fast the provider.
    let deadline = deadline_after(request.timeout);
    if Instant::now() >= deadline {
        return Ok(dropped(frame, RouteDegrade::DeadlineExceeded));
    }
    let output = before_deadline(services, deadline, router.route(prompt)).await;
    if Instant::now() >= deadline {
        return Ok(dropped(frame, RouteDegrade::DeadlineExceeded));
    }
    let output = match output {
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
    let Some((selected, host_selections, delivery)) =
        select(&frame.m2, &deliverable, &decision.selections)
    else {
        return Ok(dropped(frame, RouteDegrade::DecisionRefused));
    };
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
        host_selections,
        delivery,
        route_degrade: None,
    })
}

fn dropped(frame: MindFrame, reason: RouteDegrade) -> RoutedPack {
    RoutedPack {
        frame,
        route: None,
        host_selections: Vec::new(),
        delivery: Vec::new(),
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
                source_id,
                quote_span,
                version,
            } => RecallRecord {
                record_id: knowledge_id(collection, entry_id, section_id),
                revision: version.unwrap_or(frame.watermark.knowledge_rev),
                anchor: match (source_id, quote_span, version) {
                    (Some(source_id), Some(quote_span), Some(version))
                        if !source_id.is_empty() && quote_span.is_object() =>
                    {
                        serde_json::json!({
                            "collection": collection,
                            "entry_id": entry_id,
                            "section_id": section_id,
                            "source_id": source_id,
                            "quote_span": quote_span,
                            "version": version,
                        })
                    }
                    _ => serde_json::json!([collection, entry_id, section_id]),
                },
                summary: KNOWLEDGE_SUMMARY.to_string(),
                subitems: None,
            },
        })
        .collect()
}

/// What the envelope shows for a ranked knowledge item.
///
/// A packed knowledge item carries its identity triple and no body, so no
/// admitted text exists at this layer to summarise it. The envelope shows this
/// neutral label and never the stable ids: the handle is the only name the
/// router sees, and the rank is its only ordering signal.
const KNOWLEDGE_SUMMARY: &str = "an admitted knowledge section";

/// The indices in first-seen order, each once: a router that repeats a sub-item
/// selects it once.
fn deduped(indices: Vec<usize>) -> Vec<usize> {
    let mut seen = std::collections::BTreeSet::new();
    indices
        .into_iter()
        .filter(|index| seen.insert(*index))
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

/// One selection this call can carry.
enum Deliverable<'a> {
    /// The packed soft item at this position, in `frame.m2` order.
    Ranked(usize),
    /// A record the caller admitted under a host-named group.
    Host {
        prefix: &'a str,
        record: &'a RecallRecord,
    },
}

/// Resolve the decision's selections in its own order, or refuse the whole
/// route.
///
/// `deliverable` is built from the envelope this call actually sent, so it is
/// the authorized candidate set: a ranked handle names its packed item, a
/// host-named handle the record the caller admitted under that group. A handle
/// outside it refuses the route — no partial selection is released. A record
/// selected twice is delivered once, its sub-item indices merged in the order
/// they were named.
///
/// The third return value is the decision's order across both arrays, so a
/// host-then-ranked decision stays distinguishable from the reverse.
fn select<'a>(
    items: &[FrameItem],
    deliverable: &std::collections::BTreeMap<&str, Deliverable<'a>>,
    selections: &[Selection],
) -> Option<(Vec<FrameItem>, Vec<HostSelection>, Vec<Delivered>)> {
    let mut ranked = Vec::new();
    let mut ranked_at = std::collections::BTreeMap::new();
    let mut host: Vec<HostSelection> = Vec::new();
    let mut host_at: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    let mut delivery = Vec::new();
    for selection in selections {
        match deliverable.get(selection.id.as_str())? {
            Deliverable::Ranked(index) => {
                if !ranked_at.contains_key(index) {
                    let position = ranked.len();
                    ranked_at.insert(*index, position);
                    ranked.push(items.get(*index)?.clone());
                    delivery.push(Delivered::Ranked(position));
                }
            }
            Deliverable::Host { prefix, record } => {
                let chosen = deduped(selection.items.clone().unwrap_or_default());
                match host_at.get(selection.id.as_str()) {
                    Some(position) => {
                        let entry = &mut host[*position];
                        for index in chosen {
                            if !entry.subitems.contains(&index) {
                                entry.subitems.push(index);
                            }
                        }
                    }
                    None => {
                        let position = host.len();
                        host_at.insert(selection.id.as_str(), position);
                        host.push(HostSelection {
                            prefix: (*prefix).to_string(),
                            record_id: record.record_id.clone(),
                            revision: record.revision,
                            anchor: record.anchor.clone(),
                            summary: record.summary.clone(),
                            subitems: chosen,
                        });
                        delivery.push(Delivered::Host(position));
                    }
                }
            }
        }
    }
    Some((ranked, host, delivery))
}

#[cfg(test)]
mod tests;
