//! Mismatched `*Answer` methods must refuse before consuming the active bridged run's pending
//! reasoner call: every answer method verifies the active run's `RunKind` first.

use std::path::Path;
use std::time::Duration;

use mindcore_nshm::{
    AbsorbAnswerInput, AbsorbPendingInput, AbsorbWriteRequest, CreateMindOptions,
    EnsureSubjectInput, MindHandle, MindcoreClient, OpenClientOptions, ReasonerStepKind,
    WriteReceiptState,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const MIND: &str = "mn_run_kind_guard";
const SUBJECT: &str = "subject_one";

struct Host {
    _dir: TempDir,
    client: Instance<MindcoreClient>,
    handle: Instance<MindHandle>,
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
    let client = open_with(&root).await;
    MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some(MIND.to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("the Mind is created");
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
    }
}

async fn open_with(root: &Path) -> Instance<MindcoreClient> {
    Instance::new(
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
    )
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

fn promote_verdict() -> JsonValue {
    json!({"action": "promote", "evidence_ids": []})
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
async fn absorb_answer_during_absorb_pending_run_refuses_and_keeps_the_pending_call() {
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
            },
        ),
    )
    .await
    .expect("absorbPendingStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "absorb");

    assert_run_mismatch(
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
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
                verdict: promote_verdict(),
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
async fn absorb_pending_answer_during_absorb_run_refuses_and_keeps_the_pending_call() {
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
        MindHandle::absorb_pending_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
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
                verdict: promote_verdict(),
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
    assert_eq!(result.receipt.state, WriteReceiptState::Committed);
    assert_eq!(result.outcomes[0].state, "settled");
    host.shutdown().await;
}
