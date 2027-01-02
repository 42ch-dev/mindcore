//! A runtime-only host on a bare executor: no Tokio, no ambient runtime, no SPI import.
//!
//! The consumer implements the six public host types and a mock workflow binding using only
//! `mindcore-runtime` re-exports, then drives a pending reasoner until the 25 ms deadline.
//!
//! The store journey in the same file opens, writes, reads, closes and reopens a default-feature
//! `MindStore` on the same bare loop: a host needs no ambient runtime to own its connection.

use std::any::Any;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mindcore_runtime::{
    workflow_reject, AbsorbSnapshot, Blocking, BlockingJoin, BlockingOutcome, CaptureOutcome,
    CitedRecord, DeadlineTimer, DeliberateRequest, DeliberateSnapshot, Evidence, HostServices,
    KnowledgeEntry, KnowledgeScope, MindCapabilities, MindStore, PageFact, PageVectors,
    PolicyDecision, PolicyHook, Principal, Reasoner, RecallSnapshot, RecordFill, SettledRecord,
    SettledRevision, SettlementDraft, SpiError, SpiMindWorkflows, SpokeRejectCode, SpokeResult,
    StructuredReasonRequest, Timer, WorkflowBinding,
};
use serde_json::{json, Value};

/// The caller drives the future itself; there is no executor or runtime.
fn drive<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    let started = Instant::now();
    loop {
        if let Poll::Ready(outcome) = future.as_mut().poll(&mut context) {
            return outcome;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the bare poll loop must not wait forever"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

/// A clock-only timer: it never wakes, so the caller's timed re-poll ends the deadline.
struct BareTimer;

impl Timer for BareTimer {
    fn sleep(&self, duration: Duration) -> DeadlineTimer {
        let deadline = Instant::now() + duration;
        DeadlineTimer::new(Box::pin(std::future::poll_fn(move |_| {
            if Instant::now() >= deadline {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })))
    }
}

/// A finite inline worker: the erased contract, with a caught panic as a join payload.
struct InlineWorker;

impl Blocking for InlineWorker {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>> {
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).map_err(BlockingJoin::new);
        BlockingOutcome::new(Box::pin(std::future::ready(outcome)))
    }
}

/// The provider never answers; only the deadline can end the call.
struct HungReasoner;

#[async_trait]
impl Reasoner for HungReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        std::future::pending().await
    }
}

struct AutoPolicy;

#[async_trait]
impl PolicyHook for AutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

/// The deliberate path reads one empty snapshot, then waits on the reasoner. Every other binding
/// leg is outside this journey and refuses if it is ever reached. The counter proves the bound
/// deliberation port was read before the reasoner was consulted.
struct MockBinding {
    snapshots: Arc<AtomicUsize>,
}

#[async_trait]
impl WorkflowBinding for MockBinding {
    async fn recall_snapshot(
        &self,
        _principal: &Principal,
        _request: &mindcore_runtime::MemoryRecallRequest,
        _plan: &mindcore_runtime::KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        unreachable!("the deadline journey does not recall")
    }

    async fn recall_vectors(
        &self,
        _principal: &Principal,
        _request: &mindcore_runtime::MemoryRecallRequest,
        _identity: &mindcore_runtime::EmbeddingIdentity,
        _expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        unreachable!("the deadline journey does not recall")
    }

    async fn capture(
        &self,
        _principal: &Principal,
        _request: &mindcore_runtime::MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        unreachable!("the deadline journey does not capture")
    }

    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &mindcore_runtime::MemoryCaptureRequest,
        _body: &Value,
        _pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        unreachable!("the deadline journey does not absorb")
    }

    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        unreachable!("the deadline journey does not absorb")
    }

    async fn review_candidate(
        &self,
        _principal: &Principal,
        _request: &mindcore_runtime::MemoryCandidatesReviewRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unreachable!("the deadline journey does not review")
    }

    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _update: &mindcore_runtime::MemoryRecordsUpdateRequest,
        _dismiss: &mindcore_runtime::MemoryCandidatesDismissRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unreachable!("the deadline journey does not update")
    }

    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        unreachable!("the deadline journey does not settle")
    }

    async fn settle_recall(
        &self,
        _principal: &Principal,
        _request: &mindcore_runtime::MemoryRecallRequest,
        _identity: Option<&mindcore_runtime::EmbeddingIdentity>,
        _expected: &mindcore_runtime::SnapshotFact,
        _fills: &[RecordFill],
        _plan: &mindcore_runtime::KnowledgeReadPlan,
        _knowledge_budget: usize,
    ) -> Result<mindcore_runtime::KnowledgePack, SpiError> {
        unreachable!("the deadline journey does not settle")
    }

    async fn fill_record_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _identity: &mindcore_runtime::EmbeddingIdentity,
        _fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        unreachable!("the deadline journey does not fill")
    }

    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        unreachable!("the deadline journey does not update")
    }

    async fn deliberate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &mindcore_runtime::CognitionReference,
        _max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        Ok(DeliberateSnapshot {
            records: Vec::new(),
            cognition: Vec::new(),
            carrier_revision: 1,
            mind_state: None,
        })
    }

    async fn commit_cognition(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &mindcore_runtime::CognitionReference,
        _expected_carrier_revision: u64,
        _record: Value,
        _cited: &[CitedRecord],
        _deadline: Instant,
    ) -> Result<u64, SpiError> {
        unreachable!("a timed-out provider never commits")
    }
}

#[test]
fn runtime_only_bare_deadline_refusal() {
    let services = HostServices::new(Arc::new(BareTimer), Arc::new(InlineWorker));
    let snapshots = Arc::new(AtomicUsize::new(0));
    let workflows = SpiMindWorkflows::new(MockBinding {
        snapshots: Arc::clone(&snapshots),
    });
    let reasoner = HungReasoner;
    let policy = AutoPolicy;
    let capabilities = MindCapabilities {
        embedder: None,
        reasoner: Some(&reasoner),
        router: None,
        policy_hook: Some(&policy),
        prompt_extensions: &[],
        services: &services,
        judge: None,
    };
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": "peer.acme",
        "extensions": {},
    }))
    .expect("a principal");
    let holder: mindcore_runtime::CognitionReference = serde_json::from_value(json!({
        "kind": "principal",
        "namespace": "mindcore",
        "id": "peer.acme",
    }))
    .expect("a holder");
    let target: mindcore_runtime::CognitionTarget = serde_json::from_value(json!({
        "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": "entry" },
        "target_id": "prop_gate",
        "kind": "proposition",
    }))
    .expect("a target");
    let evidence = [Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: Duration::from_millis(25),
    };

    let started = Instant::now();
    let error = drive(workflows.deliberate(&principal, request, None, &capabilities))
        .expect_err("a pending provider must hit the deadline");
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(25), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    assert!(matches!(error, SpiError::DeadlineExceeded), "{error:?}");
    assert_eq!(
        snapshots.load(Ordering::SeqCst),
        1,
        "the bound deliberation port was never read, so the refusal is not the port's"
    );

    let refusal = workflow_reject(error);
    assert_eq!(refusal.code, SpokeRejectCode::InternalError);
    assert_eq!(refusal.message, "the mind workflow could not complete");
    let details = refusal.details.expect("the typed refusal details");
    assert_eq!(
        details.get("kind").and_then(|value| value.as_str()),
        Some("deadline_exceeded")
    );
    assert_eq!(
        details.get("retry_class").and_then(|value| value.as_str()),
        Some("retryable")
    );
}

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
    }
}

/// One knowledge row, in the payload shape every consumer fixture writes.
fn bare_row(entry_id: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "character",
        "canonical_name": format!("row {entry_id}"),
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": {"mindcore": {}},
        },
    }))
    .expect("a valid knowledge row")
}

/// The default-feature store journey: open, write, read, close, and read the same row back from a
/// cold reopen. Every future is driven by the caller's bare loop, so no runtime is entered.
#[test]
fn runtime_only_bare_store_journey() {
    let dir = tempfile::TempDir::new().expect("a temporary root");
    let path = dir.path().join("authority.sqlite3");

    let store = drive(MindStore::open(&path)).expect("the store opens with no ambient runtime");
    let written = ok(drive(
        store
            .knowledge(KnowledgeScope::new("bare"))
            .write_carrier_entry(bare_row("ke_bare"), None),
    ));
    assert_eq!(written.entry_id, "ke_bare");
    let listed = ok(drive(
        store.knowledge(KnowledgeScope::new("bare")).list_entries(),
    ));
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>(),
        ["ke_bare"]
    );
    drive(store.close());

    let reopened = drive(MindStore::open(&path)).expect("the closed store reopens");
    let listed = ok(drive(
        reopened
            .knowledge(KnowledgeScope::new("bare"))
            .list_entries(),
    ));
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>(),
        ["ke_bare"]
    );
    drive(reopened.close());
}
