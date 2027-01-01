#![cfg(feature = "deliberation")]
//! With `deliberation` enabled, `*Answer` methods must verify the active run's `RunKind` across
//! all three workflows: `Absorb`, `AbsorbPending` and `Deliberate`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use mindcore_nshm::{
    AbsorbAnswerInput, AbsorbPendingInput, AbsorbWriteRequest, CaptureWriteRequest,
    ConsolidateAnswerInput, ConsolidateInput, ConsolidateTargetKind, CreateMindOptions,
    DeliberateAnswerInput, DeliberateEvidenceInput, DeliberateInput, DeliberateOutcomeKind,
    EnsureSubjectInput, MindHandle, MindcoreClient, OpenClientOptions, ReasonerStepKind,
    ReviewWriteRequest,
};
use mindcore_runtime::{PolicyDecision, PolicyHook, SettlementDraft, SpiError};
use nsh_core::element::{Instance, JsError};
use nsh_core::JsonValue;
use serde_json::{json, Value};
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const MIND: &str = "mn_deliberation_run_kind_guard";
const SUBJECT: &str = "subject_one";

struct AutoPolicy;

impl PolicyHook for AutoPolicy {
    fn evaluate_settlement<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _draft: SettlementDraft<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<PolicyDecision, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move { Ok(PolicyDecision::AutoSettle) })
    }
}

struct Host {
    _dir: TempDir,
    client: Instance<MindcoreClient>,
    handle: Instance<MindHandle>,
    carrier: String,
}

impl Host {
    async fn shutdown(self) {
        MindcoreClient::close(self.client.clone())
            .await
            .expect("fixture close releases its process claim");
    }
}

async fn host() -> Host {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode: None,
            settlement_policy: None,
            prompt_extensions: None,
        })
        .await
        .expect("the client opens"),
    );
    client.with_mut(|client| client.set_providers(None, Some(Arc::new(AutoPolicy)), None));
    let carrier = MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some(MIND.to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("the Mind is created")
    .carrier_entry_id;
    let handle = Instance::new(
        MindcoreClient::open_mind(client.clone(), MIND.to_owned())
            .await
            .expect("the handle opens"),
    );
    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("the subject registers");
    Host {
        _dir: dir,
        client,
        handle,
        carrier,
    }
}

fn absorb_input(key: &str, text: &str) -> AbsorbWriteRequest {
    AbsorbWriteRequest {
        idempotency_key: key.to_owned(),
        subject: SUBJECT.to_owned(),
        text: text.to_owned(),
        context: None,
        kind_hint: None,
        extensions: Some(json!({
            "mindcore": {
                "source_id": format!("docs/{key}"),
                "quote_span": { "start": 0, "end": text.len() },
            }
        })),
    }
}

fn absorb_promote_verdict() -> JsonValue {
    json!({"action": "promote", "evidence_ids": []})
}

fn deliberate_input(carrier: &str) -> DeliberateInput {
    DeliberateInput {
        target: json!({
            "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": carrier },
            "target_id": "prop_gate_closed",
            "kind": "proposition",
        }),
        evidence: vec![DeliberateEvidenceInput {
            id: "ev_test".to_owned(),
            text: "the gate test passed on this commit".to_owned(),
        }],
        timeout_ms: 5_000,
        idempotency_key: None,
    }
}

fn capture_input(key: &str, text: &str) -> CaptureWriteRequest {
    CaptureWriteRequest {
        idempotency_key: key.to_owned(),
        subject: SUBJECT.to_owned(),
        text: text.to_owned(),
        context: None,
        kind_hint: None,
        extensions: Some(json!({
            "mindcore": {
                "source_id": format!("docs/{key}"),
                "quote_span": { "start": 0, "end": text.len() },
            }
        })),
    }
}

async fn seed_record(handle: &Instance<MindHandle>, key: &str, text: &str) -> String {
    let captured = MindHandle::capture(handle.clone(), capture_input(key, text))
        .await
        .expect("the capture settles");
    let reviewed = MindHandle::review(
        handle.clone(),
        ReviewWriteRequest {
            idempotency_key: format!("review-{key}"),
            candidate_id: captured.candidate_ids[0].clone(),
            decision: json!({ "action": "promote" }),
        },
    )
    .await
    .expect("the candidate promotes");
    reviewed.record_ids[0].clone()
}

fn consolidate_input(key: &str) -> ConsolidateInput {
    ConsolidateInput {
        idempotency_key: key.to_owned(),
        subject: SUBJECT.to_owned(),
        context: None,
        max_records: Some(32),
        target: Some(ConsolidateTargetKind::Both),
        cursor: None,
    }
}

fn distill_verdict(record_id: &str) -> Value {
    json!({
        "items": [{
            "action": "distill_knowledge",
            "canonical_name": "Silver birch",
            "summary": "silver birch bark is medicinal",
            "entry_type": "fact",
            "cited_record_ids": [record_id],
        }],
    })
}

fn promote_verdict() -> Value {
    json!({
        "recommendation": { "kind": "promote", "target_kind": "belief" },
        "rationale": "the supplied evidence supports this belief",
        "evidence_ids": ["ev_test"],
        "record_ids": [],
        "record": {
            "kind": "belief",
            "order": 1,
            "q": {
                "value": 0.8,
                "assertion": "belief_attribution",
                "method": "two_witness_reports",
                "calibration": "uncalibrated"
            },
            "assessor_role": "holder_self_report",
            "basis": {
                "kind": "prior",
                "description": "the supplied evidence supports this belief"
            }
        }
    })
}

fn refused(error: JsError) -> (String, JsonValue) {
    let JsError::Fields(fields) = error else {
        panic!("expected a structured refusal, got {error:?}");
    };
    let code = fields
        .field("code")
        .and_then(JsonValue::as_str)
        .expect("a refusal code")
        .to_owned();
    let details = fields.field("details").cloned().unwrap_or(JsonValue::Null);
    (code, details)
}

fn assert_run_mismatch(error: JsError) {
    let (code, details) = refused(error);
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "REASONER_RUN_MISMATCH");
    assert_eq!(details["retry_class"], "terminal");
}

#[tokio::test]
async fn deliberate_answer_during_absorb_run_refuses_and_keeps_the_pending_call() {
    let host = host().await;
    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_step(
            host.handle.clone(),
            absorb_input("bridge-1", "silver birch"),
        ),
    )
    .await
    .expect("absorbStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "absorb");

    assert_run_mismatch(
        MindHandle::deliberate_answer(
            host.handle.clone(),
            DeliberateAnswerInput {
                call_id: request.call_id.clone(),
                verdict: promote_verdict(),
            },
        )
        .await
        .expect_err("a mismatched workflow answer refuses"),
    );

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: request.call_id,
                verdict: absorb_promote_verdict(),
            },
        ),
    )
    .await
    .expect("absorbAnswer answers within the guard")
    .expect("the pending call is still answerable by its own workflow");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.error.is_none());
    let result = finished
        .result
        .expect("a finished absorb carries its result");
    assert_eq!(result.outcomes[0].state, "settled");
    host.shutdown().await;
}

#[tokio::test]
async fn deliberate_answer_during_absorb_pending_run_refuses_and_keeps_the_pending_call() {
    let host = host().await;
    let pending = MindHandle::absorb(host.handle.clone(), absorb_input("pending-1", "hazel"))
        .await
        .expect("plain absorb leaves a pending candidate");
    assert_eq!(pending.outcomes[0].state, "pending");

    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_pending_step(
            host.handle.clone(),
            AbsorbPendingInput {
                idempotency_key: "sweep-1".to_owned(),
                subject: SUBJECT.to_owned(),
                context: None,
                max_candidates: Some(1),
                cursor: None,
                skip_escalated: None,
            },
        ),
    )
    .await
    .expect("absorbPendingStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");

    assert_run_mismatch(
        MindHandle::deliberate_answer(
            host.handle.clone(),
            DeliberateAnswerInput {
                call_id: request.call_id.clone(),
                verdict: promote_verdict(),
            },
        )
        .await
        .expect_err("a mismatched workflow answer refuses"),
    );

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_pending_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: request.call_id,
                verdict: absorb_promote_verdict(),
            },
        ),
    )
    .await
    .expect("absorbPendingAnswer answers within the guard")
    .expect("the pending call is still answerable by its own workflow");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.error.is_none());
    let report = finished
        .result
        .expect("a finished sweep carries its report");
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].outcome.state, "settled");
    host.shutdown().await;
}

#[tokio::test]
async fn absorb_answer_during_deliberate_run_refuses_and_keeps_the_pending_call() {
    let host = host().await;
    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_step(host.handle.clone(), deliberate_input(&host.carrier)),
    )
    .await
    .expect("deliberateStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "deliberate");

    assert_run_mismatch(
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: request.call_id.clone(),
                verdict: absorb_promote_verdict(),
            },
        )
        .await
        .expect_err("a mismatched workflow answer refuses"),
    );

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_answer(
            host.handle.clone(),
            DeliberateAnswerInput {
                call_id: request.call_id,
                verdict: promote_verdict(),
            },
        ),
    )
    .await
    .expect("deliberateAnswer answers within the guard")
    .expect("the pending call is still answerable by its own workflow");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.error.is_none());
    let outcome = finished
        .result
        .expect("a finished deliberation carries its outcome");
    assert_eq!(outcome.outcome, DeliberateOutcomeKind::Settled);
    host.shutdown().await;
}

#[tokio::test]
async fn absorb_pending_answer_during_deliberate_run_refuses_and_keeps_the_pending_call() {
    let host = host().await;
    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_step(host.handle.clone(), deliberate_input(&host.carrier)),
    )
    .await
    .expect("deliberateStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "deliberate");

    assert_run_mismatch(
        MindHandle::absorb_pending_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: request.call_id.clone(),
                verdict: absorb_promote_verdict(),
            },
        )
        .await
        .expect_err("a mismatched workflow answer refuses"),
    );

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_answer(
            host.handle.clone(),
            DeliberateAnswerInput {
                call_id: request.call_id,
                verdict: promote_verdict(),
            },
        ),
    )
    .await
    .expect("deliberateAnswer answers within the guard")
    .expect("the pending call is still answerable by its own workflow");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.error.is_none());
    let outcome = finished
        .result
        .expect("a finished deliberation carries its outcome");
    assert_eq!(outcome.outcome, DeliberateOutcomeKind::Settled);
    host.shutdown().await;
}

#[tokio::test]
async fn consolidate_answer_during_deliberate_run_refuses_and_keeps_the_pending_call() {
    let host = host().await;
    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_step(host.handle.clone(), deliberate_input(&host.carrier)),
    )
    .await
    .expect("deliberateStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "deliberate");

    assert_run_mismatch(
        MindHandle::consolidate_answer(
            host.handle.clone(),
            ConsolidateAnswerInput {
                call_id: request.call_id.clone(),
                verdict: distill_verdict("rec_unused"),
            },
        )
        .await
        .expect_err("a mismatched workflow answer refuses"),
    );

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_answer(
            host.handle.clone(),
            DeliberateAnswerInput {
                call_id: request.call_id,
                verdict: promote_verdict(),
            },
        ),
    )
    .await
    .expect("deliberateAnswer answers within the guard")
    .expect("the pending call is still answerable by its own workflow");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.error.is_none());
    let outcome = finished
        .result
        .expect("a finished deliberation carries its outcome");
    assert_eq!(outcome.outcome, DeliberateOutcomeKind::Settled);
    host.shutdown().await;
}

#[tokio::test]
async fn deliberate_answer_during_consolidate_run_refuses_and_keeps_the_pending_call() {
    let host = host().await;
    let record_id = seed_record(
        &host.handle,
        "consolidate-deliberate-seed",
        "silver birch bark",
    )
    .await;

    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::consolidate_step(
            host.handle.clone(),
            consolidate_input("consolidate-deliberate-1"),
        ),
    )
    .await
    .expect("consolidateStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "consolidate");

    assert_run_mismatch(
        MindHandle::deliberate_answer(
            host.handle.clone(),
            DeliberateAnswerInput {
                call_id: request.call_id.clone(),
                verdict: promote_verdict(),
            },
        )
        .await
        .expect_err("a mismatched workflow answer refuses"),
    );

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::consolidate_answer(
            host.handle.clone(),
            ConsolidateAnswerInput {
                call_id: request.call_id,
                verdict: distill_verdict(&record_id),
            },
        ),
    )
    .await
    .expect("consolidateAnswer answers within the guard")
    .expect("the pending call is still answerable by its own workflow");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.error.is_none());
    let report = finished
        .result
        .expect("a finished consolidate carries its report");
    assert_eq!(report.settled_knowledge_ids.len(), 1);
    assert_eq!(report.items[0].kind, "knowledge_distilled");
    host.shutdown().await;
}
