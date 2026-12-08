//! The provider surface a host builds with: `mindcore-runtime` alone names every type in the
//! `DomainLens` and `Reasoner` signatures, so an external consumer implements both without
//! linking `mindcore-spi`. This crate's manifest depends on `mindcore-runtime` only; the
//! implementations below are the compile proof.

use std::sync::Arc;

use async_trait::async_trait;
use mindcore_runtime::{
    CognitiveTaskKind, DomainLens, LensOutput, MindProviders, ProposalDraft, Reasoner,
    Recommendation, SpiError, StructuredReasonRequest,
};
use serde_json::{json, Value};

const REDLINES: &[&str] = &["never invent a source"];

struct StanceLens;

impl DomainLens for StanceLens {
    fn describe(&self, task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        let salience = match task_kind {
            CognitiveTaskKind::Absorb => "a capture that names a decision",
            CognitiveTaskKind::Deliberate => "a claim its evidence can carry",
            CognitiveTaskKind::Rerank | CognitiveTaskKind::Route => "the current turn",
            CognitiveTaskKind::IngestExtract | CognitiveTaskKind::IngestReview => "a quote span",
        };
        LensOutput {
            persona_and_stance: "a careful reader",
            salience_criteria: salience,
            evidence_bar: "a cited source",
            redlines: REDLINES,
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        admitted: &[&str],
    ) -> Result<(), String> {
        let (what, cited) = match draft {
            ProposalDraft::Absorb {
                action, cited_ids, ..
            } => (*action, *cited_ids),
            ProposalDraft::Cognition {
                recommendation,
                cited_ids,
                ..
            } => (
                match recommendation {
                    Recommendation::None => "none",
                    Recommendation::Promote { target_kind } => target_kind.as_str(),
                },
                *cited_ids,
            ),
        };
        if what != "none" && cited.iter().any(|id| !admitted.contains(id)) {
            return Err("a cited id is not admitted".to_string());
        }
        Ok(())
    }
}

struct UpperReasoner;

#[async_trait]
impl Reasoner for UpperReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let task = match request.task_kind {
            CognitiveTaskKind::Absorb => "absorb".to_string(),
            CognitiveTaskKind::Rerank => "rerank".to_string(),
            other => format!("{other:?}").to_lowercase(),
        };
        Ok(json!({ "task": task, "payload": request.user_payload }))
    }
}

#[test]
fn a_runtime_only_consumer_implements_the_provider_surface() {
    // Compile proof only: the impls above are what an external host writes against
    // `mindcore-runtime` alone. The whole-MVP journey calls these providers through the facade,
    // so no mock behavior is asserted here.
    let _ = MindProviders {
        reasoner: Some(Arc::new(UpperReasoner)),
        lens: Some(Arc::new(StanceLens)),
        ..MindProviders::default()
    };
}
