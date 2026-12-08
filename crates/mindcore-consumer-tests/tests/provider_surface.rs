//! The provider surface a host builds with: `mindcore-runtime` alone names every type in the
//! `DomainLens` and `Reasoner` signatures, so an external consumer implements both without
//! linking `mindcore-spi`. This crate's manifest depends on `mindcore-runtime` only; the
//! implementations below are the compile proof.

use std::sync::Arc;

use async_trait::async_trait;
use mindcore_runtime::{
    CognitionRecord, CognitiveTaskKind, ContextPack, DomainLens, LensOutput, MindProviders,
    ProposalDraft, Reasoner, Recommendation, RetainedRecord, SpiError, StructuredReasonRequest,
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
    let lens: Arc<dyn DomainLens> = Arc::new(StanceLens);
    let providers = MindProviders {
        reasoner: Some(Arc::new(UpperReasoner)),
        lens: Some(Arc::clone(&lens)),
        ..MindProviders::default()
    };
    assert!(providers.lens.is_some() && providers.reasoner.is_some());

    let absorb = lens.describe(CognitiveTaskKind::Absorb);
    let rerank = lens.describe(CognitiveTaskKind::Rerank);
    assert_ne!(
        absorb.salience_criteria, rerank.salience_criteria,
        "a shared reasoner tells absorb from rerank by kind"
    );
    assert_eq!(
        lens.describe(CognitiveTaskKind::Deliberate).redlines,
        REDLINES
    );

    assert!(lens
        .validate_proposal(
            &ProposalDraft::Absorb {
                action: "promote",
                target_record_id: None,
                rationale: None,
                cited_ids: &["record-admitted"],
            },
            &["record-admitted"]
        )
        .is_ok());
    assert!(lens
        .validate_proposal(
            &ProposalDraft::Absorb {
                action: "promote",
                target_record_id: None,
                rationale: None,
                cited_ids: &["record-elsewhere"],
            },
            &["record-admitted"]
        )
        .is_err());
}

#[test]
fn the_pack_and_proposal_record_types_are_named_from_the_runtime() {
    // The signatures alone are not enough: a consumer matches the record vocabulary a pack
    // and a proposal expose, so those types are part of the public surface too.
    fn count_live(pack: &ContextPack) -> usize {
        pack.records
            .iter()
            .filter(|record| match record {
                RetainedRecord::LiveRecord(_) => true,
                RetainedRecord::TombstonedRecord(_) => false,
            })
            .count()
    }
    fn carries_record(record: Option<&CognitionRecord>) -> bool {
        record.is_some()
    }

    let empty = ContextPack {
        records: Vec::new(),
        knowledge: Vec::new(),
        tokens_used: 0,
    };
    assert_eq!(count_live(&empty), 0);
    assert!(!carries_record(None));
}
