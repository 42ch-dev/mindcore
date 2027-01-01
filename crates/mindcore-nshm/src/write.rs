//! The writes a Mind handle answers with: one caller key, one durable receipt, one provenance.
//!
//! The keyed receipt writes here — `capture`, `review`, `absorb`, `adopt`, `knowledge_put`,
//! `knowledge_put_carrier`, `knowledge_supersede`, `knowledge_revoke` and `write_document` —
//! require an `idempotencyKey` (`1` to `128` bytes,
//! no control characters) and answer the receipt the authority settled under it. `issue_grant` and
//! `revoke_grant` are keyed grant operations that answer no `WriteReceipt`, and `ensure_subject` is
//! unkeyed. A repeated key replays the answer its receipt already holds (`replayed: true`) and
//! creates nothing; the same key carrying a different request answers `IDEMPOTENCY_CONFLICT`, and a
//! settlement the authority cannot classify stays `OUTCOME_UNCERTAIN` instead of being reported as
//! committed.
//!
//! The receipts come from the two stores the authority already keeps: `memory_receipts` for the
//! Memory writes and adoptions, `write_intents` for document writes. Nothing here persists a
//! receipt of its own, and every lookup runs under this handle's fixed principal, so another
//! principal's key answers `unknown` and discloses neither its existence nor its digest.

use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::{
    AbsorbCandidateOutcome, AbsorbEscalation, AbsorbPendingItem, AbsorbPendingRequest, Capture,
    CognitionAppendRequest, ConsolidateEscalation, ConsolidateItemOutcome, ConsolidateReport,
    ConsolidateRequest, ConsolidateTarget, KnowledgeAdoptRequest, KnowledgeAdoptResponse,
    KnowledgeEntry, KnowledgeRetireOutcome, MemoryCandidatesReviewDecision,
    MemoryGrantsGrantRequest, MemoryGrantsListRequest, MemoryGrantsRevokeRequest,
    MemoryRecordsDeleteRequest, MemoryRecordsUpdateRequest, MemorySubjectsEnsureRequest,
    MemoryWriteReceipt, MemoryWriteReceiptState, Mind, MindEscalation, Receipt, ReceiptOutcome,
    WriteLintRequest,
};
use nsh_core::JsonValue;
use nsh_core::element::{JsError, JsObject, PropEnum};
use serde_json::json;

use crate::error::{MindcoreRefusal, SpokeRejectCode, invalid_input, resolve};
use crate::reads::KnowledgeEntryView;
use crate::types::validate_text;

/// The longest caller key the authority accepts, in bytes.
const MAX_KEY_BYTES: usize = 128;
/// The wire name of the document gate's request-digest conflict.
const REQUEST_DIGEST_MISMATCH: &str = "REQUEST_DIGEST_MISMATCH";
/// The maximum pending candidates a sweep processes when `maxCandidates` is omitted.
const DEFAULT_MAX_CANDIDATES: usize = 32;
/// The largest pending-candidate sweep the authority accepts.
const MAX_CANDIDATES: usize = 256;
/// The maximum live Memory records a consolidation reads when `maxRecords` is omitted.
const DEFAULT_MAX_RECORDS: usize = 32;
/// The largest live Memory record page a consolidation accepts.
const MAX_RECORDS: usize = 256;

/// The state one write receipt reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum WriteReceiptState {
    /// The write settled and its artifact is durable.
    #[prop(rename = "committed")]
    Committed,
    /// The batch settled with at least one target unpublished.
    #[prop(rename = "incomplete")]
    Incomplete,
    /// A staged write is still in flight: it may yet publish, so a resend is not safe.
    #[prop(rename = "in_flight")]
    InFlight,
    /// The authority holds no receipt for this key and principal.
    #[prop(rename = "unknown")]
    Unknown,
    /// The write recorded this failure.
    #[prop(rename = "failed")]
    Failed,
}

/// The operation a write receipt belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum WriteOperationKind {
    /// `capture`: candidates classified from one capture.
    #[prop(rename = "memory.capture")]
    MemoryCapture,
    /// `review`: one candidate's decision and the records it produced.
    #[prop(rename = "memory.candidates.review")]
    MemoryCandidatesReview,
    /// `absorb`: capture and settle in one call.
    #[prop(rename = "memory.absorb")]
    MemoryAbsorb,
    /// `knowledgePut`: one ordinary Knowledge entry.
    #[prop(rename = "knowledge.put")]
    KnowledgePut,
    /// `knowledgePutCarrier`: the Mind's own carrier entry.
    #[prop(rename = "knowledge.put_carrier")]
    KnowledgePutCarrier,
    /// `supersedeKnowledge`: mark one Knowledge entry superseded by another live entry.
    #[prop(rename = "knowledge.supersede")]
    KnowledgeSupersede,
    /// `revokeKnowledge`: withdraw one Knowledge entry without naming a successor.
    #[prop(rename = "knowledge.revoke")]
    KnowledgeRevoke,
    /// `adopt`: one shared entry copied into this Mind.
    #[prop(rename = "knowledge.adopt")]
    KnowledgeAdopt,
    /// `writeDocument`: one `spec.` document through the document gate.
    #[prop(rename = "knowledge.document.write")]
    KnowledgeDocumentWrite,
    /// `cognitionAppend`: one validated cognition record appended to the carrier.
    #[prop(rename = "cognition.append")]
    CognitionAppend,
}

impl WriteOperationKind {
    /// The `memory_receipts` operation this kind is filed under, `None` for the document gate's
    /// own `write_intents` store. Absorb settles the capture receipt it shares, never a second row.
    fn memory_operation(self) -> Option<&'static str> {
        match self {
            Self::KnowledgeDocumentWrite => None,
            Self::MemoryAbsorb => Some(WriteOperationKind::MemoryCapture.js_name()),
            other => Some(other.js_name()),
        }
    }
}

/// One target a document write published, as its receipt reported it.
#[derive(Debug, Clone, JsObject)]
pub struct WriteTargetOutcome {
    /// The collection the target sits in.
    pub collection: String,
    /// The entry id the target names.
    pub entry_id: String,
    /// Whether this target was published.
    pub published: bool,
    /// The version the publication assigned, when it has one.
    #[prop(skip_none)]
    pub version: Option<u64>,
    /// The commit the publication wrote, when the target reports one.
    #[prop(skip_none)]
    pub commit: Option<String>,
    /// Why an unpublished target stayed unpublished, when it reports a reason.
    #[prop(skip_none)]
    pub reason: Option<String>,
}

/// Who wrote what, as the receipt attributes it.
#[derive(Debug, Clone, JsObject)]
pub struct WriteProvenance {
    /// The authenticated principal the handle is bound to.
    pub principal_id: String,
    /// The Mind that owns the written artifacts.
    pub mind_id: String,
    /// The operation the receipt belongs to.
    pub operation: WriteOperationKind,
    /// The candidate ids, record ids or Knowledge entry ids the write produced or updated.
    pub artifact_ids: Vec<String>,
    /// The revision the write assigned, when it writes one entry, carrier or adoption copy.
    #[prop(skip_none)]
    pub committed_revision: Option<u64>,
    /// The RFC 3339 instant the receipt was created at, when the authority reports one.
    #[prop(skip_none)]
    pub created_at: Option<String>,
    /// The RFC 3339 instant the write settled, when it is terminal.
    #[prop(skip_none)]
    pub completed_at: Option<String>,
}

/// One write's receipt.
#[derive(Debug, Clone, JsObject)]
pub struct WriteReceipt {
    /// The `memory_receipts` receipt id, or the document gate's request id; empty for an
    /// `unknown` lookup that matched no receipt.
    pub receipt_id: String,
    /// The caller key the write ran under.
    pub idempotency_key: String,
    /// The 64-character lowercase request digest the receipt binds, when the authority reports one.
    #[prop(skip_none)]
    pub request_digest: Option<String>,
    /// The state the receipt reports.
    pub state: WriteReceiptState,
    /// Whether this call answered a previously persisted receipt without creating anything.
    pub replayed: bool,
    /// The principal, Mind, operation and artifacts the receipt reconciles.
    pub provenance: WriteProvenance,
    /// The per-target outcomes of a document write; empty for the Memory writes.
    pub outcomes: Vec<WriteTargetOutcome>,
    /// The failure a `failed` receipt recorded.
    #[prop(skip_none)]
    pub failure: Option<MindcoreRefusal>,
}

/// How the host asks for one receipt.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct WriteReceiptQuery {
    /// The operation the key was used for.
    pub operation: WriteOperationKind,
    /// The caller key to resolve.
    pub idempotency_key: String,
    /// The digest the caller holds, verified against the receipt when supplied.
    pub request_digest: Option<String>,
}

/// What one `lintWrite` call judges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum WriteLintKind {
    /// A memory capture's content and optional extensions.
    #[prop(rename = "memory")]
    Memory,
    /// A Knowledge entry about to be put.
    #[prop(rename = "knowledge")]
    Knowledge,
    /// A cognition record about to be appended.
    #[prop(rename = "cognition")]
    Cognition,
    /// A source document about to be written or imported.
    #[prop(rename = "document")]
    Document,
}

/// One Write Lint precheck request.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct WriteLintInput {
    /// The kind of write the request judges.
    pub kind: WriteLintKind,
    /// The subject a memory capture belongs to.
    pub subject: Option<String>,
    /// The context a memory capture is placed in.
    pub context: Option<String>,
    /// The memory content, exactly as the wire carries it.
    pub content: Option<JsonValue>,
    /// The memory extensions bag, passed through unchanged.
    pub extensions: Option<JsonValue>,
    /// The Knowledge entry, exactly as the wire carries it; required for `knowledge`.
    pub entry: Option<JsonValue>,
    /// The cognition record, exactly as the wire carries it; required for `cognition`.
    pub record: Option<JsonValue>,
    /// The document text; required for `document`.
    pub text: Option<String>,
}

/// One stable Write Lint violation.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct WriteLintViolationView {
    /// The stable rule name.
    pub rule: String,
    /// The field the rule names.
    pub field: String,
    /// The human-readable message; secret values are never echoed.
    pub message: String,
    /// The actionable hint for fixing the violation.
    pub hint: String,
}

/// One Write Lint report: `ok` when no violation was found.
#[derive(Debug, Clone, PartialEq, Eq, JsObject)]
pub struct WriteLintReportView {
    /// Whether the input is free of violations.
    pub ok: bool,
    /// The stable violations, sorted by `(field, rule)`.
    pub violations: Vec<WriteLintViolationView>,
}

/// One controlled cognition append request.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct CognitionAppendInput {
    /// The validated cognition record; identity and holder are checked before appending.
    pub record: JsonValue,
    /// The carrier revision the caller observed before this append.
    pub expected_carrier_revision: u64,
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
}

/// One controlled cognition append's answer: the appended record identity, the carrier's new
/// revision and append sequence, the receipt filed under the caller's key and the replay flag.
#[derive(Debug, Clone, JsObject)]
pub struct CognitionAppendResultView {
    /// The record id the append assigned.
    pub record_id: String,
    /// The carrier's new revision after the append.
    pub carrier_revision: u64,
    /// The carrier's append sequence for this record.
    pub append_seq: u64,
    /// The receipt the append settled under the caller's key.
    pub receipt: WriteReceipt,
    /// Whether this call replayed a previously persisted receipt without appending.
    pub replayed: bool,
}

/// One capture to write: the subject's text under the caller's key.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct CaptureWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The subject the capture belongs to.
    pub subject: String,
    /// The captured text.
    pub text: String,
    /// The context the capture is placed in; absent is the shared placement.
    pub context: Option<String>,
    /// The kind the capture hints at.
    pub kind_hint: Option<String>,
    /// The wire `extensions` bag, passed through unchanged; the authority reads the capture's
    /// `mindcore.source_id` and `mindcore.quote_span` from it.
    pub extensions: Option<JsonValue>,
}

/// One capture's answer: the candidates it classified and its receipt.
#[derive(Debug, Clone, JsObject)]
pub struct CaptureWriteResult {
    /// The candidate ids the capture classified.
    pub candidate_ids: Vec<String>,
    /// How many candidates the capture classified.
    pub classified: u64,
    /// The receipt the capture settled under the caller's key.
    pub receipt: WriteReceipt,
}

/// One candidate decision to write.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct ReviewWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The pending candidate the decision settles.
    pub candidate_id: String,
    /// The SPOKE decision object, exactly as the wire carries it.
    pub decision: JsonValue,
}

/// One decision's answer: its outcome, the records it produced and its receipt.
#[derive(Debug, Clone, JsObject)]
pub struct ReviewWriteResult {
    /// The decision's outcome.
    pub outcome: String,
    /// The record ids the decision created or updated.
    pub record_ids: Vec<String>,
    /// The receipt the decision settled under the caller's key.
    pub receipt: WriteReceipt,
}

/// One capture to absorb: the same body `capture` sends.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct AbsorbWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The subject the capture belongs to.
    pub subject: String,
    /// The captured text.
    pub text: String,
    /// The context the capture is placed in; absent is the shared placement.
    pub context: Option<String>,
    /// The kind the capture hints at.
    pub kind_hint: Option<String>,
    /// The wire `extensions` bag, passed through unchanged.
    pub extensions: Option<JsonValue>,
}

/// One candidate's absorb outcome.
#[derive(Debug, Clone, JsObject)]
pub struct AbsorbCandidateView {
    /// The reviewed candidate id.
    pub candidate_id: String,
    /// `settled`, `pending` or `dropped`.
    pub state: String,
    /// The record ids the settlement produced; empty for a candidate that settled nothing.
    pub record_ids: Vec<String>,
}

/// One absorb's answer: its candidates and its receipt.
#[derive(Debug, Clone, JsObject)]
pub struct AbsorbWriteResult {
    /// Every candidate's outcome, in the engine's order.
    pub outcomes: Vec<AbsorbCandidateView>,
    /// The capture receipt the absorb settled under the caller's key.
    pub receipt: WriteReceipt,
}

/// How the host asks for one pending-candidate sweep.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct AbsorbPendingInput {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The subject whose pending candidates are swept.
    pub subject: String,
    /// The capture context filter; absent sweeps every context.
    pub context: Option<String>,
    /// The maximum pending candidates to process (`1` to `256`); absent uses `32`.
    pub max_candidates: Option<usize>,
    /// The opaque keyset cursor a previous report's `nextCursor` answered.
    pub cursor: Option<String>,
    /// Whether to skip pending candidates that already hold a durable escalation marker.
    pub skip_escalated: Option<bool>,
}

/// Structured escalation detail for a candidate held for human attention.
#[derive(Debug, Clone, JsObject)]
pub struct AbsorbEscalationView {
    /// The pending candidate id requiring human attention.
    pub candidate_id: String,
    /// Why the candidate was escalated.
    pub rationale: String,
    /// Record ids from the prompted evidence page cited by the escalation.
    pub cited_record_ids: Vec<String>,
}

/// One pending candidate's sweep outcome.
#[derive(Debug, Clone, JsObject)]
pub struct AbsorbPendingItemView {
    /// The pending candidate id that was processed.
    pub candidate_id: String,
    /// The resulting absorb outcome.
    pub outcome: AbsorbCandidateView,
    /// Present when the reasoner returned `escalate`.
    #[prop(skip_none)]
    pub escalation: Option<AbsorbEscalationView>,
}

/// One pending sweep's answer: its items and whether more remain.
#[derive(Debug, Clone, JsObject)]
pub struct AbsorbPendingReportView {
    /// Outcomes for each pending candidate processed, in order.
    pub items: Vec<AbsorbPendingItemView>,
    /// Whether additional pending candidates remain beyond `maxCandidates`.
    pub has_more: bool,
    /// Opaque keyset cursor for the next page, present only when `hasMore` is set.
    #[prop(skip_none)]
    pub next_cursor: Option<String>,
}

/// Which cross-layer targets one consolidation call may write to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum ConsolidateTargetKind {
    /// Distill Memory records into Knowledge entries.
    #[prop(rename = "knowledge")]
    Knowledge,
    /// Synthesize Memory and Knowledge into Cognition records.
    #[prop(rename = "cognition")]
    Cognition,
    /// Both Knowledge and Cognition.
    #[prop(rename = "both")]
    Both,
}

impl ConsolidateTargetKind {
    /// The runtime target this wire value names.
    fn into_runtime(self) -> ConsolidateTarget {
        match self {
            Self::Knowledge => ConsolidateTarget::Knowledge,
            Self::Cognition => ConsolidateTarget::Cognition,
            Self::Both => ConsolidateTarget::Both,
        }
    }
}

/// How the host asks for one explicit consolidation.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct ConsolidateInput {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The subject whose live Memory records are consolidated.
    pub subject: String,
    /// The capture context filter; absent consolidates every context.
    pub context: Option<String>,
    /// The maximum records to read (`1` to `256`); absent uses `32`.
    pub max_records: Option<usize>,
    /// Which layers this call may write to; absent consolidates both.
    pub target: Option<ConsolidateTargetKind>,
    /// The opaque keyset cursor a previous report's `nextCursor` answered.
    pub cursor: Option<String>,
}

/// Structured escalation detail produced when consolidation cannot settle an item.
#[derive(Debug, Clone, JsObject)]
pub struct ConsolidateEscalationView {
    /// Explanation of the ambiguity, contradiction, or redline conflict.
    pub rationale: String,
    /// Admitted evidence ids cited by the escalation.
    pub cited_ids: Vec<String>,
    /// The action that could not settle, when policy held it for review.
    #[prop(skip_none)]
    pub proposed_action: Option<String>,
    /// The held write proposal draft, when policy held a settlement for review.
    #[prop(skip_none)]
    pub proposed_draft: Option<JsonValue>,
}

/// One item outcome in a consolidation report.
#[derive(Debug, Clone, JsObject)]
pub struct ConsolidateItemOutcomeView {
    /// The outcome's wire kind: `knowledge_distilled`, `knowledge_superseded`,
    /// `cognition_appended`, `escalated`, or `no_change`.
    pub kind: String,
    /// The distilled or superseding entry id, when this item wrote Knowledge.
    #[prop(skip_none)]
    pub entry_id: Option<String>,
    /// The retired entry id, when this item superseded Knowledge.
    #[prop(skip_none)]
    pub superseded_entry_id: Option<String>,
    /// The appended cognition record id, when this item wrote Cognition.
    #[prop(skip_none)]
    pub record_id: Option<String>,
    /// The Memory record ids cited by a distillation.
    pub cited_record_ids: Vec<String>,
    /// The evidence ids cited by a cognition append.
    pub cited_ids: Vec<String>,
    /// The escalation detail, present only for an `escalated` item.
    #[prop(skip_none)]
    pub escalation: Option<ConsolidateEscalationView>,
}

/// One consolidation's answer: its item outcomes, settled ids, escalations and paging.
#[derive(Debug, Clone, JsObject)]
pub struct ConsolidateReportView {
    /// Item outcomes in reasoner order.
    pub items: Vec<ConsolidateItemOutcomeView>,
    /// Newly settled live Knowledge entry ids.
    pub settled_knowledge_ids: Vec<String>,
    /// Knowledge entry ids retired by supersession.
    pub superseded_knowledge_ids: Vec<String>,
    /// Newly appended cognition record ids.
    pub settled_cognition_ids: Vec<String>,
    /// Structured escalations, including items held by policy.
    pub escalations: Vec<ConsolidateEscalationView>,
    /// Whether more live Memory records remain beyond `maxRecords`.
    pub has_more: bool,
    /// Whether this call replayed an earlier recorded outcome.
    pub replayed: bool,
    /// Opaque keyset cursor for the next page, present only when `hasMore` is set.
    #[prop(skip_none)]
    pub next_cursor: Option<String>,
}

/// One durable escalation marker as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct MindEscalationView {
    /// The marker's stable id used by `dismissEscalation`.
    pub escalation_id: String,
    /// The workflow that recorded the marker (`"absorb"`, `"consolidate"`, or another workflow).
    pub kind: String,
    /// The subject the marker is scoped to.
    pub subject_id: String,
    /// The pending candidate id, when the marker names one.
    #[prop(skip_none)]
    pub candidate_id: Option<String>,
    /// The candidate revision, when the marker names one.
    #[prop(skip_none)]
    pub candidate_revision: Option<u64>,
    /// Why the item was escalated.
    pub rationale: String,
    /// Admitted evidence ids cited by the escalation.
    pub cited_ids: Vec<String>,
    /// The held write proposal draft, when policy held a settlement for review.
    #[prop(skip_none)]
    pub proposed_draft: Option<JsonValue>,
}

/// One shared entry to adopt into this Mind.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct AdoptWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The host-owned id naming the shared source.
    pub source_scope_id: String,
    /// The shared entry to copy.
    pub source_entry_id: String,
    /// The source revision the copy anchors.
    pub source_revision: u64,
    /// The destination id; absent uses the resolved source id.
    pub destination_entry_id: Option<String>,
}

/// One adoption's answer: its outcome, the copy and its receipt.
#[derive(Debug, Clone, JsObject)]
pub struct AdoptWriteResult {
    /// `adopted` or `already_present`.
    pub outcome: String,
    /// The copy as this Mind holds it.
    pub entry: KnowledgeEntryView,
    /// The receipt the adoption settled under the caller's key.
    pub receipt: WriteReceipt,
}

/// One `spec.` document to write.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct DocumentWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The document's reserved `spec.` entry id.
    pub entry_id: String,
    /// The document's exact UTF-8 bytes.
    pub bytes: String,
    /// The base revision the caller expects; absent is a create.
    pub expected_base_revision: Option<u64>,
}

/// One ordinary Knowledge entry to write.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct KnowledgePutWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The entry, exactly as the wire carries it.
    pub entry: JsonValue,
    /// The base revision the caller expects; absent is a create.
    pub expected_base_revision: Option<u64>,
}

/// One update of the Mind's own carrier entry.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct KnowledgePutCarrierWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The carrier, exactly as the wire carries it.
    pub entry: JsonValue,
    /// The base revision the caller expects; absent is a create.
    pub expected_base_revision: Option<u64>,
}

/// One entry write's answer: the stored entry and its receipt.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgePutWriteResult {
    /// The entry as this Mind now holds it.
    pub entry: KnowledgeEntryView,
    /// The receipt the write settled under the caller's key.
    pub receipt: WriteReceipt,
}

/// One Knowledge entry to supersede with another live entry in the same collection.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct KnowledgeSupersedeWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The entry id to mark superseded.
    pub entry_id: String,
    /// The base revision the caller expects for the entry being superseded.
    pub expected_base_revision: u64,
    /// The live same-collection entry id that supersedes it.
    pub superseding_entry_id: String,
}

/// One Knowledge entry to revoke without naming a successor.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct KnowledgeRevokeWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The entry id to revoke.
    pub entry_id: String,
    /// The base revision the caller expects; absent revokes the current revision.
    pub expected_base_revision: Option<u64>,
}

/// One Knowledge retire answer: the retired entry id, its new revision, its optional successor,
/// its receipt and whether this call replayed a prior receipt.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeRetireWriteResult {
    /// The retired entry id.
    pub entry_id: String,
    /// The new revision assigned by the supersede or revoke update.
    pub revision: u64,
    /// The superseding entry id for `supersedeKnowledge`; absent for `revokeKnowledge`.
    #[prop(skip_none)]
    pub superseded_by: Option<String>,
    /// The receipt the write settled under the caller's key.
    pub receipt: WriteReceipt,
    /// Whether this call replayed a previously persisted receipt without writing.
    pub replayed: bool,
}

/// One Memory record update to write: the record, the revision it expects and the new content.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct UpdateRecordWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The record to update.
    pub record_id: String,
    /// The revision the caller expects; a moved revision refuses `REVISION_CONFLICT`.
    pub expected_revision: u64,
    /// The new content, exactly as the wire carries it.
    pub content: JsonValue,
}

/// One Memory record deletion to write: the record and the revision it expects.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct DeleteRecordWriteRequest {
    /// The caller key; `1` to `128` bytes and no control characters.
    pub idempotency_key: String,
    /// The record to tombstone.
    pub record_id: String,
    /// The revision the caller expects; a moved revision refuses `REVISION_CONFLICT`.
    pub expected_revision: u64,
    /// An optional human-readable reason recorded on the tombstone.
    pub reason: Option<String>,
}

/// The receipt fields one record update or deletion answers with.
#[derive(Debug, Clone, JsObject)]
pub struct RecordWriteReceipt {
    /// The `memory_receipts` receipt id.
    pub receipt_id: String,
    /// The caller key the write ran under.
    pub idempotency_key: String,
    /// The request digest the receipt binds.
    pub request_digest: String,
    /// The operation wire name (`"memory.records.update"` or `"memory.records.delete"`).
    pub operation: String,
    /// The state the receipt reports.
    pub state: WriteReceiptState,
    /// The authenticated principal the receipt names.
    pub principal_id: String,
    /// The Mind that owns the record.
    pub mind_id: String,
    /// The RFC 3339 instant the receipt was created at.
    pub created_at: String,
    /// The RFC 3339 instant the write settled.
    pub completed_at: String,
}

/// One record update's answer: the record and revision it assigned, and its receipt.
#[derive(Debug, Clone, JsObject)]
pub struct UpdateRecordWriteResult {
    /// The updated record id.
    pub record_id: String,
    /// The revision the update assigned.
    pub revision: u64,
    /// The receipt the update settled under the caller's key.
    pub receipt: RecordWriteReceipt,
}

/// One record deletion's answer: the tombstoned record and its receipt.
#[derive(Debug, Clone, JsObject)]
pub struct DeleteRecordWriteResult {
    /// The tombstoned record id.
    pub record_id: String,
    /// Whether the record is tombstoned.
    pub tombstoned: bool,
    /// The receipt the deletion settled under the caller's key.
    pub receipt: RecordWriteReceipt,
}

/// One subject to ensure.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct EnsureSubjectInput {
    /// The subject id to register in this Mind's space.
    pub subject_id: String,
}

/// One registered subject.
#[derive(Debug, Clone, JsObject)]
pub struct SubjectInfo {
    /// The subject id.
    pub subject_id: String,
    /// Its open status.
    pub status: String,
    /// Its optimistic-concurrency revision.
    pub revision: u64,
    /// Whether this call created it.
    pub created: bool,
}

/// One grant to issue in this Mind's space.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct GrantIssueInput {
    /// The principal the grant admits.
    pub principal_id: String,
    /// The capabilities the grant covers.
    pub capabilities: Vec<String>,
    /// The placement contexts the grant is restricted to; absent covers the whole space.
    pub context_ids: Option<Vec<String>>,
    /// Whether the restricted contexts also cover shared rows.
    pub shared_access: Option<bool>,
    /// The subject the grant is restricted to.
    pub subject_id: Option<String>,
    /// The RFC 3339 instant the grant expires at.
    pub expires_at: Option<String>,
    /// The caller key the issuance is deduplicated under.
    pub idempotency_key: String,
}

/// One issued grant: its id and the revision it starts at.
#[derive(Debug, Clone, JsObject)]
pub struct GrantIssueResult {
    /// The grant id.
    pub grant_id: String,
    /// Its optimistic-concurrency revision, `1` for a fresh grant.
    pub revision: u64,
}

/// One stored grant, as the space holds it.
#[derive(Debug, Clone, JsObject)]
pub struct GrantView {
    /// The grant id.
    pub grant_id: String,
    /// The principal the grant admits.
    pub principal_id: String,
    /// The capabilities it covers.
    pub capabilities: Vec<String>,
    /// The placement contexts it is restricted to; empty covers the whole space.
    pub context_ids: Vec<String>,
    /// Whether the restricted contexts also cover shared rows.
    pub shared_access: bool,
    /// The subject it is restricted to, when it names one.
    pub subject_id: Option<String>,
    /// The RFC 3339 instant it expires at, when it has one.
    pub expires_at: Option<String>,
    /// The RFC 3339 instant it was revoked at, when it is revoked.
    pub revoked_at: Option<String>,
    /// Its optimistic-concurrency revision.
    pub revision: u64,
    /// The RFC 3339 timestamp it was issued at.
    pub created_at: String,
}

/// How the host asks for one page of this Mind's grants.
#[derive(Debug, Clone, Default, JsObject)]
#[prop(exact)]
pub struct GrantsListInput {
    /// The principal to list; absent lists the caller's own grants unless it is an admin.
    pub principal_id: Option<String>,
    /// The subject to list.
    pub subject_id: Option<String>,
    /// Grants per page; absent reads the authority's bound.
    pub limit: Option<u64>,
    /// The opaque `nextCursor` of the previous page; absent starts at the first grant.
    pub cursor: Option<String>,
}

/// One page of this Mind's grants.
#[derive(Debug, Clone, JsObject)]
pub struct GrantsListResult {
    /// The page's grants, in the authority's order.
    pub grants: Vec<GrantView>,
    /// The opaque cursor that continues the walk; absent means the page is the last.
    pub next_cursor: Option<String>,
}

/// One grant to revoke.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct GrantRevokeInput {
    /// The grant id to revoke.
    pub grant_id: String,
    /// The revision the caller last saw; a moved one refuses `REVISION_CONFLICT`.
    pub expected_revision: u64,
    /// The caller key the revocation is deduplicated under.
    pub idempotency_key: String,
}

/// One revoked grant: its id, whether this call revoked it, and its new revision.
#[derive(Debug, Clone, JsObject)]
pub struct GrantRevokeResult {
    /// The grant id.
    pub grant_id: String,
    /// Whether the grant is revoked; a replay of an already-revoked grant stays `true`.
    pub revoked: bool,
    /// Its revision after the call.
    pub revision: u64,
}

/// Runs the read-only Write Lint precheck over one request; nothing is written.
pub(crate) async fn lint_write(
    mind: &Mind,
    input: WriteLintInput,
) -> Result<WriteLintReportView, JsError> {
    let request = match input.kind {
        WriteLintKind::Memory => WriteLintRequest::Memory {
            subject: input.subject.unwrap_or_default(),
            context: input.context,
            content: input.content.unwrap_or(JsonValue::Null),
            extensions: input.extensions,
        },
        WriteLintKind::Knowledge => {
            let entry = input.entry.ok_or_else(|| {
                invalid_input(
                    "WRITE_LINT_INPUT_INVALID",
                    "`entry` is required for a knowledge lint",
                )
            })?;
            let entry: KnowledgeEntry =
                decoded(serde_json::from_value(entry), "the knowledge entry")?;
            WriteLintRequest::Knowledge {
                entry: Box::new(entry),
            }
        }
        WriteLintKind::Cognition => {
            let record = input.record.ok_or_else(|| {
                invalid_input(
                    "WRITE_LINT_INPUT_INVALID",
                    "`record` is required for a cognition lint",
                )
            })?;
            WriteLintRequest::Cognition {
                record: Box::new(record),
            }
        }
        WriteLintKind::Document => {
            let text = input.text.ok_or_else(|| {
                invalid_input(
                    "WRITE_LINT_INPUT_INVALID",
                    "`text` is required for a document lint",
                )
            })?;
            WriteLintRequest::Document { text }
        }
    };
    let report = resolve(mind.lint_write(request).await)?;
    Ok(WriteLintReportView {
        ok: report.ok,
        violations: report
            .violations
            .into_iter()
            .map(|violation| WriteLintViolationView {
                rule: violation.rule,
                field: violation.field,
                message: violation.message,
                hint: violation.hint,
            })
            .collect(),
    })
}

/// Appends one validated cognition record under the caller's key and answers its receipt.
pub(crate) async fn cognition_append(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: CognitionAppendInput,
) -> Result<CognitionAppendResultView, JsError> {
    validate_key(&input.idempotency_key)?;
    let outcome = resolve(
        mind.cognition_append(CognitionAppendRequest {
            record: input.record,
            expected_carrier_revision: input.expected_carrier_revision,
            idempotency_key: input.idempotency_key.clone(),
        })
        .await,
    )?;
    let receipt = memory_receipt(
        principal_id,
        mind_id,
        WriteOperationKind::CognitionAppend,
        &input.idempotency_key,
        outcome.receipt,
        outcome.replayed,
    );
    Ok(CognitionAppendResultView {
        record_id: outcome.record_id,
        carrier_revision: outcome.carrier_revision,
        append_seq: outcome.append_seq,
        receipt,
        replayed: outcome.replayed,
    })
}

/// Registers one subject in this Mind's space.
pub(crate) async fn ensure_subject(
    mind: &Mind,
    input: EnsureSubjectInput,
) -> Result<SubjectInfo, JsError> {
    validate_text(&input.subject_id, "SUBJECT_INVALID", "the subject id")?;
    let request: MemorySubjectsEnsureRequest = decoded(
        serde_json::from_value(
            json!({ "space_id": mind.row().id.as_str(), "subject_id": input.subject_id }),
        ),
        "the subject request",
    )?;
    let response = resolve(mind.ensure_subject(&request).await)?;
    let body = printed(serde_json::to_value(&response))?;
    let result = receipt_result(&body);
    Ok(SubjectInfo {
        subject_id: text(result, "subject_id")?,
        status: text(result, "status")?,
        revision: number(result, "revision")?.unwrap_or_default(),
        created: result
            .get("created")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
    })
}

/// Issues one grant in this Mind's space under the caller's key.
///
/// The granter's live admin coverage and the authority's non-amplification rule decide it; the
/// space is this handle's own Mind and never a caller-supplied one. Nothing here caches a grant.
pub(crate) async fn issue_grant(
    mind: &Mind,
    mind_id: &str,
    input: GrantIssueInput,
) -> Result<GrantIssueResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(
        &input.principal_id,
        "PRINCIPAL_ID_INVALID",
        "the grantee principal id",
    )?;
    let request: MemoryGrantsGrantRequest = decoded(
        serde_json::from_value(json!({
            "space_id": mind_id,
            "principal_id": input.principal_id,
            "capabilities": input.capabilities,
            "context_ids": input.context_ids.unwrap_or_default(),
            "shared_access": input.shared_access.unwrap_or(false),
            "subject_id": input.subject_id,
            "expires_at": input.expires_at,
            "idempotency_key": input.idempotency_key,
        })),
        "the grant issuance request",
    )?;
    let body = printed(serde_json::to_value(resolve(
        mind.issue_grant(&request).await,
    )?))?;
    let result = receipt_result(&body);
    Ok(GrantIssueResult {
        grant_id: text(result, "grant_id")?,
        revision: number(result, "revision")?.unwrap_or_default(),
    })
}

/// Lists one page of this Mind's grants, read through this handle's live grants.
pub(crate) async fn list_grants(
    mind: &Mind,
    mind_id: &str,
    input: Option<GrantsListInput>,
) -> Result<GrantsListResult, JsError> {
    let input = input.unwrap_or_default();
    let request: MemoryGrantsListRequest = decoded(
        serde_json::from_value(json!({
            "space_id": mind_id,
            "principal_id": input.principal_id,
            "subject_id": input.subject_id,
            "limit": input.limit,
            "cursor": input.cursor,
        })),
        "the grant list request",
    )?;
    let body = printed(serde_json::to_value(resolve(
        mind.list_grants(&request).await,
    )?))?;
    let grants = match body.get("grants").and_then(JsonValue::as_array) {
        Some(rows) => rows.iter().map(GrantView::of).collect::<Result<_, _>>()?,
        None => Vec::new(),
    };
    Ok(GrantsListResult {
        grants,
        next_cursor: body
            .get("next_cursor")
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
    })
}

/// Revokes one grant in this Mind's space under the caller's key.
///
/// The next operation on any open handle re-reads its live grants and refuses this one; nothing
/// here caches it or keeps an already-open handle alive past the revocation.
pub(crate) async fn revoke_grant(
    mind: &Mind,
    mind_id: &str,
    input: GrantRevokeInput,
) -> Result<GrantRevokeResult, JsError> {
    validate_key(&input.idempotency_key)?;
    let request: MemoryGrantsRevokeRequest = decoded(
        serde_json::from_value(json!({
            "space_id": mind_id,
            "grant_id": input.grant_id,
            "expected_revision": input.expected_revision,
            "idempotency_key": input.idempotency_key,
        })),
        "the grant revocation request",
    )?;
    let body = printed(serde_json::to_value(resolve(
        mind.revoke_grant(&request).await,
    )?))?;
    let result = receipt_result(&body);
    Ok(GrantRevokeResult {
        grant_id: text(result, "grant_id")?,
        revoked: result
            .get("revoked")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        revision: number(result, "revision")?.unwrap_or_default(),
    })
}

/// Captures one subject's text under the caller's key.
pub(crate) async fn capture(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: CaptureWriteRequest,
) -> Result<CaptureWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.subject, "SUBJECT_INVALID", "the subject")?;
    let content = json!({ "text": input.text });
    let written = resolve(
        mind.capture_with_receipt(&Capture {
            subject: &input.subject,
            context: input.context.as_deref(),
            content: &content,
            occurred_at: None,
            kind_hint: input.kind_hint.as_deref(),
            idempotency_key: &input.idempotency_key,
            extensions: input.extensions.as_ref(),
        })
        .await,
    )?;
    let body = printed(serde_json::to_value(&written.response))?;
    let result = receipt_result(&body);
    Ok(CaptureWriteResult {
        candidate_ids: strings(result, "candidate_ids"),
        classified: number(result, "classified")?.unwrap_or_default(),
        receipt: memory_receipt(
            principal_id,
            mind_id,
            WriteOperationKind::MemoryCapture,
            &input.idempotency_key,
            written.receipt,
            written.replayed,
        ),
    })
}

/// Settles one pending candidate under the caller's key.
pub(crate) async fn review(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: ReviewWriteRequest,
) -> Result<ReviewWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(
        &input.candidate_id,
        "CANDIDATE_ID_INVALID",
        "the candidate id",
    )?;
    let decision: MemoryCandidatesReviewDecision = decoded(
        serde_json::from_value(input.decision),
        "the review decision",
    )?;
    let written = resolve(
        mind.review_with_receipt(&input.candidate_id, &decision, &input.idempotency_key)
            .await,
    )?;
    let body = printed(serde_json::to_value(&written.response))?;
    let result = receipt_result(&body);
    Ok(ReviewWriteResult {
        outcome: text(result, "outcome")?,
        record_ids: strings(result, "record_ids"),
        receipt: memory_receipt(
            principal_id,
            mind_id,
            WriteOperationKind::MemoryCandidatesReview,
            &input.idempotency_key,
            written.receipt,
            written.replayed,
        ),
    })
}

/// Updates one Memory record's content under the caller's key.
pub(crate) async fn update_record(
    mind: &Mind,
    mind_id: &str,
    input: UpdateRecordWriteRequest,
) -> Result<UpdateRecordWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.record_id, "RECORD_ID_INVALID", "the record id")?;
    let request: MemoryRecordsUpdateRequest = decoded(
        serde_json::from_value(json!({
            "space_id": mind_id,
            "record_id": input.record_id,
            "content": input.content,
            "expected_revision": input.expected_revision,
            "idempotency_key": input.idempotency_key,
        })),
        "the record update request",
    )?;
    let body = printed(serde_json::to_value(resolve(
        mind.update_record(&request).await,
    )?))?;
    let receipt = record_receipt(&body)?;
    let result = receipt_result(&body);
    Ok(UpdateRecordWriteResult {
        record_id: text(result, "record_id")?,
        revision: number(result, "revision")?
            .ok_or_else(|| unexpected("the authority's record update carries no `revision`"))?,
        receipt,
    })
}

/// Tombstones one Memory record under the caller's key.
pub(crate) async fn delete_record(
    mind: &Mind,
    mind_id: &str,
    input: DeleteRecordWriteRequest,
) -> Result<DeleteRecordWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.record_id, "RECORD_ID_INVALID", "the record id")?;
    let mut payload = serde_json::Map::new();
    payload.insert("space_id".to_owned(), JsonValue::String(mind_id.to_owned()));
    payload.insert("record_id".to_owned(), JsonValue::String(input.record_id));
    payload.insert(
        "expected_revision".to_owned(),
        serde_json::json!(input.expected_revision),
    );
    payload.insert(
        "idempotency_key".to_owned(),
        JsonValue::String(input.idempotency_key),
    );
    if let Some(reason) = input.reason {
        payload.insert("reason".to_owned(), JsonValue::String(reason));
    }
    let request: MemoryRecordsDeleteRequest = decoded(
        serde_json::from_value(JsonValue::Object(payload)),
        "the record deletion request",
    )?;
    let body = printed(serde_json::to_value(resolve(
        mind.delete_record(&request).await,
    )?))?;
    let receipt = record_receipt(&body)?;
    let result = receipt_result(&body);
    Ok(DeleteRecordWriteResult {
        record_id: text(result, "record_id")?,
        tombstoned: result
            .get("tombstoned")
            .and_then(JsonValue::as_bool)
            .ok_or_else(|| unexpected("the authority's record deletion carries no `tombstoned`"))?,
        receipt,
    })
}

/// The receipt fields a committed record mutation answers with.
fn record_receipt(body: &JsonValue) -> Result<RecordWriteReceipt, JsError> {
    let state = match text(body, "status")?.as_str() {
        "committed" => WriteReceiptState::Committed,
        other => {
            return Err(unexpected(format!(
                "the authority's receipt carries unexpected status `{other}`"
            )));
        }
    };
    Ok(RecordWriteReceipt {
        receipt_id: text(body, "receipt_id")?,
        idempotency_key: text(body, "idempotency_key")?,
        request_digest: text(body, "payload_digest")?,
        operation: text(body, "op")?,
        state,
        principal_id: text(body, "requester_principal_id")?,
        mind_id: text(body, "space_id")?,
        created_at: text(body, "created_at")?,
        completed_at: text(body, "completed_at")?,
    })
}

/// Captures and settles one subject's text under the caller's key.
pub(crate) async fn absorb(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: AbsorbWriteRequest,
) -> Result<AbsorbWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.subject, "SUBJECT_INVALID", "the subject")?;
    let content = json!({ "text": input.text });
    let written = resolve(
        mind.absorb_with_receipt(&Capture {
            subject: &input.subject,
            context: input.context.as_deref(),
            content: &content,
            occurred_at: None,
            kind_hint: input.kind_hint.as_deref(),
            idempotency_key: &input.idempotency_key,
            extensions: input.extensions.as_ref(),
        })
        .await,
    )?;
    // `absorb` replays the capture receipt, so the capture operation's row is what its key holds.
    Ok(AbsorbWriteResult {
        outcomes: written
            .response
            .into_iter()
            .map(AbsorbCandidateView::of)
            .collect(),
        receipt: memory_receipt(
            principal_id,
            mind_id,
            WriteOperationKind::MemoryAbsorb,
            &input.idempotency_key,
            written.receipt,
            written.replayed,
        ),
    })
}

/// Sweeps and settles already-pending candidates for one subject through this Mind's reasoner.
pub(crate) async fn absorb_pending(
    mind: &Mind,
    input: AbsorbPendingInput,
) -> Result<AbsorbPendingReportView, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.subject, "SUBJECT_INVALID", "the subject")?;
    let max_candidates = input.max_candidates.unwrap_or(DEFAULT_MAX_CANDIDATES);
    if !(1..=MAX_CANDIDATES).contains(&max_candidates) {
        return Err(invalid_input(
            "MAX_CANDIDATES_INVALID",
            format!("`maxCandidates` is 1 to {MAX_CANDIDATES}"),
        ));
    }
    let report = resolve(
        mind.absorb_pending(&AbsorbPendingRequest {
            subject_id: &input.subject,
            context: input.context.as_deref(),
            max_candidates,
            idempotency_key: &input.idempotency_key,
            cursor: input.cursor.as_deref(),
            skip_escalated: input.skip_escalated.unwrap_or(false),
        })
        .await,
    )?;
    Ok(AbsorbPendingReportView {
        items: report
            .items
            .into_iter()
            .map(AbsorbPendingItemView::of)
            .collect(),
        has_more: report.has_more,
        next_cursor: report.next_cursor,
    })
}

/// Consolidates a subject's live Memory records into Knowledge and Cognition through this Mind.
pub(crate) async fn consolidate(
    mind: &Mind,
    input: ConsolidateInput,
) -> Result<ConsolidateReportView, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.subject, "SUBJECT_INVALID", "the subject")?;
    let max_records = input.max_records.unwrap_or(DEFAULT_MAX_RECORDS);
    if !(1..=MAX_RECORDS).contains(&max_records) {
        return Err(invalid_input(
            "MAX_RECORDS_INVALID",
            format!("`maxRecords` is 1 to {MAX_RECORDS}"),
        ));
    }
    let report = resolve(
        mind.consolidate(&ConsolidateRequest {
            subject_id: &input.subject,
            context: input.context.as_deref(),
            max_records,
            target: input
                .target
                .map(ConsolidateTargetKind::into_runtime)
                .unwrap_or(ConsolidateTarget::Both),
            idempotency_key: &input.idempotency_key,
            cursor: input.cursor.as_deref(),
        })
        .await,
    )?;
    Ok(ConsolidateReportView::of(report))
}

/// Lists this Mind's durable escalation markers that are not dismissed.
pub(crate) async fn list_escalations(mind: &Mind) -> Result<Vec<MindEscalationView>, JsError> {
    let escalations = resolve(mind.list_escalations().await)?;
    Ok(escalations
        .into_iter()
        .map(MindEscalationView::of)
        .collect())
}

/// Marks one durable escalation marker dismissed and answers the dismissed marker.
pub(crate) async fn dismiss_escalation(
    mind: &Mind,
    escalation_id: String,
) -> Result<MindEscalationView, JsError> {
    let escalation = resolve(mind.dismiss_escalation(&escalation_id).await)?;
    Ok(MindEscalationView::of(escalation))
}

/// Copies one shared entry into this Mind under the caller's key.
pub(crate) async fn adopt(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: AdoptWriteRequest,
) -> Result<AdoptWriteResult, JsError> {
    // The handle's live admission and its configured route are judged before any request field,
    // so a revoked or route-less handle answers the fixed `NOT_AUTHORIZED` whatever the key or
    // the source names. The runtime re-runs the admission and its transaction re-authorizes.
    resolve(mind.admit_adoption().await)?;
    validate_key(&input.idempotency_key)?;
    validate_text(
        &input.source_scope_id,
        "SOURCE_SCOPE_INVALID",
        "the source scope id",
    )?;
    validate_text(
        &input.source_entry_id,
        "ENTRY_ID_INVALID",
        "the source entry id",
    )?;
    let request: KnowledgeAdoptRequest = decoded(
        serde_json::from_value(json!({
            "source_scope_id": input.source_scope_id,
            "source_entry_id": input.source_entry_id,
            "source_revision": input.source_revision,
            "destination_scope_id": mind_id,
            "destination_entry_id": input.destination_entry_id,
            "idempotency_key": input.idempotency_key,
        })),
        "the adoption request",
    )?;
    let written = resolve(mind.adopt_with_receipt(&request).await)?;
    let (outcome, entry) = match written.response {
        KnowledgeAdoptResponse::Variant0 { outcome, entry, .. } => (outcome.to_string(), entry),
        KnowledgeAdoptResponse::Variant1 { .. } => {
            return Err(unexpected("the adoption answer is an error envelope"));
        }
    };
    // The answer's own entry is the one the receipt bound, so a replay after a later update or a
    // deletion still projects the committed copy instead of the current state.
    let entry: KnowledgeEntry = serde_json::from_value(printed(serde_json::to_value(&entry))?)
        .map_err(|error| unexpected(format!("the adopted entry does not decode: {error}")))?;
    let entry = KnowledgeEntryView::of(entry)?;
    Ok(AdoptWriteResult {
        outcome,
        entry,
        receipt: memory_receipt(
            principal_id,
            mind_id,
            WriteOperationKind::KnowledgeAdopt,
            &input.idempotency_key,
            written.receipt,
            written.replayed,
        ),
    })
}

/// Writes one ordinary Knowledge entry through the validated gate under the caller's key.
pub(crate) async fn knowledge_put(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: KnowledgePutWriteRequest,
) -> Result<KnowledgePutWriteResult, JsError> {
    knowledge_put_inner(mind, principal_id, mind_id, input, false).await
}

/// Updates the Mind's own carrier entry through the validated gate under the caller's key.
pub(crate) async fn knowledge_put_carrier(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: KnowledgePutCarrierWriteRequest,
) -> Result<KnowledgePutWriteResult, JsError> {
    knowledge_put_inner(
        mind,
        principal_id,
        mind_id,
        KnowledgePutWriteRequest {
            idempotency_key: input.idempotency_key,
            entry: input.entry,
            expected_base_revision: input.expected_base_revision,
        },
        true,
    )
    .await
}

/// One Knowledge put, the ordinary write and the carrier seam alike: the gate answers the entry
/// and the receipt it settled, so the boundary only projects them and names the operation.
async fn knowledge_put_inner(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: KnowledgePutWriteRequest,
    carrier: bool,
) -> Result<KnowledgePutWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    let entry: KnowledgeEntry =
        decoded(serde_json::from_value(input.entry), "the knowledge entry")?;
    let operation = match carrier {
        true => WriteOperationKind::KnowledgePutCarrier,
        false => WriteOperationKind::KnowledgePut,
    };
    let written = resolve(match carrier {
        true => {
            mind.knowledge_put_carrier(entry, input.expected_base_revision, &input.idempotency_key)
                .await
        }
        false => {
            mind.knowledge_put(entry, input.expected_base_revision, &input.idempotency_key)
                .await
        }
    })?;
    let receipt = memory_receipt(
        principal_id,
        mind_id,
        operation,
        &input.idempotency_key,
        written.receipt,
        written.replayed,
    );
    Ok(KnowledgePutWriteResult {
        entry: KnowledgeEntryView::of(written.entry)?,
        receipt,
    })
}

/// Marks one Knowledge entry superseded by another live entry under the caller's key.
pub(crate) async fn knowledge_supersede(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: KnowledgeSupersedeWriteRequest,
) -> Result<KnowledgeRetireWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.entry_id, "ENTRY_ID_INVALID", "the entry id")?;
    validate_text(
        &input.superseding_entry_id,
        "ENTRY_ID_INVALID",
        "the superseding entry id",
    )?;
    let written = resolve(
        mind.knowledge_supersede(
            &input.entry_id,
            input.expected_base_revision,
            &input.superseding_entry_id,
            &input.idempotency_key,
        )
        .await,
    )?;
    Ok(knowledge_retire_result(
        principal_id,
        mind_id,
        WriteOperationKind::KnowledgeSupersede,
        &input.idempotency_key,
        written,
    ))
}

/// Withdraws one Knowledge entry without naming a successor under the caller's key.
pub(crate) async fn knowledge_revoke(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: KnowledgeRevokeWriteRequest,
) -> Result<KnowledgeRetireWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.entry_id, "ENTRY_ID_INVALID", "the entry id")?;
    let written = resolve(
        mind.knowledge_revoke(
            &input.entry_id,
            input.expected_base_revision,
            &input.idempotency_key,
        )
        .await,
    )?;
    Ok(knowledge_retire_result(
        principal_id,
        mind_id,
        WriteOperationKind::KnowledgeRevoke,
        &input.idempotency_key,
        written,
    ))
}

/// Projects one runtime retire outcome into this module's DTO and uniform write receipt.
fn knowledge_retire_result(
    principal_id: &str,
    mind_id: &str,
    operation: WriteOperationKind,
    idempotency_key: &str,
    written: KnowledgeRetireOutcome,
) -> KnowledgeRetireWriteResult {
    let replayed = written.replayed;
    let receipt = memory_receipt(
        principal_id,
        mind_id,
        operation,
        idempotency_key,
        written.receipt,
        replayed,
    );
    KnowledgeRetireWriteResult {
        entry_id: written.entry_id,
        revision: written.revision,
        superseded_by: written.superseded_by,
        receipt,
        replayed,
    }
}

/// Writes one `spec.` document through the document gate under the caller's key.
pub(crate) async fn write_document(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: DocumentWriteRequest,
) -> Result<KnowledgePutWriteResult, JsError> {
    validate_key(&input.idempotency_key)?;
    validate_text(&input.entry_id, "ENTRY_ID_INVALID", "the document id")?;
    let document = SourceDocument {
        entry_id: input.entry_id,
        bytes: input.bytes,
    };
    // The gate's own flag: a fresh write reports `false` and a same-key resend that staged nothing
    // reports `true`, so the answer is never attributed from a lookup before the write.
    let (written, replayed) = resolve(
        mind.write_document_with_receipt(
            &document,
            input.expected_base_revision,
            &input.idempotency_key,
        )
        .await,
    )?;
    let receipt = document_receipt(
        principal_id,
        mind_id,
        &input.idempotency_key,
        &written,
        replayed,
    )?;
    // The gate answers the version this call's receipt bound: a replay after a later revision or a
    // delete still projects the committed one.
    let entry = KnowledgeEntryView::of(written)?;
    Ok(KnowledgePutWriteResult { entry, receipt })
}

/// Resolves one receipt under this handle's own principal and Mind.
pub(crate) async fn write_receipt(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    query: WriteReceiptQuery,
) -> Result<WriteReceipt, JsError> {
    validate_key(&query.idempotency_key)?;
    let operation = query.operation;
    match operation.memory_operation() {
        Some(store) => {
            let held = resolve(
                mind.memory_write_receipt(store, &query.idempotency_key)
                    .await,
            )?;
            Ok(match held {
                Some(receipt) => {
                    if query
                        .request_digest
                        .as_deref()
                        .is_some_and(|digest| digest != receipt.request_digest)
                    {
                        return Err(digest_conflict());
                    }
                    memory_receipt(
                        principal_id,
                        mind_id,
                        operation,
                        &query.idempotency_key,
                        receipt,
                        false,
                    )
                }
                None => unknown(
                    principal_id,
                    mind_id,
                    operation,
                    &query.idempotency_key,
                    query.request_digest,
                ),
            })
        }
        None => {
            let served = resolve(
                mind.document_write_receipt(
                    &query.idempotency_key,
                    query.request_digest.as_deref(),
                )
                .await,
            )?;
            let (state, outcomes) = match served.receipt {
                Receipt::Committed(outcomes) => (
                    WriteReceiptState::Committed,
                    outcomes.into_iter().map(WriteTargetOutcome::of).collect(),
                ),
                Receipt::Incomplete(outcomes) => (
                    WriteReceiptState::Incomplete,
                    outcomes.into_iter().map(WriteTargetOutcome::of).collect(),
                ),
                Receipt::InFlight => (WriteReceiptState::InFlight, Vec::new()),
                Receipt::Unknown => (WriteReceiptState::Unknown, Vec::new()),
            };
            let (artifact_ids, revision) = published(&outcomes);
            // An `unknown` lookup matched no receipt, so it names none; a stored intent answers the
            // digest this handle's write bound, even when the query omitted its own.
            let receipt_id = match state {
                WriteReceiptState::Unknown => String::new(),
                _ => query.idempotency_key.clone(),
            };
            let request_digest = served.request_digest.or(query.request_digest);
            Ok(WriteReceipt {
                receipt_id,
                idempotency_key: query.idempotency_key,
                request_digest,
                state,
                replayed: false,
                provenance: WriteProvenance {
                    principal_id: principal_id.to_owned(),
                    mind_id: mind_id.to_owned(),
                    operation,
                    artifact_ids,
                    committed_revision: revision,
                    created_at: None,
                    completed_at: None,
                },
                outcomes,
                failure: None,
            })
        }
    }
}

/// The receipt one Memory write holds under its key, as the boundary reports it.
fn memory_receipt(
    principal_id: &str,
    mind_id: &str,
    operation: WriteOperationKind,
    idempotency_key: &str,
    receipt: MemoryWriteReceipt,
    replayed: bool,
) -> WriteReceipt {
    let (state, completed_at, artifact_ids, revision, failure) = match receipt.state {
        MemoryWriteReceiptState::Committed {
            completed_at,
            result,
        } => {
            let (artifact_ids, revision) = published_result(operation, &result);
            (
                WriteReceiptState::Committed,
                Some(completed_at),
                artifact_ids,
                revision,
                None,
            )
        }
        MemoryWriteReceiptState::InFlight => {
            (WriteReceiptState::InFlight, None, Vec::new(), None, None)
        }
        MemoryWriteReceiptState::Failed {
            completed_at,
            code,
            message,
            details,
        } => (
            WriteReceiptState::Failed,
            Some(completed_at),
            Vec::new(),
            None,
            Some(MindcoreRefusal {
                code: SpokeRejectCode::from_wire(&code).unwrap_or(SpokeRejectCode::InternalError),
                message,
                details: (!details.is_empty()).then_some(JsonValue::Object(details)),
            }),
        ),
    };
    WriteReceipt {
        receipt_id: receipt.receipt_id,
        idempotency_key: idempotency_key.to_owned(),
        request_digest: Some(receipt.request_digest),
        state,
        replayed,
        provenance: WriteProvenance {
            principal_id: principal_id.to_owned(),
            mind_id: mind_id.to_owned(),
            operation,
            artifact_ids,
            committed_revision: revision,
            created_at: Some(receipt.created_at),
            completed_at,
        },
        outcomes: Vec::new(),
        failure,
    }
}

/// The receipt one document write answered with, as its entry carries it.
fn document_receipt(
    principal_id: &str,
    mind_id: &str,
    idempotency_key: &str,
    entry: &KnowledgeEntry,
    replayed: bool,
) -> Result<WriteReceipt, JsError> {
    let body = printed(serde_json::to_value(entry))?;
    let member = body
        .get("extensions")
        .and_then(|extensions| extensions.get("mindcore"))
        .and_then(|namespace| namespace.get("write_receipt"))
        .ok_or_else(|| unexpected("the document answer carries no write receipt"))?;
    let state = match member.get("state").and_then(JsonValue::as_str) {
        Some("committed") => WriteReceiptState::Committed,
        Some("incomplete") => WriteReceiptState::Incomplete,
        _ => return Err(unexpected("the document receipt carries no terminal state")),
    };
    let outcomes: Vec<WriteTargetOutcome> = member
        .get("outcomes")
        .and_then(JsonValue::as_array)
        .map(|outcomes| outcomes.iter().map(WriteTargetOutcome::of_value).collect())
        .unwrap_or_default();
    let (artifact_ids, revision) = published(&outcomes);
    Ok(WriteReceipt {
        receipt_id: idempotency_key.to_owned(),
        idempotency_key: idempotency_key.to_owned(),
        request_digest: member
            .get("digest")
            .and_then(JsonValue::as_str)
            .map(str::to_owned),
        state,
        replayed,
        provenance: WriteProvenance {
            principal_id: principal_id.to_owned(),
            mind_id: mind_id.to_owned(),
            operation: WriteOperationKind::KnowledgeDocumentWrite,
            artifact_ids,
            committed_revision: revision,
            created_at: None,
            completed_at: None,
        },
        outcomes,
        failure: None,
    })
}

/// The receipt a fresh key that matched nothing answers.
fn unknown(
    principal_id: &str,
    mind_id: &str,
    operation: WriteOperationKind,
    idempotency_key: &str,
    request_digest: Option<String>,
) -> WriteReceipt {
    WriteReceipt {
        receipt_id: String::new(),
        idempotency_key: idempotency_key.to_owned(),
        request_digest,
        state: WriteReceiptState::Unknown,
        replayed: false,
        provenance: WriteProvenance {
            principal_id: principal_id.to_owned(),
            mind_id: mind_id.to_owned(),
            operation,
            artifact_ids: Vec::new(),
            committed_revision: None,
            created_at: None,
            completed_at: None,
        },
        outcomes: Vec::new(),
        failure: None,
    }
}

/// The ids one committed receipt names, and the revision it assigned.
fn published_result(
    operation: WriteOperationKind,
    result: &JsonValue,
) -> (Vec<String>, Option<u64>) {
    match operation {
        // Absorb settles the capture receipt, whose result names the candidates it classified.
        WriteOperationKind::MemoryCapture | WriteOperationKind::MemoryAbsorb => {
            (strings(result, "candidate_ids"), None)
        }
        WriteOperationKind::MemoryCandidatesReview => (strings(result, "record_ids"), None),
        WriteOperationKind::KnowledgeAdopt
        | WriteOperationKind::KnowledgePut
        | WriteOperationKind::KnowledgePutCarrier => match result.get("entry") {
            Some(entry) => (
                entry
                    .get("entry_id")
                    .and_then(JsonValue::as_str)
                    .map(|entry_id| vec![entry_id.to_owned()])
                    .unwrap_or_default(),
                entry.get("revision").and_then(JsonValue::as_u64),
            ),
            None => (Vec::new(), None),
        },
        WriteOperationKind::KnowledgeSupersede | WriteOperationKind::KnowledgeRevoke => (
            result
                .get("entry_id")
                .and_then(JsonValue::as_str)
                .map(|entry_id| vec![entry_id.to_owned()])
                .unwrap_or_default(),
            result.get("revision").and_then(JsonValue::as_u64),
        ),
        WriteOperationKind::CognitionAppend => (
            result
                .get("record_id")
                .and_then(JsonValue::as_str)
                .map(|record_id| vec![record_id.to_owned()])
                .unwrap_or_default(),
            result.get("carrier_revision").and_then(JsonValue::as_u64),
        ),
        _ => (Vec::new(), None),
    }
}

impl GrantView {
    /// The boundary shape of one wire grant row.
    fn of(value: &JsonValue) -> Result<Self, JsError> {
        let optional = |member: &str| {
            value
                .get(member)
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        };
        Ok(Self {
            grant_id: text(value, "grant_id")?,
            principal_id: text(value, "principal_id")?,
            capabilities: strings(value, "capabilities"),
            context_ids: strings(value, "context_ids"),
            shared_access: value
                .get("shared_access")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            subject_id: optional("subject_id"),
            expires_at: optional("expires_at"),
            revoked_at: optional("revoked_at"),
            revision: number(value, "revision")?.unwrap_or_default(),
            created_at: text(value, "created_at")?,
        })
    }
}

/// The artifacts and revision a document write's outcomes name.
fn published(outcomes: &[WriteTargetOutcome]) -> (Vec<String>, Option<u64>) {
    let artifacts = outcomes
        .iter()
        .filter(|outcome| outcome.published)
        .map(|outcome| outcome.entry_id.clone())
        .collect();
    let revision = outcomes.iter().find_map(|outcome| outcome.version);
    (artifacts, revision)
}

impl ConsolidateReportView {
    /// The boundary shape of one runtime consolidation report.
    fn of(report: ConsolidateReport) -> Self {
        Self {
            items: report
                .items
                .into_iter()
                .map(ConsolidateItemOutcomeView::of)
                .collect(),
            settled_knowledge_ids: report.settled_knowledge_ids,
            superseded_knowledge_ids: report.superseded_knowledge_ids,
            settled_cognition_ids: report.settled_cognition_ids,
            escalations: report
                .escalations
                .into_iter()
                .map(ConsolidateEscalationView::of)
                .collect(),
            has_more: report.has_more,
            replayed: report.replayed,
            next_cursor: report.next_cursor,
        }
    }
}

impl ConsolidateItemOutcomeView {
    /// The boundary shape of one item outcome.
    fn of(outcome: ConsolidateItemOutcome) -> Self {
        match outcome {
            ConsolidateItemOutcome::KnowledgeDistilled {
                entry_id,
                cited_record_ids,
            } => Self {
                kind: "knowledge_distilled".to_owned(),
                entry_id: Some(entry_id),
                superseded_entry_id: None,
                record_id: None,
                cited_record_ids,
                cited_ids: Vec::new(),
                escalation: None,
            },
            ConsolidateItemOutcome::KnowledgeSuperseded {
                entry_id,
                superseded_entry_id,
                cited_record_ids,
            } => Self {
                kind: "knowledge_superseded".to_owned(),
                entry_id: Some(entry_id),
                superseded_entry_id: Some(superseded_entry_id),
                record_id: None,
                cited_record_ids,
                cited_ids: Vec::new(),
                escalation: None,
            },
            ConsolidateItemOutcome::CognitionAppended {
                record_id,
                cited_ids,
            } => Self {
                kind: "cognition_appended".to_owned(),
                entry_id: None,
                superseded_entry_id: None,
                record_id: Some(record_id),
                cited_record_ids: Vec::new(),
                cited_ids,
                escalation: None,
            },
            ConsolidateItemOutcome::Escalated { escalation } => Self {
                kind: "escalated".to_owned(),
                entry_id: None,
                superseded_entry_id: None,
                record_id: None,
                cited_record_ids: Vec::new(),
                cited_ids: Vec::new(),
                escalation: Some(ConsolidateEscalationView::of(escalation)),
            },
            ConsolidateItemOutcome::NoChange => Self {
                kind: "no_change".to_owned(),
                entry_id: None,
                superseded_entry_id: None,
                record_id: None,
                cited_record_ids: Vec::new(),
                cited_ids: Vec::new(),
                escalation: None,
            },
        }
    }
}

impl ConsolidateEscalationView {
    /// The boundary shape of one consolidation escalation.
    fn of(escalation: ConsolidateEscalation) -> Self {
        Self {
            rationale: escalation.rationale,
            cited_ids: escalation.cited_ids,
            proposed_action: escalation.proposed_action,
            proposed_draft: escalation.proposed_draft,
        }
    }
}

impl MindEscalationView {
    /// The boundary shape of one durable escalation marker.
    fn of(escalation: MindEscalation) -> Self {
        Self {
            escalation_id: escalation.escalation_id,
            kind: escalation.kind,
            subject_id: escalation.subject_id,
            candidate_id: escalation.candidate_id,
            candidate_revision: escalation.candidate_revision,
            rationale: escalation.rationale,
            cited_ids: escalation.cited_ids,
            proposed_draft: escalation.proposed_draft,
        }
    }
}

impl AbsorbEscalationView {
    /// The boundary shape of one recorded escalation.
    fn of(escalation: AbsorbEscalation) -> Self {
        Self {
            candidate_id: escalation.candidate_id,
            rationale: escalation.rationale,
            cited_record_ids: escalation.cited_record_ids,
        }
    }
}

impl AbsorbPendingItemView {
    /// The boundary shape of one processed pending candidate.
    fn of(item: AbsorbPendingItem) -> Self {
        Self {
            candidate_id: item.candidate_id,
            outcome: AbsorbCandidateView::of(item.outcome),
            escalation: item.escalation.map(AbsorbEscalationView::of),
        }
    }
}

impl AbsorbCandidateView {
    /// The boundary shape of one absorb outcome.
    fn of(outcome: AbsorbCandidateOutcome) -> Self {
        match outcome {
            AbsorbCandidateOutcome::Settled {
                candidate_id,
                record_ids,
            } => Self {
                candidate_id,
                state: "settled".to_owned(),
                record_ids,
            },
            AbsorbCandidateOutcome::Pending { candidate_id } => Self {
                candidate_id,
                state: "pending".to_owned(),
                record_ids: Vec::new(),
            },
            AbsorbCandidateOutcome::Dropped { candidate_id } => Self {
                candidate_id,
                state: "dropped".to_owned(),
                record_ids: Vec::new(),
            },
        }
    }
}

impl WriteTargetOutcome {
    /// The boundary shape of one receipt outcome.
    fn of(outcome: ReceiptOutcome) -> Self {
        Self {
            collection: outcome.collection,
            entry_id: outcome.entry_id,
            published: outcome.published,
            version: outcome.version,
            commit: outcome.commit,
            reason: outcome.reason,
        }
    }

    /// The same shape from the wire object a document answer carries.
    fn of_value(value: &JsonValue) -> Self {
        Self {
            collection: string_member(value, "collection"),
            entry_id: string_member(value, "entry_id"),
            published: value
                .get("published")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            version: value.get("version").and_then(JsonValue::as_u64),
            commit: value
                .get("commit")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            reason: value
                .get("reason")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
        }
    }
}

/// The caller key every write requires: `1` to `128` bytes and no control characters.
pub(crate) fn validate_key(key: &str) -> Result<(), JsError> {
    if key.is_empty() || key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
        return Err(invalid_input(
            "IDEMPOTENCY_KEY_INVALID",
            format!(
                "`idempotencyKey` is 1 to {MAX_KEY_BYTES} bytes and carries no control characters"
            ),
        ));
    }
    Ok(())
}

/// One key aimed at a different request than the receipt it found.
fn digest_conflict() -> JsError {
    JsError::Error("this idempotency key already names a different request".to_owned())
        .with_code(SpokeRejectCode::IdempotencyConflict.js_name())
        .with(
            "details",
            json!({"reason": REQUEST_DIGEST_MISMATCH, "retry_class": "terminal"}),
        )
}

/// A refusal for an authority answer this surface cannot project.
fn unexpected(message: impl Into<String>) -> JsError {
    JsError::Error(message.into())
        .with_code(SpokeRejectCode::InternalError.js_name())
        .with(
            "details",
            json!({"reason": "RESPONSE_UNEXPECTED", "retry_class": "terminal"}),
        )
}

/// An authority value printed as the wire object its own schema prints.
fn printed(value: Result<JsonValue, serde_json::Error>) -> Result<JsonValue, JsError> {
    value.map_err(|error| unexpected(format!("the authority's answer does not print: {error}")))
}

/// One request decoded into the authority's own type.
fn decoded<T>(value: Result<T, serde_json::Error>, what: &str) -> Result<T, JsError> {
    value.map_err(|error| {
        invalid_input(
            "REQUEST_INVALID",
            format!("{what} does not decode: {error}"),
        )
    })
}

/// The `result` member a committed receipt answer carries.
fn receipt_result(body: &JsonValue) -> &JsonValue {
    body.get("result").unwrap_or(&JsonValue::Null)
}

/// One required text member.
fn text(value: &JsonValue, member: &str) -> Result<String, JsError> {
    value
        .get(member)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            unexpected(format!(
                "the authority's answer carries no textual `{member}`"
            ))
        })
}

/// One whole number, when the answer carries it.
fn number(value: &JsonValue, member: &str) -> Result<Option<u64>, JsError> {
    match value.get(member) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Number(number)) => number.as_u64().map(Some).ok_or_else(|| {
            unexpected(format!(
                "the authority's `{member}` is not a whole non-negative number"
            ))
        }),
        Some(_) => Err(unexpected(format!(
            "the authority's `{member}` is not a whole non-negative number"
        ))),
    }
}

/// One array of text ids; an absent or null member is empty.
fn strings(value: &JsonValue, member: &str) -> Vec<String> {
    value
        .get(member)
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// One text member of a wire object, empty when absent.
fn string_member(value: &JsonValue, member: &str) -> String {
    value
        .get(member)
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_owned()
}
