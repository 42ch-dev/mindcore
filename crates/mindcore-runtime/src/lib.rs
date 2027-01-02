//! The Mind facade and the in-process entry points over a host's store and tenant authorities.
//!
//! [`minds`] holds the entry points `create`, `list` and `get` a host calls on its `MindStore`,
//! and [`mind`] holds the `Mind` handle a caller opens over one Mind. The crate also carries the
//! workflow seam, ingest, the journal, scoped knowledge reads and the frame tool assembly; all of
//! them stay transport-free and available with default features.
//!
//! The Connect serving surface lives behind the opt-in `serving` feature: it is the
//! workflow engine, the host's memory face and the per-Mind knowledge face assembled into what a
//! Connect responder is built from. A host that enables it supplies the transport and builds its
//! responder options from `MindcoreSurface`; the default crate links neither `spoke-connect` nor
//! `libp2p`.

#[cfg(feature = "spoke")]
mod adoption;
#[cfg(feature = "tokio-completion")]
mod completion;
#[cfg(feature = "spoke")]
mod frame;
#[cfg(feature = "spoke")]
pub mod frame_tool;
#[cfg(feature = "spoke")]
pub mod ingest;
#[cfg(feature = "spoke")]
pub mod journal;
#[cfg(feature = "knowledge")]
pub mod knowledge;
#[cfg(feature = "spoke")]
pub mod mind;
#[cfg(feature = "spoke")]
pub mod minds;
#[cfg(feature = "spoke")]
mod providers;
#[cfg(feature = "spoke")]
pub mod scoped_read;
#[cfg(feature = "spoke")]
pub mod spoke;

#[cfg(feature = "serving")]
mod history_dedup;
#[cfg(feature = "serving")]
mod serving;
#[cfg(feature = "serving")]
pub mod tools;

#[cfg(feature = "spoke")]
use std::path::{Path, PathBuf};
#[cfg(feature = "spoke")]
use std::sync::Arc;

#[cfg(feature = "spoke")]
use crate::spoke::{entry::split::SplitKnowledgePort, MindKnowledgePort, ScopedKnowledgeBoundary};
#[cfg(feature = "spoke")]
use mindcore_base::cognition::LastCommitted;
#[cfg(feature = "spoke")]
use mindcore_sqlite::RoutedKnowledgeStore;
#[cfg(feature = "spoke")]
use serde_json::Map;
#[cfg(feature = "spoke")]
use spoke_operations::CurrentViewPolicy;
#[cfg(feature = "spoke")]
use spoke_schemas::Scope;

#[cfg(feature = "spoke")]
pub use adoption::AdoptionRoute;
#[cfg(feature = "tokio-completion")]
pub use completion::TokioCompletion;
// The scope type an `AdoptionRoute` names its source with: a host building the route does not
// reach into the storage crate for it.
#[cfg(feature = "spoke")]
pub use journal::journal_dir;
#[cfg(feature = "deliberation")]
pub use mind::Deliberation;
#[cfg(feature = "spoke")]
pub use mind::{
    Capture, CognitionAppendOutcome, CognitionAppendRequest, KnowledgePutOutcome,
    KnowledgeRetireOutcome, MemoryWriteOutcome, MemoryWriteReceipt, MemoryWriteReceiptState, Mind,
    MindEscalation, Recall, ReindexVectorsReport, RetentionCompactionReport, WriteLintRequest,
};
#[cfg(feature = "spoke")]
pub use mindcore_base::boundary::CallerId;
#[cfg(feature = "spoke")]
pub use mindcore_base::ids::MindId;
#[cfg(feature = "spoke")]
pub use mindcore_base::knowledge::KnowledgeScope;
#[cfg(feature = "spoke")]
pub use mindcore_base::write_lint::{WriteLintReport, WriteLintViolation};
// The host-setup surface `Mind::open_authenticated` already takes: a host that links only this
// crate builds its tenant, store and repository cache without naming the crates underneath.
#[cfg(feature = "spoke")]
pub use crate::spoke::entry::activation;
#[cfg(feature = "spoke")]
pub use crate::spoke::entry::TenantRepos;
#[cfg(feature = "spoke")]
pub use crate::spoke::Cognition;
// The storage refusals and leaf rules the host applies itself: a refused open or close keeps the
// storage's own classification, and a path is judged by the same rules the tenant cache uses
// instead of being recognized by message text.
#[cfg(feature = "spoke")]
pub use crate::spoke::reject::{
    is_read_only_secondary, read_only_secondary_reject, store_error_to_reject, READ_ONLY_SECONDARY,
};
#[cfg(feature = "spoke")]
pub use mindcore_sqlite::vectors::identity_hash;
#[cfg(feature = "spoke")]
pub use mindcore_sqlite::{
    directory_leaf, is_tenant_token, regular_file_leaf, storage_leaf, AccessMode,
    KnowledgeEntryPage, KnowledgeHistoryChain, KnowledgeHistoryNode, KnowledgeRetiredEntry,
    KnowledgeRetiredPage, MindStore, OpenMode, RetentionStats, TenantAuthorities, TenantDb,
};
#[cfg(feature = "spoke")]
pub use mindcore_sqlite::{SchemaRefusal, SchemaRefusalKind, StoreError};
#[cfg(feature = "spoke")]
pub use scoped_read::{ScopedKnowledge, SessionNegotiation};
#[cfg(feature = "spoke")]
pub use spoke_schemas::Principal;
// The Memory lifecycle DTOs the facade methods take and answer with: a host that links only this
// crate names the existing SPOKE request and response types instead of a parallel schema.
#[cfg(feature = "spoke")]
pub use spoke_schemas::{
    MemoryCandidatesDismissRequest, MemoryCandidatesDismissResponse, MemoryCandidatesGetRequest,
    MemoryCandidatesGetResponse, MemoryCandidatesListRequest, MemoryCandidatesListResponse,
    MemoryCandidatesReviewRequest, MemoryCandidatesReviewResponse, MemoryCaptureRequest,
    MemoryCaptureResponse, MemoryGrantsGrantRequest, MemoryGrantsGrantResponse,
    MemoryGrantsListRequest, MemoryGrantsListResponse, MemoryGrantsRevokeRequest,
    MemoryGrantsRevokeResponse, MemoryRecallRequest, MemoryRecallResponse,
    MemoryRecordsCreateRequest, MemoryRecordsCreateResponse, MemoryRecordsDeleteRequest,
    MemoryRecordsDeleteResponse, MemoryRecordsGetRequest, MemoryRecordsGetResponse,
    MemoryRecordsListRequest, MemoryRecordsListResponse, MemoryRecordsPromoteRequest,
    MemoryRecordsPromoteResponse, MemoryRecordsUpdateRequest, MemoryRecordsUpdateResponse,
    MemorySpacesFreezeRequest, MemorySpacesFreezeResponse, MemorySpacesUnfreezeRequest,
    MemorySpacesUnfreezeResponse, MemorySubjectsEnsureRequest, MemorySubjectsEnsureResponse,
    MemorySubjectsFenceRequest, MemorySubjectsFenceResponse, MemorySubjectsGetRequest,
    MemorySubjectsGetResponse,
};
// The result and receipt vocabulary every facade call answers with: a host that links only this
// crate matches outcomes and refusal codes without naming `spoke-operations`, and reads a batch
// receipt's typed state instead of decoding its JSON.
#[cfg(feature = "spoke")]
pub use crate::spoke::entry::batch::{BatchReceipt, BatchState};
#[cfg(feature = "spoke")]
pub use crate::spoke::entry::receipt::{Outcome as ReceiptOutcome, Receipt};
// One document write's receipt lookup answer: the decider's state and whether this call wrote it.
#[cfg(feature = "spoke")]
pub use crate::spoke::ServedWriteReceipt;
// The adoption, document-write, search and pagination DTOs the knowledge entry points take and
// answer with, so a host that links only this crate names the existing types instead of reaching
// beneath them.
#[cfg(feature = "spoke")]
pub use spoke_schemas::{KnowledgeAdoptRequest, KnowledgeAdoptResponse, KnowledgeEntry};
// The collaborator seam `IngestProviders` binds: a host that links only this crate implements
// its extractor, reviewer and settlement policy without naming `mindcore-spi`.
#[cfg(feature = "spoke")]
pub use mindcore_spi::{
    DocumentRef, PolicyDecision, PolicyHook, Reasoner, SearchHit, SectionHandle, SettlementDraft,
    SpiError, StructuredReasonRequest,
};
// The System One `Judge` capability contract and closure bridge re-exported for hosts.
#[cfg(feature = "spoke")]
pub use mindcore_spi::{
    builtin_judge_absorb_modules, builtin_judge_consolidate_modules,
    builtin_judge_ingest_access_modules, builtin_judge_ingest_review_modules, check_redlines,
    choice_confidence, compose_absorb_judge_criteria, compose_consolidate_judge_criteria,
    compose_ingest_access_judge_criteria, compose_ingest_review_judge_criteria,
    evaluate_absorb_judge, evaluate_choice_gate, evaluate_consolidate_judge,
    evaluate_ingest_access_judge, evaluate_ingest_review_judge, evaluate_noul_band,
    evaluate_score_gate, is_score_bimodal, noul_confidence, score_confidence, score_tail_mass,
    validate_judge_extensions, validate_judge_response, AbsorbJudgeOutcome, ChoiceGate,
    ComposedJudgeCriteria, ConsolidateJudgeOutcome, IngestAccessJudgeOutcome,
    IngestReviewJudgeOutcome, Judge, JudgeAnswer, JudgeAsset, JudgeBand, JudgeBoxBounds,
    JudgeContractLayer, JudgeCriteriaModule, JudgeProvenance, JudgeQuestion, JudgeRequest,
    JudgeResponse, JudgeRule, JudgeThresholds, JudgeUsage, NoulCriteria, ScoreGate,
    SystemOneJsonJudge, ABSORB_L2_CROSS_SCOPE_REDLINE, ABSORB_L2_SECRET_REDLINE,
    ABSORB_Q_CONTRADICTS, ABSORB_Q_DUPLICATE, ABSORB_Q_LASTING_FACT, ABSORB_Q_MULTI_FACT,
    ABSORB_Q_NOISE, ABSORB_Q_PROMPT_INJECTION, ABSORB_Q_SUPERSEDES,
    CONSOLIDATE_L2_SPEC_ECHO_REDLINE, CONSOLIDATE_Q_CONTRADICTION, CONSOLIDATE_Q_DURABLE_PATTERN,
    CONSOLIDATE_Q_POLICY_REDLINE, CONSOLIDATE_Q_STALE_KNOWLEDGE,
    INGEST_ACCESS_L2_AMBIGUITY_REDLINE, INGEST_ACCESS_Q_COMPANION, INGEST_ACCESS_Q_KIND,
    INGEST_ACCESS_Q_PROMPT_INJECTION, INGEST_REVIEW_L2_UNGROUNDED_REDLINE,
    INGEST_REVIEW_Q_CONTRADICTS, INGEST_REVIEW_Q_NEEDS_REVISION, INGEST_REVIEW_Q_PROMPT_INJECTION,
    INGEST_REVIEW_Q_SUPPORTED, JUDGE_ABSORB_METHODOLOGY, JUDGE_CONSOLIDATE_METHODOLOGY,
    JUDGE_INGEST_ACCESS_METHODOLOGY, JUDGE_INGEST_REVIEW_METHODOLOGY, MAX_CHOICE_OPTIONS,
    MAX_SCORE_LEVELS,
};
// The workflow facade's return types and the provider traits a host builds its mocks with: a
// consumer that links only this crate reads a pack and an absorb outcome, and implements its
// embedder, reasoner and lens without naming `mindcore-spi` or the workflow binding.
#[cfg(feature = "spoke")]
pub use mindcore_spi::{
    builtin_absorb_modules, compose_absorb_prompt, AbsorbCandidateOutcome, AbsorbEscalation,
    AbsorbPendingItem, AbsorbPendingReport, AbsorbPendingRequest, AbsorbPromptComposer,
    BoundedAutoPolicy, CognitiveTaskKind, ComposedPrompt, ContextPack, DefaultPolicy, DomainLens,
    Embedder, EmbeddingIdentity, HumanReviewPolicy, LensOutput, PromptExtension, PromptLayer,
    PromptModule, ProposalDraft, Recommendation, MEMORY_PROMOTE_METHODOLOGY,
};
#[cfg(feature = "spoke")]
pub use mindcore_spi::{
    builtin_consolidate_modules, compose_consolidate_prompt, ConsolidateEscalation,
    ConsolidateItemOutcome, ConsolidateReport, ConsolidateRequest, ConsolidateTarget,
    CONSOLIDATE_METHODOLOGY,
};
#[cfg(feature = "deliberation")]
pub use mindcore_spi::{DeliberateOutcome, Evidence};
// The execution seams a host composes once: it names its own timer and worker, and no
// `mindcore-spi` dependency enters its graph for that.
#[cfg(feature = "spoke")]
pub use mindcore_spi::{
    Blocking, BlockingJoin, BlockingOutcome, Completion, DeadlineTimer, HostServices,
    MutatingWorkRegistry, Timer, WorkerRegistration,
};
// The external consumer's mock workflow binding uses only the existing SPI contract. These are
// visibility-only re-exports; no production entry point or behavior is added.
#[cfg(feature = "spoke")]
pub use mindcore_spi::{
    pack_knowledge, AbsorbSnapshot, CandidateLifecycle, CaptureOutcome, CapturedCandidate,
    CitedRecord, KnowledgePack, KnowledgePin, KnowledgeReadPlan, MindCapabilities, PageFact,
    PageVector, PageVectors, RecallSnapshot, RecordFill, SettledRecord, SettledRevision,
    SnapshotFact, SpiMindWorkflows, WorkflowBinding,
};
// The frame vocabulary a Track 2 consumer reads without naming `mindcore-spi` directly.
#[cfg(feature = "spoke")]
pub use mindcore_spi::frame::CompletenessFlags;
#[cfg(feature = "spoke")]
pub use mindcore_spi::frame_binding::FrameItem;
#[cfg(feature = "spoke")]
pub use mindcore_spi::{ChannelReadiness, MindFrame, RetrievalReadiness, VectorQuery};
#[cfg(feature = "deliberation")]
pub use mindcore_spi::{DeliberateRequest, DeliberateSnapshot};
// The record vocabulary a context pack and a validated proposal expose: a consumer reads a
// pack's records and a cognition proposal without naming `spoke-schemas`.
#[cfg(feature = "spoke")]
pub use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
#[cfg(feature = "spoke")]
pub use spoke_schemas::data::cognition::{CognitionReference, CognitionTarget};
#[cfg(feature = "spoke")]
pub use spoke_schemas::memory_candidates_review_request::Decision as MemoryCandidatesReviewDecision;
#[cfg(feature = "spoke")]
pub use spoke_schemas::{CognitionRecord, RetainedRecord};
// The provider handles and the one workflow-failure mapping both feature modes answer with.
#[cfg(feature = "spoke")]
pub use providers::{workflow_reject, MindProviders};
// The frozen serving surface: present only with `serving`, absent without it.
#[cfg(feature = "serving")]
pub use serving::{MindcoreServe, MindcoreSurface, ServeFaces, SessionPorts, ToolRegistration};

/// The file name every tenant's authority database carries beside its repository.
#[cfg(feature = "spoke")]
const AUTHORITY_DATABASE: &str = "authority.sqlite3";

/// The tenant authority database file `MindStore::open` must open so that
/// `Mind::open_authenticated` accepts the pair: `<tenant>/authority.sqlite3`, the layout the
/// tenant cache already writes.
#[cfg(feature = "spoke")]
pub fn authority_database(tenant: &TenantDb) -> std::path::PathBuf {
    tenant.directory.join(AUTHORITY_DATABASE)
}

/// The authority database a tenant resolves to under `root`, before the tenant cache opens it.
///
/// A host that must take the store's ownership claim before the tenant cache runs asks here, and
/// the answer is the cache's own: a tenant that is not a token is refused `INVALID_INPUT` and
/// creates nothing, the directory is a canonical direct child of `<root>/tenants` and never a link
/// out of it, and the leaf is the storage's regular file resolving inside that directory. A leaf
/// that would escape is refused
/// here — before the store opens the file, takes its lock, checkpoints or migrates anything.
#[cfg(feature = "spoke")]
pub fn tenant_database(root: &Path, tenant: &str) -> SpokeResult<PathBuf> {
    // A tenant that is not a token is the caller's own input, refused as input; only a path the
    // storage would not open is an internal error.
    if !is_tenant_token(tenant) {
        return SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: format!("{tenant:?} is not a tenant id: `^[a-z0-9][a-z0-9_-]{{0,62}}$`"),
            details: Some(Map::from_iter([
                ("reason".to_owned(), "TENANT_INVALID".into()),
                ("retry_class".to_owned(), "terminal".into()),
            ])),
        });
    }
    let tenants = root.join("tenants");
    if let SpokeResult::Reject(reject) = directory_leaf(&tenants) {
        return SpokeResult::Reject(reject);
    }
    let tenants = match std::fs::canonicalize(&tenants) {
        Ok(canonical) => canonical,
        Err(error) => return unopenable(&tenants, &error.to_string()),
    };
    let directory = tenants.join(tenant);
    if let SpokeResult::Reject(reject) = directory_leaf(&directory) {
        return SpokeResult::Reject(reject);
    }
    match std::fs::canonicalize(&directory) {
        Ok(canonical) if canonical == directory => {}
        Ok(_) => {
            return unopenable(
                &directory,
                "the tenant directory is a link or resolves outside the tenant root",
            );
        }
        Err(error) => return unopenable(&directory, &error.to_string()),
    }
    let leaf = match storage_leaf(&directory, AUTHORITY_DATABASE) {
        SpokeResult::Ok(leaf) => leaf,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match regular_file_leaf(&leaf) {
        SpokeResult::Ok(()) => SpokeResult::Ok(leaf),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// One tenant path the storage would not open, refused exactly as the tenant cache refuses it.
#[cfg(feature = "spoke")]
fn unopenable<T>(path: &Path, reason: &str) -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: format!(
            "the tenant authority {} could not be opened: {reason}",
            path.display()
        ),
        details: None,
    })
}

/// The host's current-view policy for a served `assemble`: the same `mindcore_append_order`
/// selection the derived `MindState` answers with, so one host never refuses a peer's current
/// cognition view while its own cognition read renders it.
#[cfg(feature = "spoke")]
pub fn assemble_view_policy() -> Arc<dyn CurrentViewPolicy + Send + Sync> {
    Arc::new(LastCommitted)
}

/// The served knowledge port: the split write boundary over the per-call routed store, wrapped by
/// the caller-authorizing face. One construction serves every connection and the container tool;
/// the connection's own scope binding is what distinguishes its requests.
#[cfg(feature = "spoke")]
pub(crate) fn knowledge_port(
    tenants: &Arc<TenantAuthorities>,
    repos: &Arc<TenantRepos>,
    routed: &Arc<RoutedKnowledgeStore>,
) -> Arc<MindKnowledgePort> {
    let routed_store: Arc<dyn ScopedKnowledgeBoundary> = routed.clone();
    let split = Arc::new(SplitKnowledgePort::new(
        Arc::clone(tenants),
        routed_store,
        Arc::clone(repos),
    ));
    Arc::new(
        MindKnowledgePort::new(
            Arc::clone(tenants),
            Arc::clone(repos),
            split.clone(),
            routed.clone(),
        )
        .with_split(split),
    )
}

/// The admitted scope every served face returns: the Mind the selector names and no other
/// member. A face adds only its own step — the knowledge face binds the caller, and history and
/// adoption return it as it is.
#[cfg(feature = "spoke")]
pub(crate) fn base_scope(scope_id: String) -> Scope {
    Scope {
        cognition: None,
        entry_ids: None,
        entry_types: None,
        extensions: None,
        fork_id: None,
        scope_id,
        source_id: None,
        timeline_event_ids: None,
        timeline_scale: None,
        viewpoint: None,
    }
}
