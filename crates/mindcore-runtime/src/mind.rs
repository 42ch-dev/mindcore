//! The Mind handle: the in-process facade over one Mind. `open` is one registry read —
//! `minds::get` under the caller's live grants — and the registry's own refusal answers as it
//! is. The handle keeps the row that read answers and nothing about grants: it caches no
//! grant and acts on no status from the row, so a frozen Mind opens and every later operation
//! re-reads the live state on its own transaction.
//!
//! The memory operations are composition, not a second write path: `capture` and `recall`
//! hand the adapter one transaction each with the Mind's id as `space_id`, and `review` runs
//! the staged-settlement fold — stage inside one transaction, publish before that staging is
//! durable so a refused publication leaves no record, then settle the receipt on a second
//! transaction. No method takes a collection, an owner or a viewpoint, and none chooses a
//! subject: the caller names it every time.
//!
//! The knowledge operations compose the scoped store the same way: each admits the caller under
//! `MemoryAdapter::require_space_grants` on its own transaction — space-wide `knowledge_read` for
//! the reads, `knowledge_write` for the put — then reads or writes through the store's
//! borrowed-transaction entry points on that same transaction, against the collection the row
//! resolved at open. Revisions and refusals are the store's own.

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Map, Value};

use crate::spoke::carrier::ViewLayer;
use crate::spoke::entry::intent::REQUEST_DIGEST_MISMATCH;
use crate::spoke::entry::split::{DOCUMENT_LABEL_INVALID, DOCUMENT_PREFIX, DOCUMENT_TYPE};
use crate::spoke::{
    Cognition, ContainerView, DeletedDocument, MemoryAdapter, MemoryStage, MemoryWorkflowBinding,
    MindKnowledgePort, ServedWriteReceipt,
};
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::{mint, ContextId, MindId, SpaceId, SubjectId};
use mindcore_base::ir::{
    MemoryJournalRow, MemoryRepository, Placement, PlacementSelection, ReceiptKey, ReceiptLease,
    ReceiptRead, ReceiptState, ReviewReceiptIr,
};
use mindcore_base::knowledge::{
    adoption_anchor_introduced, adoption_anchor_reserved, fact_put_needs_anchor,
    source_anchor_required,
};
use mindcore_base::write_lint::{self, CitedEvidence, WriteLintViolation};
use mindcore_spi::knowledge::{DocumentRef, SearchHit};
use mindcore_spi::{
    AbsorbCandidateOutcome, AbsorbPendingReport, AbsorbPendingRequest, ConsolidateItemOutcome,
    ConsolidateProposal, ConsolidateReport, ConsolidateRequest, ConsolidateTarget, ContextPack,
    Embedder, EmbeddingIdentity, HostServices, KnowledgeReadPlan, MindWorkflows, SpiError,
    SpiMindWorkflows,
};
#[cfg(feature = "deliberation")]
use mindcore_spi::{DeliberateOutcome, DeliberateRequest};
use mindcore_sqlite::minds::Mind as MindRow;
use mindcore_sqlite::vectors as vector_store;
use mindcore_sqlite::{
    append_cognition, bind_caller, knowledge_entry_page, knowledge_history_chain,
    knowledge_list_retired, list_entries_in, list_entries_page_internal, principal_tenant,
    read_carrier_header, read_entry, read_entry_at_revision, revoke_entry_in, supersede_entry_in,
    validate_admission_scope, write_entry, ConnectionHandle, ConnectionLease, KnowledgeEntryPage,
    KnowledgeHistoryChain, KnowledgeHistoryChainQuery, KnowledgePageQuery, KnowledgeRetiredPage,
    KnowledgeRetiredPageQuery, LocalExecutor, MindStore, RetentionStats, RoutedKnowledgeStore,
    SqliteMemoryRepository, TransactionGuard,
};
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeRejectCode, SpokeResult};
#[cfg(feature = "deliberation")]
use spoke_schemas::data::cognition::{CognitionReference, CognitionTarget};
use spoke_schemas::memory_candidates_review_request::Decision;
use spoke_schemas::{
    HydrationHandle, KnowledgeEntry, KnowledgeHydrateResponse, KnowledgeViewEntry,
    KnowledgeViewLayer, KnowledgeViewRequest, MemoryCandidatesDismissRequest,
    MemoryCandidatesDismissResponse, MemoryCandidatesGetRequest, MemoryCandidatesGetResponse,
    MemoryCandidatesListRequest, MemoryCandidatesListResponse, MemoryCandidatesReviewResponse,
    MemoryCaptureRequest, MemoryCaptureResponse, MemoryGrantsGrantRequest,
    MemoryGrantsGrantResponse, MemoryGrantsListRequest, MemoryGrantsListResponse,
    MemoryGrantsRevokeRequest, MemoryGrantsRevokeResponse, MemoryRecallRequest,
    MemoryRecallResponse, MemoryRecordsCreateRequest, MemoryRecordsCreateResponse,
    MemoryRecordsDeleteRequest, MemoryRecordsDeleteResponse, MemoryRecordsGetRequest,
    MemoryRecordsGetResponse, MemoryRecordsListRequest, MemoryRecordsListResponse,
    MemoryRecordsPromoteRequest, MemoryRecordsPromoteResponse, MemoryRecordsUpdateRequest,
    MemoryRecordsUpdateResponse, MemorySpacesFreezeRequest, MemorySpacesFreezeResponse,
    MemorySpacesUnfreezeRequest, MemorySpacesUnfreezeResponse, MemorySubjectsEnsureRequest,
    MemorySubjectsEnsureResponse, MemorySubjectsFenceRequest, MemorySubjectsFenceResponse,
    MemorySubjectsGetRequest, MemorySubjectsGetResponse, Principal, Scope, ScopeViewpoint,
};
use sqlx::{Row, Sqlite, Transaction};
use std::num::NonZeroUsize;
use std::sync::Arc;

use crate::frame::FrameComposition;
use crate::providers::workflow_reject;
use crate::scoped_read::{ContainerAfter, ScopedKnowledge};

/// The host's journal publisher: the handle never invents one.
type JournalPublisher = dyn Fn(&[Value]) -> Result<(), SpiError> + Send + Sync;

/// A caller's handle to one Mind: the store's connection, the caller and the row `minds::get`
/// answered at open.
///
/// The handle is not a grant — it confers no access beyond what the caller's live grants admit
/// on every operation — and its row is a snapshot: the status it carries is the one at open,
/// never re-read here.
pub struct Mind {
    connection: ConnectionHandle,
    caller: CallerId,
    row: MindRow,
    adapter: MemoryAdapter,
    publisher: Option<Arc<JournalPublisher>>,
    providers: crate::MindProviders,
    /// The store's timer and worker seams, or the value `with_host_services` installed. The sole
    /// execution ownership this handle's calls and tools run on.
    services: HostServices,
    frame: Option<Arc<FrameComposition>>,
    /// The session's scoped knowledge entry, handed in by the host. `None` on a handle composed
    /// without one, which answers the same fixed refusal as an unauthenticated `Mind`.
    scoped: Option<Arc<ScopedKnowledge>>,
    /// The authenticated knowledge port this handle retained at open: its own authority, document
    /// cache and write split. `None` on a handle opened without the host composition.
    port: Option<Arc<MindKnowledgePort>>,
    /// One run's extractor, reviewer and settlement policy. The handle never invents them; a run
    /// that still has work refuses before its first model call without them.
    ingest: Option<crate::ingest::IngestProviders>,
    /// This handle's in-process ingest execution state: fresh at every open, so independent opens
    /// of one Mind never coordinate, and every clone of this handle shares it.
    pub(crate) ingest_state: crate::ingest::IngestState,
    /// The host-configured shared adoption source. `None` refuses every adoption before a read:
    /// the handle never invents a source, and no request value selects one.
    adoption: Option<crate::AdoptionRoute>,
}

/// The attribution an in-process facade write carries: the form has no connection, so the write
/// gate records this fixed marker rather than an invented peer session.
const IN_PROCESS_SESSION: &str = "in-process";

/// The `memory_receipts` operation an ordinary gated Knowledge put is filed under.
const KNOWLEDGE_PUT_OPERATION: &str = "knowledge.put";

/// The `memory_receipts` operation the Mind's own carrier update is filed under.
const KNOWLEDGE_PUT_CARRIER_OPERATION: &str = "knowledge.put_carrier";

/// The `memory_receipts` operation a controlled cognition append is filed under.
const COGNITION_APPEND_OPERATION: &str = "cognition.append";

/// The `memory_receipts` operation an explicit consolidation call is filed under.
const CONSOLIDATE_OPERATION: &str = "mindcore.consolidate";

/// The admission-gate operation name for bounded retention compaction.
const RETENTION_COMPACT_OPERATION: &str = "mindcore.retention.compact";

// The retention windows mirror `crate::spoke::policy`'s advertised limits; that module is private
// to the SPOKE adapter, so the facade names the same 30-day windows.
const RECEIPT_RETENTION_SECONDS: u64 = 2_592_000;
const IDEMPOTENCY_RETENTION_SECONDS: u64 = 2_592_000;

/// The `memory_journal` operation of a durable consolidation escalation marker.
const CONSOLIDATE_ESCALATION_OP: &str = "mindcore.consolidate.escalation";

/// The admission-gate operation name for escalation marker listing/dismissal.
const ESCALATIONS_OPERATION: &str = "mindcore.escalations";

/// The `memory_receipts` operation a keyed deliberation is filed under.
#[cfg(feature = "deliberation")]
pub(crate) const DELIBERATE_OPERATION: &str = "mindcore.deliberate";

/// The `memory_journal` operation of a durable deliberation escalation marker.
#[cfg(feature = "deliberation")]
const DELIBERATE_ESCALATION_OP: &str = "mindcore.deliberate.escalation";

/// The `memory_receipts` operation a gated Knowledge supersede is filed under.
const KNOWLEDGE_SUPERSEDE_OPERATION: &str = "knowledge.supersede";

/// The `memory_receipts` operation a gated Knowledge revoke is filed under.
const KNOWLEDGE_REVOKE_OPERATION: &str = "knowledge.revoke";

/// The longest caller key the authority accepts, in bytes.
const MAX_KEY_BYTES: usize = 128;

/// One memory receipt as the write boundary reads it: the dedup identity the operation was filed
/// under and the state the adapter settled it in.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryWriteReceipt {
    /// The `memory_receipts.receipt_id` the operation wrote.
    pub receipt_id: String,
    /// The RFC 8785 JCS SHA-256 digest of the request the receipt binds.
    pub request_digest: String,
    /// The RFC 3339 instant the receipt was created at.
    pub created_at: String,
    /// The state the receipt row holds.
    pub state: MemoryWriteReceiptState,
}

/// The state one memory receipt holds.
#[derive(Clone, Debug, PartialEq)]
pub enum MemoryWriteReceiptState {
    /// The row is staged and no terminal answer is durable yet.
    InFlight,
    /// The operation committed this outcome.
    Committed { completed_at: String, result: Value },
    /// The operation recorded this failure.
    Failed {
        completed_at: String,
        code: String,
        message: String,
        details: Map<String, Value>,
    },
}

/// One gated Knowledge put's answer: the entry the authority now holds, the receipt it settled
/// under the caller's key, and whether this call replayed a receipt instead of writing.
#[derive(Clone, Debug)]
pub struct KnowledgePutOutcome {
    /// The entry the write stored, or the one the replayed receipt holds.
    pub entry: KnowledgeEntry,
    /// The receipt filed under the caller's key.
    pub receipt: MemoryWriteReceipt,
    /// `true` when the answer is a persisted receipt, not a fresh write.
    pub replayed: bool,
}

/// One gated Knowledge retire (`knowledge_supersede` or `knowledge_revoke`) answer: the retired
/// entry id and its new revision, the optional successor id, the receipt settled under the
/// caller's key, and whether this call replayed a receipt instead of writing.
#[derive(Clone, Debug, PartialEq)]
pub struct KnowledgeRetireOutcome {
    /// The retired entry's id.
    pub entry_id: String,
    /// The new revision assigned by the supersede or revoke update.
    pub revision: u64,
    /// The same-collection live successor entry id for `knowledge_supersede`, or `None` for
    /// `knowledge_revoke`.
    pub superseded_by: Option<String>,
    /// The receipt filed under the caller's key.
    pub receipt: MemoryWriteReceipt,
    /// `true` when the answer is a persisted receipt, not a fresh write.
    pub replayed: bool,
}

/// One external write target a [`Mind::lint_write`] precheck judges.
#[derive(Clone, Debug)]
pub enum WriteLintRequest {
    /// A memory capture's content and optional extensions.
    Memory {
        subject: String,
        context: Option<String>,
        content: Value,
        extensions: Option<Value>,
    },
    /// A knowledge entry about to be put.
    Knowledge { entry: Box<KnowledgeEntry> },
    /// A cognition record about to be appended.
    Cognition { record: Box<Value> },
    /// A source document about to be written or imported.
    Document { text: String },
}

/// One controlled cognition append request.
#[derive(Clone, Debug)]
pub struct CognitionAppendRequest {
    /// The validated cognition record; identity and holder are checked before appending.
    pub record: Value,
    /// The carrier revision the caller observed before this append.
    pub expected_carrier_revision: u64,
    /// The caller's idempotency key: a replay returns the recorded outcome.
    pub idempotency_key: String,
}

/// One controlled cognition append's answer: the appended record identity, the carrier's new
/// revision and append sequence, the receipt filed under the caller's key and the replay flag.
#[derive(Clone, Debug)]
pub struct CognitionAppendOutcome {
    pub record_id: String,
    pub carrier_revision: u64,
    pub append_seq: u64,
    pub receipt: MemoryWriteReceipt,
    pub replayed: bool,
}

/// What one [`Mind::reindex_vectors`] call embedded and stored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReindexVectorsReport {
    /// Projected document sections embedded under the serving identity.
    pub document_sections: usize,
    /// Live knowledge entries embedded under the serving identity.
    pub knowledge_entries: usize,
    /// Live memory records embedded under the serving identity.
    pub memory_records: usize,
    /// Provider batch calls made while embedding.
    pub batches: usize,
}

/// The maximum number of texts one reindex or auto-fill batch sends to the host embedder.
const VECTOR_EMBED_BATCH: usize = 32;

impl MemoryWriteReceipt {
    /// The boundary shape of one retained receipt row.
    pub(crate) fn of(receipt: ReviewReceiptIr) -> Self {
        let state = match receipt.state {
            ReceiptState::Pending => MemoryWriteReceiptState::InFlight,
            ReceiptState::Committed {
                completed_at,
                result,
            } => MemoryWriteReceiptState::Committed {
                completed_at,
                result,
            },
            ReceiptState::Failed {
                completed_at,
                error,
            } => MemoryWriteReceiptState::Failed {
                completed_at,
                code: error.code,
                message: error.message,
                details: error.details,
            },
        };
        Self {
            receipt_id: receipt.receipt_id,
            request_digest: receipt.payload_digest,
            created_at: receipt.created_at,
            state,
        }
    }
}

/// One Memory write's answer: the response the operation rendered, the receipt the same write
/// transaction committed under the caller's key, and whether this call replayed a receipt instead
/// of writing. The receipt needs no second lookup, so a committed write is never followed by an
/// authorization refusal for the answer it already holds.
#[derive(Clone, Debug)]
pub struct MemoryWriteOutcome<T> {
    /// The operation's own response.
    pub response: T,
    /// The receipt the write transaction committed, or the one a replay holds.
    pub receipt: MemoryWriteReceipt,
    /// `true` when the answer is a persisted receipt, not a fresh write.
    pub replayed: bool,
}

/// One memory capture in plain arguments; the handle renders the wire body with the Mind's
/// id as `space_id`.
pub struct Capture<'a> {
    /// The subject this capture belongs to; the caller's, never defaulted.
    pub subject: &'a str,
    /// The context the capture is placed in, or `None` for the shared placement.
    pub context: Option<&'a str>,
    /// The content subtree of the SPOKE capture request (`text` plus optional members).
    pub content: &'a Value,
    pub occurred_at: Option<DateTime<Utc>>,
    pub kind_hint: Option<&'a str>,
    pub idempotency_key: &'a str,
    /// The wire `extensions` bag, passed through unchanged. The production boundary reads the
    /// `mindcore` namespace's `source_id` and `quote_span` from it, so a capture without them is
    /// refused by name.
    pub extensions: Option<&'a Value>,
}

/// One memory recall in plain arguments; the handle renders the wire body with the Mind's
/// id as `space_id`.
pub struct Recall<'a> {
    /// The subject whose records are read; the caller's, never defaulted.
    pub subject: &'a str,
    /// The §6.12 read selection member (`{"mode": ...}`), exactly as the wire carries it.
    pub selection: &'a Value,
    /// At least one, at most one page: the wire's `budget` requires the member, so the
    /// facade carries it non-optional — every recall the facade sends is a valid wire request.
    pub max_items: u64,
    pub max_bytes: Option<u64>,
    pub query: Option<&'a str>,
    pub cursor: Option<&'a str>,
}

/// One deliberation in plain arguments: a target and the evidence the verdict
/// may rest on. There is no subject: the facade's `deliberate` is space-level,
/// and the request carries the Mind's id as its assessment context.
#[cfg(feature = "deliberation")]
pub struct Deliberation<'a> {
    /// The cognition target being assessed.
    pub target: &'a CognitionTarget,
    /// Evidence admitted for this deliberation.
    pub evidence: &'a [mindcore_spi::Evidence<'a>],
    /// Elapsed-time budget for the whole call.
    pub timeout: std::time::Duration,
    /// Optional caller key for receipt-backed replay.
    pub idempotency_key: Option<&'a str>,
}

/// One durable escalation marker exposed by [`Mind::list_escalations`].
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MindEscalation {
    pub escalation_id: String,
    pub kind: String,
    pub subject_id: String,
    pub candidate_id: Option<String>,
    pub candidate_revision: Option<u64>,
    pub rationale: String,
    pub cited_ids: Vec<String>,
    pub proposed_draft: Option<Value>,
}

/// What one bounded retention compaction reclaimed, per primitive.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RetentionCompactionReport {
    pub settled_receipts_compacted: u64,
    pub applied_journal_rows_pruned: u64,
    pub expired_candidates_swept: u64,
}

const CONSOLIDATE_LEASE_SECONDS: i64 = 30;
const ESCALATION_DISMISSED_OP: &str = "mindcore.escalation.dismissed";

struct ConsolidateLease {
    receipt_id: String,
    owner_id: String,
}

struct ConsolidateWriteGuard<'a> {
    subject_id: &'a str,
    context: Option<&'a str>,
    cited: &'a [(String, u64)],
    supersedes: Option<(&'a str, u64)>,
    receipt_id: &'a str,
    owner_id: &'a str,
}

fn refusal(code: SpokeRejectCode, message: impl Into<String>, class: &str) -> SpokeReject {
    let mut details = Map::new();
    details.insert("retry_class".to_string(), Value::String(class.to_string()));
    SpokeReject {
        code,
        message: message.into(),
        details: Some(details),
    }
}

fn reject<T>(code: SpokeRejectCode, message: impl Into<String>, class: &str) -> SpokeResult<T> {
    SpokeResult::Reject(refusal(code, message, class))
}

/// A failure before anything can have committed: the caller may retry the same request.
pub(crate) fn retryable_internal<T>(message: impl Into<String>) -> SpokeResult<T> {
    reject(SpokeRejectCode::InternalError, message, "retryable")
}

/// [`retryable_internal`]'s refusal, for a fold that carries one instead of returning it.
fn retryable_refusal(message: impl Into<String>) -> SpokeReject {
    refusal(SpokeRejectCode::InternalError, message, "retryable")
}

/// [`uncertain`]'s refusal, for a fold that carries one instead of returning it.
fn uncertain_refusal(message: impl Into<String>) -> SpokeReject {
    refusal(SpokeRejectCode::OutcomeUncertain, message, "uncertain")
}

/// Decode a rendered wire body through the adapter's own `wire::decode`: a body the caller's
/// JSON cannot satisfy is the adapter's terminal invalid-input refusal, never the retryable
/// internal failure it used to be, and both paths answer the same request identically.
fn decode_request<T: serde::de::DeserializeOwned>(body: &Value, what: &str) -> SpokeResult<T> {
    crate::spoke::decode_request::<T>(body, what)
}

/// A failure after the staging commit: rows may be durable, so the outcome is unknown and
/// the caller resolves it instead of retrying blind.
pub(crate) fn uncertain<T>(message: impl Into<String>) -> SpokeResult<T> {
    reject(SpokeRejectCode::OutcomeUncertain, message, "uncertain")
}

/// The served faces' fixed admission refusal: no target, no capability and no principal, and no
/// `details` a caller could read a decision from.
fn not_authorized<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "knowledge scope not authorized".into(),
        details: None,
    })
}

/// Validate a caller-supplied query vector against its identity before any read: the same
/// dimension and component rules the retrieval channel applies.
fn validate_query_vector(vector: &mindcore_spi::VectorQuery) -> SpokeResult<()> {
    if vector.identity.dim == 0 || vector.identity.dim != vector.vector.len() {
        return reject(
            SpokeRejectCode::InvalidInput,
            format!(
                "the query vector has {} components under a {}-dimension identity",
                vector.vector.len(),
                vector.identity.dim
            ),
            "terminal",
        );
    }
    if vector.vector.iter().any(|value| !value.is_finite()) {
        return reject(
            SpokeRejectCode::InvalidInput,
            "the query vector has a non-finite component",
            "terminal",
        );
    }
    if vector.vector.iter().all(|value| *value == 0.0) {
        return reject(
            SpokeRejectCode::InvalidInput,
            "the query vector is all zero",
            "terminal",
        );
    }
    SpokeResult::Ok(())
}

/// The text a knowledge entry is embedded and lexically ranked by.
///
/// Every searchable body member joins deterministically: summary, canonical name, tags,
/// attributes, state, computable and module payloads, each serialized canonically so the same
/// entry always produces the same text. The entry id is the last fallback for an entry whose
/// other content is empty.
pub(crate) fn knowledge_entry_text(entry: &KnowledgeEntry) -> String {
    let mut parts = Vec::new();
    if let Some(summary) = entry.body.summary.as_deref() {
        if !summary.trim().is_empty() {
            parts.push(summary.to_owned());
        }
    }
    if !entry.canonical_name.as_str().is_empty() {
        parts.push(entry.canonical_name.as_str().to_owned());
    }
    if !entry.body.tags.is_empty() {
        parts.push(entry.body.tags.join(" "));
    }
    for attribute in &entry.body.attributes {
        if let Ok(text) = serde_jcs::to_string(attribute) {
            parts.push(text);
        }
    }
    if !entry.body.state.is_empty() {
        if let Ok(text) = serde_jcs::to_string(&entry.body.state) {
            parts.push(text);
        }
    }
    if let Some(computable) = &entry.body.computable {
        if !computable.is_empty() {
            if let Ok(text) = serde_jcs::to_string(&**computable) {
                parts.push(text);
            }
        }
    }
    let mut modules: Vec<_> = entry.modules.iter().collect();
    modules.sort_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
    for (namespace, module) in modules {
        if let Ok(text) = serde_jcs::to_string(module) {
            parts.push(format!("{} {text}", namespace.as_str()));
        }
    }
    if parts.is_empty() {
        parts.push(entry.entry_id.clone());
    }
    parts.join("\n")
}

/// The record ids a settled memory response names, read from its serialized result.
fn response_record_ids<T: serde::Serialize>(response: &T) -> Vec<String> {
    let value = match serde_json::to_value(response) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };
    let mut ids = Vec::new();
    if let Some(record_ids) = value
        .pointer("/result/record_ids")
        .and_then(Value::as_array)
    {
        ids.extend(
            record_ids
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    }
    if let Some(record_id) = value.pointer("/result/record_id").and_then(Value::as_str) {
        ids.push(record_id.to_owned());
    }
    ids
}

/// The authenticated caller rendered as the adapter's wire `Principal`; the id is the
/// authenticated identity the embedding host supplied at open, never payload-asserted.
pub(crate) fn principal(caller: &CallerId) -> Principal {
    serde_json::from_value(json!({
        "principal_id": caller.as_str(),
        "extensions": {},
    }))
    .expect("a caller id is a valid principal")
}

/// The live space capabilities one receipted Memory operation's write path requires, or `None` for
/// an operation name this surface never filed. A receipt carries the operation's `result` body, so
/// answering one needs exactly the coverage its write needed: another live grant in the same Mind
/// never stands in for the revoked one.
fn receipt_capabilities(operation: &str) -> Option<&'static [&'static str]> {
    match operation {
        "memory.capture" => Some(&["capture"]),
        "memory.candidates.review" => Some(&["review", "records_write"]),
        KNOWLEDGE_PUT_OPERATION
        | KNOWLEDGE_PUT_CARRIER_OPERATION
        | KNOWLEDGE_SUPERSEDE_OPERATION
        | KNOWLEDGE_REVOKE_OPERATION
        | COGNITION_APPEND_OPERATION => Some(&["knowledge_write"]),
        CONSOLIDATE_OPERATION => Some(&["recall", "knowledge_read", "knowledge_write"]),
        #[cfg(feature = "deliberation")]
        DELIBERATE_OPERATION => Some(&["recall", "knowledge_read", "knowledge_write"]),
        // Filed by the adoption transaction under the port's own pair.
        "knowledge.adopt" => Some(&crate::adoption::ADOPTION_CAPABILITIES),
        _ => None,
    }
}

/// The subject and placement one retained Memory receipt's own result names, or `None` when the
/// result names no stored row this Mind can resolve.
///
/// Only metadata rows are read, on the caller's own transaction, so the subject is the stored one
/// — never a caller-supplied claim and never another subject's. A capture resolves through the
/// candidate its receipt names; a review resolves through the candidate its receipt consumed, so
/// its immutable capture placement is what the decision wrote under and a record's later scope
/// never shifts it. A pending or failed receipt and a capture that classified nothing answer
/// `None`; their lookup then keeps the space-wide requirement rather than guessing a subject.
async fn receipt_subject(
    transaction: &mut Transaction<'_, Sqlite>,
    space: &SpaceId,
    operation: &str,
    receipt: &ReviewReceiptIr,
) -> SpokeResult<Option<(String, Placement)>> {
    let ReceiptState::Committed { result, .. } = &receipt.state else {
        return SpokeResult::Ok(None);
    };
    let Some(result) = result.as_object() else {
        return SpokeResult::Ok(None);
    };
    let first = |field: &str| -> Option<&str> { result.get(field)?.as_array()?.first()?.as_str() };
    let resolved = match operation {
        "memory.capture" => {
            let Some(candidate_id) = first("candidate_ids") else {
                return SpokeResult::Ok(None);
            };
            match LocalExecutor::run(SqliteMemoryRepository.candidate_head(
                transaction,
                space,
                candidate_id,
            )) {
                Ok(Some(head)) => (head.subject_id, head.capture_scope),
                Ok(None) => return SpokeResult::Ok(None),
                Err(_) => {
                    return retryable_internal(
                        "the capture receipt's candidate subject could not be read",
                    )
                }
            }
        }
        "memory.candidates.review" => {
            match LocalExecutor::run(SqliteMemoryRepository.candidate_head_by_receipt(
                transaction,
                space,
                &receipt.receipt_id,
            )) {
                Ok(Some(head)) => (head.subject_id, head.capture_scope),
                Ok(None) => return SpokeResult::Ok(None),
                Err(_) => {
                    return retryable_internal(
                        "the review receipt's candidate subject could not be read",
                    )
                }
            }
        }
        _ => return SpokeResult::Ok(None),
    };
    SpokeResult::Ok(Some(resolved))
}

/// The receipt row one Memory write committed under `key`, read on the transaction that wrote it:
/// the answer's own receipt, never a second lookup authorization. A pending row is readable (a
/// caller settling a journaled write holds one), so only a missing or reclaimed row is a fault.
async fn retained_receipt(
    transaction: &mut Transaction<'_, Sqlite>,
    key: &ReceiptKey,
) -> SpokeResult<ReviewReceiptIr> {
    match LocalExecutor::run(SqliteMemoryRepository.review_receipt(transaction, key)) {
        Ok(Some(ReceiptRead::Retained(receipt))) => SpokeResult::Ok(*receipt),
        Ok(_) => retryable_internal(format!(
            "the {} receipt under this idempotency key was not retained",
            key.operation
        )),
        Err(_) => retryable_internal("the memory receipt could not be read"),
    }
}

/// The caller key every keyed write requires: `1` to [`MAX_KEY_BYTES`] bytes with no control
/// characters.
fn validate_idempotency_key(key: &str) -> SpokeResult<()> {
    if !key.is_empty() && key.len() <= MAX_KEY_BYTES && !key.chars().any(char::is_control) {
        return SpokeResult::Ok(());
    }
    reject(
        SpokeRejectCode::InvalidInput,
        format!("idempotency_key is 1 to {MAX_KEY_BYTES} bytes with no control characters"),
        "terminal",
    )
}

fn document_label_reject(entry_id: &str) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: format!(
            "knowledge entry {entry_id} carries the reserved document label; write it through \
             the document gate"
        ),
        details: Some(Map::from_iter([
            (
                "reason".to_string(),
                Value::String(DOCUMENT_LABEL_INVALID.to_string()),
            ),
            (
                "retry_class".to_string(),
                Value::String("terminal".to_string()),
            ),
        ])),
    }
}

/// One entry aimed at the reserved document label: the type and the id prefix both belong to the
/// document gate, so a raw row is never written under either.
fn document_label_refusal(entry: &KnowledgeEntry) -> Option<SpokeReject> {
    if entry.entry_type != DOCUMENT_TYPE && !entry.entry_id.starts_with(DOCUMENT_PREFIX) {
        return None;
    }
    Some(document_label_reject(&entry.entry_id))
}

/// Refuse retiring or targeting a reserved document row (`spec.` prefix or `spec` entry type),
/// matching [`document_label_refusal`] on [`Mind::knowledge_put_inner`].
async fn document_retire_refusal(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
) -> Option<SpokeReject> {
    if entry_id.starts_with(DOCUMENT_PREFIX) {
        return Some(document_label_reject(entry_id));
    }
    match read_entry(tx, collection, entry_id).await {
        SpokeResult::Ok(entry) => document_label_refusal(&entry),
        // Missing or already-retired rows fall through to supersede_entry_in / revoke_entry_in so
        // they keep their own NotFound / already-retired refusal semantics.
        SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::KnowledgeEntryNotFound => {
            None
        }
        SpokeResult::Reject(reject) => Some(reject),
    }
}

/// One Knowledge put's request digest: the Mind, the collection, the target, whether this is the
/// carrier seam and the caller's own baseline fence, over the submitted entry. The same key
/// aimed at the same logical write replays; anything else under that key conflicts.
fn knowledge_put_digest(
    scope_id: &str,
    collection: &str,
    entry: &KnowledgeEntry,
    carrier_update: bool,
    expected_base_revision: Option<u64>,
) -> SpokeResult<String> {
    jcs_sha256_hex(&json!({
        "scope_id": scope_id,
        "collection": collection,
        "entry_id": entry.entry_id,
        "carrier_update": carrier_update,
        "expected_base_revision": expected_base_revision,
        "entry": entry,
    }))
}

/// One Knowledge retire's request digest: the Mind, the collection, the operation name, the
/// target entry id, the optional successor entry id, and the caller's baseline revision fence.
fn knowledge_retire_digest(
    scope_id: &str,
    collection: &str,
    operation: &str,
    entry_id: &str,
    superseding_entry_id: Option<&str>,
    expected_base_revision: Option<u64>,
) -> SpokeResult<String> {
    jcs_sha256_hex(&json!({
        "scope_id": scope_id,
        "collection": collection,
        "operation": operation,
        "entry_id": entry_id,
        "superseding_entry_id": superseding_entry_id,
        "expected_base_revision": expected_base_revision,
    }))
}

/// Probe the receipt a repeated key already holds for this Mind, principal and Knowledge write
/// operation, returning `(result_json, receipt)` when a committed receipt matches `digest`, or
/// `None` when the key is fresh.
async fn probe_knowledge_receipt(
    transaction: &mut Transaction<'_, Sqlite>,
    space: &MindId,
    caller: &CallerId,
    operation: &str,
    idempotency_key: &str,
    digest: &str,
) -> SpokeResult<Option<(Value, MemoryWriteReceipt)>> {
    let key = ReceiptKey {
        space: SpaceId::new(space.as_str()),
        requester: caller.clone(),
        operation: operation.to_owned(),
        idempotency_key: idempotency_key.to_owned(),
    };
    let read = LocalExecutor::run(SqliteMemoryRepository.review_receipt(transaction, &key));
    let hit = match read {
        Ok(None) => return SpokeResult::Ok(None),
        Ok(Some(hit)) => hit,
        Err(_) => return retryable_internal("the knowledge write receipt could not be read"),
    };
    match hit {
        ReceiptRead::Retained(receipt) => {
            if receipt.payload_digest != digest {
                return knowledge_put_conflict();
            }
            let outcome = MemoryWriteReceipt::of(*receipt.clone());
            match receipt.state {
                ReceiptState::Committed { result, .. } => SpokeResult::Ok(Some((result, outcome))),
                // A knowledge write receipt is only ever written settled, so a pending row is not
                // an answer this call may replay: the caller resolves the key instead of retrying
                // blind.
                ReceiptState::Pending => {
                    uncertain("the knowledge write under this idempotency key is still in flight")
                }
                ReceiptState::Failed { error, .. } => SpokeResult::Reject(SpokeReject {
                    code: SpokeRejectCode::try_from_str(&error.code)
                        .unwrap_or(SpokeRejectCode::InternalError),
                    message: error.message,
                    details: (!error.details.is_empty()).then_some(error.details),
                }),
            }
        }
        // The retained digest still names the request, so a reclaimed body is expiry, never a
        // re-execution under the same key.
        ReceiptRead::Evicted { payload_digest, .. } => {
            if payload_digest != digest {
                return knowledge_put_conflict();
            }
            reject(
                SpokeRejectCode::ReceiptExpired,
                "the knowledge write receipt under this idempotency key was reclaimed",
                "terminal",
            )
        }
    }
}

/// The receipt a repeated key already holds for this Mind, principal and operation, or `None` when
/// the key is fresh. The lookup runs before any row or anchor read, so a replay answers the
/// original write from the receipt alone; another principal's key is invisible here.
async fn knowledge_put_replay(
    transaction: &mut Transaction<'_, Sqlite>,
    space: &MindId,
    caller: &CallerId,
    operation: &str,
    idempotency_key: &str,
    digest: &str,
) -> SpokeResult<Option<KnowledgePutOutcome>> {
    let (result, receipt) = match probe_knowledge_receipt(
        transaction,
        space,
        caller,
        operation,
        idempotency_key,
        digest,
    )
    .await
    {
        SpokeResult::Ok(Some(hit)) => hit,
        SpokeResult::Ok(None) => return SpokeResult::Ok(None),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match result.get("entry") {
        Some(entry) => match serde_json::from_value(entry.clone()) {
            Ok(entry) => SpokeResult::Ok(Some(KnowledgePutOutcome {
                entry,
                receipt,
                replayed: true,
            })),
            Err(_) => retryable_internal("the knowledge write receipt's entry does not decode"),
        },
        None => retryable_internal("the knowledge write receipt carries no entry"),
    }
}

/// The receipt a repeated key already holds for a supersede or revoke operation, or `None` when
/// the key is fresh.
async fn knowledge_retire_replay(
    transaction: &mut Transaction<'_, Sqlite>,
    space: &MindId,
    caller: &CallerId,
    operation: &str,
    idempotency_key: &str,
    digest: &str,
) -> SpokeResult<Option<KnowledgeRetireOutcome>> {
    let (result, receipt) = match probe_knowledge_receipt(
        transaction,
        space,
        caller,
        operation,
        idempotency_key,
        digest,
    )
    .await
    {
        SpokeResult::Ok(Some(hit)) => hit,
        SpokeResult::Ok(None) => return SpokeResult::Ok(None),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let Some(entry_id) = result.get("entry_id").and_then(Value::as_str) else {
        return retryable_internal("the knowledge retire receipt carries no entry_id");
    };
    let Some(revision) = result.get("revision").and_then(Value::as_u64) else {
        return retryable_internal("the knowledge retire receipt carries no revision");
    };
    let superseded_by = match result.get("superseded_by") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.clone()),
        Some(_) => {
            return retryable_internal("the knowledge retire receipt's superseded_by is invalid")
        }
    };
    SpokeResult::Ok(Some(KnowledgeRetireOutcome {
        entry_id: entry_id.to_owned(),
        revision,
        superseded_by,
        receipt,
        replayed: true,
    }))
}

/// One Write Lint report mapped to the structured `WRITE_LINT_FAILED` refusal.
fn write_lint_refusal(report: &mindcore_base::write_lint::WriteLintReport) -> SpokeReject {
    let mut details = Map::new();
    details.insert(
        "code".to_string(),
        Value::String(write_lint::WRITE_LINT_FAILED.to_string()),
    );
    details.insert(
        "violations".to_string(),
        serde_json::to_value(&report.violations).unwrap_or_else(|_| Value::Array(Vec::new())),
    );
    details.insert(
        "retry_class".to_string(),
        Value::String("terminal".to_string()),
    );
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: "write failed lint checks".to_string(),
        details: Some(details),
    }
}

/// Decode the recorded outcome of a replayed cognition append.
fn cognition_replay_outcome(
    result: Value,
    receipt: MemoryWriteReceipt,
) -> SpokeResult<CognitionAppendOutcome> {
    let Some(record_id) = result.get("record_id").and_then(Value::as_str) else {
        return retryable_internal("the cognition append receipt carries no record_id");
    };
    let Some(carrier_revision) = result.get("carrier_revision").and_then(Value::as_u64) else {
        return retryable_internal("the cognition append receipt carries no carrier_revision");
    };
    let Some(append_seq) = result.get("append_seq").and_then(Value::as_u64) else {
        return retryable_internal("the cognition append receipt carries no append_seq");
    };
    SpokeResult::Ok(CognitionAppendOutcome {
        record_id: record_id.to_owned(),
        carrier_revision,
        append_seq,
        receipt,
        replayed: true,
    })
}

pub(crate) fn write_lint_failed<T>(violations: Vec<WriteLintViolation>) -> SpokeResult<T> {
    let report = mindcore_base::write_lint::WriteLintReport::from_violations(violations);
    SpokeResult::Reject(write_lint_refusal(&report))
}

/// Run the memory content rules over a record create/update request's content member.
fn lint_record_content(body: &Value) -> SpokeResult<()> {
    let Some(content) = body.get("content") else {
        return SpokeResult::Ok(());
    };
    let violations = write_lint::lint_memory_content(content);
    if violations.is_empty() {
        SpokeResult::Ok(())
    } else {
        write_lint_failed(violations)
    }
}

/// Run the memory content rules over a review decision's override or fragment content.
fn lint_review_decision(decision: &Decision) -> SpokeResult<()> {
    let mut violations = Vec::new();
    match decision {
        Decision::Promote {
            content_override: Some(content),
            ..
        } => match serde_json::to_value(content) {
            Ok(value) => violations.extend(write_lint::lint_memory_content(&value)),
            Err(_) => return retryable_internal("the review content could not be rendered"),
        },
        Decision::Fragment { fragments } => {
            for item in fragments {
                match serde_json::to_value(&item.content) {
                    Ok(value) => violations.extend(write_lint::lint_memory_content(&value)),
                    Err(_) => return retryable_internal("a review fragment could not be rendered"),
                }
            }
        }
        Decision::Promote {
            content_override: None,
            ..
        }
        | Decision::Drop { .. } => {}
    }
    if violations.is_empty() {
        SpokeResult::Ok(())
    } else {
        write_lint_failed(violations)
    }
}

/// Read every durable escalation marker of one Mind, skipping dismissed markers.
async fn read_escalations(
    transaction: &mut Transaction<'_, Sqlite>,
    space_id: &str,
) -> Result<Vec<MindEscalation>, SpokeReject> {
    let rows = sqlx::query(
        "SELECT receipt_id, subject_id, op, result_json FROM memory_journal \
         WHERE space_id = ?1 AND state = 'applied' \
           AND op IN ('mindcore.absorb.decision', 'mindcore.absorb.escalation', \
                      'mindcore.consolidate.escalation', 'mindcore.deliberate.escalation') \
         ORDER BY updated_at, receipt_id",
    )
    .bind(space_id)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| {
        refusal(
            SpokeRejectCode::InternalError,
            format!("escalation markers could not be read: {error}"),
            "retryable",
        )
    })?;
    let dismissed_rows = sqlx::query_scalar::<_, String>(
        "SELECT result_json FROM memory_journal \
         WHERE space_id = ?1 AND state = 'applied' AND op = ?2",
    )
    .bind(space_id)
    .bind(ESCALATION_DISMISSED_OP)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| {
        refusal(
            SpokeRejectCode::InternalError,
            format!("escalation dismissals could not be read: {error}"),
            "retryable",
        )
    })?;
    let dismissed: std::collections::HashSet<String> = dismissed_rows
        .into_iter()
        .filter_map(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter_map(|value| {
            value
                .get("escalation_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    let mut out = Vec::new();
    for row in rows {
        let receipt_id: String = row.get(0);
        let subject_id: String = row.get(1);
        let op: String = row.get(2);
        let raw: Option<String> = row.get(3);
        let Some(raw) = raw else { continue };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let cited_ids = |item: &Value| -> Vec<String> {
            item.get("cited_record_ids")
                .or_else(|| item.get("cited_ids"))
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        if op == "mindcore.absorb.decision" {
            let Some(items) = value.get("escalations").and_then(Value::as_array) else {
                continue;
            };
            for item in items {
                let Some(candidate_id) = item.get("candidate_id").and_then(Value::as_str) else {
                    continue;
                };
                let escalation_id = format!("{receipt_id}:{candidate_id}");
                if dismissed.contains(&escalation_id) {
                    continue;
                }
                out.push(MindEscalation {
                    escalation_id,
                    kind: "absorb".to_string(),
                    subject_id: subject_id.clone(),
                    candidate_id: Some(candidate_id.to_owned()),
                    candidate_revision: item.get("candidate_revision").and_then(Value::as_u64),
                    rationale: item
                        .get("rationale")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    cited_ids: cited_ids(item),
                    proposed_draft: None,
                });
            }
        } else if op == "mindcore.absorb.escalation" {
            let Some(candidate_id) = value.get("candidate_id").and_then(Value::as_str) else {
                continue;
            };
            if dismissed.contains(&receipt_id) {
                continue;
            }
            out.push(MindEscalation {
                escalation_id: receipt_id,
                kind: "absorb".to_string(),
                subject_id,
                candidate_id: Some(candidate_id.to_owned()),
                candidate_revision: value.get("candidate_revision").and_then(Value::as_u64),
                rationale: value
                    .get("rationale")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                cited_ids: cited_ids(&value),
                proposed_draft: None,
            });
        } else if op == "mindcore.consolidate.escalation" || op == "mindcore.deliberate.escalation"
        {
            if dismissed.contains(&receipt_id) {
                continue;
            }
            let kind = if op == "mindcore.consolidate.escalation" {
                "consolidate"
            } else {
                "deliberate"
            };
            out.push(MindEscalation {
                escalation_id: receipt_id,
                kind: kind.to_string(),
                subject_id,
                candidate_id: None,
                candidate_revision: None,
                rationale: value
                    .get("rationale")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                cited_ids: cited_ids(&value),
                proposed_draft: value
                    .get("proposed_draft")
                    .cloned()
                    .filter(|v| !v.is_null()),
            });
        }
    }
    Ok(out)
}

/// One consolidation call's request digest: the Mind, the subject, the context filter, the
/// record bound and the target layer set. The caller's key is the receipt key, never bound here.
fn consolidate_digest(space_id: &str, request: &ConsolidateRequest<'_>) -> SpokeResult<String> {
    jcs_sha256_hex(&json!({
        "space_id": space_id,
        "subject_id": request.subject_id,
        "context": request.context,
        "max_records": request.max_records,
        "target": request.target,
        "cursor": request.cursor,
    }))
}

/// The `(leg, receipt operation)` pairs one consolidation item can commit.
const CONSOLIDATE_LEGS: [(&str, &str); 3] = [
    ("knowledge_put", KNOWLEDGE_PUT_OPERATION),
    ("knowledge_supersede", KNOWLEDGE_SUPERSEDE_OPERATION),
    ("cognition_append", COGNITION_APPEND_OPERATION),
];

/// The SPI consolidation reply's item bound: per-item receipts are probed across `0..=this`.
const CONSOLIDATE_ITEM_BOUND: usize = 32;

/// A deterministic per-item idempotency key: the caller key, item index and leg when that fits
/// the authority's key bound, otherwise a hashed key over the same identity.
fn consolidate_item_key(base: &str, index: usize, leg: &str) -> String {
    let plain = format!("{base}:consolidate:{index}:{leg}");
    if plain.len() <= MAX_KEY_BYTES && !plain.chars().any(char::is_control) {
        return plain;
    }
    let digest = blake3::hash(plain.as_bytes()).to_hex().to_string();
    format!("c:{index}:{leg}:{}", &digest[..32])
}

/// One cognition append's request digest: the Mind, the submitted record and the baseline fence.
fn cognition_append_digest(
    scope_id: &str,
    record: &Value,
    expected_carrier_revision: u64,
) -> SpokeResult<String> {
    jcs_sha256_hex(&json!({
        "scope_id": scope_id,
        "record": record,
        "expected_carrier_revision": expected_carrier_revision,
    }))
}

/// One key aimed at a different Knowledge write.
fn knowledge_put_conflict<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::IdempotencyConflict,
        message: "idempotency_key was used for a different Knowledge write".to_string(),
        details: Some(Map::from_iter([
            (
                "reason".to_string(),
                Value::String(REQUEST_DIGEST_MISMATCH.to_string()),
            ),
            (
                "retry_class".to_string(),
                Value::String("terminal".to_string()),
            ),
        ])),
    })
}

/// One receipt timestamp in the authority's format: milliseconds and `Z`.
fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The ready body of one adapter operation, decoded into its pinned response type. Any other
/// stage here is a composition defect: these operations never journal.
fn ready<T: serde::de::DeserializeOwned>(stage: SpokeResult<MemoryStage>) -> SpokeResult<T> {
    match stage {
        SpokeResult::Ok(MemoryStage::Ready(body)) => match serde_json::from_value(body) {
            Ok(response) => SpokeResult::Ok(response),
            Err(error) => retryable_internal(format!(
                "the adapter's response does not match its schema: {error}"
            )),
        },
        SpokeResult::Ok(stage) => retryable_internal(format!(
            "the adapter answered an unexpected stage: {stage:?}"
        )),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The idempotency key a rendered mutation carries: a retained receipt is resolved under the key
/// the adapter staged, so a request without one cannot be settled.
fn staged_key(body: &Value) -> SpokeResult<&str> {
    match body.get("idempotency_key").and_then(Value::as_str) {
        Some(key) => SpokeResult::Ok(key),
        None => retryable_internal("the request carries no idempotency key"),
    }
}

/// One accepted publication job's answer to the awaiting frame: what its staging classified as and
/// whether the fence committed it. `fresh` is job-local state and never leaves this call. A ready
/// body replays a receipt that already exists, so the row read inside the staging transaction
/// travels with the answer instead of being looked up again after the commit.
struct PublishedStage {
    answer: StagedAnswer,
    committed: bool,
    receipt: Option<Box<ReviewReceiptIr>>,
}

/// How [`Mind::settle_staged_with_receipt`] resolves a `JournalPending` stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublishMode {
    /// An external projection publisher is required: any handle with a bound publisher, and the
    /// publisher-only operations (`create_record`, `promote_record`, multi-step `ingest`).
    RequirePublisher,
    /// Pure-SQLite atomic settlement for staged record/candidate mutations (`review`,
    /// `dismiss_candidate`, `update_record`, `delete_record`) when no publisher is bound: a fresh
    /// stage settles inside the same `BEGIN IMMEDIATE` transaction without writing external
    /// projection files. Retained unsettled receipts (e.g. from a prior two-phase `journal_dir`
    /// handle) keep returning `OUTCOME_UNCERTAIN`.
    PureSqliteFresh,
}

/// The resolved publication policy inside one staging job, making `(Some(publisher),
/// PureSqliteFresh)` unrepresentable.
enum PublishPlan<'a> {
    Publisher(&'a Arc<JournalPublisher>),
    MissingPublisher,
    PureSqliteFresh,
}

impl<'a> PublishPlan<'a> {
    fn new(publisher: Option<&'a Arc<JournalPublisher>>, mode: PublishMode) -> Self {
        match (publisher, mode) {
            (Some(publisher), _) => Self::Publisher(publisher),
            (None, PublishMode::PureSqliteFresh) => Self::PureSqliteFresh,
            (None, PublishMode::RequirePublisher) => Self::MissingPublisher,
        }
    }
}

/// Metadata identifying one staged settlement call.
struct StagedCall<'a> {
    operation: &'a str,
    begin_failure: &'a str,
    idempotency_key: &'a str,
    publish_mode: PublishMode,
}

/// The classification one accepted publication job reaches after its staging ran.
enum StagedAnswer {
    /// The adapter's ready body: no receipt, nothing to publish.
    Ready(Value),
    /// A fresh pure-SQLite stage settled atomically inside the staging transaction: no external
    /// projection file was written, and the receipt is read inside the same transaction.
    Settled {
        receipt_id: String,
        body: Value,
        receipt: Box<ReviewReceiptIr>,
    },
    /// A receipt is pending — `fresh` says this call staged it — and `published` is the publisher's
    /// own answer.
    Pending {
        receipt_id: String,
        fresh: bool,
        published: Result<(), SpiError>,
    },
    /// Nothing was staged that deserves a commit.
    Rejected(SpokeReject),
}

/// What a fence that could not observe its terminal names in its refusal. The commit decision
/// records it because the fence drops the answer it failed to end.
enum StageTerminal {
    Ready,
    Settled(String),
    Pending(String),
    Refused,
}

impl StageTerminal {
    fn of(answer: &StagedAnswer) -> Self {
        match answer {
            StagedAnswer::Ready(_) => StageTerminal::Ready,
            StagedAnswer::Settled { receipt_id, .. } => StageTerminal::Settled(receipt_id.clone()),
            // A receipt id is a short owned string; the refusals this names are terminal failures.
            StagedAnswer::Pending { receipt_id, .. } => StageTerminal::Pending(receipt_id.clone()),
            StagedAnswer::Rejected(_) => StageTerminal::Refused,
        }
    }
}

/// The accepted publication job's synchronous body: stage, classify, and either settle a fresh
/// pure-SQLite stage atomically in the same transaction (when `publish_mode` is
/// [`PublishMode::PureSqliteFresh`] and no publisher is bound) or read the durable intent and
/// publish its targets before staging commits.
///
/// The ready/retained classification lives here because it is only knowable from the staging: an
/// `OUTCOME_UNCERTAIN` refusal is a replay only when the repository still holds its receipt, and a
/// fresh stage is one whose idempotency key is pending with the intent this job settles or
/// publishes.
fn publish_staged(
    transaction: &mut Transaction<'_, Sqlite>,
    adapter: &MemoryAdapter,
    staged: SpokeResult<MemoryStage>,
    operation: &str,
    key: &ReceiptKey,
    space: &SpaceId,
    plan: PublishPlan<'_>,
) -> StagedAnswer {
    let (receipt_id, fresh) = match staged {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => (receipt_id, true),
        SpokeResult::Ok(MemoryStage::Ready(body)) => return StagedAnswer::Ready(body),
        SpokeResult::Ok(stage) => {
            return StagedAnswer::Rejected(retryable_refusal(format!(
                "{operation} answered an unexpected stage: {stage:?}"
            )))
        }
        SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::OutcomeUncertain => {
            // A retained receipt was durable before this call, so the fold continues as a recovery
            // of it; any other answer to the receipt read is the adapter's refusal, unchanged.
            match LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *transaction, key))
            {
                Ok(Some(ReceiptRead::Retained(receipt))) => (receipt.receipt_id.clone(), false),
                _other => return StagedAnswer::Rejected(reject),
            }
        }
        SpokeResult::Reject(reject) => return StagedAnswer::Rejected(reject),
    };
    // A retained receipt was already durable before this call, so every later failure has to keep
    // answering the uncertain outcome: a retryable or terminal refusal would tell the caller its
    // unsettled work does not exist.
    let recovery_fault = |message: String| {
        if fresh {
            retryable_refusal(message)
        } else {
            uncertain_refusal(message)
        }
    };
    let publisher = match plan {
        PublishPlan::Publisher(publisher) => publisher,
        PublishPlan::PureSqliteFresh if fresh => {
            let body =
                match LocalExecutor::run(adapter.settle_journal(transaction, space, &receipt_id)) {
                    SpokeResult::Ok(body) => body,
                    SpokeResult::Reject(reject) => return StagedAnswer::Rejected(reject),
                };
            let receipt = match LocalExecutor::run(
                SqliteMemoryRepository.review_receipt(&mut *transaction, key),
            ) {
                Ok(Some(ReceiptRead::Retained(receipt))) => receipt,
                _ => {
                    return StagedAnswer::Rejected(retryable_refusal(format!(
                        "settlement of receipt {receipt_id} did not retain its receipt"
                    )))
                }
            };
            return StagedAnswer::Settled {
                receipt_id,
                body,
                receipt,
            };
        }
        PublishPlan::MissingPublisher | PublishPlan::PureSqliteFresh => {
            return StagedAnswer::Rejected(if fresh {
                refusal(
                    SpokeRejectCode::InvalidInput,
                    format!(
                        "this Mind handle has no journal publisher, so it cannot settle {operation}"
                    ),
                    "terminal",
                )
            } else {
                uncertain_refusal(format!(
                    "this Mind handle has no journal publisher, so it cannot settle the durable \
                     {operation} receipt {receipt_id}"
                ))
            });
        }
    };
    let intent = match LocalExecutor::run(SqliteMemoryRepository.journal_intent(
        &mut *transaction,
        space,
        &receipt_id,
    )) {
        Ok(Some(intent)) => intent,
        Ok(None) => {
            return StagedAnswer::Rejected(recovery_fault(format!(
                "receipt {receipt_id} has no journaled intent"
            )))
        }
        Err(_) => {
            return StagedAnswer::Rejected(recovery_fault(format!(
                "journal intent {receipt_id} could not be read"
            )))
        }
    };
    let publish_targets = intent.targets.clone();
    StagedAnswer::Pending {
        receipt_id,
        fresh,
        // A publisher panic unwinds into the fence, which observes the rollback before it resumes.
        published: publisher(&publish_targets),
    }
}

/// `review`'s whole pre-staging sequence, run inside the accepted job: the candidate's status and
/// revision read, the admission read behind a live candidate, the decision rendering and the
/// mutation itself. Nothing here runs on a transaction the caller still owns.
async fn review_stage(
    transaction: &mut Transaction<'_, Sqlite>,
    adapter: &MemoryAdapter,
    caller: &Principal,
    space: &SpaceId,
    candidate_id: &str,
    decision: &Decision,
    idempotency_key: &str,
) -> SpokeResult<MemoryStage> {
    let status: Option<(i64, String)> = match sqlx::query_as(
        "SELECT revision, status FROM memory_candidates WHERE space_id = ? AND candidate_id = ?",
    )
    .bind(space.as_str())
    .bind(candidate_id)
    .fetch_optional(&mut **transaction)
    .await
    {
        Ok(status) => status,
        Err(error) => {
            return retryable_internal(format!("the candidate row could not be read: {error}"))
        }
    };
    let consumed = matches!(status, Some((_, ref status)) if status == "consumed");
    let observed_revision = if consumed {
        status.map(|(revision, _)| u64::try_from(revision).unwrap_or(0))
    } else {
        let observed = adapter
            .get_candidate(
                transaction,
                caller,
                json!({ "space_id": space.as_str(), "candidate_id": candidate_id }),
            )
            .await;
        match observed {
            SpokeResult::Ok(MemoryStage::Ready(body)) => {
                let revision = body
                    .get("candidate")
                    .and_then(|candidate| candidate.get("revision"))
                    .and_then(Value::as_u64);
                match revision {
                    Some(revision) => Some(revision),
                    None => {
                        return retryable_internal("the candidate body carries no integer revision")
                    }
                }
            }
            SpokeResult::Ok(stage) => {
                return retryable_internal(format!(
                    "candidate read answered an unexpected stage: {stage:?}"
                ))
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
    let revision = observed_revision.unwrap_or(1);
    let expected_revision = if consumed {
        revision.saturating_sub(1).max(1)
    } else {
        revision
    };
    let decision = match serde_json::to_value(decision) {
        Ok(decision) => decision,
        Err(error) => {
            return retryable_internal(format!("the decision could not be rendered: {error}"))
        }
    };
    adapter
        .review_candidate(
            transaction,
            caller,
            json!({
                "space_id": space.as_str(),
                "candidate_id": candidate_id,
                "decision": decision,
                "expected_revision": expected_revision,
                "idempotency_key": idempotency_key,
            }),
        )
        .await
}

impl Mind {
    /// The effective access mode this handle's underlying SQLite connection serves under.
    pub fn access_mode(&self) -> mindcore_sqlite::AccessMode {
        self.connection.access_mode()
    }

    /// Fails fast with `READ_ONLY_SECONDARY` (`retry_class: "retryable"`) before touching SQLite
    /// when this handle cannot perform SQLite writes ([`mindcore_sqlite::AccessMode::ReadOnly`]).
    /// Both `ReadWrite` and `SharedSqlite` are permitted for pure SQLite atomic writes.
    pub(crate) fn ensure_sqlite_writable(&self) -> SpokeResult<()> {
        if self.connection.access_mode() == mindcore_sqlite::AccessMode::ReadOnly {
            return crate::spoke::reject::read_only_secondary();
        }
        SpokeResult::Ok(())
    }

    /// Fails fast with `READ_ONLY_SECONDARY` (`retry_class: "retryable"`) before touching bare-Git,
    /// projection files, or multi-step `ingest` state unless this handle owns the exclusive writer
    /// lock ([`mindcore_sqlite::AccessMode::ReadWrite`]).
    pub(crate) fn ensure_writable(&self) -> SpokeResult<()> {
        if self.connection.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return crate::spoke::reject::read_only_secondary();
        }
        SpokeResult::Ok(())
    }

    /// Guards every staged-settlement mutation (`review`, `review_with_receipt`,
    /// `dismiss_candidate`, `update_record`, `delete_record`): when no external publisher is
    /// bound, pure-SQLite atomic settlement runs under both `ReadWrite` and `SharedSqlite`; when
    /// a publisher is bound, two-phase file projection stays exclusive `ReadWrite`-only.
    fn ensure_settle_writable(&self) -> (SpokeResult<()>, PublishMode) {
        if self.publisher.is_none() {
            (self.ensure_sqlite_writable(), PublishMode::PureSqliteFresh)
        } else {
            (self.ensure_writable(), PublishMode::RequirePublisher)
        }
    }

    /// Open the Mind `mind_id` for `caller`: one call to `minds::get` under the caller's live
    /// grants. A Mind the caller cannot see answers the registry's own `NotFound`; a frozen
    /// Mind opens.
    pub async fn open(store: &MindStore, caller: &CallerId, mind_id: &MindId) -> SpokeResult<Self> {
        match crate::minds::get(store, caller, mind_id).await {
            SpokeResult::Ok(row) => SpokeResult::Ok(Mind {
                connection: store.connection(),
                caller: caller.clone(),
                row,
                adapter: MemoryAdapter::new(false),
                publisher: None,
                frame: None,
                providers: crate::MindProviders::default(),
                services: store.host_services().clone(),
                scoped: None,
                port: None,
                ingest: None,
                ingest_state: crate::ingest::IngestState::default(),
                adoption: None,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Open a Mind bound to the host-authenticated principal and its tenant repositories.
    /// Frame grant expiry uses the trusted system clock at each operation, not caller time.
    pub async fn open_authenticated(
        store: &MindStore,
        principal: Principal,
        mind_id: &str,
        repos: &Arc<crate::spoke::entry::TenantRepos>,
    ) -> SpokeResult<Self> {
        Self::open_authenticated_with_clock(
            store,
            principal,
            mind_id,
            repos,
            Arc::new(mindcore_spi::frame::SystemFrameClock),
        )
        .await
    }

    /// Open with a trusted host clock queried for each frame authorization operation.
    /// The host must not supply a clock controlled by the frame caller.
    pub async fn open_authenticated_with_clock(
        store: &MindStore,
        principal: Principal,
        mind_id: &str,
        repos: &Arc<crate::spoke::entry::TenantRepos>,
        clock: Arc<dyn mindcore_spi::frame::FrameClock>,
    ) -> SpokeResult<Self> {
        // One authority for the whole handle: the store it opened and the cache it serves must
        // name the same composition, or the frame and the port would run on another host than the
        // provider calls. A mismatch never builds a handle.
        if let SpokeResult::Reject(reject) =
            crate::spoke::ensure_same_composition(store.host_services(), repos.services())
        {
            return SpokeResult::Reject(reject);
        }
        let composition = match FrameComposition::for_authenticated_principal_with_clock(
            principal.clone(),
            repos,
            clock,
        )
        .await
        {
            SpokeResult::Ok(composition) => composition,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut store_lease = match store.connection().acquire().await {
            Ok(lease) => lease,
            Err(_) => {
                return reject(
                    SpokeRejectCode::InternalError,
                    "knowledge storage is unavailable",
                    "retryable",
                )
            }
        };
        let store_path: Result<String, _> =
            sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
                .fetch_one(&mut *store_lease)
                .await;
        drop(store_lease);
        let mut authority_lease = match composition.authority().connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => {
                return reject(
                    SpokeRejectCode::InternalError,
                    "knowledge storage is unavailable",
                    "retryable",
                )
            }
        };
        let authority_path: Result<String, _> =
            sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
                .fetch_one(&mut *authority_lease)
                .await;
        drop(authority_lease);
        let (store_path, authority_path) = match (store_path, authority_path) {
            (Ok(store_path), Ok(authority_path)) => (store_path, authority_path),
            _ => {
                return reject(
                    SpokeRejectCode::InternalError,
                    "knowledge storage is unavailable",
                    "retryable",
                )
            }
        };
        if store_path.is_empty()
            || !matches!((std::fs::canonicalize(store_path), std::fs::canonicalize(authority_path)), (Ok(store), Ok(authority)) if store == authority)
        {
            return SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                message: "knowledge scope not authorized".into(),
                details: None,
            });
        }
        let caller = CallerId::new(principal.principal_id.as_str());
        let mut mind = match Self::open(store, &caller, &MindId::new(mind_id)).await {
            SpokeResult::Ok(mind) => mind,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let authorities = Arc::clone(repos.authorities());
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let port = crate::knowledge_port(&authorities, repos, &routed);
        mind.frame = Some(Arc::new(composition));
        mind.port = Some(port);
        SpokeResult::Ok(mind)
    }
    /// Publish journaled file targets into the host's medium.
    ///
    /// The closure returns `Ok(())` only after every target's exact bytes are durable. It runs
    /// while the handle holds the store's one connection, so it must not touch the store.
    ///
    /// The publisher is required by `create_record`, `promote_record` and multi-step `ingest`;
    /// without one, `review`, `review_with_receipt`, `dismiss_candidate`, `update_record` and
    /// `delete_record` settle fresh work atomically inside SQLite (including under
    /// `SharedSqlite`), while retained unsettled receipts from a prior publisher-bound run still
    /// refuse `OUTCOME_UNCERTAIN`. A `Ready` answer (`capture` always, a no-op `promote_record`,
    /// or a replay) publishes nothing and needs no publisher.
    /// `journal_dir(root)` is the crate's own publisher; it honours each target's `prior` digest as
    /// a compare-and-swap, so a recovery cannot republish bytes a newer projection replaced.
    #[must_use]
    pub fn with_journal_publisher(
        mut self,
        publish: impl Fn(&[Value]) -> Result<(), SpiError> + Send + Sync + 'static,
    ) -> Self {
        self.publisher = Some(Arc::new(publish));
        self
    }

    /// The providers `deliberate` reasons with: the host's own embedder, reasoner,
    /// settlement policy and lens. The handle never invents them; `deliberate`
    /// without a reasoner is refused with the workflow's own unavailability.
    ///
    /// Providers carry no execution seams: the handle keeps the ones its store
    /// carried at [`Mind::open`] or [`Mind::with_host_services`] installed, so
    /// attaching providers never changes the composition the host chose.
    #[must_use]
    pub fn with_providers(mut self, providers: crate::MindProviders) -> Self {
        self.providers = providers;
        self
    }

    /// Attach a System One decision-model [`mindcore_spi::Judge`] capability to this handle.
    #[must_use]
    pub fn with_judge(mut self, judge: Arc<dyn mindcore_spi::Judge>) -> Self {
        self.providers.judge = Some(judge);
        self
    }

    /// Compose the host's timer and worker seams for this handle: the same value
    /// every workflow call, its nested provider calls and its tools run on.
    ///
    /// A handle opened without an authenticated frame or knowledge port has no component that
    /// outlives this value, so the override aligns it. An authenticated handle retains a frame and
    /// a port over the cache it was opened from; realigning those from here is impossible, so the
    /// override is refused rather than mixing two compositions inside one handle.
    pub fn with_host_services(
        mut self,
        services: mindcore_spi::HostServices,
    ) -> Result<Self, SpokeReject> {
        if self.services.same_composition(&services) {
            return Ok(self);
        }
        if self.frame.is_some() || self.port.is_some() {
            return Err(SpokeReject {
                code: SpokeRejectCode::InternalError,
                message: "this handle cannot realign an authenticated composition".into(),
                details: None,
            });
        }
        self.services = services;
        Ok(self)
    }

    /// One production run's extractor, reviewer and settlement policy. A run whose work is
    /// unfinished refuses before its first model call when these are absent or name another
    /// implementation than the journaled manifest did.
    #[must_use]
    pub fn with_ingest_providers(mut self, providers: crate::ingest::IngestProviders) -> Self {
        self.ingest = Some(providers);
        self
    }

    /// The role bindings this handle carries, when the host bound them.
    /// The execution seams this handle composes, for the in-crate caller that must hand them to
    /// the work it starts.
    pub(crate) fn host_services(&self) -> &HostServices {
        &self.services
    }

    pub(crate) fn ingest_providers(&self) -> Option<&crate::ingest::IngestProviders> {
        self.ingest.as_ref()
    }

    pub(crate) fn judge(&self) -> Option<Arc<dyn mindcore_spi::Judge>> {
        self.providers.judge.clone()
    }

    /// The one memory adapter composition every in-process memory operation reuses.
    pub(crate) fn memory_adapter(&self) -> &MemoryAdapter {
        &self.adapter
    }

    /// The authenticated caller as the adapter's wire principal.
    pub(crate) fn caller_principal(&self) -> Principal {
        principal(&self.caller)
    }

    /// Whether this handle can publish a journaled settlement; `review` refuses without one.
    pub(crate) fn has_journal_publisher(&self) -> bool {
        self.publisher.is_some()
    }

    /// The session's scoped knowledge entry: the host constructs one instance and hands the same
    /// `Arc` to the SPOKE face and to this handle, so both forms delegate to one implementation.
    #[must_use]
    pub fn with_scoped_knowledge(mut self, scoped: Arc<ScopedKnowledge>) -> Self {
        self.scoped = Some(scoped);
        self
    }

    /// Bind the host-configured shared adoption source this handle adopts from.
    ///
    /// The route describes the source only: the destination of every call is the collection this
    /// Mind registered, resolved inside the call's transaction. A handle without a route refuses
    /// every adoption with the fixed `NOT_AUTHORIZED` before any read, and no request value ever
    /// selects, overrides or replaces the route.
    #[must_use]
    pub fn with_adoption_route(mut self, route: crate::AdoptionRoute) -> Self {
        self.adoption = Some(route);
        self
    }

    /// Adopt one shared knowledge entry into this Mind through the existing adoption port.
    ///
    /// Composition over [`crate::adoption::AdoptionService`], not a second copy path: the call's
    /// request's `source_scope_id` is compared for equality with the handle's configured route and
    /// its `destination_scope_id` with this Mind; a mismatch is the fixed `NOT_AUTHORIZED` below
    /// and the request is never rewritten. The service then runs the one immediate-write
    /// transaction that covers the grant check, destination resolution, retirement-chain
    /// resolution, destination read and create-only write. Source identity, the adoption anchor,
    /// the retirement terminal and the occupancy rules are the port's own; nothing here re-derives
    /// them.
    ///
    /// A handle without the authenticated composition or without a bound route answers the one
    /// fixed `NOT_AUTHORIZED`. A request naming another source or another destination is answered
    /// here with that same fixed `NOT_AUTHORIZED` before dispatch — including the mismatched-source
    /// case the direct port alone answers `NOT_FOUND` — so the caller learns nothing about the
    /// route; every other refusal is the port's own.
    pub async fn adopt(
        &self,
        request: &spoke_schemas::KnowledgeAdoptRequest,
    ) -> SpokeResult<spoke_schemas::KnowledgeAdoptResponse> {
        match self.adopt_with_receipt(request).await {
            SpokeResult::Ok(outcome) => SpokeResult::Ok(outcome.response),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The live admission every adoption passes, before any request field is judged.
    ///
    /// The Native Shell write boundary calls this ahead of validating or decoding its request, so
    /// a handle whose live grant is gone, a handle without the authenticated composition and a
    /// client opened without the host's adoption route all answer the one fixed `NOT_AUTHORIZED`
    /// whatever the request carries. Nothing is cached: [`Self::adopt_with_receipt`] runs the same
    /// admission again and the adoption transaction re-authorizes the grant, so this call only
    /// decides which refusal wins.
    pub async fn admit_adoption(&self) -> SpokeResult<()> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        match self.adoption_admission().await {
            SpokeResult::Ok(_) => SpokeResult::Ok(()),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// [`Self::admit_adoption`] with the context its caller's transaction needs. The live grant is
    /// read before any request field is judged: a revoked handle can probe neither a bound route
    /// nor the key it named.
    async fn adoption_admission(
        &self,
    ) -> SpokeResult<(
        crate::AdoptionRoute,
        Arc<MindKnowledgePort>,
        Scope,
        Principal,
    )> {
        let Some(route) = self.adoption.clone() else {
            return not_authorized();
        };
        let Some(port) = self.knowledge_port() else {
            return not_authorized();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let Some(frame) = self.frame.as_ref() else {
            return not_authorized();
        };
        if let SpokeResult::Reject(reject) = port.batch_context(&scope).await {
            return SpokeResult::Reject(reject);
        }
        SpokeResult::Ok((route, Arc::clone(port), scope, frame.principal().clone()))
    }

    /// [`Self::adopt`] answering the receipt its write transaction committed: the adoption port
    /// already files one per adopted copy, and a repeated key answers the row that receipt holds.
    /// The replay flag is the port's own classification, so a copy written here is never reported
    /// as a replay and a replay never re-writes the destination.
    ///
    /// The live admission runs before any request field is inspected, so a revoked handle answers
    /// the one fixed `NOT_AUTHORIZED` without learning whether a route is bound or what the request
    /// named. The caller key is then judged before the adoption transaction opens, so an empty,
    /// over-128-byte or control-carrying key answers `INVALID_INPUT` and adopts nothing.
    pub async fn adopt_with_receipt(
        &self,
        request: &spoke_schemas::KnowledgeAdoptRequest,
    ) -> SpokeResult<MemoryWriteOutcome<spoke_schemas::KnowledgeAdoptResponse>> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let (route, port, scope, principal) = match self.adoption_admission().await {
            SpokeResult::Ok(admission) => admission,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The caller key is judged before the adoption transaction opens, so a bad key adopts
        // nothing.
        if let SpokeResult::Reject(reject) =
            validate_idempotency_key(request.idempotency_key.as_str())
        {
            return SpokeResult::Reject(reject);
        }
        if request.destination_scope_id.as_str() != self.row.id.as_str() {
            return not_authorized();
        }
        if request.source_scope_id.as_str() != route.scope_id {
            return not_authorized();
        }
        let service = crate::adoption::AdoptionService::new(Arc::clone(port.authorities()), route);
        match service
            .adopt_with_receipt(&principal, &scope, request)
            .await
        {
            SpokeResult::Ok((response, receipt, replayed)) => SpokeResult::Ok(MemoryWriteOutcome {
                response,
                receipt,
                replayed,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Write one UTF-8 source document into this Mind's registered collection through the existing
    /// document gate.
    ///
    /// The source is shaped exactly as [`Mind::import_documents`] shapes a batch item — the reserved
    /// `spec.` label checked, the exact text carried in the canonical source envelope — and then
    /// reaches the same single-put gate on the split the retained port holds. A create with no
    /// `expected_base_revision` cannot replace an occupied id; a named base must be the live
    /// version. The answer is the gate's, `entry.extensions.mindcore.write_receipt` included, so a
    /// replay resolves from the receipt the request id already holds.
    ///
    /// A handle without the authenticated composition, or one whose live grant is gone, answers the
    /// fixed `NOT_AUTHORIZED` before the source is interpreted.
    pub async fn write_document(
        &self,
        document: &crate::ingest::SourceDocument,
        expected_base_revision: Option<u64>,
        request_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        match self
            .write_document_with_receipt(document, expected_base_revision, request_id)
            .await
        {
            SpokeResult::Ok((entry, _)) => SpokeResult::Ok(entry),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// [`Self::write_document`] carrying whether this call replayed a persisted receipt instead of
    /// writing. The flag is the gate's own: the call that wrote the receipt reports `false`, and a
    /// repeat whose terminal receipt already stood on arrival reports `true`, so no answer is
    /// attributed from a second lookup.
    ///
    /// The caller key is judged first: an empty, over-128-byte or control-carrying key refuses
    /// `INVALID_INPUT` before the grant read opens a transaction, so a refused key stages nothing.
    pub async fn write_document_with_receipt(
        &self,
        document: &crate::ingest::SourceDocument,
        expected_base_revision: Option<u64>,
        request_id: &str,
    ) -> SpokeResult<(KnowledgeEntry, bool)> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let Some(port) = self.knowledge_port() else {
            return not_authorized();
        };
        let Some(split) = self.documents_split() else {
            return not_authorized();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The caller key is judged before the grant read opens a transaction, so a bad key stages
        // nothing; the live grant is then read before any source byte is interpreted.
        if let SpokeResult::Reject(reject) = validate_idempotency_key(request_id) {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = port.batch_context(&scope).await {
            return SpokeResult::Reject(reject);
        }
        let violations = write_lint::lint_document(&document.bytes);
        if !violations.is_empty() {
            return write_lint_failed(violations);
        }
        let item = match crate::ingest::source_item(document, expected_base_revision) {
            SpokeResult::Ok(item) => item,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let (entry, replayed) = match crate::spoke::entry::batch::document_with_replay(
            split, &scope, &item, request_id, None,
        )
        .await
        {
            SpokeResult::Ok(written) => written,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if !replayed {
            self.auto_fill_documents(&entry.entry_id).await;
        }
        SpokeResult::Ok((entry, replayed))
    }

    /// The entry in the Mind's collection that holds its current judgment, as the row named it
    /// at open.
    pub fn carrier_entry_id(&self) -> &str {
        &self.row.carrier_entry_id
    }

    /// The registry row `open` resolved, as it was at open.
    pub fn row(&self) -> &MindRow {
        &self.row
    }

    /// The wire body of one capture with this Mind's id as `space_id`: `capture` sends it to the
    /// adapter and `absorb` to the workflow engine, so subject, placement, idempotency and
    /// source-anchor shape cannot drift between the two paths. Both hand over this exact body:
    /// the receipt key is digested over it, so members only the wire body can carry — a
    /// `content.structured: null` the typed request drops — still distinguish two bodies.
    fn capture_request(&self, capture: &Capture<'_>) -> Value {
        let mut request = json!({
            "space_id": self.row.id.as_str(),
            "subject_id": capture.subject,
            "capture_scope": match capture.context {
                Some(context) => json!({ "visibility": "context", "context_id": context }),
                None => json!({ "visibility": "shared" }),
            },
            "content": capture.content,
            "idempotency_key": capture.idempotency_key,
        });
        let object = request.as_object_mut().expect("the request is an object");
        if let Some(kind_hint) = capture.kind_hint {
            object.insert("kind_hint".to_string(), json!(kind_hint));
        }
        if let Some(occurred_at) = capture.occurred_at {
            object.insert("occurred_at".to_string(), json!(occurred_at));
        }
        if let Some(extensions) = capture.extensions {
            object.insert("extensions".to_string(), extensions.clone());
        }
        request
    }

    /// The wire body of one recall with this Mind's id as `space_id`, shared by `recall` and
    /// `recall_context` for the same reason.
    fn recall_request(&self, recall: &Recall<'_>) -> Value {
        let mut budget = Map::new();
        budget.insert("max_items".to_string(), json!(recall.max_items));
        if let Some(max_bytes) = recall.max_bytes {
            budget.insert("max_bytes".to_string(), json!(max_bytes));
        }
        let mut request = json!({
            "space_id": self.row.id.as_str(),
            "subject_id": recall.subject,
            "selection": recall.selection,
            "budget": Value::Object(budget),
        });
        let object = request.as_object_mut().expect("the request is an object");
        if let Some(query) = recall.query {
            object.insert("query".to_string(), json!(query));
        }
        if let Some(cursor) = recall.cursor {
            object.insert("cursor".to_string(), json!(cursor));
        }
        request
    }

    /// The workflow binding these facade calls compose: the handle's connection and carrier
    /// collection, plus the host's publisher and composition when one was set. No workflow state is
    /// cached on the handle.
    fn workflow_binding(&self) -> MemoryWorkflowBinding {
        let binding = MemoryWorkflowBinding::new(self.connection.clone(), false)
            .with_carrier_collection(
                self.row.id.as_str(),
                &self.row.knowledge.collection,
                &self.row.carrier_entry_id,
            )
            .with_host_services(self.services.clone());
        match &self.publisher {
            Some(publisher) => {
                let publisher = Arc::clone(publisher);
                binding.with_publisher(move |targets| publisher(targets))
            }
            None => binding,
        }
    }

    /// Read-only Write Lint precheck: runs the pure engine over the request and, for a cognition
    /// record, checks every cited evidence id exists in this Mind and is live-readable by the
    /// caller. It writes nothing.
    pub async fn lint_write(
        &self,
        request: WriteLintRequest,
    ) -> SpokeResult<mindcore_base::write_lint::WriteLintReport> {
        let violations = match request {
            WriteLintRequest::Memory {
                subject: _,
                context: _,
                content,
                extensions,
            } => write_lint::lint_memory(&content, extensions.as_ref()),
            WriteLintRequest::Knowledge { entry } => write_lint::lint_knowledge(&entry),
            WriteLintRequest::Document { text } => write_lint::lint_document(&text),
            WriteLintRequest::Cognition { record } => {
                let mut violations = write_lint::lint_cognition_record(&record);
                if violations.is_empty() {
                    if let SpokeResult::Reject(reject) =
                        spoke_operations::validate_cognition_record(&record)
                    {
                        return SpokeResult::Reject(reject);
                    }
                }
                let cited = write_lint::cited_evidence(&record);
                if !cited.is_empty() {
                    let mut lease = match self.connection.acquire().await {
                        Ok(lease) => lease,
                        Err(_) => return retryable_internal("mind storage is unavailable"),
                    };
                    let mut guard =
                        match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
                            Ok(guard) => guard,
                            Err(error) => {
                                return retryable_internal(format!(
                                    "write lint transaction could not begin: {error}"
                                ))
                            }
                        };
                    let evidence = self.evidence_violations(&mut guard, &cited).await;
                    let _ = guard.rollback().await;
                    match evidence {
                        SpokeResult::Ok(evidence) => violations.extend(evidence),
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    }
                }
                violations
            }
        };
        SpokeResult::Ok(mindcore_base::write_lint::WriteLintReport::from_violations(
            violations,
        ))
    }

    /// The evidence violations for a cognition record over one open transaction: a missing
    /// evidence id and one the caller cannot live-read produce the same violation. Storage and
    /// decoding failures are not evidence answers and propagate as their own error.
    async fn evidence_violations(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        cited: &[CitedEvidence],
    ) -> SpokeResult<Vec<WriteLintViolation>> {
        let mut memory_ids = Vec::new();
        let mut knowledge_ids = Vec::new();
        for evidence in cited {
            match evidence.kind.as_str() {
                "memory_record" => memory_ids.push(evidence.id.clone()),
                "knowledge_entry" | "document" => knowledge_ids.push(evidence.id.clone()),
                _ => {}
            }
        }
        let memory_bodies = if memory_ids.is_empty() {
            Vec::new()
        } else {
            match self
                .adapter
                .get_records(
                    tx,
                    &principal(&self.caller),
                    self.row.id.as_str(),
                    &memory_ids,
                )
                .await
            {
                SpokeResult::Ok(answers) => answers,
                SpokeResult::Reject(reject)
                    if matches!(
                        reject.code,
                        SpokeRejectCode::NotFound
                            | SpokeRejectCode::NotAuthorized
                            | SpokeRejectCode::GrantRevoked
                    ) =>
                {
                    vec![None; memory_ids.len()]
                }
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        let knowledge_readable = if knowledge_ids.is_empty() {
            false
        } else {
            match self
                .adapter
                .require_space_grants(
                    tx,
                    &principal(&self.caller),
                    self.row.id.as_str(),
                    &["knowledge_read"],
                )
                .await
            {
                Ok(()) => true,
                Err(SpiError::Settlement(reject))
                    if matches!(
                        reject.code,
                        SpokeRejectCode::NotFound
                            | SpokeRejectCode::NotAuthorized
                            | SpokeRejectCode::GrantRevoked
                    ) =>
                {
                    false
                }
                Err(error) => return SpokeResult::Reject(workflow_reject(error)),
            }
        };
        let mut knowledge_bodies = Vec::with_capacity(knowledge_ids.len());
        if knowledge_readable {
            for id in &knowledge_ids {
                match read_entry(tx, &self.row.knowledge.collection, id).await {
                    SpokeResult::Ok(_) => knowledge_bodies.push(true),
                    SpokeResult::Reject(reject)
                        if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
                    {
                        knowledge_bodies.push(false);
                    }
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
        } else {
            knowledge_bodies.resize(knowledge_ids.len(), false);
        }
        let mut out = Vec::new();
        for evidence in cited {
            let readable = match evidence.kind.as_str() {
                "memory_record" => memory_ids
                    .iter()
                    .position(|id| id == &evidence.id)
                    .and_then(|index| memory_bodies.get(index))
                    .is_some_and(Option::is_some),
                "knowledge_entry" | "document" => knowledge_ids
                    .iter()
                    .position(|id| id == &evidence.id)
                    .and_then(|index| knowledge_bodies.get(index))
                    .copied()
                    .unwrap_or(false),
                _ => false,
            };
            if !readable {
                out.push(write_lint::evidence_unavailable_violation(evidence));
            }
        }
        SpokeResult::Ok(out)
    }

    /// Append one validated cognition record under live `knowledge_write`: idempotency key and
    /// receipt replay, Write Lint, record validation, cited-evidence existence and live read
    /// check, then `append_cognition` and the committed receipt in one `BEGIN IMMEDIATE`
    /// transaction. Any refusal leaves the store unchanged.
    pub async fn cognition_append(
        &self,
        request: CognitionAppendRequest,
    ) -> SpokeResult<CognitionAppendOutcome> {
        self.cognition_append_inner(request, None).await
    }

    async fn cognition_append_consolidated(
        &self,
        request: CognitionAppendRequest,
        write: &ConsolidateWriteGuard<'_>,
    ) -> SpokeResult<CognitionAppendOutcome> {
        self.cognition_append_inner(request, Some(write)).await
    }

    async fn cognition_append_inner(
        &self,
        request: CognitionAppendRequest,
        consolidate: Option<&ConsolidateWriteGuard<'_>>,
    ) -> SpokeResult<CognitionAppendOutcome> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = validate_idempotency_key(&request.idempotency_key) {
            return SpokeResult::Reject(reject);
        }
        let digest = match cognition_append_digest(
            self.row.id.as_str(),
            &request.record,
            request.expected_carrier_revision,
        ) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "cognition append transaction could not begin: {error}"
                ))
            }
        };
        if let Err(error) = self
            .adapter
            .require_space_grants(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["knowledge_write"],
            )
            .await
        {
            let _ = guard.rollback().await;
            return match error {
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("cognition append admission failed: {other}")),
            };
        }
        match probe_knowledge_receipt(
            &mut guard,
            &self.row.id,
            &self.caller,
            COGNITION_APPEND_OPERATION,
            &request.idempotency_key,
            &digest,
        )
        .await
        {
            SpokeResult::Ok(Some((result, receipt))) => {
                let _ = guard.rollback().await;
                return cognition_replay_outcome(result, receipt);
            }
            SpokeResult::Ok(None) => {}
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        if let Some(write) = consolidate {
            if let SpokeResult::Reject(reject) =
                self.revalidate_consolidate_write(&mut guard, write).await
            {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        let mut violations = write_lint::lint_cognition_record(&request.record);
        if !violations.is_empty() {
            let _ = guard.rollback().await;
            return write_lint_failed(violations);
        }
        if let SpokeResult::Reject(reject) =
            spoke_operations::validate_cognition_record(&request.record)
        {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(reject);
        }
        let cited = write_lint::cited_evidence(&request.record);
        if !cited.is_empty() {
            violations = match self.evidence_violations(&mut guard, &cited).await {
                SpokeResult::Ok(violations) => violations,
                SpokeResult::Reject(reject) => {
                    let _ = guard.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
            if !violations.is_empty() {
                let _ = guard.rollback().await;
                return write_lint_failed(violations);
            }
        }
        let header = match read_carrier_header(
            &mut **guard,
            &self.row.knowledge.collection,
            &self.row.carrier_entry_id,
        )
        .await
        {
            SpokeResult::Ok(header) => header,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let append_seq = header.head_seq.map_or(1, |head| head + 1);
        let assigned = match append_cognition(
            &mut guard,
            &self.row.knowledge.collection,
            &self.row.carrier_entry_id,
            request.expected_carrier_revision,
            &request.record,
        )
        .await
        {
            SpokeResult::Ok(assigned) => assigned,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let record_id = request
            .record
            .get("record_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let now = Utc::now();
        let receipt = ReviewReceiptIr {
            receipt_id: mint("rct"),
            space_id: self.row.id.as_str().to_owned(),
            requester: self.caller.as_str().to_owned(),
            operation: COGNITION_APPEND_OPERATION.to_owned(),
            idempotency_key: Some(request.idempotency_key.clone()),
            payload_digest: digest,
            created_at: stamp(now),
            state: ReceiptState::Committed {
                completed_at: stamp(now),
                result: json!({
                    "record_id": record_id,
                    "carrier_revision": assigned,
                    "append_seq": append_seq,
                }),
            },
            extensions: Map::new(),
        };
        let inserted =
            LocalExecutor::run(SqliteMemoryRepository.insert_receipt(&mut *guard, &receipt, None));
        if let Err(error) = inserted {
            let _ = guard.rollback().await;
            return retryable_internal(format!(
                "the cognition append receipt could not be recorded: {error}"
            ));
        }
        if let Err(error) = guard.commit().await {
            return uncertain(format!(
                "cognition append committed an unknown outcome: {error}"
            ));
        }
        SpokeResult::Ok(CognitionAppendOutcome {
            record_id,
            carrier_revision: assigned,
            append_seq: append_seq.max(1) as u64,
            receipt: MemoryWriteReceipt::of(receipt),
            replayed: false,
        })
    }

    /// Capture one memory into this Mind: the adapter's `capture` over one immediate-write
    /// transaction, with the Mind's id as `space_id`.
    pub async fn capture(&self, capture: &Capture<'_>) -> SpokeResult<MemoryCaptureResponse> {
        match self.capture_with_receipt(capture).await {
            SpokeResult::Ok(outcome) => SpokeResult::Ok(outcome.response),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// [`Self::capture`] answering the receipt it committed: the adapter's own subject and
    /// placement admission runs inside the same immediate-write transaction, and the returned
    /// receipt is read from that transaction's row before it commits. A fresh write, a replay, a
    /// classification that produced no candidate and a subject-less capture all answer the same
    /// way, so no answer is followed by a lookup that could refuse it.
    ///
    /// The caller key is judged first: an empty, over-128-byte or control-carrying key refuses
    /// `INVALID_INPUT` before any transaction opens, so a refused capture settles nothing.
    pub async fn capture_with_receipt(
        &self,
        capture: &Capture<'_>,
    ) -> SpokeResult<MemoryWriteOutcome<MemoryCaptureResponse>> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = validate_idempotency_key(capture.idempotency_key) {
            return SpokeResult::Reject(reject);
        }
        let violations = write_lint::lint_memory(capture.content, capture.extensions);
        if !violations.is_empty() {
            return write_lint_failed(violations);
        }
        let request = self.capture_request(capture);
        let key = ReceiptKey {
            space: SpaceId::new(self.row.id.as_str()),
            requester: self.caller.clone(),
            operation: "memory.capture".to_owned(),
            idempotency_key: capture.idempotency_key.to_owned(),
        };

        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!("capture transaction could not begin: {error}"))
            }
        };
        let stage = self
            .adapter
            .capture_with_replay(&mut guard, &principal(&self.caller), request)
            .await;
        let (body, replayed) = match stage {
            SpokeResult::Ok((MemoryStage::Ready(body), replayed)) => (body, replayed),
            SpokeResult::Ok((unexpected, _)) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "the adapter answered an unexpected stage: {unexpected:?}"
                ));
            }
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let receipt = match retained_receipt(&mut guard, &key).await {
            SpokeResult::Ok(receipt) => receipt,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let Err(error) = guard.commit().await {
            return uncertain(format!("capture committed an unknown outcome: {error}"));
        }
        match serde_json::from_value(body) {
            Ok(response) => SpokeResult::Ok(MemoryWriteOutcome {
                response,
                receipt: MemoryWriteReceipt::of(receipt),
                replayed,
            }),
            Err(error) => uncertain(format!(
                "the adapter's committed response does not match its schema: {error}"
            )),
        }
    }

    /// Recall this Mind's live records: the adapter's `recall` over one read transaction,
    /// rolled back after the read.
    pub async fn recall(&self, recall: &Recall<'_>) -> SpokeResult<MemoryRecallResponse> {
        let request = self.recall_request(recall);

        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!("recall transaction could not begin: {error}"))
            }
        };
        let stage = self
            .adapter
            .recall(&mut guard, &principal(&self.caller), request)
            .await;
        let _ = guard.rollback().await;
        ready(stage)
    }

    /// Pack a context pack for this Mind: `SpiMindWorkflows::recall_context` over the same
    /// `MemoryRecallRequest` `recall` sends, with the Mind's id as `space_id`, the handle's
    /// caller as principal and the host's providers. Ranking follows what the host bound:
    /// without an embedder the workflow's lexical path ranks the page; with an embedder the
    /// embedder alone hybrid-ranks it and the workflow never calls a `Reasoner`. Provider work
    /// runs outside any transaction and the release revalidates the page and knowledge set it
    /// planned over.
    ///
    /// The Knowledge slot is read page by page under the default plan, so a collection past the
    /// bounded list's 512 rows is packed without being materialized.
    pub async fn recall_context(
        &self,
        recall: &Recall<'_>,
        max_tokens: NonZeroUsize,
    ) -> SpokeResult<ContextPack> {
        self.recall_context_with_plan(recall, max_tokens, &KnowledgeReadPlan::default())
            .await
    }

    /// [`Self::recall_context`] under an explicit bounded Knowledge plan: `page_size` rows per
    /// release page step and, when the caller continues an earlier read, the opaque `kp1.` cursor
    /// a `knowledge_list_page` answered. A cursor this handle's admitted read did not issue — or
    /// one whose snapshot moved — answers `CURSOR_INVALID`; a bare handle has no cursor identity
    /// and answers `NOT_AUTHORIZED`.
    pub async fn recall_context_with_plan(
        &self,
        recall: &Recall<'_>,
        max_tokens: NonZeroUsize,
        plan: &KnowledgeReadPlan,
    ) -> SpokeResult<ContextPack> {
        let request: MemoryRecallRequest =
            match decode_request(&self.recall_request(recall), "memory.recall request") {
                SpokeResult::Ok(request) => request,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        // The pack's Knowledge slot reads under the same admitted scope `knowledge_list_page`
        // does, so the two share one disclosure set, predicate digest and cursor grammar. A bare
        // handle has no admitted viewpoint and keeps the viewpoint-free read.
        let mut binding = self.workflow_binding();
        if self.frame.is_some() {
            match self.disclosure_scope() {
                SpokeResult::Ok(scope) => binding = binding.with_knowledge_scope(scope),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        let workflows = SpiMindWorkflows::new(binding);
        let caps = self.providers.capabilities(&self.services);
        match workflows
            .recall_context_with_plan(&principal(&self.caller), &request, max_tokens, plan, &caps)
            .await
        {
            Ok(pack) => SpokeResult::Ok(pack),
            Err(error) => SpokeResult::Reject(workflow_reject(error)),
        }
    }

    /// Decide and settle one capture through this Mind: `SpiMindWorkflows::absorb` over the same
    /// body `capture` sends, handed over rendered so the two paths share one receipt: a `capture`
    /// then an `absorb` of the same `Capture` replay each other, and a changed body under the
    /// same key conflicts. Without a reasoner every fresh candidate stays pending and its durable
    /// decision marker records that outcome; a replay reports it again.
    ///
    /// The engine owns replay, pending and revalidation: it starts from the committed capture
    /// receipt and rechecks the revisions a decision cites plus the settlement's own admission
    /// and CAS, so a change outside those citations does not refuse it. Capture commits before
    /// any provider or policy await, so `absorb` promises no engine deadline: a stalled provider
    /// leaves the durable capture to replay rather than bounding the call.
    pub async fn absorb(&self, capture: &Capture<'_>) -> SpokeResult<Vec<AbsorbCandidateOutcome>> {
        match self.absorb_with_receipt(capture).await {
            SpokeResult::Ok(outcome) => SpokeResult::Ok(outcome.response),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// [`Self::absorb`] answering the capture receipt the same run holds, with the replay flag the
    /// capture transaction itself observed. The receipt is the committed row the workflow captured
    /// under — a fresh capture, a replay, and a capture that classified nothing all answer it —
    /// so no answer is followed by a lookup that could refuse it.
    ///
    /// The caller key is judged first, exactly as `capture` judges it, before any transaction opens.
    pub async fn absorb_with_receipt(
        &self,
        capture: &Capture<'_>,
    ) -> SpokeResult<MemoryWriteOutcome<Vec<AbsorbCandidateOutcome>>> {
        let (guard, _) = self.ensure_settle_writable();
        if let SpokeResult::Reject(reject) = guard {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = validate_idempotency_key(capture.idempotency_key) {
            return SpokeResult::Reject(reject);
        }
        let violations = write_lint::lint_memory(capture.content, capture.extensions);
        if !violations.is_empty() {
            return write_lint_failed(violations);
        }
        let body = self.capture_request(capture);
        let request: MemoryCaptureRequest = match decode_request(&body, "memory.capture request") {
            SpokeResult::Ok(request) => request,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let workflows = SpiMindWorkflows::new(self.workflow_binding());
        let caps = self.providers.capabilities(&self.services);
        match workflows
            .absorb_with_body_and_receipt(
                &principal(&self.caller),
                &body,
                &request,
                self.providers.lens.as_deref(),
                &caps,
            )
            .await
        {
            Ok((outcomes, receipt, replayed)) => SpokeResult::Ok(MemoryWriteOutcome {
                response: outcomes,
                receipt: MemoryWriteReceipt::of(receipt),
                replayed,
            }),
            Err(error) => SpokeResult::Reject(workflow_reject(error)),
        }
    }

    /// Sweep and evaluate already-pending candidates for one subject in this Mind.
    ///
    /// Uses pure-SQLite atomic settlement under `ReadWrite` and `SharedSqlite` when no external
    /// publisher is bound, stays `ReadWrite`-only when a publisher is bound, and refuses
    /// `ReadOnly` with `READ_ONLY_SECONDARY`.
    pub async fn absorb_pending(
        &self,
        request: &AbsorbPendingRequest<'_>,
    ) -> SpokeResult<AbsorbPendingReport> {
        let (guard, _) = self.ensure_settle_writable();
        if let SpokeResult::Reject(reject) = guard {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = validate_idempotency_key(request.idempotency_key) {
            return SpokeResult::Reject(reject);
        }
        let workflows = SpiMindWorkflows::new(self.workflow_binding());
        let caps = self.providers.capabilities(&self.services);
        match workflows
            .absorb_pending(
                &principal(&self.caller),
                self.row.id.as_str(),
                request,
                self.providers.lens.as_deref(),
                &caps,
            )
            .await
        {
            Ok(report) => SpokeResult::Ok(report),
            Err(error) => SpokeResult::Reject(workflow_reject(error)),
        }
    }

    /// Consolidate a subject's live Memory records into Knowledge entries and Cognition records
    /// under the caller's top-level idempotency key.
    ///
    /// Explicitly triggered: every read path stays read-only. A `ReadOnly` handle refuses
    /// `READ_ONLY_SECONDARY` for every target before any provider runs; a publisher-less
    /// `SharedSqlite` handle settles `Cognition` and refuses `Knowledge`/`Both` with
    /// `READ_ONLY_SECONDARY`; a publisher-less `ReadWrite` handle settles every target; a
    /// publisher-bound handle requires exclusive `ReadWrite`. Items settle strictly through the
    /// public `knowledge_put`, `knowledge_supersede` and `cognition_append` boundaries under
    /// deterministic per-item keys, and a same-key retry replays any committed cognition item
    /// whose Reasoner record is unchanged. A repeated key with the same request replays the
    /// committed report with zero provider calls and zero writes; the same key with another
    /// request refuses `IDEMPOTENCY_CONFLICT`.
    pub async fn consolidate(
        &self,
        request: &ConsolidateRequest<'_>,
    ) -> SpokeResult<ConsolidateReport> {
        let guard = self.consolidate_write_guard(request.target);
        if let SpokeResult::Reject(reject) = guard {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = validate_idempotency_key(request.idempotency_key) {
            return SpokeResult::Reject(reject);
        }
        if request.subject_id.trim().is_empty() {
            return reject(
                SpokeRejectCode::InvalidInput,
                "consolidate subject_id must not be empty",
                "terminal",
            );
        }
        if !(1..=256).contains(&request.max_records) {
            return reject(
                SpokeRejectCode::InvalidInput,
                "consolidate max_records must be between 1 and 256",
                "terminal",
            );
        }
        let digest = match consolidate_digest(self.row.id.as_str(), request) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // Probe the receipt and claim the in-flight lease before any provider runs.
        let space = SpaceId::new(self.row.id.as_str().to_string());
        let receipt_key = ReceiptKey {
            space: space.clone(),
            requester: self.caller.clone(),
            operation: CONSOLIDATE_OPERATION.to_owned(),
            idempotency_key: request.idempotency_key.to_owned(),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "consolidate receipt transaction could not begin: {error}"
                ))
            }
        };
        let read =
            LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *guard, &receipt_key));
        let consolidate_lease = match read {
            Ok(Some(ReceiptRead::Retained(receipt))) => {
                if receipt.payload_digest != digest {
                    let _ = guard.rollback().await;
                    return knowledge_put_conflict();
                }
                match &receipt.state {
                    ReceiptState::Committed { result, .. } => {
                        if let SpokeResult::Reject(reject) = self
                            .admit_consolidate_live(&mut guard, request.subject_id, request.context)
                            .await
                        {
                            let _ = guard.rollback().await;
                            return SpokeResult::Reject(reject);
                        }
                        let result = result.clone();
                        let _ = guard.rollback().await;
                        drop(lease);
                        let mut report: ConsolidateReport = match serde_json::from_value(result) {
                            Ok(report) => report,
                            Err(_) => {
                                return retryable_internal(
                                    "the consolidate receipt's report does not decode",
                                )
                            }
                        };
                        report.replayed = true;
                        return SpokeResult::Ok(report);
                    }
                    ReceiptState::Pending => {
                        let now = stamp(Utc::now());
                        let expires =
                            match LocalExecutor::run(SqliteMemoryRepository.receipt_lease(
                                &mut *guard,
                                &space,
                                receipt.receipt_id.as_str(),
                            )) {
                                Ok(expires) => expires,
                                Err(_) => {
                                    let _ = guard.rollback().await;
                                    return retryable_internal(
                                        "the consolidate lease could not be read",
                                    );
                                }
                            };
                        if !expires.is_some_and(|at| at <= now) {
                            let _ = guard.rollback().await;
                            return retryable_internal(
                                "the consolidation under this idempotency key is still in flight",
                            );
                        }
                        let owner_id = mint("own");
                        let claimed =
                            match LocalExecutor::run(SqliteMemoryRepository.claim_receipt_lease(
                                &mut *guard,
                                &space,
                                receipt.receipt_id.as_str(),
                                owner_id.as_str(),
                                CONSOLIDATE_LEASE_SECONDS,
                            )) {
                                Ok(claimed) => claimed,
                                Err(_) => {
                                    let _ = guard.rollback().await;
                                    return retryable_internal(
                                        "the consolidate lease could not be claimed",
                                    );
                                }
                            };
                        if !claimed {
                            let _ = guard.rollback().await;
                            return retryable_internal(
                                "the consolidation under this idempotency key is still in flight",
                            );
                        }
                        let claimed_lease = ConsolidateLease {
                            receipt_id: receipt.receipt_id.clone(),
                            owner_id,
                        };
                        if let Err(error) = guard.commit().await {
                            return retryable_internal(format!(
                                "consolidate lease claim could not commit: {error}"
                            ));
                        }
                        drop(lease);
                        claimed_lease
                    }
                    ReceiptState::Failed { error, .. } => {
                        let _ = guard.rollback().await;
                        return SpokeResult::Reject(SpokeReject {
                            code: SpokeRejectCode::try_from_str(&error.code)
                                .unwrap_or(SpokeRejectCode::InternalError),
                            message: error.message.clone(),
                            details: (!error.details.is_empty()).then(|| error.details.clone()),
                        });
                    }
                }
            }
            Ok(Some(ReceiptRead::Evicted { payload_digest, .. })) => {
                if payload_digest != digest {
                    let _ = guard.rollback().await;
                    return knowledge_put_conflict();
                }
                let _ = guard.rollback().await;
                return reject(
                    SpokeRejectCode::ReceiptExpired,
                    "the consolidate receipt under this idempotency key was reclaimed",
                    "terminal",
                );
            }
            Ok(None) => {
                let receipt_id = mint("rct");
                let owner_id = mint("own");
                let now = Utc::now();
                let pending = ReviewReceiptIr {
                    receipt_id: receipt_id.clone(),
                    space_id: self.row.id.as_str().to_owned(),
                    requester: self.caller.as_str().to_owned(),
                    operation: CONSOLIDATE_OPERATION.to_owned(),
                    idempotency_key: Some(request.idempotency_key.to_owned()),
                    payload_digest: digest.clone(),
                    created_at: stamp(now),
                    state: ReceiptState::Pending,
                    extensions: Map::new(),
                };
                let lease_row = ReceiptLease {
                    owner_id: owner_id.clone(),
                    expires_at: stamp(now + chrono::Duration::seconds(CONSOLIDATE_LEASE_SECONDS)),
                };
                let inserted = LocalExecutor::run(SqliteMemoryRepository.insert_receipt(
                    &mut *guard,
                    &pending,
                    Some(&lease_row),
                ));
                if let Err(error) = inserted {
                    let _ = guard.rollback().await;
                    return retryable_internal(format!(
                        "the consolidate lease could not be recorded: {error}"
                    ));
                }
                if let Err(error) = guard.commit().await {
                    return retryable_internal(format!(
                        "consolidate lease could not commit: {error}"
                    ));
                }
                drop(lease);
                ConsolidateLease {
                    receipt_id,
                    owner_id,
                }
            }
            Err(_) => {
                let _ = guard.rollback().await;
                return retryable_internal("the consolidate receipt could not be read");
            }
        };
        match self
            .consolidate_leased(request, &digest, &consolidate_lease)
            .await
        {
            SpokeResult::Ok(report) => SpokeResult::Ok(report),
            SpokeResult::Reject(reject) => {
                self.release_consolidate_lease(&consolidate_lease).await;
                SpokeResult::Reject(reject)
            }
        }
    }

    async fn release_consolidate_lease(&self, lease: &ConsolidateLease) {
        let Ok(mut connection) = self.connection.acquire().await else {
            return;
        };
        let Ok(mut guard) = TransactionGuard::begin(&mut connection, "BEGIN IMMEDIATE").await
        else {
            return;
        };
        let released = sqlx::query(
            "UPDATE memory_receipts SET lease_expires_at = ? \
             WHERE space_id = ? AND receipt_id = ? AND status = 'pending' AND owner_id = ?",
        )
        .bind("1970-01-01T00:00:00.000Z")
        .bind(self.row.id.as_str())
        .bind(&lease.receipt_id)
        .bind(&lease.owner_id)
        .execute(&mut **guard)
        .await;
        if released.is_ok() {
            let _ = guard.commit().await;
        } else {
            let _ = guard.rollback().await;
        }
    }

    async fn consolidate_leased(
        &self,
        request: &ConsolidateRequest<'_>,
        digest: &str,
        consolidate_lease: &ConsolidateLease,
    ) -> SpokeResult<ConsolidateReport> {
        let workflows = SpiMindWorkflows::new(self.workflow_binding());
        let caps = self.providers.capabilities(&self.services);
        let plan = match workflows
            .consolidate(
                &principal(&self.caller),
                self.row.id.as_str(),
                request,
                self.providers.lens.as_deref(),
                &caps,
            )
            .await
        {
            Ok(plan) => plan,
            Err(error) => return SpokeResult::Reject(workflow_reject(error)),
        };

        // A same-key retry may not drop a leg an earlier call already committed: the committed
        // per-item legs are a subset of the current plan's legs, or the retry fails closed.
        let mut current_legs: Vec<(usize, &'static str)> = Vec::new();
        for (index, proposal) in plan.proposals.iter().enumerate() {
            match proposal {
                ConsolidateProposal::DistillKnowledge {
                    supersedes_entry_id,
                    ..
                } => {
                    current_legs.push((index, "knowledge_put"));
                    if supersedes_entry_id.is_some() {
                        current_legs.push((index, "knowledge_supersede"));
                    }
                }
                ConsolidateProposal::AppendCognition { .. } => {
                    current_legs.push((index, "cognition_append"));
                }
                ConsolidateProposal::Escalated { .. } | ConsolidateProposal::NoChange => {}
            }
        }
        let committed_legs = match self
            .committed_consolidate_legs(request.idempotency_key)
            .await
        {
            SpokeResult::Ok(legs) => legs,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if committed_legs.iter().any(|leg| !current_legs.contains(leg)) {
            let mut refusal = refusal(
                SpokeRejectCode::IdempotencyConflict,
                "idempotency_key was used for a retry that dropped an already-committed consolidation leg",
                "terminal",
            );
            if let Some(details) = &mut refusal.details {
                details.insert(
                    "reason".to_string(),
                    Value::String("COMMITTED_LEG_MISSING".to_string()),
                );
            }
            return SpokeResult::Reject(refusal);
        }

        let mut items = Vec::with_capacity(plan.proposals.len());
        let mut settled_knowledge_ids = Vec::new();
        let mut superseded_knowledge_ids = Vec::new();
        let mut settled_cognition_ids = Vec::new();
        let mut escalations = Vec::new();
        let mut current_carrier_revision = plan.carrier_revision;
        for (index, proposal) in plan.proposals.iter().enumerate() {
            match proposal {
                ConsolidateProposal::DistillKnowledge {
                    entry,
                    cited_record_ids,
                    supersedes_entry_id,
                    expected_superseded_revision,
                } => {
                    let mut cited = Vec::with_capacity(cited_record_ids.len());
                    for record_id in cited_record_ids {
                        let Some((_, revision)) = plan
                            .record_revisions
                            .iter()
                            .find(|(known, _)| known == record_id)
                        else {
                            return reject(
                                SpokeRejectCode::RevisionConflict,
                                format!(
                                    "cited record {record_id} is missing from the snapshot revisions"
                                ),
                                "retryable",
                            );
                        };
                        cited.push((record_id.clone(), *revision));
                    }
                    let supersedes = match supersedes_entry_id {
                        Some(old_id) => {
                            expected_superseded_revision.map(|expected| (old_id.as_str(), expected))
                        }
                        None => None,
                    };
                    let write_guard = ConsolidateWriteGuard {
                        subject_id: request.subject_id,
                        context: request.context,
                        cited: &cited,
                        supersedes,
                        receipt_id: &consolidate_lease.receipt_id,
                        owner_id: &consolidate_lease.owner_id,
                    };
                    let put_key =
                        consolidate_item_key(request.idempotency_key, index, "knowledge_put");
                    let put = match self
                        .knowledge_put_consolidated(
                            entry.as_ref().clone(),
                            None,
                            &put_key,
                            &write_guard,
                        )
                        .await
                    {
                        SpokeResult::Ok(outcome) => outcome,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    let entry_id = put.entry.entry_id;
                    items.push(ConsolidateItemOutcome::KnowledgeDistilled {
                        entry_id: entry_id.clone(),
                        cited_record_ids: cited_record_ids.clone(),
                    });
                    settled_knowledge_ids.push(entry_id.clone());
                    if let Some(old_id) = supersedes_entry_id {
                        let supersede_key = consolidate_item_key(
                            request.idempotency_key,
                            index,
                            "knowledge_supersede",
                        );
                        let replayed = match self
                            .replayed_supersede_item(&supersede_key, old_id, &entry_id)
                            .await
                        {
                            SpokeResult::Ok(replayed) => replayed,
                            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                        };
                        if !replayed {
                            let Some(expected_revision) = *expected_superseded_revision else {
                                return reject(
                                    SpokeRejectCode::RevisionConflict,
                                    format!(
                                        "supersession of {old_id} carries no snapshot revision"
                                    ),
                                    "retryable",
                                );
                            };
                            match self
                                .knowledge_supersede_consolidated(
                                    old_id,
                                    expected_revision,
                                    &entry_id,
                                    &supersede_key,
                                    &write_guard,
                                )
                                .await
                            {
                                SpokeResult::Ok(_) => {}
                                SpokeResult::Reject(refused)
                                    if refused.code == SpokeRejectCode::StoredRevisionStale =>
                                {
                                    return reject(
                                        SpokeRejectCode::RevisionConflict,
                                        refused.message,
                                        "retryable",
                                    );
                                }
                                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                            }
                        }
                        items.push(ConsolidateItemOutcome::KnowledgeSuperseded {
                            entry_id: entry_id.clone(),
                            superseded_entry_id: old_id.clone(),
                            cited_record_ids: cited_record_ids.clone(),
                        });
                        superseded_knowledge_ids.push(old_id.clone());
                    }
                }
                ConsolidateProposal::AppendCognition { record, cited_ids } => {
                    let expected_carrier_revision = current_carrier_revision;
                    let mut cited = Vec::with_capacity(cited_ids.len());
                    for record_id in cited_ids {
                        if let Some((_, revision)) = plan
                            .record_revisions
                            .iter()
                            .find(|(known, _)| known == record_id)
                        {
                            cited.push((record_id.clone(), *revision));
                        }
                    }
                    let write_guard = ConsolidateWriteGuard {
                        subject_id: request.subject_id,
                        context: request.context,
                        cited: &cited,
                        supersedes: None,
                        receipt_id: &consolidate_lease.receipt_id,
                        owner_id: &consolidate_lease.owner_id,
                    };
                    let record = match serde_json::to_value(record) {
                        Ok(record) => record,
                        Err(error) => {
                            return retryable_internal(format!(
                                "the consolidation cognition record does not print: {error}"
                            ))
                        }
                    };
                    let key =
                        consolidate_item_key(request.idempotency_key, index, "cognition_append");
                    let outcome = match self.replayed_cognition_item(&key, &record).await {
                        SpokeResult::Ok(Some(outcome)) => outcome,
                        SpokeResult::Ok(None) => match self
                            .cognition_append_consolidated(
                                CognitionAppendRequest {
                                    record,
                                    expected_carrier_revision,
                                    idempotency_key: key,
                                },
                                &write_guard,
                            )
                            .await
                        {
                            SpokeResult::Ok(outcome) => outcome,
                            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                        },
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    current_carrier_revision =
                        current_carrier_revision.max(outcome.carrier_revision);
                    items.push(ConsolidateItemOutcome::CognitionAppended {
                        record_id: outcome.record_id.clone(),
                        cited_ids: cited_ids.clone(),
                    });
                    settled_cognition_ids.push(outcome.record_id);
                }
                ConsolidateProposal::Escalated { escalation } => {
                    items.push(ConsolidateItemOutcome::Escalated {
                        escalation: escalation.clone(),
                    });
                    escalations.push(escalation.clone());
                }
                ConsolidateProposal::NoChange => {
                    items.push(ConsolidateItemOutcome::NoChange);
                }
            }
        }
        let report = ConsolidateReport {
            items,
            settled_knowledge_ids,
            superseded_knowledge_ids,
            settled_cognition_ids,
            escalations,
            has_more: plan.has_more,
            replayed: false,
            next_cursor: plan.next_cursor.clone(),
        };
        let result = match serde_json::to_value(&report) {
            Ok(result) => result,
            Err(error) => {
                return retryable_internal(format!(
                    "the consolidation report does not print: {error}"
                ))
            }
        };
        let now = Utc::now();
        let receipt = ReviewReceiptIr {
            receipt_id: consolidate_lease.receipt_id.clone(),
            space_id: self.row.id.as_str().to_owned(),
            requester: self.caller.as_str().to_owned(),
            operation: CONSOLIDATE_OPERATION.to_owned(),
            idempotency_key: Some(request.idempotency_key.to_owned()),
            payload_digest: digest.to_owned(),
            created_at: stamp(now),
            state: ReceiptState::Committed {
                completed_at: stamp(now),
                result,
            },
            extensions: Map::new(),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the consolidate receipt transaction could not begin: {error}"
                ))
            }
        };
        if let SpokeResult::Reject(reject) = self
            .admit_consolidate_live(&mut guard, request.subject_id, request.context)
            .await
        {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(reject);
        }
        let updated = LocalExecutor::run(SqliteMemoryRepository.update_receipt(
            &mut *guard,
            &receipt,
            "pending",
            Some(consolidate_lease.owner_id.as_str()),
        ));
        match updated {
            Ok(true) => {}
            Ok(false) => {
                let _ = guard.rollback().await;
                return uncertain(
                    "the consolidate receipt is no longer pending under this lease owner",
                );
            }
            Err(error) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "the consolidate receipt could not be settled: {error}"
                ));
            }
        }
        let marker_space = SpaceId::new(self.row.id.as_str().to_string());
        let marker_now = stamp(now);
        for (index, escalation) in report.escalations.iter().enumerate() {
            let digest = blake3::hash(
                format!(
                    "{}|{}|{}|{index}",
                    self.row.id.as_str(),
                    request.subject_id,
                    consolidate_lease.receipt_id
                )
                .as_bytes(),
            )
            .to_hex()
            .to_string();
            let marker_id = format!("esc_con_{}", &digest[..32]);
            let existing = LocalExecutor::run(SqliteMemoryRepository.journal_intent(
                &mut *guard,
                &marker_space,
                &marker_id,
            ));
            match existing {
                Ok(Some(_)) => {}
                Ok(None) => {
                    let marker = MemoryJournalRow {
                        seq: 0,
                        receipt_id: marker_id,
                        space_id: marker_space.clone(),
                        subject_id: SubjectId::new(request.subject_id.to_string()),
                        requester: self.caller.clone(),
                        operation: CONSOLIDATE_ESCALATION_OP.to_string(),
                        idempotency_key: None,
                        state: "applied".to_string(),
                        targets: Vec::new(),
                        result: Some(json!({
                            "rationale": escalation.rationale,
                            "cited_ids": escalation.cited_ids,
                            "proposed_action": escalation.proposed_action,
                            "proposed_draft": escalation.proposed_draft,
                        })),
                        created_at: marker_now.clone(),
                        updated_at: marker_now.clone(),
                    };
                    if let Err(error) = LocalExecutor::run(
                        SqliteMemoryRepository.insert_journal_intent(&mut *guard, &marker),
                    ) {
                        let _ = guard.rollback().await;
                        return retryable_internal(format!(
                            "the consolidate escalation marker could not be written: {error}"
                        ));
                    }
                }
                Err(_) => {
                    let _ = guard.rollback().await;
                    return retryable_internal(
                        "the consolidate escalation marker could not be read",
                    );
                }
            }
        }
        if let Err(error) = guard.commit().await {
            return uncertain(format!("consolidate committed an unknown outcome: {error}"));
        }
        SpokeResult::Ok(report)
    }

    /// Pre-provider write-mode guard for one consolidation target: a bound publisher keeps the
    /// exclusive `ReadWrite` requirement; without one, `Cognition` needs only a writable SQLite
    /// connection while `Knowledge` and `Both` require exclusive `ReadWrite`, matching the public
    /// `cognition_append` and `knowledge_put`/`knowledge_supersede` guards.
    fn consolidate_write_guard(&self, target: ConsolidateTarget) -> SpokeResult<()> {
        if self.publisher.is_some() {
            return self.ensure_writable();
        }
        match target {
            ConsolidateTarget::Cognition => self.ensure_sqlite_writable(),
            ConsolidateTarget::Knowledge | ConsolidateTarget::Both => self.ensure_writable(),
        }
    }

    /// The committed cognition append one derived consolidate item key already holds, when the
    /// receipt's recorded record matches `record` (the original digest is reconstructed from the
    /// recorded `carrier_revision - 1`). A changed record answers `None` so the append path keeps
    /// failing closed with `IDEMPOTENCY_CONFLICT`.
    async fn replayed_cognition_item(
        &self,
        idempotency_key: &str,
        record: &Value,
    ) -> SpokeResult<Option<CognitionAppendOutcome>> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "cognition append receipt transaction could not begin: {error}"
                ))
            }
        };
        let key = ReceiptKey {
            space: SpaceId::new(self.row.id.as_str()),
            requester: self.caller.clone(),
            operation: COGNITION_APPEND_OPERATION.to_owned(),
            idempotency_key: idempotency_key.to_owned(),
        };
        let read = LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *guard, &key));
        let _ = guard.rollback().await;
        let receipt = match read {
            Ok(Some(ReceiptRead::Retained(receipt))) => *receipt,
            Ok(_) => return SpokeResult::Ok(None),
            Err(_) => return retryable_internal("the cognition append receipt could not be read"),
        };
        let result = match &receipt.state {
            ReceiptState::Committed { result, .. } => result.clone(),
            _ => return SpokeResult::Ok(None),
        };
        let Some(recorded_revision) = result.get("carrier_revision").and_then(Value::as_u64) else {
            return retryable_internal("the cognition append receipt carries no carrier_revision");
        };
        let Some(prior_revision) = recorded_revision.checked_sub(1) else {
            return SpokeResult::Ok(None);
        };
        let digest = match cognition_append_digest(self.row.id.as_str(), record, prior_revision) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if receipt.payload_digest != digest {
            return SpokeResult::Ok(None);
        }
        match cognition_replay_outcome(result, MemoryWriteReceipt::of(receipt)) {
            SpokeResult::Ok(outcome) => SpokeResult::Ok(Some(outcome)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The committed per-item consolidation legs already settled under `base`, as
    /// `(item index, leg)` pairs, read in one deferred transaction across the bounded indices.
    async fn committed_consolidate_legs(
        &self,
        base: &str,
    ) -> SpokeResult<Vec<(usize, &'static str)>> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "consolidate leg receipt transaction could not begin: {error}"
                ))
            }
        };
        let mut committed = Vec::new();
        let mut failed = false;
        for index in 0..=CONSOLIDATE_ITEM_BOUND {
            for (leg, operation) in CONSOLIDATE_LEGS {
                let key = ReceiptKey {
                    space: SpaceId::new(self.row.id.as_str()),
                    requester: self.caller.clone(),
                    operation: operation.to_owned(),
                    idempotency_key: consolidate_item_key(base, index, leg),
                };
                let read =
                    LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *guard, &key));
                match read {
                    Ok(Some(ReceiptRead::Retained(receipt)))
                        if matches!(&receipt.state, ReceiptState::Committed { .. }) =>
                    {
                        committed.push((index, leg));
                    }
                    Ok(Some(ReceiptRead::Evicted { status, .. })) if status == "committed" => {
                        committed.push((index, leg));
                    }
                    Ok(_) => {}
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                break;
            }
        }
        let _ = guard.rollback().await;
        if failed {
            return retryable_internal("a consolidate leg receipt could not be read");
        }
        SpokeResult::Ok(committed)
    }

    /// Whether the committed `knowledge_supersede` leg of one derived consolidate item key
    /// already retired `old_id` in favour of `entry_id`. A committed receipt naming another
    /// target or successor is changed Reasoner output under the same key and fails closed.
    async fn replayed_supersede_item(
        &self,
        idempotency_key: &str,
        old_id: &str,
        entry_id: &str,
    ) -> SpokeResult<bool> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge supersede receipt transaction could not begin: {error}"
                ))
            }
        };
        let key = ReceiptKey {
            space: SpaceId::new(self.row.id.as_str()),
            requester: self.caller.clone(),
            operation: KNOWLEDGE_SUPERSEDE_OPERATION.to_owned(),
            idempotency_key: idempotency_key.to_owned(),
        };
        let read = LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *guard, &key));
        let _ = guard.rollback().await;
        let receipt = match read {
            Ok(Some(ReceiptRead::Retained(receipt))) => *receipt,
            Ok(_) => return SpokeResult::Ok(false),
            Err(_) => {
                return retryable_internal("the knowledge supersede receipt could not be read")
            }
        };
        let result = match &receipt.state {
            ReceiptState::Committed { result, .. } => result,
            _ => return SpokeResult::Ok(false),
        };
        let recorded_old = result.get("entry_id").and_then(Value::as_str);
        let recorded_new = result.get("superseded_by").and_then(Value::as_str);
        if recorded_old == Some(old_id) && recorded_new == Some(entry_id) {
            SpokeResult::Ok(true)
        } else {
            knowledge_put_conflict()
        }
    }

    /// Register the caller-named subject in this Mind's space: the adapter's `ensure_subject`
    /// over one immediate-write transaction, with the Mind's id forced as `space_id`. An
    /// existing subject answers `created: false` and its current status and revision unchanged;
    /// its fenced contexts are preserved but not returned — `get_subject` answers those.
    pub async fn ensure_subject(
        &self,
        request: &MemorySubjectsEnsureRequest,
    ) -> SpokeResult<MemorySubjectsEnsureResponse> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the subject registration transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .ensure_subject(&mut guard, &principal(&self.caller), body)
            .await;
        self.commit_ready("memory.subjects.ensure", stage, guard)
            .await
    }

    /// Read the caller-named subject as the adapter's `get_subject` answers it: one read
    /// transaction, rolled back after the read, with the Mind's id forced as `space_id`.
    pub async fn get_subject(
        &self,
        request: &MemorySubjectsGetRequest,
    ) -> SpokeResult<MemorySubjectsGetResponse> {
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the subject read transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .get_subject(&mut guard, &principal(&self.caller), body)
            .await;
        let _ = guard.rollback().await;
        ready(stage)
    }

    /// Fence or unfence the caller-named subject or one of its contexts: the adapter's
    /// `fence_subject` over one immediate-write transaction, with the Mind's id forced as
    /// `space_id`. Fence and unfence are the request's own `action`/`target`; the revision and
    /// refusal semantics are the adapter's.
    pub async fn fence_subject(
        &self,
        request: &MemorySubjectsFenceRequest,
    ) -> SpokeResult<MemorySubjectsFenceResponse> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the fence transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .fence_subject(&mut guard, &principal(&self.caller), body)
            .await;
        self.commit_ready("memory.subjects.fence", stage, guard)
            .await
    }

    /// This Mind's candidates for the caller-named subject: the adapter's `list_candidates`
    /// over one read transaction, rolled back after the read, with the Mind's id forced as
    /// `space_id`. Admission, filtering, pagination and cursor rules are the adapter's.
    pub async fn list_candidates(
        &self,
        request: &MemoryCandidatesListRequest,
    ) -> SpokeResult<MemoryCandidatesListResponse> {
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the candidate list transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .list_candidates(&mut guard, &principal(&self.caller), body)
            .await;
        let _ = guard.rollback().await;
        ready(stage)
    }

    /// Read one candidate by id: the adapter's `get_candidate` over one read transaction,
    /// rolled back after the read, with the Mind's id forced as `space_id`.
    pub async fn get_candidate(
        &self,
        request: &MemoryCandidatesGetRequest,
    ) -> SpokeResult<MemoryCandidatesGetResponse> {
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the candidate read transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .get_candidate(&mut guard, &principal(&self.caller), body)
            .await;
        let _ = guard.rollback().await;
        ready(stage)
    }

    /// Create one record in this Mind's space: the adapter's staged `create_record`, settled by
    /// the one fold, with the Mind's id forced as `space_id`. Content rules, admission, revision
    /// and replay semantics are the adapter's.
    pub async fn create_record(
        &self,
        request: &MemoryRecordsCreateRequest,
    ) -> SpokeResult<MemoryRecordsCreateResponse> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let key = match staged_key(&body) {
            SpokeResult::Ok(key) => key.to_string(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = lint_record_content(&body) {
            return SpokeResult::Reject(reject);
        }
        let deadline = std::time::Instant::now() + self.connection.acquire_timeout();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let lease = match self.connection.acquire_with_timeout(remaining).await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let adapter = self.adapter.clone();
        let caller = principal(&self.caller);
        let (response, _receipt, replayed) = match self
            .settle_staged_with_receipt(
                StagedCall {
                    operation: "memory.records.create",
                    begin_failure: "the record creation transaction could not begin",
                    idempotency_key: &key,
                    publish_mode: PublishMode::RequirePublisher,
                },
                lease,
                deadline,
                move |transaction| {
                    LocalExecutor::run(adapter.create_record(transaction, &caller, body))
                },
            )
            .await
        {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if !replayed {
            for record_id in response_record_ids(&response) {
                self.auto_fill_memory_record(&record_id).await;
            }
        }
        SpokeResult::Ok(response)
    }

    /// Read one record by id: the adapter's `get_record` over one read transaction, rolled back
    /// after the read, with the Mind's id forced as `space_id`. A tombstoned record answers its
    /// tombstone to a caller the adapter admits to it, and nothing otherwise.
    pub async fn get_record(
        &self,
        request: &MemoryRecordsGetRequest,
    ) -> SpokeResult<MemoryRecordsGetResponse> {
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the record read transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .get_record(&mut guard, &principal(&self.caller), body)
            .await;
        let _ = guard.rollback().await;
        ready(stage)
    }

    /// Read several records by id over one read transaction, rolled back after the reads.
    ///
    /// The Mind admission and the caller's live grants are read once for the whole set, and each
    /// id then keeps exactly the head, scope, tombstone and withholding decision
    /// [`Self::get_record`] makes for it, so a citation set costs one authority read instead of
    /// one per item. The answers are aligned with `record_ids`: a record that is absent, outside
    /// this caller's coverage or tombstoned without admin answers `None`, the concealment the
    /// single read answers as `NOT_FOUND`, while any other refusal ends the whole read. An empty
    /// list opens no transaction.
    pub async fn get_records(
        &self,
        record_ids: &[String],
    ) -> SpokeResult<Vec<Option<MemoryRecordsGetResponse>>> {
        if record_ids.is_empty() {
            return SpokeResult::Ok(Vec::new());
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the record read transaction could not begin: {error}"
                ))
            }
        };
        let answers = self
            .adapter
            .get_records(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                record_ids,
            )
            .await;
        let _ = guard.rollback().await;
        answers
    }

    /// List the caller-named subject's records: the adapter's `list_records` over one read
    /// transaction, rolled back after the read, with the Mind's id forced as `space_id`.
    /// Selection, visibility, pagination and tombstone filtering are the adapter's.
    pub async fn list_records(
        &self,
        request: &MemoryRecordsListRequest,
    ) -> SpokeResult<MemoryRecordsListResponse> {
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the record list transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .list_records(&mut guard, &principal(&self.caller), body)
            .await;
        let _ = guard.rollback().await;
        ready(stage)
    }

    /// Update one record's content: the adapter's staged `update_record`, settled by the one fold.
    /// When no journal publisher is bound, fresh updates settle atomically in a single
    /// `BEGIN IMMEDIATE` transaction under both `ReadWrite` and `SharedSqlite` (`ReadOnly`
    /// refuses `READ_ONLY_SECONDARY`); a publisher-bound handle stays exclusive `ReadWrite`-only.
    /// A stale `expected_revision` refuses `RevisionConflict` and a repeated key replays the
    /// adapter's recorded receipt.
    pub async fn update_record(
        &self,
        request: &MemoryRecordsUpdateRequest,
    ) -> SpokeResult<MemoryRecordsUpdateResponse> {
        let (writable, publish_mode) = self.ensure_settle_writable();
        if let SpokeResult::Reject(reject) = writable {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let key = match staged_key(&body) {
            SpokeResult::Ok(key) => key.to_string(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = lint_record_content(&body) {
            return SpokeResult::Reject(reject);
        }
        let deadline = std::time::Instant::now() + self.connection.acquire_timeout();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let lease = match self.connection.acquire_with_timeout(remaining).await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let adapter = self.adapter.clone();
        let caller = principal(&self.caller);
        let (response, _receipt, replayed) = match self
            .settle_staged_with_receipt(
                StagedCall {
                    operation: "memory.records.update",
                    begin_failure: "the record update transaction could not begin",
                    idempotency_key: &key,
                    publish_mode,
                },
                lease,
                deadline,
                move |transaction| {
                    LocalExecutor::run(adapter.update_record(transaction, &caller, body))
                },
            )
            .await
        {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if !replayed {
            for record_id in response_record_ids(&response) {
                self.auto_fill_memory_record(&record_id).await;
            }
        }
        SpokeResult::Ok(response)
    }

    /// Move one record to the request's target scope: the adapter's staged `promote_record`,
    /// settled by the one fold. A target equal to the record's own scope is the adapter's no-op
    /// answer; the revision and replay semantics are the adapter's.
    pub async fn promote_record(
        &self,
        request: &MemoryRecordsPromoteRequest,
    ) -> SpokeResult<MemoryRecordsPromoteResponse> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let key = match staged_key(&body) {
            SpokeResult::Ok(key) => key.to_string(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let deadline = std::time::Instant::now() + self.connection.acquire_timeout();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let lease = match self.connection.acquire_with_timeout(remaining).await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let adapter = self.adapter.clone();
        let caller = principal(&self.caller);
        let (response, _receipt, replayed) = match self
            .settle_staged_with_receipt(
                StagedCall {
                    operation: "memory.records.promote",
                    begin_failure: "the record promotion transaction could not begin",
                    idempotency_key: &key,
                    publish_mode: PublishMode::RequirePublisher,
                },
                lease,
                deadline,
                move |transaction| {
                    LocalExecutor::run(adapter.promote_record(transaction, &caller, body))
                },
            )
            .await
        {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if !replayed {
            for record_id in response_record_ids(&response) {
                self.auto_fill_memory_record(&record_id).await;
            }
        }
        SpokeResult::Ok(response)
    }

    /// Tombstone one record: the adapter's staged `delete_record`, settled by the one fold. When
    /// no journal publisher is bound, fresh deletions settle atomically in a single
    /// `BEGIN IMMEDIATE` transaction under both `ReadWrite` and `SharedSqlite` (`ReadOnly`
    /// refuses `READ_ONLY_SECONDARY`); a publisher-bound handle stays exclusive `ReadWrite`-only.
    /// The content is emptied and the tombstone retained; a stale revision refuses and a repeated
    /// key replays the adapter's recorded receipt.
    pub async fn delete_record(
        &self,
        request: &MemoryRecordsDeleteRequest,
    ) -> SpokeResult<MemoryRecordsDeleteResponse> {
        let (writable, publish_mode) = self.ensure_settle_writable();
        if let SpokeResult::Reject(reject) = writable {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let key = match staged_key(&body) {
            SpokeResult::Ok(key) => key.to_string(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let deadline = std::time::Instant::now() + self.connection.acquire_timeout();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let lease = match self.connection.acquire_with_timeout(remaining).await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let adapter = self.adapter.clone();
        let caller = principal(&self.caller);
        self.settle_staged(
            StagedCall {
                operation: "memory.records.delete",
                begin_failure: "the record deletion transaction could not begin",
                idempotency_key: &key,
                publish_mode,
            },
            lease,
            deadline,
            move |transaction| {
                LocalExecutor::run(adapter.delete_record(transaction, &caller, body))
            },
        )
        .await
    }

    /// Issue one grant in this Mind's space: the adapter's `grant` over one immediate-write
    /// transaction, committed on its `Ready`, with the Mind's id forced as `space_id`. The
    /// granter's live admin coverage is re-read and the adapter's non-amplification rule applies.
    pub async fn issue_grant(
        &self,
        request: &MemoryGrantsGrantRequest,
    ) -> SpokeResult<MemoryGrantsGrantResponse> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the grant issuance transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .grant(&mut guard, &principal(&self.caller), body)
            .await;
        self.commit_ready("memory.grants.grant", stage, guard).await
    }

    /// List the grants this Mind's space holds: the adapter's `list_grants` over one read
    /// transaction, rolled back after the read, with the Mind's id forced as `space_id`. An
    /// admin caller sees every grant; any other caller sees only its own.
    pub async fn list_grants(
        &self,
        request: &MemoryGrantsListRequest,
    ) -> SpokeResult<MemoryGrantsListResponse> {
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the grant list transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .list_grants(&mut guard, &principal(&self.caller), body)
            .await;
        let _ = guard.rollback().await;
        ready(stage)
    }

    /// Revoke one grant: the adapter's `revoke_grant` over one immediate-write transaction,
    /// committed on its `Ready`. The next operation on any open handle re-reads live grants and
    /// refuses that grant; nothing here caches it. Revocation removes only the named grant, so an
    /// operation another live grant still covers keeps working on the same handle.
    pub async fn revoke_grant(
        &self,
        request: &MemoryGrantsRevokeRequest,
    ) -> SpokeResult<MemoryGrantsRevokeResponse> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the grant revocation transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .revoke_grant(&mut guard, &principal(&self.caller), body)
            .await;
        self.commit_ready("memory.grants.revoke", stage, guard)
            .await
    }

    /// Freeze this Mind: the adapter's `freeze_space` over one immediate-write transaction,
    /// committed on its `Ready`. Every later fresh freeze-gated mutation on any open handle
    /// re-reads the live status and refuses `SpaceFrozen`; the adapter's reads, its maintenance
    /// allowlist (`unfreeze`, a grant revocation, a committed replay) and its already-authorized
    /// maintenance work keep their semantics.
    pub async fn freeze(
        &self,
        request: &MemorySpacesFreezeRequest,
    ) -> SpokeResult<MemorySpacesFreezeResponse> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the freeze transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .freeze_space(&mut guard, &principal(&self.caller), body)
            .await;
        self.commit_ready("memory.spaces.freeze", stage, guard)
            .await
    }

    /// Unfreeze this Mind: the adapter's `unfreeze_space` over one immediate-write transaction,
    /// committed on its `Ready`. The next mutation re-reads the live status, so an open handle
    /// resumes without reopening.
    pub async fn unfreeze(
        &self,
        request: &MemorySpacesUnfreezeRequest,
    ) -> SpokeResult<MemorySpacesUnfreezeResponse> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the unfreeze transaction could not begin: {error}"
                ))
            }
        };
        let stage = self
            .adapter
            .unfreeze_space(&mut guard, &principal(&self.caller), body)
            .await;
        self.commit_ready("memory.spaces.unfreeze", stage, guard)
            .await
    }

    /// Read one entry of this Mind's collection: `knowledge_read` admitted on one read
    /// transaction, then the store's `read_entry` — or `read_entry_at_revision` when a
    /// revision is named — on it, rolled back after the read.
    pub async fn knowledge_get(
        &self,
        entry_id: &str,
        revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge read transaction could not begin: {error}"
                ))
            }
        };
        if let Err(reject) = self.admit_knowledge_read(&mut guard).await {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(reject);
        }
        let result = match revision {
            Some(revision) => {
                read_entry_at_revision(
                    &mut guard,
                    &self.row.knowledge.collection,
                    entry_id,
                    revision,
                )
                .await
            }
            None => read_entry(&mut guard, &self.row.knowledge.collection, entry_id).await,
        };
        let _ = guard.rollback().await;
        result
    }

    /// Read several entries of this Mind's collection over one admitted read transaction.
    ///
    /// The live `knowledge_read` admission runs once for the whole set, and each id then reads
    /// through the store's own current-entry read on that transaction, so a citation set costs one
    /// authority read instead of one per item. The answers are aligned with `entry_ids`: an id the
    /// collection does not hold — or holds only as a superseded or revoked row — answers `None`,
    /// the absence [`Self::knowledge_get`] refuses with `KNOWLEDGE_ENTRY_NOT_FOUND`, while any
    /// other refusal ends the whole read. An empty list opens no transaction.
    pub async fn knowledge_get_many(
        &self,
        entry_ids: &[&str],
    ) -> SpokeResult<Vec<Option<KnowledgeEntry>>> {
        if entry_ids.is_empty() {
            return SpokeResult::Ok(Vec::new());
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge read transaction could not begin: {error}"
                ))
            }
        };
        if let Err(reject) = self.admit_knowledge_read(&mut guard).await {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(reject);
        }
        let mut answers = Vec::with_capacity(entry_ids.len());
        for entry_id in entry_ids {
            match read_entry(&mut guard, &self.row.knowledge.collection, entry_id).await {
                SpokeResult::Ok(entry) => answers.push(Some(entry)),
                SpokeResult::Reject(reject)
                    if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
                {
                    answers.push(None);
                }
                SpokeResult::Reject(reject) => {
                    let _ = guard.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            }
        }
        let _ = guard.rollback().await;
        SpokeResult::Ok(answers)
    }

    /// The live `knowledge_read` admission every read of this Mind's own collection carries, run
    /// on an open read transaction. The refusal is the admission's own, so a caller rolls the
    /// transaction back before answering it.
    async fn admit_knowledge_read(
        &self,
        guard: &mut TransactionGuard<'_>,
    ) -> Result<(), SpokeReject> {
        match self
            .adapter
            .require_space_grants(
                guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["knowledge_read"],
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(SpiError::Settlement(reject)) => Err(reject),
            Err(other) => Err(retryable_refusal(format!(
                "knowledge admission failed: {other}"
            ))),
        }
    }

    /// Write one entry of this Mind's collection under the caller's idempotency key.
    ///
    /// One immediate-write transaction carries the whole write: key validation, live
    /// `knowledge_write` admission, the receipt probe, the anchor/carrier/CAS checks, the store's
    /// `write_entry` and the receipt that binds it. A repeated key carrying the same request
    /// replays the stored entry and the original receipt (`replayed: true`) without writing; the
    /// same key carrying another request refuses `IDEMPOTENCY_CONFLICT` with
    /// `details.reason = "REQUEST_DIGEST_MISMATCH"`. A settlement the authority cannot classify
    /// stays `OUTCOME_UNCERTAIN` and is resolved under the same key, never retried blind.
    ///
    /// Public Fact puts require a source anchor unless the stored row is an adopted copy whose
    /// `adoption_anchor` is preserved; the Mind's own carrier uses
    /// [`Self::knowledge_put_carrier`]. The reserved document label is refused here: a `spec.` id
    /// or the `spec` entry type is written through the document gate, never as a raw row.
    pub async fn knowledge_put(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        idempotency_key: &str,
    ) -> SpokeResult<KnowledgePutOutcome> {
        self.knowledge_put_inner(entry, expected_base_revision, idempotency_key, false, None)
            .await
    }

    /// Update the Mind's own carrier entry under the caller's idempotency key. This is the only
    /// entry allowed to omit a `source_anchor`: the id must equal the row's `carrier_entry_id`,
    /// the carrier must stay unanchored and keep its stored `entry_type`, and the write still goes
    /// through the same idempotent admission, `write_entry` transaction and receipt as
    /// [`Self::knowledge_put`].
    pub async fn knowledge_put_carrier(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        idempotency_key: &str,
    ) -> SpokeResult<KnowledgePutOutcome> {
        self.knowledge_put_inner(entry, expected_base_revision, idempotency_key, true, None)
            .await
    }

    async fn admit_consolidate_grants(
        &self,
        transaction: &mut Transaction<'_, Sqlite>,
        subject_id: &str,
        context: Option<&str>,
    ) -> SpokeResult<()> {
        let principal = principal(&self.caller);
        let space_id = self.row.id.as_str();
        if let Err(error) = self
            .adapter
            .require_space_grants(
                transaction,
                &principal,
                space_id,
                &["knowledge_read", "knowledge_write"],
            )
            .await
        {
            return match error {
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("consolidate admission failed: {other}")),
            };
        }
        let space = SpaceId::new(space_id.to_string());
        let rows = match crate::spoke::admission::grants(transaction, &space).await {
            Ok(rows) => rows,
            Err(reject) => return SpokeResult::Reject(reject.into_spoke()),
        };
        let now = Utc::now();
        let grants = match crate::spoke::admission::live_wire_grants(&rows, now) {
            Ok(grants) => grants,
            Err(reject) => return SpokeResult::Reject(reject.into_spoke()),
        };
        let placement = match context {
            Some(context_id) => PlacementSelection::SelectedContexts {
                context_ids: vec![ContextId::new(context_id)],
                include_shared: true,
            },
            None => PlacementSelection::SubjectAll,
        };
        let requirement =
            crate::spoke::admission::selection_requirement("recall", subject_id, &placement);
        if !crate::spoke::admission::covered(
            &grants,
            self.caller.as_str(),
            space_id,
            now,
            &requirement,
        ) {
            return reject(
                SpokeRejectCode::NotAuthorized,
                format!(
                    "principal {} holds no live recall grant covering subject {subject_id}",
                    self.caller.as_str()
                ),
                "terminal",
            );
        }
        SpokeResult::Ok(())
    }

    async fn admit_consolidate_live(
        &self,
        transaction: &mut Transaction<'_, Sqlite>,
        subject_id: &str,
        context: Option<&str>,
    ) -> SpokeResult<()> {
        if let SpokeResult::Reject(reject) = self
            .admit_consolidate_grants(transaction, subject_id, context)
            .await
        {
            return SpokeResult::Reject(reject);
        }
        let space = SpaceId::new(self.row.id.as_str().to_string());
        let scope = match context {
            Some(context_id) => crate::spoke::admission::Scope::Context(context_id.to_string()),
            None => crate::spoke::admission::Scope::Shared,
        };
        let admission = crate::spoke::admission::Admission {
            operation: CONSOLIDATE_OPERATION,
            space: &space,
            principal: self.caller.as_str(),
            coverage: crate::spoke::admission::Coverage::Requirements(Vec::new()),
            issuance: None,
            subject_gate: Some(subject_id),
            placement_gate: Some(&scope),
            freeze_gated: true,
        };
        match crate::spoke::admission::gate(&SqliteMemoryRepository, transaction, &admission).await
        {
            Ok(()) => SpokeResult::Ok(()),
            Err(reject) => SpokeResult::Reject(reject.into_spoke()),
        }
    }

    async fn revalidate_consolidate_write(
        &self,
        transaction: &mut Transaction<'_, Sqlite>,
        write: &ConsolidateWriteGuard<'_>,
    ) -> SpokeResult<()> {
        let owner: Option<String> = match sqlx::query_scalar(
            "SELECT owner_id FROM memory_receipts \
             WHERE space_id = ? AND receipt_id = ? AND status = 'pending'",
        )
        .bind(self.row.id.as_str())
        .bind(write.receipt_id)
        .fetch_optional(&mut **transaction)
        .await
        {
            Ok(owner) => owner,
            Err(_) => return retryable_internal("the consolidation lease could not be read"),
        };
        if owner.as_deref() != Some(write.owner_id) {
            return reject(
                SpokeRejectCode::InternalError,
                "the consolidation lease was lost before the item write",
                "retryable",
            );
        }
        if let SpokeResult::Reject(reject) = self
            .admit_consolidate_live(transaction, write.subject_id, write.context)
            .await
        {
            return SpokeResult::Reject(reject);
        }
        let space = SpaceId::new(self.row.id.as_str().to_string());
        for (record_id, revision) in write.cited {
            let record = match SqliteMemoryRepository
                .record(transaction, &space, record_id)
                .await
            {
                Ok(Some(record)) => record,
                Ok(None) => {
                    return reject(
                        SpokeRejectCode::RevisionConflict,
                        format!("cited record {record_id} is no longer live"),
                        "retryable",
                    )
                }
                Err(_) => {
                    return retryable_internal("the cited record could not be read");
                }
            };
            let live = matches!(record.state, mindcore_base::ir::RecordState::Live { .. });
            let current = record.revision.as_u64();
            if !live || current != Some(*revision) {
                return reject(
                    SpokeRejectCode::RevisionConflict,
                    format!(
                        "cited record {record_id} moved to revision {current:?}, the snapshot saw {revision}"
                    ),
                    "retryable",
                );
            }
        }
        if let Some((old_id, expected)) = write.supersedes {
            let current =
                match read_entry(transaction, &self.row.knowledge.collection, old_id).await {
                    SpokeResult::Ok(entry) => entry.revision,
                    SpokeResult::Reject(refused)
                        if refused.code == SpokeRejectCode::KnowledgeEntryNotFound =>
                    {
                        return reject(
                            SpokeRejectCode::RevisionConflict,
                            format!("superseded entry {old_id} is no longer live"),
                            "retryable",
                        )
                    }
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
            if current != Some(expected) {
                return reject(
                    SpokeRejectCode::RevisionConflict,
                    format!(
                        "knowledge entry {old_id} moved to revision {current:?}, the snapshot saw {expected}"
                    ),
                    "retryable",
                );
            }
        }
        SpokeResult::Ok(())
    }

    async fn knowledge_put_consolidated(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        idempotency_key: &str,
        write: &ConsolidateWriteGuard<'_>,
    ) -> SpokeResult<KnowledgePutOutcome> {
        self.knowledge_put_inner(
            entry,
            expected_base_revision,
            idempotency_key,
            false,
            Some(write),
        )
        .await
    }

    async fn knowledge_put_inner(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        idempotency_key: &str,
        carrier_update: bool,
        consolidate: Option<&ConsolidateWriteGuard<'_>>,
    ) -> SpokeResult<KnowledgePutOutcome> {
        let guard = self.ensure_writable();
        if let SpokeResult::Reject(reject) = guard {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = validate_idempotency_key(idempotency_key) {
            return SpokeResult::Reject(reject);
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge write transaction could not begin: {error}"
                ))
            }
        };
        // The caller key is judged before this transaction opens; live admission then precedes
        // every other input interpretation, so a revoked handle answers the capability refusal
        // whatever the entry carries and no entry error stands in for it.
        if let Err(error) = self
            .adapter
            .require_space_grants(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["knowledge_write"],
            )
            .await
        {
            let _ = guard.rollback().await;
            return match error {
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("knowledge admission failed: {other}")),
            };
        }
        if let Some(reject) = document_label_refusal(&entry) {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(reject);
        }
        if carrier_update {
            if entry.entry_id != self.row.carrier_entry_id {
                let _ = guard.rollback().await;
                return reject(
                    SpokeRejectCode::InvalidInput,
                    format!(
                        "carrier update names {} but this Mind's carrier is {}",
                        entry.entry_id, self.row.carrier_entry_id
                    ),
                    "terminal",
                );
            }
            if entry.source_anchor.is_some() {
                let _ = guard.rollback().await;
                return reject(
                    SpokeRejectCode::InvalidInput,
                    "carrier update must keep source_anchor unset",
                    "terminal",
                );
            }
        }
        let operation = match carrier_update {
            true => KNOWLEDGE_PUT_CARRIER_OPERATION,
            false => KNOWLEDGE_PUT_OPERATION,
        };
        let digest = match knowledge_put_digest(
            self.row.id.as_str(),
            &self.row.knowledge.collection,
            &entry,
            carrier_update,
            expected_base_revision,
        ) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        // The receipt is probed before any row or anchor read, so a replay answers the original
        // answer without re-running the write's checks.
        match knowledge_put_replay(
            &mut guard,
            &self.row.id,
            &self.caller,
            operation,
            idempotency_key,
            &digest,
        )
        .await
        {
            SpokeResult::Ok(Some(outcome)) => {
                let _ = guard.rollback().await;
                return SpokeResult::Ok(outcome);
            }
            SpokeResult::Ok(None) => {}
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        if let Some(write) = consolidate {
            if let SpokeResult::Reject(reject) =
                self.revalidate_consolidate_write(&mut guard, write).await
            {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        let violations = write_lint::lint_knowledge(&entry);
        if !violations.is_empty() {
            let _ = guard.rollback().await;
            return write_lint_failed(violations);
        }
        let stored =
            match read_entry(&mut guard, &self.row.knowledge.collection, &entry.entry_id).await {
                SpokeResult::Ok(stored) => Some(stored),
                SpokeResult::Reject(reject)
                    if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
                {
                    None
                }
                SpokeResult::Reject(reject) => {
                    let _ = guard.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
        if adoption_anchor_introduced(&entry, stored.as_ref()) {
            let _ = guard.rollback().await;
            return adoption_anchor_reserved(&entry.entry_id);
        }
        if carrier_update {
            let Some(stored) = stored.as_ref() else {
                let _ = guard.rollback().await;
                return reject(
                    SpokeRejectCode::InvalidInput,
                    "carrier update names no stored carrier entry",
                    "terminal",
                );
            };
            if stored.entry_type != entry.entry_type {
                let _ = guard.rollback().await;
                return reject(
                    SpokeRejectCode::InvalidInput,
                    format!(
                        "carrier update changes entry_type from {} to {}",
                        stored.entry_type, entry.entry_type
                    ),
                    "terminal",
                );
            }
        }
        if !carrier_update && fact_put_needs_anchor(&entry, stored.as_ref()) {
            let _ = guard.rollback().await;
            return source_anchor_required(&entry.entry_id);
        }
        // Identical distilled evidence converges on one live entry across cycles and keys: a
        // consolidation put over its own already-stored entry updates it in place.
        let expected_base_revision = match (
            expected_base_revision,
            consolidate.is_some(),
            stored.as_ref(),
        ) {
            (None, true, Some(stored)) => stored.revision,
            _ => expected_base_revision,
        };
        let written = match write_entry(
            &mut guard,
            &self.row.knowledge.collection,
            entry,
            expected_base_revision,
        )
        .await
        {
            SpokeResult::Ok(written) => written,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let now = Utc::now();
        let result = match serde_json::to_value(&written) {
            Ok(result) => result,
            Err(error) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "the written knowledge entry does not print: {error}"
                ));
            }
        };
        let receipt = ReviewReceiptIr {
            receipt_id: mint("rct"),
            space_id: self.row.id.as_str().to_owned(),
            requester: self.caller.as_str().to_owned(),
            operation: operation.to_owned(),
            idempotency_key: Some(idempotency_key.to_owned()),
            payload_digest: digest,
            created_at: stamp(now),
            state: ReceiptState::Committed {
                completed_at: stamp(now),
                result: json!({ "entry": result }),
            },
            extensions: Map::new(),
        };
        let inserted =
            LocalExecutor::run(SqliteMemoryRepository.insert_receipt(&mut *guard, &receipt, None));
        if let Err(error) = inserted {
            let _ = guard.rollback().await;
            return retryable_internal(format!(
                "the knowledge write receipt could not be recorded: {error}"
            ));
        }
        let answer = KnowledgePutOutcome {
            entry: written,
            receipt: MemoryWriteReceipt::of(receipt),
            replayed: false,
        };
        if let Err(error) = guard.commit().await {
            return uncertain(format!(
                "knowledge write committed an unknown outcome: {error}"
            ));
        }
        drop(lease);
        self.auto_fill_knowledge(&answer.entry).await;
        SpokeResult::Ok(answer)
    }

    /// Mark `entry_id` superseded by another live entry (`superseding_entry_id`) in this Mind's
    /// collection under `expected_base_revision` and the caller's idempotency key.
    ///
    /// Live `knowledge_write` admission, the idempotency probe, the supersede update, and the
    /// committed receipt insert share one `BEGIN IMMEDIATE` transaction. A registered carrier, a
    /// reserved document entry (`spec.` id or `spec` entry type, as source or target), a
    /// self-supersede, a missing or already retired entry, a revision mismatch
    /// (`StoredRevisionStale`), or a mismatched idempotency digest (`IdempotencyConflict`) is
    /// refused without writing.
    pub async fn knowledge_supersede(
        &self,
        entry_id: &str,
        expected_base_revision: u64,
        superseding_entry_id: &str,
        idempotency_key: &str,
    ) -> SpokeResult<KnowledgeRetireOutcome> {
        self.knowledge_retire_inner(
            KNOWLEDGE_SUPERSEDE_OPERATION,
            entry_id,
            Some(expected_base_revision),
            Some(superseding_entry_id),
            idempotency_key,
            None,
        )
        .await
    }

    async fn knowledge_supersede_consolidated(
        &self,
        entry_id: &str,
        expected_base_revision: u64,
        superseding_entry_id: &str,
        idempotency_key: &str,
        write: &ConsolidateWriteGuard<'_>,
    ) -> SpokeResult<KnowledgeRetireOutcome> {
        self.knowledge_retire_inner(
            KNOWLEDGE_SUPERSEDE_OPERATION,
            entry_id,
            Some(expected_base_revision),
            Some(superseding_entry_id),
            idempotency_key,
            Some(write),
        )
        .await
    }

    /// Withdraw `entry_id` in this Mind's collection without naming a successor, optionally fenced
    /// by `expected_base_revision`, under the caller's idempotency key.
    ///
    /// Live `knowledge_write` admission, the idempotency probe, the revoke update, and the
    /// committed receipt insert share one `BEGIN IMMEDIATE` transaction. A registered carrier, a
    /// reserved document entry (`spec.` id or `spec` entry type), a missing or already retired
    /// entry, a stale `expected_base_revision` (`StoredRevisionStale`), or a mismatched idempotency
    /// digest (`IdempotencyConflict`) is refused without writing.
    pub async fn knowledge_revoke(
        &self,
        entry_id: &str,
        expected_base_revision: Option<u64>,
        idempotency_key: &str,
    ) -> SpokeResult<KnowledgeRetireOutcome> {
        self.knowledge_retire_inner(
            KNOWLEDGE_REVOKE_OPERATION,
            entry_id,
            expected_base_revision,
            None,
            idempotency_key,
            None,
        )
        .await
    }

    async fn knowledge_retire_inner(
        &self,
        operation: &str,
        entry_id: &str,
        expected_base_revision: Option<u64>,
        superseding_entry_id: Option<&str>,
        idempotency_key: &str,
        consolidate: Option<&ConsolidateWriteGuard<'_>>,
    ) -> SpokeResult<KnowledgeRetireOutcome> {
        let guard = self.ensure_writable();
        if let SpokeResult::Reject(reject) = guard {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = validate_idempotency_key(idempotency_key) {
            return SpokeResult::Reject(reject);
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge retire transaction could not begin: {error}"
                ))
            }
        };
        // Live admission precedes every other input or row check so a revoked handle always
        // answers NOT_AUTHORIZED regardless of the arguments it carries.
        if let Err(error) = self
            .adapter
            .require_space_grants(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["knowledge_write"],
            )
            .await
        {
            let _ = guard.rollback().await;
            return match error {
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("knowledge admission failed: {other}")),
            };
        }
        let digest = match knowledge_retire_digest(
            self.row.id.as_str(),
            &self.row.knowledge.collection,
            operation,
            entry_id,
            superseding_entry_id,
            expected_base_revision,
        ) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        // Probe the receipt before any row read so a matching retry replays from the receipt.
        match knowledge_retire_replay(
            &mut guard,
            &self.row.id,
            &self.caller,
            operation,
            idempotency_key,
            &digest,
        )
        .await
        {
            SpokeResult::Ok(Some(outcome)) => {
                let _ = guard.rollback().await;
                return SpokeResult::Ok(outcome);
            }
            SpokeResult::Ok(None) => {}
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        if let Some(write) = consolidate {
            if let SpokeResult::Reject(reject) =
                self.revalidate_consolidate_write(&mut guard, write).await
            {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        // Reserved document rows (`spec.` id or `spec` entry type) belong to the Git-backed
        // document lifecycle seam, matching `knowledge_put_inner`.
        if let Some(reject) =
            document_retire_refusal(&mut guard, &self.row.knowledge.collection, entry_id).await
        {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(reject);
        }
        if let Some(target) = superseding_entry_id {
            if let Some(reject) =
                document_retire_refusal(&mut guard, &self.row.knowledge.collection, target).await
            {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        let retired = match superseding_entry_id {
            Some(target) => {
                let expected = expected_base_revision.expect("supersede supplies a base revision");
                supersede_entry_in(
                    &mut guard,
                    &self.row.knowledge.collection,
                    entry_id,
                    expected,
                    target,
                )
                .await
            }
            None => {
                revoke_entry_in(
                    &mut guard,
                    &self.row.knowledge.collection,
                    entry_id,
                    expected_base_revision,
                )
                .await
            }
        };
        let next = match retired {
            SpokeResult::Ok(next) => next,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let now = Utc::now();
        let receipt = ReviewReceiptIr {
            receipt_id: mint("rct"),
            space_id: self.row.id.as_str().to_owned(),
            requester: self.caller.as_str().to_owned(),
            operation: operation.to_owned(),
            idempotency_key: Some(idempotency_key.to_owned()),
            payload_digest: digest,
            created_at: stamp(now),
            state: ReceiptState::Committed {
                completed_at: stamp(now),
                result: json!({
                    "entry_id": entry_id,
                    "revision": next,
                    "superseded_by": superseding_entry_id,
                }),
            },
            extensions: Map::new(),
        };
        let inserted =
            LocalExecutor::run(SqliteMemoryRepository.insert_receipt(&mut *guard, &receipt, None));
        if let Err(error) = inserted {
            let _ = guard.rollback().await;
            return retryable_internal(format!(
                "the knowledge retire receipt could not be recorded: {error}"
            ));
        }
        let answer = KnowledgeRetireOutcome {
            entry_id: entry_id.to_owned(),
            revision: next,
            superseded_by: superseding_entry_id.map(str::to_owned),
            receipt: MemoryWriteReceipt::of(receipt),
            replayed: false,
        };
        if let Err(error) = guard.commit().await {
            return uncertain(format!(
                "knowledge retire committed an unknown outcome: {error}"
            ));
        }
        SpokeResult::Ok(answer)
    }

    /// The scope the facade's knowledge list and page disclose under: the authenticated caller's
    /// bound scope with `viewpoint` naming that same principal id, which is the identifier an
    /// `owner-private` row's `owner` carries. A handle opened without the authenticated composition
    /// has no caller, so it has no viewpoint to bind and answers the fixed `NOT_AUTHORIZED`; the
    /// list's own bare-handle branch states its narrower, viewpoint-free read.
    fn disclosure_scope(&self) -> SpokeResult<Scope> {
        let mut scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let Some(frame) = self.frame.as_ref() else {
            return not_authorized();
        };
        match ScopeViewpoint::try_from(frame.principal().principal_id.as_str()) {
            Ok(viewpoint) => scope.viewpoint = Some(viewpoint),
            Err(_) => return not_authorized(),
        }
        match validate_admission_scope(&scope) {
            SpokeResult::Ok(()) => SpokeResult::Ok(scope),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Every entry of this Mind's collection the caller's admitted disclosure set covers, bounded:
    /// `knowledge_read` admitted on one read transaction, then the store's `list_entries_in` on it,
    /// filtered by the same predicate the served scoped list applies, rolled back after the read.
    ///
    /// The disclosure `viewpoint` is the authenticated caller's own principal id, the identifier an
    /// `owner-private` row's `owner` names: the caller's own private rows are disclosed and every
    /// other principal's stay absent. A handle opened without the authenticated composition carries
    /// no caller, so it reads **viewpoint-free** and every `owner-private` row is withheld — the
    /// admitted set is never narrowed by a guessed viewpoint.
    ///
    /// The bound is on the collection's live non-document rows, before disclosure: a Mind holding
    /// more than 512 live rows answers the store's `COLLECTION_OVER_CAPACITY` refusal for every
    /// caller, even when that caller's admitted set is much smaller. [`Self::knowledge_list_page`]
    /// is the path for such a Mind.
    pub async fn knowledge_list(&self) -> SpokeResult<Vec<KnowledgeEntry>> {
        let scope = if self.frame.is_none() {
            crate::base_scope(self.row.id.as_str().to_string())
        } else {
            match self.disclosure_scope() {
                SpokeResult::Ok(scope) => scope,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge list transaction could not begin: {error}"
                ))
            }
        };
        if let Err(error) = self
            .adapter
            .require_space_grants(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["knowledge_read"],
            )
            .await
        {
            let _ = guard.rollback().await;
            return match error {
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("knowledge admission failed: {other}")),
            };
        }
        let entries = list_entries_in(&mut guard, &self.row.knowledge.collection).await;
        let _ = guard.rollback().await;
        match entries {
            SpokeResult::Ok(entries) => {
                match spoke_operations::filter_knowledge_entries_by_scope(&entries, &scope) {
                    SpokeResult::Ok(admitted) => SpokeResult::Ok(
                        admitted
                            .into_iter()
                            .cloned()
                            .collect::<Vec<KnowledgeEntry>>(),
                    ),
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                }
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// One keyset page of this Mind's live non-document knowledge rows, in `entry_id ASC` order:
    /// `knowledge_read` admitted on one read transaction at one sampled instant, then the store's
    /// page helper on it, rolled back after the read.
    ///
    /// The page visits the rows [`Self::knowledge_list`] lists — the same admitted disclosure set
    /// under the same bound scope with `viewpoint` naming the authenticated caller, so the caller's
    /// own `owner-private` rows appear in both and a foreign one is absent from both. A cursor
    /// names the Mind, its collection, the caller and the predicate it was issued under together
    /// with the collection's snapshot digest and the live covering grants of the instant that
    /// admitted it, so continuing another Mind's or another caller's page, continuing after the
    /// collection or the predicate moved, or continuing after a covering grant expired answers
    /// `CURSOR_INVALID` — never a silent restart or skip. The page requires the authenticated
    /// composition: a handle opened without it has no caller, so it has no cursor identity and
    /// answers the fixed `NOT_AUTHORIZED`. The bounded list keeps its own 512-row contract and
    /// refusal; pagination is the separate path for a collection past it.
    pub async fn knowledge_list_page(
        &self,
        limit: std::num::NonZeroU32,
        cursor: Option<&str>,
    ) -> SpokeResult<KnowledgeEntryPage> {
        let scope = match self.disclosure_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge list transaction could not begin: {error}"
                ))
            }
        };
        let now = Utc::now();
        if let Err(error) = self
            .adapter
            .require_space_grants_at(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["knowledge_read"],
                now,
            )
            .await
        {
            let _ = guard.rollback().await;
            return match error {
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("knowledge admission failed: {other}")),
            };
        }
        let grant_revisions = match self
            .adapter
            .covering_grant_revisions(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                "knowledge_read",
                now,
            )
            .await
        {
            Ok(revisions) => revisions,
            Err(SpiError::Settlement(reject)) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
            Err(_) => {
                let _ = guard.rollback().await;
                return retryable_internal("the covering grant set could not be read");
            }
        };
        let page = knowledge_entry_page(
            &mut guard,
            &KnowledgePageQuery {
                collection: &self.row.knowledge.collection,
                principal_id: self.caller.as_str(),
                space_id: self.row.id.as_str(),
                scope: &scope,
                limit: limit.get() as usize,
                after: cursor,
                grant_revisions: &grant_revisions,
            },
        )
        .await;
        let _ = guard.rollback().await;
        page
    }

    /// One keyset page of this Mind's retired (superseded or revoked) non-document rows, in
    /// `entry_id ASC` order: live `knowledge_read` admitted on one read transaction at one sampled
    /// instant, then the store's retired-page helper on it, rolled back after the read.
    ///
    /// Each row carries its stored `entry_id`, `revision`, `superseded_by`, `revoked_at` and
    /// decoded payload. A cursor is opaque (`kr1.`) and binds the caller, the Mind, its collection,
    /// the admitted disclosure predicate and the retired snapshot with the live covering grant
    /// revisions; tampering or continuing after the retired set or a covering grant moved answers
    /// `CURSOR_INVALID`. A page is `1..=512` rows; the read writes nothing and is safe under
    /// `AccessMode::ReadOnly` and `AccessMode::SharedSqlite`.
    pub async fn knowledge_list_retired(
        &self,
        limit: std::num::NonZeroU32,
        cursor: Option<&str>,
    ) -> SpokeResult<KnowledgeRetiredPage> {
        let scope = if self.frame.is_none() {
            crate::base_scope(self.row.id.as_str().to_string())
        } else {
            match self.disclosure_scope() {
                SpokeResult::Ok(scope) => scope,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge retired list transaction could not begin: {error}"
                ))
            }
        };
        let now = Utc::now();
        if let Err(error) = self
            .adapter
            .require_space_grants_at(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["knowledge_read"],
                now,
            )
            .await
        {
            let _ = guard.rollback().await;
            return match error {
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("knowledge admission failed: {other}")),
            };
        }
        let grant_revisions = match self
            .adapter
            .covering_grant_revisions(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                "knowledge_read",
                now,
            )
            .await
        {
            Ok(revisions) => revisions,
            Err(SpiError::Settlement(reject)) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
            Err(_) => {
                let _ = guard.rollback().await;
                return retryable_internal("the covering grant set could not be read");
            }
        };
        let page = knowledge_list_retired(
            &mut guard,
            &KnowledgeRetiredPageQuery {
                collection: &self.row.knowledge.collection,
                principal_id: self.caller.as_str(),
                space_id: self.row.id.as_str(),
                scope: &scope,
                limit: limit.get() as usize,
                after: cursor,
                grant_revisions: &grant_revisions,
            },
        )
        .await;
        let _ = guard.rollback().await;
        page
    }

    /// Walk one entry's persisted supersession lineage and retained revision checkpoints:
    /// `knowledge_read` admitted on one read transaction, then the store's history-chain helper
    /// on it, rolled back after the read.
    ///
    /// The chain starts from the requested entry and follows reverse `superseded_by` links to its
    /// predecessors, then `superseded_by` links to its successors, ordered oldest first. Each node
    /// carries the stored row's `entry_id`, `revision`, `superseded_by`, `revoked_at`, decoded
    /// payload and retained revision checkpoints. At most 32 edges are followed from the requested
    /// entry; a repeated id sets `cycle` and a walk stopped at the bound with an edge remaining
    /// sets `truncated`. A missing or hidden entry answers `KNOWLEDGE_ENTRY_NOT_FOUND`. The read
    /// writes nothing and is safe under `AccessMode::ReadOnly` and `AccessMode::SharedSqlite`.
    pub async fn knowledge_history_chain(
        &self,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeHistoryChain> {
        let scope = if self.frame.is_none() {
            crate::base_scope(self.row.id.as_str().to_string())
        } else {
            match self.disclosure_scope() {
                SpokeResult::Ok(scope) => scope,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "knowledge history transaction could not begin: {error}"
                ))
            }
        };
        if let Err(reject) = self.admit_knowledge_read(&mut guard).await {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(reject);
        }
        let chain = knowledge_history_chain(
            &mut guard,
            &KnowledgeHistoryChainQuery {
                collection: &self.row.knowledge.collection,
                entry_id,
                scope: &scope,
            },
        )
        .await;
        let _ = guard.rollback().await;
        chain
    }

    /// Rank the documents this caller is currently admitted to and return the highest-scoring
    /// sections.
    ///
    /// The handle resolves its registered collection and delegates to the served layered read's
    /// own admitted search: discovery and every hit are re-authorized on live authority, the
    /// candidate set is pinned before ranking and re-derived at the ranking boundary, and only
    /// admitted sections are ranked. When the host bound an embedder with a serving identity, the
    /// query text is embedded through it and the served read ranks lexically plus by vector under
    /// that identity; without an embedder, without an identity, or when the embedder answers
    /// unavailable, the read falls back to the existing lexical path unchanged. A revoked grant,
    /// an unregistered Mind, a moved projection and a lagging document keep the underlying read
    /// refusals.
    pub async fn search(&self, query: &str, limit: usize) -> SpokeResult<Vec<SearchHit>> {
        self.search_admitted(query, None, limit).await
    }

    /// [`Self::search`] with a caller-supplied query embedding and identity: the vector channel
    /// ranks alongside the lexical channel under that identity, without calling the host
    /// embedder. The admitted set, live grants, projection digest revalidation, deterministic
    /// order and `SearchHit` semantics are the same as [`Self::search`].
    pub async fn search_with_vector(
        &self,
        query: &str,
        vector: mindcore_spi::VectorQuery,
        limit: usize,
    ) -> SpokeResult<Vec<SearchHit>> {
        if let SpokeResult::Reject(reject) = validate_query_vector(&vector) {
            return SpokeResult::Reject(reject);
        }
        self.search_admitted(query, Some(vector), limit).await
    }

    /// The shared admitted search behind [`Self::search`] and [`Self::search_with_vector`]: an
    /// embedded query when none is supplied, lexical when the embedder is absent or unavailable.
    async fn search_admitted(
        &self,
        query: &str,
        vector: Option<mindcore_spi::VectorQuery>,
        limit: usize,
    ) -> SpokeResult<Vec<SearchHit>> {
        if limit == 0 {
            return reject(
                SpokeRejectCode::InvalidInput,
                "search needs a positive limit",
                "terminal",
            );
        }
        let Some(port) = self.knowledge_port() else {
            return not_authorized();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let layered = match port.layered_read(&scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = match layered.registered_collection().await {
            Ok(collection) => collection,
            Err(error) => return crate::spoke::layer_refusal(error, &scope.scope_id),
        };
        // The search discipline: adopt published heads and ensure every lagging document before
        // anything ranks it.
        if let SpokeResult::Reject(reject) = port.ensure(&scope, &collection).await {
            return SpokeResult::Reject(reject);
        }
        let vector = match vector {
            Some(vector) => Some(vector),
            None => match self.query_vector(query).await {
                SpokeResult::Ok(vector) => vector,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
        };
        let ranked = layered
            .reader()
            .search_with_vector(
                Some(&layered.scope(&collection)),
                query,
                vector.as_ref(),
                limit,
            )
            .await;
        match ranked {
            Ok(hits) => SpokeResult::Ok(hits),
            Err(error) => crate::spoke::layer_refusal(error, &collection),
        }
    }

    /// Embed one query under the host-bound embedder's serving identity; `None` when no embedder
    /// or identity is configured, or the embedder reports embeddings unavailable.
    async fn query_vector(&self, query: &str) -> SpokeResult<Option<mindcore_spi::VectorQuery>> {
        let Some(embedder) = self.providers.embedder.as_deref() else {
            return SpokeResult::Ok(None);
        };
        let Some(identity) = embedder.identity() else {
            return SpokeResult::Ok(None);
        };
        let vectors = match embedder.embed_batch(&[query.to_owned()]).await {
            Ok(vectors) => vectors,
            Err(SpiError::EmbeddingsUnavailable) => return SpokeResult::Ok(None),
            Err(error) => return SpokeResult::Reject(workflow_reject(error)),
        };
        if vectors.len() != 1 {
            return SpokeResult::Reject(workflow_reject(SpiError::EmbeddingFailed(format!(
                "provider returned {} vectors for 1 text",
                vectors.len()
            ))));
        }
        let vector = vectors.into_iter().next().expect("one vector");
        if identity.dim == 0 || vector.len() != identity.dim {
            return SpokeResult::Reject(workflow_reject(SpiError::EmbeddingFailed(format!(
                "provider returned dimension {} for a {}-dimension identity",
                vector.len(),
                identity.dim
            ))));
        }
        if vector.iter().any(|value| !value.is_finite()) || vector.iter().all(|value| *value == 0.0)
        {
            return SpokeResult::Reject(workflow_reject(SpiError::EmbeddingFailed(
                "provider returned an unusable vector".to_string(),
            )));
        }
        SpokeResult::Ok(Some(mindcore_spi::VectorQuery {
            vector,
            identity: identity.clone(),
        }))
    }

    /// Rebuild this Mind's identity-partitioned vector caches from its live content.
    ///
    /// Live admission runs first: a caller without `knowledge_read` or `recall` is refused before
    /// provider work. Without a host embedder carrying a serving identity this is a zero-SQL,
    /// zero-provider no-op. Otherwise live knowledge entries, live memory records, and indexed
    /// document sections are read once, embedded in bounded batches outside any SQLite
    /// transaction, and written under the embedder's exact identity and current revision.
    pub async fn reindex_vectors(&self) -> SpokeResult<ReindexVectorsReport> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        let Some((embedder, identity)) = self.embedder_identity() else {
            return SpokeResult::Ok(ReindexVectorsReport::default());
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "vector reindex admission transaction could not begin: {error}"
                ))
            }
        };
        for capability in ["knowledge_read", "recall"] {
            if let Err(error) = self
                .adapter
                .require_space_grants(
                    &mut guard,
                    &principal(&self.caller),
                    self.row.id.as_str(),
                    &[capability],
                )
                .await
            {
                let _ = guard.rollback().await;
                return match error {
                    SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                    other => {
                        retryable_internal(format!("vector reindex admission failed: {other}"))
                    }
                };
            }
        }
        let collection = self.row.knowledge.collection.clone();
        let mut knowledge_entries: Vec<KnowledgeEntry> = Vec::new();
        let mut after_entry_id: Option<String> = None;
        loop {
            let page = match list_entries_page_internal(
                &mut guard,
                &collection,
                after_entry_id.as_deref(),
                mindcore_sqlite::SERVED_KNOWLEDGE_LIST_LIMIT,
            )
            .await
            {
                SpokeResult::Ok(page) => page,
                SpokeResult::Reject(reject) => {
                    let _ = guard.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
            knowledge_entries.extend(page.entries);
            match page.next_cursor {
                Some(next) => after_entry_id = Some(next),
                None => break,
            }
        }
        let revisions: Vec<(String, i64)> = match sqlx::query_as(
            "SELECT entry_id, revision FROM knowledge_entries \
             WHERE collection = ?1 AND superseded_by IS NULL AND revoked_at IS NULL \
               AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec'",
        )
        .bind(&collection)
        .fetch_all(&mut **guard)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "knowledge revisions could not be read: {error}"
                ));
            }
        };
        let mut revisions: std::collections::HashMap<String, u64> = revisions
            .into_iter()
            .map(|(entry_id, revision)| (entry_id, u64::try_from(revision).unwrap_or(1).max(1)))
            .collect();
        let knowledge: Vec<(KnowledgeEntry, u64)> = knowledge_entries
            .into_iter()
            .map(|entry| {
                let revision = revisions
                    .remove(&entry.entry_id)
                    .or(entry.revision)
                    .unwrap_or(1)
                    .max(1);
                (entry, revision)
            })
            .collect();
        let sections: Vec<(String, String, String, String)> = match sqlx::query(
            "SELECT s.entry_id, s.section_id, s.fingerprint, si.text \
             FROM sections s \
             JOIN section_index si \
               ON si.collection = s.collection AND si.entry_id = s.entry_id \
              AND si.section_id = s.section_id \
             JOIN documents d \
               ON d.collection = s.collection AND d.entry_id = s.entry_id \
             JOIN projection_cursors c \
               ON c.collection = d.collection AND c.entry_id = d.entry_id \
             WHERE s.collection = ?1 AND c.index_ready = 1 \
               AND c.projected_version = d.version \
               AND c.projected_commit = d.commit_sha \
               AND c.compiler_version = d.compiler \
             ORDER BY s.entry_id, s.byte_start, s.section_id",
        )
        .bind(&collection)
        .fetch_all(&mut **guard)
        .await
        {
            Ok(rows) => rows
                .into_iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect(),
            Err(error) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "projected sections could not be read: {error}"
                ));
            }
        };
        let records: Vec<(String, u64, String)> = match sqlx::query(
            "SELECT r.record_id, r.revision, r.content_json \
             FROM memory_records r \
             LEFT JOIN memory_subjects s \
               ON s.space_id = r.space_id AND s.subject_id = r.subject_id \
             WHERE r.space_id = ?1 AND r.tombstone_json IS NULL \
               AND COALESCE(s.status, 'active') <> 'archived' \
             ORDER BY r.record_id",
        )
        .bind(self.row.id.as_str())
        .fetch_all(&mut **guard)
        .await
        {
            Ok(rows) => rows
                .into_iter()
                .map(|row| {
                    let revision = u64::try_from(row.get::<i64, _>(1)).unwrap_or(1).max(1);
                    let content: String = row.get(2);
                    let text = serde_json::from_str::<Value>(&content)
                        .ok()
                        .and_then(|value| {
                            value.get("text").and_then(Value::as_str).map(str::to_owned)
                        })
                        .unwrap_or(content);
                    (row.get(0), revision, text)
                })
                .collect(),
            Err(error) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "live memory records could not be read: {error}"
                ));
            }
        };
        let _ = guard.rollback().await;
        drop(lease);

        let knowledge_texts: Vec<String> = knowledge
            .iter()
            .map(|(entry, _)| knowledge_entry_text(entry))
            .collect();
        let section_texts: Vec<String> = sections
            .iter()
            .map(|(_, _, _, text)| text.clone())
            .collect();
        let record_texts: Vec<String> = records.iter().map(|(_, _, text)| text.clone()).collect();
        let mut all_texts =
            Vec::with_capacity(knowledge_texts.len() + section_texts.len() + record_texts.len());
        all_texts.extend(knowledge_texts);
        all_texts.extend(section_texts);
        all_texts.extend(record_texts);
        let (vectors, batches) = match self.embed_all(&embedder, &identity, &all_texts).await {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut next = vectors.into_iter();
        let knowledge_vectors: Vec<Vec<f32>> = next.by_ref().take(knowledge.len()).collect();
        let section_vectors: Vec<Vec<f32>> = next.by_ref().take(sections.len()).collect();
        let record_vectors: Vec<Vec<f32>> = next.collect();

        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "vector reindex write transaction could not begin: {error}"
                ))
            }
        };
        let mut stored_knowledge = 0usize;
        for ((entry, revision), vector) in knowledge.iter().zip(&knowledge_vectors) {
            let current: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
                "SELECT revision FROM knowledge_entries \
                 WHERE collection = ?1 AND entry_id = ?2 \
                   AND superseded_by IS NULL AND revoked_at IS NULL",
            )
            .bind(&collection)
            .bind(&entry.entry_id)
            .fetch_optional(&mut **guard)
            .await;
            let current = match current {
                Ok(current) => current,
                Err(error) => {
                    let _ = guard.rollback().await;
                    return retryable_internal(format!(
                        "knowledge revision could not be read: {error}"
                    ));
                }
            };
            let fresh = current
                .and_then(|revision| u64::try_from(revision).ok())
                .map(|revision| revision.max(1))
                == Some(*revision);
            if !fresh {
                continue;
            }
            if let SpokeResult::Reject(reject) = vector_store::upsert_knowledge_vector(
                &mut **guard,
                &collection,
                &entry.entry_id,
                *revision,
                &identity,
                vector,
            )
            .await
            {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
            stored_knowledge += 1;
        }
        let current_sections: Vec<(String, String, String)> = match sqlx::query_as(
            "SELECT s.entry_id, s.section_id, s.fingerprint \
             FROM sections s \
             JOIN section_index si \
               ON si.collection = s.collection AND si.entry_id = s.entry_id \
              AND si.section_id = s.section_id \
             JOIN documents d \
               ON d.collection = s.collection AND d.entry_id = s.entry_id \
             JOIN projection_cursors c \
               ON c.collection = d.collection AND c.entry_id = d.entry_id \
             WHERE s.collection = ?1 AND c.index_ready = 1 \
               AND c.projected_version = d.version \
               AND c.projected_commit = d.commit_sha \
               AND c.compiler_version = d.compiler",
        )
        .bind(&collection)
        .fetch_all(&mut **guard)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "projected section fingerprints could not be read: {error}"
                ));
            }
        };
        let live_sections: std::collections::HashMap<(String, String), String> = current_sections
            .into_iter()
            .map(|(entry_id, section_id, fingerprint)| ((entry_id, section_id), fingerprint))
            .collect();
        let mut stored_sections = 0usize;
        for ((entry_id, section_id, fingerprint, _), vector) in
            sections.iter().zip(&section_vectors)
        {
            let fresh = live_sections
                .get(&(entry_id.clone(), section_id.clone()))
                .is_some_and(|live| live == fingerprint);
            if !fresh {
                continue;
            }
            if let SpokeResult::Reject(reject) = vector_store::upsert_document_vector(
                &mut **guard,
                &collection,
                entry_id,
                section_id,
                fingerprint,
                &identity,
                vector,
            )
            .await
            {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
            stored_sections += 1;
        }
        let identity_hash = match vector_store::identity_hash(
            &identity.provider_id,
            &identity.model_id,
            &identity.model_version,
            identity.dim,
        ) {
            SpokeResult::Ok(hash) => hash,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let current_records: Vec<(String, i64)> = match sqlx::query_as(
            "SELECT r.record_id, r.revision \
             FROM memory_records r \
             LEFT JOIN memory_subjects s \
               ON s.space_id = r.space_id AND s.subject_id = r.subject_id \
             WHERE r.space_id = ?1 AND r.tombstone_json IS NULL \
               AND COALESCE(s.status, 'active') <> 'archived'",
        )
        .bind(self.row.id.as_str())
        .fetch_all(&mut **guard)
        .await
        {
            Ok(rows) => rows,
            Err(error) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "live memory record revisions could not be read: {error}"
                ));
            }
        };
        let live_records: std::collections::HashMap<String, u64> = current_records
            .into_iter()
            .map(|(record_id, revision)| (record_id, u64::try_from(revision).unwrap_or(1).max(1)))
            .collect();
        let mut stored_records = 0usize;
        for ((record_id, revision, _), vector) in records.iter().zip(&record_vectors) {
            if live_records.get(record_id) != Some(revision) {
                continue;
            }
            if let SpokeResult::Reject(reject) = vector_store::upsert_record_vector(
                &mut **guard,
                record_id,
                &identity_hash,
                *revision,
                vector,
            )
            .await
            {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
            stored_records += 1;
        }
        if let Err(error) = guard.commit().await {
            return retryable_internal(format!("vector reindex commit failed: {error}"));
        }
        SpokeResult::Ok(ReindexVectorsReport {
            document_sections: stored_sections,
            knowledge_entries: stored_knowledge,
            memory_records: stored_records,
            batches,
        })
    }

    /// The host embedder and its serving identity, when both exist.
    fn embedder_identity(&self) -> Option<(Arc<dyn Embedder>, EmbeddingIdentity)> {
        let embedder = self.providers.embedder.clone()?;
        let identity = embedder.identity()?.clone();
        Some((embedder, identity))
    }

    /// Embed every text in bounded batches outside any transaction.
    async fn embed_all(
        &self,
        embedder: &Arc<dyn Embedder>,
        identity: &EmbeddingIdentity,
        texts: &[String],
    ) -> SpokeResult<(Vec<Vec<f32>>, usize)> {
        let mut vectors = Vec::with_capacity(texts.len());
        let mut batches = 0usize;
        for chunk in texts.chunks(VECTOR_EMBED_BATCH) {
            batches += 1;
            let batch = embedder.embed_batch(chunk).await;
            let batch = match batch {
                Ok(batch) => batch,
                Err(error) => return SpokeResult::Reject(workflow_reject(error)),
            };
            if batch.len() != chunk.len() {
                return SpokeResult::Reject(workflow_reject(SpiError::EmbeddingFailed(format!(
                    "provider returned {} vectors for {} texts",
                    batch.len(),
                    chunk.len()
                ))));
            }
            for vector in batch {
                if vector.len() != identity.dim {
                    return SpokeResult::Reject(workflow_reject(SpiError::EmbeddingFailed(
                        format!(
                            "provider returned dimension {} for a {}-dimension identity",
                            vector.len(),
                            identity.dim
                        ),
                    )));
                }
                if vector.iter().any(|value| !value.is_finite())
                    || vector.iter().all(|value| *value == 0.0)
                {
                    return SpokeResult::Reject(workflow_reject(SpiError::EmbeddingFailed(
                        "provider returned an unusable vector".to_string(),
                    )));
                }
                vectors.push(vector);
            }
        }
        SpokeResult::Ok((vectors, batches))
    }

    /// Best-effort post-write vector cache fill for one knowledge entry; never fails the write.
    async fn auto_fill_knowledge(&self, entry: &KnowledgeEntry) {
        let Some((embedder, identity)) = self.embedder_identity() else {
            return;
        };
        let revision = entry.revision.unwrap_or(1).max(1);
        let text = knowledge_entry_text(entry);
        let Ok(vectors) = embedder.embed_batch(std::slice::from_ref(&text)).await else {
            return;
        };
        let Some(vector) = vectors.into_iter().next() else {
            return;
        };
        if vector.len() != identity.dim {
            return;
        }
        let Ok(mut lease) = self.connection.acquire().await else {
            return;
        };
        let Ok(mut guard) = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await else {
            return;
        };
        let current: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
            "SELECT revision FROM knowledge_entries \
             WHERE collection = ?1 AND entry_id = ?2 \
               AND superseded_by IS NULL AND revoked_at IS NULL",
        )
        .bind(&self.row.knowledge.collection)
        .bind(&entry.entry_id)
        .fetch_optional(&mut **guard)
        .await;
        let fresh = current
            .ok()
            .flatten()
            .and_then(|current| u64::try_from(current).ok().map(|current| current.max(1)))
            == Some(revision);
        if !fresh {
            let _ = guard.rollback().await;
            return;
        }
        let stored = matches!(
            vector_store::upsert_knowledge_vector(
                &mut **guard,
                &self.row.knowledge.collection,
                &entry.entry_id,
                revision,
                &identity,
                &vector,
            )
            .await,
            SpokeResult::Ok(())
        );
        if stored {
            let _ = guard.commit().await;
        } else {
            let _ = guard.rollback().await;
        }
    }

    /// Best-effort post-write vector cache fill for one memory record; never fails the write.
    async fn auto_fill_memory_record(&self, record_id: &str) {
        let Some((embedder, identity)) = self.embedder_identity() else {
            return;
        };
        let identity_hash = match vector_store::identity_hash(
            &identity.provider_id,
            &identity.model_id,
            &identity.model_version,
            identity.dim,
        ) {
            SpokeResult::Ok(hash) => hash,
            SpokeResult::Reject(_) => return,
        };
        let Ok(mut lease) = self.connection.acquire().await else {
            return;
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(_) => return,
        };
        let row: Result<Option<(i64, String)>, sqlx::Error> = sqlx::query_as(
            "SELECT revision, content_json FROM memory_records \
             WHERE record_id = ?1 AND space_id = ?2 AND tombstone_json IS NULL",
        )
        .bind(record_id)
        .bind(self.row.id.as_str())
        .fetch_optional(&mut **guard)
        .await;
        let _ = guard.rollback().await;
        drop(lease);
        let Ok(Some((revision, content))) = row else {
            return;
        };
        let revision = u64::try_from(revision).unwrap_or(1).max(1);
        let text = serde_json::from_str::<Value>(&content)
            .ok()
            .and_then(|value| value.get("text").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or(content);
        let Ok(vectors) = embedder.embed_batch(std::slice::from_ref(&text)).await else {
            return;
        };
        let Some(vector) = vectors.into_iter().next() else {
            return;
        };
        if vector.len() != identity.dim {
            return;
        }
        let Ok(mut lease) = self.connection.acquire().await else {
            return;
        };
        let Ok(mut guard) = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await else {
            return;
        };
        let current: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
            "SELECT r.revision FROM memory_records r \
             LEFT JOIN memory_subjects s \
               ON s.space_id = r.space_id AND s.subject_id = r.subject_id \
             WHERE r.record_id = ?1 AND r.space_id = ?2 AND r.tombstone_json IS NULL \
               AND COALESCE(s.status, 'active') <> 'archived'",
        )
        .bind(record_id)
        .bind(self.row.id.as_str())
        .fetch_optional(&mut **guard)
        .await;
        let fresh = current
            .ok()
            .flatten()
            .and_then(|current| u64::try_from(current).ok().map(|current| current.max(1)))
            == Some(revision);
        if !fresh {
            let _ = guard.rollback().await;
            return;
        }
        let stored = matches!(
            vector_store::upsert_record_vector(
                &mut **guard,
                record_id,
                &identity_hash,
                revision,
                &vector,
            )
            .await,
            SpokeResult::Ok(())
        );
        if stored {
            let _ = guard.commit().await;
        } else {
            let _ = guard.rollback().await;
        }
    }

    /// Best-effort post-write vector fill for the written document's projected sections.
    async fn auto_fill_documents(&self, entry_id: &str) {
        let Some((embedder, identity)) = self.embedder_identity() else {
            return;
        };
        let Some(port) = self.knowledge_port() else {
            return;
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(_) => return,
        };
        let collection = self.row.knowledge.collection.clone();
        if let SpokeResult::Reject(_) = port.ensure(&scope, &collection).await {
            return;
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return,
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(_) => return,
        };
        let sections: Vec<(String, String, String)> = match sqlx::query(
            "SELECT s.section_id, s.fingerprint, si.text \
             FROM sections s \
             JOIN section_index si \
               ON si.collection = s.collection AND si.entry_id = s.entry_id \
              AND si.section_id = s.section_id \
             JOIN documents d \
               ON d.collection = s.collection AND d.entry_id = s.entry_id \
             JOIN projection_cursors c \
               ON c.collection = d.collection AND c.entry_id = d.entry_id \
             WHERE s.collection = ?1 AND s.entry_id = ?2 AND c.index_ready = 1 \
               AND c.projected_version = d.version \
               AND c.projected_commit = d.commit_sha \
               AND c.compiler_version = d.compiler \
             ORDER BY s.byte_start, s.section_id",
        )
        .bind(&collection)
        .bind(entry_id)
        .fetch_all(&mut **guard)
        .await
        {
            Ok(rows) => rows
                .into_iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect(),
            Err(_) => {
                let _ = guard.rollback().await;
                return;
            }
        };
        let _ = guard.rollback().await;
        drop(lease);
        if sections.is_empty() {
            return;
        }
        let texts: Vec<String> = sections.iter().map(|(_, _, text)| text.clone()).collect();
        let (vectors, _) = match self.embed_all(&embedder, &identity, &texts).await {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(_) => return,
        };
        let Ok(mut lease) = self.connection.acquire().await else {
            return;
        };
        let Ok(mut guard) = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await else {
            return;
        };
        let current: Result<Vec<(String, String)>, sqlx::Error> = sqlx::query_as(
            "SELECT s.section_id, s.fingerprint \
             FROM sections s \
             JOIN section_index si \
               ON si.collection = s.collection AND si.entry_id = s.entry_id \
              AND si.section_id = s.section_id \
             JOIN documents d \
               ON d.collection = s.collection AND d.entry_id = s.entry_id \
             JOIN projection_cursors c \
               ON c.collection = d.collection AND c.entry_id = d.entry_id \
             WHERE s.collection = ?1 AND s.entry_id = ?2 AND c.index_ready = 1 \
               AND c.projected_version = d.version \
               AND c.projected_commit = d.commit_sha \
               AND c.compiler_version = d.compiler",
        )
        .bind(&collection)
        .bind(entry_id)
        .fetch_all(&mut **guard)
        .await;
        let Ok(current) = current else {
            let _ = guard.rollback().await;
            return;
        };
        let live: std::collections::HashMap<String, String> = current.into_iter().collect();
        let mut failed = false;
        for ((section_id, fingerprint, _), vector) in sections.iter().zip(&vectors) {
            if live.get(section_id) != Some(fingerprint) {
                continue;
            }
            if matches!(
                vector_store::upsert_document_vector(
                    &mut **guard,
                    &collection,
                    entry_id,
                    section_id,
                    fingerprint,
                    &identity,
                    vector,
                )
                .await,
                SpokeResult::Reject(_)
            ) {
                failed = true;
                break;
            }
        }
        if failed {
            let _ = guard.rollback().await;
        } else {
            let _ = guard.commit().await;
        }
    }

    /// The standard view of one primary-collection entry named by its opaque v1 id. The Mind is
    /// the handle's own, never an argument; a handle opened without an authenticated composition
    /// or without a scoped entry answers `NOT_AUTHORIZED` before any read.
    pub async fn knowledge_view(
        &self,
        entry_id: &str,
        layers: Vec<KnowledgeViewLayer>,
    ) -> SpokeResult<KnowledgeViewEntry> {
        if let SpokeResult::Reject(reject) = self.admit_live_mind().await {
            return SpokeResult::Reject(reject);
        }
        let (scoped, _, scope) = match self.scoped_scope() {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        scoped
            .view(&scope, entry_id, KnowledgeViewRequest { layers })
            .await
    }

    /// The standard view of the handle's primary collection.
    pub async fn knowledge_view_list(
        &self,
        layers: Vec<KnowledgeViewLayer>,
    ) -> SpokeResult<Vec<KnowledgeViewEntry>> {
        if let SpokeResult::Reject(reject) = self.admit_live_mind().await {
            return SpokeResult::Reject(reject);
        }
        let (scoped, _, scope) = match self.scoped_scope() {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        scoped.list(&scope, KnowledgeViewRequest { layers }).await
    }

    /// Hydrate the exact handles this Mind's scoped entry issued; any other handle is omitted.
    pub async fn knowledge_hydrate(
        &self,
        handles: Vec<HydrationHandle>,
    ) -> SpokeResult<KnowledgeHydrateResponse> {
        if let SpokeResult::Reject(reject) = self.admit_live_mind().await {
            return SpokeResult::Reject(reject);
        }
        let (scoped, principal, scope) = match self.scoped_scope() {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        scoped.hydrate(principal, &scope, handles).await
    }

    /// The retained container read: the handle's primary collection unless one is named, with the
    /// same layer validation and continuation the wire tool applies.
    pub async fn knowledge_container_view(
        &self,
        collection: Option<&str>,
        path: &str,
        layers: Vec<ViewLayer>,
        after: Option<ContainerAfter>,
    ) -> SpokeResult<ContainerView> {
        let (scoped, _, scope) = match self.scoped_scope() {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        scoped
            .container(&scope, collection, path, &layers, after)
            .await
    }

    /// The wire spelling of the container read: the raw layer tokens and the tool's wire value.
    ///
    /// This is a wire adapter, not a second semantic face: it runs [`Mind::knowledge_container_view`]'s
    /// own scope resolution and delegates the one selection, path-first validation and derivation
    /// to [`ScopedKnowledge::container_wire`]. It constructs no admission and clones no selection.
    pub async fn knowledge_container_view_wire(
        &self,
        collection: Option<&str>,
        path: &str,
        layers: &[String],
        after: Option<ContainerAfter>,
    ) -> SpokeResult<Value> {
        let (scoped, _, scope) = match self.scoped_scope() {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        scoped
            .container_wire(&scope, collection, path, layers, after)
            .await
    }

    /// One document version inside the handle's admitted read set, as the tool's wire value. The
    /// opened Mind's bound scope is the only identity; no principal is supplied beside it.
    pub async fn knowledge_history_get(
        &self,
        document: &DocumentRef,
        revision: u64,
    ) -> SpokeResult<Value> {
        let (scoped, _, scope) = match self.scoped_scope() {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        scoped.history(&scope, document, revision).await
    }

    /// Delete one document through the write gate, answering its tombstone projection.
    pub async fn knowledge_delete_document(
        &self,
        document: &DocumentRef,
        request_id: &str,
    ) -> SpokeResult<DeletedDocument> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let (scoped, _, scope) = match self.scoped_scope() {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        scoped.delete(&scope, document, request_id).await
    }

    /// The receipt this handle's own principal holds for one memory operation and caller key.
    ///
    /// The lookup is the dedup namespace's own: this Mind as the space, the authenticated caller as
    /// the requester, and the operation and key exactly as the caller names them. Another
    /// principal's receipt under the same key is invisible here, and a receipt body the retention
    /// sweep reclaimed reads as absent rather than as a second answer.
    ///
    /// The live Mind admission, the operation's own capability coverage and the receipt read share
    /// one deferred transaction, so no receipt answers under coverage its write path no longer
    /// holds. The subject-scoped Memory operations admit a retained receipt under the subject its
    /// stored result names, resolved from the same transaction's metadata rows (a review under the
    /// candidate it consumed, so the decision's immutable capture placement is what is checked). A
    /// key with no retained row — never written, or reclaimed — names no subject, so the lookup
    /// requires at least one live grant carrying the operation's capabilities instead: a caller
    /// holding only an unrelated grant is refused without learning whether the key exists. A
    /// retained result that names no resolvable subject keeps the space-wide requirement, so it
    /// fails closed for a subject-scoped grant rather than guessing a subject. A name this surface
    /// never filed is the caller's own input mistake, refused `INVALID_INPUT`.
    pub async fn memory_write_receipt(
        &self,
        operation: &str,
        idempotency_key: &str,
    ) -> SpokeResult<Option<MemoryWriteReceipt>> {
        // A handle without the authenticated composition reads no receipt: it has no admitted
        // scope to attribute one to, exactly as its other served reads answer.
        if self.frame.is_none() {
            return not_authorized();
        }
        let Some(capabilities) = receipt_capabilities(operation) else {
            return reject(
                SpokeRejectCode::InvalidInput,
                format!("{operation} is not a receipted memory operation"),
                "terminal",
            );
        };
        let key = ReceiptKey {
            space: SpaceId::new(self.row.id.as_str()),
            requester: self.caller.clone(),
            operation: operation.to_owned(),
            idempotency_key: idempotency_key.to_owned(),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the receipt read transaction could not begin: {error}"
                ))
            }
        };
        match crate::spoke::admitted_mind_in(&mut guard, self.caller.as_str(), self.row.id.as_str())
            .await
        {
            Ok(_) => {}
            Err(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        // The Memory operations write under a subject's own coverage, so a retained receipt is
        // admitted under the subject its stored result names. A key with no retained row names no
        // subject, so it instead requires one live grant carrying the operation's capabilities: a
        // caller holding only an unrelated grant learns nothing about whether the key exists. A
        // retained result that names no resolvable subject keeps the space-wide requirement, so it
        // fails closed for a subject-scoped grant instead of guessing a subject.
        let subject_scoped = matches!(operation, "memory.capture" | "memory.candidates.review");
        let hit = if subject_scoped {
            match LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *guard, &key)) {
                Ok(hit) => hit,
                Err(_) => {
                    let _ = guard.rollback().await;
                    return retryable_internal("the memory receipt could not be read");
                }
            }
        } else {
            None
        };
        let admission = match (&hit, subject_scoped) {
            (Some(ReceiptRead::Retained(receipt)), true) => {
                match receipt_subject(&mut guard, &key.space, operation, receipt).await {
                    SpokeResult::Ok(Some((subject_id, placement))) => {
                        self.adapter
                            .require_receipt_grants(
                                &mut guard,
                                &principal(&self.caller),
                                self.row.id.as_str(),
                                &subject_id,
                                &placement,
                                capabilities,
                            )
                            .await
                    }
                    SpokeResult::Ok(None) => {
                        self.adapter
                            .require_space_grants(
                                &mut guard,
                                &principal(&self.caller),
                                self.row.id.as_str(),
                                capabilities,
                            )
                            .await
                    }
                    SpokeResult::Reject(reject) => {
                        let _ = guard.rollback().await;
                        return SpokeResult::Reject(reject);
                    }
                }
            }
            (_, true) => {
                self.adapter
                    .require_any_grant(
                        &mut guard,
                        &principal(&self.caller),
                        self.row.id.as_str(),
                        capabilities,
                    )
                    .await
            }
            _ => {
                self.adapter
                    .require_space_grants(
                        &mut guard,
                        &principal(&self.caller),
                        self.row.id.as_str(),
                        capabilities,
                    )
                    .await
            }
        };
        if let Err(error) = admission {
            let _ = guard.rollback().await;
            return match error {
                // One fixed envelope for every lookup state (retained, absent and reclaimed) and
                // every operation-capability admission path, so a caller holding only an unrelated
                // grant learns nothing from the refusal's message about whether the key exists.
                SpiError::Settlement(reject) if reject.code == SpokeRejectCode::NotAuthorized => {
                    not_authorized()
                }
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("the receipt admission failed: {other}")),
            };
        }
        let hit = match hit {
            Some(hit) => Some(hit),
            // An absent or reclaimed subject-scoped key was already answered above.
            None if subject_scoped => None,
            None => {
                match LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *guard, &key)) {
                    Ok(hit) => hit,
                    Err(_) => {
                        let _ = guard.rollback().await;
                        return retryable_internal("the memory receipt could not be read");
                    }
                }
            }
        };
        let _ = guard.rollback().await;
        match hit {
            Some(ReceiptRead::Retained(receipt)) => {
                SpokeResult::Ok(Some(MemoryWriteReceipt::of(*receipt)))
            }
            _ => SpokeResult::Ok(None),
        }
    }

    /// Resolve one of the handle's own document writes from the authenticated port it retained at
    /// open, with this handle's own admitted scope.
    ///
    /// The decider and its admission are the retained port's — the same one `write_document`
    /// writes through — so a handle composed without the hosted session seam still resolves its
    /// document receipts, under live grants, and never on a caller-supplied scope. The lookup runs
    /// after the handle's live Mind admission, so a revoked grant refuses `NOT_AUTHORIZED` before
    /// the port reads.
    pub async fn document_write_receipt(
        &self,
        request_id: &str,
        digest: Option<&str>,
    ) -> SpokeResult<ServedWriteReceipt> {
        if let SpokeResult::Reject(reject) = self.admit_live_mind().await {
            return SpokeResult::Reject(reject);
        }
        let Some(port) = self.knowledge_port() else {
            return not_authorized();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        port.write_receipt(&scope, request_id, digest).await
    }

    /// Resolve one of the handle's own document writes from its recorded receipt, after the
    /// handle's live Mind admission: a revoked grant refuses `NOT_AUTHORIZED` before the read.
    pub async fn knowledge_write_receipt(
        &self,
        request_id: &str,
        digest: Option<&str>,
    ) -> SpokeResult<ServedWriteReceipt> {
        if let SpokeResult::Reject(reject) = self.admit_live_mind().await {
            return SpokeResult::Reject(reject);
        }
        let (scoped, _, scope) = match self.scoped_scope() {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        scoped.write_receipt(&scope, request_id, digest).await
    }

    /// Assemble one frame from its complete replay request, through the authenticated
    /// composition the handle opened with and the handle's own pool. Document,
    /// retrieval and rule dependencies come from that `FrameComposition`. A request
    /// naming another Mind is refused before delegation: the handle is the frame's
    /// Mind, never an argument.
    pub async fn assemble_frame(&self, arguments: Value) -> SpokeResult<Value> {
        let Some(frame) = &self.frame else {
            return not_authorized();
        };
        if let Some(mind_id) = arguments.get("mind_id").and_then(Value::as_str) {
            if mind_id != self.row.id.as_str() {
                return reject(
                    SpokeRejectCode::InvalidInput,
                    "frame request does not name this Mind",
                    "not_retryable",
                );
            }
        }
        crate::frame_tool::assemble_in_composition(frame, &self.connection, false, arguments).await
    }

    /// The authenticated knowledge port this handle retained at open, when the host supplied the
    /// composition.
    pub(crate) fn knowledge_port(&self) -> Option<&Arc<MindKnowledgePort>> {
        self.port.as_ref()
    }

    /// The document write split the retained port was composed over: the batch driver writes
    /// through it, never through a second split.
    pub(crate) fn documents_split(
        &self,
    ) -> Option<&Arc<crate::spoke::entry::split::SplitKnowledgePort>> {
        self.port.as_ref().and_then(|port| port.split())
    }

    /// The tenant-bound principal for document history operations that take an explicit caller.
    pub(crate) fn authenticated_principal(&self) -> Option<&Principal> {
        self.frame.as_ref().map(|frame| frame.principal())
    }

    /// The scope the authenticated document operations run on: the Mind this handle opened, bound
    /// to the caller and tenant the composition resolved at open.
    pub(crate) fn authenticated_scope(&self) -> SpokeResult<Scope> {
        let Some(principal) = self.authenticated_principal() else {
            return not_authorized();
        };
        let Some(tenant) = principal_tenant(principal) else {
            return not_authorized();
        };
        let mut scope = crate::base_scope(self.row.id.as_str().to_string());
        bind_caller(
            &mut scope,
            &principal.principal_id,
            tenant,
            IN_PROCESS_SESSION,
        );
        match validate_admission_scope(&scope) {
            SpokeResult::Ok(()) => SpokeResult::Ok(scope),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The served face's live Mind admission, before any standard request is interpreted: a
    /// handle whose last live grant expired or was revoked answers the fixed target-free refusal,
    /// not a v1 identity diagnostic.
    async fn admit_live_mind(&self) -> SpokeResult<()> {
        let Some(frame) = &self.frame else {
            return not_authorized();
        };
        match crate::spoke::admitted_mind(
            &self.connection,
            frame.principal().principal_id.as_str(),
            self.row.id.as_str(),
        )
        .await
        {
            Ok(_) => SpokeResult::Ok(()),
            Err(reject) if crate::spoke::is_mind_admission_refusal(&reject) => {
                SpokeResult::Reject(reject)
            }
            Err(_) => retryable_internal("the live Mind admission could not be read"),
        }
    }

    /// The scope every facade read runs on: the Mind this handle opened, bound to the caller and
    /// tenant the authenticated composition resolved at open. The in-process form has no
    /// connection, so its write attribution carries one fixed session.
    fn scoped_scope(&self) -> SpokeResult<(&Arc<ScopedKnowledge>, &Principal, Scope)> {
        let Some(scoped) = &self.scoped else {
            return not_authorized();
        };
        let Some(frame) = &self.frame else {
            return not_authorized();
        };
        let principal = frame.principal();
        let Some(tenant) = principal_tenant(principal) else {
            return not_authorized();
        };
        let mut scope = crate::base_scope(self.row.id.as_str().to_string());
        bind_caller(
            &mut scope,
            &principal.principal_id,
            tenant,
            IN_PROCESS_SESSION,
        );
        match validate_admission_scope(&scope) {
            SpokeResult::Ok(()) => SpokeResult::Ok((scoped, principal, scope)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The wire form of one SPOKE request DTO with this Mind's identity forced: a request whose
    /// `space_id` names another Mind is refused before any transaction opens, and the space the
    /// adapter sees is always the opened one.
    fn forced_request<T: serde::Serialize>(&self, request: &T) -> SpokeResult<Value> {
        let mut body = match serde_json::to_value(request) {
            Ok(body) => body,
            Err(error) => {
                return retryable_internal(format!("the request could not be rendered: {error}"))
            }
        };
        if body.get("space_id").and_then(Value::as_str) != Some(self.row.id.as_str()) {
            return reject(
                SpokeRejectCode::InvalidInput,
                "the request's space_id must name this Mind",
                "terminal",
            );
        }
        body["space_id"] = json!(self.row.id.as_str());
        SpokeResult::Ok(body)
    }

    /// Resolve one single-transaction mutation's stage into its pinned response: the adapter's
    /// own rows commit with the staging transaction, and a refusal or any other stage rolls it
    /// back.
    async fn commit_ready<T: serde::de::DeserializeOwned>(
        &self,
        operation: &str,
        staged: SpokeResult<MemoryStage>,
        guard: TransactionGuard<'_>,
    ) -> SpokeResult<T> {
        let body = match staged {
            SpokeResult::Ok(MemoryStage::Ready(body)) => body,
            SpokeResult::Ok(stage) => {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "{operation} answered an unexpected stage: {stage:?}"
                ));
            }
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let Err(error) = guard.commit().await {
            return uncertain(format!("{operation} committed an unknown outcome: {error}"));
        }
        match serde_json::from_value(body) {
            Ok(response) => SpokeResult::Ok(response),
            Err(error) => uncertain(format!(
                "{operation}'s committed response does not match its schema: {error}"
            )),
        }
    }

    /// The one staged-settlement fold: stage → publish → settle.
    ///
    /// The accepted publication job owns the caller's lease from `BEGIN IMMEDIATE` through the
    /// staging, the fresh/retained classification, the receipt and intent reads, the synchronous
    /// Git publication and the observed staging terminal; only then does the lease return. A
    /// `JournalPending` stage publishes the intent's targets before the staging is durable, so a
    /// refused publication rolls everything back and the same idempotency key can be repeated;
    /// `Ready` is the adapter's committed answer — a replay's receipt already exists, while a
    /// fresh no-op (a promotion to the record's own scope) wrote its receipt on this transaction —
    /// and an `OUTCOME_UNCERTAIN` refusal continues a receipt that is already pending. Settlement
    /// runs on a second transaction, and any failure from there answers `OUTCOME_UNCERTAIN`
    /// because durable work may be outstanding.
    async fn settle_staged<T: serde::de::DeserializeOwned>(
        &self,
        call: StagedCall<'_>,
        lease: ConnectionLease,
        deadline: std::time::Instant,
        stage: impl FnOnce(&mut Transaction<'_, Sqlite>) -> SpokeResult<MemoryStage> + Send + 'static,
    ) -> SpokeResult<T> {
        match self
            .settle_staged_with_receipt(call, lease, deadline, stage)
            .await
        {
            SpokeResult::Ok((response, _, _)) => SpokeResult::Ok(response),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// [`Self::settle_staged`]'s receipt: the same fold, answering the receipt the write settled
    /// under and whether this call merely replayed one. A ready body replays a receipt that already
    /// exists, read on the staging transaction; a pending one is settled and read again before the
    /// settlement commits. Neither answer is a lookup after the write is durable, so no committed
    /// write can be followed by a refusal.
    async fn settle_staged_with_receipt<T: serde::de::DeserializeOwned>(
        &self,
        call: StagedCall<'_>,
        lease: ConnectionLease,
        deadline: std::time::Instant,
        stage: impl FnOnce(&mut Transaction<'_, Sqlite>) -> SpokeResult<MemoryStage> + Send + 'static,
    ) -> SpokeResult<(T, MemoryWriteReceipt, bool)> {
        let StagedCall {
            operation,
            begin_failure,
            idempotency_key,
            publish_mode,
        } = call;
        let space = SpaceId::new(self.row.id.as_str());
        let job_space = space.clone();
        let job_adapter = self.adapter.clone();
        let publisher = self.publisher.as_ref().map(Arc::clone);
        let key = ReceiptKey {
            space: space.clone(),
            requester: CallerId::new(self.caller.as_str()),
            operation: operation.to_string(),
            idempotency_key: idempotency_key.to_string(),
        };
        let job_key = key.clone();
        let operation_owned = operation.to_string();
        let begin_failure = begin_failure.to_string();
        let services = self.services.clone();
        let publish = mindcore_spi::off_caller_guarded(
            &services,
            lease,
            // The host refused the submission before the job ran, so the job never opened a
            // transaction: returning the unopened lease is the whole release.
            |lease: ConnectionLease| drop(lease),
            move |cancelled: mindcore_spi::Cancelled, mut lease: ConnectionLease| {
                // The commit decision runs after the answer exists, so it is the one place that can
                // say which staging a terminal the fence could not observe left behind.
                let mut terminal: Option<StageTerminal> = None;
                let mut committed = false;
                let mut ready_receipt: Option<Box<ReviewReceiptIr>> = None;
                let fenced = lease.fenced_until(
                    deadline,
                    |transaction| {
                        let staged = stage(transaction);
                        // A ready body replays a receipt that already exists; reading it on this
                        // transaction keeps the answer from needing a lookup after the commit.
                        if matches!(&staged, SpokeResult::Ok(MemoryStage::Ready(_))) {
                            if let Ok(Some(ReceiptRead::Retained(receipt))) = LocalExecutor::run(
                                SqliteMemoryRepository.review_receipt(&mut *transaction, &job_key),
                            ) {
                                ready_receipt = Some(receipt);
                            }
                        }
                        publish_staged(
                            transaction,
                            &job_adapter,
                            staged,
                            &operation_owned,
                            &job_key,
                            &job_space,
                            PublishPlan::new(publisher.as_ref(), publish_mode),
                        )
                    },
                    |answer: &StagedAnswer| {
                        terminal = Some(StageTerminal::of(answer));
                        committed = match answer {
                            // A ready body is the adapter's whole work: it commits unless the
                            // caller is already gone.
                            StagedAnswer::Ready(_) | StagedAnswer::Settled { .. } => {
                                !cancelled.is_cancelled()
                            }
                            StagedAnswer::Pending {
                                fresh, published, ..
                            } => *fresh && published.is_ok() && !cancelled.is_cancelled(),
                            StagedAnswer::Rejected(_) => false,
                        };
                        committed
                    },
                );
                match fenced {
                    Ok(answer) => SpokeResult::Ok(PublishedStage {
                        answer,
                        committed,
                        receipt: ready_receipt,
                    }),
                    // A refused `BEGIN` ran no work and left the lease usable, so the caller's own
                    // begin-failure message is the one it already knows. A terminal the database did
                    // not answer retired the lease; the answer says which staging is now unproven.
                    Err(error) => match terminal {
                        None => retryable_internal(format!("{begin_failure}: {error}")),
                        Some(StageTerminal::Ready) => uncertain(format!(
                            "{operation_owned}'s ready transaction committed an unknown outcome: \
                             {error}"
                        )),
                        Some(StageTerminal::Settled(receipt_id)) => uncertain(format!(
                            "{operation_owned}'s pure-SQLite transaction for receipt {receipt_id} \
                             committed an unknown outcome: {error}"
                        )),
                        Some(StageTerminal::Pending(receipt_id)) => uncertain(format!(
                            "publication of receipt {receipt_id} could not complete its staging \
                             transaction: {error}"
                        )),
                        Some(StageTerminal::Refused) => uncertain(format!(
                            "{operation_owned} could not complete its staging transaction: {error}"
                        )),
                    },
                }
            },
        )
        .await;
        let staged = match publish {
            Ok(staged) => staged,
            // The host never answered the publication, so whether this call was fresh or a retained
            // recovery is unknown and no stage exists to classify. Uncertainty is the only sound
            // answer for both worlds, keeping the host's own `Settlement` details; a retained
            // receipt stays resolvable by the same key rather than being retried blind.
            Err(error) => {
                let message = format!("the publication task failed to join: {error}");
                return SpokeResult::Reject(SpokeReject {
                    code: SpokeRejectCode::OutcomeUncertain,
                    message,
                    details: match error {
                        SpiError::Settlement(reject) => reject.details,
                        _ => None,
                    },
                });
            }
        };
        let PublishedStage {
            answer,
            committed,
            receipt: ready_receipt,
        } = match staged {
            SpokeResult::Ok(published) => published,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let (receipt_id, fresh, published) = match answer {
            StagedAnswer::Ready(body) => {
                if !committed {
                    // The caller was gone before the terminal, so the body was rolled back: it is
                    // no success answer.
                    return uncertain(format!(
                        "{operation}'s ready transaction was rolled back before it committed"
                    ));
                }
                let Some(receipt) = ready_receipt else {
                    return retryable_internal(format!(
                        "the receipt {operation} replays could not be read"
                    ));
                };
                return match serde_json::from_value(body) {
                    Ok(response) => {
                        SpokeResult::Ok((response, MemoryWriteReceipt::of(*receipt), true))
                    }
                    Err(error) => retryable_internal(format!(
                        "the adapter's ready answer does not match its schema: {error}"
                    )),
                };
            }
            StagedAnswer::Settled {
                receipt_id,
                body,
                receipt,
            } => {
                if !committed {
                    return uncertain(format!(
                        "{operation}'s pure-SQLite transaction for receipt {receipt_id} was rolled \
                         back before it committed"
                    ));
                }
                return match serde_json::from_value(body) {
                    Ok(response) => {
                        SpokeResult::Ok((response, MemoryWriteReceipt::of(*receipt), false))
                    }
                    Err(error) => uncertain(format!(
                        "the settled receipt {receipt_id} does not match its schema: {error}"
                    )),
                };
            }
            StagedAnswer::Rejected(reject) => return SpokeResult::Reject(reject),
            StagedAnswer::Pending {
                receipt_id,
                fresh,
                published,
            } => (receipt_id, fresh, published),
        };
        let recovery_fault = |message: String| {
            if fresh {
                retryable_internal(message)
            } else {
                uncertain(message)
            }
        };
        if let Err(error) = published {
            return match error {
                // A fresh stage has not committed, so the refusal travels as it is; a retained
                // receipt already has, so the failure answers the uncertain outcome instead.
                SpiError::Settlement(reject) if fresh => SpokeResult::Reject(reject),
                SpiError::Settlement(reject) => uncertain(format!(
                    "publication of receipt {receipt_id} failed after it was staged: {}: {}",
                    reject.code, reject.message
                )),
                other => recovery_fault(format!("publication failed: {other}")),
            };
        }
        if fresh && !committed {
            // The staging was rolled back before its terminal, so nothing is durable and no
            // settlement may run on a receipt that does not exist.
            return uncertain(format!(
                "publication of receipt {receipt_id} was rolled back before its staging committed"
            ));
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => {
                return uncertain(format!(
                    "settlement connection for receipt {receipt_id} is unavailable"
                ))
            }
        };
        let mut settlement = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return uncertain(format!(
                    "settlement transaction for receipt {receipt_id} could not begin: {error}"
                ))
            }
        };
        let settled = self
            .adapter
            .settle_journal(&mut settlement, &space, &receipt_id)
            .await;
        let body = match settled {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => {
                let _ = settlement.rollback().await;
                return uncertain(format!(
                    "settlement of receipt {receipt_id} failed after it was staged: {}: {}",
                    reject.code, reject.message
                ));
            }
        };
        let receipt =
            match LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *settlement, &key))
            {
                Ok(Some(ReceiptRead::Retained(receipt))) => receipt,
                _ => {
                    let _ = settlement.rollback().await;
                    return uncertain(format!(
                        "settlement of receipt {receipt_id} did not retain its receipt"
                    ));
                }
            };
        if let Err(error) = settlement.commit().await {
            return uncertain(format!(
                "settlement of receipt {receipt_id} committed an unknown outcome: {error}"
            ));
        }
        match serde_json::from_value(body) {
            Ok(response) => SpokeResult::Ok((response, MemoryWriteReceipt::of(*receipt), false)),
            Err(error) => uncertain(format!(
                "the settled receipt {receipt_id} does not match its schema: {error}"
            )),
        }
    }

    /// Dismiss one pending candidate and answer the settled receipt, not a `MemoryStage`.
    ///
    /// When no journal publisher is bound, fresh dismissals settle atomically in a single SQLite
    /// transaction and are allowed under `AccessMode::SharedSqlite` as well as `ReadWrite`
    /// (`AccessMode::ReadOnly` refuses `READ_ONLY_SECONDARY`). When a publisher is bound, the
    /// handle requires exclusive `AccessMode::ReadWrite` and runs the same stage → publish → settle
    /// fold `review` runs, without the records a decision stages. The candidate's admission,
    /// revision and idempotency semantics are the adapter's.
    pub async fn dismiss_candidate(
        &self,
        request: &MemoryCandidatesDismissRequest,
    ) -> SpokeResult<MemoryCandidatesDismissResponse> {
        let (writable, publish_mode) = self.ensure_settle_writable();
        if let SpokeResult::Reject(reject) = writable {
            return SpokeResult::Reject(reject);
        }
        let idempotency_key = request.idempotency_key.as_str();
        let body = match self.forced_request(request) {
            SpokeResult::Ok(body) => body,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let deadline = std::time::Instant::now() + self.connection.acquire_timeout();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let lease = match self.connection.acquire_with_timeout(remaining).await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let adapter = self.adapter.clone();
        let caller = principal(&self.caller);
        self.settle_staged(
            StagedCall {
                operation: "memory.candidates.dismiss",
                begin_failure: "the dismissal staging transaction could not begin",
                idempotency_key,
                publish_mode,
            },
            lease,
            deadline,
            move |transaction| {
                LocalExecutor::run(adapter.dismiss_candidate(transaction, &caller, body))
            },
        )
        .await
    }

    /// Review one pending candidate and answer the settled receipt, not a `MemoryStage`.
    ///
    /// When no journal publisher is bound, fresh decisions settle atomically in a single SQLite
    /// transaction and are allowed under `AccessMode::SharedSqlite` as well as `ReadWrite`
    /// (`AccessMode::ReadOnly` refuses `READ_ONLY_SECONDARY`). Retained unsettled receipts from a
    /// prior publisher-bound run still answer `OUTCOME_UNCERTAIN` without a publisher.
    ///
    /// When a journal publisher is bound, the handle requires exclusive `AccessMode::ReadWrite` and
    /// the fold stages the whole decision inside one immediate-write transaction, reads the staged
    /// intent on it and publishes the owed targets before the staging is durable: a refused
    /// publication rolls everything back — no record, no intent, a pending candidate — and the same
    /// idempotency key can be repeated. Only after a successful publication does the staging
    /// commit; settlement then runs on a second transaction, and any failure from there answers
    /// `OUTCOME_UNCERTAIN` because durable work may be outstanding.
    ///
    /// Every read the decision rests on — the candidate's status and revision, the admission
    /// read behind a live candidate — happens inside the accepted job too: the caller's
    /// transaction is the job's, so no read runs on one it still owns.
    pub async fn review(
        &self,
        candidate_id: &str,
        decision: &Decision,
        idempotency_key: &str,
    ) -> SpokeResult<MemoryCandidatesReviewResponse> {
        match self
            .review_with_receipt(candidate_id, decision, idempotency_key)
            .await
        {
            SpokeResult::Ok(outcome) => SpokeResult::Ok(outcome.response),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// [`Self::review`] answering the receipt it settled: the candidate's own admission runs in
    /// the staging transaction, a repeated key reports the receipt that transaction already holds,
    /// and a fresh decision settles and reads the receipt back before committing — inside the same
    /// SQLite transaction when no publisher is bound (allowed under `ReadWrite` and `SharedSqlite`),
    /// or during the second settlement transaction when a publisher is bound (exclusive `ReadWrite`
    /// only). Retained unsettled receipts from a prior publisher-bound run still answer
    /// `OUTCOME_UNCERTAIN` without a publisher. The returned receipt is therefore the committed row
    /// itself, never a lookup after the write.
    ///
    /// The caller key is judged first: an empty, over-128-byte or control-carrying key refuses
    /// `INVALID_INPUT` before any transaction opens, so a refused review stages nothing.
    pub async fn review_with_receipt(
        &self,
        candidate_id: &str,
        decision: &Decision,
        idempotency_key: &str,
    ) -> SpokeResult<MemoryWriteOutcome<MemoryCandidatesReviewResponse>> {
        let (writable, publish_mode) = self.ensure_settle_writable();
        if let SpokeResult::Reject(reject) = writable {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = validate_idempotency_key(idempotency_key) {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = lint_review_decision(decision) {
            return SpokeResult::Reject(reject);
        }
        let space = SpaceId::new(self.row.id.as_str());
        let caller = principal(&self.caller);
        let adapter = self.adapter.clone();
        let candidate_id = candidate_id.to_string();
        let decision = decision.clone();
        let job_key = idempotency_key.to_string();
        let deadline = std::time::Instant::now() + self.connection.acquire_timeout();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let lease = match self.connection.acquire_with_timeout(remaining).await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        match self
            .settle_staged_with_receipt(
                StagedCall {
                    operation: "memory.candidates.review",
                    begin_failure: "review staging transaction could not begin",
                    idempotency_key,
                    publish_mode,
                },
                lease,
                deadline,
                move |transaction| {
                    LocalExecutor::run(review_stage(
                        transaction,
                        &adapter,
                        &caller,
                        &space,
                        &candidate_id,
                        &decision,
                        &job_key,
                    ))
                },
            )
            .await
        {
            SpokeResult::Ok((response, receipt, replayed)) => {
                if !replayed {
                    for record_id in response_record_ids(&response) {
                        self.auto_fill_memory_record(&record_id).await;
                    }
                }
                SpokeResult::Ok(MemoryWriteOutcome {
                    response,
                    receipt,
                    replayed,
                })
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Read this Mind's judgment over one read transaction, rolled back after the read. The
    /// collection and carrier entry the transaction reads are the row's own — resolved from the
    /// admitted Mind at `open`, never from the caller — so a space-wide `knowledge_read` grant
    /// authorizes exactly the Mind that is read. A fresh carrier answers `None`; after one
    /// record, the judgment's records and the derived `MindState`. The record list is the one
    /// `derive_mind_state` already owns: the validated view is the single extraction, projected
    /// once into the wire state and moved into the answer. The facade is convenience, not a
    /// sandbox: it applies no disclosure predicate, because `knowledge_get` on the same handle
    /// returns the stored carrier verbatim and an in-process caller already holds the store.
    /// Disclosure is the served surface's duty; [`MemoryAdapter::read_cognition`] applies it.
    pub async fn cognition_read(&self) -> SpokeResult<Option<Cognition>> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "cognition read transaction could not begin: {error}"
                ))
            }
        };
        let admission = self
            .adapter
            .require_space_grants(
                &mut guard,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["knowledge_read"],
            )
            .await;
        if let Err(error) = admission {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(workflow_reject(error));
        }
        let carrier = match read_entry(
            &mut guard,
            &self.row.knowledge.collection,
            &self.row.carrier_entry_id,
        )
        .await
        {
            SpokeResult::Ok(carrier) => carrier,
            SpokeResult::Reject(reject) => {
                let _ = guard.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let _ = guard.rollback().await;
        let revision = match carrier.revision {
            Some(revision) => revision,
            None => {
                return reject(
                    SpokeRejectCode::InternalError,
                    format!(
                        "carrier {} holds no assigned revision",
                        self.row.carrier_entry_id
                    ),
                    "terminal",
                )
            }
        };
        let view = match mindcore_base::cognition::derive_mind_state(&carrier) {
            Ok(view) => view,
            Err(mindcore_base::cognition::MindError::NoRecords) => return SpokeResult::Ok(None),
            Err(error) => {
                return reject(
                    SpokeRejectCode::InternalError,
                    format!(
                        "carrier {} cannot be derived: {error}",
                        self.row.carrier_entry_id
                    ),
                    "terminal",
                )
            }
        };
        let mind_state =
            match mindcore_base::cognition::mind_state_value(&view, self.row.id.as_str()) {
                Ok(mind_state) => mind_state,
                Err(error) => {
                    return reject(
                        SpokeRejectCode::InternalError,
                        format!(
                            "the mind state of {} cannot be projected: {error}",
                            self.row.carrier_entry_id
                        ),
                        "terminal",
                    )
                }
            };
        SpokeResult::Ok(Some(Cognition {
            carrier_revision: revision,
            records: view.records,
            mind_state,
        }))
    }

    /// Assemble a frame using the authenticated composition, when present.
    pub async fn assemble_mind_frame(
        &self,
        request: &mindcore_spi::FrameRequest<'_>,
        deps: &mindcore_spi::FrameDeps<'_>,
        now: DateTime<Utc>,
        retrieval_mod: Option<&dyn mindcore_spi::RetrievalMod>,
    ) -> SpokeResult<mindcore_spi::MindFrame> {
        if request.mind_id != self.row.id.as_str() {
            return reject(
                SpokeRejectCode::InvalidInput,
                "frame request does not name this Mind",
                "not_retryable",
            );
        }
        let binding = MemoryWorkflowBinding::new(self.connection.clone(), false)
            .with_host_services(self.services.clone());
        let mut workflows = SpiMindWorkflows::new(binding);
        let authenticated = if let Some(frame) = &self.frame {
            workflows = workflows.with_frame_session(frame.clone());
            frame.principal().clone()
        } else {
            principal(&self.caller)
        };
        match workflows
            .assemble_mind_frame(&authenticated, request, deps, now, retrieval_mod)
            .await
        {
            Ok(frame) => SpokeResult::Ok(frame),
            Err(error) => SpokeResult::Reject(workflow_reject(error)),
        }
    }

    /// Every durable escalation marker this Mind holds that is not dismissed, in marker order.
    pub async fn list_escalations(&self) -> SpokeResult<Vec<MindEscalation>> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "escalation read transaction could not begin: {error}"
                ))
            }
        };
        let listed = async {
            self.adapter
                .require_unrestricted_space_grants(
                    &mut guard,
                    &principal(&self.caller),
                    self.row.id.as_str(),
                    &["recall"],
                )
                .await
                .map_err(|error| match error {
                    SpiError::Settlement(reject) => reject,
                    other => refusal(
                        SpokeRejectCode::InternalError,
                        format!("escalation admission failed: {other}"),
                        "retryable",
                    ),
                })?;
            let escalations = read_escalations(&mut guard, self.row.id.as_str()).await?;
            let space = SpaceId::new(self.row.id.as_str().to_string());
            let mut admitted: Vec<String> = Vec::new();
            let mut fenced: Vec<String> = Vec::new();
            for escalation in &escalations {
                let subject_id = escalation.subject_id.as_str();
                if subject_id.is_empty()
                    || admitted.iter().any(|seen| seen == subject_id)
                    || fenced.iter().any(|seen| seen == subject_id)
                {
                    continue;
                }
                let admission = crate::spoke::admission::Admission {
                    operation: ESCALATIONS_OPERATION,
                    space: &space,
                    principal: self.caller.as_str(),
                    coverage: crate::spoke::admission::Coverage::Requirements(Vec::new()),
                    issuance: None,
                    subject_gate: Some(subject_id),
                    placement_gate: None,
                    freeze_gated: true,
                };
                match crate::spoke::admission::gate(&SqliteMemoryRepository, &mut guard, &admission)
                    .await
                {
                    Ok(()) => admitted.push(subject_id.to_owned()),
                    // A fenced or archived subject hides its markers without refusing the queue.
                    Err(reject) if reject.code == SpokeRejectCode::SubjectFenced => {
                        fenced.push(subject_id.to_owned())
                    }
                    Err(reject) => return Err(reject.into_spoke()),
                }
            }
            Ok::<_, SpokeReject>(
                escalations
                    .into_iter()
                    .filter(|escalation| {
                        escalation.subject_id.is_empty()
                            || !fenced.iter().any(|seen| seen == &escalation.subject_id)
                    })
                    .collect(),
            )
        }
        .await;
        let _ = guard.rollback().await;
        match listed {
            Ok(escalations) => SpokeResult::Ok(escalations),
            Err(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Mark one durable escalation marker dismissed and return the dismissed escalation.
    pub async fn dismiss_escalation(&self, escalation_id: &str) -> SpokeResult<MindEscalation> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        if escalation_id.trim().is_empty() {
            return reject(
                SpokeRejectCode::InvalidInput,
                "escalation_id must not be empty",
                "terminal",
            );
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "escalation dismissal transaction could not begin: {error}"
                ))
            }
        };
        let dismissed = async {
            self.adapter
                .require_unrestricted_space_grants(
                    &mut guard,
                    &principal(&self.caller),
                    self.row.id.as_str(),
                    &["review"],
                )
                .await
                .map_err(|error| match error {
                    SpiError::Settlement(reject) => reject,
                    other => refusal(
                        SpokeRejectCode::InternalError,
                        format!("escalation admission failed: {other}"),
                        "retryable",
                    ),
                })?;
            let escalations = read_escalations(&mut guard, self.row.id.as_str()).await?;
            let escalation = escalations
                .into_iter()
                .find(|escalation| escalation.escalation_id == escalation_id)
                .ok_or_else(|| {
                    refusal(
                        SpokeRejectCode::NotFound,
                        format!("escalation {escalation_id} was not found"),
                        "terminal",
                    )
                })?;
            let space = SpaceId::new(self.row.id.as_str().to_string());
            let admission = crate::spoke::admission::Admission {
                operation: ESCALATIONS_OPERATION,
                space: &space,
                principal: self.caller.as_str(),
                coverage: crate::spoke::admission::Coverage::Requirements(Vec::new()),
                issuance: None,
                subject_gate: (!escalation.subject_id.is_empty())
                    .then_some(escalation.subject_id.as_str()),
                placement_gate: None,
                freeze_gated: true,
            };
            match crate::spoke::admission::gate(&SqliteMemoryRepository, &mut guard, &admission)
                .await
            {
                Ok(()) => {}
                // A fenced or archived subject's markers stay dismissible; the live review grant
                // and space freeze checks still refuse.
                Err(reject) if reject.code == SpokeRejectCode::SubjectFenced => {}
                Err(reject) => return Err(reject.into_spoke()),
            }
            let digest = blake3::hash(
                format!("{}|{}", self.row.id.as_str(), escalation.escalation_id).as_bytes(),
            )
            .to_hex()
            .to_string();
            let receipt_id = format!("esc_dis_{}", &digest[..32]);
            let space = SpaceId::new(self.row.id.as_str().to_string());
            let now = stamp(Utc::now());
            let existing = LocalExecutor::run(SqliteMemoryRepository.journal_intent(
                &mut *guard,
                &space,
                &receipt_id,
            ))
            .map_err(|_| {
                refusal(
                    SpokeRejectCode::InternalError,
                    "the escalation dismissal could not be read",
                    "retryable",
                )
            })?;
            if existing.is_none() {
                let marker = MemoryJournalRow {
                    seq: 0,
                    receipt_id,
                    space_id: space.clone(),
                    subject_id: SubjectId::new(escalation.subject_id.clone()),
                    requester: self.caller.clone(),
                    operation: ESCALATION_DISMISSED_OP.to_string(),
                    idempotency_key: None,
                    state: "applied".to_string(),
                    targets: Vec::new(),
                    result: Some(json!({ "escalation_id": escalation.escalation_id })),
                    created_at: now.clone(),
                    updated_at: now,
                };
                LocalExecutor::run(
                    SqliteMemoryRepository.insert_journal_intent(&mut *guard, &marker),
                )
                .map_err(|_| {
                    refusal(
                        SpokeRejectCode::InternalError,
                        "the escalation dismissal could not be written",
                        "retryable",
                    )
                })?;
            }
            Ok::<_, SpokeReject>(escalation)
        }
        .await;
        match dismissed {
            Ok(escalation) => match guard.commit().await {
                Ok(()) => SpokeResult::Ok(escalation),
                Err(error) => uncertain(format!(
                    "escalation dismissal committed an unknown outcome: {error}"
                )),
            },
            Err(reject) => {
                let _ = guard.rollback().await;
                SpokeResult::Reject(reject)
            }
        }
    }

    /// Read-only retention counters for this Mind's space under the caller's live `admin` grant.
    ///
    /// Runs on a deferred transaction and writes nothing, so `ReadOnly`, `SharedSqlite` and
    /// `ReadWrite` handles all answer; a caller without a live `admin` grant is refused
    /// `NOT_AUTHORIZED`.
    pub async fn retention_stats(&self) -> SpokeResult<RetentionStats> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "retention read transaction could not begin: {error}"
                ))
            }
        };
        let stats = async {
            self.adapter
                .require_unrestricted_space_grants(
                    &mut guard,
                    &principal(&self.caller),
                    self.row.id.as_str(),
                    &["admin"],
                )
                .await
                .map_err(|error| match error {
                    SpiError::Settlement(reject) => reject,
                    other => refusal(
                        SpokeRejectCode::InternalError,
                        format!("retention admission failed: {other}"),
                        "retryable",
                    ),
                })?;
            let space = SpaceId::new(self.row.id.as_str().to_string());
            LocalExecutor::run(SqliteMemoryRepository.retention_stats(&mut guard, &space)).map_err(
                |_| {
                    refusal(
                        SpokeRejectCode::InternalError,
                        "the retention stats could not be read",
                        "retryable",
                    )
                },
            )
        }
        .await;
        let _ = guard.rollback().await;
        match stats {
            Ok(stats) => SpokeResult::Ok(stats),
            Err(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Compact this Mind's space at `now`: recall settled receipt payloads, prune applied journal
    /// rows and sweep expired pending candidates, each past its retention cutoff.
    ///
    /// A `ReadOnly` handle refuses `READ_ONLY_SECONDARY` before touching SQLite. Inside one
    /// `BEGIN IMMEDIATE` transaction the caller must hold a live `admin` grant (`NOT_AUTHORIZED`
    /// otherwise) and the space must not be frozen (`SPACE_FROZEN`). Pending receipts, unsettled
    /// journal rows, escalation markers and consumed candidates always survive.
    pub async fn compact_retention(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> SpokeResult<RetentionCompactionReport> {
        if let SpokeResult::Reject(reject) = self.ensure_sqlite_writable() {
            return SpokeResult::Reject(reject);
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "retention compaction transaction could not begin: {error}"
                ))
            }
        };
        let compacted = async {
            self.adapter
                .require_unrestricted_space_grants(
                    &mut guard,
                    &principal(&self.caller),
                    self.row.id.as_str(),
                    &["admin"],
                )
                .await
                .map_err(|error| match error {
                    SpiError::Settlement(reject) => reject,
                    other => refusal(
                        SpokeRejectCode::InternalError,
                        format!("retention admission failed: {other}"),
                        "retryable",
                    ),
                })?;
            let space = SpaceId::new(self.row.id.as_str().to_string());
            let admission = crate::spoke::admission::Admission {
                operation: RETENTION_COMPACT_OPERATION,
                space: &space,
                principal: self.caller.as_str(),
                coverage: crate::spoke::admission::Coverage::Requirements(Vec::new()),
                issuance: None,
                subject_gate: None,
                placement_gate: None,
                freeze_gated: true,
            };
            match crate::spoke::admission::gate(&SqliteMemoryRepository, &mut guard, &admission)
                .await
            {
                Ok(()) => {}
                Err(reject) => return Err(reject.into_spoke()),
            }
            let receipt_cutoff =
                stamp(now - chrono::Duration::seconds(RECEIPT_RETENTION_SECONDS as i64));
            let journal_cutoff =
                stamp(now - chrono::Duration::seconds(IDEMPOTENCY_RETENTION_SECONDS as i64));
            let now_stamp = stamp(now);
            let failed = |what: &str| {
                refusal(
                    SpokeRejectCode::InternalError,
                    format!("the retention compaction could not {what}"),
                    "retryable",
                )
            };
            let settled_receipts_compacted =
                LocalExecutor::run(SqliteMemoryRepository.compact_settled_receipts(
                    &mut guard,
                    &space,
                    &receipt_cutoff,
                ))
                .map_err(|_| failed("compact settled receipts"))?;
            let applied_journal_rows_pruned = LocalExecutor::run(
                SqliteMemoryRepository.prune_applied_journal(&mut guard, &space, &journal_cutoff),
            )
            .map_err(|_| failed("prune applied journal rows"))?;
            let expired_candidates_swept = LocalExecutor::run(
                SqliteMemoryRepository.sweep_expired_candidates(&mut guard, &space, &now_stamp),
            )
            .map_err(|_| failed("sweep expired candidates"))?;
            Ok::<_, SpokeReject>(RetentionCompactionReport {
                settled_receipts_compacted,
                applied_journal_rows_pruned,
                expired_candidates_swept,
            })
        }
        .await;
        match compacted {
            Ok(report) => match guard.commit().await {
                Ok(()) => SpokeResult::Ok(report),
                Err(error) => uncertain(format!(
                    "retention compaction committed an unknown outcome: {error}"
                )),
            },
            Err(reject) => {
                let _ = guard.rollback().await;
                SpokeResult::Reject(reject)
            }
        }
    }

    /// Deliberate one target over the evidence: `SpiMindWorkflows::deliberate`
    /// with the Mind's id as `space_id`, no subject, the carrier the row names
    /// as holder and the Mind's id as the assessment context. The space-level
    /// revalidation and unsettled-intent checks stand where the subject-level
    /// pair would; no path chooses a subject.
    #[cfg(feature = "deliberation")]
    pub async fn deliberate(
        &self,
        deliberation: &Deliberation<'_>,
    ) -> SpokeResult<DeliberateOutcome> {
        let (writable, _) = self.ensure_settle_writable();
        if let SpokeResult::Reject(reject) = writable {
            return SpokeResult::Reject(reject);
        }
        let mut receipt_slot: Option<(ReceiptKey, String)> = None;
        if let Some(idempotency_key) = deliberation.idempotency_key {
            if let SpokeResult::Reject(reject) = validate_idempotency_key(idempotency_key) {
                return SpokeResult::Reject(reject);
            }
            let digest = match jcs_sha256_hex(&json!({
                "space_id": self.row.id.as_str(),
                "holder": self.row.carrier_entry_id.as_str(),
                "target": deliberation.target,
                "evidence": deliberation.evidence.iter().map(|item| json!({
                    "id": item.id,
                    "text": item.text,
                })).collect::<Vec<_>>(),
            })) {
                SpokeResult::Ok(digest) => digest,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let receipt_key = ReceiptKey {
                space: SpaceId::new(self.row.id.as_str().to_string()),
                requester: self.caller.clone(),
                operation: DELIBERATE_OPERATION.to_owned(),
                idempotency_key: idempotency_key.to_owned(),
            };
            let mut lease = match self.connection.acquire().await {
                Ok(lease) => lease,
                Err(_) => return retryable_internal("mind storage is unavailable"),
            };
            let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN DEFERRED").await {
                Ok(guard) => guard,
                Err(error) => {
                    return retryable_internal(format!(
                        "deliberation receipt transaction could not begin: {error}"
                    ))
                }
            };
            let hit = LocalExecutor::run(
                SqliteMemoryRepository.review_receipt(&mut *guard, &receipt_key),
            );
            match hit {
                Ok(Some(ReceiptRead::Retained(receipt))) => {
                    if receipt.payload_digest != digest {
                        let _ = guard.rollback().await;
                        return knowledge_put_conflict();
                    }
                    match &receipt.state {
                        ReceiptState::Committed { result, .. } => {
                            // A committed outcome replays only while the caller still passes the
                            // live admission a fresh write would.
                            let admitted = self.admit_deliberate_live(&mut guard).await;
                            let _ = guard.rollback().await;
                            drop(lease);
                            if let SpokeResult::Reject(reject) = admitted {
                                return SpokeResult::Reject(reject);
                            }
                            let outcome: DeliberateOutcome =
                                match serde_json::from_value(result.clone()) {
                                    Ok(outcome) => outcome,
                                    Err(_) => {
                                        return retryable_internal(
                                            "the deliberation receipt outcome does not decode",
                                        )
                                    }
                                };
                            return SpokeResult::Ok(outcome);
                        }
                        ReceiptState::Pending => {
                            let _ = guard.rollback().await;
                            return retryable_internal(
                                "the deliberation under this idempotency key is still in flight",
                            );
                        }
                        ReceiptState::Failed { error, .. } => {
                            let _ = guard.rollback().await;
                            return SpokeResult::Reject(SpokeReject {
                                code: SpokeRejectCode::try_from_str(&error.code)
                                    .unwrap_or(SpokeRejectCode::InternalError),
                                message: error.message.clone(),
                                details: (!error.details.is_empty()).then(|| error.details.clone()),
                            });
                        }
                    }
                }
                Ok(Some(ReceiptRead::Evicted { payload_digest, .. })) => {
                    let _ = guard.rollback().await;
                    if payload_digest != digest {
                        return knowledge_put_conflict();
                    }
                    return reject(
                        SpokeRejectCode::ReceiptExpired,
                        "the deliberation receipt under this idempotency key was reclaimed",
                        "terminal",
                    );
                }
                Ok(None) => {
                    let _ = guard.rollback().await;
                    drop(lease);
                    receipt_slot = Some((receipt_key, digest));
                }
                Err(_) => {
                    let _ = guard.rollback().await;
                    return retryable_internal("the deliberation receipt could not be read");
                }
            }
        }
        let holder: CognitionReference = match serde_json::from_value(json!({
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": self.row.carrier_entry_id.as_str(),
        })) {
            Ok(holder) => holder,
            Err(error) => {
                return retryable_internal(format!(
                    "the carrier reference does not decode: {error}"
                ))
            }
        };
        let binding = MemoryWorkflowBinding::new(self.connection.clone(), false)
            .with_carrier_collection(
                self.row.id.as_str(),
                &self.row.knowledge.collection,
                &self.row.carrier_entry_id,
            )
            .with_host_services(self.services.clone());
        let workflows = SpiMindWorkflows::new(binding);
        let request = DeliberateRequest {
            space_id: self.row.id.as_str(),
            subject_id: None,
            assessment_context_id: Some(self.row.id.as_str()),
            holder: &holder,
            target: deliberation.target,
            evidence: deliberation.evidence,
            timeout: deliberation.timeout,
        };
        let caps = self.providers.capabilities(&self.services);
        let outcome = MindWorkflows::deliberate_with_receipt(
            &workflows,
            &principal(&self.caller),
            request,
            self.providers.lens.as_deref(),
            &caps,
            receipt_slot.clone(),
        )
        .await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => return SpokeResult::Reject(workflow_reject(error)),
        };
        if matches!(outcome, DeliberateOutcome::Settled { .. }) {
            return SpokeResult::Ok(outcome);
        }
        match self
            .settle_deliberation(deliberation, receipt_slot, outcome)
            .await
        {
            SpokeResult::Ok(outcome) => SpokeResult::Ok(outcome),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Live admission for a keyed replay: the space `recall`, `knowledge_read` and
    /// `knowledge_write` grants a deliberate read and write need, then the lifecycle/freeze gate
    /// a fresh effect passes. A committed receipt answers its stored outcome only while the
    /// caller still passes it.
    #[cfg(feature = "deliberation")]
    async fn admit_deliberate_live(
        &self,
        transaction: &mut Transaction<'_, Sqlite>,
    ) -> SpokeResult<()> {
        if let Err(error) = self
            .adapter
            .require_space_grants(
                transaction,
                &principal(&self.caller),
                self.row.id.as_str(),
                &["recall", "knowledge_read", "knowledge_write"],
            )
            .await
        {
            return match error {
                SpiError::Settlement(reject) => SpokeResult::Reject(reject),
                other => retryable_internal(format!("deliberation admission failed: {other}")),
            };
        }
        let space = SpaceId::new(self.row.id.as_str().to_string());
        let admission = crate::spoke::admission::Admission {
            operation: DELIBERATE_OPERATION,
            space: &space,
            principal: self.caller.as_str(),
            coverage: crate::spoke::admission::Coverage::Requirements(Vec::new()),
            issuance: None,
            subject_gate: None,
            placement_gate: None,
            freeze_gated: true,
        };
        match crate::spoke::admission::gate(&SqliteMemoryRepository, transaction, &admission).await
        {
            Ok(()) => SpokeResult::Ok(()),
            Err(reject) => SpokeResult::Reject(reject.into_spoke()),
        }
    }

    /// Persist the durable NeedsReview marker and the optional keyed receipt of one deliberation,
    /// in one write transaction. A replay reads the committed receipt and never reaches here.
    #[cfg(feature = "deliberation")]
    async fn settle_deliberation(
        &self,
        deliberation: &Deliberation<'_>,
        receipt_slot: Option<(ReceiptKey, String)>,
        outcome: DeliberateOutcome,
    ) -> SpokeResult<DeliberateOutcome> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(guard) => guard,
            Err(error) => {
                return retryable_internal(format!(
                    "the deliberation settlement transaction could not begin: {error}"
                ))
            }
        };
        if let SpokeResult::Reject(reject) = self.admit_deliberate_live(&mut guard).await {
            let _ = guard.rollback().await;
            return SpokeResult::Reject(reject);
        }
        if let Some((receipt_key, payload_digest)) = &receipt_slot {
            let existing =
                LocalExecutor::run(SqliteMemoryRepository.review_receipt(&mut *guard, receipt_key));
            match existing {
                Ok(None) => {}
                Ok(Some(ReceiptRead::Retained(receipt))) => {
                    if receipt.payload_digest != *payload_digest {
                        let _ = guard.rollback().await;
                        return knowledge_put_conflict();
                    }
                    match &receipt.state {
                        ReceiptState::Committed { result, .. } => {
                            let outcome: DeliberateOutcome =
                                match serde_json::from_value(result.clone()) {
                                    Ok(outcome) => outcome,
                                    Err(_) => {
                                        let _ = guard.rollback().await;
                                        return retryable_internal(
                                            "the deliberation receipt outcome does not decode",
                                        );
                                    }
                                };
                            let _ = guard.rollback().await;
                            return SpokeResult::Ok(outcome);
                        }
                        ReceiptState::Pending => {
                            let _ = guard.rollback().await;
                            return retryable_internal(
                                "the deliberation under this idempotency key is still in flight",
                            );
                        }
                        ReceiptState::Failed { error, .. } => {
                            let _ = guard.rollback().await;
                            return SpokeResult::Reject(SpokeReject {
                                code: SpokeRejectCode::try_from_str(&error.code)
                                    .unwrap_or(SpokeRejectCode::InternalError),
                                message: error.message.clone(),
                                details: (!error.details.is_empty()).then(|| error.details.clone()),
                            });
                        }
                    }
                }
                Ok(Some(ReceiptRead::Evicted {
                    payload_digest: evicted,
                    ..
                })) => {
                    let _ = guard.rollback().await;
                    if evicted != *payload_digest {
                        return knowledge_put_conflict();
                    }
                    return reject(
                        SpokeRejectCode::ReceiptExpired,
                        "the deliberation receipt under this idempotency key was reclaimed",
                        "terminal",
                    );
                }
                Err(_) => {
                    let _ = guard.rollback().await;
                    return retryable_internal("the deliberation receipt could not be read");
                }
            }
        }
        let now = Utc::now();
        let marker_now = stamp(now);
        let space = SpaceId::new(self.row.id.as_str().to_string());
        if let DeliberateOutcome::NeedsReview { verdict, draft, .. } = &outcome {
            let rationale = verdict
                .get("rationale")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .unwrap_or("deliberation held for human review")
                .to_owned();
            let cited_ids: Vec<String> = verdict
                .get("evidence_ids")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let proposed_draft = serde_json::to_value(draft).ok();
            let digest = match jcs_sha256_hex(&json!({
                "space_id": self.row.id.as_str(),
                "carrier": self.row.carrier_entry_id.as_str(),
                "target": deliberation.target,
                "rationale": rationale,
                "cited_ids": cited_ids,
            })) {
                SpokeResult::Ok(digest) => digest,
                SpokeResult::Reject(reject) => {
                    let _ = guard.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
            let marker_id = format!("esc_del_{}", &digest[..32]);
            match LocalExecutor::run(SqliteMemoryRepository.journal_intent(
                &mut *guard,
                &space,
                &marker_id,
            )) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    let marker = MemoryJournalRow {
                        seq: 0,
                        receipt_id: marker_id,
                        space_id: space.clone(),
                        subject_id: SubjectId::new(self.row.id.as_str().to_string()),
                        requester: self.caller.clone(),
                        operation: DELIBERATE_ESCALATION_OP.to_string(),
                        idempotency_key: deliberation.idempotency_key.map(str::to_owned),
                        state: "applied".to_string(),
                        targets: Vec::new(),
                        result: Some(json!({
                            "rationale": rationale,
                            "cited_ids": cited_ids,
                            "proposed_draft": proposed_draft,
                        })),
                        created_at: marker_now.clone(),
                        updated_at: marker_now.clone(),
                    };
                    if let Err(error) = LocalExecutor::run(
                        SqliteMemoryRepository.insert_journal_intent(&mut *guard, &marker),
                    ) {
                        let _ = guard.rollback().await;
                        return retryable_internal(format!(
                            "the deliberation escalation marker could not be written: {error}"
                        ));
                    }
                }
                Err(_) => {
                    let _ = guard.rollback().await;
                    return retryable_internal(
                        "the deliberation escalation marker could not be read",
                    );
                }
            }
        }
        if let Some((receipt_key, payload_digest)) = receipt_slot {
            let result = match serde_json::to_value(&outcome) {
                Ok(result) => result,
                Err(error) => {
                    let _ = guard.rollback().await;
                    return retryable_internal(format!(
                        "the deliberation outcome does not print: {error}"
                    ));
                }
            };
            let receipt = ReviewReceiptIr {
                receipt_id: mint("rct"),
                space_id: self.row.id.as_str().to_owned(),
                requester: receipt_key.requester.as_str().to_owned(),
                operation: DELIBERATE_OPERATION.to_owned(),
                idempotency_key: Some(receipt_key.idempotency_key.clone()),
                payload_digest,
                created_at: marker_now.clone(),
                state: ReceiptState::Committed {
                    completed_at: marker_now,
                    result,
                },
                extensions: Map::new(),
            };
            if let Err(error) = LocalExecutor::run(SqliteMemoryRepository.insert_receipt(
                &mut *guard,
                &receipt,
                None,
            )) {
                let _ = guard.rollback().await;
                return retryable_internal(format!(
                    "the deliberation receipt could not be recorded: {error}"
                ));
            }
        }
        match guard.commit().await {
            Ok(()) => SpokeResult::Ok(outcome),
            Err(error) => uncertain(format!(
                "deliberation settlement committed an unknown outcome: {error}"
            )),
        }
    }
}

/// Retired/history read tests: live grant gating, cursor binding, visibility after
/// supersede/revoke and read-only operation under `ReadOnly` and `SharedSqlite`.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::SourceDocument;
    use crate::spoke::entry::activation;
    use crate::{Embedder, EmbeddingIdentity, MindProviders};
    use mindcore_base::ir::MemoryGrantRow;
    use mindcore_spi::VectorQuery;
    use mindcore_sqlite::vectors::encode_vector;
    use mindcore_sqlite::{AccessMode, OpenMode, TenantAuthorities};
    use serde_json::Number;
    use spoke_schemas::data::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
    use std::num::{NonZeroU32, NonZeroU64};
    use std::path::Path;
    use tempfile::TempDir;

    const SEARCH_TENANT: &str = "acme";
    const SEARCH_BODY: &str = "Silver birch bark under snow\n银桦树的树皮在雪下\n";
    const VECTOR_QUERY: &str = "zebraquasar";

    fn search_identity() -> EmbeddingIdentity {
        EmbeddingIdentity {
            provider_id: "test".to_owned(),
            model_id: "scripted".to_owned(),
            model_version: "1".to_owned(),
            dim: 2,
        }
    }

    struct ScriptedEmbedder {
        identity: Option<EmbeddingIdentity>,
    }

    #[async_trait::async_trait]
    impl Embedder for ScriptedEmbedder {
        fn identity(&self) -> Option<&EmbeddingIdentity> {
            self.identity.as_ref()
        }

        async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
            Ok(texts
                .iter()
                .map(|text| {
                    if text == VECTOR_QUERY {
                        vec![1.0, 0.0]
                    } else {
                        vec![0.0, 1.0]
                    }
                })
                .collect())
        }
    }

    struct SearchFixture {
        _dir: TempDir,
        store: MindStore,
        repos: Arc<crate::spoke::entry::TenantRepos>,
        principal: Principal,
        mind: String,
        collection: String,
    }

    async fn search_fixture() -> SearchFixture {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(ok(
            TenantAuthorities::open(dir.path().join("authority")).await
        ));
        let repos = Arc::new(crate::spoke::entry::TenantRepos::new(Arc::clone(
            &authorities,
        )));
        let authority = ok(authorities.for_tenant(SEARCH_TENANT).await);
        ok(activation::activate(&authority.connection).await);
        ok(repos.for_tenant(SEARCH_TENANT).await);
        let store = MindStore::from_tenant(&authority, HostServices::single_threaded());
        let created = ok(crate::minds::create(&store, &request(OWNER)).await);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {"mindcore": {"tenant": SEARCH_TENANT}},
        }))
        .expect("the host principal");
        let mind = created.id.as_str().to_owned();
        let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
        SearchFixture {
            _dir: dir,
            store,
            repos,
            principal,
            mind,
            collection,
        }
    }

    impl SearchFixture {
        async fn handle_with(&self, providers: MindProviders) -> Mind {
            ok(Mind::open_authenticated(
                &self.store,
                self.principal.clone(),
                &self.mind,
                &self.repos,
            )
            .await)
            .with_providers(providers)
        }

        async fn handle(&self) -> Mind {
            self.handle_with(MindProviders::default()).await
        }
    }

    async fn write_search_document(handle: &Mind, entry_id: &str, body: &str) {
        ok(handle
            .write_document(
                &SourceDocument {
                    entry_id: entry_id.to_owned(),
                    bytes: body.to_owned(),
                },
                None,
                &format!("req-{entry_id}"),
            )
            .await);
        // Ensure the published head is projected before the test plants its vector row.
        let _ = ok(handle.search("projection-warmup-absent", 1).await);
    }

    async fn store_section_vector(fixture: &SearchFixture, entry_id: &str, vector: &[f32]) {
        let identity = search_identity();
        let mut lease = fixture.store.connection().acquire().await.expect("conn");
        let (section_id, section_fingerprint): (String, String) = sqlx::query_as(
            "SELECT section_id, fingerprint FROM sections \
             WHERE collection = ?1 AND entry_id = ?2 \
               AND kind NOT IN ('rule', 'rule.waivable', 'procedure') \
             ORDER BY byte_start, section_id LIMIT 1",
        )
        .bind(&fixture.collection)
        .bind(entry_id)
        .fetch_one(&mut *lease)
        .await
        .expect("a non-reserved projected section");
        let hash = ok(vector_store::identity_hash(
            &identity.provider_id,
            &identity.model_id,
            &identity.model_version,
            identity.dim,
        ));
        sqlx::query(
            "INSERT OR REPLACE INTO vectors (collection, entry_id, section_id, \
             section_fingerprint, identity_hash, provider, model, model_version, dimensions, \
             embedding) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind(&fixture.collection)
        .bind(entry_id)
        .bind(&section_id)
        .bind(&section_fingerprint)
        .bind(hash)
        .bind(&identity.provider_id)
        .bind(&identity.model_id)
        .bind(&identity.model_version)
        .bind(identity.dim as i64)
        .bind(ok(encode_vector(vector)))
        .execute(&mut *lease)
        .await
        .expect("the vector row");
    }

    #[tokio::test]
    async fn search_uses_embedder_hybrid_and_falls_back_to_lexical() {
        let fixture = search_fixture().await;
        let hybrid_handle = fixture
            .handle_with(MindProviders {
                embedder: Some(Arc::new(ScriptedEmbedder {
                    identity: Some(search_identity()),
                })),
                ..MindProviders::default()
            })
            .await;
        let lexical_handle = fixture.handle().await;
        let no_identity_handle = fixture
            .handle_with(MindProviders {
                embedder: Some(Arc::new(ScriptedEmbedder { identity: None })),
                ..MindProviders::default()
            })
            .await;

        write_search_document(&hybrid_handle, "spec.notes", SEARCH_BODY).await;
        store_section_vector(&fixture, "spec.notes", &[1.0, 0.0]).await;

        let hybrid = ok(hybrid_handle.search(VECTOR_QUERY, 10).await);
        assert!(
            hybrid.iter().any(|hit| {
                hit.handle.document.entry_id == "spec.notes"
                    && hit.handle.document.collection == fixture.collection
            }),
            "the embedder path reaches a candidate only the vector channel ranks: {hybrid:?}"
        );

        assert!(
            ok(lexical_handle.search(VECTOR_QUERY, 10).await).is_empty(),
            "without an embedder the same query has no lexical match"
        );
        let lexical = ok(lexical_handle.search("birch", 10).await);
        assert_eq!(
            lexical,
            ok(no_identity_handle.search("birch", 10).await),
            "missing identity falls back to the lexical path unchanged"
        );
        assert!(lexical
            .iter()
            .any(|hit| hit.handle.document.entry_id == "spec.notes"));
        assert!(
            ok(no_identity_handle.search(VECTOR_QUERY, 10).await).is_empty(),
            "an embedder without a serving identity ranks lexically only"
        );
    }

    #[tokio::test]
    async fn search_with_vector_ranks_the_explicit_query_vector() {
        let fixture = search_fixture().await;
        let handle = fixture.handle().await;
        write_search_document(&handle, "spec.notes", SEARCH_BODY).await;
        store_section_vector(&fixture, "spec.notes", &[1.0, 0.0]).await;

        let hits = ok(handle
            .search_with_vector(
                VECTOR_QUERY,
                VectorQuery {
                    vector: vec![1.0, 0.0],
                    identity: search_identity(),
                },
                10,
            )
            .await);
        assert!(hits
            .iter()
            .any(|hit| hit.handle.document.entry_id == "spec.notes"));
        assert!(
            ok(handle.search(VECTOR_QUERY, 10).await).is_empty(),
            "the explicit path is not the default embedder path"
        );

        let mut other_identity = search_identity();
        other_identity.model_version = "2".to_owned();
        assert!(
            ok(handle
                .search_with_vector(
                    VECTOR_QUERY,
                    VectorQuery {
                        vector: vec![1.0, 0.0],
                        identity: other_identity,
                    },
                    10,
                )
                .await)
            .is_empty(),
            "a vector under another identity never matches the stored row"
        );

        assert_eq!(
            code(
                handle
                    .search_with_vector(
                        VECTOR_QUERY,
                        VectorQuery {
                            vector: vec![1.0],
                            identity: search_identity(),
                        },
                        10,
                    )
                    .await
            ),
            SpokeRejectCode::InvalidInput,
            "a vector that disagrees with its identity dimension is invalid input"
        );
    }

    #[tokio::test]
    async fn search_and_search_with_vector_refuse_after_grant_revocation() {
        let fixture = search_fixture().await;
        let handle = fixture
            .handle_with(MindProviders {
                embedder: Some(Arc::new(ScriptedEmbedder {
                    identity: Some(search_identity()),
                })),
                ..MindProviders::default()
            })
            .await;
        write_search_document(&handle, "spec.notes", SEARCH_BODY).await;
        store_section_vector(&fixture, "spec.notes", &[1.0, 0.0]).await;
        ok(handle.search("birch", 10).await);

        sqlx::query(
            "UPDATE memory_grants SET revoked_at = ? \
             WHERE space_id = ? AND principal_id = ? AND revoked_at IS NULL",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(&fixture.mind)
        .bind(OWNER)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("revoke the owner's grants");

        for result in [
            handle.search("birch", 10).await,
            handle
                .search_with_vector(
                    VECTOR_QUERY,
                    VectorQuery {
                        vector: vec![1.0, 0.0],
                        identity: search_identity(),
                    },
                    10,
                )
                .await,
        ] {
            let refused = match result {
                SpokeResult::Reject(reject) => reject,
                SpokeResult::Ok(_) => panic!("a revoked grant must refuse search"),
            };
            assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
            assert!(refused.details.is_none(), "{refused:?}");
        }
    }

    const OWNER: &str = "caller_owner";
    const READER: &str = "caller_reader";
    const WRITER: &str = "caller_writer";

    fn request(owner: &str) -> crate::minds::CreateMind {
        crate::minds::CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_string()),
            owner: CallerId::new(owner),
        }
    }

    fn ok<T>(result: SpokeResult<T>) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
        }
    }

    fn code<T>(result: SpokeResult<T>) -> SpokeRejectCode {
        match result {
            SpokeResult::Reject(reject) => reject.code,
            SpokeResult::Ok(_) => panic!("expected a refusal"),
        }
    }

    fn entry(entry_id: &str, name: &str) -> KnowledgeEntry {
        KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from(name.to_string())
                .expect("a valid canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_string(),
            entry_type: "character".to_string(),
            extensions: std::collections::HashMap::new(),
            modules: std::collections::HashMap::new(),
            owner: None,
            revision: Some(1),
            schema_version: NonZeroU64::new(1).expect("a non-zero schema version"),
            source_anchor: Some(
                serde_json::from_value(json!({
                    "schema_version": 1,
                    "source_id": format!("docs/{entry_id}"),
                    "extensions": {"mindcore": {}},
                }))
                .expect("a valid Fact source anchor"),
            ),
            status: "confirmed".to_string(),
            updated_at: None,
        }
    }

    async fn grant(store: &MindStore, space_id: &str, principal: &str, capabilities: &[&str]) {
        let row = MemoryGrantRow {
            grant_id: mint("grt"),
            space_id: SpaceId::new(space_id),
            subject_id: None,
            principal_id: CallerId::new(principal),
            capabilities: capabilities
                .iter()
                .map(|capability| capability.to_string())
                .collect(),
            context_ids: Vec::new(),
            shared_access: false,
            expires_at: None,
            revoked_at: None,
            revision: Number::from(1),
            created_at: Utc::now().to_rfc3339(),
            extensions: Map::new(),
        };
        let mut lease = store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the grant write");
        SqliteMemoryRepository
            .insert_grant(&mut tx, &row)
            .await
            .expect("insert the grant");
        tx.commit().await.expect("commit the grant");
    }

    fn page_limit(limit: u32) -> NonZeroU32 {
        NonZeroU32::new(limit).expect("a positive page limit")
    }

    async fn seeded(path: &Path) -> (MindStore, MindId, Mind) {
        let store = MindStore::open(path).await.expect("open store");
        let created = ok(crate::minds::create(&store, &request(OWNER)).await);
        let owner = CallerId::new(OWNER);
        let handle = ok(Mind::open(&store, &owner, &created.id).await);
        for (entry_id, name) in [("ke_a", "alpha"), ("ke_b", "beta"), ("ke_c", "gamma")] {
            ok(handle
                .knowledge_put(entry(entry_id, name), None, &format!("put-{entry_id}"))
                .await);
        }
        ok(handle
            .knowledge_supersede("ke_a", 1, "ke_b", "supersede-ke-a")
            .await);
        ok(handle
            .knowledge_revoke("ke_c", Some(1), "revoke-ke-c")
            .await);
        (store, created.id, handle)
    }

    #[tokio::test]
    async fn committed_consolidate_legs_reports_retained_and_evicted_committed_receipts() {
        let dir = TempDir::new().expect("temp dir");
        let (store, mind_id, handle) = seeded(&dir.path().join("minds.db")).await;
        let base = "consolidate-legs";
        let put_key = |index: usize| consolidate_item_key(base, index, "knowledge_put");
        for (index, (entry_id, name)) in [
            ("ke_retained", "delta"),
            ("ke_evicted", "epsilon"),
            ("ke_failed", "zeta"),
        ]
        .into_iter()
        .enumerate()
        {
            ok(handle
                .knowledge_put(entry(entry_id, name), None, &put_key(index))
                .await);
        }
        assert_eq!(
            ok(handle.committed_consolidate_legs(base).await),
            vec![
                (0, "knowledge_put"),
                (1, "knowledge_put"),
                (2, "knowledge_put"),
            ]
        );
        for (index, status) in [(1, "committed"), (2, "failed")] {
            sqlx::query(
                "UPDATE memory_receipts SET status = ?, result_json = NULL, error_json = NULL \
                 WHERE space_id = ? AND requester_principal_id = ? \
                   AND op = 'knowledge.put' AND idempotency_key = ?",
            )
            .bind(status)
            .bind(mind_id.as_str())
            .bind(OWNER)
            .bind(put_key(index))
            .execute(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("reclaim the receipt body");
        }
        let mut lease = store.connection().acquire().await.expect("conn");
        let mut guard = TransactionGuard::begin(&mut lease, "BEGIN DEFERRED")
            .await
            .expect("begin the receipt read");
        let read = LocalExecutor::run(SqliteMemoryRepository.review_receipt(
            &mut *guard,
            &ReceiptKey {
                space: SpaceId::new(mind_id.as_str()),
                requester: handle.caller.clone(),
                operation: KNOWLEDGE_PUT_OPERATION.to_owned(),
                idempotency_key: put_key(1),
            },
        ))
        .expect("review the evicted receipt");
        let _ = guard.rollback().await;
        drop(lease);
        assert!(
            matches!(read, Some(ReceiptRead::Evicted { ref status, .. }) if status == "committed"),
            "a reclaimed committed receipt reads as evicted committed"
        );
        assert_eq!(
            ok(handle.committed_consolidate_legs(base).await),
            vec![(0, "knowledge_put"), (1, "knowledge_put")]
        );
    }

    #[tokio::test]
    async fn knowledge_retired_list_and_history_chain_show_supersede_and_revoke() {
        let dir = TempDir::new().expect("temp dir");
        let (store, mind_id, handle) = seeded(&dir.path().join("minds.db")).await;

        let page = ok(handle.knowledge_list_retired(page_limit(10), None).await);
        let ids: Vec<&str> = page
            .entries
            .iter()
            .map(|row| row.entry_id.as_str())
            .collect();
        assert_eq!(ids, ["ke_a", "ke_c"]);
        let superseded = &page.entries[0];
        assert_eq!(superseded.revision, 2);
        assert_eq!(superseded.superseded_by.as_deref(), Some("ke_b"));
        assert_eq!(superseded.revoked_at, None);
        assert_eq!(superseded.entry.canonical_name.as_str(), "alpha");
        let revoked = &page.entries[1];
        assert_eq!(revoked.revision, 2);
        assert_eq!(revoked.superseded_by, None);
        assert!(revoked.revoked_at.is_some());
        assert_eq!(revoked.entry.canonical_name.as_str(), "gamma");
        assert!(page.next_cursor.is_none());

        let first = ok(handle.knowledge_list_retired(page_limit(1), None).await);
        assert_eq!(first.entries.len(), 1);
        let cursor = first
            .next_cursor
            .clone()
            .expect("the retired page continues");
        let second = ok(handle
            .knowledge_list_retired(page_limit(1), Some(&cursor))
            .await);
        assert_eq!(second.entries.len(), 1);
        assert_eq!(second.entries[0].entry_id, "ke_c");
        assert!(second.next_cursor.is_none());

        grant(&store, mind_id.as_str(), READER, &["knowledge_read"]).await;
        let reader = CallerId::new(READER);
        let reader_handle = ok(Mind::open(&store, &reader, &mind_id).await);
        assert_eq!(
            code(
                reader_handle
                    .knowledge_list_retired(page_limit(1), Some(&cursor))
                    .await
            ),
            SpokeRejectCode::CursorInvalid,
            "a cursor is bound to the principal that was issued it"
        );
        assert_eq!(
            code(
                handle
                    .knowledge_list_retired(page_limit(1), Some("kr1.not-json"))
                    .await
            ),
            SpokeRejectCode::CursorInvalid
        );

        let chain = ok(handle.knowledge_history_chain("ke_a").await);
        let chain_ids: Vec<&str> = chain
            .nodes
            .iter()
            .map(|node| node.entry_id.as_str())
            .collect();
        assert_eq!(chain_ids, ["ke_a", "ke_b"]);
        assert!(!chain.cycle && !chain.truncated);
        assert_eq!(chain.nodes[0].revision, 2);
        assert_eq!(chain.nodes[0].superseded_by.as_deref(), Some("ke_b"));
        assert_eq!(chain.nodes[0].revisions, vec![1, 2]);
        assert_eq!(chain.nodes[0].entry.canonical_name.as_str(), "alpha");
        assert_eq!(chain.nodes[1].revision, 1);
        assert_eq!(chain.nodes[1].superseded_by, None);

        let from_live = ok(handle.knowledge_history_chain("ke_b").await);
        let live_ids: Vec<&str> = from_live
            .nodes
            .iter()
            .map(|node| node.entry_id.as_str())
            .collect();
        assert_eq!(
            live_ids,
            ["ke_a", "ke_b"],
            "the walk reaches predecessors too"
        );
        let revoked_chain = ok(handle.knowledge_history_chain("ke_c").await);
        assert_eq!(revoked_chain.nodes.len(), 1);
        assert!(revoked_chain.nodes[0].revoked_at.is_some());
        assert_eq!(
            code(handle.knowledge_history_chain("ke_missing").await),
            SpokeRejectCode::KnowledgeEntryNotFound
        );
    }

    #[tokio::test]
    async fn knowledge_retired_reads_require_live_knowledge_read_grant() {
        let dir = TempDir::new().expect("temp dir");
        let (store, mind_id, handle) = seeded(&dir.path().join("minds.db")).await;

        grant(&store, mind_id.as_str(), WRITER, &["knowledge_write"]).await;
        let writer = CallerId::new(WRITER);
        let writer_handle = ok(Mind::open(&store, &writer, &mind_id).await);
        assert_eq!(
            code(
                writer_handle
                    .knowledge_list_retired(page_limit(10), None)
                    .await
            ),
            SpokeRejectCode::NotAuthorized,
            "the retired list needs knowledge_read"
        );
        assert_eq!(
            code(writer_handle.knowledge_history_chain("ke_a").await),
            SpokeRejectCode::NotAuthorized,
            "the history chain needs knowledge_read"
        );

        grant(&store, mind_id.as_str(), READER, &["knowledge_read"]).await;
        let reader = CallerId::new(READER);
        let reader_handle = ok(Mind::open(&store, &reader, &mind_id).await);
        ok(reader_handle
            .knowledge_list_retired(page_limit(10), None)
            .await);
        ok(reader_handle.knowledge_history_chain("ke_a").await);

        sqlx::query(
            "UPDATE memory_grants SET revoked_at = ? \
                 WHERE space_id = ? AND principal_id = ? AND revoked_at IS NULL",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(mind_id.as_str())
        .bind(READER)
        .execute(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("revoke the reader's grant");
        assert_eq!(
            code(
                reader_handle
                    .knowledge_list_retired(page_limit(10), None)
                    .await
            ),
            SpokeRejectCode::NotAuthorized,
            "a revoked grant refuses the next retired list on the open handle"
        );
        assert_eq!(
            code(reader_handle.knowledge_history_chain("ke_a").await),
            SpokeRejectCode::NotAuthorized,
            "a revoked grant refuses the next history chain on the open handle"
        );
        ok(handle.knowledge_list_retired(page_limit(10), None).await);
    }

    const SUBJECT: &str = "subj_wren";

    fn subject_ensure(space: &str) -> MemorySubjectsEnsureRequest {
        serde_json::from_value(json!({ "space_id": space, "subject_id": SUBJECT }))
            .expect("a subject ensure request")
    }

    fn record_create(space: &str, key: &str, text: &str) -> MemoryRecordsCreateRequest {
        serde_json::from_value(json!({
            "space_id": space,
            "subject_id": SUBJECT,
            "kind": "fact",
            "content": { "text": text },
            "scope": { "visibility": "shared" },
            "idempotency_key": key,
        }))
        .expect("a record creation request")
    }

    fn record_update(
        space: &str,
        record_id: &str,
        expected_revision: u64,
        text: &str,
        key: &str,
    ) -> MemoryRecordsUpdateRequest {
        serde_json::from_value(json!({
            "space_id": space,
            "record_id": record_id,
            "content": { "text": text },
            "expected_revision": expected_revision,
            "idempotency_key": key,
        }))
        .expect("a record update request")
    }

    fn record_delete(
        space: &str,
        record_id: &str,
        expected_revision: u64,
        key: &str,
    ) -> MemoryRecordsDeleteRequest {
        serde_json::from_value(json!({
            "space_id": space,
            "record_id": record_id,
            "expected_revision": expected_revision,
            "idempotency_key": key,
        }))
        .expect("a record deletion request")
    }

    fn record_get(space: &str, record_id: &str) -> MemoryRecordsGetRequest {
        serde_json::from_value(json!({ "space_id": space, "record_id": record_id }))
            .expect("a record read request")
    }

    fn value_of<T: serde::Serialize>(value: &T) -> Value {
        serde_json::to_value(value).expect("a serializable response")
    }

    async fn publisher_handle(store: &MindStore, mind_id: &MindId, journal: &Path) -> Mind {
        std::fs::create_dir_all(journal).expect("create the journal root");
        let owner = CallerId::new(OWNER);
        let handle = ok(Mind::open(store, &owner, mind_id).await)
            .with_journal_publisher(crate::journal_dir(journal));
        ok(handle
            .ensure_subject(&subject_ensure(mind_id.as_str()))
            .await);
        handle
    }

    async fn create_seed_record(handle: &Mind, space: &str, key: &str) -> String {
        value_of(&ok(handle
            .create_record(&record_create(space, key, "the first text"))
            .await))["result"]["record_id"]
            .as_str()
            .expect("a record id")
            .to_string()
    }

    #[tokio::test]
    async fn record_mutations_without_publisher_work_under_read_write_and_shared_sqlite() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("minds.db");
        let store = MindStore::open(&path).await.expect("open store");
        let created = ok(crate::minds::create(&store, &request(OWNER)).await);
        let space = created.id.as_str().to_string();
        let journal = dir.path().join("journal");
        let publisher = publisher_handle(&store, &created.id, &journal).await;
        let updated_id = create_seed_record(&publisher, &space, "seed-update").await;
        let deleted_id = create_seed_record(&publisher, &space, "seed-delete").await;
        let shared_id = create_seed_record(&publisher, &space, "seed-shared").await;
        drop(publisher);

        let owner = CallerId::new(OWNER);
        let handle = ok(Mind::open(&store, &owner, &created.id).await);
        assert_eq!(handle.access_mode(), AccessMode::ReadWrite);
        let updated = value_of(&ok(handle
            .update_record(&record_update(
                &space,
                &updated_id,
                1,
                "the corrected text",
                "rw-update",
            ))
            .await));
        assert_eq!(updated["status"], "committed");
        assert_eq!(updated["result"]["revision"], 2);
        let replayed = value_of(&ok(handle
            .update_record(&record_update(
                &space,
                &updated_id,
                1,
                "the corrected text",
                "rw-update",
            ))
            .await));
        assert_eq!(
            replayed["receipt_id"], updated["receipt_id"],
            "the same key replays the update receipt"
        );
        assert_eq!(
            code(
                handle
                    .update_record(&record_update(
                        &space,
                        &updated_id,
                        1,
                        "stale text",
                        "rw-stale",
                    ))
                    .await
            ),
            SpokeRejectCode::RevisionConflict,
            "a stale expected_revision refuses"
        );
        let deleted = value_of(&ok(handle
            .delete_record(&record_delete(&space, &deleted_id, 1, "rw-delete"))
            .await));
        assert_eq!(deleted["status"], "committed");
        assert_eq!(deleted["result"]["tombstoned"], true);
        let deleted_replay = value_of(&ok(handle
            .delete_record(&record_delete(&space, &deleted_id, 1, "rw-delete"))
            .await));
        assert_eq!(
            deleted_replay["receipt_id"], deleted["receipt_id"],
            "the same key replays the deletion receipt"
        );

        // A pure-SQLite settlement completes inside the staging transaction: the intent is applied
        // with its targets scrubbed and nothing is left pending.
        let (state, targets): (String, String) = sqlx::query_as(
            "SELECT state, targets_json FROM memory_journal \
             WHERE op = 'memory.records.update' AND idempotency_key = ?",
        )
        .bind("rw-update")
        .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("the update intent");
        assert_eq!(state, "applied");
        assert_eq!(targets, "[]");
        let pending: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM memory_journal WHERE state = 'pending'")
                .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
                .await
                .expect("the pending intent count");
        assert_eq!(pending, 0, "no record mutation leaves an unsettled intent");

        // No publisher under SharedSqlite: updates and deletions settle atomically too.
        let shared = MindStore::open_with_mode(&path, OpenMode::Auto)
            .await
            .expect("open shared-sqlite store");
        assert_eq!(shared.access_mode(), AccessMode::SharedSqlite);
        let shared_handle = ok(Mind::open(&shared, &owner, &created.id).await);
        let shared_update = value_of(&ok(shared_handle
            .update_record(&record_update(
                &space,
                &updated_id,
                2,
                "the shared correction",
                "shared-update",
            ))
            .await));
        assert_eq!(shared_update["result"]["revision"], 3);
        let shared_delete = value_of(&ok(shared_handle
            .delete_record(&record_delete(&space, &shared_id, 1, "shared-delete"))
            .await));
        assert_eq!(shared_delete["result"]["tombstoned"], true);
        let shared_replay = value_of(&ok(shared_handle
            .delete_record(&record_delete(&space, &shared_id, 1, "shared-delete"))
            .await));
        assert_eq!(shared_replay["receipt_id"], shared_delete["receipt_id"]);
        assert_eq!(
            store.access_mode(),
            AccessMode::ReadWrite,
            "the writer keeps exclusive ownership"
        );
    }

    #[tokio::test]
    async fn record_mutations_without_publisher_refuse_read_only_mode() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("minds.db");
        let store = MindStore::open(&path).await.expect("open store");
        let created = ok(crate::minds::create(&store, &request(OWNER)).await);
        let space = created.id.as_str().to_string();
        let journal = dir.path().join("journal");
        let publisher = publisher_handle(&store, &created.id, &journal).await;
        let record_id = create_seed_record(&publisher, &space, "seed-read-only").await;
        drop(publisher);
        store.close().await;

        let read_only = MindStore::open_read_only(&path)
            .await
            .expect("open read-only store");
        assert_eq!(read_only.access_mode(), AccessMode::ReadOnly);
        let owner = CallerId::new(OWNER);
        let handle = ok(Mind::open(&read_only, &owner, &created.id).await);
        let update = handle
            .update_record(&record_update(
                &space,
                &record_id,
                1,
                "never written",
                "ro-update",
            ))
            .await;
        assert!(
            matches!(&update, SpokeResult::Reject(reject) if crate::is_read_only_secondary(reject)),
            "an update in ReadOnly answers READ_ONLY_SECONDARY: {update:?}"
        );
        let delete = handle
            .delete_record(&record_delete(&space, &record_id, 1, "ro-delete"))
            .await;
        assert!(
            matches!(&delete, SpokeResult::Reject(reject) if crate::is_read_only_secondary(reject)),
            "a deletion in ReadOnly answers READ_ONLY_SECONDARY: {delete:?}"
        );
        let record = value_of(&ok(handle
            .get_record(&record_get(&space, &record_id))
            .await));
        assert_eq!(record["record"]["revision"], 1);
    }

    #[tokio::test]
    async fn publisher_bound_record_mutations_refuse_shared_sqlite() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("minds.db");
        let store = MindStore::open(&path).await.expect("open store");
        let created = ok(crate::minds::create(&store, &request(OWNER)).await);
        let space = created.id.as_str().to_string();
        let journal = dir.path().join("journal");
        let publisher = publisher_handle(&store, &created.id, &journal).await;
        let record_id = create_seed_record(&publisher, &space, "seed-publisher-shared").await;
        drop(publisher);

        let shared = MindStore::open_with_mode(&path, OpenMode::Auto)
            .await
            .expect("open shared-sqlite store");
        assert_eq!(shared.access_mode(), AccessMode::SharedSqlite);
        let owner = CallerId::new(OWNER);
        let publisher_handle = ok(Mind::open(&shared, &owner, &created.id).await)
            .with_journal_publisher(crate::journal_dir(&journal));
        let update = publisher_handle
            .update_record(&record_update(
                &space,
                &record_id,
                1,
                "blocked update",
                "publisher-shared-update",
            ))
            .await;
        assert!(
            matches!(&update, SpokeResult::Reject(reject) if crate::is_read_only_secondary(reject)),
            "a publisher-bound update under SharedSqlite answers READ_ONLY_SECONDARY: {update:?}"
        );
        let delete = publisher_handle
            .delete_record(&record_delete(
                &space,
                &record_id,
                1,
                "publisher-shared-delete",
            ))
            .await;
        assert!(
            matches!(&delete, SpokeResult::Reject(reject) if crate::is_read_only_secondary(reject)),
            "a publisher-bound deletion under SharedSqlite answers READ_ONLY_SECONDARY: {delete:?}"
        );

        let writer = ok(Mind::open(&store, &owner, &created.id).await);
        let record = value_of(&ok(writer
            .get_record(&record_get(&space, &record_id))
            .await));
        assert_eq!(record["record"]["revision"], 1);
    }

    #[tokio::test]
    async fn record_mutations_require_live_records_write_grant() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("minds.db");
        let store = MindStore::open(&path).await.expect("open store");
        let created = ok(crate::minds::create(&store, &request(OWNER)).await);
        let mind_id = created.id;
        let space = mind_id.as_str().to_string();
        let journal = dir.path().join("journal");
        let publisher = publisher_handle(&store, &mind_id, &journal).await;
        let record_id = create_seed_record(&publisher, &space, "seed-grant").await;
        drop(publisher);

        grant(&store, mind_id.as_str(), WRITER, &["capture"]).await;
        let writer = CallerId::new(WRITER);
        let writer_handle = ok(Mind::open(&store, &writer, &mind_id).await);
        let missing = writer_handle
            .update_record(&record_update(
                &space,
                &record_id,
                1,
                "denied update",
                "grant-missing-update",
            ))
            .await;
        assert_eq!(
            code(missing),
            SpokeRejectCode::NotFound,
            "a caller lacking live records_write is concealed"
        );
        assert_eq!(
            code(
                writer_handle
                    .delete_record(&record_delete(
                        &space,
                        &record_id,
                        1,
                        "grant-missing-delete"
                    ))
                    .await
            ),
            SpokeRejectCode::NotFound,
            "a caller lacking live records_write cannot delete either"
        );

        grant(
            &store,
            mind_id.as_str(),
            WRITER,
            &["capture", "records_write"],
        )
        .await;
        let granted_handle = ok(Mind::open(&store, &writer, &mind_id).await);
        let updated = value_of(&ok(granted_handle
            .update_record(&record_update(
                &space,
                &record_id,
                1,
                "allowed update",
                "grant-update",
            ))
            .await));
        assert_eq!(updated["result"]["revision"], 2);

        sqlx::query(
            "UPDATE memory_grants SET revoked_at = ? \
             WHERE space_id = ? AND principal_id = ? AND revoked_at IS NULL",
        )
        .bind(Utc::now().to_rfc3339())
        .bind(&space)
        .bind(WRITER)
        .execute(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("revoke the writer's grants");
        assert_eq!(
            code(
                granted_handle
                    .delete_record(&record_delete(
                        &space,
                        &record_id,
                        2,
                        "grant-revoked-delete"
                    ))
                    .await
            ),
            SpokeRejectCode::NotAuthorized,
            "a revoked grant refuses the next mutation on the open handle"
        );
    }

    #[tokio::test]
    async fn knowledge_retired_reads_work_read_only_and_shared_sqlite() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("minds.db");
        let (store, mind_id, handle) = seeded(&path).await;
        drop(handle);
        store.close().await;

        let owner = CallerId::new(OWNER);
        let read_only = MindStore::open_read_only(&path)
            .await
            .expect("open read-only store");
        assert_eq!(read_only.access_mode(), AccessMode::ReadOnly);
        let ro_handle = ok(Mind::open(&read_only, &owner, &mind_id).await);
        let retired = ok(ro_handle.knowledge_list_retired(page_limit(1), None).await);
        assert_eq!(retired.entries.len(), 1);
        assert!(retired.next_cursor.is_some());
        let chain = ok(ro_handle.knowledge_history_chain("ke_a").await);
        assert_eq!(chain.nodes.len(), 2);

        let writer = MindStore::open(&path)
            .await
            .expect("reopen the writer store");
        assert_eq!(writer.access_mode(), AccessMode::ReadWrite);
        let shared = MindStore::open_with_mode(&path, OpenMode::Auto)
            .await
            .expect("open shared-sqlite store");
        assert_eq!(shared.access_mode(), AccessMode::SharedSqlite);
        let shared_handle = ok(Mind::open(&shared, &owner, &mind_id).await);
        let retired = ok(shared_handle
            .knowledge_list_retired(page_limit(10), None)
            .await);
        assert_eq!(retired.entries.len(), 2);
        let chain = ok(shared_handle.knowledge_history_chain("ke_a").await);
        assert_eq!(chain.nodes.len(), 2);
        assert_eq!(chain.nodes[0].superseded_by.as_deref(), Some("ke_b"));
        assert_eq!(
            writer.access_mode(),
            AccessMode::ReadWrite,
            "the writer keeps exclusive ownership"
        );
    }
}
