//! Workflow behaviour over a pinned binding double: the recall page order,
//! hybrid rerank, pack budget and snapshot revalidation, with no storage.

#[path = "support/frame.rs"]
mod frame_support;

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use async_trait::async_trait;
use mindcore_base::ir::{ReceiptState, ReviewReceiptIr};
use serde_json::{json, Value};

use mindcore_spi::{
    builtin_absorb_modules, builtin_consolidate_modules, compose_absorb_prompt,
    compose_consolidate_prompt, compose_deliberate_prompt, pack_knowledge, page_fact,
    snapshot_fact, AbsorbCandidateOutcome, AbsorbEscalation, AbsorbPendingRequest,
    AbsorbPromptComposer, AbsorbSnapshot, Blocking, BlockingOutcome, BoundedAutoPolicy,
    CandidateLifecycle, CaptureOutcome, CapturedCandidate, CitedRecord, CognitiveTaskKind,
    ConsolidateEscalation, ConsolidatePlan, ConsolidateProposal, ConsolidateRequest,
    ConsolidateSnapshot, ConsolidateTarget, DeadlineTimer, DefaultPolicy, DeliberateOutcome,
    DeliberateRequest, DeliberateSnapshot, DomainLens, Embedder, EmbeddingIdentity, Evidence,
    HostServices, HumanReviewPolicy, KnowledgePack, KnowledgePin, KnowledgeReadPlan, LensOutput,
    MindCapabilities, NoEmbeddings, PageFact, PageVector, PageVectors, PolicyDecision, PolicyHook,
    PromptExtension, PromptLayer, PromptModule, ProposalDraft, Reasoner, RecallSnapshot,
    Recommendation, RecordFill, SettledRecord, SettledRevision, SettlementDraft, SnapshotFact,
    SpiError, SpiMindWorkflows, StructuredReasonRequest, Timer, WorkflowBinding,
    CONSOLIDATE_METHODOLOGY, DELIBERATE_METHODOLOGY, MEMORY_PROMOTE_METHODOLOGY,
};
use spoke_operations::{validate_judgment_typed, SpokeRejectCode};
use spoke_schemas::data::cognition::{CognitionReference, CognitionTarget};
use spoke_schemas::{
    KnowledgeEntry, MemoryCandidate, MemoryCandidatesDismissRequest, MemoryCandidatesReviewRequest,
    MemoryCaptureRequest, MemoryRecallRequest, MemoryRecordsUpdateRequest, Principal,
    RetainedRecord,
};

/// The explicit runtime-free services a fixture composes: inline work, no thread.
fn bare_services() -> &'static HostServices {
    static SERVICES: std::sync::LazyLock<HostServices> =
        std::sync::LazyLock::new(HostServices::single_threaded);
    &SERVICES
}

fn bare_caps() -> MindCapabilities<'static> {
    MindCapabilities {
        embedder: None,
        reasoner: None,
        router: None,
        policy_hook: None,
        prompt_extensions: &[],
        services: bare_services(),
        judge: None,
    }
}
/// The host timer a tokio-driven fixture supplies: a hung provider still ends at
/// its deadline instead of parking the executor with nothing to wake it.
struct TokioTimer;

impl Timer for TokioTimer {
    fn sleep(&self, duration: std::time::Duration) -> DeadlineTimer {
        DeadlineTimer::new(Box::pin(tokio::time::sleep(duration)))
    }
}

/// The worker seam of the same fixture: finite work runs under the test.
struct InlineWorker;

impl Blocking for InlineWorker {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn std::any::Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn std::any::Any + Send>> {
        BlockingOutcome::new(Box::pin(std::future::ready(Ok(job()))))
    }
}

/// Services whose deadline actually fires on the test's runtime.
fn deadline_services() -> HostServices {
    HostServices::new(Arc::new(TokioTimer), Arc::new(InlineWorker))
}

fn principal() -> Principal {
    serde_json::from_value(json!({ "principal_id": "prn_1", "extensions": {} })).expect("principal")
}

fn request(query: Option<&str>) -> MemoryRecallRequest {
    let mut value = json!({
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "selection": { "mode": "shared_only" },
        "budget": { "max_items": 10 },
    });
    if let Some(query) = query {
        value["query"] = json!(query);
    }
    serde_json::from_value(value).expect("recall request")
}

fn record(record_id: &str, text: &str, revision: u64) -> RetainedRecord {
    serde_json::from_value(json!({
        "schema_version": 1,
        "record_id": record_id,
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "provenance": {
            "source_context_ids": ["ctx_a"],
            "anchors": [{
                "schema_version": 1,
                "source_id": format!("docs/{record_id}"),
                "extensions": { "mindcore": { "quote_span": { "start": 0, "end": text.len() } } }
            }],
            "captured_by": "prn_1",
            "captured_at": "2026-11-20T09:00:00Z"
        },
        "created_at": "2026-11-20T09:00:00Z",
        "updated_at": "2026-11-20T09:00:00Z",
        "revision": revision,
        "extensions": {}
    }))
    .expect("record")
}

fn entry(entry_id: &str, summary: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "location",
        "canonical_name": entry_id,
        "status": "confirmed",
        "body": { "summary": summary },
        "revision": 1,
        "extensions": {}
    }))
    .expect("entry")
}

/// One served read: the page the pin reads and the Knowledge sequence the release packs.
///
/// The doubles model the binding's two phases, so the pin carries only a digest the release can
/// re-derive — a moved sequence is a moved pin, never a materialized slot.
#[derive(Clone)]
struct SnapshotPage {
    records: Vec<RetainedRecord>,
    knowledge: Vec<KnowledgeEntry>,
}

impl SnapshotPage {
    /// The pin this page's Knowledge sequence folds to: its ids and revisions, in order.
    fn pin(&self) -> KnowledgePin {
        KnowledgePin {
            snapshot_digest: Some(
                self.knowledge
                    .iter()
                    .map(|entry| {
                        format!("{}@{}", entry.entry_id, entry.revision.unwrap_or_default())
                    })
                    .collect(),
            ),
            after_entry_id: None,
        }
    }
}

fn snapshot(records: Vec<RetainedRecord>, knowledge: Vec<KnowledgeEntry>) -> SnapshotPage {
    SnapshotPage { records, knowledge }
}

/// A retained record whose body the tombstone scrubbed: metadata only, no text left
/// to embed.
fn tombstoned(record_id: &str, revision: u64) -> RetainedRecord {
    serde_json::from_value(json!({
        "schema_version": 1,
        "record_id": record_id,
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "kind": "fact",
        "content": { "text": "" },
        "scope": { "visibility": "shared" },
        "provenance": {
            "source_context_ids": ["ctx_a"],
            "anchors": [{
                "schema_version": 1,
                "source_id": format!("docs/{record_id}"),
                "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 0 } } }
            }],
            "captured_by": "prn_1",
            "captured_at": "2026-11-20T09:00:00Z"
        },
        "tombstone": {
            "deleted_at": "2026-11-20T10:00:00Z",
            "deleted_by": "prn_1",
            "reason": ""
        },
        "created_at": "2026-11-20T09:00:00Z",
        "updated_at": "2026-11-20T10:00:00Z",
        "revision": revision,
        "extensions": {}
    }))
    .expect("tombstoned record")
}

/// Repeats its last snapshot once the list runs out, so a stable page reads
/// back identically, and serves the vectors a warm table already holds under
/// `(identity, record, revision)`.
#[derive(Clone)]
struct StubBinding {
    inner: Arc<StubInner>,
}

struct StubInner {
    snapshots: Mutex<Vec<SnapshotPage>>,
    calls: AtomicUsize,
    stored: Mutex<HashMap<(String, String, u64), Vec<f32>>>,
    vector_reads: AtomicUsize,
    settle_calls: AtomicUsize,
    settled_fills: Mutex<Vec<RecordFill>>,
}

impl StubBinding {
    fn new(snapshots: Vec<SnapshotPage>) -> Self {
        Self {
            inner: Arc::new(StubInner {
                snapshots: Mutex::new(snapshots),
                calls: AtomicUsize::new(0),
                stored: Mutex::new(HashMap::new()),
                vector_reads: AtomicUsize::new(0),
                settle_calls: AtomicUsize::new(0),
                settled_fills: Mutex::new(Vec::new()),
            }),
        }
    }

    /// The page the read of `index` serves.
    fn page(&self, index: usize) -> SnapshotPage {
        let snapshots = self.inner.snapshots.lock().expect("snapshots");
        snapshots[index.min(snapshots.len() - 1)].clone()
    }

    /// Seed the vectors the table already holds under `identity`.
    fn seeded(self, identity: &EmbeddingIdentity, vectors: &[(&str, u64, Vec<f32>)]) -> Self {
        let mut stored = self.inner.stored.lock().expect("stored vectors");
        for (record_id, revision, vector) in vectors {
            stored.insert(
                (partition(identity), (*record_id).to_string(), *revision),
                vector.clone(),
            );
        }
        drop(stored);
        self
    }

    /// How many times the vector snapshot was read.
    fn vector_reads(&self) -> usize {
        self.inner.vector_reads.load(Ordering::SeqCst)
    }

    /// How many release boundaries the recall crossed.
    fn settle_calls(&self) -> usize {
        self.inner.settle_calls.load(Ordering::SeqCst)
    }

    /// The fills a successful release boundary carried, in call order.
    fn settled_fills(&self) -> Vec<RecordFill> {
        self.inner
            .settled_fills
            .lock()
            .expect("settled fills")
            .clone()
    }
}

#[tokio::test]
async fn external_binding_without_frame_admission_refuses() {
    let binding = StubBinding::new(vec![]);
    assert!(matches!(
        binding.admit_frame(&principal(), "spc_1").await,
        Err(SpiError::Settlement(refusal))
            if refusal.code == SpokeRejectCode::CapabilityPortMissing
    ));
}

/// The cache partition of one identity, as the double keys it.
fn partition(identity: &EmbeddingIdentity) -> String {
    format!(
        "{}|{}|{}|{}",
        identity.provider_id, identity.model_id, identity.model_version, identity.dim
    )
}

#[async_trait]
impl WorkflowBinding for StubBinding {
    async fn recall_snapshot(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        let call = self.inner.calls.fetch_add(1, Ordering::SeqCst);
        let page = self.page(call);
        let knowledge = page.pin();
        Ok(RecallSnapshot {
            records: page.records,
            knowledge,
        })
    }

    async fn recall_vectors(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        identity: &EmbeddingIdentity,
        expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        self.inner.vector_reads.fetch_add(1, Ordering::SeqCst);
        let page = self.page(self.inner.calls.load(Ordering::SeqCst).saturating_sub(1));
        if page_fact(&page.records) != expected {
            return Err(revision_conflict());
        }
        let partition = partition(identity);
        let stored = self.inner.stored.lock().expect("stored vectors");
        let rows: PageVectors = page
            .records
            .into_iter()
            .map(|record| {
                let vector = match &record {
                    RetainedRecord::LiveRecord(live) => stored
                        .get(&(
                            partition.clone(),
                            live.record_id.as_str().to_string(),
                            live.revision.get(),
                        ))
                        .cloned(),
                    RetainedRecord::TombstonedRecord(_) => None,
                };
                PageVector { record, vector }
            })
            .collect();
        Ok(rows)
    }

    async fn capture(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        unserved()
    }

    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        _pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        unserved()
    }

    async fn review_candidate(
        &self,
        _principal: &Principal,
        _request: &MemoryCandidatesReviewRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _update: &MemoryRecordsUpdateRequest,
        _dismiss: &MemoryCandidatesDismissRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        unserved()
    }

    async fn settle_recall(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: Option<&EmbeddingIdentity>,
        expected: &SnapshotFact,
        fills: &[RecordFill],
        _plan: &KnowledgeReadPlan,
        knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        self.inner.settle_calls.fetch_add(1, Ordering::SeqCst);
        let call = self.inner.calls.fetch_add(1, Ordering::SeqCst);
        let page = self.page(call);
        if snapshot_fact(&page.records, page.pin()) != *expected {
            return Err(revision_conflict());
        }
        self.inner
            .settled_fills
            .lock()
            .expect("settled fills")
            .extend(fills.iter().cloned());
        let (entries, tokens_used) = pack_knowledge(page.knowledge, knowledge_budget)?;
        Ok(KnowledgePack {
            entries,
            tokens_used,
        })
    }

    async fn fill_record_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _identity: &EmbeddingIdentity,
        _fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        unserved()
    }

    async fn deliberate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        unserved()
    }

    async fn commit_cognition(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _expected_carrier_revision: u64,
        _record: Value,
        _cited: &[CitedRecord],
        _deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        unserved()
    }
}

/// A read-only double: it serves the recall page and refuses the settlement
/// legs it does not model.
fn unserved<T>() -> Result<T, SpiError> {
    Err(SpiError::InvalidInput(
        "this double serves no settlement leg".to_string(),
    ))
}

struct RefusingBinding(SpiError);

#[async_trait]
impl WorkflowBinding for RefusingBinding {
    async fn recall_snapshot(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        Err(self.0.clone())
    }

    /// A page read that refuses never reaches the vector cache; a probe here
    /// would mean the refusal came after the lookup, so it fails loudly.
    async fn recall_vectors(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: &EmbeddingIdentity,
        _expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        panic!("a refused page must never probe the vector cache");
    }

    async fn capture(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        unserved()
    }

    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        _pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        unserved()
    }

    async fn review_candidate(
        &self,
        _principal: &Principal,
        _request: &MemoryCandidatesReviewRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _update: &MemoryRecordsUpdateRequest,
        _dismiss: &MemoryCandidatesDismissRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        unserved()
    }

    async fn settle_recall(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: Option<&EmbeddingIdentity>,
        _expected: &SnapshotFact,
        _fills: &[RecordFill],
        _plan: &KnowledgeReadPlan,
        _knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        unreachable!("a refused page never reaches the release boundary")
    }

    async fn fill_record_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _identity: &EmbeddingIdentity,
        _fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        unserved()
    }

    async fn deliberate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        Err(self.0.clone())
    }

    async fn commit_cognition(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _expected_carrier_revision: u64,
        _record: Value,
        _cited: &[CitedRecord],
        _deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        unserved()
    }
}

/// Two planted axes: the query and the "north gate" records share the first,
/// the market record the second.
struct PlantedEmbedder {
    identity: EmbeddingIdentity,
    /// Every text this embedder was asked for, in call order.
    texts: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl Embedder for PlantedEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.texts
            .lock()
            .expect("embedded texts")
            .extend(texts.iter().cloned());
        Ok(texts
            .iter()
            .map(|text| {
                if text.contains("market") {
                    vec![0.0, 1.0]
                } else if text.contains("guards") {
                    vec![0.5, 0.5]
                } else {
                    vec![1.0, 0.0]
                }
            })
            .collect())
    }
}

impl PlantedEmbedder {
    fn embedded(&self) -> Vec<String> {
        self.texts.lock().expect("embedded texts").clone()
    }
}

/// The planted identity under `model_version`, so a test can name a second
/// serving identity over the same page.
fn planted(model_version: &str) -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: "planted".to_string(),
        model_id: "axes".to_string(),
        model_version: model_version.to_string(),
        dim: 2,
    }
}

fn planted_embedder() -> PlantedEmbedder {
    PlantedEmbedder {
        identity: planted("1"),
        texts: Arc::new(Mutex::new(Vec::new())),
    }
}

/// Names its identity but never serves a vector.
struct UnavailableEmbedder(EmbeddingIdentity);

#[async_trait]
impl Embedder for UnavailableEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.0)
    }

    async fn embed_batch(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Err(SpiError::EmbeddingsUnavailable)
    }
}

struct FixedReasoner {
    record_ids: Vec<&'static str>,
}

#[async_trait]
impl Reasoner for FixedReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(request.task_kind, CognitiveTaskKind::Rerank);
        Ok(json!({ "record_ids": self.record_ids }))
    }
}

fn ids(pack: &mindcore_spi::ContextPack) -> Vec<&str> {
    pack.records
        .iter()
        .map(|record| match record {
            RetainedRecord::LiveRecord(record) => record.record_id.as_str(),
            RetainedRecord::TombstonedRecord(record) => record.record_id.as_str(),
        })
        .collect()
}

fn budget(tokens: usize) -> NonZeroUsize {
    NonZeroUsize::new(tokens).expect("non-zero budget")
}

#[tokio::test]
async fn workflow_frame_refuses_before_dependencies() {
    let workflows = SpiMindWorkflows::new(StubBinding::new(vec![snapshot(vec![], vec![])]));
    frame_support::assert_refusal(&workflows).await;
}

#[tokio::test]
async fn no_embeddings_preserves_lexical_order_and_provenance() {
    let page = snapshot(
        vec![
            record("rec_b", "the market opens at dawn", 3),
            record("rec_a", "the north gate is closed", 1),
        ],
        Vec::new(),
    );
    let workflows = SpiMindWorkflows::new(StubBinding::new(vec![page]));
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        embedder: Some(&NoEmbeddings),
        ..bare_caps()
    };

    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &caps,
        )
        .await
        .expect("pack");

    assert_eq!(ids(&pack), ["rec_b", "rec_a"]);
    let RetainedRecord::LiveRecord(first) = &pack.records[1] else {
        panic!("expected a live record");
    };
    assert_eq!(first.space_id.as_str(), "spc_1");
    assert_eq!(first.subject_id.as_str(), "subj_1");
    assert_eq!(first.record_id.as_str(), "rec_a");
    assert_eq!(first.revision.get(), 1);
    assert_eq!(first.provenance.source_context_ids, ["ctx_a"]);
    assert_eq!(first.provenance.captured_by.as_str(), "prn_1");
}

#[tokio::test]
async fn planted_vectors_rerank_only_the_page() {
    let page = snapshot(
        vec![
            record("rec_b", "the market opens at dawn", 1),
            record("rec_a", "the north gate is closed", 1),
            record("rec_c", "north gate guards sleep", 1),
        ],
        Vec::new(),
    );
    let workflows = SpiMindWorkflows::new(StubBinding::new(vec![page]));
    let embedder = planted_embedder();
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        embedder: Some(&embedder),
        ..bare_caps()
    };

    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &caps,
        )
        .await
        .expect("pack");

    assert_eq!(ids(&pack), ["rec_a", "rec_c", "rec_b"]);
    assert_eq!(pack.records.len(), 3);
}

/// A tombstone can neither fill nor be scored by a vector: the page's miss set
/// holds live records only, so a recall over a tombstoned record embeds the live
/// page and the query, never the scrubbed body, and writes no fill for it.
#[tokio::test]
async fn a_tombstone_is_never_embedded_or_filled() {
    let page = snapshot(
        vec![
            record("rec_live", "the north gate is closed", 1),
            tombstoned("rec_gone", 2),
        ],
        Vec::new(),
    );
    let binding = StubBinding::new(vec![page]);
    let workflows = SpiMindWorkflows::new(binding.clone());
    let embedder = planted_embedder();
    let caps = embedding_caps(&embedder);

    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &caps,
        )
        .await
        .expect("pack");

    let embedded = embedder.embedded();
    assert_eq!(
        embedded.len(),
        2,
        "one query and one live text are embedded, got {embedded:?}"
    );
    assert!(
        embedded
            .iter()
            .any(|text| text == "the north gate is closed"),
        "the live record is embedded: {embedded:?}"
    );
    let fills = binding.settled_fills();
    let filled: Vec<&str> = fills
        .iter()
        .map(|fill| fill.record.record_id.as_str())
        .collect();
    assert_eq!(filled, ["rec_live"], "a tombstone is never filled");
    assert_eq!(ids(&pack), ["rec_live", "rec_gone"]);
}

/// The fixture page in adapter order: the market, the closed gate and the
/// sleeping guards.
fn vector_page(guards_revision: u64) -> Vec<RetainedRecord> {
    vec![
        record("rec_b", "the market opens at dawn", 1),
        record("rec_a", "the north gate is closed", 1),
        record("rec_c", "north gate guards sleep", guards_revision),
    ]
}

fn embedding_caps(embedder: &dyn Embedder) -> MindCapabilities<'_> {
    MindCapabilities {
        services: bare_services(),
        router: None,
        embedder: Some(embedder),
        ..bare_caps()
    }
}

/// The vectors a warm table already holds for the fixture page at revision 1.
fn warm_vectors() -> [(&'static str, u64, Vec<f32>); 3] {
    [
        ("rec_b", 1, vec![0.0, 1.0]),
        ("rec_a", 1, vec![1.0, 0.0]),
        ("rec_c", 1, vec![0.5, 0.5]),
    ]
}

#[tokio::test]
async fn a_warm_identical_recall_needs_no_provider_call() {
    let binding = StubBinding::new(vec![snapshot(vector_page(1), Vec::new())])
        .seeded(&planted("1"), &warm_vectors());
    let workflows = SpiMindWorkflows::new(binding.clone());
    let embedder = planted_embedder();
    let caps = embedding_caps(&embedder);

    let first = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &caps,
        )
        .await
        .expect("pack");
    assert_eq!(
        embedder.embedded(),
        ["north gate"],
        "a warm page embeds the query alone"
    );
    assert_eq!(ids(&first), ["rec_a", "rec_c", "rec_b"]);
    assert_eq!(binding.vector_reads(), 1);

    let second = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &caps,
        )
        .await
        .expect("pack");

    assert_eq!(
        embedder.embedded().len(),
        1,
        "a warm identical recall makes no provider call"
    );
    assert_eq!(ids(&second), ids(&first));
}

#[tokio::test]
async fn a_new_query_with_warm_records_embeds_only_the_query() {
    let binding = StubBinding::new(vec![snapshot(vector_page(1), Vec::new())])
        .seeded(&planted("1"), &warm_vectors());
    let workflows = SpiMindWorkflows::new(binding.clone());
    let embedder = planted_embedder();
    let caps = embedding_caps(&embedder);
    workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &caps,
        )
        .await
        .expect("warm recall");

    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("market dawn")),
            budget(4096),
            &caps,
        )
        .await
        .expect("pack");

    assert_eq!(
        embedder.embedded()[1..],
        ["market dawn"],
        "a new query embeds its own text only"
    );
    assert_eq!(ids(&pack), ["rec_b", "rec_c", "rec_a"]);
}

#[tokio::test]
async fn a_stale_revision_embeds_only_that_record() {
    let binding = StubBinding::new(vec![snapshot(vector_page(2), Vec::new())])
        .seeded(&planted("1"), &warm_vectors());
    let workflows = SpiMindWorkflows::new(binding.clone());
    let embedder = planted_embedder();

    workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &embedding_caps(&embedder),
        )
        .await
        .expect("pack");

    assert_eq!(
        embedder.embedded(),
        ["north gate", "north gate guards sleep"],
        "only the moved revision is embedded"
    );
}

#[tokio::test]
async fn a_new_identity_embeds_every_record_again() {
    let binding = StubBinding::new(vec![snapshot(vector_page(1), Vec::new())])
        .seeded(&planted("1"), &warm_vectors());
    let workflows = SpiMindWorkflows::new(binding.clone());
    let other = PlantedEmbedder {
        identity: planted("2"),
        texts: Arc::new(Mutex::new(Vec::new())),
    };
    workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &embedding_caps(&other),
        )
        .await
        .expect("pack");

    assert_eq!(
        other.embedded().len(),
        4,
        "another identity hits no stored vector"
    );
    assert_eq!(
        binding.settle_calls(),
        1,
        "one release boundary owns the whole miss batch"
    );
    assert_eq!(
        binding.settled_fills().len(),
        3,
        "every miss reaches that one boundary together"
    );
}

#[tokio::test]
async fn an_embedder_free_or_unavailable_recall_probes_no_vector_cache() {
    let binding = StubBinding::new(vec![snapshot(vector_page(1), Vec::new())])
        .seeded(&planted("1"), &warm_vectors());

    let workflows = SpiMindWorkflows::new(binding.clone());
    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &bare_caps(),
        )
        .await
        .expect("pack");
    assert_eq!(ids(&pack), ["rec_b", "rec_a", "rec_c"], "adapter order");
    assert_eq!(binding.vector_reads(), 0, "no embedder probes nothing");

    let workflows = SpiMindWorkflows::new(binding.clone());
    let cold = UnavailableEmbedder(planted("1"));
    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &embedding_caps(&cold),
        )
        .await
        .expect("pack");
    assert_eq!(ids(&pack), ["rec_b", "rec_a", "rec_c"], "adapter order");
    assert_eq!(
        binding.vector_reads(),
        0,
        "an unavailable provider probes nothing"
    );
}

#[tokio::test]
async fn a_miss_batch_that_goes_unavailable_keeps_the_warm_slot() {
    /// A freshly embedded query vector, then an unavailable record batch: a
    /// recall that installed its discarded query is visible in a later recall.
    struct DistinctQueryEmbedder(EmbeddingIdentity);

    #[async_trait]
    impl Embedder for DistinctQueryEmbedder {
        fn identity(&self) -> Option<&EmbeddingIdentity> {
            Some(&self.0)
        }

        async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
            if texts.len() > 1 {
                Err(SpiError::EmbeddingsUnavailable)
            } else {
                Ok(texts.iter().map(|_| vec![0.0, 1.0]).collect())
            }
        }
    }

    let binding = StubBinding::new(vec![snapshot(vector_page(1), Vec::new())]);
    let workflows = SpiMindWorkflows::new(binding.clone());
    let warm = planted_embedder();
    let warm_pack = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &embedding_caps(&warm),
        )
        .await
        .expect("warm pack");
    assert_eq!(ids(&warm_pack), ["rec_a", "rec_c", "rec_b"]);

    let cold = DistinctQueryEmbedder(planted("1"));
    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("market dawn")),
            budget(4096),
            &embedding_caps(&cold),
        )
        .await
        .expect("lexical pack");
    assert_eq!(
        ids(&pack),
        ["rec_b", "rec_a", "rec_c"],
        "hybrid work is discarded"
    );
    assert_eq!(binding.vector_reads(), 2, "a read-only lookup may have run");

    let after = planted_embedder();
    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &embedding_caps(&after),
        )
        .await
        .expect("pack");
    assert_eq!(
        after.embedded().first().map(String::as_str),
        Some("the market opens at dawn"),
        "the discarded query vector never replaced the warm slot"
    );
    assert_eq!(ids(&pack), ["rec_a", "rec_c", "rec_b"]);

    let market = planted_embedder();
    workflows
        .recall_context(
            &principal(),
            &request(Some("market dawn")),
            budget(4096),
            &embedding_caps(&market),
        )
        .await
        .expect("pack");
    assert_eq!(
        market.embedded().first().map(String::as_str),
        Some("market dawn"),
        "a late unavailable recall installed no query slot of its own"
    );
}

#[tokio::test]
async fn a_refused_recall_leaves_no_cached_query_vector() {
    let binding = StubBinding::new(vec![
        snapshot(vector_page(1), Vec::new()),
        snapshot(vector_page(2), Vec::new()),
    ]);
    let workflows = SpiMindWorkflows::new(binding.clone());
    let embedder = planted_embedder();
    let caps = embedding_caps(&embedder);

    let error = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &caps,
        )
        .await
        .expect_err("a page that moved after the miss batch must not release a pack");
    let SpiError::Settlement(reject) = error else {
        panic!("expected a settlement refusal, got {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(
        embedder.embedded(),
        [
            "north gate",
            "the market opens at dawn",
            "the north gate is closed",
            "north gate guards sleep",
        ],
        "the refused recall embedded the query and the miss batch"
    );

    workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &caps,
        )
        .await
        .expect("the retried recall");

    assert_eq!(
        embedder.embedded()[4],
        "north gate",
        "the refused recall cached no query vector"
    );
}

#[tokio::test]
async fn no_provider_work_runs_before_a_withheld_read_is_refused() {
    let embedder = planted_embedder();
    let workflows = SpiMindWorkflows::new(RefusingBinding(SpiError::Settlement(
        spoke_operations::SpokeReject {
            code: SpokeRejectCode::NotAuthorized,
            message: "subject is withheld".to_string(),
            details: None,
        },
    )));

    let error = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &embedding_caps(&embedder),
        )
        .await
        .expect_err("a withheld read must not release a pack");

    let SpiError::Settlement(reject) = error else {
        panic!("expected a settlement refusal, got {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
    assert!(
        embedder.embedded().is_empty(),
        "no provider work runs for a refused page"
    );
}

#[tokio::test]
async fn budget_counts_both_slots_and_emits_whole_items() {
    let record_a = record("rec_a", "the north gate is closed", 1);
    let record_b = record("rec_b", "the market opens at dawn", 1);
    let entry_a = entry("ke_gate", "closed after dusk");
    let entry_b = entry("ke_market", "opens at dawn");
    let sizes =
        [&record_a, &record_b].map(|record| serde_json::to_string(record).expect("size").len());
    let entry_sizes =
        [&entry_a, &entry_b].map(|entry| serde_json::to_string(entry).expect("size").len());
    let workflows = SpiMindWorkflows::new(StubBinding::new(vec![snapshot(
        vec![record_a, record_b],
        vec![entry_a, entry_b],
    )]));
    let caps = bare_caps();

    let exact = workflows
        .recall_context_with_plan(
            &principal(),
            &request(None),
            budget(sizes[0] + entry_sizes[0]),
            &KnowledgeReadPlan {
                knowledge_reserve: Some(entry_sizes[0]),
                ..KnowledgeReadPlan::default()
            },
            &caps,
        )
        .await
        .expect("pack");
    assert_eq!(exact.tokens_used, sizes[0] + entry_sizes[0]);
    assert_eq!(ids(&exact), ["rec_a"]);
    assert_eq!(exact.knowledge.len(), 1);
    assert_eq!(exact.knowledge[0].entry_id, "ke_gate");

    let partial = workflows
        .recall_context_with_plan(
            &principal(),
            &request(None),
            budget(sizes[0] + entry_sizes[0] - 1),
            &KnowledgeReadPlan {
                knowledge_reserve: Some(entry_sizes[0].saturating_sub(1)),
                ..KnowledgeReadPlan::default()
            },
            &caps,
        )
        .await
        .expect("pack");
    assert_eq!(partial.tokens_used, sizes[0]);
    assert_eq!(ids(&partial), ["rec_a"]);
    assert!(partial.knowledge.is_empty());

    // Under the default 50/50 split, `sizes[0]` exceeds half of `sizes[0] + entry_sizes[0]`,
    // so unused memory budget spills to knowledge without overflowing the total cap.
    let waterfilled = workflows
        .recall_context(
            &principal(),
            &request(None),
            budget(sizes[0] + entry_sizes[0]),
            &caps,
        )
        .await
        .expect("pack");
    assert_eq!(waterfilled.tokens_used, entry_sizes[0] + entry_sizes[1]);
    assert!(waterfilled.records.is_empty());
    assert_eq!(waterfilled.knowledge.len(), 2);

    let empty = workflows
        .recall_context(&principal(), &request(None), budget(1), &caps)
        .await
        .expect("pack");
    assert_eq!(empty.tokens_used, 0);
    assert!(empty.records.is_empty() && empty.knowledge.is_empty());
}

#[tokio::test]
async fn changed_revision_returns_revision_conflict() {
    let binding = StubBinding::new(vec![
        snapshot(
            vec![record("rec_a", "the north gate is closed", 1)],
            Vec::new(),
        ),
        snapshot(
            vec![record("rec_a", "the north gate is closed", 2)],
            Vec::new(),
        ),
    ]);
    let workflows = SpiMindWorkflows::new(binding);

    let error = workflows
        .recall_context(&principal(), &request(None), budget(4096), &bare_caps())
        .await
        .expect_err("a changed snapshot must not release a pack");

    let SpiError::Settlement(reject) = error else {
        panic!("expected a settlement refusal, got {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
}

#[tokio::test]
async fn current_read_refusal_propagates() {
    let workflows = SpiMindWorkflows::new(RefusingBinding(SpiError::Settlement(
        spoke_operations::SpokeReject {
            code: SpokeRejectCode::NotAuthorized,
            message: "principal holds no recall grant".to_string(),
            details: None,
        },
    )));

    let error = workflows
        .recall_context(&principal(), &request(None), budget(4096), &bare_caps())
        .await
        .expect_err("a refused read must not release a pack");

    let SpiError::Settlement(reject) = error else {
        panic!("expected a settlement refusal, got {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
}

#[tokio::test]
async fn queried_recall_ignores_the_reasoner_and_keeps_hybrid_order() {
    let page = snapshot(
        vec![
            record("rec_b", "the market opens at dawn", 1),
            record("rec_a", "the north gate is closed", 1),
            record("rec_c", "north gate guards sleep", 1),
        ],
        Vec::new(),
    );
    let embedder = planted_embedder();
    let hybrid = SpiMindWorkflows::new(StubBinding::new(vec![page.clone()]));
    let without_reasoner = hybrid
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &MindCapabilities {
                services: bare_services(),
                router: None,
                embedder: Some(&embedder),
                ..bare_caps()
            },
        )
        .await
        .expect("hybrid pack");
    assert_eq!(ids(&without_reasoner), ["rec_a", "rec_c", "rec_b"]);

    let reranked = SpiMindWorkflows::new(StubBinding::new(vec![page]));
    let reasoner = FixedReasoner {
        record_ids: vec!["rec_b", "rec_c", "rec_a"],
    };
    let pack = reranked
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &MindCapabilities {
                services: bare_services(),
                router: None,
                embedder: Some(&embedder),
                reasoner: Some(&reasoner),
                ..bare_caps()
            },
        )
        .await
        .expect("queried pack");
    assert_eq!(ids(&pack), ids(&without_reasoner));
}

#[tokio::test]
async fn queried_recall_ignores_a_malformed_reasoner_reply() {
    let page = snapshot(
        vec![
            record("rec_a", "the north gate is closed", 1),
            record("rec_b", "the market opens at dawn", 1),
        ],
        Vec::new(),
    );
    let embedder = planted_embedder();
    let reasoner = FixedReasoner {
        record_ids: vec!["rec_a", "rec_ghost"],
    };
    let workflows = SpiMindWorkflows::new(StubBinding::new(vec![page]));

    let pack = workflows
        .recall_context(
            &principal(),
            &request(Some("north gate")),
            budget(4096),
            &MindCapabilities {
                services: bare_services(),
                router: None,
                embedder: Some(&embedder),
                reasoner: Some(&reasoner),
                ..bare_caps()
            },
        )
        .await
        .expect("queried recall does not invoke the reasoner");

    assert_eq!(ids(&pack), ["rec_a", "rec_b"]);
}

fn pending_candidate() -> MemoryCandidate {
    serde_json::from_value(json!({
        "schema_version": 1,
        "candidate_id": "cnd_1",
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "capture_scope": { "visibility": "shared" },
        "proposed": {
            "kind": "fact",
            "content": { "text": "the north gate is closed at dusk" }
        },
        "classification": { "disposition": "promote", "rationale_codes": [] },
        "status": "pending",
        "provenance": {
            "source_context_ids": [],
            "anchors": [],
            "captured_by": "prn_1",
            "captured_at": "2026-11-20T09:00:00Z"
        },
        "created_at": "2026-11-20T09:00:00Z",
        "revision": 1,
        "extensions": {}
    }))
    .expect("pending candidate")
}

fn consumed_candidate() -> MemoryCandidate {
    serde_json::from_value(json!({
        "schema_version": 1,
        "candidate_id": "cnd_1",
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "capture_scope": { "visibility": "shared" },
        "classification": { "disposition": "promote", "rationale_codes": [] },
        "status": "consumed",
        "consumed_by": {
            "op": "memory.candidates.review",
            "outcome": "promoted",
            "receipt_id": "rct_1",
            "record_ids": ["rec_new"]
        },
        "content_digest": "0000000000000000000000000000000000000000000000000000000000000000",
        "provenance": {
            "source_context_ids": [],
            "anchors": [],
            "captured_by": "prn_1",
            "captured_at": "2026-11-20T09:00:00Z"
        },
        "created_at": "2026-11-20T09:00:00Z",
        "revision": 2,
        "extensions": {}
    }))
    .expect("consumed candidate")
}

fn dismissed_candidate() -> MemoryCandidate {
    serde_json::from_value(json!({
        "schema_version": 1,
        "candidate_id": "cnd_1",
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "capture_scope": { "visibility": "shared" },
        "classification": { "disposition": "promote", "rationale_codes": [] },
        "status": "consumed",
        "consumed_by": {
            "op": "memory.candidates.dismiss",
            "outcome": "dismissed",
            "receipt_id": "rct_2",
            "record_ids": []
        },
        "content_digest": "0000000000000000000000000000000000000000000000000000000000000000",
        "provenance": {
            "source_context_ids": [],
            "anchors": [],
            "captured_by": "prn_1",
            "captured_at": "2026-11-20T09:00:00Z"
        },
        "created_at": "2026-11-20T09:00:00Z",
        "revision": 2,
        "extensions": {}
    }))
    .expect("dismissed candidate")
}

/// The same candidate under another id, the way a receipt holding several
/// candidates names them.
fn named(candidate: MemoryCandidate, candidate_id: &str) -> MemoryCandidate {
    let mut candidate = serde_json::to_value(candidate).expect("candidate");
    candidate["candidate_id"] = json!(candidate_id);
    serde_json::from_value(candidate).expect("candidate")
}

fn candidate_id_of(candidate: &MemoryCandidate) -> &str {
    match candidate {
        MemoryCandidate::PendingCandidate(pending) => pending.candidate_id.as_str(),
        MemoryCandidate::ConsumedCandidate(consumed) => consumed.candidate_id.as_str(),
    }
}

fn capture_request() -> MemoryCaptureRequest {
    serde_json::from_value(json!({
        "space_id": "spc_1",
        "subject_id": "subj_1",
        "capture_scope": { "visibility": "shared" },
        "content": { "text": "the north gate is closed at dusk" },
        "idempotency_key": "cap_1"
    }))
    .expect("capture request")
}

/// The settlement legs one absorb run asked a binding to submit.
#[derive(Clone, Default)]
struct Recorded {
    reviews: Arc<Mutex<Vec<Value>>>,
    updates: Arc<Mutex<Vec<Value>>>,
    update_keys: Arc<Mutex<Vec<String>>>,
    /// Candidate reads served so far.
    snapshots: Arc<AtomicUsize>,
    /// Every vector the warm asked this binding to fill, with its revision.
    fills: Arc<Mutex<Vec<(String, u64)>>>,
    /// Pending candidate sets the coordinator recorded as its decision.
    pending: Arc<Mutex<Vec<Vec<String>>>>,
    /// The candidate rows the capture receipt holds, in receipt order; a test
    /// moves one to consumed between runs, the way another writer would.
    candidates: Arc<Mutex<Vec<MemoryCandidate>>>,
    /// The next marker write refuses: the decision its run made stays unrecorded.
    fail_pending_write: Arc<AtomicBool>,
}

/// One captured candidate over a fixed page, with every submitted settlement
/// recorded for the assertion.
struct AbsorbDouble {
    page: Vec<RetainedRecord>,
    recorded: Recorded,
    /// The record id this binding's update leg already settled, if any.
    settled_update: Option<String>,
    /// Captures served so far: the first commits the receipt, later ones replay it.
    captures: AtomicUsize,
    /// The live projection the post-settlement warm reads, when a test drives one.
    live: Option<SettledRecord>,
}

#[async_trait]
impl WorkflowBinding for AbsorbDouble {
    async fn recall_snapshot(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        unserved()
    }

    async fn recall_vectors(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: &EmbeddingIdentity,
        _expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        unserved()
    }

    async fn capture(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        let call = self.captures.fetch_add(1, Ordering::SeqCst);
        let decision = self
            .recorded
            .pending
            .lock()
            .expect("pending writes")
            .clone();
        let candidates = self.recorded.candidates.lock().expect("candidates").clone();
        let candidates = candidates
            .iter()
            .map(|candidate| {
                let candidate_id = candidate_id_of(candidate).to_string();
                let lifecycle = if decision
                    .iter()
                    .flatten()
                    .any(|named| named == &candidate_id)
                {
                    CandidateLifecycle::PendingDecision
                } else {
                    match candidate {
                        MemoryCandidate::PendingCandidate(_) => CandidateLifecycle::Pending,
                        MemoryCandidate::ConsumedCandidate(_) => CandidateLifecycle::Consumed,
                    }
                };
                CapturedCandidate {
                    candidate_id,
                    lifecycle,
                }
            })
            .collect();
        Ok(CaptureOutcome {
            candidates,
            replayed: call > 0,
            receipt: ReviewReceiptIr {
                receipt_id: "rct_absorb_double".to_string(),
                space_id: "sp_absorb".to_string(),
                requester: "principal".to_string(),
                operation: "memory.capture".to_string(),
                idempotency_key: None,
                payload_digest: String::new(),
                created_at: "2026-01-01T00:00:00.000Z".to_string(),
                state: ReceiptState::Committed {
                    completed_at: "2026-01-01T00:00:00.000Z".to_string(),
                    result: Value::Null,
                },
                extensions: serde_json::Map::new(),
            },
        })
    }

    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        if self
            .recorded
            .fail_pending_write
            .swap(false, Ordering::SeqCst)
        {
            return Err(marker_write_failed());
        }
        self.recorded.pending.lock().expect("pending writes").push(
            pending_candidate_ids
                .iter()
                .map(|id| id.to_string())
                .collect(),
        );
        Ok(())
    }

    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        self.recorded.snapshots.fetch_add(1, Ordering::SeqCst);
        let candidate = self
            .recorded
            .candidates
            .lock()
            .expect("candidates")
            .iter()
            .find(|candidate| candidate_id_of(candidate) == candidate_id)
            .cloned()
            .expect("a snapshot names a candidate the receipt holds");
        Ok(AbsorbSnapshot {
            candidate,
            records: self.page.clone(),
        })
    }

    async fn review_candidate(
        &self,
        _principal: &Principal,
        request: &MemoryCandidatesReviewRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let mut object = serde_json::to_value(request).expect("review request");
        object["cited"] = cited_json(cited);
        self.recorded.reviews.lock().expect("reviews").push(object);
        Ok(vec![SettledRevision {
            record_id: "rec_new".to_string(),
            revision: 1,
        }])
    }

    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        update: &MemoryRecordsUpdateRequest,
        dismiss: &MemoryCandidatesDismissRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let rendered = serde_json::to_value(update).expect("update request");
        self.recorded.updates.lock().expect("updates").push(json!({
            "update": rendered,
            "dismiss": serde_json::to_value(dismiss).expect("dismiss request"),
            "cited": cited_json(cited),
        }));
        Ok(vec![SettledRevision {
            record_id: rendered["record_id"]
                .as_str()
                .expect("update record id")
                .to_string(),
            revision: rendered["expected_revision"]
                .as_u64()
                .expect("update expected revision")
                + 1,
        }])
    }

    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        Ok(self.live.clone())
    }

    async fn settle_recall(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: Option<&EmbeddingIdentity>,
        _expected: &SnapshotFact,
        _fills: &[RecordFill],
        _plan: &KnowledgeReadPlan,
        _knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        unserved()
    }

    async fn fill_record_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _identity: &EmbeddingIdentity,
        fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        self.recorded.fills.lock().expect("fills").extend(
            fills
                .iter()
                .map(|fill| (fill.record.record_id.clone(), fill.record.revision)),
        );
        Ok(())
    }

    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        self.recorded
            .update_keys
            .lock()
            .expect("update keys")
            .push(idempotency_key.to_string());
        Ok(self.settled_update.clone())
    }

    async fn deliberate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        unserved()
    }

    async fn commit_cognition(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _expected_carrier_revision: u64,
        _record: Value,
        _cited: &[CitedRecord],
        _deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        unserved()
    }
}

fn cited_json(cited: &[CitedRecord]) -> Value {
    Value::Array(
        cited
            .iter()
            .map(|record| json!({ "record_id": record.record_id, "revision": record.revision }))
            .collect(),
    )
}

struct FixedVerdict(Value);

#[async_trait]
impl Reasoner for FixedVerdict {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(request.task_kind, CognitiveTaskKind::Absorb);
        Ok(self.0.clone())
    }
}

struct UnreachableReasoner;

#[async_trait]
impl Reasoner for UnreachableReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        panic!("a consumed candidate needs no decision")
    }
}

/// Counts the decisions it is asked for and promotes the candidate.
struct CountingReasoner {
    asked: Arc<AtomicUsize>,
}

#[async_trait]
impl Reasoner for CountingReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "action": "promote", "evidence_ids": ["rec_gate"] }))
    }
}

/// Records the draft each verdict was made over, then returns `decision`.
struct RecordingPolicy {
    decision: PolicyDecision,
    seen: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl PolicyHook for RecordingPolicy {
    async fn evaluate_settlement(
        &self,
        draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        let seen = match draft {
            SettlementDraft::CandidateReview { proposed, .. } => {
                json!({ "kind": "review", "proposed": proposed })
            }
            SettlementDraft::CandidateUpdate { proposed, .. } => {
                json!({ "kind": "update", "proposed": proposed })
            }
            SettlementDraft::Cognition { .. } => json!({ "kind": "cognition" }),
            SettlementDraft::ConsolidateKnowledge { proposed } => {
                json!({ "kind": "consolidate_knowledge", "proposed": proposed })
            }
            SettlementDraft::ConsolidateCognition { proposed } => {
                json!({ "kind": "consolidate_cognition", "proposed": proposed })
            }
            _ => json!({ "kind": "other" }),
        };
        self.seen.lock().expect("seen").push(seen);
        Ok(self.decision.clone())
    }
}

fn page() -> Vec<RetainedRecord> {
    vec![record("rec_gate", "the north gate is closed", 3)]
}

fn absorb(candidate: MemoryCandidate) -> (SpiMindWorkflows, Recorded, Arc<Mutex<Vec<Value>>>) {
    absorb_after_update(candidate, None)
}

/// An absorb double whose update leg already settled `settled_update`.
fn absorb_after_update(
    candidate: MemoryCandidate,
    settled_update: Option<&str>,
) -> (SpiMindWorkflows, Recorded, Arc<Mutex<Vec<Value>>>) {
    absorb_at(candidate, settled_update, 0)
}

/// An absorb double whose capture key is already held: its first call replays.
fn absorb_replayed(
    candidate: MemoryCandidate,
) -> (SpiMindWorkflows, Recorded, Arc<Mutex<Vec<Value>>>) {
    absorb_at(candidate, None, 1)
}

fn absorb_at(
    candidate: MemoryCandidate,
    settled_update: Option<&str>,
    captures: usize,
) -> (SpiMindWorkflows, Recorded, Arc<Mutex<Vec<Value>>>) {
    let recorded = Recorded::default();
    *recorded.candidates.lock().expect("candidates") = vec![candidate];
    let double = AbsorbDouble {
        page: page(),
        recorded: recorded.clone(),
        settled_update: settled_update.map(str::to_string),
        captures: AtomicUsize::new(captures),
        live: None,
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    (SpiMindWorkflows::new(double), recorded, seen)
}

/// An absorb double whose capture receipt holds two pending candidates.
fn absorb_two_pending() -> (SpiMindWorkflows, Recorded) {
    let recorded = Recorded::default();
    *recorded.candidates.lock().expect("candidates") =
        vec![pending_candidate(), named(pending_candidate(), "cnd_2")];
    let double = AbsorbDouble {
        page: page(),
        recorded: recorded.clone(),
        settled_update: None,
        captures: AtomicUsize::new(0),
        live: None,
    };
    (SpiMindWorkflows::new(double), recorded)
}

/// An absorb double whose post-settlement warm reads `live`.
fn absorb_with_live(live: SettledRecord) -> (SpiMindWorkflows, Recorded) {
    let recorded = Recorded::default();
    *recorded.candidates.lock().expect("candidates") = vec![pending_candidate()];
    let double = AbsorbDouble {
        page: page(),
        recorded: recorded.clone(),
        settled_update: None,
        captures: AtomicUsize::new(0),
        live: Some(live),
    };
    (SpiMindWorkflows::new(double), recorded)
}

#[tokio::test]
async fn promote_settles_through_one_review() {
    let (workflows, recorded, seen) = absorb(pending_candidate());
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&seen),
    };
    let verdict = json!({ "action": "promote", "evidence_ids": ["rec_gate"] });
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(verdict)),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_new".to_string()],
        }]
    );
    assert_eq!(
        *seen.lock().expect("seen"),
        vec![json!({ "kind": "review", "proposed": { "action": "promote" } })]
    );
    let reviews = recorded.reviews.lock().expect("reviews");
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0]["candidate_id"], "cnd_1");
    assert_eq!(reviews[0]["expected_revision"], 1);
    assert_eq!(
        reviews[0]["cited"],
        json!([{ "record_id": "rec_gate", "revision": 3 }])
    );
    assert!(recorded.updates.lock().expect("updates").is_empty());
}

/// The warm embeds the record whose live read still serves the revision the
/// settlement committed, and fills exactly that revision.
#[tokio::test]
async fn the_warm_embeds_the_settled_revision() {
    let (workflows, recorded) = absorb_with_live(SettledRecord {
        record_id: "rec_new".to_string(),
        revision: 1,
        text: "the north gate is closed at dusk".to_string(),
    });
    let embedder = planted_embedder();
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::new(Mutex::new(Vec::new())),
    };
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(
            json!({ "action": "promote", "evidence_ids": ["rec_gate"] }),
        )),
        policy_hook: Some(&policy),
        embedder: Some(&embedder),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_new".to_string()],
        }]
    );
    assert_eq!(
        embedder.embedded(),
        vec![
            "the north gate is closed at dusk".to_string(),
            "the north gate is closed at dusk".to_string(),
        ],
        "one embed for the hybrid absorb snapshot, one for the settled revision warm"
    );
    assert_eq!(
        *recorded.fills.lock().expect("fills"),
        vec![("rec_new".to_string(), 1)]
    );
}

/// A live read that already serves a later revision is not the settled work:
/// its text belongs to a mutation the settlement never made.
#[tokio::test]
async fn a_record_that_moved_before_the_live_read_warms_nothing() {
    let (workflows, recorded) = absorb_with_live(SettledRecord {
        record_id: "rec_new".to_string(),
        revision: 2,
        text: "the north gate is closed for the night".to_string(),
    });
    let embedder = planted_embedder();
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::new(Mutex::new(Vec::new())),
    };
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(
            json!({ "action": "promote", "evidence_ids": ["rec_gate"] }),
        )),
        policy_hook: Some(&policy),
        embedder: Some(&embedder),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_new".to_string()],
        }],
        "the settled Memory outcome is unchanged"
    );
    assert_eq!(
        embedder.embedded(),
        vec!["the north gate is closed at dusk".to_string()],
        "only the hybrid absorb snapshot embeds; obsolete settled work makes no warm call"
    );
    assert!(
        recorded.fills.lock().expect("fills").is_empty(),
        "and fills no row"
    );
}

#[tokio::test]
async fn update_hands_policy_the_typed_target_and_settles_it() {
    let (workflows, recorded, seen) = absorb(pending_candidate());
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&seen),
    };
    let verdict = json!({
        "action": "update",
        "record_id": "rec_gate",
        "evidence_ids": ["rec_gate"]
    });
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(verdict)),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_gate".to_string()],
        }]
    );
    let seen = seen.lock().expect("seen");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["kind"], "update");
    assert_eq!(seen[0]["proposed"]["record_id"], "rec_gate");
    assert_eq!(seen[0]["proposed"]["expected_revision"], 3);
    assert_eq!(
        seen[0]["proposed"]["content"]["text"],
        "the north gate is closed at dusk"
    );
    let updates = recorded.updates.lock().expect("updates");
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["update"], seen[0]["proposed"]);
    assert_eq!(updates[0]["dismiss"]["candidate_id"], "cnd_1");
    assert_eq!(updates[0]["dismiss"]["expected_revision"], 1);
    assert_eq!(
        updates[0]["cited"],
        json!([{ "record_id": "rec_gate", "revision": 3 }])
    );
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
}

#[tokio::test]
async fn dismiss_submits_a_drop_review() {
    let (workflows, recorded, seen) = absorb(pending_candidate());
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&seen),
    };
    let verdict = json!({
        "action": "dismiss",
        "rationale": "the records already say this",
        "evidence_ids": ["rec_gate"]
    });
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(verdict)),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Dropped {
            candidate_id: "cnd_1".to_string(),
        }]
    );
    let reviews = recorded.reviews.lock().expect("reviews");
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0]["decision"]["action"], "drop");
    assert_eq!(
        reviews[0]["decision"]["rationale"],
        "the records already say this"
    );
    assert_eq!(
        reviews[0]["cited"],
        json!([{ "record_id": "rec_gate", "revision": 3 }])
    );
}

#[tokio::test]
async fn fabricated_evidence_never_reaches_policy_or_a_write() {
    let (workflows, recorded, seen) = absorb(pending_candidate());
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&seen),
    };
    let verdict = json!({ "action": "promote", "evidence_ids": ["rec_ghost"] });
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(verdict)),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let error = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect_err("a fabricated id must not settle");

    assert!(matches!(error, SpiError::InvalidReasonerOutput(_)));
    assert!(seen.lock().expect("seen").is_empty());
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
    assert!(recorded.updates.lock().expect("updates").is_empty());
    assert!(
        recorded.pending.lock().expect("pending writes").is_empty(),
        "a failed decision records no Pending marker"
    );
}

#[tokio::test]
async fn an_update_must_cite_the_record_it_targets() {
    let (workflows, recorded, _) = absorb(pending_candidate());
    let verdict = json!({
        "action": "update",
        "record_id": "rec_gate",
        "evidence_ids": []
    });
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(verdict)),
        ..bare_caps()
    };

    let error = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect_err("an uncited target must not settle");

    assert!(matches!(error, SpiError::InvalidReasonerOutput(_)));
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
    assert!(recorded.updates.lock().expect("updates").is_empty());
}

#[tokio::test]
async fn no_reasoner_keeps_the_capture_result_pending() {
    let (workflows, recorded, _) = absorb(pending_candidate());
    let caps = bare_caps();

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");
    let replay = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("replayed absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Pending {
            candidate_id: "cnd_1".to_string(),
        }]
    );
    assert_eq!(replay, outcomes);
    assert_eq!(
        recorded.snapshots.load(Ordering::SeqCst),
        0,
        "a pending candidate is reported without a candidate read"
    );
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
    assert_eq!(
        recorded.pending.lock().expect("pending writes").as_slice(),
        [vec!["cnd_1".to_string()]],
        "the fresh Pending decision is recorded once and its replay writes no second marker"
    );
}

#[tokio::test]
async fn a_replay_that_finds_no_marker_writes_none() {
    let (workflows, recorded) = absorb_two_pending();
    let caps = bare_caps();
    recorded.fail_pending_write.store(true, Ordering::SeqCst);

    let failed = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await;
    assert!(
        matches!(failed, Err(SpiError::Settlement(_))),
        "a failed marker write fails the run"
    );
    assert!(recorded.pending.lock().expect("pending writes").is_empty());

    let replayed = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("replayed absorb");
    assert_eq!(
        replayed,
        vec![
            AbsorbCandidateOutcome::Pending {
                candidate_id: "cnd_1".to_string(),
            },
            AbsorbCandidateOutcome::Pending {
                candidate_id: "cnd_2".to_string(),
            },
        ]
    );
    assert!(
        recorded.pending.lock().expect("pending writes").is_empty(),
        "a replay writes no marker"
    );

    let again = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("replayed absorb");
    assert_eq!(again, replayed);
    assert!(
        recorded.pending.lock().expect("pending writes").is_empty(),
        "no replay writes a decision marker"
    );
}

#[tokio::test]
async fn no_policy_hook_auto_settles_via_bounded_auto_policy() {
    let (workflows, recorded, _) = absorb(pending_candidate());
    let verdict = json!({ "action": "promote", "evidence_ids": ["rec_gate"] });
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(verdict)),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_new".to_string()],
        }]
    );
    assert_eq!(recorded.reviews.lock().expect("reviews").len(), 1);
    assert!(recorded.pending.lock().expect("pending writes").is_empty());
}

#[tokio::test]
async fn human_review_policy_leaves_the_candidate_pending() {
    let (workflows, recorded, _) = absorb(pending_candidate());
    let verdict = json!({ "action": "promote", "evidence_ids": ["rec_gate"] });
    let policy = HumanReviewPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(verdict)),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Pending {
            candidate_id: "cnd_1".to_string(),
        }]
    );
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
    assert_eq!(
        recorded.pending.lock().expect("pending writes").as_slice(),
        [vec!["cnd_1".to_string()]],
        "a policy hold records its Pending decision"
    );
}

#[tokio::test]
async fn a_replay_never_settles_what_a_policy_held() {
    let (workflows, recorded, seen) = absorb(pending_candidate());
    let asked = Arc::new(AtomicUsize::new(0));
    let reasoner = CountingReasoner {
        asked: Arc::clone(&asked),
    };
    let hold = HumanReviewPolicy;

    let held = workflows
        .absorb(
            &principal(),
            &capture_request(),
            None,
            &MindCapabilities {
                services: bare_services(),
                router: None,
                reasoner: Some(&reasoner),
                policy_hook: Some(&hold),
                ..bare_caps()
            },
        )
        .await
        .expect("held absorb");
    assert_eq!(
        held,
        vec![AbsorbCandidateOutcome::Pending {
            candidate_id: "cnd_1".to_string(),
        }]
    );

    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&seen),
    };
    let replay = workflows
        .absorb(
            &principal(),
            &capture_request(),
            None,
            &MindCapabilities {
                services: bare_services(),
                router: None,
                reasoner: Some(&reasoner),
                policy_hook: Some(&policy),
                ..bare_caps()
            },
        )
        .await
        .expect("replayed absorb");

    assert_eq!(replay, held);
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert!(seen.lock().expect("seen").is_empty());
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
}

#[tokio::test]
async fn a_policy_rejection_drops_over_the_cited_evidence() {
    let (workflows, recorded, seen) = absorb(pending_candidate());
    let policy = RecordingPolicy {
        decision: PolicyDecision::Reject {
            reason: "the gate record is not trusted".to_string(),
        },
        seen: Arc::clone(&seen),
    };
    let verdict = json!({
        "action": "update",
        "record_id": "rec_gate",
        "evidence_ids": ["rec_gate"]
    });
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(verdict)),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Dropped {
            candidate_id: "cnd_1".to_string(),
        }]
    );
    let reviews = recorded.reviews.lock().expect("reviews");
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0]["decision"]["action"], "drop");
    assert_eq!(
        reviews[0]["decision"]["rationale"],
        "the gate record is not trusted"
    );
    assert_eq!(
        reviews[0]["cited"],
        json!([{ "record_id": "rec_gate", "revision": 3 }])
    );
}

#[tokio::test]
async fn a_consumed_candidate_reports_its_recorded_outcome() {
    let (workflows, recorded, _) = absorb(consumed_candidate());
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&UnreachableReasoner),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_new".to_string()],
        }]
    );
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
}

#[tokio::test]
async fn no_reasoner_replay_reports_the_recorded_outcome() {
    let (workflows, recorded, _) = absorb_replayed(consumed_candidate());
    let caps = bare_caps();

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_new".to_string()],
        }]
    );
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
}

#[tokio::test]
async fn a_dismissed_candidate_reports_the_record_it_updated() {
    let (workflows, recorded, _) = absorb_after_update(dismissed_candidate(), Some("rec_gate"));
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&UnreachableReasoner),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_gate".to_string()],
        }]
    );
    let keys = recorded.update_keys.lock().expect("update keys");
    assert_eq!(keys.len(), 1);
    assert!(keys[0].starts_with("absorb-"));
}

#[tokio::test]
async fn a_dismissed_candidate_without_a_settled_update_is_dropped() {
    let (workflows, recorded, _) = absorb(dismissed_candidate());
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&UnreachableReasoner),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");

    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Dropped {
            candidate_id: "cnd_1".to_string(),
        }]
    );
    assert_eq!(recorded.update_keys.lock().expect("update keys").len(), 1);
}

struct StubLens;

impl DomainLens for StubLens {
    fn describe(&self, task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        assert_eq!(task_kind, CognitiveTaskKind::Absorb);
        LensOutput {
            persona_and_stance: "a gate warden",
            salience_criteria: "anything that changes the watch",
            evidence_bar: "one named record",
            redlines: &["never invent a record id"],
        }
    }

    fn validate_proposal(
        &self,
        _draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Promotes only when the lens block reached the prompt, recording the system
/// prompt and the user payload so two runs can be compared for everything but
/// the lens.
struct LensAwareReasoner(Arc<Mutex<Option<(String, String)>>>);

#[async_trait]
impl Reasoner for LensAwareReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        *self.0.lock().expect("prompt") = Some((
            request.system_prompt.to_string(),
            request.user_payload.to_string(),
        ));
        Ok(json!({ "action": "promote", "evidence_ids": [] }))
    }
}

#[tokio::test]
async fn a_lens_adds_its_domain_guidance_to_the_absorb_prompt() {
    let (workflows, _, seen) = absorb(pending_candidate());
    let prompt = Arc::new(Mutex::new(None));
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&seen),
    };
    let reasoner = LensAwareReasoner(Arc::clone(&prompt));
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), Some(&StubLens), &caps)
        .await
        .expect("absorb");

    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    let (prompt, _payload) = prompt.lock().expect("prompt").clone().expect("prompt");
    assert!(prompt.starts_with("Decide what one captured memory candidate"));
    assert!(prompt.contains("## Domain guidance"));
    assert!(prompt.contains("a gate warden"));
    assert!(prompt.contains("- never invent a record id"));
}

/// One deliberation over a fixed snapshot, recording every settlement it is
/// asked to commit.
struct DeliberateDouble {
    snapshot: DeliberateSnapshot,
    snapshots: Arc<AtomicUsize>,
    results: Mutex<std::collections::VecDeque<Result<u64, SpiError>>>,
    settlements: Arc<Mutex<Vec<Value>>>,
    citations: Arc<Mutex<Vec<(String, u64)>>>,
    deadlines: Arc<Mutex<Vec<(std::time::Instant, std::time::Instant)>>>,
}

impl DeliberateDouble {
    fn new() -> Self {
        Self::serving(3)
    }

    /// One double whose single served record carries `revision`, so a test can
    /// hand the projection a stored revision the judgment wire cannot carry.
    fn serving(revision: u64) -> Self {
        Self {
            snapshot: DeliberateSnapshot {
                records: vec![record("rec_gate", "the north gate is closed", revision)],
                cognition: Vec::new(),
                carrier_revision: 1,
                mind_state: None,
            },
            snapshots: Arc::new(AtomicUsize::new(0)),
            results: Mutex::new(std::collections::VecDeque::new()),
            settlements: Arc::new(Mutex::new(Vec::new())),
            citations: Arc::new(Mutex::new(Vec::new())),
            deadlines: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn failing(error: SpiError) -> Self {
        let double = Self::new();
        double
            .results
            .lock()
            .expect("results")
            .push_back(Err(error));
        double
    }

    fn then_settling(self, version: u64) -> Self {
        self.results.lock().expect("results").push_back(Ok(version));
        self
    }

    fn snapshots(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.snapshots)
    }

    fn settlements(&self) -> Arc<Mutex<Vec<Value>>> {
        Arc::clone(&self.settlements)
    }

    fn citations(&self) -> Arc<Mutex<Vec<(String, u64)>>> {
        Arc::clone(&self.citations)
    }

    /// Every received deadline paired with the instant the double observed it.
    fn deadlines(&self) -> Arc<Mutex<Vec<(std::time::Instant, std::time::Instant)>>> {
        Arc::clone(&self.deadlines)
    }
}

#[async_trait]
impl WorkflowBinding for DeliberateDouble {
    async fn recall_snapshot(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        unserved()
    }

    async fn recall_vectors(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: &EmbeddingIdentity,
        _expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        unserved()
    }

    async fn capture(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        unserved()
    }

    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        _pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        unserved()
    }

    async fn review_candidate(
        &self,
        _principal: &Principal,
        _request: &MemoryCandidatesReviewRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _update: &MemoryRecordsUpdateRequest,
        _dismiss: &MemoryCandidatesDismissRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        unserved()
    }

    async fn settle_recall(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: Option<&EmbeddingIdentity>,
        _expected: &SnapshotFact,
        _fills: &[RecordFill],
        _plan: &KnowledgeReadPlan,
        _knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        unserved()
    }

    async fn fill_record_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _identity: &EmbeddingIdentity,
        _fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        unserved()
    }

    async fn deliberate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        Ok(self.snapshot.clone())
    }

    async fn commit_cognition(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _expected_carrier_revision: u64,
        record: Value,
        cited: &[CitedRecord],
        deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        self.deadlines
            .lock()
            .expect("deadlines")
            .push((deadline, std::time::Instant::now()));
        self.settlements.lock().expect("settlements").push(record);
        self.citations.lock().expect("citations").extend(
            cited
                .iter()
                .map(|record| (record.record_id.clone(), record.revision)),
        );
        let queued = self.results.lock().expect("results").pop_front();
        match queued {
            Some(result) => result,
            None => Ok(self.snapshot.carrier_revision + 1),
        }
    }
}

fn deliberate_holder() -> CognitionReference {
    serde_json::from_value(json!({
        "kind": "knowledge_entry",
        "namespace": "mindcore",
        "id": "ke_wren"
    }))
    .expect("holder")
}

fn deliberate_target() -> CognitionTarget {
    serde_json::from_value(json!({
        "carrier": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke_shared_gate"
        },
        "target_id": "prop_gate_closed",
        "kind": "proposition"
    }))
    .expect("target")
}

fn promote_verdict() -> Value {
    json!({
        "recommendation": { "kind": "promote", "target_kind": "adr" },
        "rationale": "the gate test passed on the supplied evidence",
        "evidence_ids": ["ev_test"],
        "record_ids": ["rec_gate"],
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
                "kind": "evidence",
                "evidence": [
                    { "kind": "memory_record", "namespace": "mindcore", "id": "rec_gate" }
                ]
            }
        }
    })
}

struct DeliberateReasoner {
    verdict: Value,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Reasoner for DeliberateReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(request.task_kind, CognitiveTaskKind::Deliberate);
        assert!(request
            .system_prompt
            .starts_with("Deliberate what one cognition holder"));
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.verdict.clone())
    }
}

/// A policy that must never be reached.
struct UnreachablePolicy;

#[async_trait]
impl PolicyHook for UnreachablePolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        panic!("this proposal must not reach the policy hook");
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

/// Holds every cognition draft for human review.
struct HoldingPolicy;

#[async_trait]
impl PolicyHook for HoldingPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::RequireHumanReview {
            reason: "a human must read this one".to_string(),
        })
    }
}

/// Records the validated draft it was handed, then refuses an ADR promotion.
struct RefusingAdrLens(Arc<Mutex<Option<String>>>);

impl DomainLens for RefusingAdrLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "an engineering evaluator",
            salience_criteria: "test and CI evidence",
            evidence_bar: "reproducible on the head commit",
            redlines: &["never promote an unverified observation to an ADR"],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        admitted: &[&str],
    ) -> Result<(), String> {
        let ProposalDraft::Cognition {
            recommendation,
            cited_ids,
            ..
        } = draft
        else {
            panic!("a deliberate proposal is a cognition draft");
        };
        let Recommendation::Promote { target_kind } = recommendation else {
            panic!("expected a promotion");
        };
        assert_eq!(*target_kind, "adr");
        assert_eq!(*cited_ids, ["ev_test", "rec_gate"]);
        assert_eq!(admitted, ["ev_test", "rec_gate"]);
        *self.0.lock().expect("draft") = Some(target_kind.clone());
        Err("an unverified observation cannot become an ADR".to_string())
    }
}

/// The refusal a binding returns when the marker its run owed could not be
/// written, after the capture it names had already committed.
fn marker_write_failed() -> SpiError {
    SpiError::Settlement(spoke_operations::SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "the absorb decision could not be written".to_string(),
        details: None,
    })
}

fn revision_conflict() -> SpiError {
    SpiError::Settlement(spoke_operations::SpokeReject {
        code: SpokeRejectCode::RevisionConflict,
        message: "the snapshot moved".to_string(),
        details: None,
    })
}

/// The refusal a binding returns when it cannot tell whether its write
/// committed.
fn uncertain_write() -> SpiError {
    SpiError::Settlement(spoke_operations::SpokeReject {
        code: SpokeRejectCode::OutcomeUncertain,
        message: "the commit outcome is unknown".to_string(),
        details: None,
    })
}

/// PAC: a Cognition proposal resting on basis evidence that carries no source anchor is refused by
/// name, and nothing is settled.
#[tokio::test]
async fn deliberate_refuses_a_basis_record_without_a_source_anchor() {
    let mut binding = DeliberateDouble::new();
    match &mut binding.snapshot.records[0] {
        RetainedRecord::LiveRecord(record) => record.provenance.anchors.clear(),
        RetainedRecord::TombstonedRecord(record) => record.provenance.anchors.clear(),
    }
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    match workflows
        .deliberate(&principal(), request, None, &caps)
        .await
    {
        Err(SpiError::InvalidReasonerOutput(message)) => assert_eq!(
            message, "record id rec_gate carries no source anchor",
            "the refusal names the anchor-less record"
        ),
        other => panic!("an anchor-less basis record must be refused, got {other:?}"),
    }
    assert!(
        settlements.lock().expect("settlements").is_empty(),
        "a refused proposal settles nothing"
    );
}

/// PAC: every memory reference a judgment would carry must be anchored, not only the basis one. A
/// visible record cited only through `record_ids` is refused by its own id, and nothing settles.
#[tokio::test]
async fn deliberate_refuses_an_unanchored_record_cited_only_in_record_ids() {
    let mut binding = DeliberateDouble::new();
    binding
        .snapshot
        .records
        .push(record("rec_plain", "a second, unanchored record", 2));
    match &mut binding.snapshot.records[1] {
        RetainedRecord::LiveRecord(record) => record.provenance.anchors.clear(),
        RetainedRecord::TombstonedRecord(record) => record.provenance.anchors.clear(),
    }
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let mut verdict = promote_verdict();
    verdict["record_ids"] = json!(["rec_gate", "rec_plain"]);
    let reasoner = DeliberateReasoner {
        verdict,
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    match workflows
        .deliberate(&principal(), request, None, &caps)
        .await
    {
        Err(SpiError::InvalidReasonerOutput(message)) => assert_eq!(
            message, "record id rec_plain carries no source anchor",
            "the refusal names the unanchored citation, not the valid basis"
        ),
        other => panic!("an anchor-less citation must be refused, got {other:?}"),
    }
    assert!(
        settlements.lock().expect("settlements").is_empty(),
        "a refused proposal settles nothing"
    );
}

/// A `none` verdict still publishes a judgment whose evidence names its cited records, so an
/// unanchored cited-only record is refused and nothing settles.
#[tokio::test]
async fn deliberate_refuses_an_unanchored_record_cited_in_a_none_verdict() {
    let mut binding = DeliberateDouble::new();
    binding
        .snapshot
        .records
        .push(record("rec_plain", "a context record", 2));
    match &mut binding.snapshot.records[1] {
        RetainedRecord::LiveRecord(record) => record.provenance.anchors.clear(),
        RetainedRecord::TombstonedRecord(record) => record.provenance.anchors.clear(),
    }
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: json!({
            "recommendation": { "kind": "none" },
            "rationale": "the evidence says nothing new",
            "evidence_ids": ["ev_test"],
            "record_ids": ["rec_plain"]
        }),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    match workflows
        .deliberate(&principal(), request, None, &caps)
        .await
    {
        Err(SpiError::InvalidReasonerOutput(message)) => assert_eq!(
            message, "record id rec_plain carries no source anchor",
            "the refusal names the unanchored citation"
        ),
        other => panic!("an anchorless none citation must be refused, got {other:?}"),
    }
    assert!(
        settlements.lock().expect("settlements").is_empty(),
        "a refused proposal settles nothing"
    );
}

/// The proposal check reads the persisted capture carrier: a `source_id` and the
/// `mindcore.quote_span` a capture writes. A bare `span` with no promised key is not anchored.
#[tokio::test]
async fn deliberate_refuses_a_record_whose_anchor_omits_the_quote_span() {
    let mut binding = DeliberateDouble::new();
    let span_only: Vec<spoke_schemas::retained_record::SourceAnchor> =
        serde_json::from_value(json!([{
            "schema_version": 1,
            "source_id": "docs/rec_gate",
            "span": { "start": 0, "end": 20 },
            "extensions": {}
        }]))
        .expect("a span-only anchor");
    match &mut binding.snapshot.records[0] {
        RetainedRecord::LiveRecord(record) => record.provenance.anchors = span_only,
        RetainedRecord::TombstonedRecord(record) => record.provenance.anchors = span_only,
    }
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    match workflows
        .deliberate(&principal(), request, None, &caps)
        .await
    {
        Err(SpiError::InvalidReasonerOutput(message)) => assert_eq!(
            message, "record id rec_gate carries no source anchor",
            "a span without the promised quote_span is not anchored"
        ),
        other => panic!("an anchor without the quote_span must be refused, got {other:?}"),
    }
    assert!(
        settlements.lock().expect("settlements").is_empty(),
        "a refused proposal settles nothing"
    );
}

#[tokio::test]
async fn deliberate_settles_the_stamped_record_onto_the_committed_carrier() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let citations = binding.citations();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let outcome = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect("deliberate");

    let DeliberateOutcome::Settled {
        record,
        mind_state_version,
        judgment,
        ..
    } = outcome
    else {
        panic!("expected a settlement, got {outcome:?}");
    };
    assert_eq!(mind_state_version, 2);
    assert!(
        validate_judgment_typed(&judgment).is_ok(),
        "a returned judgment always passes the released validator"
    );
    let wire = serde_json::to_value(&judgment).expect("judgment serializes");
    assert_eq!(wire["verdict"]["outcome"], json!("mindcore:settled"));
    assert_eq!(
        wire["target"],
        json!({
            "kind": "proposition",
            "id": "prop_gate_closed",
            "namespace": "mindcore",
        })
    );
    assert_eq!(
        wire["evidence"],
        json!([{
            "kind": "memory_record",
            "namespace": "mindcore",
            "id": "rec_gate",
            "revision": 3,
        }]),
        "the evidence pins the revisions the snapshot served"
    );
    let settled = settlements.lock().expect("settlements");
    assert_eq!(settled.len(), 1);
    let stored = &settled[0];
    assert_eq!(stored["holder"], json!(holder));
    assert_eq!(stored["target"], json!(target));
    assert_eq!(stored["view"], "current");
    assert_eq!(stored["assessor"]["id"], "prn_1");
    assert_eq!(stored["assessment_context"]["context_id"], "subj_1");
    assert!(stored["record_id"]
        .as_str()
        .expect("stamped record id")
        .starts_with("cog_"));
    assert_eq!(
        serde_json::to_value(&record).expect("record serializes"),
        *stored
    );
    assert_eq!(
        citations.lock().expect("citations").as_slice(),
        [("rec_gate".to_string(), 3)]
    );
}

/// The settle hands the binding the request's one deadline, computed from the
/// call's own start, so the binding can bound its store-connection wait. The
/// reasoner delays long enough that a deadline computed at the commit would
/// lose that delay and land visibly later.
#[tokio::test]
async fn deliberate_hands_the_binding_its_request_deadline() {
    /// The provider delay, so the settle reaches the binding well after the
    /// call's start.
    const REASONER_DELAY: std::time::Duration = std::time::Duration::from_millis(200);
    /// Slack over the deadline's own computation: room for a scheduler pause
    /// between the test's `start` sample and the SPI's deadline. This measures
    /// scheduler latency, not a product invariant, so it stays half the
    /// reasoner delay a commit-time recomputation would add.
    const GRANULARITY: std::time::Duration = std::time::Duration::from_millis(100);

    let binding = DeliberateDouble::new();
    let deadlines = binding.deadlines();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner_entered = Arc::new(Mutex::new(None));
    let reasoner_handed = Arc::new(Mutex::new(None));
    let reasoner = SlowReasoner::new(
        REASONER_DELAY,
        Arc::clone(&reasoner_entered),
        Arc::clone(&reasoner_handed),
    );
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let timeout = std::time::Duration::from_secs(30);
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout,
    };

    let start = std::time::Instant::now();
    let outcome = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect("deliberate");
    assert!(matches!(outcome, DeliberateOutcome::Settled { .. }));

    let handed = deadlines.lock().expect("deadlines");
    assert_eq!(
        handed.len(),
        1,
        "one settlement hands one deadline to the binding"
    );
    let (deadline, entry) = handed[0];
    let entered = reasoner_entered
        .lock()
        .expect("reasoner entry")
        .expect("the reasoner must have run");
    let verdict_handed = reasoner_handed
        .lock()
        .expect("reasoner hand-off")
        .expect("the reasoner must have answered");
    assert!(
        deadline >= start + timeout,
        "the deadline is the call's own start plus the timeout, never shorter"
    );
    assert!(
        deadline <= start + timeout + GRANULARITY,
        "the deadline is computed at the call's start, before the reasoner ran, \
         so it was not recomputed from now at the commit"
    );
    assert!(entered >= start, "the reasoner runs after the call starts");
    assert!(
        verdict_handed.saturating_duration_since(entered) >= REASONER_DELAY,
        "the reasoner delay must actually elapse before it answers"
    );
    assert!(
        entry >= verdict_handed,
        "the binding is reached only after the verdict"
    );
    assert!(
        entry.saturating_duration_since(start) >= REASONER_DELAY,
        "the reasoner delay must actually elapse before the binding is reached"
    );
}

#[tokio::test]
async fn an_empty_explicit_assessment_context_is_a_caller_input_error() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: Some(""),
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let error = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect_err("an empty context id is not a context");
    assert!(
        matches!(error, SpiError::InvalidInput(_)),
        "the caller's own field must not be blamed on the reasoner, got {error:?}"
    );
    assert!(
        settlements.lock().expect("settlements").is_empty(),
        "a rejected input writes nothing"
    );
}

#[tokio::test]
async fn deliberate_refuses_fabricated_references_before_any_write() {
    let mut verdicts = vec![
        {
            let mut verdict = promote_verdict();
            verdict["evidence_ids"] = json!(["ev_ghost"]);
            verdict
        },
        {
            let mut verdict = promote_verdict();
            verdict["record_ids"] = json!(["rec_ghost"]);
            verdict
        },
        {
            let mut verdict = promote_verdict();
            verdict["record"]["basis"]["evidence"][0]["id"] = json!("rec_ghost");
            verdict
        },
        {
            let mut verdict = promote_verdict();
            verdict["record"]["basis"]["evidence"][0]["namespace"] = json!("external");
            verdict
        },
        {
            let mut verdict = promote_verdict();
            verdict["record"]["basis"]["evidence"][0]["kind"] = json!("knowledge_entry");
            verdict
        },
        {
            let mut verdict = promote_verdict();
            verdict["record_ids"] = json!([]);
            verdict
        },
        {
            let mut verdict = promote_verdict();
            verdict["record"]["basis"]["evidence"][0]["id"] = json!("ev_test");
            verdict
        },
    ];
    for verdict in verdicts.drain(..) {
        let binding = DeliberateDouble::new();
        let settlements = binding.settlements();
        let workflows = SpiMindWorkflows::new(binding);
        let reasoner = DeliberateReasoner {
            verdict,
            calls: Arc::new(AtomicUsize::new(0)),
        };
        let policy = AutoPolicy;
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            reasoner: Some(&reasoner),
            policy_hook: Some(&policy),
            ..bare_caps()
        };
        let holder = deliberate_holder();
        let target = deliberate_target();
        let evidence = [Evidence {
            id: "ev_test",
            text: "the gate test passed on this commit",
        }];
        let request = DeliberateRequest {
            space_id: "spc_1",
            subject_id: Some("subj_1"),
            assessment_context_id: None,
            holder: &holder,
            target: &target,
            evidence: &evidence,
            timeout: std::time::Duration::from_secs(30),
        };

        let error = workflows
            .deliberate(&principal(), request, None, &caps)
            .await
            .expect_err("a fabricated reference must be refused");

        assert!(
            matches!(error, SpiError::InvalidReasonerOutput(_)),
            "expected an invalid verdict, got {error:?}"
        );
        assert!(settlements.lock().expect("settlements").is_empty());
    }
}

#[tokio::test]
async fn deliberate_lens_violation_refuses_before_policy_and_write() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let lens = RefusingAdrLens(Arc::new(Mutex::new(None)));
    let policy = UnreachablePolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let error = workflows
        .deliberate(&principal(), request, Some(&lens), &caps)
        .await
        .expect_err("a lens redline must refuse the proposal");

    assert!(
        matches!(error, SpiError::PolicyRejected(_)),
        "expected a policy refusal, got {error:?}"
    );
    assert_eq!(
        lens.0.lock().expect("draft").as_deref(),
        Some("adr"),
        "the lens saw the structured recommendation"
    );
    assert!(settlements.lock().expect("settlements").is_empty());
}

/// Refuses a `none` recommendation: this domain needs a record for every
/// deliberation, so its redline binds even when nothing would be written.
struct RefusingNoneLens(Arc<Mutex<Option<bool>>>);

impl DomainLens for RefusingNoneLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "an auditor",
            salience_criteria: "anything that changes the record",
            evidence_bar: "the supplied evidence",
            redlines: &["never leave a deliberation without a record"],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        let ProposalDraft::Cognition {
            recommendation,
            record,
            ..
        } = draft
        else {
            panic!("a deliberate proposal is a cognition draft");
        };
        assert!(matches!(recommendation, Recommendation::None));
        assert!(record.is_none(), "a none recommendation carries no record");
        *self.0.lock().expect("draft") = Some(true);
        Err("this domain requires a record for every deliberation".to_string())
    }
}

#[tokio::test]
async fn deliberate_lens_refuses_a_none_recommendation() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: json!({
            "recommendation": { "kind": "none" },
            "rationale": "the evidence says nothing new",
            "evidence_ids": ["ev_test"],
            "record_ids": ["rec_gate"]
        }),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let lens = RefusingNoneLens(Arc::new(Mutex::new(None)));
    let policy = UnreachablePolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let error = workflows
        .deliberate(&principal(), request, Some(&lens), &caps)
        .await
        .expect_err("a lens redline binds a none recommendation too");

    assert!(
        matches!(error, SpiError::PolicyRejected(_)),
        "expected a policy refusal, got {error:?}"
    );
    assert_eq!(
        *lens.0.lock().expect("draft"),
        Some(true),
        "the lens saw the none recommendation"
    );
    assert!(settlements.lock().expect("settlements").is_empty());
}

/// A reasoner that never resolves: only the deadline can end the call.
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

/// A reasoner that answers its verdict only after a real delay, so the settle
/// reaches the binding long after the call's own start. It records when it was
/// entered and when it handed the verdict back.
struct SlowReasoner {
    delay: std::time::Duration,
    entered: Arc<Mutex<Option<std::time::Instant>>>,
    handed: Arc<Mutex<Option<std::time::Instant>>>,
}

impl SlowReasoner {
    fn new(
        delay: std::time::Duration,
        entered: Arc<Mutex<Option<std::time::Instant>>>,
        handed: Arc<Mutex<Option<std::time::Instant>>>,
    ) -> Self {
        Self {
            delay,
            entered,
            handed,
        }
    }
}

#[async_trait]
impl Reasoner for SlowReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        *self.entered.lock().expect("reasoner entry") = Some(std::time::Instant::now());
        tokio::time::sleep(self.delay).await;
        *self.handed.lock().expect("reasoner hand-off") = Some(std::time::Instant::now());
        Ok(promote_verdict())
    }
}

/// A provider that never answers: its guard records that the deadline dropped it.
struct HungDroppingReasoner(Arc<AtomicBool>);

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl Reasoner for HungDroppingReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let _guard = DropFlag(Arc::clone(&self.0));
        std::future::pending::<()>().await;
        unreachable!("a pending provider never answers")
    }
}

/// A policy that never resolves: only the deadline can end the call.
struct HungPolicy;

#[async_trait]
impl PolicyHook for HungPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        std::future::pending().await
    }
}

/// The deadline under test, and the outer guard that fails the run instead of
/// hanging if a provider is awaited rather than dropped.
const TIGHT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(10);
const CANCELLATION_GUARD: std::time::Duration = std::time::Duration::from_secs(5);

/// A bare poll loop: poll, and while still pending wait a millisecond and poll
/// again. The single-threaded timer never wakes its caller, so the host drives
/// the wait itself.
fn drive<F: std::future::Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    let started = std::time::Instant::now();
    loop {
        if let Poll::Ready(outcome) = future.as_mut().poll(&mut context) {
            return outcome;
        }
        assert!(
            started.elapsed() < CANCELLATION_GUARD,
            "the bare loop must not wait past the guard"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The single-threaded composition under a caller-driven poll loop: no thread,
/// no waker delivery, and the hung provider is dropped at the deadline.
#[test]
fn a_hung_provider_is_dropped_at_its_deadline_on_a_bare_poll_loop() {
    let dropped = Arc::new(AtomicBool::new(false));
    let services = HostServices::single_threaded();
    let workflows = SpiMindWorkflows::new(DeliberateDouble::new());
    let reasoner = HungDroppingReasoner(Arc::clone(&dropped));
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: &services,
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let timeout = std::time::Duration::from_millis(25);
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout,
    };

    let started = std::time::Instant::now();
    let error = drive(workflows.deliberate(&principal(), request, None, &caps))
        .expect_err("a hung provider settles nothing");
    let elapsed = started.elapsed();

    assert!(matches!(error, SpiError::DeadlineExceeded));
    assert!(
        dropped.load(Ordering::SeqCst),
        "the provider future is dropped at expiry"
    );
    assert!(
        elapsed >= timeout,
        "the deadline is honoured, not shortened: {elapsed:?}"
    );
    assert!(
        elapsed < CANCELLATION_GUARD,
        "the wait ends at its deadline: {elapsed:?}"
    );
}

#[tokio::test]
async fn deliberate_drops_a_hung_reasoner_at_the_deadline() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let services = deadline_services();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = HungReasoner;
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: &services,
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: TIGHT_TIMEOUT,
    };

    let outcome = tokio::time::timeout(
        CANCELLATION_GUARD,
        workflows.deliberate(&principal(), request, None, &caps),
    )
    .await
    .expect("a hung reasoner must not block the call");
    let error = outcome.expect_err("a hung reasoner settles nothing");

    assert!(matches!(error, SpiError::DeadlineExceeded));
    assert!(settlements.lock().expect("settlements").is_empty());
}

/// One call's services are its own: the engine holds no timer, so the timer its
/// capabilities carry ends a hung provider's wait.
#[tokio::test]
async fn deliberate_bounds_the_call_by_the_capabilities_timer() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let services = deadline_services();
    let reasoner = HungReasoner;
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: &services,
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: TIGHT_TIMEOUT,
    };

    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(
        CANCELLATION_GUARD,
        workflows.deliberate(&principal(), request, None, &caps),
    )
    .await
    .expect("the call's own timer ends the wait");
    let elapsed = started.elapsed();
    let error = outcome.expect_err("a hung provider settles nothing");

    assert!(matches!(error, SpiError::DeadlineExceeded));
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "the capabilities' timer ends the wait, not a later wake: {elapsed:?}"
    );
    assert!(settlements.lock().expect("settlements").is_empty());
}

#[tokio::test]
async fn deliberate_starts_no_write_after_the_policy_overran_the_deadline() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let services = deadline_services();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = HungPolicy;
    let caps = MindCapabilities {
        services: &services,
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: TIGHT_TIMEOUT,
    };

    let outcome = tokio::time::timeout(
        CANCELLATION_GUARD,
        workflows.deliberate(&principal(), request, None, &caps),
    )
    .await
    .expect("a hung policy must not block the call");
    let error = outcome.expect_err("a policy that ran past the deadline starts no write");

    assert!(matches!(error, SpiError::DeadlineExceeded));
    assert!(settlements.lock().expect("settlements").is_empty());
}

#[tokio::test]
async fn deliberate_retries_a_stale_carrier_twice_then_surfaces_it() {
    let binding = DeliberateDouble::failing(revision_conflict());
    binding
        .results
        .lock()
        .expect("results")
        .push_back(Err(revision_conflict()));
    binding
        .results
        .lock()
        .expect("results")
        .push_back(Err(revision_conflict()));
    let snapshots = binding.snapshots();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let calls = Arc::new(AtomicUsize::new(0));
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::clone(&calls),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let error = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect_err("an exhausted retry budget surfaces the conflict");

    assert!(
        matches!(error, SpiError::Settlement(ref reject) if reject.code == SpokeRejectCode::RevisionConflict),
        "expected the conflict to surface, got {error:?}"
    );
    assert_eq!(
        snapshots.load(Ordering::SeqCst),
        3,
        "one attempt plus two retries"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "every attempt reasons again"
    );
    assert_eq!(settlements.lock().expect("settlements").len(), 3);
}

#[tokio::test]
async fn deliberate_retries_a_stale_carrier_until_the_snapshot_holds() {
    let binding = DeliberateDouble::failing(revision_conflict()).then_settling(4);
    let snapshots = binding.snapshots();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let outcome = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect("the fresh snapshot settles");

    assert!(matches!(
        outcome,
        DeliberateOutcome::Settled {
            mind_state_version: 4,
            ..
        }
    ));
    assert_eq!(snapshots.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn deliberate_does_not_retry_a_refusal_or_an_uncertain_write() {
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };
    let refusing = RefusingBinding(SpiError::Settlement(spoke_operations::SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "no admission".to_string(),
        details: None,
    }));
    let workflows = SpiMindWorkflows::new(refusing);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let error = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect_err("a refused read does not settle");
    assert!(matches!(
        error,
        SpiError::Settlement(ref reject) if reject.code == SpokeRejectCode::NotAuthorized
    ));

    let binding = DeliberateDouble::failing(uncertain_write());
    let snapshots = binding.snapshots();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let error = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect_err("an uncertain outcome is not a clean refusal");
    assert!(
        matches!(
            &error,
            SpiError::Settlement(reject) if reject.code == SpokeRejectCode::OutcomeUncertain
        ),
        "the typed uncertain refusal must travel unchanged, got {error:?}"
    );
    assert_eq!(snapshots.load(Ordering::SeqCst), 1);
    assert_eq!(settlements.lock().expect("settlements").len(), 1);
}

#[tokio::test]
async fn deliberate_none_recommendation_writes_nothing() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: json!({
            "recommendation": { "kind": "none" },
            "rationale": "the evidence says nothing new",
            "evidence_ids": ["ev_test"],
            "record_ids": []
        }),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = UnreachablePolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let outcome = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect("deliberate");

    let DeliberateOutcome::NoChange { judgment, .. } = outcome else {
        panic!("expected no change, got {outcome:?}");
    };
    assert!(
        validate_judgment_typed(&judgment).is_ok(),
        "an uncited judgment still validates"
    );
    let wire = serde_json::to_value(&judgment).expect("judgment serializes");
    assert_eq!(wire["verdict"]["outcome"], json!("mindcore:no_change"));
    assert_eq!(
        wire["evidence"],
        json!([]),
        "no record is cited, so the evidence is empty rather than invented"
    );
    assert!(settlements.lock().expect("settlements").is_empty());
}

#[tokio::test]
async fn deliberate_needs_review_carries_the_pending_judgment_and_writes_nothing() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = HoldingPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let outcome = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect("deliberate");

    let DeliberateOutcome::NeedsReview { judgment, .. } = outcome else {
        panic!("expected a held draft, got {outcome:?}");
    };
    assert!(
        validate_judgment_typed(&judgment).is_ok(),
        "a held judgment always passes the released validator"
    );
    let wire = serde_json::to_value(&judgment).expect("judgment serializes");
    assert_eq!(wire["verdict"]["outcome"], json!("mindcore:needs_review"));
    assert_eq!(
        wire["evidence"],
        json!([{
            "kind": "memory_record",
            "namespace": "mindcore",
            "id": "rec_gate",
            "revision": 3,
        }])
    );
    assert!(
        settlements.lock().expect("settlements").is_empty(),
        "a held judgment commits nothing"
    );
}

/// A cited revision above the judgment wire's `2^53 - 1` integer ceiling is
/// one the page can serve and the released validator refuses. On an
/// auto-settle branch that refusal must land before `commit_cognition`: the
/// double records the settlement and answers success, so a misordered call
/// would still answer this projection refusal, and only the empty settlement
/// log below would catch it.
#[tokio::test]
async fn deliberate_refuses_a_cited_revision_the_released_validator_rejects() {
    let binding = DeliberateDouble::serving(u64::pow(2, 53));
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let error = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect_err("a judgment the validator refuses is never returned");

    let SpiError::Settlement(reject) = &error else {
        panic!("expected a settlement refusal, got {error:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("kind")),
        Some(&json!("judgment_projection"))
    );
    assert!(
        settlements.lock().expect("settlements").is_empty(),
        "the projection refusal lands before the commit"
    );
}

#[tokio::test]
async fn deliberate_without_a_reasoner_is_unavailable() {
    let binding = DeliberateDouble::new();
    let snapshots = binding.snapshots();
    let workflows = SpiMindWorkflows::new(binding);
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(30),
    };

    let error = workflows
        .deliberate(&principal(), request, None, &bare_caps())
        .await
        .expect_err("no reasoner, no verdict");

    assert!(matches!(error, SpiError::ReasonerUnavailable));
    assert_eq!(snapshots.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn deliberate_starts_no_attempt_once_the_deadline_passed() {
    let binding = DeliberateDouble::new();
    let snapshots = binding.snapshots();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::ZERO,
    };

    let error = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect_err("no attempt starts without elapsed-time budget");

    assert!(matches!(error, SpiError::DeadlineExceeded));
    assert_eq!(
        snapshots.load(Ordering::SeqCst),
        0,
        "no attempt, and so no retry, starts after the deadline"
    );
    assert!(settlements.lock().expect("settlements").is_empty());
}

#[tokio::test]
async fn deliberate_clamps_an_absurd_timeout_and_still_settles() {
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let reasoner = DeliberateReasoner {
        verdict: promote_verdict(),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];
    let request = DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder: &holder,
        target: &target,
        evidence: &evidence,
        timeout: std::time::Duration::MAX,
    };

    let outcome = workflows
        .deliberate(&principal(), request, None, &caps)
        .await
        .expect("a clamped deadline never refuses a call that fits inside it");

    assert!(matches!(outcome, DeliberateOutcome::Settled { .. }));
    assert_eq!(settlements.lock().expect("settlements").len(), 1);
}

/// Refuses every absorb decision: prompt fragments guide, but only this
/// deterministic check can refuse before the review write.
struct RefusingAbsorbLens;

impl DomainLens for RefusingAbsorbLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "a gate warden",
            salience_criteria: "anything that changes the watch",
            evidence_bar: "one named record",
            redlines: &["never promote without a witness"],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        admitted: &[&str],
    ) -> Result<(), String> {
        let ProposalDraft::Absorb {
            action,
            target_record_id,
            rationale,
            cited_ids,
        } = draft
        else {
            panic!("an absorb proposal is an absorb draft");
        };
        assert_eq!(*action, "promote");
        assert_eq!(*target_record_id, None);
        assert_eq!(*rationale, None, "a promotion gives no dismissal rationale");
        assert_eq!(*cited_ids, ["rec_gate"]);
        assert_eq!(admitted, ["rec_gate"]);
        Err("a promotion needs a witness the page does not hold".to_string())
    }
}

#[tokio::test]
async fn an_absorb_lens_violation_refuses_before_policy_and_write() {
    let (workflows, recorded, seen) = absorb(pending_candidate());
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&seen),
    };
    let reasoner = FixedVerdict(json!({ "action": "promote", "evidence_ids": ["rec_gate"] }));
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let error = workflows
        .absorb(
            &principal(),
            &capture_request(),
            Some(&RefusingAbsorbLens),
            &caps,
        )
        .await
        .expect_err("a lens redline must refuse the proposal");

    assert!(
        matches!(error, SpiError::PolicyRejected(_)),
        "expected a policy refusal, got {error:?}"
    );
    assert!(seen.lock().expect("seen").is_empty(), "policy never ran");
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
}

/// Refuses a dismissal whose validated rationale the domain will not stand
/// behind: citations alone do not tell two dismissals apart.
struct RefusingDismissLens;

impl DomainLens for RefusingDismissLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "a gate warden",
            salience_criteria: "anything that changes the watch",
            evidence_bar: "one named record",
            redlines: &["a dismissal must name what the record gets wrong"],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        admitted: &[&str],
    ) -> Result<(), String> {
        let ProposalDraft::Absorb {
            action,
            target_record_id,
            rationale,
            cited_ids,
        } = draft
        else {
            panic!("an absorb proposal is an absorb draft");
        };
        assert_eq!(*action, "dismiss");
        assert_eq!(*target_record_id, None);
        assert_eq!(admitted, ["rec_gate"]);
        assert_eq!(*cited_ids, ["rec_gate"]);
        assert_eq!(*rationale, Some("this adds nothing worth keeping"));
        Err("a dismissal needs a reason the domain accepts".to_string())
    }
}

#[tokio::test]
async fn an_absorb_lens_enforces_a_redline_on_the_dismissal_rationale() {
    let (workflows, recorded, seen) = absorb(pending_candidate());
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&seen),
    };
    let reasoner = FixedVerdict(json!({
        "action": "dismiss",
        "rationale": "this adds nothing worth keeping",
        "evidence_ids": ["rec_gate"],
    }));
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let error = workflows
        .absorb(
            &principal(),
            &capture_request(),
            Some(&RefusingDismissLens),
            &caps,
        )
        .await
        .expect_err("a lens redline on the rationale must refuse the proposal");

    assert!(
        matches!(error, SpiError::PolicyRejected(_)),
        "expected a policy refusal, got {error:?}"
    );
    assert!(seen.lock().expect("seen").is_empty(), "policy never ran");
    assert!(recorded.reviews.lock().expect("reviews").is_empty());
}

/// The observations the engineering fixture has independently verified as
/// reproducible test/CI/performance evidence. A record's text, a verdict's
/// rationale or a target label never adds to this set.
const VERIFIED_EVIDENCE: &[&str] = &["ev_test"];

/// Engineering-evaluator lens: a second domain over the same engine.
struct EngineeringEvaluatorLens;

impl DomainLens for EngineeringEvaluatorLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "an engineering evaluator weighing test, CI and performance signal",
            salience_criteria: "test, CI and performance signals on the head commit",
            evidence_bar: "reproducible evidence: a named test, CI run or benchmark",
            redlines: &["never promote an unverified observation to an ADR"],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        admitted: &[&str],
    ) -> Result<(), String> {
        let ProposalDraft::Cognition {
            recommendation: Recommendation::Promote { target_kind },
            cited_ids,
            ..
        } = draft
        else {
            return Ok(());
        };
        if target_kind != "adr" {
            return Ok(());
        }
        if cited_ids
            .iter()
            .any(|id| VERIFIED_EVIDENCE.contains(id) && admitted.contains(id))
        {
            return Ok(());
        }
        Err("an ADR cites no test, CI or performance observation this fixture verified".to_string())
    }
}

/// Nexus-style narrative lens over the same trait: no redline against the
/// proposal this domain is asked to accept.
struct NarrativeLens;

impl DomainLens for NarrativeLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "a narrative continuity editor for the Nexus chronicle",
            salience_criteria: "voice, motive and continuity of the told events",
            evidence_bar: "a cited passage of the supplied narrative record",
            redlines: &["never contradict a settled scene"],
        }
    }

    fn validate_proposal(
        &self,
        _draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        Ok(())
    }
}

/// The one request both domains deliberate over.
fn lens_request<'a>(
    holder: &'a CognitionReference,
    target: &'a CognitionTarget,
    evidence: &'a [Evidence<'a>],
) -> DeliberateRequest<'a> {
    DeliberateRequest {
        space_id: "spc_1",
        subject_id: Some("subj_1"),
        assessment_context_id: None,
        holder,
        target,
        evidence,
        timeout: std::time::Duration::from_secs(30),
    }
}

/// A promote-to-adr verdict citing exactly these ids. The rationale is model
/// text: it can claim verification but never confers it.
fn adr_verdict(rationale: &str, evidence_ids: &[&str], record_ids: &[&str]) -> Value {
    let mut verdict = promote_verdict();
    verdict["rationale"] = json!(rationale);
    verdict["evidence_ids"] = json!(evidence_ids);
    verdict["record_ids"] = json!(record_ids);
    verdict
}

/// Returns a fixed verdict and records the prompt it was handed, so two runs
/// over one request can be compared for everything but the lens.
struct PromptedVerdict {
    verdict: Value,
    prompt: Arc<Mutex<Option<(String, String)>>>,
}

#[async_trait]
impl Reasoner for PromptedVerdict {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        *self.prompt.lock().expect("prompt") = Some((
            request.system_prompt.to_string(),
            request.user_payload.to_string(),
        ));
        Ok(self.verdict.clone())
    }
}

#[tokio::test]
async fn only_the_lens_differs_across_the_narrative_and_engineering_deliberation() {
    let verdict = adr_verdict(
        "the gate test passed on the supplied evidence",
        &["ev_test"],
        &["rec_gate"],
    );
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];

    let narrative_prompt = Arc::new(Mutex::new(None));
    let narrative_reasoner = PromptedVerdict {
        verdict: verdict.clone(),
        prompt: Arc::clone(&narrative_prompt),
    };
    let narrative_policy = AutoPolicy;
    let narrative_caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&narrative_reasoner),
        policy_hook: Some(&narrative_policy),
        ..bare_caps()
    };
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let outcome = workflows
        .deliberate(
            &principal(),
            lens_request(&holder, &target, &evidence),
            Some(&NarrativeLens),
            &narrative_caps,
        )
        .await
        .expect("the narrative lens settles the promotion");
    assert!(matches!(outcome, DeliberateOutcome::Settled { .. }));
    assert_eq!(settlements.lock().expect("settlements").len(), 1);

    let engineering_prompt = Arc::new(Mutex::new(None));
    let engineering_reasoner = PromptedVerdict {
        verdict: verdict.clone(),
        prompt: Arc::clone(&engineering_prompt),
    };
    let engineering_policy = AutoPolicy;
    let engineering_caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&engineering_reasoner),
        policy_hook: Some(&engineering_policy),
        ..bare_caps()
    };
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);
    let outcome = workflows
        .deliberate(
            &principal(),
            lens_request(&holder, &target, &evidence),
            Some(&EngineeringEvaluatorLens),
            &engineering_caps,
        )
        .await
        .expect("the engineering lens settles the verified promotion");
    assert!(matches!(outcome, DeliberateOutcome::Settled { .. }));
    assert_eq!(settlements.lock().expect("settlements").len(), 1);

    let narrative = narrative_prompt
        .lock()
        .expect("prompt")
        .clone()
        .expect("prompt");
    let engineering = engineering_prompt
        .lock()
        .expect("prompt")
        .clone()
        .expect("prompt");
    assert_eq!(narrative.1, engineering.1, "only the lens input differs");
    assert!(narrative.0.contains("- never contradict a settled scene"));
    assert!(engineering
        .0
        .contains("test, CI and performance signals on the head commit"));
    assert!(engineering
        .0
        .contains("- never promote an unverified observation to an ADR"));
}

#[tokio::test]
async fn an_engineering_adr_needs_a_verified_citation_before_the_hook() {
    let holder = deliberate_holder();
    let target = deliberate_target();
    let evidence = [Evidence {
        id: "ev_test",
        text: "the gate test passed on this commit",
    }];

    let reasoner = DeliberateReasoner {
        verdict: adr_verdict(
            "verified: the gate test passed in CI on the head commit",
            &[],
            &["rec_gate"],
        ),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = UnreachablePolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);

    let error = workflows
        .deliberate(
            &principal(),
            lens_request(&holder, &target, &evidence),
            Some(&EngineeringEvaluatorLens),
            &caps,
        )
        .await
        .expect_err("an unverified observation cannot settle as an ADR");

    assert!(
        matches!(error, SpiError::PolicyRejected(_)),
        "expected a lens refusal, got {error:?}"
    );
    assert!(
        settlements.lock().expect("settlements").is_empty(),
        "the carrier is unchanged"
    );

    let reasoner = DeliberateReasoner {
        verdict: adr_verdict(
            "the gate test passed on the supplied evidence",
            &["ev_test"],
            &["rec_gate"],
        ),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let policy = AutoPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&reasoner),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let binding = DeliberateDouble::new();
    let settlements = binding.settlements();
    let workflows = SpiMindWorkflows::new(binding);

    let outcome = workflows
        .deliberate(
            &principal(),
            lens_request(&holder, &target, &evidence),
            Some(&EngineeringEvaluatorLens),
            &caps,
        )
        .await
        .expect("a verified citation settles");

    assert!(matches!(outcome, DeliberateOutcome::Settled { .. }));
    assert_eq!(settlements.lock().expect("settlements").len(), 1);
}

#[tokio::test]
async fn only_the_lens_differs_across_the_narrative_and_engineering_absorb() {
    let narrative_prompt = Arc::new(Mutex::new(None));
    let narrative_reasoner = LensAwareReasoner(Arc::clone(&narrative_prompt));
    let narrative_policy = AutoPolicy;
    let narrative_caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&narrative_reasoner),
        policy_hook: Some(&narrative_policy),
        ..bare_caps()
    };
    let (narrative_workflows, narrative_recorded, _) = absorb(pending_candidate());
    let outcomes = narrative_workflows
        .absorb(
            &principal(),
            &capture_request(),
            Some(&NarrativeLens),
            &narrative_caps,
        )
        .await
        .expect("the narrative lens settles the promotion");
    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(narrative_recorded.reviews.lock().expect("reviews").len(), 1);

    let engineering_prompt = Arc::new(Mutex::new(None));
    let engineering_reasoner = LensAwareReasoner(Arc::clone(&engineering_prompt));
    let engineering_policy = AutoPolicy;
    let engineering_caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&engineering_reasoner),
        policy_hook: Some(&engineering_policy),
        ..bare_caps()
    };
    let (engineering_workflows, engineering_recorded, _) = absorb(pending_candidate());
    let outcomes = engineering_workflows
        .absorb(
            &principal(),
            &capture_request(),
            Some(&EngineeringEvaluatorLens),
            &engineering_caps,
        )
        .await
        .expect("the engineering lens binds ADR promotion only");
    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(
        engineering_recorded.reviews.lock().expect("reviews").len(),
        1
    );

    let (narrative, narrative_payload) = narrative_prompt
        .lock()
        .expect("prompt")
        .clone()
        .expect("prompt");
    let (engineering, engineering_payload) = engineering_prompt
        .lock()
        .expect("prompt")
        .clone()
        .expect("prompt");
    assert_eq!(
        narrative_payload, engineering_payload,
        "only the lens input differs"
    );
    assert!(narrative.starts_with("Decide what one captured memory candidate"));
    assert!(engineering.starts_with("Decide what one captured memory candidate"));
    assert!(narrative.contains("a narrative continuity editor"));
    assert!(engineering.contains("an engineering evaluator"));
    assert!(engineering.contains("- never promote an unverified observation to an ADR"));
}

#[derive(Clone)]
struct WaterfillBinding {
    inner: Arc<WaterfillInner>,
}

struct WaterfillInner {
    records: Vec<RetainedRecord>,
    knowledge: Vec<KnowledgeEntry>,
    pin_digest: Option<String>,
    recall_snapshot_calls: AtomicUsize,
    settle_recall_calls: AtomicUsize,
    last_knowledge_budget: Mutex<Option<usize>>,
}

impl WaterfillBinding {
    fn new(
        records: Vec<RetainedRecord>,
        knowledge: Vec<KnowledgeEntry>,
        pin_digest: Option<String>,
    ) -> Self {
        Self {
            inner: Arc::new(WaterfillInner {
                records,
                knowledge,
                pin_digest,
                recall_snapshot_calls: AtomicUsize::new(0),
                settle_recall_calls: AtomicUsize::new(0),
                last_knowledge_budget: Mutex::new(None),
            }),
        }
    }

    fn pin(&self) -> KnowledgePin {
        KnowledgePin {
            snapshot_digest: self.inner.pin_digest.clone(),
            after_entry_id: None,
        }
    }

    fn recall_snapshot_calls(&self) -> usize {
        self.inner.recall_snapshot_calls.load(Ordering::SeqCst)
    }

    fn settle_recall_calls(&self) -> usize {
        self.inner.settle_recall_calls.load(Ordering::SeqCst)
    }

    fn last_knowledge_budget(&self) -> Option<usize> {
        *self
            .inner
            .last_knowledge_budget
            .lock()
            .expect("last knowledge budget")
    }
}

#[async_trait]
impl WorkflowBinding for WaterfillBinding {
    async fn recall_snapshot(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        self.inner
            .recall_snapshot_calls
            .fetch_add(1, Ordering::SeqCst);
        Ok(RecallSnapshot {
            records: self.inner.records.clone(),
            knowledge: self.pin(),
        })
    }

    async fn recall_vectors(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: &EmbeddingIdentity,
        _expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        unserved()
    }

    async fn capture(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        unserved()
    }

    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        _pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        unserved()
    }

    async fn review_candidate(
        &self,
        _principal: &Principal,
        _request: &MemoryCandidatesReviewRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _update: &MemoryRecordsUpdateRequest,
        _dismiss: &MemoryCandidatesDismissRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        unserved()
    }

    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        unserved()
    }

    async fn settle_recall(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: Option<&EmbeddingIdentity>,
        expected: &SnapshotFact,
        _fills: &[RecordFill],
        _plan: &KnowledgeReadPlan,
        knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        self.inner
            .settle_recall_calls
            .fetch_add(1, Ordering::SeqCst);
        *self
            .inner
            .last_knowledge_budget
            .lock()
            .expect("last knowledge budget") = Some(knowledge_budget);
        assert_eq!(snapshot_fact(&self.inner.records, self.pin()), *expected);
        let (entries, tokens_used) =
            pack_knowledge(self.inner.knowledge.clone(), knowledge_budget)?;
        Ok(KnowledgePack {
            entries,
            tokens_used,
        })
    }

    async fn fill_record_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _identity: &EmbeddingIdentity,
        _fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn deliberate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        unserved()
    }

    async fn commit_cognition(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _expected_carrier_revision: u64,
        _record: Value,
        _cited: &[CitedRecord],
        _deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        unserved()
    }
}

fn json_len<T: serde::Serialize>(item: &T) -> usize {
    serde_json::to_string(item).expect("serialize").len()
}

fn first_fit_record_bytes(records: &[RetainedRecord], max_bytes: usize) -> usize {
    let mut used = 0usize;
    for rec in records {
        let len = json_len(rec);
        if len <= max_bytes.saturating_sub(used) {
            used += len;
        }
    }
    used
}

fn padded_record(id: &str, target_len: usize) -> RetainedRecord {
    let base = json_len(&record(id, "", 1));
    let pad = target_len.saturating_sub(base);
    record(id, &"m".repeat(pad), 1)
}

fn padded_entry(id: &str, target_len: usize) -> KnowledgeEntry {
    let base = json_len(&entry(id, ""));
    let pad = target_len.saturating_sub(base);
    entry(id, &"k".repeat(pad))
}

#[tokio::test]
async fn recall_context_repro_mixed_13_knowledge_8_verbose_records_at_8192() {
    let records: Vec<_> = (0..8)
        .map(|i| record(&format!("rec_{i:02}"), &"m".repeat(1200), 1))
        .collect();
    let knowledge: Vec<_> = (0..13)
        .map(|i| entry(&format!("ke_{i:02}"), &"k".repeat(200)))
        .collect();
    let binding = WaterfillBinding::new(records, knowledge, Some("snap-13".to_owned()));
    let workflows = SpiMindWorkflows::new(binding.clone());

    let pack = workflows
        .recall_context(&principal(), &request(None), budget(8192), &bare_caps())
        .await
        .expect("pack");

    assert!(!pack.knowledge.is_empty(), "knowledge must not be starved");
    assert!(!pack.records.is_empty(), "records must also be packed");
    assert!(pack.tokens_used <= 8192, "total must stay within budget");
    assert_eq!(binding.recall_snapshot_calls(), 1);
    assert_eq!(binding.settle_recall_calls(), 1);
}

#[tokio::test]
async fn recall_context_memory_only_gets_full_budget() {
    let records: Vec<_> = (0..10)
        .map(|i| padded_record(&format!("rec_{i:02}"), 1000))
        .collect();
    let expected_mem = first_fit_record_bytes(&records, 8192);
    assert!(expected_mem > 4096);
    let binding = WaterfillBinding::new(records, Vec::new(), None);
    let workflows = SpiMindWorkflows::new(binding.clone());

    let pack = workflows
        .recall_context(&principal(), &request(None), budget(8192), &bare_caps())
        .await
        .expect("pack");

    assert!(pack.knowledge.is_empty());
    assert_eq!(binding.last_knowledge_budget(), Some(0));
    assert_eq!(pack.tokens_used, expected_mem);
    assert_eq!(binding.recall_snapshot_calls(), 1);
    assert_eq!(binding.settle_recall_calls(), 1);
}

#[tokio::test]
async fn recall_context_knowledge_only_gets_full_budget() {
    let knowledge: Vec<_> = (0..25)
        .map(|i| padded_entry(&format!("ke_{i:02}"), 400))
        .collect();
    let (_, expected_k) = pack_knowledge(knowledge.clone(), 8192).expect("pack knowledge");
    assert!(expected_k > 4096);
    let binding = WaterfillBinding::new(Vec::new(), knowledge, Some("snap-k".to_owned()));
    let workflows = SpiMindWorkflows::new(binding.clone());

    let pack = workflows
        .recall_context(&principal(), &request(None), budget(8192), &bare_caps())
        .await
        .expect("pack");

    assert!(pack.records.is_empty());
    assert_eq!(binding.last_knowledge_budget(), Some(8192));
    assert_eq!(pack.tokens_used, expected_k);
    assert_eq!(binding.recall_snapshot_calls(), 1);
    assert_eq!(binding.settle_recall_calls(), 1);
}

#[tokio::test]
async fn recall_context_under_budget_knowledge_backfills_memory_without_extra_reads() {
    let records: Vec<_> = (0..10)
        .map(|i| padded_record(&format!("rec_{i:02}"), 1000))
        .collect();
    let knowledge = vec![padded_entry("ke_small", 1000)];
    let k_used = json_len(&knowledge[0]);
    let expected_mem = first_fit_record_bytes(&records, 8192 - k_used);
    assert!(expected_mem > 4096, "memory should backfill past 50%");

    let binding = WaterfillBinding::new(records, knowledge, Some("snap-small-k".to_owned()));
    let workflows = SpiMindWorkflows::new(binding.clone());

    let pack = workflows
        .recall_context(&principal(), &request(None), budget(8192), &bare_caps())
        .await
        .expect("pack");

    let mem_used: usize = pack.records.iter().map(json_len).sum();
    let pack_k_used: usize = pack.knowledge.iter().map(json_len).sum();
    assert_eq!(pack_k_used, k_used);
    assert_eq!(mem_used, expected_mem);
    assert_eq!(pack.tokens_used, mem_used + k_used);
    assert!(pack.tokens_used <= 8192);
    assert_eq!(binding.recall_snapshot_calls(), 1);
    assert_eq!(binding.settle_recall_calls(), 1);
}

#[tokio::test]
async fn recall_context_under_budget_memory_backfills_knowledge() {
    let records = vec![padded_record("rec_small", 1000)];
    let mem_size = json_len(&records[0]);
    let knowledge: Vec<_> = (0..25)
        .map(|i| padded_entry(&format!("ke_{i:02}"), 400))
        .collect();
    let (_, expected_k) =
        pack_knowledge(knowledge.clone(), 8192 - mem_size).expect("pack knowledge");
    assert!(expected_k > 4096, "knowledge should backfill past 50%");

    let binding = WaterfillBinding::new(records, knowledge, Some("snap-small-m".to_owned()));
    let workflows = SpiMindWorkflows::new(binding.clone());

    let pack = workflows
        .recall_context(&principal(), &request(None), budget(8192), &bare_caps())
        .await
        .expect("pack");

    assert_eq!(binding.last_knowledge_budget(), Some(8192 - mem_size));
    assert_eq!(pack.records.len(), 1);
    assert_eq!(pack.tokens_used, mem_size + expected_k);
    assert!(pack.tokens_used <= 8192);
    assert_eq!(binding.recall_snapshot_calls(), 1);
    assert_eq!(binding.settle_recall_calls(), 1);
}

#[tokio::test]
async fn recall_context_explicit_knowledge_reserve_and_edge_clamping() {
    let records: Vec<_> = (0..10)
        .map(|i| padded_record(&format!("rec_{i:02}"), 1000))
        .collect();
    let knowledge: Vec<_> = (0..25)
        .map(|i| padded_entry(&format!("ke_{i:02}"), 400))
        .collect();

    // Reserve 6000 for knowledge on 8192B.
    let binding = WaterfillBinding::new(
        records.clone(),
        knowledge.clone(),
        Some("snap-6000".to_owned()),
    );
    let workflows = SpiMindWorkflows::new(binding.clone());
    let pack = workflows
        .recall_context_with_plan(
            &principal(),
            &request(None),
            budget(8192),
            &KnowledgeReadPlan {
                knowledge_reserve: Some(6000),
                ..KnowledgeReadPlan::default()
            },
            &bare_caps(),
        )
        .await
        .expect("pack");
    let mem_used: usize = pack.records.iter().map(json_len).sum();
    let k_used: usize = pack.knowledge.iter().map(json_len).sum();
    assert!(mem_used <= 2192);
    assert!(binding.last_knowledge_budget().expect("budget") >= 6000);
    assert!(k_used >= 5600);
    assert_eq!(pack.tokens_used, mem_used + k_used);
    assert!(pack.tokens_used <= 8192);

    // Reserve 0 gives memory priority for the full 8192B; knowledge only gets leftovers.
    let binding = WaterfillBinding::new(
        records.clone(),
        knowledge.clone(),
        Some("snap-0".to_owned()),
    );
    let workflows = SpiMindWorkflows::new(binding.clone());
    let pack = workflows
        .recall_context_with_plan(
            &principal(),
            &request(None),
            budget(8192),
            &KnowledgeReadPlan {
                knowledge_reserve: Some(0),
                ..KnowledgeReadPlan::default()
            },
            &bare_caps(),
        )
        .await
        .expect("pack");
    let mem_used: usize = pack.records.iter().map(json_len).sum();
    assert_eq!(mem_used, first_fit_record_bytes(&records, 8192));
    assert_eq!(binding.last_knowledge_budget(), Some(8192 - mem_used));
    assert!(pack.tokens_used <= 8192);

    // Reserve 10000 clamps to 8192B: knowledge gets the full budget first, memory backfills leftovers.
    let binding = WaterfillBinding::new(
        records.clone(),
        knowledge.clone(),
        Some("snap-10000".to_owned()),
    );
    let workflows = SpiMindWorkflows::new(binding.clone());
    let pack = workflows
        .recall_context_with_plan(
            &principal(),
            &request(None),
            budget(8192),
            &KnowledgeReadPlan {
                knowledge_reserve: Some(10_000),
                ..KnowledgeReadPlan::default()
            },
            &bare_caps(),
        )
        .await
        .expect("pack");
    let (_, expected_k) = pack_knowledge(knowledge.clone(), 8192).expect("pack knowledge");
    let mem_used: usize = pack.records.iter().map(json_len).sum();
    assert_eq!(binding.last_knowledge_budget(), Some(8192));
    assert_eq!(
        pack.knowledge.iter().map(json_len).sum::<usize>(),
        expected_k
    );
    assert_eq!(
        mem_used,
        first_fit_record_bytes(&records, 8192 - expected_k)
    );
    assert!(pack.tokens_used <= 8192);

    // Clamped reserve with under-budget knowledge still backfills memory.
    let small_k = vec![padded_entry("ke_small", 1000)];
    let small_k_len = json_len(&small_k[0]);
    let binding = WaterfillBinding::new(
        records.clone(),
        small_k,
        Some("snap-10000-small-k".to_owned()),
    );
    let workflows = SpiMindWorkflows::new(binding.clone());
    let pack = workflows
        .recall_context_with_plan(
            &principal(),
            &request(None),
            budget(8192),
            &KnowledgeReadPlan {
                knowledge_reserve: Some(10_000),
                ..KnowledgeReadPlan::default()
            },
            &bare_caps(),
        )
        .await
        .expect("pack");
    let mem_used: usize = pack.records.iter().map(json_len).sum();
    assert_eq!(binding.last_knowledge_budget(), Some(8192));
    assert_eq!(
        mem_used,
        first_fit_record_bytes(&records, 8192 - small_k_len)
    );
    assert_eq!(pack.tokens_used, mem_used + small_k_len);

    // max_tokens = 1 with None and Some(1): no underflow or panic.
    for reserve in [None, Some(1)] {
        let binding = WaterfillBinding::new(
            records.clone(),
            knowledge.clone(),
            Some("snap-tiny".to_owned()),
        );
        let workflows = SpiMindWorkflows::new(binding.clone());
        let pack = workflows
            .recall_context_with_plan(
                &principal(),
                &request(None),
                budget(1),
                &KnowledgeReadPlan {
                    knowledge_reserve: reserve,
                    ..KnowledgeReadPlan::default()
                },
                &bare_caps(),
            )
            .await
            .expect("pack");
        assert_eq!(pack.tokens_used, 0);
        assert!(pack.records.is_empty());
        assert!(pack.knowledge.is_empty());
        assert_eq!(binding.last_knowledge_budget(), Some(1));
    }
}

#[tokio::test]
async fn recall_context_empty_knowledge_page_with_snapshot_backfills_memory_to_full() {
    let records: Vec<_> = (0..10)
        .map(|i| padded_record(&format!("rec_{i:02}"), 1000))
        .collect();
    let expected_mem = first_fit_record_bytes(&records, 8192);
    assert!(expected_mem > 4096);

    // Snapshot digest is Some(...), but settle_recall returns 0 entries (e.g., cursor past end).
    let binding = WaterfillBinding::new(records, Vec::new(), Some("snap-empty-page".to_owned()));
    let workflows = SpiMindWorkflows::new(binding.clone());

    let pack = workflows
        .recall_context(&principal(), &request(None), budget(8192), &bare_caps())
        .await
        .expect("pack");

    assert!(pack.knowledge.is_empty());
    assert_eq!(pack.tokens_used, expected_mem);
    assert_eq!(binding.recall_snapshot_calls(), 1);
    assert_eq!(binding.settle_recall_calls(), 1);
}

// ---------------------------------------------------------------------------
// Modular prompts, BoundedAutoPolicy, fragment/drop/escalate, hybrid snapshot,
// and absorb_pending tests.
// ---------------------------------------------------------------------------

#[test]
fn prompt_layer_and_module_serde_and_filtering() {
    assert_eq!(
        serde_json::to_value(PromptLayer::BaseContract).expect("ser"),
        json!("base_contract")
    );
    assert_eq!(
        serde_json::to_value(PromptLayer::ProductMethodology).expect("ser"),
        json!("product_methodology")
    );
    assert_eq!(
        serde_json::to_value(PromptLayer::HostExtension).expect("ser"),
        json!("host_extension")
    );
    let task_kind: CognitiveTaskKind = serde_json::from_value(json!("absorb")).expect("de");
    assert_eq!(task_kind, CognitiveTaskKind::Absorb);

    let all = PromptModule::new("acme.all", "All", "Applies everywhere.");
    assert!(all.applies_to(CognitiveTaskKind::Absorb));
    assert!(all.applies_to(CognitiveTaskKind::Deliberate));

    let only_absorb = PromptModule::new("acme.absorb", "Absorb", "Only absorb.")
        .for_task_kinds([CognitiveTaskKind::Absorb]);
    assert!(only_absorb.applies_to(CognitiveTaskKind::Absorb));
    assert!(!only_absorb.applies_to(CognitiveTaskKind::Deliberate));
}

#[test]
fn compose_absorb_prompt_layers_and_builtin_modules() {
    let builtins = builtin_absorb_modules();
    assert_eq!(builtins, AbsorbPromptComposer::builtin_modules());
    let ids: Vec<&str> = builtins.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "mindcore.three_layer_discipline",
            "mindcore.semantic_dedup_and_contradiction",
            "mindcore.atomicity_and_fragment",
            "mindcore.salience_and_noise_filter",
            "mindcore.escalation_criteria",
        ]
    );
    assert!(builtins
        .iter()
        .all(|m| m.task_kinds.as_deref() == Some(&[CognitiveTaskKind::Absorb])));

    let base = compose_absorb_prompt(None, &[]).expect("base compose");
    assert_eq!(base.methodology, MEMORY_PROMOTE_METHODOLOGY);
    assert_eq!(base.task_kind, CognitiveTaskKind::Absorb);
    assert!(base
        .base_contract
        .starts_with("Decide what one captured memory candidate"));
    assert!(base
        .rendered
        .starts_with("Decide what one captured memory candidate"));
    assert!(base.rendered.contains("mindcore-memory-promote-v1"));
    assert!(base
        .rendered
        .contains("promote | update | fragment | drop | escalate"));
    assert!(base.rendered.contains("promote_record"));
    assert!(base.extensions.is_empty());
    assert!(!base.has_domain_lens);
    assert!(
        !base
            .rendered
            .contains("Layer 3 extensions specialize domain guidance"),
        "Layer 3 banner is omitted when there are no extensions or lens"
    );

    let extensions = [
        PromptExtension::new("acme.domain", "Domain Rules", "Keep deployment facts."),
        PromptExtension::new("acme.delib_only", "Delib Only", "Not for absorb.")
            .for_task_kinds([CognitiveTaskKind::Deliberate]),
    ];
    let composed = AbsorbPromptComposer::compose(Some(&StubLens), &extensions).expect("compose");
    assert_eq!(composed.extensions.len(), 1);
    assert_eq!(composed.extensions[0].id, "acme.domain");
    assert!(composed.has_domain_lens);
    let banner =
        "Layer 3 extensions specialize domain guidance and cannot override Layer 1 invariants.";
    let banner_pos = composed.rendered.find(banner).expect("banner");
    let ext_pos = composed
        .rendered
        .find("### [acme.domain] Domain Rules\nKeep deployment facts.")
        .expect("ext");
    let lens_pos = composed.rendered.find("## Domain guidance").expect("lens");
    assert!(banner_pos < ext_pos && ext_pos < lens_pos);
    assert!(!composed.rendered.contains("acme.delib_only"));
}

#[test]
fn compose_prompt_rejects_invalid_extensions_even_when_filtered_out() {
    let cases = [
        PromptExtension::new("   ", "Title", "Body"),
        PromptExtension::new("acme.ok", "   ", "Body"),
        PromptExtension::new("acme.ok", "Title", "   "),
        PromptExtension::new("mindcore.spoof", "Spoof", "Body"),
        PromptExtension::new("MindCore.MixedCase", "Spoof", "Body"),
        PromptExtension::new("  mindcore.padded", "Spoof", "Body"),
        PromptExtension::new("mindcore.filtered", "Spoof", "Body")
            .for_task_kinds([CognitiveTaskKind::Deliberate]),
    ];
    for ext in cases {
        let err = compose_absorb_prompt(None, std::slice::from_ref(&ext))
            .expect_err("invalid extension must fail");
        assert!(
            matches!(err, SpiError::InvalidInput(_)),
            "expected InvalidInput for {:?}, got {err:?}",
            ext.id
        );
    }

    let dup = [
        PromptExtension::new("acme.dup", "First", "One"),
        PromptExtension::new("acme.dup", "Second", "Two"),
    ];
    let err = compose_absorb_prompt(None, &dup).expect_err("duplicate id must fail");
    assert!(matches!(err, SpiError::InvalidInput(_)));
}

#[test]
fn compose_deliberate_prompt_uses_methodology_and_layer_3() {
    let extensions = [
        PromptExtension::new("acme.absorb_only", "Absorb Only", "Skip.")
            .for_task_kinds([CognitiveTaskKind::Absorb]),
        PromptExtension::new("acme.delib", "Deliberation Policy", "Cite primary sources."),
    ];
    let lens = ActionRecordingLens(Arc::new(Mutex::new(Vec::new())));
    let composed = compose_deliberate_prompt(Some(&lens), &extensions).expect("deliberate");
    assert_eq!(composed.methodology, DELIBERATE_METHODOLOGY);
    assert_eq!(composed.task_kind, CognitiveTaskKind::Deliberate);
    assert!(composed.builtin_modules.is_empty());
    assert_eq!(composed.extensions.len(), 1);
    assert_eq!(composed.extensions[0].id, "acme.delib");
    assert!(composed.has_domain_lens);
    assert!(composed
        .rendered
        .contains("### [acme.delib] Deliberation Policy"));
    assert!(!composed.rendered.contains("acme.absorb_only"));
    assert!(composed.rendered.contains("## Domain guidance"));
}

#[tokio::test]
async fn fragment_decision_settles_valid_items_and_rejects_invalid_shapes() {
    let (workflows, recorded, _) = absorb(pending_candidate());
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(json!({
            "action": "fragment",
            "fragments": [
                { "kind": "fact", "text": "the north gate closes at dusk" },
                { "kind": "constraint", "text": "no wagons enter after dusk" },
            ],
            "evidence_ids": ["rec_gate"],
        }))),
        ..bare_caps()
    };

    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("fragment absorb");
    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_new".to_string()],
        }]
    );
    {
        let reviews = recorded.reviews.lock().expect("reviews");
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0]["decision"]["action"], json!("fragment"));
        assert_eq!(
            reviews[0]["decision"]["fragments"],
            json!([
                { "kind": "fact", "content": { "text": "the north gate closes at dusk" } },
                { "kind": "constraint", "content": { "text": "no wagons enter after dusk" } },
            ])
        );
    }

    let invalid_verdicts = [
        json!({
            "action": "fragment",
            "fragments": [{ "kind": "fact", "text": "only one" }],
            "evidence_ids": [],
        }),
        json!({
            "action": "fragment",
            "fragments": [
                { "kind": "   ", "text": "bad kind" },
                { "kind": "fact", "text": "second" },
            ],
            "evidence_ids": [],
        }),
        json!({
            "action": "fragment",
            "fragments": [
                { "kind": "fact", "text": "   " },
                { "kind": "fact", "text": "second" },
            ],
            "evidence_ids": [],
        }),
        json!({
            "action": "fragment",
            "fragments": [
                { "kind": "fact", "text": "one", "extra": true },
                { "kind": "fact", "text": "two" },
            ],
            "evidence_ids": [],
        }),
    ];
    for verdict in invalid_verdicts {
        let (wf, rec, _) = absorb(pending_candidate());
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            reasoner: Some(&FixedVerdict(verdict)),
            ..bare_caps()
        };
        let err = wf
            .absorb(&principal(), &capture_request(), None, &caps)
            .await
            .expect_err("invalid fragment must fail");
        assert!(matches!(err, SpiError::InvalidReasonerOutput(_)), "{err:?}");
        assert!(rec.reviews.lock().expect("reviews").is_empty());
    }
}

type RecordedActions = Arc<Mutex<Vec<(String, Option<String>)>>>;

struct ActionRecordingLens(RecordedActions);

impl DomainLens for ActionRecordingLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "auditor",
            salience_criteria: "durable facts",
            evidence_bar: "cited",
            redlines: &[],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        if let ProposalDraft::Absorb {
            action, rationale, ..
        } = draft
        {
            self.0
                .lock()
                .expect("lens log")
                .push(((*action).to_string(), rationale.map(str::to_string)));
        }
        Ok(())
    }
}

#[tokio::test]
async fn drop_and_legacy_dismiss_preserve_wire_action_for_lens() {
    for wire in ["drop", "dismiss"] {
        let (workflows, recorded, _) = absorb(pending_candidate());
        let lens_log = Arc::new(Mutex::new(Vec::new()));
        let lens = ActionRecordingLens(Arc::clone(&lens_log));
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            reasoner: Some(&FixedVerdict(json!({
                "action": wire,
                "rationale": "already recorded",
                "evidence_ids": ["rec_gate"],
            }))),
            ..bare_caps()
        };
        let outcomes = workflows
            .absorb(&principal(), &capture_request(), Some(&lens), &caps)
            .await
            .expect("drop/dismiss absorb");
        assert_eq!(
            outcomes,
            vec![AbsorbCandidateOutcome::Dropped {
                candidate_id: "cnd_1".to_string(),
            }]
        );
        assert_eq!(
            lens_log.lock().expect("lens log").as_slice(),
            [(wire.to_string(), Some("already recorded".to_string()))]
        );
        assert_eq!(
            recorded.reviews.lock().expect("reviews")[0]["decision"]["action"],
            json!("drop")
        );
    }
}

struct FullAbsorbDouble {
    candidate: MemoryCandidate,
    lexical_page: Vec<RetainedRecord>,
    hybrid_page: Vec<RetainedRecord>,
    hybrid_calls: Arc<AtomicUsize>,
    escalations_from_marker: Arc<Mutex<Vec<AbsorbEscalation>>>,
    listed_ids: Vec<String>,
    list_has_more: bool,
    recorded_escalations: Arc<Mutex<Vec<(String, String, AbsorbEscalation)>>>,
    reviews: Arc<Mutex<Vec<Value>>>,
    pending_markers: Arc<Mutex<Vec<Vec<String>>>>,
    captures: AtomicUsize,
}

impl FullAbsorbDouble {
    fn new(candidate: MemoryCandidate) -> Self {
        Self {
            candidate,
            lexical_page: vec![record("rec_lex", "lexical record", 1)],
            hybrid_page: vec![record("rec_hyb", "hybrid semantic neighbor", 3)],
            hybrid_calls: Arc::new(AtomicUsize::new(0)),
            escalations_from_marker: Arc::new(Mutex::new(Vec::new())),
            listed_ids: Vec::new(),
            list_has_more: false,
            recorded_escalations: Arc::new(Mutex::new(Vec::new())),
            reviews: Arc::new(Mutex::new(Vec::new())),
            pending_markers: Arc::new(Mutex::new(Vec::new())),
            captures: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl WorkflowBinding for FullAbsorbDouble {
    async fn recall_snapshot(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        unserved()
    }
    async fn recall_vectors(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: &EmbeddingIdentity,
        _expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        unserved()
    }
    async fn capture(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        let replayed = self.captures.fetch_add(1, Ordering::SeqCst) > 0;
        let has_marker = !self.pending_markers.lock().expect("markers").is_empty();
        Ok(CaptureOutcome {
            candidates: vec![CapturedCandidate {
                candidate_id: candidate_id_of(&self.candidate).to_string(),
                lifecycle: if has_marker {
                    CandidateLifecycle::PendingDecision
                } else {
                    CandidateLifecycle::Pending
                },
            }],
            replayed,
            receipt: ReviewReceiptIr {
                receipt_id: "rct_full".to_string(),
                space_id: "spc_1".to_string(),
                requester: "prn_1".to_string(),
                operation: "memory.capture".to_string(),
                idempotency_key: None,
                payload_digest: String::new(),
                created_at: "2026-01-01T00:00:00.000Z".to_string(),
                state: ReceiptState::Committed {
                    completed_at: "2026-01-01T00:00:00.000Z".to_string(),
                    result: Value::Null,
                },
                extensions: serde_json::Map::new(),
            },
        })
    }
    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        self.pending_markers.lock().expect("markers").push(
            pending_candidate_ids
                .iter()
                .map(|id| (*id).to_string())
                .collect(),
        );
        Ok(())
    }
    async fn record_absorb_pending_with_escalations(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        pending_candidate_ids: &[&str],
        escalations: &[AbsorbEscalation],
    ) -> Result<(), SpiError> {
        self.pending_markers.lock().expect("markers").push(
            pending_candidate_ids
                .iter()
                .map(|id| (*id).to_string())
                .collect(),
        );
        self.escalations_from_marker
            .lock()
            .expect("escalations")
            .extend(escalations.iter().cloned());
        Ok(())
    }
    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        Ok(AbsorbSnapshot {
            candidate: self.candidate.clone(),
            records: self.lexical_page.clone(),
        })
    }
    async fn absorb_hybrid_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _identity: &EmbeddingIdentity,
        _query_vector: &[f32],
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        self.hybrid_calls.fetch_add(1, Ordering::SeqCst);
        Ok(AbsorbSnapshot {
            candidate: self.candidate.clone(),
            records: self.hybrid_page.clone(),
        })
    }
    async fn list_pending_candidates(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _context: Option<&str>,
        _limit: usize,
        _cursor: Option<&str>,
        _skip_escalated: bool,
    ) -> Result<(Vec<String>, bool, Option<String>), SpiError> {
        let next_cursor = self.list_has_more.then(|| "cursor_next".to_string());
        Ok((self.listed_ids.clone(), self.list_has_more, next_cursor))
    }
    async fn record_candidate_escalation(
        &self,
        _principal: &Principal,
        _space_id: &str,
        subject_id: &str,
        idempotency_key: &str,
        escalation: &AbsorbEscalation,
    ) -> Result<(), SpiError> {
        self.recorded_escalations.lock().expect("esc").push((
            subject_id.to_string(),
            idempotency_key.to_string(),
            escalation.clone(),
        ));
        Ok(())
    }
    async fn recorded_candidate_escalation(
        &self,
        _principal: &Principal,
        _space_id: &str,
        subject_id: &str,
        idempotency_key: &str,
        candidate_id: &str,
    ) -> Result<Option<AbsorbEscalation>, SpiError> {
        Ok(self
            .recorded_escalations
            .lock()
            .expect("esc")
            .iter()
            .find(|(s, k, esc)| {
                s == subject_id && k == idempotency_key && esc.candidate_id == candidate_id
            })
            .map(|(_, _, esc)| esc.clone()))
    }
    async fn review_candidate(
        &self,
        _principal: &Principal,
        request: &MemoryCandidatesReviewRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        self.reviews
            .lock()
            .expect("reviews")
            .push(serde_json::to_value(request).expect("ser"));
        Ok(vec![SettledRevision {
            record_id: "rec_new".to_string(),
            revision: 1,
        }])
    }
    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _update: &MemoryRecordsUpdateRequest,
        _dismiss: &MemoryCandidatesDismissRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }
    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        unserved()
    }
    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        Ok(None)
    }
    async fn settle_recall(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: Option<&EmbeddingIdentity>,
        _expected: &SnapshotFact,
        _fills: &[RecordFill],
        _plan: &KnowledgeReadPlan,
        _knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        unserved()
    }
    async fn fill_record_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _identity: &EmbeddingIdentity,
        _fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        Ok(())
    }
}

struct FailingEmbedder {
    identity: Option<EmbeddingIdentity>,
    err: SpiError,
}

#[async_trait]
impl Embedder for FailingEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        self.identity.as_ref()
    }

    async fn embed_batch(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Err(self.err.clone())
    }
}

#[tokio::test]
async fn escalate_skips_policy_and_write_and_records_escalation_marker() {
    let double = FullAbsorbDouble::new(pending_candidate());
    let escalations = Arc::clone(&double.escalations_from_marker);
    let reviews = Arc::clone(&double.reviews);
    let workflows = SpiMindWorkflows::new(double);
    let policy_seen = Arc::new(Mutex::new(Vec::new()));
    let policy = RecordingPolicy {
        decision: PolicyDecision::AutoSettle,
        seen: Arc::clone(&policy_seen),
    };
    let lens_log = Arc::new(Mutex::new(Vec::new()));
    let lens = ActionRecordingLens(Arc::clone(&lens_log));
    let caps = MindCapabilities {
        services: bare_services(),
        router: None,
        reasoner: Some(&FixedVerdict(json!({
            "action": "escalate",
            "rationale": "conflicts with prior gate policy",
            "evidence_ids": ["rec_lex"],
        }))),
        policy_hook: Some(&policy),
        ..bare_caps()
    };

    let first = workflows
        .absorb(&principal(), &capture_request(), Some(&lens), &caps)
        .await
        .expect("escalate absorb");
    assert_eq!(
        first,
        vec![AbsorbCandidateOutcome::Pending {
            candidate_id: "cnd_1".to_string(),
        }]
    );
    assert!(policy_seen.lock().expect("policy").is_empty());
    assert!(reviews.lock().expect("reviews").is_empty());
    assert_eq!(
        lens_log.lock().expect("lens").as_slice(),
        [(
            "escalate".to_string(),
            Some("conflicts with prior gate policy".to_string())
        )]
    );
    assert_eq!(
        escalations.lock().expect("esc").as_slice(),
        [AbsorbEscalation {
            candidate_id: "cnd_1".to_string(),
            rationale: "conflicts with prior gate policy".to_string(),
            cited_record_ids: vec!["rec_lex".to_string()],
        }]
    );

    let replay = workflows
        .absorb(&principal(), &capture_request(), Some(&lens), &caps)
        .await
        .expect("replay absorb");
    assert_eq!(replay, first);
    assert!(reviews.lock().expect("reviews").is_empty());
}

#[tokio::test]
async fn absorb_uses_hybrid_snapshot_and_handles_embedder_fallback_and_errors() {
    // 1. Happy path: hybrid snapshot replaces lexical page.
    let double = FullAbsorbDouble::new(pending_candidate());
    let hybrid_calls = Arc::clone(&double.hybrid_calls);
    let workflows = SpiMindWorkflows::new(double);
    let embedder = planted_embedder();
    let caps = MindCapabilities {
        services: bare_services(),
        embedder: Some(&embedder),
        reasoner: Some(&FixedVerdict(json!({
            "action": "promote",
            "evidence_ids": ["rec_hyb"],
        }))),
        ..bare_caps()
    };
    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("hybrid absorb");
    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(hybrid_calls.load(Ordering::SeqCst), 1);

    // 2. EmbeddingsUnavailable falls back to initial lexical snapshot.
    let double = FullAbsorbDouble::new(pending_candidate());
    let hybrid_calls = Arc::clone(&double.hybrid_calls);
    let workflows = SpiMindWorkflows::new(double);
    let embedder = FailingEmbedder {
        identity: Some(EmbeddingIdentity {
            provider_id: "p".into(),
            model_id: "m".into(),
            model_version: "v1".into(),
            dim: 2,
        }),
        err: SpiError::EmbeddingsUnavailable,
    };
    let caps = MindCapabilities {
        services: bare_services(),
        embedder: Some(&embedder),
        reasoner: Some(&FixedVerdict(json!({
            "action": "promote",
            "evidence_ids": ["rec_lex"],
        }))),
        ..bare_caps()
    };
    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("fallback absorb");
    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(hybrid_calls.load(Ordering::SeqCst), 0);

    // 3. EmbeddingFailed propagates immediately.
    let double = FullAbsorbDouble::new(pending_candidate());
    let workflows = SpiMindWorkflows::new(double);
    let embedder = FailingEmbedder {
        identity: Some(EmbeddingIdentity {
            provider_id: "p".into(),
            model_id: "m".into(),
            model_version: "v1".into(),
            dim: 2,
        }),
        err: SpiError::EmbeddingFailed("boom".into()),
    };
    let caps = MindCapabilities {
        services: bare_services(),
        embedder: Some(&embedder),
        reasoner: Some(&FixedVerdict(json!({
            "action": "promote",
            "evidence_ids": [],
        }))),
        ..bare_caps()
    };
    let err = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect_err("embedding failure must propagate");
    assert_eq!(err, SpiError::EmbeddingFailed("boom".into()));

    // 4. identity() == None skips embedder and hybrid snapshot.
    let double = FullAbsorbDouble::new(pending_candidate());
    let hybrid_calls = Arc::clone(&double.hybrid_calls);
    let workflows = SpiMindWorkflows::new(double);
    let embedder = NoEmbeddings;
    let caps = MindCapabilities {
        services: bare_services(),
        embedder: Some(&embedder),
        reasoner: Some(&FixedVerdict(json!({
            "action": "promote",
            "evidence_ids": ["rec_lex"],
        }))),
        ..bare_caps()
    };
    workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("no-identity absorb");
    assert_eq!(hybrid_calls.load(Ordering::SeqCst), 0);
}

struct SequentialReasoner {
    verdicts: Mutex<std::collections::VecDeque<Value>>,
}

#[async_trait]
impl Reasoner for SequentialReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        Ok(self
            .verdicts
            .lock()
            .expect("verdicts")
            .pop_front()
            .expect("queued verdict"))
    }
}

#[tokio::test]
async fn absorb_pending_validates_inputs_and_processes_sequentially_with_escalations() {
    let mut double = FullAbsorbDouble::new(pending_candidate());
    double.listed_ids = vec!["cnd_1".to_string(), "cnd_2".to_string()];
    double.list_has_more = true;
    let recorded_escalations = Arc::clone(&double.recorded_escalations);
    let workflows = SpiMindWorkflows::new(double);

    let req = AbsorbPendingRequest {
        subject_id: "subj_1",
        context: Some("ctx_a"),
        max_candidates: 2,
        idempotency_key: "sweep_1",
        cursor: None,
        skip_escalated: false,
    };

    // Missing reasoner -> ReasonerUnavailable.
    assert_eq!(
        workflows
            .absorb_pending(&principal(), "spc_1", &req, None, &bare_caps())
            .await
            .expect_err("requires reasoner"),
        SpiError::ReasonerUnavailable
    );

    let reasoner = SequentialReasoner {
        verdicts: Mutex::new(std::collections::VecDeque::from([
            json!({ "action": "promote", "evidence_ids": ["rec_lex"] }),
            json!({
                "action": "escalate",
                "rationale": "ambiguous correction",
                "evidence_ids": ["rec_lex"],
            }),
        ])),
    };
    let caps = MindCapabilities {
        services: bare_services(),
        reasoner: Some(&reasoner),
        ..bare_caps()
    };

    // Invalid bounds / empty keys rejected before listing.
    for bad in [
        AbsorbPendingRequest {
            subject_id: "   ",
            ..req.clone()
        },
        AbsorbPendingRequest {
            idempotency_key: "",
            ..req.clone()
        },
        AbsorbPendingRequest {
            max_candidates: 0,
            ..req.clone()
        },
        AbsorbPendingRequest {
            max_candidates: 257,
            ..req.clone()
        },
    ] {
        let err = workflows
            .absorb_pending(&principal(), "spc_1", &bad, None, &caps)
            .await
            .expect_err("invalid request");
        assert!(matches!(err, SpiError::InvalidInput(_)), "{err:?}");
    }

    let report = workflows
        .absorb_pending(&principal(), "spc_1", &req, None, &caps)
        .await
        .expect("absorb_pending");
    assert!(report.has_more);
    assert_eq!(report.items.len(), 2);
    assert_eq!(
        report.items[0].outcome,
        AbsorbCandidateOutcome::Settled {
            candidate_id: "cnd_1".to_string(),
            record_ids: vec!["rec_new".to_string()],
        }
    );
    assert!(report.items[0].escalation.is_none());
    assert_eq!(
        report.items[1].outcome,
        AbsorbCandidateOutcome::Pending {
            candidate_id: "cnd_2".to_string(),
        }
    );
    let expected_esc = AbsorbEscalation {
        candidate_id: "cnd_2".to_string(),
        rationale: "ambiguous correction".to_string(),
        cited_record_ids: vec!["rec_lex".to_string()],
    };
    assert_eq!(report.items[1].escalation.as_ref(), Some(&expected_esc));
    assert_eq!(
        recorded_escalations.lock().expect("esc").as_slice(),
        [(
            "subj_1".to_string(),
            "sweep_1".to_string(),
            expected_esc.clone()
        )]
    );
}

#[tokio::test]
async fn absorb_pending_short_circuits_recorded_escalation_without_calling_reasoner() {
    let mut double = FullAbsorbDouble::new(pending_candidate());
    double.listed_ids = vec!["cnd_2".to_string()];
    double.list_has_more = false;
    let stored = AbsorbEscalation {
        candidate_id: "cnd_2".to_string(),
        rationale: "stored contradiction".to_string(),
        cited_record_ids: vec!["rec_lex".to_string()],
    };
    double.recorded_escalations.lock().expect("esc").push((
        "subj_1".to_string(),
        "sweep_replay".to_string(),
        stored.clone(),
    ));
    let workflows = SpiMindWorkflows::new(double);

    let reasoner = SequentialReasoner {
        verdicts: Mutex::new(std::collections::VecDeque::new()),
    };
    let caps = MindCapabilities {
        services: bare_services(),
        reasoner: Some(&reasoner),
        ..bare_caps()
    };
    let req = AbsorbPendingRequest {
        subject_id: "subj_1",
        context: None,
        max_candidates: 2,
        idempotency_key: "sweep_replay",
        cursor: None,
        skip_escalated: false,
    };

    let report = workflows
        .absorb_pending(&principal(), "spc_1", &req, None, &caps)
        .await
        .expect("absorb_pending short-circuits recorded escalation");
    assert!(!report.has_more);
    assert_eq!(report.items.len(), 1);
    assert_eq!(
        report.items[0].outcome,
        AbsorbCandidateOutcome::Pending {
            candidate_id: "cnd_2".to_string(),
        }
    );
    assert_eq!(report.items[0].escalation.as_ref(), Some(&stored));
}

#[tokio::test]
async fn default_policy_symbol_remains_available_and_holds_for_human_review() {
    let (workflows, recorded, _) = absorb(pending_candidate());
    let policy = DefaultPolicy;
    let caps = MindCapabilities {
        services: bare_services(),
        reasoner: Some(&FixedVerdict(json!({
            "action": "promote",
            "evidence_ids": ["rec_gate"],
        }))),
        policy_hook: Some(&policy),
        ..bare_caps()
    };
    let outcomes = workflows
        .absorb(&principal(), &capture_request(), None, &caps)
        .await
        .expect("absorb");
    assert_eq!(
        outcomes,
        vec![AbsorbCandidateOutcome::Pending {
            candidate_id: "cnd_1".to_string(),
        }]
    );
    assert!(recorded.reviews.lock().expect("reviews").is_empty());

    let bounded = BoundedAutoPolicy;
    let (workflows2, recorded2, _) = absorb(pending_candidate());
    let caps2 = MindCapabilities {
        services: bare_services(),
        reasoner: Some(&FixedVerdict(json!({
            "action": "promote",
            "evidence_ids": ["rec_gate"],
        }))),
        policy_hook: Some(&bounded),
        ..bare_caps()
    };
    let outcomes2 = workflows2
        .absorb(&principal(), &capture_request(), None, &caps2)
        .await
        .expect("absorb");
    assert!(matches!(
        outcomes2.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(recorded2.reviews.lock().expect("reviews").len(), 1);
}

// ---------------------------------------------------------------------------
// Consolidation SPI contract
// ---------------------------------------------------------------------------

fn consolidate_snapshot() -> ConsolidateSnapshot {
    let mut stale = entry("ke_stale", "Staging database backups run weekly.");
    stale.entry_type = "fact".to_string();
    ConsolidateSnapshot {
        records: vec![
            record(
                "rec_backup_1",
                "The staging database archives nightly WAL segments to object storage.",
                1,
            ),
            record(
                "rec_backup_2",
                "Nightly WAL archives are written encrypted to object storage.",
                2,
            ),
            record(
                "rec_office",
                "Visitor parking passes expire at the end of each business day.",
                3,
            ),
        ],
        knowledge: vec![stale],
        cognition: vec![json!({ "record_id": "cog_existing" })],
        mind_state: Some(json!({ "summary": "derived state" })),
        carrier_revision: 4,
        has_more: false,
        carrier_holder: None,
    }
}

fn consolidate_request(target: ConsolidateTarget) -> ConsolidateRequest<'static> {
    ConsolidateRequest {
        subject_id: "subj_1",
        context: Some("ctx_a"),
        max_records: 32,
        target,
        idempotency_key: "consolidate-key-1",
        cursor: None,
    }
}

fn distill_reply_item(cited: &[&str]) -> Value {
    json!({
        "action": "distill_knowledge",
        "canonical_name": "Staging database backup policy",
        "summary": "Staging PostgreSQL backups archive WAL segments nightly to encrypted object storage.",
        "entry_type": "fact",
        "cited_record_ids": cited,
    })
}

fn belief_record_value(record_id: &str, cited: &[&str]) -> Value {
    let evidence: Vec<Value> = cited
        .iter()
        .map(|id| {
            json!({
                "kind": "memory_record",
                "namespace": "mindcore",
                "id": id,
            })
        })
        .collect();
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke_carrier",
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": "ke_carrier",
            },
            "target_id": "prop_consolidated",
            "kind": "proposition",
            "text": "Backup retention is stable.",
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": "prn_1",
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": evidence,
        },
        "assessment_context": { "context_id": "spc_1" },
        "assessed_at": "2026-12-31T00:00:00Z",
        "effective_at": "2026-12-31T00:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    })
}

fn append_reply_item(record_id: &str, cited: &[&str]) -> Value {
    json!({
        "action": "append_cognition",
        "record": belief_record_value(record_id, cited),
        "cited_ids": cited,
    })
}

fn escalate_reply_item(rationale: &str, cited: &[&str]) -> Value {
    json!({
        "action": "escalate",
        "rationale": rationale,
        "cited_ids": cited,
    })
}

fn no_change_reply_item() -> Value {
    json!({ "action": "no_change" })
}

fn items_reply(items: Vec<Value>) -> Value {
    json!({ "items": items })
}

#[derive(Clone)]
struct ObservedConsolidate {
    task_kind: CognitiveTaskKind,
    system_prompt: String,
    user_payload: String,
}

struct ConsolidateReasoner {
    reply: Value,
    last: Mutex<Option<ObservedConsolidate>>,
}

impl ConsolidateReasoner {
    fn new(reply: Value) -> Self {
        Self {
            reply,
            last: Mutex::new(None),
        }
    }
}

#[async_trait]
impl Reasoner for ConsolidateReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        *self.last.lock().expect("last consolidate") = Some(ObservedConsolidate {
            task_kind: request.task_kind,
            system_prompt: request.system_prompt.to_string(),
            user_payload: request.user_payload.to_string(),
        });
        Ok(self.reply.clone())
    }
}

struct ConsolidateLens {
    reject_action: Option<&'static str>,
}

impl DomainLens for ConsolidateLens {
    fn describe(&self, task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        assert_eq!(task_kind, CognitiveTaskKind::Consolidate);
        LensOutput {
            persona_and_stance: "Cautious consolidation archivist.",
            salience_criteria: "Retain durable operational commitments.",
            evidence_bar: "Cite live memory records for every distillation.",
            redlines: &["Never store credentials."],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        admitted: &[&str],
    ) -> Result<(), String> {
        let ProposalDraft::Consolidate {
            action, cited_ids, ..
        } = draft
        else {
            panic!("consolidate lens saw a non-consolidate draft");
        };
        if self.reject_action == Some(*action) {
            return Err(format!("lens refuses {action}"));
        }
        for id in *cited_ids {
            if !admitted.contains(id) {
                return Err(format!("lens does not admit {id}"));
            }
        }
        Ok(())
    }
}

struct RejectingConsolidatePolicy;

#[async_trait]
impl PolicyHook for RejectingConsolidatePolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::Reject {
            reason: "policy refuses consolidation".to_string(),
        })
    }
}

struct ConsolidateEmbedder {
    identity: EmbeddingIdentity,
}

#[async_trait]
impl Embedder for ConsolidateEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(texts
            .iter()
            .map(|text| {
                if text.to_ascii_lowercase().contains("wal") {
                    vec![1.0, 0.0]
                } else {
                    vec![0.0, 1.0]
                }
            })
            .collect())
    }
}

struct ConsolidateBinding {
    snapshot: ConsolidateSnapshot,
    vector_reads: AtomicUsize,
}

impl ConsolidateBinding {
    fn new(snapshot: ConsolidateSnapshot) -> Self {
        Self {
            snapshot,
            vector_reads: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl WorkflowBinding for ConsolidateBinding {
    async fn recall_snapshot(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        unserved()
    }

    async fn recall_vectors(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: &EmbeddingIdentity,
        _expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        unserved()
    }

    async fn capture(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        unserved()
    }

    async fn record_absorb_pending(
        &self,
        _principal: &Principal,
        _request: &MemoryCaptureRequest,
        _body: &Value,
        _pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn absorb_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _candidate_id: &str,
        _max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        unserved()
    }

    async fn review_candidate(
        &self,
        _principal: &Principal,
        _request: &MemoryCandidatesReviewRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn update_candidate(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _update: &MemoryRecordsUpdateRequest,
        _dismiss: &MemoryCandidatesDismissRequest,
        _cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        unserved()
    }

    async fn recorded_update(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        unserved()
    }

    async fn settled_record(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        unserved()
    }

    async fn settle_recall(
        &self,
        _principal: &Principal,
        _request: &MemoryRecallRequest,
        _identity: Option<&EmbeddingIdentity>,
        _expected: &SnapshotFact,
        _fills: &[RecordFill],
        _plan: &KnowledgeReadPlan,
        _knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        unserved()
    }

    async fn fill_record_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _identity: &EmbeddingIdentity,
        _fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        unserved()
    }

    async fn consolidate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _context: Option<&str>,
        _max_records: usize,
        _cursor: Option<&str>,
    ) -> Result<(ConsolidateSnapshot, Option<String>), SpiError> {
        Ok((self.snapshot.clone(), None))
    }

    async fn consolidate_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _context: Option<&str>,
        _max_records: usize,
        _cursor: Option<&str>,
        _identity: &EmbeddingIdentity,
        expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        self.vector_reads.fetch_add(1, Ordering::SeqCst);
        let records = self.snapshot.records.clone();
        assert_eq!(
            page_fact(&records),
            expected,
            "the test page must align with the expected facts"
        );
        Ok(records
            .into_iter()
            .map(|record| PageVector {
                record,
                vector: None,
            })
            .collect())
    }
}

async fn run_consolidate(
    snapshot: ConsolidateSnapshot,
    reply: Value,
    request: &ConsolidateRequest<'_>,
    lens: Option<&dyn DomainLens>,
    policy_hook: Option<&dyn PolicyHook>,
    embedder: Option<&dyn Embedder>,
) -> (
    Result<ConsolidatePlan, SpiError>,
    Option<ObservedConsolidate>,
) {
    let workflows = SpiMindWorkflows::new(ConsolidateBinding::new(snapshot));
    let reasoner = ConsolidateReasoner::new(reply);
    let caps = MindCapabilities {
        embedder,
        reasoner: Some(&reasoner),
        policy_hook,
        ..bare_caps()
    };
    let result = workflows
        .consolidate(&principal(), "spc_1", request, lens, &caps)
        .await;
    let observed = reasoner.last.lock().expect("observed").clone();
    (result, observed)
}

#[test]
fn consolidate_prompt_layers_and_task_kind_serde() {
    assert_eq!(
        serde_json::to_value(CognitiveTaskKind::Consolidate).expect("task kind serializes"),
        json!("consolidate")
    );
    let builtins = builtin_consolidate_modules();
    let ids: Vec<&str> = builtins.iter().map(|module| module.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "mindcore.consolidation_distillation_and_supersession",
            "mindcore.consolidation_cognition_synthesis",
            "mindcore.consolidation_atomicity_and_non_duplication",
            "mindcore.consolidation_escalation_criteria",
        ]
    );
    for module in &builtins {
        assert!(module.applies_to(CognitiveTaskKind::Consolidate));
        assert_eq!(
            module.task_kinds.as_deref(),
            Some(&[CognitiveTaskKind::Consolidate][..])
        );
    }
    let base = compose_consolidate_prompt(None, &[]).expect("base consolidate prompt");
    assert_eq!(base.methodology, CONSOLIDATE_METHODOLOGY);
    assert_eq!(base.task_kind, CognitiveTaskKind::Consolidate);
    assert_eq!(base.builtin_modules.len(), builtins.len());
    assert!(!base.has_domain_lens);
    assert!(base.rendered.contains(CONSOLIDATE_METHODOLOGY));
    assert!(base.rendered.contains("Strict in-scope invariant"));
    assert!(base.rendered.contains("Precedence invariant"));
    for module in &builtins {
        assert!(base.rendered.contains(&module.id));
    }

    let lens = ConsolidateLens {
        reject_action: None,
    };
    let extension = PromptExtension::new(
        "acme.consolidate_eval",
        "Consolidate evaluation guidance",
        "Prefer durable operational facts and cite every supporting record.",
    )
    .for_task_kinds([CognitiveTaskKind::Consolidate]);
    let composed =
        compose_consolidate_prompt(Some(&lens), &[extension]).expect("layered consolidate prompt");
    assert!(composed.has_domain_lens);
    assert_eq!(composed.extensions.len(), 1);
    assert!(composed.rendered.contains("[acme.consolidate_eval]"));
    assert!(composed
        .rendered
        .contains("Prefer durable operational facts and cite every supporting record."));
    assert!(composed.rendered.contains("## Domain guidance"));
    assert!(composed.rendered.contains("Precedence invariant"));
    assert!(composed.rendered.contains("Strict in-scope invariant"));
}

#[tokio::test]
async fn consolidate_accepts_all_four_closed_actions() {
    let mut distill = distill_reply_item(&["rec_backup_1", "rec_backup_2"]);
    distill["supersedes_entry_id"] = json!("ke_stale");
    let reply = items_reply(vec![
        distill,
        append_reply_item("cog_new", &["rec_backup_1", "rec_backup_2"]),
        escalate_reply_item("Records disagree on retention.", &["rec_backup_1"]),
        no_change_reply_item(),
    ]);
    let request = consolidate_request(ConsolidateTarget::Both);
    let (result, observed) =
        run_consolidate(consolidate_snapshot(), reply, &request, None, None, None).await;
    let plan = result.expect("all four actions validate");
    let observed = observed.expect("reasoner observed");
    assert_eq!(observed.task_kind, CognitiveTaskKind::Consolidate);
    assert!(observed.system_prompt.contains(CONSOLIDATE_METHODOLOGY));
    let payload: Value = serde_json::from_str(&observed.user_payload).expect("payload is JSON");
    assert_eq!(payload["subject_id"], "subj_1");
    assert_eq!(payload["context"], "ctx_a");
    assert_eq!(payload["target"], "both");
    assert_eq!(payload["max_records"], 32);
    assert_eq!(payload["knowledge_entries"][0]["entry_id"], "ke_stale");
    assert_eq!(
        payload["knowledge_entries"][0]["canonical_name"],
        "ke_stale"
    );
    assert_eq!(payload["knowledge_entries"][0]["revision"], 1);
    assert_eq!(payload["cognition"][0]["record_id"], "cog_existing");
    assert_eq!(payload["mind_state"]["summary"], "derived state");
    let payload_text = observed.user_payload.as_str();
    for (id, text) in [
        (
            "rec_backup_1",
            "The staging database archives nightly WAL segments to object storage.",
        ),
        (
            "rec_backup_2",
            "Nightly WAL archives are written encrypted to object storage.",
        ),
        (
            "rec_office",
            "Visitor parking passes expire at the end of each business day.",
        ),
    ] {
        assert!(payload_text.contains(id));
        assert!(payload_text.contains(text));
    }

    assert_eq!(plan.proposals.len(), 4);
    assert!(!plan.has_more);
    match &plan.proposals[0] {
        ConsolidateProposal::DistillKnowledge {
            entry,
            cited_record_ids,
            supersedes_entry_id,
            expected_superseded_revision,
        } => {
            let digest = blake3::hash(b"spc_1|subj_1|rec_backup_1,rec_backup_2")
                .to_hex()
                .to_string();
            assert_eq!(entry.entry_id, format!("ke_consolidate_{}", &digest[..16]));
            assert_eq!(entry.entry_type, "fact");
            assert_eq!(entry.status, "confirmed");
            assert_eq!(
                entry.canonical_name.as_str(),
                "Staging database backup policy"
            );
            assert_eq!(
                entry.body.summary.as_deref(),
                Some(
                    "Staging PostgreSQL backups archive WAL segments nightly to encrypted object storage."
                )
            );
            let value = serde_json::to_value(entry).expect("entry prints");
            assert_eq!(value["schema_version"], 1);
            assert_eq!(value["source_anchor"]["source_id"], "memory:rec_backup_1");
            assert_eq!(
                value["source_anchor"]["extensions"]["mindcore"]["consolidated_from_record_ids"],
                json!(["rec_backup_1", "rec_backup_2"])
            );
            assert_eq!(
                value["extensions"]["mindcore"]["consolidated_from_record_ids"],
                json!(["rec_backup_1", "rec_backup_2"])
            );
            assert_eq!(
                value["extensions"]["mindcore"]["consolidation_methodology"],
                CONSOLIDATE_METHODOLOGY
            );
            assert_eq!(
                value["extensions"]["mindcore"]["consolidation_key"],
                "consolidate-key-1"
            );
            assert_eq!(
                *cited_record_ids,
                vec!["rec_backup_1".to_string(), "rec_backup_2".to_string()]
            );
            assert_eq!(supersedes_entry_id.as_deref(), Some("ke_stale"));
            assert_eq!(*expected_superseded_revision, Some(1));
        }
        other => panic!("expected a distillation, got {other:?}"),
    }
    match &plan.proposals[1] {
        ConsolidateProposal::AppendCognition { record, cited_ids } => {
            let value = serde_json::to_value(record).expect("record prints");
            assert_eq!(value["record_id"], "cog_new");
            assert_eq!(
                value["basis"]["evidence"]
                    .as_array()
                    .expect("basis evidence")
                    .len(),
                2
            );
            assert_eq!(
                *cited_ids,
                vec!["rec_backup_1".to_string(), "rec_backup_2".to_string()]
            );
        }
        other => panic!("expected an appended cognition, got {other:?}"),
    }
    match &plan.proposals[2] {
        ConsolidateProposal::Escalated { escalation } => {
            assert_eq!(
                escalation,
                &ConsolidateEscalation {
                    rationale: "Records disagree on retention.".to_string(),
                    cited_ids: vec!["rec_backup_1".to_string()],
                    proposed_action: None,
                    proposed_draft: None,
                }
            );
        }
        other => panic!("expected an escalation, got {other:?}"),
    }
    assert!(matches!(plan.proposals[3], ConsolidateProposal::NoChange));
}

#[tokio::test]
async fn consolidate_rejects_closed_schema_violations() {
    let mut extra_key = distill_reply_item(&["rec_backup_1"]);
    extra_key["extra"] = json!(true);
    let mut unknown_supersede = distill_reply_item(&["rec_backup_1"]);
    unknown_supersede["supersedes_entry_id"] = json!("ke_missing");
    let mut spec_supersede = distill_reply_item(&["rec_backup_1"]);
    spec_supersede["supersedes_entry_id"] = json!("spec.notes");
    let mut non_fact = distill_reply_item(&["rec_backup_1"]);
    non_fact["entry_type"] = json!("location");
    let mut empty_name = distill_reply_item(&["rec_backup_1"]);
    empty_name["canonical_name"] = json!("   ");
    let mut empty_summary = distill_reply_item(&["rec_backup_1"]);
    empty_summary["summary"] = json!("");
    let mut hallucinated_record = distill_reply_item(&["rec_missing"]);
    hallucinated_record["cited_record_ids"] = json!(["rec_missing"]);
    let mut hallucinated_cognition = append_reply_item("cog_new", &["rec_backup_1"]);
    hallucinated_cognition["cited_ids"] = json!(["rec_missing"]);
    hallucinated_cognition["record"]["basis"]["evidence"] = json!([{
        "kind": "memory_record",
        "namespace": "mindcore",
        "id": "rec_missing",
    }]);
    let mut mismatched_basis = append_reply_item("cog_new", &["rec_backup_1"]);
    mismatched_basis["cited_ids"] = json!(["rec_backup_2"]);
    let mut malformed_record = append_reply_item("cog_new", &["rec_backup_1"]);
    malformed_record["record"]["kind"] = json!("not_a_cognition_kind");
    let oversize = items_reply(vec![no_change_reply_item(); 33]);

    let cases: Vec<(&str, ConsolidateTarget, Value)> = vec![
        (
            "unknown action",
            ConsolidateTarget::Both,
            items_reply(vec![json!({"action": "promote"})]),
        ),
        (
            "extra item key",
            ConsolidateTarget::Both,
            items_reply(vec![extra_key]),
        ),
        (
            "extra top-level key",
            ConsolidateTarget::Both,
            json!({ "items": [no_change_reply_item()], "extra": true }),
        ),
        ("empty items", ConsolidateTarget::Both, items_reply(vec![])),
        (
            "hallucinated record",
            ConsolidateTarget::Both,
            items_reply(vec![hallucinated_record]),
        ),
        (
            "unknown supersedes",
            ConsolidateTarget::Both,
            items_reply(vec![unknown_supersede]),
        ),
        (
            "spec supersedes",
            ConsolidateTarget::Both,
            items_reply(vec![spec_supersede]),
        ),
        (
            "non-fact entry type",
            ConsolidateTarget::Both,
            items_reply(vec![non_fact]),
        ),
        (
            "empty canonical name",
            ConsolidateTarget::Both,
            items_reply(vec![empty_name]),
        ),
        (
            "empty summary",
            ConsolidateTarget::Both,
            items_reply(vec![empty_summary]),
        ),
        (
            "empty record citations",
            ConsolidateTarget::Both,
            items_reply(vec![distill_reply_item(&[])]),
        ),
        (
            "empty escalate rationale",
            ConsolidateTarget::Both,
            items_reply(vec![escalate_reply_item("  ", &["rec_backup_1"])]),
        ),
        (
            "hallucinated cognition citation",
            ConsolidateTarget::Both,
            items_reply(vec![hallucinated_cognition]),
        ),
        (
            "mismatched basis evidence",
            ConsolidateTarget::Both,
            items_reply(vec![mismatched_basis]),
        ),
        (
            "malformed cognition record",
            ConsolidateTarget::Both,
            items_reply(vec![malformed_record]),
        ),
        (
            "distill under cognition target",
            ConsolidateTarget::Cognition,
            items_reply(vec![distill_reply_item(&["rec_backup_1"])]),
        ),
        (
            "cognition under knowledge target",
            ConsolidateTarget::Knowledge,
            items_reply(vec![append_reply_item("cog_new", &["rec_backup_1"])]),
        ),
        ("oversize items", ConsolidateTarget::Both, oversize),
    ];
    for (name, target, reply) in cases {
        let request = consolidate_request(target);
        let (result, _) =
            run_consolidate(consolidate_snapshot(), reply, &request, None, None, None).await;
        assert!(
            matches!(result, Err(SpiError::InvalidReasonerOutput(_))),
            "{name}: expected invalid reasoner output, got {result:?}"
        );
    }
}

#[tokio::test]
async fn consolidate_lens_accepts_and_rejects() {
    let request = consolidate_request(ConsolidateTarget::Both);
    let rejecting = ConsolidateLens {
        reject_action: Some("distill_knowledge"),
    };
    let distill_reply = items_reply(vec![distill_reply_item(&["rec_backup_1"])]);
    let (result, _) = run_consolidate(
        consolidate_snapshot(),
        distill_reply.clone(),
        &request,
        Some(&rejecting),
        None,
        None,
    )
    .await;
    assert!(matches!(
        result,
        Err(SpiError::PolicyRejected(reason)) if reason == "lens refuses distill_knowledge"
    ));

    let accepting = ConsolidateLens {
        reject_action: None,
    };
    let (result, _) = run_consolidate(
        consolidate_snapshot(),
        items_reply(vec![append_reply_item("cog_new", &["rec_backup_2"])]),
        &request,
        Some(&accepting),
        None,
        None,
    )
    .await;
    assert!(matches!(
        result.expect("lens accepts"),
        ConsolidatePlan { proposals, .. }
            if matches!(proposals.as_slice(), [ConsolidateProposal::AppendCognition { .. }])
    ));

    let (result, _) = run_consolidate(
        consolidate_snapshot(),
        items_reply(vec![escalate_reply_item(
            "Needs review.",
            &["rec_backup_1", "ke_stale"],
        )]),
        &request,
        Some(&accepting),
        None,
        None,
    )
    .await;
    assert!(result.is_ok(), "knowledge ids are admitted to the lens");
}

#[tokio::test]
async fn consolidate_policy_default_human_review_and_reject() {
    let request = consolidate_request(ConsolidateTarget::Both);
    let reply = items_reply(vec![
        distill_reply_item(&["rec_backup_1"]),
        append_reply_item("cog_new", &["rec_backup_1"]),
    ]);
    let (result, _) = run_consolidate(
        consolidate_snapshot(),
        reply.clone(),
        &request,
        None,
        None,
        None,
    )
    .await;
    let plan = result.expect("default bounded auto policy");
    assert!(matches!(
        plan.proposals.as_slice(),
        [
            ConsolidateProposal::DistillKnowledge { .. },
            ConsolidateProposal::AppendCognition { .. }
        ]
    ));

    let human = HumanReviewPolicy;
    let (result, _) = run_consolidate(
        consolidate_snapshot(),
        reply.clone(),
        &request,
        None,
        Some(&human),
        None,
    )
    .await;
    let plan = result.expect("human review holds proposals");
    assert_eq!(plan.proposals.len(), 2);
    match &plan.proposals[0] {
        ConsolidateProposal::Escalated { escalation } => {
            assert!(escalation.rationale.contains("human review"));
            assert_eq!(
                escalation.proposed_action.as_deref(),
                Some("distill_knowledge")
            );
            assert_eq!(escalation.cited_ids, vec!["rec_backup_1".to_string()]);
        }
        other => panic!("expected a held distillation, got {other:?}"),
    }
    match &plan.proposals[1] {
        ConsolidateProposal::Escalated { escalation } => {
            assert_eq!(
                escalation.proposed_action.as_deref(),
                Some("append_cognition")
            );
            assert_eq!(escalation.cited_ids, vec!["rec_backup_1".to_string()]);
        }
        other => panic!("expected a held cognition, got {other:?}"),
    }

    let rejecting = RejectingConsolidatePolicy;
    let (result, _) = run_consolidate(
        consolidate_snapshot(),
        reply,
        &request,
        None,
        Some(&rejecting),
        None,
    )
    .await;
    assert!(matches!(
        result,
        Err(SpiError::PolicyRejected(reason)) if reason == "policy refuses consolidation"
    ));

    let (result, _) = run_consolidate(
        consolidate_snapshot(),
        items_reply(vec![
            escalate_reply_item("Needs review.", &["rec_backup_1"]),
            no_change_reply_item(),
        ]),
        &request,
        None,
        Some(&rejecting),
        None,
    )
    .await;
    let plan = result.expect("escalate and no_change are not policy drafts");
    assert!(matches!(
        plan.proposals.as_slice(),
        [
            ConsolidateProposal::Escalated { .. },
            ConsolidateProposal::NoChange
        ]
    ));
}

#[tokio::test]
async fn consolidate_degrades_to_lexical_clustering_without_embedder() {
    let request = consolidate_request(ConsolidateTarget::Both);
    let (result, observed) = run_consolidate(
        consolidate_snapshot(),
        items_reply(vec![no_change_reply_item()]),
        &request,
        None,
        None,
        None,
    )
    .await;
    let plan = result.expect("lexical degradation completes");
    assert!(matches!(
        plan.proposals.as_slice(),
        [ConsolidateProposal::NoChange]
    ));
    let payload: Value =
        serde_json::from_str(&observed.expect("observed").user_payload).expect("payload JSON");
    let clusters = payload["clusters"].as_array().expect("clusters array");
    assert_eq!(clusters.len(), 2);
    let mut cluster_ids: Vec<Vec<String>> = clusters
        .iter()
        .map(|cluster| {
            cluster["record_ids"]
                .as_array()
                .expect("record ids")
                .iter()
                .map(|id| id.as_str().expect("id").to_string())
                .collect()
        })
        .collect();
    cluster_ids.sort();
    let mut expected = vec![
        vec!["rec_backup_1".to_string(), "rec_backup_2".to_string()],
        vec!["rec_office".to_string()],
    ];
    expected.sort();
    assert_eq!(cluster_ids, expected);
    let flattened: Vec<&str> = cluster_ids.iter().flatten().map(String::as_str).collect();
    assert_eq!(flattened.len(), 3);
    for record_id in ["rec_backup_1", "rec_backup_2", "rec_office"] {
        assert_eq!(
            flattened.iter().filter(|id| **id == record_id).count(),
            1,
            "{record_id} must appear in exactly one cluster"
        );
    }
}

#[tokio::test]
async fn consolidate_groups_clusters_by_cosine_similarity_with_embedder() {
    let request = consolidate_request(ConsolidateTarget::Both);
    let embedder = ConsolidateEmbedder {
        identity: EmbeddingIdentity {
            provider_id: "test".to_string(),
            model_id: "concept".to_string(),
            model_version: "v1".to_string(),
            dim: 2,
        },
    };
    let (result, observed) = run_consolidate(
        consolidate_snapshot(),
        items_reply(vec![no_change_reply_item()]),
        &request,
        None,
        None,
        Some(&embedder),
    )
    .await;
    result.expect("embedding clustering completes");
    let payload: Value =
        serde_json::from_str(&observed.expect("observed").user_payload).expect("payload JSON");
    let clusters = payload["clusters"].as_array().expect("clusters array");
    assert_eq!(clusters.len(), 2);
    let backup_cluster = clusters
        .iter()
        .find(|cluster| {
            cluster["record_ids"]
                .as_array()
                .expect("record ids")
                .iter()
                .any(|id| id == "rec_backup_1")
        })
        .expect("backup cluster");
    let backup_ids = backup_cluster["record_ids"]
        .as_array()
        .expect("record ids")
        .iter()
        .map(|id| id.as_str().expect("id").to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        backup_ids,
        vec!["rec_backup_1".to_string(), "rec_backup_2".to_string()]
    );
}

#[tokio::test]
async fn consolidate_validates_request_and_requires_reasoner() {
    let request = consolidate_request(ConsolidateTarget::Both);
    let binding = ConsolidateBinding::new(consolidate_snapshot());
    let workflows = SpiMindWorkflows::new(binding);
    let caps = bare_caps();
    assert!(matches!(
        workflows
            .consolidate(&principal(), "spc_1", &request, None, &caps)
            .await,
        Err(SpiError::ReasonerUnavailable)
    ));

    let reasoner = ConsolidateReasoner::new(items_reply(vec![no_change_reply_item()]));
    let caps = MindCapabilities {
        reasoner: Some(&reasoner),
        ..bare_caps()
    };
    for invalid in [
        ConsolidateRequest {
            subject_id: "   ",
            ..request.clone()
        },
        ConsolidateRequest {
            idempotency_key: "",
            ..request.clone()
        },
        ConsolidateRequest {
            max_records: 0,
            ..request.clone()
        },
        ConsolidateRequest {
            max_records: 257,
            ..request.clone()
        },
    ] {
        let workflows = SpiMindWorkflows::new(ConsolidateBinding::new(consolidate_snapshot()));
        assert!(matches!(
            workflows
                .consolidate(&principal(), "spc_1", &invalid, None, &caps)
                .await,
            Err(SpiError::InvalidInput(_))
        ));
    }
}

#[tokio::test]
async fn default_consolidation_legs_refuse_with_capability_port_missing() {
    let binding = RefusingBinding(SpiError::InvalidInput("refused".to_string()));
    let principal = principal();
    let error = binding
        .consolidate_snapshot(&principal, "spc_1", "subj_1", None, 32, None)
        .await
        .expect_err("default snapshot leg refuses");
    assert!(matches!(
        error,
        SpiError::Settlement(refusal) if refusal.code == SpokeRejectCode::CapabilityPortMissing
    ));
    let identity = EmbeddingIdentity {
        provider_id: "test".to_string(),
        model_id: "model".to_string(),
        model_version: "v1".to_string(),
        dim: 2,
    };
    let error = binding
        .consolidate_vectors(
            &principal,
            "spc_1",
            "subj_1",
            None,
            32,
            None,
            &identity,
            &[],
        )
        .await
        .expect_err("default vectors leg refuses");
    assert!(matches!(
        error,
        SpiError::Settlement(refusal) if refusal.code == SpokeRejectCode::CapabilityPortMissing
    ));
}
