//! The typed reads a Mind handle answers with: one Knowledge entry, one bounded page of a
//! collection, the Mind's cognition and the Memory recall and record pages.
//!
//! Cursors cross this boundary only as opaque `string | null` values. Their grammar, their
//! bindings and every refusal stay the authority's: a malformed, foreign or moved cursor is the
//! runtime's own `CURSOR_INVALID`, never a silent restart or skip. Open SPOKE bags (an entry's
//! body, anchors and modules; a record's scope, content, provenance and tombstone) cross as
//! `unknown` so no field of the stored value is dropped or reinterpreted here.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;

use mindcore_runtime::ingest::perspective::MAX_FACTS_PER_CLAIM;
use mindcore_runtime::{
    Cognition, EmbeddingIdentity, KnowledgeEntry, KnowledgeHistoryNode, KnowledgeRetiredEntry,
    MemoryCandidatesListRequest, MemoryCandidatesListResponse, MemoryRecallResponse,
    MemoryRecordsGetResponse, MemoryRecordsListRequest, MemoryRecordsListResponse, Mind, Recall,
    VectorQuery,
};
use nsh_core::JsonValue;
use nsh_core::element::{JsError, JsObject, PropEnum};
use serde_json::Map;

use crate::error::{SpokeRejectCode, invalid_input, resolve};
use crate::types::validate_text;

/// The largest page a Knowledge read answers: the collection-bound limit the knowledge surfaces
/// share.
const MAX_PAGE: u32 = 512;
/// The largest page a Memory read answers: `MemoryAdapter`'s own `max_page_size`, which the
/// authority enforces however the caller asks.
const MAX_MEMORY_PAGE: u32 = 100;

/// How the host asks for one page of a Mind's Knowledge collection.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct KnowledgeListPageOptions {
    /// Rows per page, `1` to `512`; anything else is refused `INVALID_INPUT`.
    pub limit: u32,
    /// The `nextCursor` of the previous page; absent starts at the first row.
    pub cursor: Option<String>,
}

/// One reference into a pinned document version: the exact bytes a settled item's fact, or a
/// judgment's date, occupies. Settlement derives it from the pinned bytes; nothing here computes
/// an offset or trusts a caller-supplied one.
#[derive(Debug, Clone, JsObject)]
pub struct EvidenceRef {
    /// The document gate id the reference reads.
    pub document_id: String,
    /// The pinned version the reference points into.
    pub version: u64,
    /// The reference's first byte, in UTF-8 bytes of that version.
    pub byte_start: u64,
    /// The reference's end, exclusive, in UTF-8 bytes of that version.
    pub byte_end: u64,
    /// The lowercase BLAKE3 of the pinned version's exact bytes.
    pub digest: String,
}

/// One Knowledge entry as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeEntryView {
    /// The entry's stable id.
    pub entry_id: String,
    /// Its open entry type.
    pub entry_type: String,
    /// Its human-stable name.
    pub canonical_name: String,
    /// Its open status.
    pub status: String,
    /// Its optimistic-concurrency revision, when the authority assigned one.
    pub revision: Option<u64>,
    /// The entry id of its holder, when it has an owner.
    pub owner: Option<String>,
    /// Its open disclosure vocabulary value, when it carries one.
    pub disclosure: Option<String>,
    /// Its closed body, with its open `state` map untouched.
    pub body: JsonValue,
    /// The provenance anchor it was published under, when it has one.
    pub source_anchor: Option<JsonValue>,
    /// The adoption provenance of an adopted copy, when it is one.
    pub adoption_anchor: Option<JsonValue>,
    /// Its functional-dialect bag, untouched.
    pub modules: JsonValue,
    /// Its product-namespace bag, untouched.
    pub extensions: JsonValue,
    /// The settlement provenance's fact references, or null for an entry settled before the
    /// reference-set contract.
    pub evidence: Option<Vec<EvidenceRef>>,
}

/// One page of a Mind's Knowledge collection.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeEntryPageView {
    /// The page's rows, in ascending entry-id order.
    pub entries: Vec<KnowledgeEntryView>,
    /// The opaque cursor that continues the walk; absent means the collection's end.
    pub next_cursor: Option<String>,
}

/// One retired (superseded or revoked) Knowledge entry as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeRetiredEntryView {
    /// The entry's stable id.
    pub entry_id: String,
    /// The stored revision that carries the retirement.
    pub revision: u64,
    /// The live successor that superseded it, when it was superseded.
    pub superseded_by: Option<String>,
    /// The RFC 3339 instant it was revoked at, when it was revoked.
    pub revoked_at: Option<String>,
    /// The retired entry as this Mind holds it.
    pub entry: KnowledgeEntryView,
}

/// One page of a Mind's retired Knowledge entries.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeRetiredPageView {
    /// The page's retired rows, in ascending entry-id order.
    pub entries: Vec<KnowledgeRetiredEntryView>,
    /// The opaque cursor that continues the walk; absent means the retired set's end.
    pub next_cursor: Option<String>,
}

/// One node of a persisted supersession history chain.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeHistoryNodeView {
    /// The node entry's stable id.
    pub entry_id: String,
    /// The node entry's stored revision.
    pub revision: u64,
    /// The live successor that superseded it, when it was superseded.
    pub superseded_by: Option<String>,
    /// The RFC 3339 instant it was revoked at, when it was revoked.
    pub revoked_at: Option<String>,
    /// The node entry as this Mind holds it.
    pub entry: KnowledgeEntryView,
    /// The retained revision checkpoints of this node, in ascending order.
    pub revisions: Vec<u64>,
}

/// One entry's persisted supersession history chain, oldest predecessor first.
#[derive(Debug, Clone, JsObject)]
pub struct KnowledgeHistoryChainView {
    /// The entry id the caller asked about.
    pub entry_id: String,
    /// The chain nodes, oldest predecessor first.
    pub nodes: Vec<KnowledgeHistoryNodeView>,
    /// Whether the walk stopped because a supersession edge would revisit an entry id.
    pub cycle: bool,
    /// Whether the walk stopped at the 32-edge bound while another edge remained.
    pub truncated: bool,
}

/// This Mind's committed cognition.
#[derive(Debug, Clone, JsObject)]
pub struct CognitionView {
    /// The carrier revision the read served.
    pub carrier_revision: u64,
    /// The carrier's current-view cognition records, in carrier order.
    pub records: Vec<JsonValue>,
    /// The derived `MindState` wire value for this read.
    pub mind_state: JsonValue,
}

/// One Memory recall as the host supplies it.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct RecallInput {
    /// The subject whose records are read.
    pub subject: String,
    /// The read selection member, exactly as the wire carries it.
    pub selection: JsonValue,
    /// Records per page, `1` to `100`; anything else is refused `INVALID_INPUT`.
    pub max_items: u32,
    /// The byte budget of a page, when the caller sets one.
    pub max_bytes: Option<u64>,
    /// The query the authority ranks against, when the caller sends one.
    pub query: Option<String>,
    /// The opaque `nextCursor` of the previous page; absent starts a fresh recall.
    pub cursor: Option<String>,
}

/// One Memory record as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct MemoryRecordView {
    /// The record's provider-assigned id.
    pub record_id: String,
    /// The Mind that holds it.
    pub space_id: String,
    /// The subject it belongs to.
    pub subject_id: String,
    /// Its open kind.
    pub kind: String,
    /// Its optimistic-concurrency revision.
    pub revision: u64,
    /// Its write placement, untouched.
    pub scope: JsonValue,
    /// Its content, untouched.
    pub content: JsonValue,
    /// Who captured it and when, untouched.
    pub provenance: JsonValue,
    /// The tombstone of a deleted record; absent on a live one.
    pub tombstone: Option<JsonValue>,
    /// The RFC 3339 timestamp it was captured at.
    pub created_at: String,
    /// The RFC 3339 timestamp it was last written at.
    pub updated_at: String,
    /// Its product-namespace bag, untouched.
    pub extensions: JsonValue,
    /// The settlement provenance's fact references, or null for a record settled before the
    /// reference-set contract.
    pub evidence: Option<Vec<EvidenceRef>>,
}

/// One page of ranked Memory records.
#[derive(Debug, Clone, JsObject)]
pub struct MemoryRecallPageView {
    /// The page's records, in the authority's ranked order.
    pub records: Vec<MemoryRecordView>,
    /// The opaque cursor that continues the walk; absent means the recall's end.
    pub next_cursor: Option<String>,
    /// Whether the budget cut the authorized set.
    #[prop(default)]
    pub truncated: bool,
}

/// The bounded Knowledge read a context pack plans.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct KnowledgeReadPlan {
    /// Rows per release page step, `1` to `512`; absent reads the maximum.
    pub page_size: Option<u32>,
    /// The opaque cursor a previous `knowledgeListPage` answered; absent starts the sequence.
    pub cursor: Option<String>,
}

/// One context pack as the host asks for it.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct RecallContextInput {
    /// The Memory recall the pack serves.
    pub recall: RecallInput,
    /// The byte budget: one token per UTF-8 byte of each packed item.
    pub max_tokens: u32,
    /// The bounded Knowledge read; absent reads the whole collection, page by page.
    pub knowledge: Option<KnowledgeReadPlan>,
    /// Optional byte reserve guaranteed to the Knowledge slot before bidirectional water-filling;
    /// absent uses a 50/50 split (`floor(maxTokens / 2)`), and values above `maxTokens` clamp to
    /// `maxTokens`.
    pub knowledge_reserve: Option<u32>,
}

/// One packed context as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct ContextPackView {
    /// The packed records, in the authority's ranked order.
    pub records: Vec<MemoryRecordView>,
    /// The packed Knowledge entries, ranked `(score DESC, entry_id ASC)` when `recall.query` is
    /// supplied and in collection order otherwise.
    pub knowledge: Vec<KnowledgeEntryView>,
    /// The tokens the whole pack charged.
    pub tokens_used: u64,
}

/// One record list as the host supplies it.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct RecordsListInput {
    /// The subject listed; absent names the handle's own authenticated principal.
    pub subject_id: Option<String>,
    /// Whether to read the saved definition's primary subject instead of the authenticated
    /// caller. `true` resolves it through this Mind's own authorized profile read; it is mutually
    /// exclusive with `subjectId`, and a Mind without a saved definition refuses `PROFILE_ABSENT`.
    /// Omitted, `null` or `false` keeps the caller-default subject.
    pub profile_subject: Option<bool>,
    /// The read selection member; absent lists every record of the subject.
    pub scope: Option<JsonValue>,
    /// Whether deleted records are listed too.
    pub include_tombstoned: Option<bool>,
    /// Records per page, `1` to `100`; anything else is refused `INVALID_INPUT`.
    pub limit: Option<u32>,
    /// The opaque `nextCursor` of the previous page; absent starts at the first record.
    pub cursor: Option<String>,
}

/// One page of a subject's Memory records.
#[derive(Debug, Clone, JsObject)]
pub struct MemoryRecordsPageView {
    /// The page's records, in the authority's order.
    pub records: Vec<MemoryRecordView>,
    /// The opaque cursor that continues the walk; absent means the list's end.
    pub next_cursor: Option<String>,
}

/// The lifecycle status of a Memory candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum CandidateStatusKind {
    /// Awaiting review or dismissal.
    #[prop(rename = "pending")]
    Pending,
    /// Already settled by review or dismissal.
    #[prop(rename = "consumed")]
    Consumed,
}

/// One candidate list as the host supplies it.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct CandidatesListInput {
    /// The subject listed; absent names the handle's own authenticated principal.
    pub subject_id: Option<String>,
    /// Whether to read the saved definition's primary subject instead of the authenticated
    /// caller. `true` resolves it through this Mind's own authorized profile read; it is mutually
    /// exclusive with `subjectId`, and a Mind without a saved definition refuses `PROFILE_ABSENT`.
    /// Omitted, `null` or `false` keeps the caller-default subject.
    pub profile_subject: Option<bool>,
    /// Optional status filter (`"pending"` or `"consumed"`); absent lists both.
    pub status: Option<CandidateStatusKind>,
    /// Candidates per page, `1` to `100`; anything else is refused `INVALID_INPUT`.
    pub limit: Option<u32>,
    /// The opaque `nextCursor` of the previous page; absent starts at the first candidate.
    pub cursor: Option<String>,
}

/// One Memory candidate as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct MemoryCandidateView {
    /// The candidate's provider-assigned id.
    pub candidate_id: String,
    /// The Mind that holds it.
    pub space_id: String,
    /// The subject it belongs to.
    pub subject_id: String,
    /// Its lifecycle status (`"pending"` or `"consumed"`).
    pub status: CandidateStatusKind,
    /// Its optimistic-concurrency revision.
    pub revision: u64,
    /// Its write placement, untouched.
    pub capture_scope: JsonValue,
    /// Its classification verdict and rationale codes, untouched.
    pub classification: JsonValue,
    /// Who captured it and when, untouched.
    pub provenance: JsonValue,
    /// The proposed record kind and content (when pending) or kind (when consumed), untouched.
    pub proposed: Option<JsonValue>,
    /// The consumption summary when `status` is `"consumed"`; absent while pending.
    pub consumed_by: Option<JsonValue>,
    /// The content digest recorded on consumption; absent while pending.
    pub content_digest: Option<String>,
    /// The RFC 3339 instant the event occurred at, when supplied.
    pub occurred_at: Option<String>,
    /// The RFC 3339 expiry instant of a pending candidate, when set.
    pub expires_at: Option<String>,
    /// The RFC 3339 timestamp it was captured at.
    pub created_at: String,
    /// Its product-namespace bag, untouched.
    pub extensions: JsonValue,
}

/// One page of a subject's Memory candidates.
#[derive(Debug, Clone, JsObject)]
pub struct MemoryCandidatesPageView {
    /// The page's candidates, in the authority's order.
    pub candidates: Vec<MemoryCandidateView>,
    /// The opaque cursor that continues the walk; absent means the list's end.
    pub next_cursor: Option<String>,
}

/// Embedding identity attached to a frame retrieval vector query.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct FrameEmbeddingIdentity {
    /// Embedding provider identifier.
    pub provider_id: String,
    /// Embedding model identifier.
    pub model_id: String,
    /// Embedding model version string.
    pub model_version: String,
    /// Expected vector dimensionality.
    pub dim: u32,
}

/// Vector query supplied alongside lexical retrieval text for frame assembly.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct FrameVectorQuery {
    /// Dense query embedding vector of finite numbers.
    pub vector: Vec<f64>,
    /// Embedding identity verifying vector compatibility.
    pub identity: FrameEmbeddingIdentity,
}

/// One ranked search hit naming a document section, its pinned span and its score.
#[derive(Debug, Clone, JsObject)]
pub struct SearchHitView {
    /// The collection the hit belongs to.
    pub collection: String,
    /// The document entry id.
    pub entry_id: String,
    /// The pinned document version.
    pub version: u64,
    /// The section identifier within the pinned version.
    pub section_id: String,
    /// Inclusive UTF-8 byte start offset of the section span.
    pub span_start: u64,
    /// Exclusive UTF-8 byte end offset of the section span.
    pub span_end: u64,
    /// BLAKE3-128 digest of the exact section span bytes, as lowercase hex.
    pub span_digest: String,
    /// The ranked hit score.
    pub score: f64,
}

/// What one vector backfill embedded and stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, JsObject)]
pub struct ReindexVectorsReportView {
    /// Projected document sections embedded under the serving identity.
    pub document_sections: u64,
    /// Live Knowledge entries embedded under the serving identity.
    pub knowledge_entries: u64,
    /// Live Memory records embedded under the serving identity.
    pub memory_records: u64,
    /// Provider batch calls made while embedding.
    pub batches: u64,
}

/// Retrieval parameters for deterministic frame assembly.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct FrameRetrievalInput {
    /// Lexical retrieval query text.
    pub text: String,
    /// Optional embedding vector query.
    pub query: Option<FrameVectorQuery>,
    /// Maximum retrieved sections to consider.
    pub k: u32,
    /// Maximum retrieved sections per document.
    pub per_document_cap: u32,
}

/// Request parameters for assembling one deterministic `MindFrame`.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct AssembleMindFrameInput {
    /// The Memory recall included in the frame.
    pub recall: RecallInput,
    /// The counterparty identifier for frame context.
    pub counterparty_id: String,
    /// The scene context metered into `mDelta`.
    pub scene_ctx: String,
    /// Retrieval parameters for document sections.
    pub retrieval: FrameRetrievalInput,
    /// Total frame token budget (canonical UTF-8 byte tokenizer).
    pub budget: u32,
    /// Optional reserve budget preserved during packing; defaults to `0`.
    pub min_reserve: Option<u32>,
    /// Explicit assembly time in RFC 3339 format.
    pub now: String,
    /// Optional host extension metadata (`correlation_id` and `timestamp` only).
    pub host_ext: Option<JsonValue>,
    /// Optional watermark returned from a previous frame to verify snapshot freshness.
    pub watermark: Option<JsonValue>,
}

/// One hard rule admitted into `m1` of a `MindFrame`.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct FrameRuleView {
    /// The Knowledge collection holding the rule.
    pub collection: String,
    /// The entry id of the rule.
    pub entry_id: String,
    /// Optional section id for section-scoped rules.
    pub section_id: Option<String>,
    /// The rule kind.
    pub kind: String,
    /// The rule body payload, untouched.
    pub body: JsonValue,
}

/// Pinned hydration handle for a soft-procedure section in `m1Proc`.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct FrameProcedureHandleView {
    /// The Knowledge collection holding the document.
    pub collection: String,
    /// The document entry id.
    pub entry_id: String,
    /// The pinned document version.
    pub version: u64,
    /// The section identifier within the document.
    pub section_id: String,
    /// Inclusive UTF-8 byte start offset in the pinned version.
    pub byte_start: u64,
    /// Exclusive UTF-8 byte end offset in the pinned version.
    pub byte_end: u64,
    /// The section span digest.
    pub span_digest: String,
}

/// One soft-procedure section admitted into `m1Proc` of a `MindFrame`.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct FrameProcedureView {
    /// The Knowledge collection holding the document.
    pub collection: String,
    /// The document entry id.
    pub entry_id: String,
    /// The section identifier.
    pub section_id: String,
    /// The procedure kind.
    pub kind: String,
    /// Document byte position used for packing and continuation order.
    pub position: u64,
    /// Serialized byte size of the section.
    pub byte_size: u64,
    /// Whether the section exceeded the inline procedure budget.
    pub oversized: bool,
    /// Inline procedure body when not oversized; absent otherwise.
    pub body: Option<JsonValue>,
    /// Pinned hydration handle referencing the source section.
    pub handle: FrameProcedureHandleView,
}

/// Whether one retrieval channel served a frame query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum ChannelReadinessKind {
    /// The channel ranked the visible candidate set.
    #[prop(rename = "served")]
    Served,
    /// The channel had nothing to rank for this query.
    #[prop(rename = "unavailable")]
    Unavailable,
}

/// Retrieval channel readiness reported in `completenessFlags.retrievalReadiness`.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct RetrievalReadinessView {
    /// Whether the lexical channel served the query.
    pub lexical: ChannelReadinessKind,
    /// Whether the vector channel served the query.
    pub vector: ChannelReadinessKind,
    /// How many admitted candidates the per-document cap removed before scoring.
    pub truncated: u64,
}

/// Token accounting reported in `completenessFlags.tokenMeter`.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct FrameTokenMeterView {
    /// Total frame token budget.
    pub total: u64,
    /// Configured minimum reserve budget.
    pub min_reserve: u64,
    /// Tokens charged to `m0`.
    pub m0: u64,
    /// Tokens charged to hard rules (`m1`).
    pub m1_hard: u64,
    /// Tokens charged to soft procedures (`m1Proc`).
    pub m1_proc: u64,
    /// Tokens charged to `m2` items.
    pub m2: u64,
    /// Tokens charged to `mDelta`.
    pub m_delta: u64,
    /// Remaining tokens available for `m2`.
    pub m2_remain: u64,
}

/// Decisions, omissions, and token accounting reported beside a `MindFrame`.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct FrameCompletenessFlagsView {
    /// Whether hard rules exceeded the frame budget.
    pub rule_overflow: bool,
    /// Whether assembly halted due to hard-rule overflow.
    pub overflow_halt: bool,
    /// Rule ids that overflowed the budget.
    pub overflowed_rule_ids: Vec<String>,
    /// Tokens required by the overflowed rules.
    pub overflow_needed_tokens: u64,
    /// Budget available for hard rules when overflow occurred.
    pub overflow_budget: u64,
    /// Whether at least one rule section has an unresolved conflict.
    pub conflict_pending: bool,
    /// Conflicted section identifiers.
    pub conflict_ids: Vec<String>,
    /// Suppressed section identifiers.
    pub suppressed: Vec<String>,
    /// Applicable procedure sections that could not be pinned.
    pub unanchored: Vec<String>,
    /// Item identifiers truncated to fit the budget.
    pub truncated: Vec<String>,
    /// Per-slot token meter.
    pub token_meter: FrameTokenMeterView,
    /// Retrieval channel readiness for this frame's search; absent when the authority omitted it.
    pub retrieval_readiness: Option<RetrievalReadinessView>,
}

/// One assembled deterministic `MindFrame`.
#[derive(Debug, Clone, PartialEq, JsObject)]
pub struct MindFrameView {
    /// The Mind's identity slot.
    pub m0: String,
    /// Admitted hard rules.
    pub m1: Vec<FrameRuleView>,
    /// Admitted soft-procedure sections.
    pub m1_proc: Vec<FrameProcedureView>,
    /// Admitted `m2` evidence items with source-specific provenance, untouched.
    pub m2: Vec<JsonValue>,
    /// Metered scene context slot.
    pub m_delta: String,
    /// Pure retrieval-mod hints.
    pub mod_hints: Vec<String>,
    /// Completeness flags and token accounting.
    pub completeness_flags: FrameCompletenessFlagsView,
    /// Version-vector watermark for replay verification, untouched.
    pub watermark: JsonValue,
    /// Sorted `hostExt` keys admitted by the frame audit.
    pub host_ext_keys: Vec<String>,
    /// Derived cognition carrier wire value, when the frame carries one.
    pub cognition: Option<JsonValue>,
    /// Admitted fact Knowledge items, untouched; empty when the frame carries none.
    pub facts: Vec<JsonValue>,
}

/// One ranked search over this Mind's admitted documents: lexical alone, or lexical plus the
/// supplied query embedding under its exact serving identity.
pub(crate) async fn search(
    mind: &Mind,
    query: String,
    limit: u32,
    vector: Option<FrameVectorQuery>,
) -> Result<Vec<SearchHitView>, JsError> {
    if limit == 0 {
        return Err(invalid_input(
            "SEARCH_LIMIT_INVALID",
            "`limit` must be at least one",
        ));
    }
    let hits = match vector {
        Some(vector) => {
            let vector = search_vector(vector)?;
            resolve(
                mind.search_with_vector(&query, vector, limit as usize)
                    .await,
            )?
        }
        None => resolve(mind.search(&query, limit as usize).await)?,
    };
    Ok(hits
        .into_iter()
        .map(|hit| SearchHitView {
            collection: hit.handle.document.collection,
            entry_id: hit.handle.document.entry_id,
            version: hit.handle.version,
            section_id: hit.handle.section,
            span_start: hit.handle.span.start as u64,
            span_end: hit.handle.span.end as u64,
            span_digest: hit.handle.span_digest,
            score: hit.score,
        })
        .collect())
}

/// One caller-supplied query embedding validated at the boundary before it reaches the runtime.
fn search_vector(query: FrameVectorQuery) -> Result<VectorQuery, JsError> {
    if query.vector.iter().any(|value| !value.is_finite()) {
        return Err(invalid_input(
            "VECTOR_QUERY_INVALID",
            "search vector values must be finite numbers",
        ));
    }
    validate_text(
        &query.identity.provider_id,
        "VECTOR_QUERY_INVALID",
        "the embedding provider id",
    )?;
    validate_text(
        &query.identity.model_id,
        "VECTOR_QUERY_INVALID",
        "the embedding model id",
    )?;
    validate_text(
        &query.identity.model_version,
        "VECTOR_QUERY_INVALID",
        "the embedding model version",
    )?;
    Ok(VectorQuery {
        vector: query.vector.into_iter().map(|value| value as f32).collect(),
        identity: EmbeddingIdentity {
            provider_id: query.identity.provider_id,
            model_id: query.identity.model_id,
            model_version: query.identity.model_version,
            dim: query.identity.dim as usize,
        },
    })
}

/// Rebuild this Mind's vector caches from its live content; a no-op report without an embedder.
pub(crate) async fn reindex_vectors(mind: &Mind) -> Result<ReindexVectorsReportView, JsError> {
    let report = resolve(mind.reindex_vectors().await)?;
    Ok(ReindexVectorsReportView {
        document_sections: report.document_sections as u64,
        knowledge_entries: report.knowledge_entries as u64,
        memory_records: report.memory_records as u64,
        batches: report.batches as u64,
    })
}

/// One entry of this Mind's collection, or its stored revision when `revision` names one.
pub(crate) async fn knowledge_get(
    mind: &Mind,
    entry_id: String,
    revision: Option<u64>,
) -> Result<KnowledgeEntryView, JsError> {
    validate_text(&entry_id, "ENTRY_ID_INVALID", "the entry id")?;
    let entry = resolve(mind.knowledge_get(&entry_id, revision).await)?;
    KnowledgeEntryView::of(entry)
}

/// One keyset page of this Mind's live non-document rows.
pub(crate) async fn knowledge_list_page(
    mind: &Mind,
    options: KnowledgeListPageOptions,
) -> Result<KnowledgeEntryPageView, JsError> {
    let limit = page_size(options.limit, "limit")?;
    let page = resolve(
        mind.knowledge_list_page(limit, options.cursor.as_deref())
            .await,
    )?;
    Ok(KnowledgeEntryPageView {
        entries: page
            .entries
            .into_iter()
            .map(KnowledgeEntryView::of)
            .collect::<Result<_, _>>()?,
        next_cursor: page.next_cursor,
    })
}

/// One keyset page of this Mind's retired (superseded or revoked) non-document rows.
pub(crate) async fn knowledge_list_retired(
    mind: &Mind,
    limit: u32,
    cursor: Option<String>,
) -> Result<KnowledgeRetiredPageView, JsError> {
    let limit = page_size(limit, "limit")?;
    let page = resolve(mind.knowledge_list_retired(limit, cursor.as_deref()).await)?;
    Ok(KnowledgeRetiredPageView {
        entries: page
            .entries
            .into_iter()
            .map(KnowledgeRetiredEntryView::of)
            .collect::<Result<_, _>>()?,
        next_cursor: page.next_cursor,
    })
}

/// One entry's persisted supersession lineage and retained revision checkpoints.
pub(crate) async fn knowledge_history(
    mind: &Mind,
    entry_id: String,
) -> Result<KnowledgeHistoryChainView, JsError> {
    validate_text(&entry_id, "ENTRY_ID_INVALID", "the entry id")?;
    let chain = resolve(mind.knowledge_history_chain(&entry_id).await)?;
    Ok(KnowledgeHistoryChainView {
        entry_id: chain.entry_id,
        nodes: chain
            .nodes
            .into_iter()
            .map(KnowledgeHistoryNodeView::of)
            .collect::<Result<_, _>>()?,
        cycle: chain.cycle,
        truncated: chain.truncated,
    })
}

/// This Mind's committed cognition, or `null` for a Mind that has judged nothing.
pub(crate) async fn cognition_read(mind: &Mind) -> Result<Option<CognitionView>, JsError> {
    let cognition = resolve(mind.cognition_read().await)?;
    match cognition {
        Some(cognition) => Ok(Some(CognitionView::of(mind, cognition).await?)),
        None => Ok(None),
    }
}

/// One page of this Mind's settled Memory records.
pub(crate) async fn recall(
    mind: &Mind,
    input: RecallInput,
) -> Result<MemoryRecallPageView, JsError> {
    validate_text(&input.subject, "SUBJECT_INVALID", "the subject")?;
    let max_items = u64::from(memory_page_size(input.max_items, "maxItems")?.get());
    let recall = Recall {
        subject: &input.subject,
        selection: &input.selection,
        max_items,
        max_bytes: input.max_bytes,
        query: input.query.as_deref(),
        cursor: input.cursor.as_deref(),
    };
    match resolve(mind.recall(&recall).await)? {
        MemoryRecallResponse::Variant0 {
            records,
            next_cursor,
            truncated,
            ..
        } => Ok(MemoryRecallPageView {
            records: records
                .into_iter()
                .map(|record| MemoryRecordView::of(serde_json::to_value(&record)))
                .collect::<Result<_, _>>()?,
            next_cursor: next_cursor.map(String::from),
            truncated,
        }),
        MemoryRecallResponse::Variant1 { .. } => Err(unexpected(
            "the authority's recall answer is an error envelope",
        )),
    }
}

/// One packed context: the Memory page ranked and the Knowledge collection streamed into the
/// bytes the records left behind.
///
/// The pack reads the Knowledge slot in bounded pages under the plan's `pageSize`, starting after
/// the row its cursor names, and revalidates the whole admitted snapshot before returning: a row
/// or covering grant that moved during provider work is `REVISION_CONFLICT`, never a partial pack.
pub(crate) async fn recall_context(
    mind: &Mind,
    input: RecallContextInput,
) -> Result<ContextPackView, JsError> {
    validate_text(&input.recall.subject, "SUBJECT_INVALID", "the subject")?;
    let max_tokens = match std::num::NonZeroUsize::new(input.max_tokens as usize) {
        Some(max_tokens) => max_tokens,
        None => {
            return Err(invalid_input(
                "MAX_TOKENS_INVALID",
                "`maxTokens` must be at least one",
            ));
        }
    };
    let max_items = u64::from(memory_page_size(input.recall.max_items, "maxItems")?.get());
    let knowledge = input.knowledge.unwrap_or(KnowledgeReadPlan {
        page_size: None,
        cursor: None,
    });
    let page = match knowledge.page_size {
        Some(value) => page_size(value, "pageSize")?,
        None => NonZeroU32::new(MAX_PAGE).expect("the shared page bound"),
    };
    let recall = Recall {
        subject: &input.recall.subject,
        selection: &input.recall.selection,
        max_items,
        max_bytes: input.recall.max_bytes,
        query: input.recall.query.as_deref(),
        cursor: input.recall.cursor.as_deref(),
    };
    let knowledge_reserve = input
        .knowledge_reserve
        .map(|value| {
            usize::try_from(value).map_err(|_| {
                invalid_input(
                    "KNOWLEDGE_RESERVE_INVALID",
                    "`knowledgeReserve` does not fit this platform's budget range",
                )
            })
        })
        .transpose()?;
    let plan = mindcore_runtime::KnowledgeReadPlan {
        page_size: std::num::NonZeroUsize::new(page.get() as usize)
            .expect("a bounded page is positive"),
        cursor: knowledge.cursor,
        knowledge_reserve,
    };
    let pack = resolve(
        mind.recall_context_with_plan(&recall, max_tokens, &plan)
            .await,
    )?;
    Ok(ContextPackView {
        records: pack
            .records
            .into_iter()
            .map(|record| MemoryRecordView::of(serde_json::to_value(&record)))
            .collect::<Result<_, _>>()?,
        knowledge: pack
            .knowledge
            .into_iter()
            .map(KnowledgeEntryView::of)
            .collect::<Result<_, _>>()?,
        tokens_used: pack.tokens_used as u64,
    })
}

/// One page of one subject's Memory records.
///
/// The subject is the caller's or the handle's own principal when the host names none; the
/// selection defaults to every record of that subject.
pub(crate) async fn records_list(
    mind: &Mind,
    store: &mindcore_runtime::MindStore,
    caller: &mindcore_runtime::CallerId,
    space_id: String,
    principal_id: String,
    input: RecordsListInput,
) -> Result<MemoryRecordsPageView, JsError> {
    let limit = match input.limit {
        Some(limit) => Some(memory_page_size(limit, "limit")?.get()),
        None => None,
    };
    let subject_id = resolve_subject_id(
        store,
        caller,
        &space_id,
        principal_id,
        input.profile_subject,
        input.subject_id,
    )
    .await?;
    let selection = input
        .scope
        .unwrap_or_else(|| serde_json::json!({"mode": "subject_all"}));
    let request: MemoryRecordsListRequest = serde_json::from_value(serde_json::json!({
        "space_id": space_id,
        "subject_id": subject_id,
        "selection": selection,
        "include_tombstoned": input.include_tombstoned.unwrap_or(false),
        "limit": limit,
        "cursor": input.cursor,
    }))
    .map_err(|error| {
        invalid_input(
            "RECORDS_LIST_INVALID",
            format!("the record list request does not decode: {error}"),
        )
    })?;
    match resolve(mind.list_records(&request).await)? {
        MemoryRecordsListResponse::Variant0 {
            records,
            next_cursor,
            ..
        } => Ok(MemoryRecordsPageView {
            records: records
                .into_iter()
                .map(|record| MemoryRecordView::of(serde_json::to_value(&record)))
                .collect::<Result<_, _>>()?,
            next_cursor: next_cursor.map(String::from),
        }),
        MemoryRecordsListResponse::Variant1 { .. } => Err(unexpected(
            "the authority's record list answer is an error envelope",
        )),
    }
}

/// One page of one subject's Memory candidates.
///
/// The subject defaults to the handle's own principal unless `subjectId` or `profileSubject`
/// selects another. Admission requires live `review` coverage over the subject and each
/// candidate's placement.
pub(crate) async fn list_candidates(
    mind: &Mind,
    store: &mindcore_runtime::MindStore,
    caller: &mindcore_runtime::CallerId,
    space_id: String,
    principal_id: String,
    input: CandidatesListInput,
) -> Result<MemoryCandidatesPageView, JsError> {
    let limit = match input.limit {
        Some(limit) => Some(memory_page_size(limit, "limit")?.get()),
        None => None,
    };
    let subject_id = resolve_subject_id(
        store,
        caller,
        &space_id,
        principal_id,
        input.profile_subject,
        input.subject_id,
    )
    .await?;
    let mut raw = Map::new();
    raw.insert("space_id".to_owned(), JsonValue::String(space_id));
    raw.insert("subject_id".to_owned(), JsonValue::String(subject_id));
    if let Some(status) = input.status {
        raw.insert(
            "status".to_owned(),
            JsonValue::String(status.js_name().to_owned()),
        );
    }
    if let Some(limit) = limit {
        raw.insert("limit".to_owned(), serde_json::json!(limit));
    }
    if let Some(cursor) = input.cursor {
        raw.insert("cursor".to_owned(), JsonValue::String(cursor));
    }
    let request: MemoryCandidatesListRequest = serde_json::from_value(JsonValue::Object(raw))
        .map_err(|error| {
            invalid_input(
                "CANDIDATES_LIST_INVALID",
                format!("the candidate list request does not decode: {error}"),
            )
        })?;
    let response = resolve(mind.list_candidates(&request).await)?;
    let mut fields = object(serde_json::to_value(&response))?;
    match response {
        MemoryCandidatesListResponse::Variant0 { .. } => {
            let candidates = array(&mut fields, "candidates")?
                .into_iter()
                .map(|value| MemoryCandidateView::of(Ok(value)))
                .collect::<Result<_, _>>()?;
            Ok(MemoryCandidatesPageView {
                candidates,
                next_cursor: optional_text(&mut fields, "next_cursor"),
            })
        }
        MemoryCandidatesListResponse::Variant1 { .. } => Err(unexpected(
            "the authority's candidate list answer is an error envelope",
        )),
    }
}

/// Assembles one deterministic `MindFrame` through `Mind::assemble_frame`.
///
/// The handle fixes `mind_id` and `collection`; `visible` is omitted because the authenticated
/// session always replaces it with its own admitted set.
pub(crate) async fn assemble_mind_frame(
    mind: &Mind,
    mind_id: String,
    collection: String,
    input: AssembleMindFrameInput,
) -> Result<MindFrameView, JsError> {
    validate_text(&input.recall.subject, "SUBJECT_INVALID", "the subject")?;
    validate_text(&input.now, "NOW_INVALID", "the assembly time")?;
    let max_items = u64::from(memory_page_size(input.recall.max_items, "maxItems")?.get());
    let mut recall_budget = Map::new();
    recall_budget.insert("max_items".to_owned(), serde_json::json!(max_items));
    if let Some(max_bytes) = input.recall.max_bytes {
        recall_budget.insert("max_bytes".to_owned(), serde_json::json!(max_bytes));
    }
    let mut memory = serde_json::json!({
        "space_id": mind_id,
        "subject_id": input.recall.subject,
        "selection": input.recall.selection,
        "budget": JsonValue::Object(recall_budget),
    });
    let memory_obj = memory.as_object_mut().expect("object");
    if let Some(query) = input.recall.query {
        memory_obj.insert("query".to_owned(), JsonValue::String(query));
    }
    if let Some(cursor) = input.recall.cursor {
        memory_obj.insert("cursor".to_owned(), JsonValue::String(cursor));
    }
    let query = match input.retrieval.query {
        Some(q) => {
            if q.vector.iter().any(|value| !value.is_finite()) {
                return Err(invalid_input(
                    "VECTOR_QUERY_INVALID",
                    "frame retrieval vector values must be finite numbers",
                ));
            }
            validate_text(
                &q.identity.provider_id,
                "VECTOR_QUERY_INVALID",
                "the embedding provider id",
            )?;
            validate_text(
                &q.identity.model_id,
                "VECTOR_QUERY_INVALID",
                "the embedding model id",
            )?;
            validate_text(
                &q.identity.model_version,
                "VECTOR_QUERY_INVALID",
                "the embedding model version",
            )?;
            serde_json::json!({
                "vector": q.vector,
                "identity": {
                    "provider_id": q.identity.provider_id,
                    "model_id": q.identity.model_id,
                    "model_version": q.identity.model_version,
                    "dim": q.identity.dim,
                }
            })
        }
        None => JsonValue::Null,
    };
    let arguments = serde_json::json!({
        "mind_id": mind_id,
        "memory": memory,
        "counterparty_id": input.counterparty_id,
        "scene_ctx": input.scene_ctx,
        "collection": collection,
        "retrieval": {
            "text": input.retrieval.text,
            "query": query,
            "k": input.retrieval.k,
            "per_document_cap": input.retrieval.per_document_cap,
        },
        "budget": input.budget,
        "min_reserve": input.min_reserve.unwrap_or(0),
        "now": input.now,
        "host_ext": input.host_ext.unwrap_or_else(|| serde_json::json!({})),
        "watermark": input.watermark.unwrap_or(JsonValue::Null),
    });
    let value = resolve(mind.assemble_frame(arguments).await)?;
    MindFrameView::of(value)
}

/// Resolves the target subject for list reads: exclusive `profileSubject` vs `subjectId`, falling
/// back to the handle's own authenticated principal.
async fn resolve_subject_id(
    store: &mindcore_runtime::MindStore,
    caller: &mindcore_runtime::CallerId,
    space_id: &str,
    principal_id: String,
    profile_subject: Option<bool>,
    subject_id: Option<String>,
) -> Result<String, JsError> {
    match (profile_subject.unwrap_or(false), subject_id) {
        (true, Some(_)) => Err(invalid_input(
            "SUBJECT_SELECTION_INVALID",
            "`subjectId` and `profileSubject` are exclusive",
        )),
        (true, None) => {
            let profile = resolve(
                mindcore_runtime::minds::profile(
                    store,
                    caller,
                    &mindcore_runtime::MindId::new(space_id.to_owned()),
                )
                .await,
            )?;
            match profile {
                Some(profile) => Ok(profile.subject_id),
                None => Err(invalid_input(
                    "PROFILE_ABSENT",
                    "the Mind has no saved definition to read a subject from",
                )),
            }
        }
        (false, Some(subject)) => {
            validate_text(&subject, "SUBJECT_INVALID", "the subject id")?;
            Ok(subject)
        }
        (false, None) => Ok(principal_id),
    }
}

impl CognitionView {
    /// The boundary shape of one cognition read: each perspective judgment carries the fact
    /// references of the settled items it cites, resolved through this caller's own reads; the
    /// record's date anchor stays in its settlement metadata, untouched, and a record settled
    /// before the contract answers `null`.
    ///
    /// The distinct citation identities are resolved before any record projects: one admitted read
    /// covers the Knowledge entries and one the Memory records, so a carrier's citation graph costs
    /// two authority reads rather than one per cited item, and the answers do not change.
    async fn of(mind: &Mind, cognition: Cognition) -> Result<Self, JsError> {
        let mut cited = CitedFacts::default();
        cited.collect(mind, &cognition.records).await?;
        let mut records = Vec::with_capacity(cognition.records.len());
        for record in cognition.records {
            records.push(cited.project(record));
        }
        Ok(Self {
            carrier_revision: cognition.carrier_revision,
            records,
            mind_state: cognition.mind_state,
        })
    }
}

impl KnowledgeEntryView {
    /// The boundary shape of one stored entry: its typed identity, its bags untouched.
    pub(crate) fn of(entry: KnowledgeEntry) -> Result<Self, JsError> {
        let mut fields = object(serde_json::to_value(&entry))?;
        let source_anchor = optional_bag(&mut fields, "source_anchor");
        let extensions = bag(&mut fields, "extensions");
        Ok(Self {
            entry_id: text(&mut fields, "entry_id")?,
            entry_type: text(&mut fields, "entry_type")?,
            canonical_name: text(&mut fields, "canonical_name")?,
            status: text(&mut fields, "status")?,
            revision: match fields.remove("revision") {
                Some(JsonValue::Number(revision)) => Some(uint(revision, "revision")?),
                _ => None,
            },
            owner: optional_text(&mut fields, "owner"),
            disclosure: optional_text(&mut fields, "disclosure"),
            body: bag(&mut fields, "body"),
            adoption_anchor: optional_bag(&mut fields, "adoption_anchor"),
            modules: bag(&mut fields, "modules"),
            evidence: settled_evidence(source_anchor.as_ref()),
            source_anchor,
            extensions,
        })
    }
}

impl KnowledgeRetiredEntryView {
    /// The boundary shape of one retired entry row.
    fn of(entry: KnowledgeRetiredEntry) -> Result<Self, JsError> {
        Ok(Self {
            entry_id: entry.entry_id,
            revision: entry.revision,
            superseded_by: entry.superseded_by,
            revoked_at: entry.revoked_at,
            entry: KnowledgeEntryView::of(entry.entry)?,
        })
    }
}

impl KnowledgeHistoryNodeView {
    /// The boundary shape of one history chain node.
    fn of(node: KnowledgeHistoryNode) -> Result<Self, JsError> {
        Ok(Self {
            entry_id: node.entry_id,
            revision: node.revision,
            superseded_by: node.superseded_by,
            revoked_at: node.revoked_at,
            entry: KnowledgeEntryView::of(node.entry)?,
            revisions: node.revisions,
        })
    }
}

impl MemoryRecordView {
    /// The boundary shape of one record: its typed identity, its bags untouched.
    ///
    /// Each response module prints its own record type, so the projection takes the printed wire
    /// object rather than naming one of them.
    fn of(record: Result<JsonValue, serde_json::Error>) -> Result<Self, JsError> {
        let mut fields = object(record)?;
        let provenance = bag(&mut fields, "provenance");
        let content = bag(&mut fields, "content");
        let tombstone = optional_bag(&mut fields, "tombstone");
        let evidence = memory_evidence(&provenance, &content, tombstone.as_ref());
        Ok(Self {
            record_id: text(&mut fields, "record_id")?,
            space_id: text(&mut fields, "space_id")?,
            subject_id: text(&mut fields, "subject_id")?,
            kind: text(&mut fields, "kind")?,
            revision: match fields.remove("revision") {
                Some(JsonValue::Number(revision)) => uint(revision, "revision")?,
                _ => return Err(unexpected("the authority's record carries no `revision`")),
            },
            scope: bag(&mut fields, "scope"),
            content,
            tombstone,
            created_at: text(&mut fields, "created_at")?,
            updated_at: text(&mut fields, "updated_at")?,
            extensions: bag(&mut fields, "extensions"),
            evidence,
            provenance,
        })
    }
}

impl MemoryCandidateView {
    /// The boundary shape of one candidate: its typed identity and status, its bags untouched.
    fn of(candidate: Result<JsonValue, serde_json::Error>) -> Result<Self, JsError> {
        let mut fields = object(candidate)?;
        let status = match text(&mut fields, "status")?.as_str() {
            "pending" => CandidateStatusKind::Pending,
            "consumed" => CandidateStatusKind::Consumed,
            other => {
                return Err(unexpected(format!(
                    "the authority's candidate carries unexpected status `{other}`"
                )));
            }
        };
        let revision = req_uint(&mut fields, "revision")?;
        Ok(Self {
            candidate_id: text(&mut fields, "candidate_id")?,
            space_id: text(&mut fields, "space_id")?,
            subject_id: text(&mut fields, "subject_id")?,
            status,
            revision,
            capture_scope: bag(&mut fields, "capture_scope"),
            classification: bag(&mut fields, "classification"),
            provenance: bag(&mut fields, "provenance"),
            proposed: optional_bag(&mut fields, "proposed"),
            consumed_by: optional_bag(&mut fields, "consumed_by"),
            content_digest: optional_text(&mut fields, "content_digest"),
            occurred_at: optional_text(&mut fields, "occurred_at"),
            expires_at: optional_text(&mut fields, "expires_at"),
            created_at: text(&mut fields, "created_at")?,
            extensions: bag(&mut fields, "extensions"),
        })
    }
}

impl MindFrameView {
    /// The boundary shape of one assembled `MindFrame`, keeping `m2` provenance and `watermark`
    /// untouched.
    fn of(value: JsonValue) -> Result<Self, JsError> {
        let mut fields = object(Ok(value))?;
        let m1 = array(&mut fields, "m1")?
            .into_iter()
            .map(FrameRuleView::of)
            .collect::<Result<_, _>>()?;
        let m1_proc = match fields.remove("m1_proc") {
            Some(JsonValue::Array(items)) => items
                .into_iter()
                .map(FrameProcedureView::of)
                .collect::<Result<_, _>>()?,
            None | Some(JsonValue::Null) => Vec::new(),
            Some(_) => return Err(unexpected("the authority's `m1_proc` is not an array")),
        };
        let m2 = array(&mut fields, "m2")?;
        let cognition = match fields.remove("cognition") {
            None | Some(JsonValue::Null) => None,
            Some(value) => Some(value),
        };
        let facts = match fields.remove("fact_knowledge") {
            None | Some(JsonValue::Null) => Vec::new(),
            Some(JsonValue::Array(items)) => items,
            Some(_) => {
                return Err(unexpected(
                    "the authority's `fact_knowledge` is not an array",
                ));
            }
        };
        let mod_hints = string_array(&mut fields, "mod_hints")?;
        let host_ext_keys = string_array(&mut fields, "host_ext_keys")?;
        let completeness_flags =
            FrameCompletenessFlagsView::of(req_value(&mut fields, "completeness_flags")?)?;
        let watermark = req_value(&mut fields, "watermark")?;
        Ok(Self {
            m0: text(&mut fields, "m0")?,
            m1,
            m1_proc,
            m2,
            m_delta: text(&mut fields, "m_delta")?,
            mod_hints,
            completeness_flags,
            watermark,
            host_ext_keys,
            cognition,
            facts,
        })
    }
}

impl FrameRuleView {
    fn of(value: JsonValue) -> Result<Self, JsError> {
        let mut fields = object(Ok(value))?;
        Ok(Self {
            collection: text(&mut fields, "collection")?,
            entry_id: text(&mut fields, "entry_id")?,
            section_id: optional_text(&mut fields, "section_id"),
            kind: text(&mut fields, "kind")?,
            body: bag(&mut fields, "body"),
        })
    }
}

impl FrameProcedureView {
    fn of(value: JsonValue) -> Result<Self, JsError> {
        let mut fields = object(Ok(value))?;
        let handle = FrameProcedureHandleView::of(req_value(&mut fields, "handle")?)?;
        Ok(Self {
            collection: text(&mut fields, "collection")?,
            entry_id: text(&mut fields, "entry_id")?,
            section_id: text(&mut fields, "section_id")?,
            kind: text(&mut fields, "kind")?,
            position: req_uint(&mut fields, "position")?,
            byte_size: req_uint(&mut fields, "byte_size")?,
            oversized: req_bool(&mut fields, "oversized")?,
            body: optional_bag(&mut fields, "body"),
            handle,
        })
    }
}

impl FrameProcedureHandleView {
    fn of(value: JsonValue) -> Result<Self, JsError> {
        let mut fields = object(Ok(value))?;
        Ok(Self {
            collection: text(&mut fields, "collection")?,
            entry_id: text(&mut fields, "entry_id")?,
            version: req_uint(&mut fields, "version")?,
            section_id: text(&mut fields, "section_id")?,
            byte_start: req_uint(&mut fields, "byte_start")?,
            byte_end: req_uint(&mut fields, "byte_end")?,
            span_digest: text(&mut fields, "span_digest")?,
        })
    }
}

impl FrameCompletenessFlagsView {
    fn of(value: JsonValue) -> Result<Self, JsError> {
        let mut fields = object(Ok(value))?;
        let token_meter = FrameTokenMeterView::of(req_value(&mut fields, "token_meter")?)?;
        let retrieval_readiness = match fields.remove("retrieval_readiness") {
            None | Some(JsonValue::Null) => None,
            Some(value) => Some(RetrievalReadinessView::of(value)?),
        };
        Ok(Self {
            rule_overflow: req_bool(&mut fields, "rule_overflow")?,
            overflow_halt: req_bool(&mut fields, "overflow_halt")?,
            overflowed_rule_ids: string_array(&mut fields, "overflowed_rule_ids")?,
            overflow_needed_tokens: req_uint(&mut fields, "overflow_needed_tokens")?,
            overflow_budget: req_uint(&mut fields, "overflow_budget")?,
            conflict_pending: req_bool(&mut fields, "conflict_pending")?,
            conflict_ids: string_array(&mut fields, "conflict_ids")?,
            suppressed: string_array(&mut fields, "suppressed")?,
            unanchored: string_array(&mut fields, "unanchored")?,
            truncated: string_array(&mut fields, "truncated")?,
            token_meter,
            retrieval_readiness,
        })
    }
}

impl RetrievalReadinessView {
    fn of(value: JsonValue) -> Result<Self, JsError> {
        let mut fields = object(Ok(value))?;
        Ok(Self {
            lexical: channel_readiness(&mut fields, "lexical")?,
            vector: channel_readiness(&mut fields, "vector")?,
            truncated: req_uint(&mut fields, "truncated")?,
        })
    }
}

/// One required channel-readiness member, mapped from its wire name.
fn channel_readiness(
    fields: &mut Map<String, JsonValue>,
    member: &str,
) -> Result<ChannelReadinessKind, JsError> {
    match fields.remove(member) {
        Some(JsonValue::String(value)) if value == "served" => Ok(ChannelReadinessKind::Served),
        Some(JsonValue::String(value)) if value == "unavailable" => {
            Ok(ChannelReadinessKind::Unavailable)
        }
        _ => Err(unexpected(format!(
            "the authority's `{member}` is not a retrieval channel readiness"
        ))),
    }
}

impl FrameTokenMeterView {
    fn of(value: JsonValue) -> Result<Self, JsError> {
        let mut fields = object(Ok(value))?;
        Ok(Self {
            total: req_uint(&mut fields, "total")?,
            min_reserve: req_uint(&mut fields, "min_reserve")?,
            m0: req_uint(&mut fields, "m0")?,
            m1_hard: req_uint(&mut fields, "m1_hard")?,
            m1_proc: opt_uint_or_zero(&mut fields, "m1_proc")?,
            m2: req_uint(&mut fields, "m2")?,
            m_delta: req_uint(&mut fields, "m_delta")?,
            m2_remain: req_uint(&mut fields, "m2_remain")?,
        })
    }
}

/// One Knowledge page bound as the authority takes it: `1..=512`, anything else the caller's own
/// refusal.
fn page_size(value: u32, member: &str) -> Result<NonZeroU32, JsError> {
    bounded_page(value, member, MAX_PAGE, "rows")
}

/// One Memory page bound as the authority takes it: `1..=100`, anything else the caller's own
/// refusal. The authority's own `max_page_size` is the bound; this surface never raises it.
fn memory_page_size(value: u32, member: &str) -> Result<NonZeroU32, JsError> {
    bounded_page(value, member, MAX_MEMORY_PAGE, "records")
}

fn bounded_page(value: u32, member: &str, bound: u32, unit: &str) -> Result<NonZeroU32, JsError> {
    NonZeroU32::new(value)
        .filter(|size| size.get() <= bound)
        .ok_or_else(|| {
            invalid_input(
                "PAGE_LIMIT_INVALID",
                format!("`{member}` is 1 to {bound} {unit}, not {value}"),
            )
        })
}

/// One authority value as the wire object its own schema prints.
fn object(value: Result<JsonValue, serde_json::Error>) -> Result<Map<String, JsonValue>, JsError> {
    match value {
        Ok(JsonValue::Object(fields)) => Ok(fields),
        Ok(_) => Err(unexpected("the authority's answer is not a JSON object")),
        Err(error) => Err(unexpected(format!(
            "the authority's answer does not print: {error}"
        ))),
    }
}

/// One required text member, moved out of a wire object.
fn text(fields: &mut Map<String, JsonValue>, member: &str) -> Result<String, JsError> {
    match fields.remove(member) {
        Some(JsonValue::String(value)) => Ok(value),
        _ => Err(unexpected(format!(
            "the authority's answer carries no textual `{member}`"
        ))),
    }
}

/// One optional text member: absent or `null` is no value.
fn optional_text(fields: &mut Map<String, JsonValue>, member: &str) -> Option<String> {
    match fields.remove(member) {
        Some(JsonValue::String(value)) => Some(value),
        _ => None,
    }
}

/// One whole number, as the wire printed it.
fn uint(number: serde_json::Number, member: &str) -> Result<u64, JsError> {
    number.as_u64().ok_or_else(|| {
        unexpected(format!(
            "the authority's `{member}` is not a whole non-negative number"
        ))
    })
}

/// One required non-negative integer member.
fn req_uint(fields: &mut Map<String, JsonValue>, member: &str) -> Result<u64, JsError> {
    match fields.remove(member) {
        Some(JsonValue::Number(value)) => uint(value, member),
        _ => Err(unexpected(format!(
            "the authority's answer carries no `{member}`"
        ))),
    }
}

/// One optional non-negative integer member defaulting to `0` when absent.
fn opt_uint_or_zero(fields: &mut Map<String, JsonValue>, member: &str) -> Result<u64, JsError> {
    match fields.remove(member) {
        None | Some(JsonValue::Null) => Ok(0),
        Some(JsonValue::Number(value)) => uint(value, member),
        _ => Err(unexpected(format!(
            "the authority's `{member}` is not a whole non-negative number"
        ))),
    }
}

/// One required boolean member.
fn req_bool(fields: &mut Map<String, JsonValue>, member: &str) -> Result<bool, JsError> {
    match fields.remove(member) {
        Some(JsonValue::Bool(value)) => Ok(value),
        _ => Err(unexpected(format!(
            "the authority's answer carries no boolean `{member}`"
        ))),
    }
}

/// One required array member.
fn array(fields: &mut Map<String, JsonValue>, member: &str) -> Result<Vec<JsonValue>, JsError> {
    match fields.remove(member) {
        Some(JsonValue::Array(items)) => Ok(items),
        _ => Err(unexpected(format!(
            "the authority's answer carries no array `{member}`"
        ))),
    }
}

/// One required string-array member.
fn string_array(fields: &mut Map<String, JsonValue>, member: &str) -> Result<Vec<String>, JsError> {
    array(fields, member)?
        .into_iter()
        .map(|item| match item {
            JsonValue::String(text) => Ok(text),
            _ => Err(unexpected(format!(
                "the authority's `{member}` contains a non-string entry"
            ))),
        })
        .collect()
}

/// One required arbitrary JSON member.
fn req_value(fields: &mut Map<String, JsonValue>, member: &str) -> Result<JsonValue, JsError> {
    fields
        .remove(member)
        .ok_or_else(|| unexpected(format!("the authority's answer carries no `{member}`")))
}

/// One bag member, untouched; an absent bag is `null`.
fn bag(fields: &mut Map<String, JsonValue>, member: &str) -> JsonValue {
    fields.remove(member).unwrap_or(JsonValue::Null)
}

/// One bag member a record may or may not carry.
fn optional_bag(fields: &mut Map<String, JsonValue>, member: &str) -> Option<JsonValue> {
    fields.remove(member).filter(|value| !value.is_null())
}

impl EvidenceRef {
    /// One fact reference as the settlement stored it: the camel-case record shape.
    fn of_fact(value: &JsonValue) -> Option<Self> {
        Some(Self {
            document_id: value.get("documentId")?.as_str()?.to_owned(),
            version: value.get("version")?.as_u64()?,
            byte_start: value.get("byteStart")?.as_u64()?,
            byte_end: value.get("byteEnd")?.as_u64()?,
            digest: value.get("digest")?.as_str()?.to_owned(),
        })
    }
}

/// Settlement writes the complete ordered set on one anchor, never in sibling extensions.
fn settled_evidence(anchor: Option<&JsonValue>) -> Option<Vec<EvidenceRef>> {
    let span = anchor?
        .get("extensions")?
        .get("mindcore")?
        .get("quote_span")?;
    span.get("as_of")?.as_str()?;
    let facts = span.get("facts")?.as_array()?;
    if !(1..=MAX_FACTS_PER_CLAIM).contains(&facts.len()) {
        return None;
    }
    facts.iter().map(EvidenceRef::of_fact).collect()
}

/// Only the first capture anchor participates in admission. Tombstones retain audit data only.
fn memory_evidence(
    provenance: &JsonValue,
    content: &JsonValue,
    tombstone: Option<&JsonValue>,
) -> Option<Vec<EvidenceRef>> {
    if tombstone.is_some() || content.get("text")?.as_str()?.trim().is_empty() {
        return None;
    }
    settled_evidence(provenance.get("anchors")?.get(0))
}

/// The cited items' facts, resolved once per identity through this caller's authorized reads.
#[derive(Default)]
struct CitedFacts {
    /// `"<kind>:<id>"` to that identity's facts: `None` for an item this caller may not read, and
    /// no entry for a citation kind this boundary does not resolve.
    facts: BTreeMap<String, Option<Vec<EvidenceRef>>>,
}

impl CitedFacts {
    /// Resolve every distinct identity the carrier's judgments cite, one admitted read per family.
    ///
    /// Only a perspective judgment carries the settlement marker; an older or unrelated belief
    /// cites nothing this boundary resolves, exactly as its projection answers. A missing or
    /// unreadable artifact contributes no facts; any other refusal refuses the whole read.
    async fn collect(&mut self, mind: &Mind, records: &[JsonValue]) -> Result<(), JsError> {
        let mut knowledge: Vec<String> = Vec::new();
        let mut memory: Vec<String> = Vec::new();
        let mut seen = BTreeSet::new();
        for record in records {
            let Some(members) = record.as_object() else {
                continue;
            };
            if !judgment(members) {
                continue;
            }
            for citation in citations(members) {
                let Some(id) = citation.get("id").and_then(JsonValue::as_str) else {
                    continue;
                };
                let kind = citation
                    .get("kind")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default();
                if !seen.insert(format!("{kind}:{id}")) {
                    continue;
                }
                match kind {
                    "knowledge_entry" => knowledge.push(id.to_owned()),
                    "memory_record" => memory.push(id.to_owned()),
                    _ => {}
                }
            }
        }
        let ids: Vec<&str> = knowledge.iter().map(String::as_str).collect();
        for (id, answer) in knowledge
            .iter()
            .zip(resolve(mind.knowledge_get_many(&ids).await)?)
        {
            self.facts.insert(
                format!("knowledge_entry:{id}"),
                answer.map(entry_facts).transpose()?.flatten(),
            );
        }
        for (id, answer) in memory.iter().zip(resolve(mind.get_records(&memory).await)?) {
            self.facts.insert(
                format!("memory_record:{id}"),
                answer.map(record_facts).transpose()?.flatten(),
            );
        }
        Ok(())
    }

    /// One current cognition record with the fact references of the settled items it cites.
    ///
    /// The date span stays where settlement wrote it, beside `evidence` in the same raw record.
    fn project(&self, record: JsonValue) -> JsonValue {
        let JsonValue::Object(mut members) = record else {
            return record;
        };
        if !judgment(&members) {
            members.insert("evidence".to_owned(), JsonValue::Null);
            return JsonValue::Object(members);
        }
        let mut facts: Vec<EvidenceRef> = Vec::new();
        let mut seen = BTreeSet::new();
        for citation in citations(&members) {
            let Some(id) = citation.get("id").and_then(JsonValue::as_str) else {
                continue;
            };
            let kind = citation
                .get("kind")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            for fact in self.item_facts(kind, id) {
                let identity = (
                    fact.document_id.clone(),
                    fact.version,
                    fact.byte_start,
                    fact.byte_end,
                    fact.digest.clone(),
                );
                if seen.insert(identity) {
                    facts.push(fact.clone());
                }
            }
        }
        let evidence = if facts.is_empty() {
            JsonValue::Null
        } else {
            evidence_json(&facts)
        };
        members.insert("evidence".to_owned(), evidence);
        JsonValue::Object(members)
    }

    /// One cited identity's facts; a kind this boundary does not resolve carries none.
    fn item_facts(&self, kind: &str, id: &str) -> &[EvidenceRef] {
        self.facts
            .get(&format!("{kind}:{id}"))
            .and_then(Option::as_deref)
            .unwrap_or_default()
    }
}

/// Only a perspective judgment carries the settlement marker `extensions.mindcore.as_of_span`;
/// an older or unrelated belief has no basis this boundary resolves.
fn judgment(members: &Map<String, JsonValue>) -> bool {
    members
        .get("extensions")
        .and_then(|extensions| extensions.get("mindcore"))
        .and_then(|metadata| metadata.get("as_of_span"))
        .is_some()
}

/// The item citations one judgment's basis names, in order; any other shape cites nothing.
fn citations(members: &Map<String, JsonValue>) -> impl Iterator<Item = &JsonValue> {
    members
        .get("basis")
        .and_then(|basis| basis.get("evidence"))
        .and_then(JsonValue::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
}

/// One settled Knowledge entry's facts, from the anchor the read served.
fn entry_facts(entry: KnowledgeEntry) -> Result<Option<Vec<EvidenceRef>>, JsError> {
    let anchor = entry
        .source_anchor
        .map(serde_json::to_value)
        .transpose()
        .map_err(|error| unexpected(format!("the entry's anchor does not print: {error}")))?;
    Ok(settled_evidence(anchor.as_ref()))
}

/// One settled Memory record's facts, from the provenance the read served.
fn record_facts(response: MemoryRecordsGetResponse) -> Result<Option<Vec<EvidenceRef>>, JsError> {
    let body = serde_json::to_value(&response)
        .map_err(|error| unexpected(format!("the record does not print: {error}")))?;
    let record = &body["record"];
    Ok(memory_evidence(
        &record["provenance"],
        &record["content"],
        record.get("tombstone").filter(|value| !value.is_null()),
    ))
}

/// The wire shape of one reference set, the same member names the settlement stores.
fn evidence_json(refs: &[EvidenceRef]) -> JsonValue {
    JsonValue::Array(
        refs.iter()
            .map(|reference| {
                serde_json::json!({
                    "documentId": reference.document_id,
                    "version": reference.version,
                    "byteStart": reference.byte_start,
                    "byteEnd": reference.byte_end,
                    "digest": reference.digest,
                })
            })
            .collect(),
    )
}

/// A refusal for an authority answer this surface cannot project: the module's own fault, so the
/// host learns the answer's shape is wrong instead of reading an invented value.
fn unexpected(message: impl Into<String>) -> JsError {
    JsError::Error(message.into())
        .with_code(SpokeRejectCode::InternalError.js_name())
        .with(
            "details",
            serde_json::json!({"reason": "RESPONSE_UNEXPECTED", "retry_class": "terminal"}),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mind_frame_view_preserves_hard_rules_procedures_provenance_and_watermark() {
        let watermark = json!({
            "memory_snapshot": [["rec_1", 2]],
            "memory_vectors": [],
            "grant_snapshot": "gs_abc",
            "knowledge_rev": 7,
            "projection": [],
            "document_heads": [["spec.frame", "v1"]],
            "now": "2026-12-26T12:00:00Z"
        });
        let raw = json!({
            "m0": "identity",
            "m1": [{
                "collection": "col_1",
                "entry_id": "spec.frame",
                "section_id": "rule",
                "kind": "rule",
                "body": { "text": "Keep provenance." }
            }],
            "m1_proc": [{
                "collection": "col_1",
                "entry_id": "spec.proc",
                "section_id": "proc",
                "kind": "procedure",
                "position": 42,
                "byte_size": 120,
                "oversized": false,
                "body": { "steps": ["one"] },
                "handle": {
                    "collection": "col_1",
                    "entry_id": "spec.proc",
                    "version": 3,
                    "section_id": "proc",
                    "byte_start": 42,
                    "byte_end": 162,
                    "span_digest": "deadbeef"
                }
            }],
            "m2": [
                {
                    "source": "knowledge",
                    "collection": "col_1",
                    "entry_id": "spec.frame",
                    "section_id": "note"
                },
                {
                    "source": "memory",
                    "record_id": "rec_1",
                    "body": { "text": "anchored" },
                    "version": 2,
                    "anchor": { "source_id": "spec.frame" }
                }
            ],
            "m_delta": "scene",
            "mod_hints": ["hint_a"],
            "completeness_flags": {
                "rule_overflow": true,
                "overflow_halt": true,
                "overflowed_rule_ids": ["spec.frame#rule"],
                "overflow_needed_tokens": 500,
                "overflow_budget": 100,
                "conflict_pending": false,
                "conflict_ids": [],
                "suppressed": ["spec.old#rule"],
                "unanchored": ["rec_unanchored"],
                "truncated": ["item_1"],
                "token_meter": {
                    "total": 4096,
                    "min_reserve": 256,
                    "m0": 8,
                    "m1_hard": 32,
                    "m1_proc": 120,
                    "m2": 64,
                    "m_delta": 5,
                    "m2_remain": 3867
                }
            },
            "watermark": watermark,
            "host_ext_keys": ["correlation_id"]
        });

        let view = MindFrameView::of(raw).expect("projects MindFrameView");
        assert_eq!(view.m0, "identity");
        assert_eq!(view.m1.len(), 1);
        assert_eq!(view.m1[0].entry_id, "spec.frame");
        assert_eq!(view.m1[0].section_id.as_deref(), Some("rule"));
        assert_eq!(view.m1[0].body["text"], "Keep provenance.");
        assert_eq!(view.m1_proc.len(), 1);
        assert_eq!(view.m1_proc[0].handle.version, 3);
        assert_eq!(view.m1_proc[0].handle.span_digest, "deadbeef");
        assert_eq!(view.m2.len(), 2);
        assert_eq!(view.m2[0]["source"], "knowledge");
        assert_eq!(view.m2[1]["source"], "memory");
        assert_eq!(view.m2[1]["record_id"], "rec_1");
        assert!(view.completeness_flags.rule_overflow);
        assert!(view.completeness_flags.overflow_halt);
        assert_eq!(view.completeness_flags.token_meter.min_reserve, 256);
        assert_eq!(view.completeness_flags.token_meter.m1_hard, 32);
        assert_eq!(view.completeness_flags.token_meter.m1_proc, 120);
        assert_eq!(view.completeness_flags.unanchored, vec!["rec_unanchored"]);
        assert_eq!(view.watermark, watermark);
        assert_eq!(view.host_ext_keys, vec!["correlation_id"]);
        assert!(
            view.cognition.is_none(),
            "an omitted cognition projects as null"
        );
        assert!(
            view.facts.is_empty(),
            "an omitted fact_knowledge projects as []"
        );
        assert!(
            view.completeness_flags.retrieval_readiness.is_none(),
            "an omitted retrieval_readiness projects as null"
        );
    }

    #[test]
    fn mind_frame_view_projects_cognition_facts_and_retrieval_readiness() {
        let raw = json!({
            "m0": "identity",
            "m1": [],
            "m1_proc": [],
            "m2": [{
                "source": "memory",
                "record_id": "rec_1",
                "body": { "text": "anchored" },
                "version": 1,
                "anchor": {}
            }],
            "m_delta": "scene",
            "mod_hints": [],
            "completeness_flags": {
                "rule_overflow": false,
                "overflow_halt": false,
                "overflowed_rule_ids": [],
                "overflow_needed_tokens": 0,
                "overflow_budget": 0,
                "conflict_pending": false,
                "conflict_ids": [],
                "suppressed": [],
                "unanchored": [],
                "truncated": ["cognition"],
                "token_meter": {
                    "total": 4096,
                    "min_reserve": 0,
                    "m0": 8,
                    "m1_hard": 0,
                    "m1_proc": 0,
                    "m2": 10,
                    "m_delta": 5,
                    "m2_remain": 4073
                },
                "retrieval_readiness": {
                    "lexical": "served",
                    "vector": "unavailable",
                    "truncated": 4
                }
            },
            "watermark": {},
            "host_ext_keys": [],
            "cognition": {
                "schema_version": 1,
                "mind_state_id": "mn_1",
                "cognition": { "records": [] }
            },
            "fact_knowledge": [{
                "source": "knowledge",
                "collection": "col_1",
                "entry_id": "fact.a",
                "section_id": "",
                "version": 2
            }]
        });

        let view = MindFrameView::of(raw).expect("projects a complete frame");
        assert_eq!(view.cognition.as_ref().unwrap()["mind_state_id"], "mn_1");
        assert_eq!(view.facts.len(), 1);
        assert_eq!(view.facts[0]["entry_id"], "fact.a");
        let readiness = view
            .completeness_flags
            .retrieval_readiness
            .expect("retrieval readiness projects");
        assert_eq!(readiness.lexical, ChannelReadinessKind::Served);
        assert_eq!(readiness.vector, ChannelReadinessKind::Unavailable);
        assert_eq!(readiness.truncated, 4);
    }

    #[test]
    fn memory_candidate_view_projects_pending_and_consumed_losslessly() {
        let pending = MemoryCandidateView::of(Ok(json!({
            "candidate_id": "cand_1",
            "space_id": "mn_1",
            "subject_id": "sub_1",
            "status": "pending",
            "revision": 1,
            "capture_scope": { "visibility": "shared" },
            "classification": { "disposition": "promote", "rationale_codes": [] },
            "provenance": { "anchors": [] },
            "proposed": { "kind": "fact", "content": { "text": "hello" } },
            "expires_at": "2027-01-01T00:00:00Z",
            "created_at": "2026-12-26T12:00:00Z",
            "extensions": {}
        })))
        .expect("projects pending candidate");
        assert_eq!(pending.status, CandidateStatusKind::Pending);
        assert!(pending.consumed_by.is_none());
        assert_eq!(pending.proposed.as_ref().unwrap()["kind"], "fact");

        let consumed = MemoryCandidateView::of(Ok(json!({
            "candidate_id": "cand_2",
            "space_id": "mn_1",
            "subject_id": "sub_1",
            "status": "consumed",
            "revision": 2,
            "capture_scope": { "visibility": "shared" },
            "classification": { "disposition": "promote", "rationale_codes": [] },
            "provenance": { "anchors": [] },
            "consumed_by": {
                "op": "memory.candidates.review",
                "receipt_id": "rct_1",
                "outcome": "promoted",
                "record_ids": ["rec_1"]
            },
            "content_digest": "abc123",
            "created_at": "2026-12-26T12:00:00Z",
            "extensions": {}
        })))
        .expect("projects consumed candidate");
        assert_eq!(consumed.status, CandidateStatusKind::Consumed);
        assert_eq!(consumed.content_digest.as_deref(), Some("abc123"));
        assert_eq!(
            consumed.consumed_by.as_ref().unwrap()["outcome"],
            "promoted"
        );
    }
}
