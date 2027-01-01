//! The JS-drivable pull-based reasoner bridge on the default build: `absorbStep`/`absorbAnswer`
//! drive a fresh capture through one reasoner verdict to a committed receipt.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::Path;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use mindcore_nshm::{
    AbsorbAnswerInput, AbsorbPendingInput, AbsorbWriteRequest, CognitiveTaskKind,
    CreateMindOptions, EnsureSubjectInput, MindHandle, MindcoreClient, OpenClientOptions,
    PromptExtensionInput, ReasonerStepKind, SettlementPolicyKind, SpokeRejectCode,
    WriteOperationKind, WriteReceiptState,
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

async fn open_with(
    root: &Path,
    settlement_policy: Option<SettlementPolicyKind>,
    prompt_extensions: Option<Vec<PromptExtensionInput>>,
) -> Instance<MindcoreClient> {
    Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode: None,
            settlement_policy,
            prompt_extensions,
        })
        .await
        .expect("the client opens"),
    )
}

async fn host() -> Host {
    host_with(None, None).await
}

async fn host_with(
    settlement_policy: Option<SettlementPolicyKind>,
    prompt_extensions: Option<Vec<PromptExtensionInput>>,
) -> Host {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open_with(&root, settlement_policy, prompt_extensions).await;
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
    // The default BoundedAutoPolicy auto-settles via pure-SQLite atomic settlement.
    assert_eq!(result.outcomes[0].state, "settled");
    assert_eq!(result.outcomes[0].record_ids.len(), 1);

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

#[tokio::test]
async fn human_review_settlement_policy_holds_the_answered_candidate_pending() {
    let host = host_with(Some(SettlementPolicyKind::HumanReview), None).await;
    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_step(host.handle.clone(), absorb_input("human-1", "oak")),
    )
    .await
    .expect("absorbStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let call_id = step.request.expect("a needs step carries its call").call_id;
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
    .expect("absorbAnswer answers within the guard")
    .expect("the answered call finishes the run");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    let result = finished
        .result
        .expect("a finished absorb carries its result");
    assert_eq!(result.outcomes.len(), 1);
    assert_eq!(result.outcomes[0].state, "pending");
    assert!(result.outcomes[0].record_ids.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn prompt_extensions_reach_the_bridged_prompt() {
    let host = host_with(
        None,
        Some(vec![PromptExtensionInput {
            id: "acme.guide".to_owned(),
            title: "Acme guide".to_owned(),
            content: "EXTENSION_MARKER_ACME".to_owned(),
            task_kinds: Some(vec![CognitiveTaskKind::Absorb]),
        }]),
    )
    .await;
    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_step(host.handle.clone(), absorb_input("ext-1", "cedar")),
    )
    .await
    .expect("absorbStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "absorb");
    assert!(request.system_prompt.contains("[acme.guide]"));
    assert!(request.system_prompt.contains("EXTENSION_MARKER_ACME"));
    let finished = MindHandle::absorb_answer(
        host.handle.clone(),
        AbsorbAnswerInput {
            call_id: request.call_id,
            verdict: json!({"action": "promote", "evidence_ids": []}),
        },
    )
    .await
    .expect("the answered call finishes the run");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    host.shutdown().await;
}

#[tokio::test]
async fn invalid_prompt_extensions_refuse_at_open_before_the_authority_root_is_created() {
    let extension = |id: &str, title: &str, content: &str| PromptExtensionInput {
        id: id.to_owned(),
        title: title.to_owned(),
        content: content.to_owned(),
        task_kinds: None,
    };
    let cases: Vec<(&str, Vec<PromptExtensionInput>, &str)> = vec![
        (
            "empty-id",
            vec![extension(" ", "Title", "content")],
            "prompt extension id must not be empty",
        ),
        (
            "reserved",
            vec![extension("MindCore.evil", "Reserved", "content")],
            "prompt extension id 'MindCore.evil' uses reserved prefix 'mindcore.'",
        ),
        (
            "empty-title",
            vec![extension("acme.title", " ", "content")],
            "prompt extension 'acme.title' title must not be empty",
        ),
        (
            "empty-content",
            vec![extension("acme.empty", "Empty", " ")],
            "prompt extension 'acme.empty' content must not be empty",
        ),
        (
            "duplicate",
            vec![
                extension("acme.dup", "One", "first"),
                extension("acme.dup", "Two", "second"),
            ],
            "duplicate prompt extension id 'acme.dup'",
        ),
    ];
    for (name, extensions, expected_message) in cases {
        let dir = TempDir::new().expect("a temporary root");
        let root = dir.path().join("authority");
        let error = MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode: None,
            settlement_policy: None,
            prompt_extensions: Some(extensions),
        })
        .await
        .expect_err("invalid prompt extensions refuse at open");
        let JsError::Fields(fields) = error else {
            panic!("expected a structured refusal, got {error:?}");
        };
        let code = fields
            .field("code")
            .and_then(JsonValue::as_str)
            .expect("a refusal code");
        assert_eq!(code, "INVALID_INPUT", "{name}");
        assert_eq!(fields.message, expected_message, "{name}");
        let details = fields.field("details").cloned().unwrap_or(JsonValue::Null);
        assert_eq!(details["reason"], "PROMPT_EXTENSION_INVALID", "{name}");
        assert_eq!(details["retry_class"], "terminal", "{name}");
        assert!(
            !root.exists(),
            "{name}: a refused open must not create the authority root"
        );
    }
}

#[tokio::test]
async fn absorb_pending_step_reports_items_has_more_and_escalation() {
    let host = host().await;
    let first = MindHandle::absorb(host.handle.clone(), absorb_input("pending-a", "hazel"))
        .await
        .expect("plain absorb leaves pending candidates");
    let second = MindHandle::absorb(host.handle.clone(), absorb_input("pending-b", "rowan"))
        .await
        .expect("plain absorb leaves pending candidates");
    assert_eq!(first.outcomes[0].state, "pending");
    assert_eq!(second.outcomes[0].state, "pending");
    let pending: BTreeSet<String> = [first, second]
        .into_iter()
        .flat_map(|written| {
            written
                .outcomes
                .into_iter()
                .map(|outcome| outcome.candidate_id)
        })
        .collect();
    assert_eq!(pending.len(), 2);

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
    assert_eq!(request.task_kind, "absorb");
    let (code, details) = refused(
        MindHandle::absorb_pending_step(
            host.handle.clone(),
            AbsorbPendingInput {
                idempotency_key: "sweep-1-active".to_owned(),
                subject: SUBJECT.to_owned(),
                context: None,
                max_candidates: None,
                cursor: None,
                skip_escalated: None,
            },
        )
        .await
        .expect_err("one active bridged run per handle"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "REASONER_RUN_IN_PROGRESS");

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_pending_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: request.call_id,
                verdict: json!({"action": "promote", "evidence_ids": []}),
            },
        ),
    )
    .await
    .expect("absorbPendingAnswer answers within the guard")
    .expect("the answered call finishes the run");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    let report = finished
        .result
        .expect("a finished sweep carries its report");
    assert!(report.has_more, "one of two pending candidates remains");
    assert_eq!(report.items.len(), 1);
    let settled = &report.items[0];
    assert!(pending.contains(&settled.candidate_id));
    assert_eq!(settled.outcome.state, "settled");
    assert_eq!(settled.outcome.record_ids.len(), 1);
    assert!(settled.escalation.is_none());
    let cited_id = settled.outcome.record_ids[0].clone();
    let remaining = pending
        .iter()
        .find(|candidate| **candidate != settled.candidate_id)
        .expect("the second pending candidate");

    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_pending_step(
            host.handle.clone(),
            AbsorbPendingInput {
                idempotency_key: "sweep-2".to_owned(),
                subject: SUBJECT.to_owned(),
                context: None,
                max_candidates: None,
                cursor: None,
                skip_escalated: None,
            },
        ),
    )
    .await
    .expect("absorbPendingStep answers within the guard")
    .expect("the second step is a needs step");
    let request = step.request.expect("a needs step carries its call");
    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::absorb_pending_answer(
            host.handle.clone(),
            AbsorbAnswerInput {
                call_id: request.call_id,
                verdict: json!({
                    "action": "escalate",
                    "rationale": "contradicts the kept record",
                    "evidence_ids": [cited_id],
                }),
            },
        ),
    )
    .await
    .expect("absorbPendingAnswer answers within the guard")
    .expect("the answered call finishes the run");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    let report = finished
        .result
        .expect("a finished sweep carries its report");
    assert!(!report.has_more);
    assert_eq!(report.items.len(), 1);
    let escalated = &report.items[0];
    assert_eq!(escalated.candidate_id, *remaining);
    assert_eq!(escalated.outcome.state, "pending");
    let escalation = escalated.escalation.as_ref().expect("an escalation view");
    assert_eq!(escalation.candidate_id, *remaining);
    assert_eq!(escalation.rationale, "contradicts the kept record");
    assert_eq!(escalation.cited_record_ids, vec![cited_id]);
    host.shutdown().await;
}

#[tokio::test]
async fn absorb_pending_rejects_out_of_range_bounds_and_direct_calls_without_a_reasoner() {
    let host = host().await;
    for (key, max_candidates) in [("bad-zero", Some(0)), ("bad-high", Some(257))] {
        let step = tokio::time::timeout(
            Duration::from_secs(5),
            MindHandle::absorb_pending_step(
                host.handle.clone(),
                AbsorbPendingInput {
                    idempotency_key: key.to_owned(),
                    subject: SUBJECT.to_owned(),
                    context: None,
                    max_candidates,
                    cursor: None,
                    skip_escalated: None,
                },
            ),
        )
        .await
        .expect("absorbPendingStep answers within the guard")
        .expect("an out-of-range bound finishes with a refusal");
        assert_eq!(step.kind, ReasonerStepKind::Finished);
        let error = step.error.expect("an out-of-range bound refuses");
        assert_eq!(error.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            error
                .details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(JsonValue::as_str),
            Some("MAX_CANDIDATES_INVALID")
        );
    }

    let (code, details) = refused(
        MindHandle::absorb_pending(
            host.handle.clone(),
            AbsorbPendingInput {
                idempotency_key: "direct-no-provider".to_owned(),
                subject: SUBJECT.to_owned(),
                context: None,
                max_candidates: None,
                cursor: None,
                skip_escalated: None,
            },
        )
        .await
        .expect_err("direct absorbPending needs a Rust reasoner provider"),
    );
    assert_eq!(code, "INTERNAL_ERROR");
    assert_eq!(details["kind"], "reasoner_unavailable");
    host.shutdown().await;
}
