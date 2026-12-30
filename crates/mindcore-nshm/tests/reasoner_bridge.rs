//! The JS-drivable pull-based reasoner bridge on the default build: `absorbStep`/`absorbAnswer`
//! drive a fresh capture through one reasoner verdict to a committed receipt.

use std::future::Future;
use std::path::Path;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use mindcore_nshm::{
    AbsorbAnswerInput, AbsorbWriteRequest, CreateMindOptions, EnsureSubjectInput, MindHandle,
    MindcoreClient, OpenClientOptions, ReasonerStepKind, WriteOperationKind, WriteReceiptState,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const MIND: &str = "mn_bridge";
const SUBJECT: &str = "subject_one";

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn the_mind_handle_is_send_and_sync() {
    assert_send_sync::<MindHandle>();
}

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

async fn open(root: &Path) -> Instance<MindcoreClient> {
    Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode: None,
        })
        .await
        .expect("the client opens"),
    )
}

async fn host() -> Host {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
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

#[tokio::test]
async fn absorb_step_publishes_the_call_and_answers_the_committed_result() {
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

    assert_eq!(
        step.kind,
        ReasonerStepKind::Needs,
        "first step was {step:?}"
    );
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "absorb");
    assert!(!request.system_prompt.is_empty());
    assert!(request.user_payload.contains("silver birch"));
    assert!(request.output_schema.is_object());
    assert!(step.result.is_none());
    assert!(step.error.is_none());
    let call_id = request.call_id.clone();

    // A concurrent start while one bridged run is active refuses in progress.
    let (code, details) = refused(
        MindHandle::absorb_step(host.handle.clone(), absorb_input("bridge-2", "other"))
            .await
            .expect_err("one active run per handle"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "REASONER_RUN_IN_PROGRESS");

    // A mismatched call id refuses without disturbing the pending call.
    let (code, details) = refused(
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: "call-wrong".to_owned(),
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        )
        .await
        .expect_err("a mismatched call id refuses"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "REASONER_CALL_MISMATCH");

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: call_id.clone(),
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        ),
    )
    .await
    .expect("absorbAnswer answers within the guard")
    .expect("the answered call finishes the run");

    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.request.is_none());
    assert!(finished.error.is_none());
    let result = finished
        .result
        .expect("a finished absorb carries its result");
    assert_eq!(result.receipt.state, WriteReceiptState::Committed);
    assert_eq!(
        result.receipt.provenance.operation,
        WriteOperationKind::MemoryAbsorb
    );
    assert_eq!(result.outcomes.len(), 1);
    // The default policy holds every settlement for human review, so the verdict leaves the
    // candidate pending even though the capture receipt committed.
    assert_eq!(result.outcomes[0].state, "pending");

    // No pending call remains once the run finished.
    let (code, details) = refused(
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        )
        .await
        .expect_err("a finished run holds no pending call"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "NO_PENDING_REASONER_CALL");

    // The original handle's plain no-reasoner absorb still leaves fresh candidates pending;
    // the bridged run wrote only its own key.
    let plain = MindHandle::absorb(host.handle.clone(), absorb_input("plain-1", "birch bark"))
        .await
        .expect("plain absorb succeeds");
    assert_eq!(plain.receipt.state, WriteReceiptState::Committed);
    assert!(
        plain
            .outcomes
            .iter()
            .all(|outcome| outcome.state == "pending"),
        "plain no-reasoner absorb leaves fresh candidates pending"
    );

    host.shutdown().await;
}

#[tokio::test]
async fn closing_the_handle_cancels_an_active_run_and_refuses_later_calls() {
    let host = host().await;
    let step = MindHandle::absorb_step(host.handle.clone(), absorb_input("bridge-close", "text"))
        .await
        .expect("the run publishes its step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let call_id = step.request.expect("a pending call").call_id;

    // Wait for the bridge task to publish its call before closing.
    host.handle.with_mut(|handle| handle.close());

    let (code, details) = refused(
        MindHandle::absorb_step(host.handle.clone(), absorb_input("bridge-closed", "text"))
            .await
            .expect_err("a closed handle refuses a new run"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");

    let (code, details) = refused(
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        )
        .await
        .expect_err("a closed handle refuses an answer"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");

    host.shutdown().await;
}

#[tokio::test]
async fn concurrent_absorb_steps_start_exactly_one_run() {
    let host = host().await;
    let (first, second) = tokio::join!(
        MindHandle::absorb_step(host.handle.clone(), absorb_input("concurrent-a", "redwood")),
        MindHandle::absorb_step(host.handle.clone(), absorb_input("concurrent-b", "birch")),
    );
    let (step, refusal) = match (first, second) {
        (Ok(step), Err(error)) => (step, error),
        (Err(error), Ok(step)) => (step, error),
        other => panic!("expected exactly one accepted concurrent start, got {other:?}"),
    };
    let (code, details) = refused(refusal);
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "REASONER_RUN_IN_PROGRESS");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let call_id = step
        .request
        .expect("the accepted run publishes its call")
        .call_id;
    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        ),
    )
    .await
    .expect("the accepted run answers within the guard")
    .expect("the accepted run finishes");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    host.shutdown().await;
}

#[tokio::test]
async fn consecutive_runs_use_unique_call_ids_and_old_answers_are_refused() {
    let host = host().await;
    let first = MindHandle::absorb_step(host.handle.clone(), absorb_input("unique-a", "elm"))
        .await
        .expect("the first run publishes its step");
    let old_call = first.request.expect("a pending call").call_id;
    let finished = MindHandle::absorb_answer(
        host.handle.clone(),
        AbsorbAnswerInput {
            call_id: old_call.clone(),
            verdict: json!({"action": "promote", "evidence_ids": []}),
        },
    )
    .await
    .expect("the first run answers");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);

    let second = MindHandle::absorb_step(host.handle.clone(), absorb_input("unique-b", "ash"))
        .await
        .expect("the second run publishes its step");
    let new_call = second.request.expect("a pending call").call_id;
    assert_ne!(
        old_call, new_call,
        "a new run must not reuse an old run's call id"
    );

    // A delayed answer naming the old run's call id refuses without consuming the new call.
    let (code, details) = refused(
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: old_call,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        )
        .await
        .expect_err("an old run's answer cannot answer the new run"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "REASONER_CALL_MISMATCH");

    let finished = MindHandle::absorb_answer(
        host.handle.clone(),
        AbsorbAnswerInput {
            call_id: new_call,
            verdict: json!({"action": "promote", "evidence_ids": []}),
        },
    )
    .await
    .expect("the new run's pending call is still answerable");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    host.shutdown().await;
}

#[tokio::test]
async fn dropping_the_first_step_future_cancels_the_run_and_allows_a_new_start() {
    let host = host().await;
    {
        let mut pending = Box::pin(MindHandle::absorb_step(
            host.handle.clone(),
            absorb_input("drop-step", "cedar"),
        ));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(
            matches!(pending.as_mut().poll(&mut cx), Poll::Pending),
            "the first poll awaits its first reasoner step"
        );
        drop(pending);
    }

    let next = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_step(host.handle.clone(), absorb_input("after-drop", "pine")),
    )
    .await
    .expect("a subsequent start answers within the guard")
    .expect("a dropped step future leaves no active run behind");
    assert_eq!(next.kind, ReasonerStepKind::Needs);
    let call_id = next.request.expect("a pending call").call_id;
    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        ),
    )
    .await
    .expect("the new run answers within the guard")
    .expect("the new run finishes");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    host.shutdown().await;
}

#[tokio::test]
async fn dropping_an_answer_future_cancels_the_run_and_allows_a_new_start() {
    let host = host().await;
    let step = MindHandle::absorb_step(host.handle.clone(), absorb_input("drop-answer", "maple"))
        .await
        .expect("the run publishes its step");
    let call_id = step.request.expect("a pending call").call_id;
    {
        let mut pending = Box::pin(MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        ));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(
            matches!(pending.as_mut().poll(&mut cx), Poll::Pending),
            "the first poll awaits the next event"
        );
        drop(pending);
    }

    let next = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_step(
            host.handle.clone(),
            absorb_input("after-drop-answer", "spruce"),
        ),
    )
    .await
    .expect("a subsequent start answers within the guard")
    .expect("a dropped answer future leaves no active run behind");
    assert_eq!(next.kind, ReasonerStepKind::Needs);
    let next_call = next.request.expect("a pending call").call_id;
    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: next_call,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        ),
    )
    .await
    .expect("the new run answers within the guard")
    .expect("the new run finishes");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    host.shutdown().await;
}

#[tokio::test]
async fn closing_the_client_cancels_a_pending_reasoner_call_and_refuses_the_handle() {
    let Host {
        _dir,
        client,
        handle,
    } = host().await;
    let step = MindHandle::absorb_step(handle.clone(), absorb_input("client-close", "willow"))
        .await
        .expect("the run publishes its step");
    let call_id = step.request.expect("a pending call").call_id;

    tokio::time::timeout(
        Duration::from_secs(5),
        MindcoreClient::close(client.clone()),
    )
    .await
    .expect("client close is bounded while a bridge awaits a verdict")
    .expect("the client closes");

    let (code, details) = refused(
        MindHandle::absorb_answer(
            handle.clone(),
            AbsorbAnswerInput {
                call_id,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        )
        .await
        .expect_err("a client-closed handle refuses its pending answer"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");

    let (code, details) = refused(
        MindHandle::absorb_step(handle.clone(), absorb_input("client-closed", "yew"))
            .await
            .expect_err("a client-closed handle refuses a new run"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");
    drop(handle);
    drop(client);
}
