//! The whole consumer MVP over the public `mindcore-runtime` API only.
//!
//! One external host runs the owner-named journey in order and reopens the whole composition
//! between production and consumption: the registry, a subject, a source corpus with two mock
//! reasoners, the persisted report and its resume, the candidate/subject/record/grant/freeze
//! lifecycle, adoption, document writes, admitted search, knowledge get/put/list, `recall_context`,
//! `absorb` (settle, pending, replay and revalidation), `deliberate`, 513+ entry pagination, then
//! the existing capture/review/recall/cognition_read surface.
//!
//! The workflow calls run before the 513-row phase: `recall_context` reads knowledge through the
//! bounded 512-row list, so composing it past that bound stays deferred (`I-000314`).
//!
//! The crate links `mindcore-runtime` and nothing beneath it: every request, answer, provider and
//! result type below is re-exported there, the reasoners and embedder are ordinary trait
//! implementations, and no transaction, table or live model is reached.

use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mindcore_runtime::ingest::methodology::{self, ReviewAction};
use mindcore_runtime::ingest::{
    DocumentImport, DocumentImportResult, IngestProviders, PolicyBinding, PolicyDescriptor,
    ProposalOutcome, ProviderBinding, RoleBindingDescriptor, SourceDocument, StartIngest,
};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, authority_database, journal_dir, BatchState, CallerId, Capture, CognitionTarget,
    ContextPack, DeliberateOutcome, DomainLens, Embedder, EmbeddingIdentity, Evidence,
    KnowledgeAdoptRequest, KnowledgeEntry, KnowledgeScope, LensOutput,
    MemoryCandidatesDismissRequest, MemoryCandidatesGetRequest, MemoryCandidatesListRequest,
    MemoryCandidatesReviewDecision, MemoryGrantsGrantRequest, MemoryGrantsListRequest,
    MemoryGrantsRevokeRequest, MemoryRecordsCreateRequest, MemoryRecordsDeleteRequest,
    MemoryRecordsGetRequest, MemoryRecordsListRequest, MemoryRecordsPromoteRequest,
    MemoryRecordsUpdateRequest, MemorySpacesFreezeRequest, MemorySpacesUnfreezeRequest,
    MemorySubjectsEnsureRequest, MemorySubjectsFenceRequest, MemorySubjectsGetRequest, Mind,
    MindId, MindProviders, MindStore, PolicyDecision, PolicyHook, Principal, ProposalDraft,
    Reasoner, Recall, RetainedRecord, SettlementDraft, SpiError, SpokeRejectCode, SpokeResult,
    StructuredReasonRequest, TenantAuthorities, TenantRepos,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const MIRA: &str = "caller_mira";
const TENANT: &str = "acme";
const SUBJECT: &str = "subject_mvp";
const LIFE_SUBJECT: &str = "subject_life";
const EXTRACTOR_IMPL: &str = "reasoner.extractor";
const REVIEWER_IMPL: &str = "reasoner.reviewer";
const SHARED_SCOPE: &str = "spc_shared";
const SHARED_COLLECTION: &str = "shared";
const SHARED_ENTRY: &str = "ke_shared";
const ALPHA: &str = "Alpha: the north gate is open.\n";
const BETA: &str = "Beta: the gate stays closed.\n";
/// The extractor's Beta claim says what the Beta chunk does not, so its rejection is evidenced.
const BETA_CLAIM: &str = "Beta: the gate is open.";
const DELTA: &str = "Delta: the gate was repaired.\n";
/// A restatement the Delta chunk supports; the revision may not introduce an actor it lacks.
const DELTA_REVISION: &str = "The gate was repaired.";
const GAMMA: &str = "Gamma: the gate was painted green.\n";
const ROWS: u32 = 513;
const DOCUMENT: &str = "spec.notes";
const PROSE: &str = "Silver birch bark under snow\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
    }
}

fn refused<T>(result: SpokeResult<T>) -> SpokeRejectCode {
    match result {
        SpokeResult::Reject(reject) => reject.code,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

/// Responses are pinned DTOs; only their wire projection is read here.
macro_rules! value_of {
    ($response:expr) => {
        serde_json::to_value($response).expect("the response serializes")
    };
}

/// One activated tenant, its shared adoption source, the registry's Mind and a journal root.
struct Host {
    _dir: TempDir,
    store: MindStore,
    store_path: PathBuf,
    root: PathBuf,
    journal: PathBuf,
    repos: Arc<TenantRepos>,
    principal: Principal,
    mind: String,
}

async fn host() -> Host {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let store_path = authority_database(&tenant);
    let store = MindStore::from_tenant(&tenant, mindcore_runtime::HostServices::single_threaded());
    // The host's shared source, written before the journey: an adoption is the caller's, the
    // source row is the host's configuration.
    ok(store
        .knowledge(KnowledgeScope::new(SHARED_COLLECTION))
        .write_carrier_entry(knowledge_row(SHARED_ENTRY), None)
        .await);
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("MVP".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the journal medium");
    Host {
        _dir: dir,
        store,
        store_path,
        root,
        journal,
        repos,
        principal,
        mind: created.id.as_str().to_owned(),
    }
}

impl Host {
    fn mind_id(&self) -> MindId {
        MindId::new(self.mind.clone())
    }

    /// The documented host composition: the authenticated handle, its journal publisher, the
    /// host's adoption route and, when the phase needs them, the role and workflow providers.
    async fn handle(&self, ingest: Option<IngestProviders>, providers: MindProviders) -> Mind {
        let handle = ok(Mind::open_authenticated(
            &self.store,
            self.principal.clone(),
            &self.mind,
            &self.repos,
        )
        .await)
        .with_journal_publisher(journal_dir(self.journal.clone()))
        .with_providers(providers)
        .with_adoption_route(mindcore_runtime::AdoptionRoute {
            scope_id: SHARED_SCOPE.to_owned(),
            source: KnowledgeScope::new(SHARED_COLLECTION),
        });
        match ingest {
            Some(ingest) => handle.with_ingest_providers(ingest),
            None => handle,
        }
    }
}

/// Drop the store and every authority it was opened through and rebuild them from the same root:
/// nothing below the next handle answers from the process that wrote the run.
async fn reopen(host: Host) -> Host {
    let Host {
        _dir,
        store,
        store_path,
        root,
        journal,
        repos,
        principal,
        mind,
    } = host;
    store.close().await;
    drop(repos);
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    assert_eq!(
        authority_database(&tenant),
        store_path,
        "the rebuilt tenant is the one the journey wrote in"
    );
    let store = MindStore::from_tenant(&tenant, mindcore_runtime::HostServices::single_threaded());
    Host {
        _dir,
        store,
        store_path,
        root,
        journal,
        repos,
        principal,
        mind,
    }
}

fn sources() -> DocumentImport {
    DocumentImport {
        batch_id: "mvp-1".to_owned(),
        correction_round: 0,
        documents: [ALPHA, BETA, DELTA, GAMMA]
            .into_iter()
            .enumerate()
            .map(|(index, bytes)| SourceDocument {
                entry_id: format!("spec.doc{index}"),
                bytes: bytes.to_owned(),
            })
            .collect(),
    }
}

fn start(run_id: &str, import: DocumentImportResult) -> StartIngest {
    StartIngest {
        run_id: run_id.to_owned(),
        import,
        intent: "Tell the operator how the north gate stands.".to_owned(),
        methodology_version: methodology::METHODOLOGY_VERSION.to_owned(),
        subject_id: SUBJECT.to_owned(),
        extractor: RoleBindingDescriptor {
            binding_id: "extractor".to_owned(),
            implementation: EXTRACTOR_IMPL.to_owned(),
        },
        reviewer: RoleBindingDescriptor {
            binding_id: "reviewer".to_owned(),
            implementation: REVIEWER_IMPL.to_owned(),
        },
        settlement_policy: PolicyDescriptor {
            policy_id: "policy.default".to_owned(),
            mode: "auto_settle".to_owned(),
        },
        concurrency: NonZeroUsize::new(1).expect("one worker"),
    }
}

type Handler = dyn Fn(&StructuredReasonRequest<'_>) -> Result<Value, SpiError> + Send + Sync;

struct MockReasoner {
    handler: Arc<Handler>,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Reasoner for MockReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.handler)(&request)
    }
}

fn mock(
    handler: impl Fn(&StructuredReasonRequest<'_>) -> Result<Value, SpiError> + Send + Sync + 'static,
) -> (Arc<dyn Reasoner>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let reasoner: Arc<dyn Reasoner> = Arc::new(MockReasoner {
        handler: Arc::new(handler),
        calls: Arc::clone(&calls),
    });
    (reasoner, calls)
}

fn payload(request: &StructuredReasonRequest<'_>) -> Value {
    serde_json::from_str(request.user_payload).expect("the role payload is JSON")
}

/// One claim covering the chunk it was prompted with; Beta's claim is unsupported by its chunk.
fn whole_chunk_claim(request: &StructuredReasonRequest<'_>) -> Value {
    let payload = payload(request);
    let document = &payload["document"];
    let chunk_text = payload["chunk_text"].as_str().unwrap_or_default();
    let text = if chunk_text.contains("Beta") {
        BETA_CLAIM
    } else {
        chunk_text.trim()
    };
    json!({
        "kind": "note",
        "content": { "text": text },
        "anchor": {
            "chunk_id": document["chunk_id"],
            "byte_start": document["byte_start"],
            "byte_end": document["byte_end"],
        },
    })
}

/// Accepts supported claims, rejects Beta's, and revises Delta's within its own chunk.
fn decisions(request: &StructuredReasonRequest<'_>) -> Value {
    let payload = payload(request);
    let chunk_text = payload["chunk_text"].as_str().unwrap_or_default();
    let decisions: Vec<Value> = payload["claims"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|claim| {
            if chunk_text.contains("Beta") {
                json!({
                    "index": claim["index"],
                    "action": "reject",
                    "reason": "the chunk states the gate stays closed",
                })
            } else if chunk_text.contains("Delta") {
                json!({
                    "index": claim["index"],
                    "action": "revise",
                    "kind": "note",
                    "reason": "restated within the chunk",
                    "content": { "text": DELTA_REVISION },
                })
            } else {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "the chunk states the claim",
                })
            }
        })
        .collect();
    json!({ "decisions": decisions })
}

fn bindings(
    extractor: Arc<dyn Reasoner>,
    reviewer: Arc<dyn Reasoner>,
    policy: Arc<dyn PolicyHook>,
) -> IngestProviders {
    IngestProviders {
        extractor: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "extractor".to_owned(),
                implementation: EXTRACTOR_IMPL.to_owned(),
            },
            reasoner: extractor,
        },
        reviewer: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "reviewer".to_owned(),
                implementation: REVIEWER_IMPL.to_owned(),
            },
            reasoner: reviewer,
        },
        policy: PolicyBinding {
            descriptor: PolicyDescriptor {
                policy_id: "policy.default".to_owned(),
                mode: "auto_settle".to_owned(),
            },
            hook: policy,
        },
    }
}

struct AutoPolicy;

#[async_trait::async_trait]
impl PolicyHook for AutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

/// A stable two-dimension embedding the workflow accepts (a zero vector would be refused).
struct FixedEmbedder {
    identity: EmbeddingIdentity,
}

impl FixedEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "test".to_owned(),
                model_id: "fixed".to_owned(),
                model_version: "1".to_owned(),
                dim: 2,
            },
        }
    }
}

#[async_trait::async_trait]
impl Embedder for FixedEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Ok(texts
            .iter()
            .map(|text| vec![1.0, text.len() as f32])
            .collect())
    }
}

struct WorkflowLens;

impl DomainLens for WorkflowLens {
    fn describe(&self, task_kind: mindcore_runtime::CognitiveTaskKind) -> LensOutput<'_> {
        let salience = match task_kind {
            mindcore_runtime::CognitiveTaskKind::Absorb => "a capture that names a decision",
            mindcore_runtime::CognitiveTaskKind::Deliberate => "a claim its evidence carries",
            mindcore_runtime::CognitiveTaskKind::Rerank => "the current turn",
            mindcore_runtime::CognitiveTaskKind::Route => "the current turn",
            mindcore_runtime::CognitiveTaskKind::IngestExtract => "a quote span",
            mindcore_runtime::CognitiveTaskKind::IngestReview => "a quote span",
            mindcore_runtime::CognitiveTaskKind::Consolidate => "a durable fact",
            _ => "a durable fact",
        };
        LensOutput {
            persona_and_stance: "a careful reader",
            salience_criteria: salience,
            evidence_bar: "a cited source",
            redlines: &["never invent a source"],
        }
    }

    fn validate_proposal(
        &self,
        draft: &ProposalDraft<'_>,
        admitted: &[&str],
    ) -> Result<(), String> {
        let cited = match draft {
            ProposalDraft::Absorb { cited_ids, .. } => *cited_ids,
            ProposalDraft::Cognition { cited_ids, .. } => *cited_ids,
            ProposalDraft::Consolidate { cited_ids, .. } => *cited_ids,
            _ => &[],
        };
        if cited.iter().any(|id| !admitted.contains(id)) {
            return Err("a cited id is not admitted".to_owned());
        }
        Ok(())
    }
}

/// One host reasoner serving all three workflow tasks. It can move the page it was prompted
/// with, which is how the release revalidation is observed from outside.
struct WorkflowReasoner {
    mover: Option<Arc<Mind>>,
    rerank_calls: Arc<AtomicUsize>,
    absorb_calls: Arc<AtomicUsize>,
    deliberate_calls: Arc<AtomicUsize>,
    moves: Arc<AtomicUsize>,
}

impl WorkflowReasoner {
    fn new(mover: Option<Arc<Mind>>) -> Self {
        Self {
            mover,
            rerank_calls: Arc::new(AtomicUsize::new(0)),
            absorb_calls: Arc::new(AtomicUsize::new(0)),
            deliberate_calls: Arc::new(AtomicUsize::new(0)),
            moves: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn counts(&self) -> (Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        (
            Arc::clone(&self.rerank_calls),
            Arc::clone(&self.absorb_calls),
            Arc::clone(&self.deliberate_calls),
        )
    }

    /// Move the first prompted record under a fresh key, when this reasoner was built to.
    async fn move_first(&self, payload: &Value) {
        let Some(mover) = &self.mover else {
            return;
        };
        let record = &payload["records"][0];
        let record_id = record["record_id"].as_str().expect("a prompted record id");
        let space = mover.row().id.as_str().to_owned();
        let current = value_of!(&ok(mover.get_record(&record_get(&space, record_id)).await));
        let revision = current["record"]["revision"]
            .as_u64()
            .expect("the current revision");
        let key = format!("mvp-move-{}", self.moves.fetch_add(1, Ordering::SeqCst));
        ok(mover
            .update_record(&record_update(
                &space,
                record_id,
                revision,
                "moved during reasoning",
                &key,
            ))
            .await);
    }
}

#[async_trait::async_trait]
impl Reasoner for WorkflowReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        use mindcore_runtime::CognitiveTaskKind;
        let payload = payload(&request);
        match request.task_kind {
            CognitiveTaskKind::Rerank => {
                self.rerank_calls.fetch_add(1, Ordering::SeqCst);
                let ids: Vec<Value> = payload["records"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|record| record["record_id"].clone())
                    .collect();
                self.move_first(&payload).await;
                Ok(json!({ "record_ids": ids }))
            }
            CognitiveTaskKind::Absorb => {
                self.absorb_calls.fetch_add(1, Ordering::SeqCst);
                let record_id = payload["records"][0]["record_id"]
                    .as_str()
                    .expect("the absorb page carries the evidence record")
                    .to_owned();
                self.move_first(&payload).await;
                Ok(json!({ "action": "promote", "evidence_ids": [record_id] }))
            }
            CognitiveTaskKind::Deliberate => {
                self.deliberate_calls.fetch_add(1, Ordering::SeqCst);
                Ok(json!({
                    "recommendation": { "kind": "promote", "target_kind": "belief" },
                    "rationale": "the supplied evidence carries the gate state",
                    "evidence_ids": ["ev_gate"],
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
                            "description": "every dusk patrol reported the gate closed"
                        }
                    }
                }))
            }
            other => Err(SpiError::ReasonerFailed(format!(
                "no workflow answer for {other:?}"
            ))),
        }
    }
}

fn workflow_providers(reasoner: Arc<WorkflowReasoner>, embedder: bool) -> MindProviders {
    MindProviders {
        embedder: embedder.then(|| Arc::new(FixedEmbedder::new()) as Arc<dyn Embedder>),
        reasoner: Some(reasoner),
        policy_hook: Some(Arc::new(AutoPolicy)),
        lens: Some(Arc::new(WorkflowLens)),
        ..MindProviders::default()
    }
}

fn knowledge_row(entry_id: &str) -> KnowledgeEntry {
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

/// One capture whose content and anchor live for the awaited call.
async fn capture_value(handle: &Mind, subject: &str, key: &str, text: &str) -> Value {
    let content = json!({ "text": text });
    let extensions = anchor(key, text);
    value_of!(&ok(handle
        .capture(&Capture {
            subject,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: key,
            extensions: Some(&extensions),
        })
        .await))
}

/// One capture through `absorb`, with the same request body.
async fn absorb(
    handle: &Mind,
    subject: &str,
    key: &str,
    text: &str,
) -> SpokeResult<Vec<mindcore_runtime::AbsorbCandidateOutcome>> {
    let content = json!({ "text": text });
    let extensions = anchor(key, text);
    handle
        .absorb(&Capture {
            subject,
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: key,
            extensions: Some(&extensions),
        })
        .await
}

fn anchor(key: &str, text: &str) -> Value {
    json!({
        "mindcore": {
            "source_id": format!("docs/{key}"),
            "quote_span": { "start": 0, "end": text.len() },
        }
    })
}

fn subjects_ensure(space: &str, subject: &str) -> MemorySubjectsEnsureRequest {
    serde_json::from_value(json!({ "space_id": space, "subject_id": subject }))
        .expect("an ensure request")
}

fn subjects_get(space: &str, subject: &str) -> MemorySubjectsGetRequest {
    serde_json::from_value(json!({ "space_id": space, "subject_id": subject }))
        .expect("a subject read request")
}

fn subjects_fence(
    space: &str,
    subject: &str,
    action: &str,
    revision: u64,
    key: &str,
) -> MemorySubjectsFenceRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "subject_id": subject,
        "action": action,
        "target": { "type": "subject" },
        "expected_revision": revision,
        "idempotency_key": key,
    }))
    .expect("a fence request")
}

fn candidates_list(space: &str, subject: &str) -> MemoryCandidatesListRequest {
    serde_json::from_value(json!({ "space_id": space, "subject_id": subject }))
        .expect("a candidate list request")
}

fn candidates_pending(space: &str, subject: &str) -> MemoryCandidatesListRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "subject_id": subject,
        "status": "pending",
    }))
    .expect("a pending candidate list request")
}

fn candidates_get(space: &str, candidate: &str) -> MemoryCandidatesGetRequest {
    serde_json::from_value(json!({ "space_id": space, "candidate_id": candidate }))
        .expect("a candidate read request")
}

fn candidates_dismiss(
    space: &str,
    candidate: &str,
    revision: u64,
    key: &str,
) -> MemoryCandidatesDismissRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "candidate_id": candidate,
        "expected_revision": revision,
        "idempotency_key": key,
    }))
    .expect("a dismissal request")
}

fn record_create(space: &str, subject: &str, key: &str, text: &str) -> MemoryRecordsCreateRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "subject_id": subject,
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }))
    .expect("a record creation request")
}

fn record_get(space: &str, record: &str) -> MemoryRecordsGetRequest {
    serde_json::from_value(json!({ "space_id": space, "record_id": record }))
        .expect("a record read request")
}

fn records_list(space: &str, subject: &str, tombstones: bool) -> MemoryRecordsListRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "subject_id": subject,
        "selection": { "mode": "subject_all" },
        "include_tombstoned": tombstones,
    }))
    .expect("a record list request")
}

fn record_update(
    space: &str,
    record: &str,
    revision: u64,
    text: &str,
    key: &str,
) -> MemoryRecordsUpdateRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "record_id": record,
        "content": { "text": text },
        "expected_revision": revision,
        "idempotency_key": key,
    }))
    .expect("a record update request")
}

fn record_promote(
    space: &str,
    record: &str,
    revision: u64,
    context: &str,
    key: &str,
) -> MemoryRecordsPromoteRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "record_id": record,
        "expected_revision": revision,
        "target_scope": { "visibility": "context", "context_id": context },
        "idempotency_key": key,
    }))
    .expect("a record promotion request")
}

fn record_delete(
    space: &str,
    record: &str,
    revision: u64,
    key: &str,
) -> MemoryRecordsDeleteRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "record_id": record,
        "expected_revision": revision,
        "idempotency_key": key,
    }))
    .expect("a record deletion request")
}

fn grant_request(space: &str, grantee: &str, key: &str) -> MemoryGrantsGrantRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "principal_id": grantee,
        "capabilities": ["capture", "review", "records_write", "recall"],
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": key,
    }))
    .expect("a grant request")
}

fn grants_list(space: &str) -> MemoryGrantsListRequest {
    serde_json::from_value(json!({ "space_id": space })).expect("a grant list request")
}

fn grant_revoke(space: &str, grant: &str, revision: u64, key: &str) -> MemoryGrantsRevokeRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "grant_id": grant,
        "expected_revision": revision,
        "idempotency_key": key,
    }))
    .expect("a grant revocation request")
}

fn freeze(space: &str, revision: u64, key: &str) -> MemorySpacesFreezeRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "expected_revision": revision,
        "idempotency_key": key,
    }))
    .expect("a freeze request")
}

fn unfreeze(space: &str, revision: u64, key: &str) -> MemorySpacesUnfreezeRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "expected_revision": revision,
        "idempotency_key": key,
    }))
    .expect("an unfreeze request")
}

fn adopt_request(space: &str) -> KnowledgeAdoptRequest {
    serde_json::from_value(json!({
        "source_scope_id": SHARED_SCOPE,
        "source_entry_id": SHARED_ENTRY,
        "source_revision": 1,
        "destination_scope_id": space,
        "idempotency_key": format!("{SHARED_ENTRY}-1"),
    }))
    .expect("an adoption request")
}

fn packed_ids(pack: &ContextPack) -> Vec<String> {
    pack.records
        .iter()
        .map(|record| match record {
            RetainedRecord::LiveRecord(live) => live.record_id.as_str().to_owned(),
            RetainedRecord::TombstonedRecord(row) => row.record_id.as_str().to_owned(),
        })
        .collect()
}

fn page_limit() -> NonZeroU32 {
    NonZeroU32::new(200).expect("a positive page limit")
}

fn token_budget() -> NonZeroUsize {
    NonZeroUsize::new(4096).expect("a non-zero budget")
}

#[tokio::test]
async fn the_whole_consumer_mvp_survives_a_reopen() {
    let extractor_calls = Arc::new(AtomicUsize::new(0));
    let extractor_count = Arc::clone(&extractor_calls);
    let (extractor, _) = mock(move |request| {
        extractor_count.fetch_add(1, Ordering::SeqCst);
        Ok(json!({ "claims": [whole_chunk_claim(request)] }))
    });
    let first_pass = Arc::new(AtomicUsize::new(0));
    let first_pass_count = Arc::clone(&first_pass);
    let (reviewer, reviewer_calls) = mock(move |request| {
        // The fourth review never lands: the run stops partial with Gamma unreviewed.
        if first_pass_count.fetch_add(1, Ordering::SeqCst) == 3 {
            return Err(SpiError::ReasonerFailed(
                "the reviewer is temporarily unavailable".to_owned(),
            ));
        }
        Ok(decisions(request))
    });
    let ingest = bindings(
        Arc::clone(&extractor),
        Arc::clone(&reviewer),
        Arc::new(AutoPolicy),
    );

    let host = host().await;
    let import = sources();
    let mind = host.mind.clone();
    let owner = CallerId::new(OWNER);

    // Row 1 — registry and public handle: create/list/get under the caller's live grants, and an
    // unadmitted caller can neither list nor open this Mind.
    let listed = ok(minds::list(&host.store, &owner).await);
    assert_eq!(listed.len(), 1, "the owner lists the created Mind");
    assert_eq!(listed[0].id.as_str(), mind);
    let row = ok(minds::get(&host.store, &owner, &host.mind_id()).await);
    assert_eq!(row.id.as_str(), mind);
    assert!(!row.carrier_entry_id.is_empty());
    let stranger = CallerId::new(MIRA);
    assert!(
        ok(minds::list(&host.store, &stranger).await).is_empty(),
        "an unadmitted caller lists no Mind"
    );
    assert_eq!(
        refused(minds::get(&host.store, &stranger, &host.mind_id()).await),
        SpokeRejectCode::NotFound,
        "an unadmitted caller cannot read this Mind"
    );
    assert_eq!(
        refused(Mind::open(&host.store, &stranger, &host.mind_id()).await),
        SpokeRejectCode::NotFound,
        "an unadmitted caller cannot open this Mind"
    );

    // Phase 1 — subject, sources, an interrupted production run and its report.
    let handle = host.handle(Some(ingest), MindProviders::default()).await;
    ok(handle
        .ensure_subject(&subjects_ensure(&mind, SUBJECT))
        .await);
    let imported = ok(handle.import_documents(&import).await);
    assert_eq!(imported.receipt.state, BatchState::Committed);
    assert_eq!(imported.documents.len(), import.documents.len());
    for (admitted, source) in imported.documents.iter().zip(&import.documents) {
        assert_eq!(admitted.entry_id, source.entry_id);
        assert_eq!(admitted.version, 1);
        assert_eq!(
            admitted.digest,
            blake3::hash(source.bytes.as_bytes()).to_hex().to_string(),
            "the document digest is BLAKE3 over the imported bytes"
        );
        assert_eq!(
            ok(handle
                .read_document(&source.entry_id, admitted.version)
                .await)
            .bytes,
            source.bytes
        );
    }
    let interrupted = ok(handle
        .start_ingest(&start("run-mvp", imported.clone()))
        .await);
    assert_eq!(interrupted.state, "partial", "{interrupted:?}");
    assert_eq!(
        extractor_calls.load(Ordering::SeqCst),
        4,
        "every chunk was extracted once"
    );
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 4);
    let first_report = interrupted.report.as_ref().expect("a partial run reports");
    assert!(first_report
        .proposals
        .iter()
        .any(|proposal| proposal.outcome == ProposalOutcome::Failed));
    drop(handle);

    // Phase 2 — the whole composition is rebuilt, so every later answer is read cold.
    let host = reopen(host).await;

    let (resume_reviewer, resume_reviewer_calls) = mock(|request| Ok(decisions(request)));
    let resumed_ingest = bindings(
        Arc::clone(&extractor),
        Arc::clone(&resume_reviewer),
        Arc::new(AutoPolicy),
    );
    let workflow = Arc::new(WorkflowReasoner::new(None));
    let (rerank_calls, absorb_calls, deliberate_calls) = workflow.counts();
    let handle = host
        .handle(
            Some(resumed_ingest),
            workflow_providers(Arc::clone(&workflow), true),
        )
        .await;

    // Row 1 after reopen — the same registry reads answer from the rebuilt composition.
    let listed = ok(minds::list(&host.store, &owner).await);
    assert_eq!(listed.len(), 1, "the reopened owner still lists the Mind");
    assert_eq!(listed[0].id.as_str(), mind);
    let row = ok(minds::get(&host.store, &owner, &host.mind_id()).await);
    assert_eq!(row.id.as_str(), mind);
    assert_eq!(
        refused(Mind::open(&host.store, &stranger, &host.mind_id()).await),
        SpokeRejectCode::NotFound,
        "the reopened store still refuses an unadmitted open"
    );

    // Rows 2, 3 and 4 — the pinned source map and chunk spans survive reopen; the persisted
    // report is unchanged until the resume; resume calls only the interrupted chunk.
    let after_reopen = ok(handle.ingest_status("run-mvp").await);
    assert_eq!(after_reopen, interrupted);
    let replay = ok(handle.import_documents(&import).await);
    assert_eq!(replay.request_id, imported.request_id);
    assert_eq!(replay.documents, imported.documents);
    let mut reopened_bytes: BTreeMap<String, String> = BTreeMap::new();
    for (admitted, document) in replay.documents.iter().zip(&import.documents) {
        let bytes = ok(handle.read_document(&document.entry_id, 1).await).bytes;
        assert_eq!(bytes, document.bytes);
        assert_eq!(
            admitted.digest,
            blake3::hash(bytes.as_bytes()).to_hex().to_string(),
            "the reopened document digest is BLAKE3 over its exact bytes"
        );
        reopened_bytes.insert(document.entry_id.clone(), bytes);
    }
    let resumed = ok(handle.resume_ingest("run-mvp").await);
    assert_eq!(resumed.state, "completed", "{resumed:?}");
    for admitted in &imported.documents {
        assert_eq!(
            refused(
                handle
                    .read_document(&admitted.entry_id, admitted.version + 1)
                    .await
            ),
            SpokeRejectCode::NotFound,
            "the successful resume publishes no later document version"
        );
        assert_eq!(
            ok(handle
                .read_document(&admitted.entry_id, admitted.version)
                .await)
            .bytes,
            reopened_bytes[&admitted.entry_id],
            "resume keeps the receipt-pinned version byte-identical"
        );
    }
    assert_eq!(
        extractor_calls.load(Ordering::SeqCst),
        4,
        "a completed extractor checkpoint is never called again"
    );
    assert_eq!(
        resume_reviewer_calls.load(Ordering::SeqCst),
        1,
        "only the interrupted chunk is reviewed again"
    );
    let report = resumed.report.as_ref().expect("the completed report");
    assert_eq!(
        report.methodology.methodology_version,
        methodology::METHODOLOGY_VERSION
    );
    assert_eq!(
        report.methodology.prompt_version,
        methodology::PROMPT_VERSION
    );
    assert_ne!(
        report.extractor.implementation, report.reviewer.implementation,
        "the two roles are independently bound"
    );
    assert_eq!(report.extractor.implementation, EXTRACTOR_IMPL);
    assert_eq!(report.reviewer.implementation, REVIEWER_IMPL);

    // Complete report accounting: every chunk and proposal has an outcome, committed proposals
    // name their record and both digests, and rejected work names no record.
    assert_eq!(report.sources, after_reopen.manifest.sources);
    assert_eq!(report.chunks.len(), 4);
    assert_eq!(report.proposals.len(), 4);
    let terminal = ["committed", "rejected", "failed", "pending"];
    assert!(report
        .chunks
        .iter()
        .all(|chunk| terminal.contains(&chunk.state.as_str())));
    assert!(report
        .chunks
        .iter()
        .all(|chunk| chunk.byte_end > chunk.byte_start));
    let mut per_document: BTreeMap<&str, Vec<&mindcore_runtime::ingest::IngestChunkReport>> =
        BTreeMap::new();
    for chunk in &report.chunks {
        per_document
            .entry(chunk.document_id.as_str())
            .or_default()
            .push(chunk);
    }
    for (document_id, chunks) in &per_document {
        let bytes = reopened_bytes.get(*document_id).expect("a reported source");
        let mut rebuilt = String::new();
        let mut cursor = 0u64;
        for chunk in chunks {
            assert_eq!(chunk.byte_start, cursor, "chunk spans are contiguous");
            assert_eq!(
                chunk.digest,
                blake3::hash(&bytes.as_bytes()[chunk.byte_start as usize..chunk.byte_end as usize])
                    .to_hex()
                    .to_string(),
                "the chunk digest is BLAKE3 over its exact span"
            );
            rebuilt.push_str(&bytes[chunk.byte_start as usize..chunk.byte_end as usize]);
            cursor = chunk.byte_end;
        }
        assert_eq!(cursor, bytes.len() as u64, "the spans cover the source");
        assert_eq!(
            &rebuilt, bytes,
            "the ordered spans rebuild the exact source"
        );
    }
    let committed: Vec<_> = report
        .proposals
        .iter()
        .filter(|proposal| proposal.outcome == ProposalOutcome::Committed)
        .collect();
    let rejected: Vec<_> = report
        .proposals
        .iter()
        .filter(|proposal| proposal.outcome == ProposalOutcome::Rejected)
        .collect();
    assert_eq!(committed.len(), 3, "Alpha, the revised Delta and Gamma");
    assert_eq!(rejected.len(), 1, "Beta's unsupported claim");
    assert_eq!(committed.len() + rejected.len(), report.proposals.len());
    assert!(report
        .proposals
        .iter()
        .all(|proposal| proposal.extractor_digest.len() == 64
            && !proposal.anchor.document_id.is_empty()));
    for proposal in &committed {
        assert_eq!(proposal.record_ids.len(), 1);
        assert!(proposal
            .reviewer_digest
            .as_deref()
            .is_some_and(|digest| digest.len() == 64));
    }
    assert!(rejected
        .iter()
        .all(|proposal| proposal.record_ids.is_empty() && proposal.reason.is_some()));
    let revised = report
        .proposals
        .iter()
        .find(|proposal| proposal.action == Some(ReviewAction::Revise))
        .expect("the same-chunk revision is reported");
    assert_eq!(revised.outcome, ProposalOutcome::Committed);
    assert_eq!(revised.text, DELTA_REVISION);
    let mut record_ids: Vec<String> = committed
        .iter()
        .flat_map(|proposal| proposal.record_ids.iter().cloned())
        .collect();
    record_ids.sort();
    record_ids.dedup();
    assert_eq!(record_ids.len(), 3, "no duplicate Memory was produced");

    // The completed run resumes to the same journal without a new call or record.
    let settled = ok(handle.resume_ingest("run-mvp").await);
    assert_eq!(settled, resumed);
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 4);
    assert_eq!(resume_reviewer_calls.load(Ordering::SeqCst), 1);
    for admitted in &imported.documents {
        assert_eq!(
            refused(
                handle
                    .read_document(&admitted.entry_id, admitted.version + 1)
                    .await
            ),
            SpokeRejectCode::NotFound,
            "the completed replay publishes no later document version"
        );
    }

    // Row 5 — candidate get/list and dismissal preserve revision and replay.
    let lamp = "the lamp was lit at dusk";
    let captured = capture_value(&handle, SUBJECT, "cap-mvp-lamp", lamp).await;
    assert_eq!(captured["status"], "committed");
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("a captured candidate")
        .to_owned();
    let pending = value_of!(&ok(handle
        .list_candidates(&candidates_pending(&mind, SUBJECT))
        .await));
    assert_eq!(pending["candidates"].as_array().expect("a page").len(), 1);
    let read = value_of!(&ok(handle
        .get_candidate(&candidates_get(&mind, &candidate_id))
        .await));
    assert_eq!(read["candidate"]["status"], "pending");
    assert_eq!(read["candidate"]["revision"], 1);
    let dismissed = value_of!(&ok(handle
        .dismiss_candidate(&candidates_dismiss(&mind, &candidate_id, 1, "mvp-dismiss"))
        .await));
    assert_eq!(dismissed["result"]["outcome"], "dismissed");
    let replayed = value_of!(&ok(handle
        .dismiss_candidate(&candidates_dismiss(&mind, &candidate_id, 1, "mvp-dismiss"))
        .await));
    assert_eq!(
        replayed["receipt_id"], dismissed["receipt_id"],
        "the same key replays the dismissal"
    );
    assert_eq!(
        refused(
            handle
                .dismiss_candidate(&candidates_dismiss(
                    &mind,
                    &candidate_id,
                    1,
                    "mvp-dismiss-2"
                ))
                .await
        ),
        SpokeRejectCode::CandidateConsumed
    );
    let consumed = value_of!(&ok(handle
        .get_candidate(&candidates_get(&mind, &candidate_id))
        .await));
    assert_eq!(consumed["candidate"]["status"], "consumed");
    assert_eq!(consumed["candidate"]["revision"], 2);
    let all = value_of!(&ok(handle
        .list_candidates(&candidates_list(&mind, SUBJECT))
        .await));
    assert_eq!(
        all["candidates"].as_array().expect("a page")[0]["status"],
        "consumed",
        "the default list keeps the consumed candidate"
    );

    // Row 6 — subject ensure/get/fence/unfence, and the fence refuses the next write.
    ok(handle
        .ensure_subject(&subjects_ensure(&mind, LIFE_SUBJECT))
        .await);
    let subject = value_of!(&ok(handle
        .get_subject(&subjects_get(&mind, LIFE_SUBJECT))
        .await));
    assert_eq!(subject["subject"]["status"], "active");
    let fenced = value_of!(&ok(handle
        .fence_subject(&subjects_fence(
            &mind,
            LIFE_SUBJECT,
            "fence",
            1,
            "mvp-fence"
        ))
        .await));
    assert_eq!(fenced["result"]["status"], "fenced");
    let fenced_text = "a write under a fenced subject";
    assert_eq!(
        refused(
            handle
                .capture(&Capture {
                    subject: LIFE_SUBJECT,
                    context: None,
                    content: &json!({ "text": fenced_text }),
                    occurred_at: None,
                    kind_hint: None,
                    idempotency_key: "cap-mvp-fenced",
                    extensions: Some(&anchor("fenced", fenced_text)),
                })
                .await
        ),
        SpokeRejectCode::SubjectFenced
    );
    let unfenced = value_of!(&ok(handle
        .fence_subject(&subjects_fence(
            &mind,
            LIFE_SUBJECT,
            "unfence",
            2,
            "mvp-unfence",
        ))
        .await));
    assert_eq!(unfenced["result"]["status"], "active");

    // Row 7 — record create/get/list/update/promote/delete with revision CAS and tombstone.
    let record = value_of!(&ok(handle
        .create_record(&record_create(
            &mind,
            LIFE_SUBJECT,
            "rec-mvp-life",
            "the gate is open",
        ))
        .await));
    assert_eq!(record["result"]["revision"], 1);
    let record_id = record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_owned();
    let got = value_of!(&ok(handle.get_record(&record_get(&mind, &record_id)).await));
    assert_eq!(got["record"]["content"]["text"], "the gate is open");
    let listed = value_of!(&ok(handle
        .list_records(&records_list(&mind, LIFE_SUBJECT, false))
        .await));
    assert_eq!(listed["records"].as_array().expect("a page").len(), 1);
    let updated = value_of!(&ok(handle
        .update_record(&record_update(
            &mind,
            &record_id,
            1,
            "the gate is open until dusk",
            "mvp-record-update",
        ))
        .await));
    assert_eq!(updated["result"]["revision"], 2);
    assert_eq!(
        refused(
            handle
                .update_record(&record_update(
                    &mind,
                    &record_id,
                    1,
                    "a stale correction",
                    "mvp-record-update-stale",
                ))
                .await
        ),
        SpokeRejectCode::RevisionConflict
    );
    let promoted = value_of!(&ok(handle
        .promote_record(&record_promote(
            &mind,
            &record_id,
            2,
            "ctx_mvp",
            "mvp-record-promote",
        ))
        .await));
    assert_eq!(promoted["result"]["revision"], 3);
    let deleted = value_of!(&ok(handle
        .delete_record(&record_delete(&mind, &record_id, 3, "mvp-record-delete"))
        .await));
    assert_eq!(deleted["result"]["tombstoned"], true);
    let tombstone = value_of!(&ok(handle.get_record(&record_get(&mind, &record_id)).await));
    assert_eq!(tombstone["record"]["revision"], 4);
    assert!(tombstone["record"]["tombstone"].is_object());
    assert_eq!(
        value_of!(&ok(handle
            .list_records(&records_list(&mind, LIFE_SUBJECT, false))
            .await))["records"]
            .as_array()
            .expect("a page")
            .len(),
        0,
        "a tombstone is not a live selection"
    );
    assert_eq!(
        value_of!(&ok(handle
            .list_records(&records_list(&mind, LIFE_SUBJECT, true))
            .await))["records"]
            .as_array()
            .expect("a page")
            .len(),
        1,
        "the administrative selection keeps the tombstone"
    );

    // Row 8 — grants: issue/list, a live grant admits the grantee, and the same open handle is
    // refused by the next operation after the revocation.
    let issued = value_of!(&ok(handle
        .issue_grant(&grant_request(&mind, MIRA, "mvp-grant"))
        .await));
    let grant_id = issued["result"]["grant_id"]
        .as_str()
        .expect("a grant id")
        .to_owned();
    let grants = value_of!(&ok(handle.list_grants(&grants_list(&mind)).await));
    assert!(grants["grants"]
        .as_array()
        .expect("a grant page")
        .iter()
        .any(|grant| grant["grant_id"] == grant_id.as_str()));
    let mira = ok(Mind::open(&host.store, &CallerId::new(MIRA), &host.mind_id()).await);
    assert_eq!(
        value_of!(&ok(mira
            .get_subject(&subjects_get(&mind, LIFE_SUBJECT))
            .await))["subject"]["subject_id"],
        LIFE_SUBJECT
    );
    value_of!(&ok(mira
        .list_records(&records_list(&mind, LIFE_SUBJECT, false))
        .await));
    let revoked = value_of!(&ok(handle
        .revoke_grant(&grant_revoke(&mind, &grant_id, 1, "mvp-revoke"))
        .await));
    assert_eq!(revoked["result"]["revoked"], true);
    assert_eq!(
        refused(mira.get_subject(&subjects_get(&mind, LIFE_SUBJECT)).await),
        SpokeRejectCode::NotAuthorized,
        "the revocation reaches the already-open grantee handle"
    );
    assert_eq!(
        refused(
            mira.list_records(&records_list(&mind, LIFE_SUBJECT, false))
                .await
        ),
        SpokeRejectCode::NotAuthorized
    );

    // Row 9 — freeze refuses the next mutation, reads keep answering, unfreeze resumes.
    let frozen = value_of!(&ok(handle.freeze(&freeze(&mind, 1, "mvp-freeze")).await));
    assert_eq!(frozen["result"]["status"], "frozen");
    assert_eq!(
        refused(
            handle
                .create_record(&record_create(&mind, LIFE_SUBJECT, "rec-mvp-frozen", "no",))
                .await
        ),
        SpokeRejectCode::SpaceFrozen
    );
    value_of!(&ok(handle
        .get_subject(&subjects_get(&mind, LIFE_SUBJECT))
        .await));
    let unfrozen = value_of!(&ok(handle
        .unfreeze(&unfreeze(&mind, 2, "mvp-unfreeze"))
        .await));
    assert_eq!(unfrozen["result"]["status"], "active");
    value_of!(&ok(handle
        .create_record(&record_create(
            &mind,
            LIFE_SUBJECT,
            "rec-mvp-thawed",
            "after the thaw",
        ))
        .await));

    // Row 10 — adoption, document write/read, admitted search, knowledge get/put/list, then
    // 513+ entries paged exactly once with cursor refusals.
    let adopted = value_of!(&ok(handle.adopt(&adopt_request(&mind)).await));
    assert_eq!(adopted["outcome"], "adopted");
    assert_eq!(
        adopted["entry"]["adoption_anchor"]["source_scope_id"],
        SHARED_SCOPE
    );
    // A repeated key replays the adoption answer its receipt recorded.
    let adopted_again = value_of!(&ok(handle.adopt(&adopt_request(&mind)).await));
    assert_eq!(adopted_again["outcome"], "adopted");
    assert_eq!(
        adopted_again["entry"]["revision"], adopted["entry"]["revision"],
        "the replay names the copy the first call wrote"
    );
    let document = SourceDocument {
        entry_id: DOCUMENT.to_owned(),
        bytes: PROSE.to_owned(),
    };
    let written = value_of!(&ok(handle.write_document(&document, None, "mvp-doc").await));
    assert_eq!(written["entry_id"], DOCUMENT);
    assert_eq!(
        ok(handle.read_document(DOCUMENT, 1).await).bytes,
        PROSE,
        "the document's exact bytes come back"
    );
    assert!(
        ok(handle.search("birch", 10).await)
            .iter()
            .any(|hit| hit.handle.document.entry_id == DOCUMENT),
        "the written document is searchable"
    );
    let fact = ok(handle
        .knowledge_put(knowledge_row("ke_fact"), None, "kp-consumer-fact")
        .await);
    assert_eq!(fact.entry.revision, Some(1));
    let got = ok(handle.knowledge_get("ke_fact", None).await);
    assert_eq!(got.canonical_name.as_str(), "row ke_fact");
    let small = ok(handle.knowledge_list().await);
    assert_eq!(small.len(), 3, "the carrier, the adopted copy and the fact");
    let updated_fact = ok(handle
        .knowledge_put(
            {
                let mut row =
                    serde_json::to_value(knowledge_row("ke_fact")).expect("the row prints");
                row["body"] = json!({ "summary": "v2" });
                serde_json::from_value(row).expect("a changed row")
            },
            Some(1),
            "kp-consumer-update",
        )
        .await);
    assert_eq!(updated_fact.entry.revision, Some(2));
    assert_eq!(
        refused(
            handle
                .knowledge_put(knowledge_row("ke_fact"), Some(1), "kp-consumer-stale")
                .await
        ),
        SpokeRejectCode::StoredRevisionStale
    );
    // Row 11 — recall_context with injected providers, the missing-provider degrade, absorb
    // settle/pending/replay, and both workflows' release revalidation.
    let selection = json!({ "mode": "subject_all" });
    let pack = ok(handle
        .recall_context(
            &Recall {
                subject: SUBJECT,
                selection: &selection,
                max_items: 10,
                max_bytes: None,
                query: Some("gate"),
                cursor: None,
            },
            token_budget(),
        )
        .await);
    assert!(pack.tokens_used > 0, "the pack reports its tokens");
    let mut packed = packed_ids(&pack);
    packed.sort();
    assert_eq!(
        packed, record_ids,
        "the pack serves this Mind's produced records"
    );
    assert!(
        !pack
            .knowledge
            .iter()
            .any(|entry| entry.entry_id == handle.carrier_entry_id()),
        "the pack excludes the handle's registered carrier"
    );
    assert_eq!(
        rerank_calls.load(Ordering::SeqCst),
        0,
        "a queried recall_context runs no implicit reasoner rerank call"
    );
    let bare = ok(Mind::open(&host.store, &owner, &host.mind_id()).await);
    let lexical = ok(bare
        .recall_context(
            &Recall {
                subject: SUBJECT,
                selection: &selection,
                max_items: 10,
                max_bytes: None,
                query: Some("gate"),
                cursor: None,
            },
            token_budget(),
        )
        .await);
    let mut lexical_ids = packed_ids(&lexical);
    lexical_ids.sort();
    assert_eq!(
        lexical_ids, packed,
        "without providers the existing lexical path ranks the same page"
    );

    // Absorb with the injected reasoner settles its candidate and replays the recorded outcome.
    let evidence = value_of!(&ok(handle
        .create_record(&record_create(
            &mind,
            LIFE_SUBJECT,
            "rec-mvp-absorb",
            "the north gate is shut",
        ))
        .await));
    assert_eq!(evidence["status"], "committed");
    let settled_outcomes = ok(absorb(
        &handle,
        LIFE_SUBJECT,
        "cap-mvp-absorb",
        "the gate is shut at dusk",
    )
    .await);
    let settled_record_ids = match &settled_outcomes[0] {
        mindcore_runtime::AbsorbCandidateOutcome::Settled { record_ids, .. } => {
            assert!(!record_ids.is_empty());
            record_ids.clone()
        }
        other => panic!("the injected reasoner settles the candidate: {other:?}"),
    };
    assert_eq!(absorb_calls.load(Ordering::SeqCst), 1);
    // A fresh handle with the counting reasoner configured: a replay that called it would show.
    let replay_handle = ok(Mind::open(&host.store, &owner, &host.mind_id()).await)
        .with_providers(workflow_providers(Arc::clone(&workflow), true));
    let replay = ok(absorb(
        &replay_handle,
        LIFE_SUBJECT,
        "cap-mvp-absorb",
        "the gate is shut at dusk",
    )
    .await);
    assert_eq!(
        replay[0],
        mindcore_runtime::AbsorbCandidateOutcome::Settled {
            candidate_id: match &settled_outcomes[0] {
                mindcore_runtime::AbsorbCandidateOutcome::Settled { candidate_id, .. } =>
                    candidate_id.clone(),
                _ => unreachable!(),
            },
            record_ids: settled_record_ids,
        },
        "a replay reports the recorded settlement, not a new one"
    );
    assert_eq!(
        absorb_calls.load(Ordering::SeqCst),
        1,
        "the replay calls no reasoner"
    );

    // Without a reasoner the candidate stays pending; the durable decision is replayed even
    // after the candidate was consumed through `review`.
    let pending_text = "the gate is locked at night";
    let pending_outcomes = ok(absorb(&bare, LIFE_SUBJECT, "cap-mvp-pending", pending_text).await);
    let pending_id = match &pending_outcomes[0] {
        mindcore_runtime::AbsorbCandidateOutcome::Pending { candidate_id } => candidate_id.clone(),
        other => panic!("a missing reasoner keeps the candidate pending: {other:?}"),
    };
    let review: MemoryCandidatesReviewDecision =
        serde_json::from_value(json!({ "action": "promote" })).expect("a promote decision");
    let reviewed = value_of!(&ok(handle
        .review(&pending_id, &review, "mvp-review-pending")
        .await));
    assert_eq!(reviewed["status"], "committed");
    let reviewed_record = reviewed["result"]["record_ids"][0]
        .as_str()
        .expect("the review settled a record")
        .to_owned();
    let recalled = value_of!(&ok(handle
        .recall(&Recall {
            subject: LIFE_SUBJECT,
            selection: &selection,
            max_items: 10,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await));
    assert!(
        recalled["records"]
            .as_array()
            .expect("a records page")
            .iter()
            .any(|record| record["record_id"] == reviewed_record.as_str()),
        "reviewed Memory is recalled through the same handle"
    );
    let pending_handle = ok(Mind::open(&host.store, &owner, &host.mind_id()).await);
    let pending_replay = ok(absorb(
        &pending_handle,
        LIFE_SUBJECT,
        "cap-mvp-pending",
        pending_text,
    )
    .await);
    assert_eq!(
        pending_replay,
        vec![mindcore_runtime::AbsorbCandidateOutcome::Pending {
            candidate_id: pending_id
        }],
        "a reopened handle replays the pending decision over the consumed candidate"
    );

    // Revalidation: a page moved during provider work is refused on release for both workflows.
    let moved_reasoner = Arc::new(WorkflowReasoner::new(Some(Arc::new(
        ok(Mind::open(&host.store, &owner, &host.mind_id()).await)
            .with_journal_publisher(journal_dir(host.journal.clone())),
    ))));
    let moving = host
        .handle(None, workflow_providers(Arc::clone(&moved_reasoner), true))
        .await;
    // A queried recall invokes no reasoner, so the would-be mover never runs and the read stays
    // consistent without any provider-work revalidation.
    let moves_before = moved_reasoner.moves.load(Ordering::SeqCst);
    ok(moving
        .recall_context(
            &Recall {
                subject: SUBJECT,
                selection: &selection,
                max_items: 10,
                max_bytes: None,
                query: Some("gate"),
                cursor: None,
            },
            token_budget(),
        )
        .await);
    assert_eq!(
        moved_reasoner.moves.load(Ordering::SeqCst),
        moves_before,
        "queried recall_context invokes no provider that could move the page"
    );
    let absorb_moved_text = "the gate is locked at dawn";
    assert_eq!(
        refused(absorb(&moving, SUBJECT, "cap-mvp-moved", absorb_moved_text).await),
        SpokeRejectCode::RevisionConflict,
        "absorb revalidates the cited page its provider saw"
    );

    // Deliberate over the injected reasoner and policy, then the derived judgment is readable.
    let target: CognitionTarget = serde_json::from_value(json!({
        "carrier": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": handle.carrier_entry_id(),
        },
        "target_id": "prop_north_gate",
        "kind": "proposition",
    }))
    .expect("a cognition target");
    let evidence = [Evidence {
        id: "ev_gate",
        text: "the north gate is closed at dusk",
    }];
    let outcome = match handle
        .deliberate(&mindcore_runtime::Deliberation {
            target: &target,
            evidence: &evidence,
            timeout: std::time::Duration::from_secs(5),
            idempotency_key: None,
        })
        .await
    {
        SpokeResult::Ok(outcome) => outcome,
        SpokeResult::Reject(reject) => panic!("deliberate refused: {reject:?}"),
    };
    assert!(
        matches!(outcome, DeliberateOutcome::Settled { .. }),
        "the injected reasoner and policy settle the verdict: {outcome:?}"
    );
    assert_eq!(deliberate_calls.load(Ordering::SeqCst), 1);
    let cognition = ok(handle.cognition_read().await).expect("one settled judgment");
    assert_eq!(cognition.records.len(), 1, "the carrier holds the verdict");
    assert!(
        !cognition.mind_state.is_null(),
        "the judgment derives the MindState"
    );

    for index in 0..ROWS {
        ok(handle
            .knowledge_put(
                knowledge_row(&format!("ke_{index:04}")),
                None,
                &format!("kp-seed-{index:04}"),
            )
            .await);
    }
    assert_eq!(
        refused(handle.knowledge_list().await),
        SpokeRejectCode::InternalError,
        "the bounded list keeps its 512-row refusal"
    );
    let mut cursor: Option<String> = None;
    let mut seen = Vec::new();
    for _ in 0..4 {
        let page = ok(handle
            .knowledge_list_page(page_limit(), cursor.as_deref())
            .await);
        seen.extend(page.entries.iter().map(|entry| entry.entry_id.clone()));
        match page.next_cursor {
            Some(next) => {
                assert!(!page.entries.is_empty(), "a continued page is never empty");
                assert_ne!(cursor.as_deref(), Some(next.as_str()));
                cursor = Some(next);
            }
            None => {
                cursor = None;
                break;
            }
        }
    }
    assert!(
        cursor.is_none(),
        "the final data page returns no next_cursor"
    );
    let mut expected: Vec<String> = (0..ROWS).map(|index| format!("ke_{index:04}")).collect();
    expected.push("ke_fact".to_owned());
    expected.push(SHARED_ENTRY.to_owned());
    expected.push(handle.carrier_entry_id().to_owned());
    expected.sort();
    assert_eq!(
        seen, expected,
        "every live row exactly once, in ascending order"
    );
    let first = ok(handle.knowledge_list_page(page_limit(), None).await);
    let stale = first.next_cursor.clone().expect("the read continues");
    ok(handle
        .knowledge_put(knowledge_row("ke_late"), None, "kp-late")
        .await);
    assert_eq!(
        refused(handle.knowledge_list_page(page_limit(), Some(&stale)).await),
        SpokeRejectCode::CursorInvalid,
        "a changed collection refuses the cursor instead of restarting"
    );

    // The pack streams the same collection the page walks: no `COLLECTION_OVER_CAPACITY`, and the
    // same read packs the same rows under the same budget.
    let pack = ok(handle
        .recall_context(
            &Recall {
                subject: SUBJECT,
                selection: &selection,
                max_items: 10,
                max_bytes: None,
                query: Some("gate"),
                cursor: None,
            },
            token_budget(),
        )
        .await);
    let knowledge: Vec<&str> = pack
        .knowledge
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    assert!(
        !knowledge.is_empty(),
        "the pack's Knowledge slot serves a collection past the list bound"
    );
    assert!(
        knowledge
            .iter()
            .all(|entry_id| expected.iter().any(|live| live == entry_id)),
        "the pack carries only live admitted rows: {knowledge:?}"
    );
    assert!(
        pack.tokens_used <= token_budget().get(),
        "the pack never exceeds its budget: {}",
        pack.tokens_used
    );
    assert!(
        expected.contains(&handle.carrier_entry_id().to_owned()),
        "the pack's collection is the handle's carrier collection"
    );
    let repeated = ok(handle
        .recall_context(
            &Recall {
                subject: SUBJECT,
                selection: &selection,
                max_items: 10,
                max_bytes: None,
                query: Some("gate"),
                cursor: None,
            },
            token_budget(),
        )
        .await);
    assert_eq!(
        repeated
            .knowledge
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>(),
        knowledge,
        "the same read packs the same Knowledge rows"
    );
    assert_eq!(repeated.tokens_used, pack.tokens_used);

    // Row 12 — the existing consumption surface beside the new capabilities.
    let regression_text = "the gate was oiled at noon";
    let regression = capture_value(&handle, SUBJECT, "cap-mvp-regression", regression_text).await;
    assert_eq!(regression["status"], "committed");
    let regression_candidate = regression["result"]["candidate_ids"][0]
        .as_str()
        .expect("a regression candidate")
        .to_owned();
    let reviewed = value_of!(&ok(handle
        .review(&regression_candidate, &review, "mvp-review-regression")
        .await));
    assert_eq!(reviewed["status"], "committed");
    let recalled = value_of!(&ok(handle
        .recall(&Recall {
            subject: SUBJECT,
            selection: &selection,
            max_items: 20,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await));
    let recalled_texts: Vec<&str> = recalled["records"]
        .as_array()
        .expect("a records page")
        .iter()
        .filter_map(|record| record["content"]["text"].as_str())
        .collect();
    assert!(recalled_texts.contains(&regression_text));
    assert_eq!(
        ok(handle.knowledge_get("ke_fact", None).await).revision,
        Some(2),
        "knowledge get still reads the updated fact"
    );

    drop(handle);
    host.store.close().await;
}
