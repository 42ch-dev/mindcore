//! The feature-gated `deliberate` export: one deadline-bounded deliberation over a cognition
//! target and the supplied evidence, driven through the Mind handle the host opened.
//!
//! The target and evidence cross as JSON values and decode into the runtime's own types; every
//! outcome and judgment crosses back as an open `unknown` bag so no field is dropped here.

use std::time::Duration;

use mindcore_runtime::{CognitionTarget, DeliberateOutcome, Deliberation, Evidence, Mind};
use nsh_core::JsonValue;
use nsh_core::element::{JsError, JsObject, PropEnum};
use serde_json::json;

use crate::error::{SpokeRejectCode, invalid_input, resolve};
use crate::types::validate_text;
use crate::write::validate_key;

/// How the host asks for one deliberation.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct DeliberateInput {
    /// The cognition target being assessed, as the runtime's `CognitionTarget` wire value.
    pub target: JsonValue,
    /// The evidence the verdict may rest on.
    pub evidence: Vec<DeliberateEvidenceInput>,
    /// Elapsed-time budget for the whole call, in milliseconds; zero is refused `INVALID_INPUT`.
    pub timeout_ms: u32,
    /// Optional caller key for receipt-backed replay; the same key with the same request replays.
    pub idempotency_key: Option<String>,
}

/// One piece of supplied evidence as the host provides it.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct DeliberateEvidenceInput {
    /// The stable evidence id the verdict may cite.
    pub id: String,
    /// The evidence text the reasoner reads.
    pub text: String,
}

/// Which branch of a deliberation outcome was returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum DeliberateOutcomeKind {
    /// The verdict settled and a cognition record was committed.
    #[prop(rename = "settled")]
    Settled,
    /// Policy held the verdict for human review; nothing settled.
    #[prop(rename = "needs_review")]
    NeedsReview,
    /// The verdict recommended no record; nothing was written.
    #[prop(rename = "no_change")]
    NoChange,
}

/// One deliberation outcome as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct DeliberateOutcomeView {
    /// Which outcome branch this answer carries.
    pub outcome: DeliberateOutcomeKind,
    /// The validated structured verdict, untouched.
    pub verdict: JsonValue,
    /// The committed cognition record, present only when `outcome` is `settled`.
    pub record: Option<JsonValue>,
    /// The unsettled cognition record draft, present only when `outcome` is `needs_review`.
    pub draft: Option<JsonValue>,
    /// The committed carrier revision's derived state version, present only when `settled`.
    pub mind_state_version: Option<u64>,
    /// The validated `spoke-judgment` projection of this attempt, untouched.
    pub judgment: JsonValue,
}

/// One deliberation over `input`, mapped from the runtime's outcome.
pub(crate) async fn deliberate(
    mind: &Mind,
    input: DeliberateInput,
) -> Result<DeliberateOutcomeView, JsError> {
    let DeliberateInput {
        target,
        evidence,
        timeout_ms,
        idempotency_key,
    } = input;
    if let Some(key) = idempotency_key.as_deref() {
        validate_key(key)?;
    }
    if timeout_ms == 0 {
        return Err(invalid_input(
            "TIMEOUT_INVALID",
            "the timeout must be a non-zero number of milliseconds",
        ));
    }
    let target: CognitionTarget = serde_json::from_value(target).map_err(|error| {
        invalid_input(
            "TARGET_INVALID",
            format!("the cognition target does not decode: {error}"),
        )
    })?;
    let mut admitted = Vec::with_capacity(evidence.len());
    for item in &evidence {
        validate_text(&item.id, "EVIDENCE_INVALID", "the evidence id")?;
        if item.text.is_empty() {
            return Err(invalid_input(
                "EVIDENCE_INVALID",
                "the evidence text must be non-empty",
            ));
        }
        admitted.push(Evidence {
            id: &item.id,
            text: &item.text,
        });
    }
    let deliberation = Deliberation {
        target: &target,
        evidence: &admitted,
        timeout: Duration::from_millis(u64::from(timeout_ms)),
        idempotency_key: idempotency_key.as_deref(),
    };
    let outcome = resolve(mind.deliberate(&deliberation).await)?;
    DeliberateOutcomeView::of(outcome)
}

impl DeliberateOutcomeView {
    /// The boundary shape of one runtime outcome.
    fn of(outcome: DeliberateOutcome) -> Result<Self, JsError> {
        match outcome {
            DeliberateOutcome::Settled {
                verdict,
                record,
                mind_state_version,
                judgment,
            } => Ok(Self {
                outcome: DeliberateOutcomeKind::Settled,
                verdict,
                record: Some(serde_json::to_value(&record).map_err(outcome_error)?),
                draft: None,
                mind_state_version: Some(mind_state_version),
                judgment: serde_json::to_value(&judgment).map_err(outcome_error)?,
            }),
            DeliberateOutcome::NeedsReview {
                verdict,
                draft,
                judgment,
            } => Ok(Self {
                outcome: DeliberateOutcomeKind::NeedsReview,
                verdict,
                record: None,
                draft: Some(serde_json::to_value(&draft).map_err(outcome_error)?),
                mind_state_version: None,
                judgment: serde_json::to_value(&judgment).map_err(outcome_error)?,
            }),
            DeliberateOutcome::NoChange { verdict, judgment } => Ok(Self {
                outcome: DeliberateOutcomeKind::NoChange,
                verdict,
                record: None,
                draft: None,
                mind_state_version: None,
                judgment: serde_json::to_value(&judgment).map_err(outcome_error)?,
            }),
        }
    }
}

/// One outcome value that will not print as this module's own `INTERNAL_ERROR` envelope.
fn outcome_error(error: serde_json::Error) -> JsError {
    JsError::Error(format!("the deliberation outcome does not print: {error}"))
        .with_code(SpokeRejectCode::InternalError.js_name())
        .with(
            "details",
            json!({"reason": "RESPONSE_UNEXPECTED", "retry_class": "terminal"}),
        )
}
