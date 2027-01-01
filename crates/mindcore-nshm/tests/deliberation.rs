#![cfg(feature = "deliberation")]
//! The feature-gated `deliberate` export: Rust provider injection through `set_providers` and
//! the settled, needs_review and lens-refused branches, all over one temporary authority root.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use mindcore_nshm::{
    AbsorbPendingInput, CaptureWriteRequest, CreateMindOptions, DeliberateAnswerInput,
    DeliberateEvidenceInput, DeliberateInput, DeliberateOutcomeKind, EnsureSubjectInput,
    MindHandle, MindcoreClient, OpenClientOptions, PromptExtensionInput, ReasonerStepKind,
    SettlementPolicyKind,
};
use mindcore_runtime::{
    CognitiveTaskKind, DomainLens, LensOutput, PolicyDecision, PolicyHook, ProposalDraft, Reasoner,
    Recommendation, SettlementDraft, SpiError, StructuredReasonRequest,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::{Value, json};
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const MIND: &str = "mn_q09";

/// One open client and the Mind id its fixture created.
struct Host {
    _dir: TempDir,
    client: Instance<MindcoreClient>,
}

impl Host {
    /// Awaits the client's worker exit before the temporary root drops, so the process claim is
    /// released while the fixture is still alive.
    async fn shutdown(self) {
        MindcoreClient::close(self.client.clone())
            .await
            .expect("fixture close releases its process claim");
    }
}

async fn host() -> (Host, String) {
    host_with(None, None).await
}

async fn host_with(
    settlement_policy: Option<SettlementPolicyKind>,
    prompt_extensions: Option<Vec<PromptExtensionInput>>,
) -> (Host, String) {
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
            settlement_policy,
            prompt_extensions,
        })
        .await
        .expect("the client opens"),
    );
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
    (Host { _dir: dir, client }, carrier)
}

async fn open_handle(client: &Instance<MindcoreClient>) -> Instance<MindHandle> {
    Instance::new(
        MindcoreClient::open_mind(client.clone(), MIND.to_owned())
            .await
            .expect("the handle opens"),
    )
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

/// A reasoner that answers every absorb call with one verdict and records the composed prompt.
struct AbsorbReasoner {
    verdict: Value,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Reasoner for AbsorbReasoner {
    fn reason_structured<'life0, 'life1, 'async_trait>(
        &'life0 self,
        request: StructuredReasonRequest<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        assert_eq!(request.task_kind, CognitiveTaskKind::Absorb);
        self.prompts
            .lock()
            .expect("prompt log")
            .push(request.system_prompt.to_owned());
        let verdict = self.verdict.clone();
        Box::pin(async move { Ok(verdict) })
    }
}

fn absorb_promote_verdict() -> Value {
    json!({"action": "promote", "evidence_ids": []})
}

struct FixedReasoner {
    verdict: Value,
}

impl Reasoner for FixedReasoner {
    fn reason_structured<'life0, 'life1, 'async_trait>(
        &'life0 self,
        request: StructuredReasonRequest<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            assert_eq!(request.task_kind, CognitiveTaskKind::Deliberate);
            Ok(self.verdict.clone())
        })
    }
}

/// A reasoner whose call never answers, flagging the first poll of its future.
struct PendingReasoner {
    started: Arc<AtomicBool>,
}

impl Reasoner for PendingReasoner {
    fn reason_structured<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _request: StructuredReasonRequest<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let started = Arc::clone(&self.started);
        Box::pin(async move {
            started.store(true, Ordering::SeqCst);
            std::future::pending().await
        })
    }
}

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

struct HoldingPolicy;

impl PolicyHook for HoldingPolicy {
    fn evaluate_settlement<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _draft: SettlementDraft<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<PolicyDecision, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            Ok(PolicyDecision::RequireHumanReview {
                reason: "a human must read this one".to_owned(),
            })
        })
    }
}

struct RejectingPolicy;

impl PolicyHook for RejectingPolicy {
    fn evaluate_settlement<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _draft: SettlementDraft<'life1>,
    ) -> Pin<Box<dyn Future<Output = Result<PolicyDecision, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            Ok(PolicyDecision::Reject {
                reason: "the policy refuses this settlement".to_owned(),
            })
        })
    }
}

struct RefusingLens {
    consulted: Arc<AtomicBool>,
}

impl DomainLens for RefusingLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "an engineering evaluator",
            salience_criteria: "test and CI evidence",
            evidence_bar: "reproducible on the head commit",
            redlines: &["never promote an unverified observation to a belief"],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        self.consulted.store(true, Ordering::SeqCst);
        let ProposalDraft::Cognition { recommendation, .. } = draft else {
            panic!("a deliberate proposal is a cognition draft");
        };
        let Recommendation::Promote { target_kind } = recommendation else {
            panic!("expected a promotion");
        };
        assert_eq!(*target_kind, "belief");
        Err("the lens refuses this promotion".to_owned())
    }
}

/// The code, message and details of one structured refusal.
fn refusal(error: JsError) -> (String, String, JsonValue) {
    let JsError::Fields(fields) = error else {
        panic!("expected a structured refusal, got {error:?}");
    };
    let mut code = None;
    let mut details = JsonValue::Null;
    for (name, value) in &fields.fields {
        match *name {
            "code" => code = value.as_str().map(str::to_owned),
            "details" => details = value.clone(),
            _ => {}
        }
    }
    (code.expect("a refusal code"), fields.message, details)
}

#[tokio::test]
async fn deliberate_step_answers_one_promotion_to_a_settled_outcome() {
    let (host, carrier) = host().await;
    host.client
        .with_mut(|client| client.set_providers(None, Some(Arc::new(AutoPolicy)), None));
    let handle = open_handle(&host.client).await;

    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_step(handle.clone(), deliberate_input(&carrier)),
    )
    .await
    .expect("deliberateStep answers within the guard")
    .expect("the first step is a needs step");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let request = step.request.expect("a needs step carries its call");
    assert_eq!(request.task_kind, "deliberate");
    let call_id = request.call_id.clone();

    let (code, _, details) = refusal(
        MindHandle::deliberate_answer(
            handle.clone(),
            DeliberateAnswerInput {
                call_id: "call-wrong".to_owned(),
                verdict: promote_verdict(),
            },
        )
        .await
        .expect_err("a mismatched call id refuses"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "REASONER_CALL_MISMATCH");

    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_answer(
            handle.clone(),
            DeliberateAnswerInput {
                call_id,
                verdict: promote_verdict(),
            },
        ),
    )
    .await
    .expect("deliberateAnswer answers within the guard")
    .expect("the answered call finishes the run");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    assert!(finished.error.is_none());
    let outcome = finished
        .result
        .expect("a finished deliberation carries its outcome");
    assert_eq!(outcome.outcome, DeliberateOutcomeKind::Settled);
    assert!(outcome.record.is_some());
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds")
        .expect("a settled record exists");
    assert_eq!(cognition.records.len(), 1);

    // A finished run leaves no active bridge slot, so a fresh run starts cleanly and answers its
    // validation refusal as a finished step.
    let invalid = MindHandle::deliberate_step(
        handle.clone(),
        DeliberateInput {
            timeout_ms: 0,
            ..deliberate_input(&carrier)
        },
    )
    .await
    .expect("an invalid input still answers a finished step");
    assert_eq!(invalid.kind, ReasonerStepKind::Finished);
    let error = invalid.error.expect("a validation refusal is bounded");
    assert_eq!(error.code, mindcore_nshm::SpokeRejectCode::InvalidInput);
    assert_eq!(
        error
            .details
            .as_ref()
            .and_then(|details| details.get("reason")),
        Some(&json!("TIMEOUT_INVALID"))
    );

    host.shutdown().await;
}

#[tokio::test]
async fn a_deliberate_step_deadline_finishes_with_a_bounded_refusal() {
    let (host, carrier) = host().await;
    host.client
        .with_mut(|client| client.set_providers(None, Some(Arc::new(AutoPolicy)), None));
    let handle = open_handle(&host.client).await;
    let mut input = deliberate_input(&carrier);
    input.timeout_ms = 50;

    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_step(handle.clone(), input),
    )
    .await
    .expect("deliberateStep answers within the guard")
    .expect("the run publishes its pending call");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let call_id = step.request.expect("a pending call").call_id;

    // Leaving the call unanswered lets the runtime deadline drop the reasoner future; the
    // bridge finishes with a bounded refusal and wakes the next answer waiter.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let finished = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_answer(
            handle.clone(),
            DeliberateAnswerInput {
                call_id,
                verdict: promote_verdict(),
            },
        ),
    )
    .await
    .expect("the deadline wakes the waiter within the guard")
    .expect("the cancelled run answers a finished step");
    assert_eq!(finished.kind, ReasonerStepKind::Finished);
    let error = finished.error.expect("a timeout finishes with a refusal");
    assert_eq!(error.code, mindcore_nshm::SpokeRejectCode::InternalError);
    assert_eq!(
        error
            .details
            .as_ref()
            .and_then(|details| details.get("kind")),
        Some(&json!("deadline_exceeded"))
    );

    // The handle holds no active run after the cancellation.
    let (_, _, details) = refusal(
        MindHandle::deliberate_answer(
            handle.clone(),
            DeliberateAnswerInput {
                call_id: "call-gone".to_owned(),
                verdict: promote_verdict(),
            },
        )
        .await
        .expect_err("the cancelled run holds no pending call"),
    );
    assert_eq!(details["reason"], "NO_PENDING_REASONER_CALL");
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds");
    assert!(
        cognition.is_none(),
        "a timed-out deliberation writes nothing"
    );
    host.shutdown().await;
}

#[tokio::test]
async fn a_timed_out_call_accepts_a_late_answer_only_once() {
    let (host, carrier) = host().await;
    host.client
        .with_mut(|client| client.set_providers(None, Some(Arc::new(AutoPolicy)), None));
    let handle = open_handle(&host.client).await;
    let mut input = deliberate_input(&carrier);
    input.timeout_ms = 50;

    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_step(handle.clone(), input),
    )
    .await
    .expect("deliberateStep answers within the guard")
    .expect("the run publishes its pending call");
    let call_id = step.request.expect("a pending call").call_id;

    tokio::time::sleep(Duration::from_millis(300)).await;
    let first = MindHandle::deliberate_answer(
        handle.clone(),
        DeliberateAnswerInput {
            call_id: call_id.clone(),
            verdict: promote_verdict(),
        },
    )
    .await
    .expect("the first late answer observes the finished refusal");
    assert_eq!(first.kind, ReasonerStepKind::Finished);
    let error = first.error.expect("a timeout finishes with a refusal");
    assert_eq!(
        error
            .details
            .as_ref()
            .and_then(|details| details.get("kind")),
        Some(&json!("deadline_exceeded"))
    );

    let (_, _, details) = refusal(
        MindHandle::deliberate_answer(
            handle.clone(),
            DeliberateAnswerInput {
                call_id,
                verdict: promote_verdict(),
            },
        )
        .await
        .expect_err("a repeated late answer refuses"),
    );
    assert_eq!(details["reason"], "NO_PENDING_REASONER_CALL");
    host.shutdown().await;
}

#[tokio::test]
async fn dropping_deliberate_step_and_answer_futures_cancels_and_allows_a_new_start() {
    let (host, carrier) = host().await;
    host.client
        .with_mut(|client| client.set_providers(None, Some(Arc::new(AutoPolicy)), None));
    let handle = open_handle(&host.client).await;

    {
        let mut pending = Box::pin(MindHandle::deliberate_step(
            handle.clone(),
            deliberate_input(&carrier),
        ));
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(
            matches!(pending.as_mut().poll(&mut cx), Poll::Pending),
            "the first poll awaits the first reasoner step"
        );
        drop(pending);
    }

    let step = tokio::time::timeout(
        Duration::from_secs(5),
        MindHandle::deliberate_step(handle.clone(), deliberate_input(&carrier)),
    )
    .await
    .expect("a subsequent start answers within the guard")
    .expect("a dropped step future leaves no active run behind");
    assert_eq!(step.kind, ReasonerStepKind::Needs);
    let call_id = step.request.expect("a pending call").call_id;
    {
        let mut pending = Box::pin(MindHandle::deliberate_answer(
            handle.clone(),
            DeliberateAnswerInput {
                call_id,
                verdict: promote_verdict(),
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
        MindHandle::deliberate_step(handle.clone(), deliberate_input(&carrier)),
    )
    .await
    .expect("a start after a dropped answer answers within the guard")
    .expect("a dropped answer future leaves no active run behind");
    assert_eq!(next.kind, ReasonerStepKind::Needs);
    host.shutdown().await;
}

#[tokio::test]
async fn providers_settle_a_deliberation_and_commit_the_record() {
    let (host, carrier) = host().await;
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(FixedReasoner {
                verdict: promote_verdict(),
            })),
            Some(Arc::new(AutoPolicy)),
            None,
        )
    });
    let handle = open_handle(&host.client).await;

    let outcome = MindHandle::deliberate(handle.clone(), deliberate_input(&carrier))
        .await
        .expect("the verdict settles");

    assert_eq!(outcome.outcome, DeliberateOutcomeKind::Settled);
    assert!(
        outcome.record.is_some(),
        "a settled verdict carries its record"
    );
    assert!(outcome.draft.is_none());
    assert!(
        outcome
            .mind_state_version
            .is_some_and(|version| version >= 1)
    );
    assert_eq!(
        outcome.judgment["judgment_kind"],
        json!("mindcore:deliberate")
    );
    assert_eq!(
        outcome.judgment["verdict"]["outcome"],
        json!("mindcore:settled")
    );

    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds")
        .expect("a settled record exists");
    assert_eq!(
        cognition.records.len(),
        1,
        "the one settled cognition record"
    );
    host.shutdown().await;
}

#[tokio::test]
async fn a_holding_policy_returns_needs_review_without_writing() {
    let (host, carrier) = host().await;
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(FixedReasoner {
                verdict: promote_verdict(),
            })),
            Some(Arc::new(HoldingPolicy)),
            None,
        )
    });
    let handle = open_handle(&host.client).await;

    let outcome = MindHandle::deliberate(handle.clone(), deliberate_input(&carrier))
        .await
        .expect("the verdict is held for review");

    assert_eq!(outcome.outcome, DeliberateOutcomeKind::NeedsReview);
    assert!(outcome.draft.is_some(), "a held verdict carries its draft");
    assert!(outcome.record.is_none());
    assert_eq!(outcome.mind_state_version, None);
    assert_eq!(
        outcome.judgment["verdict"]["outcome"],
        json!("mindcore:needs_review")
    );
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds");
    assert!(cognition.is_none(), "needs_review writes nothing");
    host.shutdown().await;
}

#[tokio::test]
async fn an_injected_lens_is_consulted_and_its_rejection_surfaces() {
    let (host, carrier) = host().await;
    let consulted = Arc::new(AtomicBool::new(false));
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(FixedReasoner {
                verdict: promote_verdict(),
            })),
            Some(Arc::new(AutoPolicy)),
            Some(Arc::new(RefusingLens {
                consulted: Arc::clone(&consulted),
            })),
        )
    });
    let handle = open_handle(&host.client).await;

    let error = MindHandle::deliberate(handle.clone(), deliberate_input(&carrier))
        .await
        .expect_err("the lens refuses the promotion");
    assert!(consulted.load(Ordering::SeqCst), "the lens was consulted");
    let (code, _, details) = refusal(error);
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["kind"], json!("policy_rejected"));
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds");
    assert!(cognition.is_none(), "a lens refusal writes nothing");
    host.shutdown().await;
}

#[tokio::test]
async fn a_pending_reasoner_hits_the_deadline_without_writing() {
    let (host, carrier) = host().await;
    let started = Arc::new(AtomicBool::new(false));
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(PendingReasoner {
                started: Arc::clone(&started),
            })),
            Some(Arc::new(AutoPolicy)),
            None,
        )
    });
    let handle = open_handle(&host.client).await;
    let mut input = deliberate_input(&carrier);
    input.timeout_ms = 50;

    let error = tokio::time::timeout(
        Duration::from_secs(2),
        MindHandle::deliberate(handle.clone(), input),
    )
    .await
    .expect("the deadline fires within the guard")
    .expect_err("the pending reasoner exceeds the deadline");
    assert!(
        started.load(Ordering::SeqCst),
        "the deadline cut off a reasoner that was actually polled"
    );
    let (code, _, details) = refusal(error);
    assert_eq!(code, "INTERNAL_ERROR");
    assert_eq!(details["kind"], json!("deadline_exceeded"));
    assert_eq!(details["retry_class"], json!("retryable"));
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds");
    assert!(cognition.is_none(), "a deadline writes no record");
    host.shutdown().await;
}

#[tokio::test]
async fn dropping_an_in_flight_deliberation_leaves_no_record() {
    let (host, carrier) = host().await;
    let started = Arc::new(AtomicBool::new(false));
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(PendingReasoner {
                started: Arc::clone(&started),
            })),
            Some(Arc::new(AutoPolicy)),
            None,
        )
    });
    let handle = open_handle(&host.client).await;
    let mut attempt = Box::pin(MindHandle::deliberate(
        handle.clone(),
        deliberate_input(&carrier),
    ));

    tokio::time::timeout(Duration::from_secs(2), async {
        while !started.load(Ordering::SeqCst) {
            let done = std::future::poll_fn(|cx| match attempt.as_mut().poll(cx) {
                Poll::Pending => Poll::Ready(false),
                Poll::Ready(_) => Poll::Ready(true),
            })
            .await;
            assert!(!done, "the pending reasoner never resolves");
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the reasoner call starts within the guard");
    drop(attempt);

    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds");
    assert!(
        cognition.is_none(),
        "a cancelled deliberation writes no record"
    );
    host.shutdown().await;
}

#[tokio::test]
async fn a_missing_reasoner_is_refused_as_unavailable() {
    let (host, carrier) = host().await;
    let handle = open_handle(&host.client).await;

    let error = MindHandle::deliberate(handle.clone(), deliberate_input(&carrier))
        .await
        .expect_err("no reasoner was injected");
    let (code, _, details) = refusal(error);
    assert_eq!(code, "INTERNAL_ERROR");
    assert_eq!(details["kind"], json!("reasoner_unavailable"));
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds");
    assert!(
        cognition.is_none(),
        "an unavailable reasoner writes nothing"
    );
    host.shutdown().await;
}

#[tokio::test]
async fn a_rejecting_policy_refuses_without_writing() {
    let (host, carrier) = host().await;
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(FixedReasoner {
                verdict: promote_verdict(),
            })),
            Some(Arc::new(RejectingPolicy)),
            None,
        )
    });
    let handle = open_handle(&host.client).await;

    let error = MindHandle::deliberate(handle.clone(), deliberate_input(&carrier))
        .await
        .expect_err("the policy rejects the settlement");
    let (code, _, details) = refusal(error);
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["kind"], json!("policy_rejected"));
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds");
    assert!(cognition.is_none(), "a policy rejection writes nothing");
    host.shutdown().await;
}

#[tokio::test]
async fn a_none_recommendation_returns_no_change_without_writing() {
    let (host, carrier) = host().await;
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(FixedReasoner {
                verdict: json!({
                    "recommendation": { "kind": "none" },
                    "rationale": "the evidence says nothing new",
                    "evidence_ids": ["ev_test"],
                    "record_ids": []
                }),
            })),
            Some(Arc::new(AutoPolicy)),
            None,
        )
    });
    let handle = open_handle(&host.client).await;

    let outcome = MindHandle::deliberate(handle.clone(), deliberate_input(&carrier))
        .await
        .expect("a none recommendation is not a refusal");

    assert_eq!(outcome.outcome, DeliberateOutcomeKind::NoChange);
    assert!(outcome.record.is_none());
    assert!(outcome.draft.is_none());
    assert_eq!(outcome.mind_state_version, None);
    assert_eq!(
        outcome.judgment["verdict"]["outcome"],
        json!("mindcore:no_change")
    );
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read succeeds");
    assert!(cognition.is_none(), "no_change writes nothing");
    host.shutdown().await;
}

async fn seed_subject_and_capture(handle: &Instance<MindHandle>, key: &str, text: &str) -> String {
    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: "subject_one".to_owned(),
        },
    )
    .await
    .expect("the subject registers");
    let captured = MindHandle::capture(
        handle.clone(),
        CaptureWriteRequest {
            idempotency_key: key.to_owned(),
            subject: "subject_one".to_owned(),
            text: text.to_owned(),
            context: None,
            kind_hint: None,
            extensions: Some(json!({
                "mindcore": {
                    "source_id": format!("docs/{key}"),
                    "quote_span": { "start": 0, "end": text.len() },
                }
            })),
        },
    )
    .await
    .expect("the capture succeeds");
    assert_eq!(captured.candidate_ids.len(), 1);
    captured.candidate_ids[0].clone()
}

#[tokio::test]
async fn direct_absorb_pending_settles_with_the_bound_reasoner_and_prompt_extensions() {
    let (host, _) = host_with(
        None,
        Some(vec![PromptExtensionInput {
            id: "acme.guide".to_owned(),
            title: "Acme guide".to_owned(),
            content: "DIRECT_EXTENSION_MARKER".to_owned(),
            task_kinds: Some(vec![mindcore_nshm::CognitiveTaskKind::Absorb]),
        }]),
    )
    .await;
    let prompts = Arc::new(Mutex::new(Vec::new()));
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(AbsorbReasoner {
                verdict: absorb_promote_verdict(),
                prompts: Arc::clone(&prompts),
            })),
            None,
            None,
        )
    });
    let handle = open_handle(&host.client).await;
    let candidate_id = seed_subject_and_capture(&handle, "direct-pending", "silver birch").await;

    let report = MindHandle::absorb_pending(
        handle.clone(),
        AbsorbPendingInput {
            idempotency_key: "direct-sweep".to_owned(),
            subject: "subject_one".to_owned(),
            context: None,
            max_candidates: None,
            cursor: None,
            skip_escalated: None,
        },
    )
    .await
    .expect("direct absorbPending succeeds with a bound reasoner");
    assert!(!report.has_more);
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].candidate_id, candidate_id);
    assert_eq!(report.items[0].outcome.state, "settled");
    assert_eq!(report.items[0].outcome.record_ids.len(), 1);
    assert!(report.items[0].escalation.is_none());
    let recorded = prompts.lock().expect("prompt log").clone();
    assert!(
        recorded.iter().any(|prompt| {
            prompt.contains("[acme.guide]") && prompt.contains("DIRECT_EXTENSION_MARKER")
        }),
        "absorb prompt must carry the Layer 3 extension: {recorded:?}"
    );
    drop(handle);
    host.shutdown().await;
}

#[tokio::test]
async fn explicit_rust_settlement_policy_wins_over_the_open_option() {
    let (host, _) = host_with(Some(SettlementPolicyKind::HumanReview), None).await;
    host.client.with_mut(|client| {
        client.set_providers(
            Some(Arc::new(AbsorbReasoner {
                verdict: absorb_promote_verdict(),
                prompts: Arc::new(Mutex::new(Vec::new())),
            })),
            Some(Arc::new(AutoPolicy)),
            None,
        )
    });
    let handle = open_handle(&host.client).await;
    let candidate_id = seed_subject_and_capture(&handle, "rust-policy", "red alder").await;

    let report = MindHandle::absorb_pending(
        handle.clone(),
        AbsorbPendingInput {
            idempotency_key: "rust-policy-sweep".to_owned(),
            subject: "subject_one".to_owned(),
            context: None,
            max_candidates: None,
            cursor: None,
            skip_escalated: None,
        },
    )
    .await
    .expect("direct absorbPending succeeds under the explicit policy");
    assert_eq!(report.items.len(), 1);
    assert_eq!(report.items[0].candidate_id, candidate_id);
    assert_eq!(
        report.items[0].outcome.state, "settled",
        "explicit Rust policy must win over the open human_review option"
    );
    drop(handle);
    host.shutdown().await;
}
