//! In-process frame assembly contracts.

use std::collections::BTreeMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{MemoryRecallRequest, Principal};

use crate::frame_binding::{FrameItem, FrameRule, HostExt};
use crate::{
    ChannelReadiness, DocumentStore, RetrievalChannel, RetrievalInput, RetrievalReadiness,
    RuleSuppression, RuleVersionFence, SpiError, Suppression, VectorQuery,
};

/// One admitted fact Knowledge entry with the text and vector the query ranks it by.
///
/// `vector` is present only when a stored vector exists under the query's exact identity; a
/// candidate without one still ranks lexically.
#[derive(Clone, Debug, PartialEq)]
pub struct FactKnowledgeCandidate {
    pub item: FrameItem,
    pub text: String,
    pub vector: Option<Vec<f32>>,
}

/// Reciprocal-rank fusion constant, the pairing the retrieval channel uses.
const RRF_K: f64 = 60.0;
/// BM25's term-frequency saturation and length normalisation, shared with the recall scorer.
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

/// The version vector associated with a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watermark {
    pub memory_snapshot: Vec<(String, u64)>,
    pub memory_vectors: Vec<(String, Option<String>)>,
    pub grant_snapshot: String,
    pub knowledge_rev: u64,
    pub projection: Vec<ProjectionWatermark>,
    pub document_heads: Vec<(String, String)>,
    pub now: DateTime<Utc>,
}

/// A document projection cursor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionWatermark {
    pub collection: String,
    pub entry_id: String,
    pub projected_version: u64,
    pub projected_commit: String,
    pub compiler_version: String,
}

/// The frame's in-process representation.
///
/// `m1` is the hard part and is byte-identical to Phase 1A; `m1_proc` is the soft-procedure part
/// that follows it (SPS). The `M1` Mod part — a cognitive-mod projection into the frame — has no
/// producer: the one shipped Mod seam, [`RetrievalMod`], filters or re-orders `M2` and never
/// contributes to `M1`. `cognition` carries the registered carrier's derived `MindState` JSON and
/// `fact_knowledge` the admitted non-carrier, non-spec Knowledge entries; both are soft fields
/// omitted on the wire when empty.
#[derive(Clone, Debug, PartialEq)]
pub struct MindFrame {
    pub m0: String,
    pub m1: Vec<FrameRule>,
    pub m1_proc: Vec<FrameProcedure>,
    pub m2: Vec<FrameItem>,
    pub m_delta: String,
    pub mod_hints: Vec<String>,
    pub completeness_flags: CompletenessFlags,
    pub watermark: Watermark,
    pub host_ext_keys: Vec<String>,
    pub cognition: Option<Value>,
    pub fact_knowledge: Vec<FrameItem>,
}

/// Token accounting under the request's explicit tokenizer and reserve.
///
/// A Phase 1A frame carries one `m1` figure: it is read as `m1_hard`, the hard part it metered,
/// and `m1_proc` defaults to zero.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenMeter {
    pub total: usize,
    pub min_reserve: usize,
    pub m0: usize,
    #[serde(default, alias = "m1")]
    pub m1_hard: usize,
    #[serde(default)]
    pub m1_proc: usize,
    pub m2: usize,
    pub m_delta: usize,
    pub m2_remain: usize,
}

/// Why a fact entry was removed from a frame's admitted facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuppressionReason {
    Superseded,
    Revoked,
    SupersededAndRevoked,
}

/// Decisions and omissions reported beside the slots.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletenessFlags {
    pub rule_overflow: bool,
    pub overflow_halt: bool,
    pub overflowed_rule_ids: Vec<String>,
    pub overflow_needed_tokens: usize,
    pub overflow_budget: usize,
    pub conflict_pending: bool,
    pub conflict_ids: Vec<String>,
    /// Suppressed section triples (JSON arrays) and suppressed or revoked-only fact entry ids.
    pub suppressed: Vec<String>,
    /// Per-item suppression reasons keyed by suppressed fact entry id. Omitted on the wire when
    /// empty so existing serialized frames stay byte-identical.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub suppressed_reasons: BTreeMap<String, SuppressionReason>,
    pub unanchored: Vec<String>,
    pub truncated: Vec<String>,
    pub token_meter: TokenMeter,
    /// Retrieval channel readiness for this frame's search; omitted on the wire when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retrieval_readiness: Option<RetrievalReadiness>,
}

/// The soft-procedure budget: tokenised serialized procedure bytes admitted into `M1` before
/// `M2`, after the hard rules. Frozen in the soft-procedure pre-registration (SPS).
pub const B_PROC: usize = 1024;

/// Host inputs to assembly; time is supplied explicitly.
pub struct FrameRequest<'a> {
    pub mind_id: &'a str,
    pub memory: MemoryRecallRequest,
    pub counterparty_id: &'a str,
    pub scene_ctx: &'a str,
    pub collection: &'a str,
    pub retrieval: RetrievalInput,
    pub budget: usize,
    pub min_reserve: usize,
    pub tokenizer: fn(&str) -> usize,
    pub host_ext: HostExt,
    pub watermark: Option<Watermark>,
}

/// Pure context available to the sole Mod seam.
pub struct RetrievalModContext<'a> {
    pub counterparty_id: &'a str,
    pub scene_ctx: &'a str,
}

/// A pure modifier of the admitted, unsuppressed, non-hard M2 candidate list.
pub trait RetrievalMod: Send + Sync {
    fn id(&self) -> &str;
    fn modify(&self, context: &RetrievalModContext<'_>, candidates: &[FrameItem])
        -> Vec<FrameItem>;
}

/// Hard rules, soft procedures, independently admitted facts, and section decisions.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleSet {
    pub rules: Vec<RuleSection>,
    pub procedures: Vec<ProcedureSection>,
    pub facts: Vec<RuleFact>,
    pub conflicts: Vec<RuleConflict>,
    /// Applicable procedure sections that could not be pinned: named, never loaded (SPS).
    pub unanchored: Vec<RuleConflict>,
}

/// A soft-procedure section hydrated at its pinned projection version.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcedureSection {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
    pub kind: String,
    pub version: u64,
    pub byte_start: usize,
    pub byte_end: usize,
    pub span_digest: String,
    pub bytes: Vec<u8>,
}

/// A reserved section hydrated at its pinned projection version.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleSection {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
    pub kind: String,
    pub version: u64,
    pub bytes: Vec<u8>,
}

/// An independently admitted live rule fact.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleFact {
    pub collection: String,
    pub entry_id: String,
    pub source_anchor: Option<Value>,
    pub payload: Value,
}

/// A reserved section whose suppression is conflicted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleConflict {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
}

/// One soft procedure as the frame carries it: the body, or the oversized descriptor that stands
/// in for it with a complete pinned handle (SPS).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameProcedure {
    pub collection: String,
    pub entry_id: String,
    pub section_id: String,
    pub kind: String,
    /// Document byte position of the section, the packing and continuation order.
    pub position: usize,
    pub byte_size: usize,
    pub oversized: bool,
    pub body: Option<Value>,
    pub handle: ProcedureHandle,
}

/// A procedure's pinned hydration handle: the L2 members of one document section.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProcedureHandle {
    pub collection: String,
    pub entry_id: String,
    pub version: u64,
    pub section_id: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub span_digest: String,
}

/// Narrow hard-rule reader: Facts are independently admitted before being returned, and conflicts
/// remain in the result. Production admission comes from the authenticated tenant composition.
#[async_trait]
pub trait RuleReader: Send + Sync {
    async fn read_rules(
        &self,
        documents: &dyn DocumentStore,
        collection: &str,
        admission: &FrameAdmission,
        freshness: &dyn RuleVersionFence,
    ) -> SpokeResult<RuleSet>;
}

/// Ordered identities used by authenticated frame admission.
pub type SectionKey = (String, String, String);
/// Ordered identity of an independently admitted fact.
pub type FactKey = (String, String);

/// The section and independently admitted fact decisions for a frame. Production generates these
/// from the authenticated tenant and current grants; absent sections and facts are excluded.
#[derive(Default)]
pub struct FrameAdmission {
    pub sections: BTreeMap<SectionKey, Suppression>,
    pub facts: BTreeMap<FactKey, (i64, [u8; 32])>,
}

impl FrameAdmission {
    pub fn fact_admitted(&self, collection: &str, entry_id: &str) -> bool {
        self.facts
            .iter()
            .any(|((c, e), _)| c == collection && e == entry_id)
    }

    pub fn fact_matches(
        &self,
        collection: &str,
        entry_id: &str,
        revision: i64,
        digest: &[u8; 32],
    ) -> bool {
        self.facts.iter().any(|((c, e), (r, p))| {
            c == collection && e == entry_id && *r == revision && p == digest
        })
    }
}

#[async_trait]
impl RuleSuppression for FrameAdmission {
    async fn decide(
        &self,
        collection: &str,
        entry_id: &str,
        section_id: &str,
    ) -> SpokeResult<Suppression> {
        SpokeResult::Ok(
            self.sections
                .iter()
                .find(|((c, e, s), _)| c == collection && e == entry_id && s == section_id)
                .map(|(_, decision)| *decision)
                .unwrap_or(Suppression::Suppressed),
        )
    }
}

/// Frame dependencies, retained for source compatibility. Phase 1A assembly requires an
/// authenticated `FrameSession` and does not read these handles; a session-less call refuses.
/// Production obtains every handle and the admission decision from one authenticated composition;
/// no provider or clock is held here.
pub struct FrameDeps<'a> {
    pub retrieval: &'a dyn RetrievalChannel,
    pub rule_reader: &'a dyn RuleReader,
    pub admission: &'a FrameAdmission,
    pub freshness: &'a dyn RuleVersionFence,
    pub documents: &'a dyn DocumentStore,
}

/// An authenticated session's per-request content decisions.
#[derive(Clone, PartialEq, Eq)]
pub struct FrameContent {
    pub collection: String,
    pub grant_snapshot: String,
    pub knowledge_rev: u64,
    pub projection: Vec<ProjectionWatermark>,
    /// Suppressed section triples (JSON arrays) and suppressed or revoked-only fact entry ids.
    pub suppressed: Vec<String>,
    /// Per-item suppression reasons keyed by suppressed fact entry id.
    pub suppressed_reasons: BTreeMap<String, SuppressionReason>,
    pub conflicts: Vec<String>,
    pub unanchored: Vec<String>,
    /// The layered read set the frame was admitted with: the disclosed `(collection, entry_id,
    /// version)` triples of the frame's collection, ordered. A frame whose set moved before release
    /// refuses, so a document that left disclosure cannot be released.
    pub read_set: Vec<(String, String, u64)>,
}

/// Read operations bound to one admission decision.
#[async_trait]
pub trait FrameSnapshot: Send + Sync {
    fn content(&self) -> &FrameContent;

    /// Trusted host verification of this admission's Fact anchors; the default has none, so a
    /// Fact refuses instead of passing unverified. Bound per admission, a verifier here knows the
    /// admitted collection.
    fn fact_anchor_verifier(&self) -> Option<&dyn FactAnchorVerifier> {
        None
    }

    /// Trusted host verification of this admission's Memory anchors; the default has none, so an
    /// anchored record is reported unanchored instead of packed.
    fn memory_anchor_verifier(&self) -> Option<&dyn MemoryAnchorVerifier> {
        None
    }

    async fn read_rules(&self) -> Result<RuleSet, SpiError>;
    async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError>;
    async fn search(&self, input: &RetrievalInput) -> Result<crate::RetrievalResponse, SpiError>;
    async fn recall(
        &self,
        request: &MemoryRecallRequest,
        query: Option<&crate::VectorQuery>,
    ) -> Result<crate::PageVectors, SpiError>;

    /// Derived `MindState` JSON for this admission's registered cognition carrier, or `None`
    /// when the carrier holds no current-view judgment. The default has none.
    async fn cognition(&self) -> Result<Option<Value>, SpiError> {
        Ok(None)
    }

    /// Admitted `fact` Knowledge entries of this admission's collection (non-carrier, non-spec),
    /// before assembly applies the request budget. The default admits none.
    async fn fact_knowledge(&self) -> Result<Vec<FrameItem>, SpiError> {
        Ok(Vec::new())
    }

    /// Admitted `fact` Knowledge entries with their ranking text and query-identity vectors, for
    /// assembly's query ranking. The default admits none, so an implementation that only answers
    /// [`Self::fact_knowledge`] keeps its deterministic entry-id order.
    async fn fact_knowledge_candidates(
        &self,
        _input: &RetrievalInput,
    ) -> Result<Vec<FactKnowledgeCandidate>, SpiError> {
        Ok(Vec::new())
    }

    /// The release checkpoint, run after content, rules, memory and document heads: a snapshot
    /// that carries a layered read re-asks live authority for its admitted set here, so a grant
    /// revoked, expired or narrowed between admission and release refuses the frame instead of
    /// releasing it.
    ///
    /// The default refuses, with the same bodyless admission refusal a revoked knowledge scope
    /// gives: a `FrameSnapshot` implementer that forgets this hook releases nothing. The one
    /// production override is the runtime frame composition's admitted snapshot
    /// (`crates/mindcore-runtime/src/frame.rs`).
    async fn revalidate_release(&self) -> Result<(), SpiError> {
        Err(release_refused())
    }

    /// The host-selection release checkpoint, run after `routed(...)` returns and before a
    /// routed pack carrying caller-admitted host selections is released.
    ///
    /// Verifies that every selected host record is still live, still authorized for the session's
    /// principal, and still at `selection.revision`. Callers skip this hook when `selections` is
    /// empty.
    ///
    /// The default refuses, matching [`Self::revalidate_release`]: a `FrameSnapshot` implementer
    /// that forgets this hook releases no host-named record.
    async fn revalidate_host_selections(
        &self,
        _selections: &[crate::routing::HostSelection],
    ) -> Result<(), SpiError> {
        Err(release_refused())
    }
}

/// Trusted host verification of a Fact anchor against its source bytes.
pub trait FactAnchorVerifier: Send + Sync {
    fn verify(&self, fact: &RuleFact) -> Result<bool, SpiError>;
}

/// Trusted host verification of a Memory anchor against its source.
pub trait MemoryAnchorVerifier: Send + Sync {
    fn verify(
        &self,
        source_id: &str,
        quote_span: &Value,
        body: &str,
        revision: u64,
    ) -> Result<bool, SpiError>;
}

/// Trusted host clock for grant expiry, independent of caller-supplied frame time.
/// The host must keep this clock outside the frame caller's control.
pub trait FrameClock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// Default host wall clock.
pub struct SystemFrameClock;

impl FrameClock for SystemFrameClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// The storage-independent capabilities bound to one authenticated principal.
///
/// A session holder cannot obtain a document store or its write operations:
///
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.documents(); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.begin_attempt(); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.stage(todo!()); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.publish(todo!(), todo!()); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.rule_reader(); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.retrieval(); }
/// ```
/// ```compile_fail
/// use mindcore_spi::frame::FrameSession;
/// fn access(session: &dyn FrameSession) { session.freshness(); }
/// ```
#[async_trait]
pub trait FrameSession: Send + Sync {
    fn principal(&self) -> &Principal;
    /// Admit at a fresh trusted-host clock instant; caller assembly time cannot authorize.
    /// Release revalidation must repeat admission with a fresh instant.
    async fn admit(&self, mind_id: &str) -> Result<Box<dyn FrameSnapshot + '_>, SpiError>;
}

/// Shape-only validation of the Fact document carrier the provenance ADR pins at
/// `source_anchor.extensions.mindcore`; `SourceAnchorCarrier` stays the single typed parser.
/// `section_id` is a string and is empty only for a whole-document source, a distinction
/// resolution owns rather than this check.
///
/// The `quote_span` nesting accepted before that namespace existed stays shape-valid, with the
/// `section_id: null` it allowed: a persisted anchor must not become malformed on upgrade, so
/// resolution proves it or refuses it by name for want of a document.
///
/// This is the complete shape gate and the refusal authority: assembly refuses a malformed anchor
/// by name before it asks the verifier, so a source resolver must apply the same gate before any
/// source read — a loosely parsed carrier must never reach storage and replace that refusal with a
/// storage error.
pub fn valid_fact_anchor(anchor: Option<&Value>) -> bool {
    let Some(anchor) = anchor else {
        return false;
    };
    let Some(namespace) = anchor.pointer("/extensions/mindcore") else {
        return false;
    };
    let (span, legacy) = match namespace.get("document_ref") {
        Some(_) => (namespace, false),
        None => match namespace.get("quote_span") {
            Some(span) => (span, true),
            None => return false,
        },
    };
    let names_document = namespace.get("document_ref").is_some_and(|document| {
        ["collection", "entry_id"].into_iter().all(|member| {
            document
                .get(member)
                .and_then(Value::as_str)
                .is_some_and(|name| !name.is_empty())
        })
    });
    let start = span.get("byte_start").and_then(Value::as_u64);
    let end = span.get("byte_end").and_then(Value::as_u64);
    anchor
        .get("schema_version")
        .and_then(Value::as_u64)
        .is_some_and(|version| version > 0)
        && anchor
            .get("source_id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
        && (legacy || names_document)
        && span
            .get("version")
            .and_then(Value::as_u64)
            .is_some_and(|version| version > 0)
        && span
            .get("section_id")
            .is_some_and(|section| section.is_string() || (legacy && section.is_null()))
        && start.zip(end).is_some_and(|(start, end)| start < end)
        && span
            .get("span_digest")
            .and_then(Value::as_str)
            .is_some_and(|digest| {
                digest.len() == 32
                    && digest
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
}

/// The typed provenance kind one Memory provenance anchor declares under `extensions.mindcore`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryProvenanceKind {
    DocumentSpan,
    ConversationRef,
    ManualNote,
}

/// Whether a `document_span` `quote_span` declares a byte range: `{start, end}` or
/// `{byte_start, byte_end}` with unsigned integer coordinates and `start <= end`. Mirrors
/// `capture_anchor` so a persisted anchor is classified as strictly as a capture is admitted.
fn quote_span_coordinates(quote_span: &Value) -> bool {
    let Some(object) = quote_span.as_object() else {
        return false;
    };
    let (start, end) = if object.contains_key("byte_start") || object.contains_key("byte_end") {
        (
            object.get("byte_start").and_then(Value::as_u64),
            object.get("byte_end").and_then(Value::as_u64),
        )
    } else {
        (
            object.get("start").and_then(Value::as_u64),
            object.get("end").and_then(Value::as_u64),
        )
    };
    start.zip(end).is_some_and(|(start, end)| start <= end)
}

/// Classify one persisted Memory anchor's `mindcore` namespace by its typed `provenance_kind`.
///
/// A namespace with no `provenance_kind` classifies as `document_span` only when it carries a
/// valid coordinate `quote_span`, so captures written before the typed kinds stay shape-valid. A
/// typed `document_span` requires the same valid coordinates. A typed `conversation_ref` requires
/// non-empty `conversation_id`, `turn_id` and `message_id`; a typed `manual_note` requires
/// non-empty `author_id` and `note`. Both non-document kinds refuse file byte-span members
/// (including `source_id`) and a wire `span` (`has_span`), and an unknown or malformed kind
/// classifies as `None` so verification stays fail-closed.
pub fn memory_provenance_kind(
    namespace: &serde_json::Map<String, Value>,
    has_span: bool,
) -> Option<MemoryProvenanceKind> {
    let non_empty = |field: &str| {
        namespace
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    };
    let valid_quote_span = namespace
        .get("quote_span")
        .is_some_and(quote_span_coordinates);
    let kind = match namespace.get("provenance_kind") {
        None => {
            return valid_quote_span.then_some(MemoryProvenanceKind::DocumentSpan);
        }
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => return None,
    };
    let no_file_span = !has_span
        && [
            "source_id",
            "quote_span",
            "byte_start",
            "byte_end",
            "start",
            "end",
        ]
        .iter()
        .all(|field| !namespace.contains_key(*field));
    match kind {
        "document_span" => valid_quote_span.then_some(MemoryProvenanceKind::DocumentSpan),
        "conversation_ref"
            if no_file_span
                && ["conversation_id", "turn_id", "message_id"]
                    .iter()
                    .all(|field| non_empty(field)) =>
        {
            Some(MemoryProvenanceKind::ConversationRef)
        }
        "manual_note"
            if no_file_span && ["author_id", "note"].iter().all(|field| non_empty(field)) =>
        {
            Some(MemoryProvenanceKind::ManualNote)
        }
        _ => None,
    }
}

/// `memory_provenance_kind` over a serialized provenance anchor value.
pub fn memory_anchor_provenance_kind(anchor: &Value) -> Option<MemoryProvenanceKind> {
    let namespace = anchor.pointer("/extensions/mindcore")?.as_object()?;
    memory_provenance_kind(namespace, anchor.get("span").is_some())
}

fn vector_snapshot(records: &[crate::PageVector]) -> Vec<(String, Option<String>)> {
    let mut vectors: Vec<_> = records
        .iter()
        .map(|row| {
            (
                crate::workflows::record_id(&row.record).to_owned(),
                row.vector.as_ref().map(|vector| {
                    let mut hasher = blake3::Hasher::new();
                    for value in vector {
                        hasher.update(&value.to_bits().to_le_bytes());
                    }
                    hasher.finalize().to_hex().to_string()
                }),
            )
        })
        .collect();
    vectors.sort_by(|left, right| left.0.cmp(&right.0));
    vectors
}

/// The release proof one packed Memory item carries: the exact tuple its `FrameItem::Memory`
/// anchor and body carry, so release revalidation proves what was published rather than a freshly
/// recalled record that merely shares the id.
#[derive(Clone, PartialEq, Eq)]
enum EmittedMemoryProofKind {
    /// A `document_span` proof re-asks the host verifier about `(source_id, quote_span, body,
    /// revision)`.
    Document {
        source_id: String,
        quote_span: Value,
    },
    /// A `conversation_ref`/`manual_note` attribution anchor names no file bytes; release checks
    /// the recalled record still carries the same body, revision and anchor.
    Attribution { record_id: String, anchor: Value },
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct EmittedMemoryProof {
    kind: EmittedMemoryProofKind,
    body: String,
    revision: u64,
}

/// Whether a Memory anchor classifies as a typed non-file attribution anchor
/// (`conversation_ref`/`manual_note`) through the shared provenance classifier. Every other
/// anchor — including an unrecognized `provenance_kind` — is a document proof when it carries an
/// object `quote_span`, so anchor selection and proof extraction never disagree.
fn attribution_provenance_kind(
    namespace: Option<&serde_json::Map<String, Value>>,
    has_span: bool,
) -> Option<MemoryProvenanceKind> {
    namespace
        .and_then(|namespace| memory_provenance_kind(namespace, has_span))
        .filter(|kind| {
            matches!(
                kind,
                MemoryProvenanceKind::ConversationRef | MemoryProvenanceKind::ManualNote
            )
        })
}

/// The release proof one packed Memory item carries, or `None` when the item carries no usable
/// anchor (`verified_memory_anchor` only selected anchors that classified, so such an item was
/// never packed). Read from the item itself, never from a later recall.
fn emitted_memory_proof(item: &FrameItem) -> Option<EmittedMemoryProof> {
    let FrameItem::Memory {
        record_id,
        body,
        version,
        anchor,
    } = item
    else {
        return None;
    };
    let source_id = anchor.get("source_id")?.as_str()?;
    if source_id.is_empty() {
        return None;
    }
    let namespace = anchor.get("extensions")?.get("mindcore")?.as_object()?;
    let kind =
        if attribution_provenance_kind(Some(namespace), anchor.get("span").is_some()).is_some() {
            EmittedMemoryProofKind::Attribution {
                record_id: record_id.clone(),
                anchor: anchor.clone(),
            }
        } else {
            let quote_span = namespace
                .get("quote_span")
                .filter(|span| span.is_object())?
                .clone();
            EmittedMemoryProofKind::Document {
                source_id: source_id.to_owned(),
                quote_span,
            }
        };
    Some(EmittedMemoryProof {
        kind,
        body: body.get("text")?.as_str()?.to_owned(),
        revision: *version,
    })
}

async fn revalidate(
    session: &dyn FrameSession,
    request: &FrameRequest<'_>,
    content: &FrameContent,
    rules: &RuleSet,
    watermark: &Watermark,
    emitted_memory: Option<&[EmittedMemoryProof]>,
    host_selections: &[crate::routing::HostSelection],
) -> Result<(), SpiError> {
    let current = session.admit(request.mind_id).await?;
    if current.content() != content {
        return Err(moved_frame());
    }
    let reread = current.read_rules().await?;
    if reread != *rules {
        return Err(moved_frame());
    }
    // The RuleSet comparison reads each stored anchor, never the answer a source gave for it, and
    // `read_rules` only resolves this admission's Fact anchors. Ask this admission's verifier about
    // the rules it just resolved, exactly as assembly asks the admission it packs: a Fact whose
    // proof is gone at release refuses as a moved frame instead of releasing an unproven hard rule.
    // A source fault stays what it always was: the verifier's `Err` propagates as the fixed
    // storage error.
    if !reread.facts.is_empty() {
        let verifier = current.fact_anchor_verifier().ok_or_else(moved_frame)?;
        for fact in &reread.facts {
            if !verifier.verify(fact)? {
                return Err(moved_frame());
            }
        }
    }
    let records = current
        .recall(&request.memory, request.retrieval.query.as_ref())
        .await?;
    // The comparison below reads metadata only, so a record that keeps its id and revision while
    // its body or provenance changes looks identical to it. Ask this admission's verifier about
    // each Memory proof the frame actually emits — the exact `(source_id, quote_span, body,
    // revision)` tuple, not a freshly recalled record that merely shares the id: `true` proves it,
    // a `false` answer or a key this admission never resolved leaves the emitted proof unproven, so
    // the frame moved and nothing is released. A source fault stays what it always was: the
    // verifier's `Err` propagates as the fixed storage error. An item omitted by a modifier or the
    // budget is not emitted, so it is not asked. A halted frame carries no soft Memory, so its
    // release asks nothing (F-301).
    if let Some(emitted) = emitted_memory.filter(|emitted| !emitted.is_empty()) {
        for proof in emitted {
            match &proof.kind {
                EmittedMemoryProofKind::Document {
                    source_id,
                    quote_span,
                } => {
                    let verifier = current.memory_anchor_verifier().ok_or_else(moved_frame)?;
                    if !verifier.verify(source_id, quote_span, &proof.body, proof.revision)? {
                        return Err(moved_frame());
                    }
                }
                EmittedMemoryProofKind::Attribution { record_id, anchor } => {
                    let still_emitted = records.iter().any(|row| match &row.record {
                        spoke_schemas::RetainedRecord::LiveRecord(record) => {
                            record.record_id.as_str() == record_id.as_str()
                                && record.revision.get() == proof.revision
                                && record.content.text.as_str() == proof.body.as_str()
                                && record.provenance.anchors.iter().any(|candidate| {
                                    serde_json::to_value(candidate).ok().as_ref() == Some(anchor)
                                })
                        }
                        spoke_schemas::RetainedRecord::TombstonedRecord(_) => false,
                    });
                    if !still_emitted {
                        return Err(moved_frame());
                    }
                }
            }
        }
    }
    let mut snapshot: Vec<_> = records
        .iter()
        .map(|row| {
            (
                crate::workflows::record_id(&row.record).to_owned(),
                crate::workflows::record_revision(&row.record),
            )
        })
        .collect();
    snapshot.sort();
    if snapshot != watermark.memory_snapshot
        || vector_snapshot(&records) != watermark.memory_vectors
    {
        return Err(moved_frame());
    }
    if current.document_heads().await? != watermark.document_heads {
        return Err(moved_frame());
    }
    current.revalidate_release().await?;
    if !host_selections.is_empty() {
        current.revalidate_host_selections(host_selections).await?;
    }
    Ok(())
}

/// The one Memory anchor decision for a record: ask the verifier about **every** candidate anchor,
/// so a recorded source fault (`Err`) is surfaced even when an earlier anchor verifies. Stopping at
/// the first verified anchor would hide a later fault and release the record on a partial proof.
///
/// Returns the first anchor index that carries a proof, or `None` when none does.
fn verified_memory_anchor(
    verifier: Option<&dyn MemoryAnchorVerifier>,
    record: &spoke_schemas::data::retained_record::LiveRecord,
) -> Result<Option<usize>, SpiError> {
    let mut proven = None;
    for (index, anchor) in record.provenance.anchors.iter().enumerate() {
        if anchor.source_id.is_empty() {
            continue;
        }
        let namespace = anchor
            .extensions
            .0
            .iter()
            .find(|(namespace, _)| namespace.as_str() == "mindcore")
            .map(|(_, member)| member);
        if attribution_provenance_kind(namespace, anchor.span.is_some()).is_some() {
            // Typed attribution anchors name no file bytes: there is no document span to
            // verify, so they never reach the host's file anchor verifier.
            proven.get_or_insert(index);
            continue;
        }
        let span = namespace
            .and_then(|member| member.get("quote_span"))
            .filter(|span| span.is_object());
        let (Some(span), Some(verifier)) = (span, verifier) else {
            continue;
        };
        if !verifier.verify(
            &anchor.source_id,
            span,
            record.content.text.as_str(),
            record.revision.get(),
        )? {
            continue;
        }
        proven.get_or_insert(index);
    }
    Ok(proven)
}

fn moved_frame() -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::RevisionConflict,
        message: "frame snapshot moved; retry assembly".into(),
        details: None,
    })
}

/// The bodyless refusal a snapshot that cannot prove its release gives: the same words and code
/// a revoked knowledge scope answers with, naming no caller, capability or space.
fn release_refused() -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "knowledge scope not authorized".into(),
        details: None,
    })
}

/// Order `fact_knowledge` candidates for the query before the shared budget loop.
///
/// Empty query text keeps deterministic entry-id order. Otherwise lexical BM25 over the shared
/// CJK+ASCII tokenizer ranks when there is no vector channel, and reciprocal-rank fusion over the
/// lexical and vector ranks runs when at least one candidate carries a query-identity vector.
/// The bool reports whether the vector channel actually ranked candidates.
pub(crate) fn rank_fact_knowledge(
    mut candidates: Vec<FactKnowledgeCandidate>,
    query_text: &str,
    query: Option<&VectorQuery>,
) -> (Vec<FrameItem>, bool) {
    if candidates.is_empty() {
        return (Vec::new(), false);
    }
    let entry_key = |item: &FrameItem| -> String {
        match item {
            FrameItem::Knowledge { entry_id, .. } => entry_id.clone(),
            FrameItem::Memory { record_id, .. } => record_id.clone(),
        }
    };
    if query_text.trim().is_empty() {
        candidates.sort_by_key(|candidate| entry_key(&candidate.item));
        return (
            candidates
                .into_iter()
                .map(|candidate| candidate.item)
                .collect(),
            false,
        );
    }
    let terms = lexical_query_terms(query_text);
    let lexical = lexical_scores(&candidates, &terms);
    let vector_scores: Vec<Option<f64>> = match query {
        Some(query)
            if !query.vector.is_empty()
                && query.vector.iter().all(|value| value.is_finite())
                && query.vector.iter().any(|value| *value != 0.0) =>
        {
            candidates
                .iter()
                .map(|candidate| {
                    candidate
                        .vector
                        .as_deref()
                        .filter(|vector| vector.len() == query.vector.len())
                        .map(|vector| cosine(&query.vector, vector))
                })
                .collect()
        }
        _ => vec![None; candidates.len()],
    };
    let mut lexical_rank: Vec<usize> = (0..candidates.len())
        .filter(|&index| lexical[index] > 0.0)
        .collect();
    lexical_rank.sort_by(|&left, &right| {
        lexical[right].total_cmp(&lexical[left]).then_with(|| {
            entry_key(&candidates[left].item).cmp(&entry_key(&candidates[right].item))
        })
    });
    let mut vector_rank: Vec<usize> = (0..candidates.len())
        .filter(|&index| vector_scores[index].is_some())
        .collect();
    vector_rank.sort_by(|&left, &right| {
        vector_scores[right]
            .unwrap_or_default()
            .total_cmp(&vector_scores[left].unwrap_or_default())
            .then_with(|| {
                entry_key(&candidates[left].item).cmp(&entry_key(&candidates[right].item))
            })
    });
    let vector_served = !vector_rank.is_empty();
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    if !vector_served {
        order.sort_by(|&left, &right| {
            lexical[right].total_cmp(&lexical[left]).then_with(|| {
                entry_key(&candidates[left].item).cmp(&entry_key(&candidates[right].item))
            })
        });
    } else {
        let mut fused = vec![0.0f64; candidates.len()];
        for (position, &index) in lexical_rank.iter().enumerate() {
            fused[index] += 1.0 / (RRF_K + (position + 1) as f64);
        }
        for (position, &index) in vector_rank.iter().enumerate() {
            fused[index] += 1.0 / (RRF_K + (position + 1) as f64);
        }
        order.sort_by(|&left, &right| {
            fused[right].total_cmp(&fused[left]).then_with(|| {
                entry_key(&candidates[left].item).cmp(&entry_key(&candidates[right].item))
            })
        });
    }
    let mut slots: Vec<Option<FactKnowledgeCandidate>> = candidates.into_iter().map(Some).collect();
    let items = order
        .into_iter()
        .map(|index| {
            slots[index]
                .take()
                .expect("a permutation of the candidates")
                .item
        })
        .collect();
    (items, vector_served)
}

fn lexical_query_terms(query: &str) -> Vec<String> {
    let mut terms = mindcore_base::tokenize::query_terms(query);
    terms.truncate(mindcore_base::tokenize::MAX_QUERY_TERMS);
    terms
}

fn lexical_scores(candidates: &[FactKnowledgeCandidate], terms: &[String]) -> Vec<f64> {
    let documents: Vec<Vec<String>> = candidates
        .iter()
        .map(|candidate| mindcore_base::tokenize::tokenize(&candidate.text))
        .collect();
    let count = documents.len() as f64;
    let average = documents.iter().map(|doc| doc.len() as f64).sum::<f64>() / count;
    let mut scores = vec![0.0f64; documents.len()];
    if count == 0.0 || average == 0.0 {
        return scores;
    }
    for term in terms {
        let matching = documents.iter().filter(|doc| doc.contains(term)).count() as f64;
        let idf = (1.0 + (count - matching + 0.5) / (matching + 0.5)).ln();
        for (index, document) in documents.iter().enumerate() {
            let frequency = document.iter().filter(|token| *token == term).count() as f64;
            if frequency == 0.0 {
                continue;
            }
            let length = document.len() as f64;
            let denominator = frequency + BM25_K1 * (1.0 - BM25_B + BM25_B * length / average);
            scores[index] += idf * frequency * (BM25_K1 + 1.0) / denominator;
        }
    }
    scores
}

fn cosine(left: &[f32], right: &[f32]) -> f64 {
    let mut dot = 0.0f64;
    let mut left_norm = 0.0f64;
    let mut right_norm = 0.0f64;
    for (left, right) in left.iter().zip(right) {
        let left = f64::from(*left);
        let right = f64::from(*right);
        dot += left * right;
        left_norm += left * left;
        right_norm += right * right;
    }
    (dot / (left_norm.sqrt() * right_norm.sqrt())).clamp(-1.0, 1.0)
}

/// The section identity the flags name: `[collection, entry_id, section_id]`.
fn section_identity(conflict: &RuleConflict) -> String {
    serde_json::json!([conflict.collection, conflict.entry_id, conflict.section_id]).to_string()
}

/// How a budget-omitted evidence item is named in `completeness_flags.truncated`.
fn truncated_item_name(item: &FrameItem) -> String {
    match item {
        FrameItem::Knowledge {
            collection,
            entry_id,
            section_id,
            ..
        } => serde_json::json!([collection, entry_id, section_id]).to_string(),
        FrameItem::Memory { record_id, .. } => record_id.clone(),
    }
}

/// A truncated procedure: named with its pinned handle and the document position its continuation
/// resumes from, so an omitted procedure stays hydratable (SPS).
fn procedure_continuation(procedure: &FrameProcedure) -> String {
    serde_json::json!({
        "procedure": [procedure.collection, procedure.entry_id, procedure.section_id],
        "continue_at": procedure.position,
        "handle": procedure.handle,
    })
    .to_string()
}

/// What a release re-verification needs after assembly returned: the admitted
/// content, the rules the frame loaded and the watermark it recorded.
///
/// A caller that delays the release behind a provider call runs
/// [`FrameRelease::revalidate`] again immediately before releasing, so a grant
/// revoked, expired or narrowed during that call refuses the release instead of
/// releasing the admitted content.
pub(crate) struct FrameRelease {
    content: FrameContent,
    rules: RuleSet,
    watermark: Watermark,
    /// The Memory proofs this frame actually emits, in packed order. Empty for a halted frame,
    /// which carries no soft Memory and so never asks the Memory verifier.
    emitted_memory: Vec<EmittedMemoryProof>,
}

impl FrameRelease {
    /// Re-ask live authority for this frame's admitted content, exactly as the
    /// assembly does before its own release.
    #[allow(dead_code)]
    pub(crate) async fn revalidate(
        &self,
        session: &dyn FrameSession,
        request: &FrameRequest<'_>,
    ) -> Result<(), SpiError> {
        self.revalidate_with_hosts(session, request, &[]).await
    }

    /// Re-ask live authority for this frame's admitted content and, when non-empty, every
    /// host-named record selected by the router.
    pub(crate) async fn revalidate_with_hosts(
        &self,
        session: &dyn FrameSession,
        request: &FrameRequest<'_>,
        host_selections: &[crate::routing::HostSelection],
    ) -> Result<(), SpiError> {
        revalidate(
            session,
            request,
            &self.content,
            &self.rules,
            &self.watermark,
            Some(&self.emitted_memory),
            host_selections,
        )
        .await
    }
}

/// Assemble using only capabilities obtained from the authenticated session.
pub(crate) async fn assemble_session(
    session: &dyn FrameSession,
    request: &FrameRequest<'_>,
    now: DateTime<Utc>,
    retrieval_mod: Option<&dyn RetrievalMod>,
) -> Result<MindFrame, SpiError> {
    assemble_session_releasing(session, request, now, retrieval_mod)
        .await
        .map(|(frame, _release)| frame)
}

/// Assemble and keep what a later release re-verification needs.
pub(crate) async fn assemble_session_releasing(
    session: &dyn FrameSession,
    request: &FrameRequest<'_>,
    now: DateTime<Utc>,
    retrieval_mod: Option<&dyn RetrievalMod>,
) -> Result<(MindFrame, FrameRelease), SpiError> {
    for key in request.host_ext.keys() {
        if key != "correlation_id" && key != "timestamp" {
            return Err(SpiError::InvalidInput(format!(
                "HOST_EXT_DECISION_BEARING: unsupported host_ext key: {key}"
            )));
        }
    }
    let admitted = session.admit(request.mind_id).await?;
    let document_heads = admitted.document_heads().await?;
    let content = admitted.content();
    if request.collection != content.collection {
        return Err(SpiError::InvalidInput(
            "frame collection does not match the admitted Mind".into(),
        ));
    }
    let rules = admitted.read_rules().await?;
    let original_rules = rules.clone();
    let mut conflict_ids = content.conflicts.clone();
    conflict_ids.extend(rules.conflicts.iter().map(|conflict| {
        serde_json::json!([conflict.collection, conflict.entry_id, conflict.section_id]).to_string()
    }));
    conflict_ids.sort();
    conflict_ids.dedup();
    let mut m1 = Vec::new();
    for rule in rules.rules {
        let body = String::from_utf8(rule.bytes)
            .map_err(|_| SpiError::InvalidInput("rule content is not UTF-8".into()))?;
        m1.push(FrameRule {
            collection: rule.collection,
            entry_id: rule.entry_id,
            section_id: Some(rule.section_id),
            kind: rule.kind,
            body: Value::String(body),
        });
    }
    let mut unanchored = content.unanchored.clone();
    unanchored.extend(rules.unanchored.iter().map(section_identity));
    for fact in rules.facts {
        if !valid_fact_anchor(fact.source_anchor.as_ref()) {
            return Err(SpiError::InvalidInput(format!(
                "UNANCHORED_HARD_RULE: invalid source anchor for {}",
                fact.entry_id
            )));
        }
        let verifier = admitted.fact_anchor_verifier().ok_or_else(|| {
            SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::CapabilityPortMissing,
                message: "UNANCHORED_HARD_RULE: source verifier unavailable".into(),
                details: None,
            })
        })?;
        if !verifier.verify(&fact)? {
            return Err(SpiError::InvalidInput(format!(
                "UNANCHORED_HARD_RULE: source verification failed for {}",
                fact.entry_id
            )));
        }
        m1.push(FrameRule {
            collection: fact.collection,
            entry_id: fact.entry_id,
            section_id: None,
            kind: "rule".into(),
            body: fact.payload,
        });
    }
    let mut procedures = Vec::new();
    for procedure in rules.procedures {
        let body = String::from_utf8(procedure.bytes)
            .map_err(|_| SpiError::InvalidInput("procedure content is not UTF-8".into()))?;
        procedures.push(FrameProcedure {
            collection: procedure.collection.clone(),
            entry_id: procedure.entry_id.clone(),
            section_id: procedure.section_id.clone(),
            kind: procedure.kind,
            position: procedure.byte_start,
            byte_size: procedure.byte_end.saturating_sub(procedure.byte_start),
            oversized: false,
            body: Some(Value::String(body)),
            handle: ProcedureHandle {
                collection: procedure.collection,
                entry_id: procedure.entry_id,
                version: procedure.version,
                section_id: procedure.section_id,
                byte_start: procedure.byte_start,
                byte_end: procedure.byte_end,
                span_digest: procedure.span_digest,
            },
        });
    }
    let input = &request.retrieval;
    let records = admitted
        .recall(&request.memory, input.query.as_ref())
        .await?;
    let mut snapshot: Vec<_> = records
        .iter()
        .map(|row| {
            (
                crate::workflows::record_id(&row.record).to_owned(),
                crate::workflows::record_revision(&row.record),
            )
        })
        .collect();
    snapshot.sort();
    let watermark = Watermark {
        memory_snapshot: snapshot,
        memory_vectors: vector_snapshot(&records),
        grant_snapshot: content.grant_snapshot.clone(),
        knowledge_rev: content.knowledge_rev,
        projection: content.projection.clone(),
        document_heads,
        now,
    };
    if request
        .watermark
        .as_ref()
        .is_some_and(|expected| expected != &watermark)
    {
        return Err(moved_frame());
    }
    for row in &records {
        if let spoke_schemas::RetainedRecord::LiveRecord(record) = &row.record {
            if record.provenance.anchors.is_empty() {
                unanchored.push(record.record_id.as_str().to_owned());
            }
        }
    }
    unanchored.sort();
    unanchored.dedup();
    let hard_budget = request.budget.saturating_sub(request.min_reserve);
    let mut hard_tokens = 0usize;
    let mut overflowed_rule_ids = Vec::new();
    for rule in &m1 {
        let serialized = serde_json::to_string(rule)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        hard_tokens = hard_tokens.saturating_add((request.tokenizer)(&serialized));
        if hard_tokens > hard_budget {
            overflowed_rule_ids.push(
                serde_json::json!([rule.collection, rule.entry_id, rule.section_id]).to_string(),
            );
        }
    }
    let mut meter = TokenMeter {
        total: request.budget,
        min_reserve: request.min_reserve,
        m0: (request.tokenizer)(request.mind_id),
        m1_hard: hard_tokens,
        ..TokenMeter::default()
    };
    let overflow = hard_tokens > hard_budget;
    if overflow {
        // A halted frame carries no soft Memory, so its release never asks the Memory verifier: a
        // soft-only source fault must not replace the hard-rule overflow result (F-301).
        revalidate(
            session,
            request,
            content,
            &original_rules,
            &watermark,
            None,
            &[],
        )
        .await?;
        let frame = MindFrame {
            m0: request.mind_id.to_owned(),
            m1,
            m1_proc: Vec::new(),
            m2: Vec::new(),
            m_delta: String::new(),
            mod_hints: Vec::new(),
            completeness_flags: CompletenessFlags {
                rule_overflow: true,
                overflow_halt: true,
                overflowed_rule_ids,
                overflow_needed_tokens: hard_tokens,
                overflow_budget: hard_budget,
                conflict_pending: !conflict_ids.is_empty(),
                conflict_ids,
                suppressed: content.suppressed.clone(),
                suppressed_reasons: content.suppressed_reasons.clone(),
                unanchored,
                token_meter: meter,
                truncated: vec![
                    "unavailable:anchor-validation".into(),
                    "unavailable:revision-tail".into(),
                    "unavailable:source-bytes".into(),
                    "unavailable:memory-anchor-enumeration".into(),
                ],
                retrieval_readiness: None,
            },
            watermark: watermark.clone(),
            host_ext_keys: request.host_ext.keys().cloned().collect(),
            cognition: None,
            fact_knowledge: Vec::new(),
        };
        return Ok((
            frame,
            FrameRelease {
                content: content.clone(),
                rules: original_rules,
                watermark,
                emitted_memory: Vec::new(),
            },
        ));
    }
    meter.m_delta = (request.tokenizer)(request.scene_ctx);
    if meter
        .m0
        .saturating_add(meter.m1_hard)
        .saturating_add(meter.m_delta)
        > request.budget
    {
        return Err(SpiError::InvalidInput(
            "FRAME_MANDATORY_BUDGET_EXCEEDED: mandatory slots exceed the budget".into(),
        ));
    }
    // SPS: the procedure part follows the hard part and precedes M2, inside `B_PROC` and whatever
    // the mandatory slots left. It never halts: what does not fit is named, never refused. The sole
    // exception is a bounded oversized descriptor that cannot fit `B_PROC` (PROCEDURE_BUDGET_TOO_SMALL).
    let allowance = B_PROC.min(
        hard_budget
            .saturating_sub(hard_tokens)
            .saturating_sub(meter.m0)
            .saturating_sub(meter.m_delta),
    );
    let mut m1_proc = Vec::new();
    let mut truncated = vec![
        "unavailable:anchor-validation".into(),
        "unavailable:revision-tail".into(),
        "unavailable:source-bytes".into(),
    ];
    let mut remaining_proc = allowance;
    let mut packed_proc = false;
    let mut stopped = false;
    for procedure in procedures {
        if stopped {
            truncated.push(procedure_continuation(&procedure));
            continue;
        }
        let size = (request.tokenizer)(
            &serde_json::to_string(&procedure)
                .map_err(|error| SpiError::InvalidInput(error.to_string()))?,
        );
        if !packed_proc && size > B_PROC {
            let descriptor = FrameProcedure {
                body: None,
                oversized: true,
                ..procedure
            };
            let descriptor_json = serde_json::to_string(&descriptor)
                .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
            let descriptor_size = (request.tokenizer)(&descriptor_json);
            if descriptor_size > B_PROC {
                return Err(SpiError::InvalidInput(
                    "PROCEDURE_BUDGET_TOO_SMALL: the oversized descriptor cannot fit B_proc".into(),
                ));
            }
            truncated.push(descriptor_json);
            packed_proc = true;
            continue;
        }
        if size <= remaining_proc {
            remaining_proc -= size;
            m1_proc.push(procedure);
            packed_proc = true;
        } else {
            truncated.push(procedure_continuation(&procedure));
            stopped = true;
        }
    }
    meter.m1_proc = allowance - remaining_proc;
    let verifier = admitted.memory_anchor_verifier();
    let mut verified_memory = Vec::new();
    for row in records {
        if let spoke_schemas::RetainedRecord::LiveRecord(record) = row.record {
            let verified = verified_memory_anchor(verifier, &record)?;
            if let Some(index) = verified {
                verified_memory.push((record, row.vector, index));
            } else {
                unanchored.push(record.record_id.as_str().to_owned());
            }
        }
    }
    unanchored.sort();
    unanchored.dedup();
    let response = admitted.search(input).await?;
    let mut retrieval_readiness = response.readiness;
    let knowledge = response.candidates;
    let cognition = admitted.cognition().await?;
    let mut fact_candidates = admitted.fact_knowledge_candidates(input).await?;
    if fact_candidates.is_empty() {
        fact_candidates = admitted
            .fact_knowledge()
            .await?
            .into_iter()
            .map(|item| FactKnowledgeCandidate {
                item,
                text: String::new(),
                vector: None,
            })
            .collect();
    }
    let (fact_candidates, fact_vector_served) =
        rank_fact_knowledge(fact_candidates, &input.text, input.query.as_ref());
    if fact_vector_served {
        retrieval_readiness.vector = ChannelReadiness::Served;
    }
    verified_memory
        .sort_by(|left, right| left.0.record_id.as_str().cmp(right.0.record_id.as_str()));
    let (live, vectors): (Vec<_>, Vec<_>) = verified_memory
        .into_iter()
        .map(|(record, vector, index)| ((record, index), vector))
        .unzip();
    let texts: Vec<_> = live
        .iter()
        .map(|(record, _)| record.content.text.as_str())
        .collect();
    let query_vector = input
        .query
        .as_ref()
        .map_or(&[][..], |query| query.vector.as_slice());
    let order = crate::workflows::score(&texts, &input.text, query_vector, &vectors);
    let mut memory = Vec::with_capacity(live.len());
    for index in order {
        let (record, anchor_index) = &live[index];
        let body = serde_json::to_value(&record.content)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        let anchor = serde_json::to_value(&record.provenance.anchors[*anchor_index])
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        memory.push(FrameItem::Memory {
            record_id: record.record_id.as_str().to_owned(),
            body,
            version: record.revision.get(),
            anchor,
        });
    }
    let mut knowledge = knowledge.into_iter().map(|item| FrameItem::Knowledge {
        collection: item.collection,
        entry_id: item.entry_id,
        section_id: item.section_id,
        source_id: item.source_id,
        quote_span: item.quote_span,
        version: item.version,
    });
    let mut memory = memory.into_iter();
    let mut m2 = Vec::new();
    loop {
        let k = knowledge.next();
        let m = memory.next();
        if k.is_none() && m.is_none() {
            break;
        }
        m2.extend(k);
        m2.extend(m);
    }
    let mut mod_hints = Vec::new();
    if let Some(modifier) = retrieval_mod {
        let modified = modifier.modify(
            &RetrievalModContext {
                counterparty_id: request.counterparty_id,
                scene_ctx: request.scene_ctx,
            },
            &m2,
        );
        let mut remaining = m2.iter().collect::<Vec<_>>();
        for item in &modified {
            let Some(index) = remaining.iter().position(|candidate| *candidate == item) else {
                return Err(SpiError::InvalidInput(
                    "RETRIEVAL_MOD_OUTSIDE_CANDIDATES: modifier must return a sub-list".into(),
                ));
            };
            remaining.swap_remove(index);
        }
        m2 = modified;
        mod_hints.push(modifier.id().to_owned());
    }
    meter.m2_remain = request
        .budget
        .saturating_sub(request.min_reserve)
        .saturating_sub(hard_tokens)
        .saturating_sub(meter.m1_proc)
        .saturating_sub(meter.m0)
        .saturating_sub(meter.m_delta);
    let mut remaining = meter.m2_remain;
    let mut packed = Vec::new();
    for item in m2 {
        let serialized = serde_json::to_string(&item)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        let size = (request.tokenizer)(&serialized);
        if size > remaining {
            truncated.push(truncated_item_name(&item));
        } else {
            remaining -= size;
            meter.m2 += size;
            packed.push(item);
        }
    }
    // The new soft layers share the request's remaining allowance after M2: an item that does not
    // fit is named in `truncated` rather than cut, and nothing emitted exceeds the budget.
    let mut cognition = cognition;
    if let Some(value) = cognition.take() {
        let serialized = serde_json::to_string(&value)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        let size = (request.tokenizer)(&serialized);
        if size <= remaining {
            remaining -= size;
            cognition = Some(value);
        } else {
            truncated.push("cognition".into());
        }
    }
    let mut fact_knowledge = Vec::new();
    for item in fact_candidates {
        let serialized = serde_json::to_string(&item)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        let size = (request.tokenizer)(&serialized);
        if size > remaining {
            truncated.push(truncated_item_name(&item));
        } else {
            remaining -= size;
            fact_knowledge.push(item);
        }
    }
    // The proofs this release must still be able to prove: read from the items actually packed,
    // after retrieval modifiers and the M2 budget, so an item a modifier dropped or the budget
    // truncated is never asked — it is not emitted.
    let emitted_memory: Vec<EmittedMemoryProof> =
        packed.iter().filter_map(emitted_memory_proof).collect();
    revalidate(
        session,
        request,
        content,
        &original_rules,
        &watermark,
        Some(&emitted_memory),
        &[],
    )
    .await?;
    let frame = MindFrame {
        m0: request.mind_id.to_owned(),
        m1,
        m1_proc,
        m2: packed,
        m_delta: request.scene_ctx.to_owned(),
        mod_hints,
        completeness_flags: CompletenessFlags {
            conflict_pending: !conflict_ids.is_empty(),
            conflict_ids,
            suppressed: content.suppressed.clone(),
            suppressed_reasons: content.suppressed_reasons.clone(),
            unanchored,
            truncated,
            token_meter: meter,
            retrieval_readiness: Some(retrieval_readiness),
            ..CompletenessFlags::default()
        },
        watermark: watermark.clone(),
        host_ext_keys: request.host_ext.keys().cloned().collect(),
        cognition,
        fact_knowledge,
    };
    Ok((
        frame,
        FrameRelease {
            content: content.clone(),
            rules: original_rules,
            watermark,
            emitted_memory,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame_binding::FrameItem;
    use crate::retrieval::VisibleSet;
    use crate::{ChannelReadiness, RetrievalCandidate, RetrievalReadiness, RetrievalResponse};
    use serde_json::json;
    use std::sync::Mutex;

    fn content() -> FrameContent {
        FrameContent {
            collection: "collection".into(),
            grant_snapshot: "grant".into(),
            knowledge_rev: 1,
            projection: Vec::new(),
            suppressed: Vec::new(),
            suppressed_reasons: BTreeMap::new(),
            conflicts: Vec::new(),
            unanchored: Vec::new(),
            read_set: Vec::new(),
        }
    }

    fn rule(section_id: &str, body: &str) -> RuleSection {
        RuleSection {
            collection: "collection".into(),
            entry_id: "spec.doc".into(),
            section_id: section_id.into(),
            kind: "rule".into(),
            version: 1,
            bytes: body.as_bytes().to_vec(),
        }
    }

    fn procedure(section_id: &str, position: usize, body: &str) -> ProcedureSection {
        ProcedureSection {
            collection: "collection".into(),
            entry_id: "spec.doc".into(),
            section_id: section_id.into(),
            kind: "procedure".into(),
            version: 1,
            byte_start: position,
            byte_end: position + body.len(),
            span_digest: "0".repeat(32),
            bytes: body.as_bytes().to_vec(),
        }
    }

    fn ruleset(rules: Vec<RuleSection>, procedures: Vec<ProcedureSection>) -> RuleSet {
        RuleSet {
            rules,
            procedures,
            facts: Vec::new(),
            conflicts: Vec::new(),
            unanchored: Vec::new(),
        }
    }

    /// A trusted host verifier whose answer is the test's control over verification.
    #[derive(Clone, Copy)]
    struct SourceVerifier(bool);

    impl FactAnchorVerifier for SourceVerifier {
        fn verify(&self, _: &RuleFact) -> Result<bool, SpiError> {
            Ok(self.0)
        }
    }

    struct Snapshot {
        content: FrameContent,
        rules: RuleSet,
        fact_verifier: Option<SourceVerifier>,
        memory_verifier: Option<MemoryVerifier>,
        records: Vec<crate::PageVector>,
        cognition: Option<Value>,
        fact_knowledge: Vec<FrameItem>,
        fact_candidates: Vec<FactKnowledgeCandidate>,
        search_vector_ready: bool,
    }

    impl Clone for Snapshot {
        fn clone(&self) -> Self {
            Self {
                content: FrameContent {
                    collection: self.content.collection.clone(),
                    grant_snapshot: self.content.grant_snapshot.clone(),
                    knowledge_rev: self.content.knowledge_rev,
                    projection: self.content.projection.clone(),
                    suppressed: self.content.suppressed.clone(),
                    suppressed_reasons: self.content.suppressed_reasons.clone(),
                    conflicts: self.content.conflicts.clone(),
                    unanchored: self.content.unanchored.clone(),
                    read_set: self.content.read_set.clone(),
                },
                rules: self.rules.clone(),
                fact_verifier: self.fact_verifier,
                memory_verifier: self.memory_verifier,
                records: self.records.clone(),
                cognition: self.cognition.clone(),
                fact_knowledge: self.fact_knowledge.clone(),
                fact_candidates: self.fact_candidates.clone(),
                search_vector_ready: self.search_vector_ready,
            }
        }
    }

    #[async_trait]
    impl FrameSnapshot for Snapshot {
        fn content(&self) -> &FrameContent {
            &self.content
        }

        fn fact_anchor_verifier(&self) -> Option<&dyn FactAnchorVerifier> {
            self.fact_verifier
                .as_ref()
                .map(|verifier| verifier as &dyn FactAnchorVerifier)
        }

        fn memory_anchor_verifier(&self) -> Option<&dyn MemoryAnchorVerifier> {
            self.memory_verifier
                .as_ref()
                .map(|verifier| verifier as &dyn MemoryAnchorVerifier)
        }

        async fn read_rules(&self) -> Result<RuleSet, SpiError> {
            Ok(self.rules.clone())
        }

        async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
            Ok(Vec::new())
        }

        async fn search(
            &self,
            input: &RetrievalInput,
        ) -> Result<crate::RetrievalResponse, SpiError> {
            let vector = if input.query.is_some() && self.search_vector_ready {
                ChannelReadiness::Served
            } else {
                ChannelReadiness::Unavailable
            };
            Ok(RetrievalResponse {
                candidates: vec![RetrievalCandidate {
                    collection: "collection".into(),
                    entry_id: "spec.doc".into(),
                    section_id: "note".into(),
                    score: 1.0,
                    source_id: None,
                    quote_span: None,
                    version: None,
                }],
                readiness: RetrievalReadiness {
                    lexical: ChannelReadiness::Served,
                    vector,
                    truncated: 0,
                },
            })
        }

        async fn recall(
            &self,
            _: &MemoryRecallRequest,
            _: Option<&crate::VectorQuery>,
        ) -> Result<crate::PageVectors, SpiError> {
            Ok(self.records.clone())
        }

        async fn cognition(&self) -> Result<Option<Value>, SpiError> {
            Ok(self.cognition.clone())
        }

        async fn fact_knowledge(&self) -> Result<Vec<FrameItem>, SpiError> {
            Ok(self.fact_knowledge.clone())
        }

        async fn fact_knowledge_candidates(
            &self,
            _input: &RetrievalInput,
        ) -> Result<Vec<FactKnowledgeCandidate>, SpiError> {
            Ok(self.fact_candidates.clone())
        }

        /// This fixture carries no served read, so it opts in to the release checkpoint: the
        /// default refuses, and only a snapshot that can prove its authority may accept.
        async fn revalidate_release(&self) -> Result<(), SpiError> {
            Ok(())
        }
    }

    /// A snapshot that does not override the release checkpoint: the trait's default must refuse
    /// it, so a `FrameSnapshot` implementer cannot forget the hook and release a frame.
    struct BareSnapshot<'a> {
        snapshot: &'a Snapshot,
    }

    #[async_trait]
    impl FrameSnapshot for BareSnapshot<'_> {
        fn content(&self) -> &FrameContent {
            &self.snapshot.content
        }

        async fn read_rules(&self) -> Result<RuleSet, SpiError> {
            Ok(self.snapshot.rules.clone())
        }

        async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
            Ok(Vec::new())
        }

        async fn search(
            &self,
            input: &RetrievalInput,
        ) -> Result<crate::RetrievalResponse, SpiError> {
            self.snapshot.search(input).await
        }

        async fn recall(
            &self,
            request: &MemoryRecallRequest,
            query: Option<&crate::VectorQuery>,
        ) -> Result<crate::PageVectors, SpiError> {
            self.snapshot.recall(request, query).await
        }
    }

    struct BareSession {
        principal: Principal,
        snapshot: Snapshot,
    }

    #[async_trait]
    impl FrameSession for BareSession {
        fn principal(&self) -> &Principal {
            &self.principal
        }

        async fn admit(&self, _: &str) -> Result<Box<dyn FrameSnapshot + '_>, SpiError> {
            Ok(Box::new(BareSnapshot {
                snapshot: &self.snapshot,
            }))
        }
    }

    struct Session {
        principal: Principal,
        snapshot: Snapshot,
    }

    #[async_trait]
    impl FrameSession for Session {
        fn principal(&self) -> &Principal {
            &self.principal
        }

        async fn admit(&self, _: &str) -> Result<Box<dyn FrameSnapshot + '_>, SpiError> {
            Ok(Box::new(self.snapshot.clone()))
        }
    }

    fn request<'a>(budget: usize) -> FrameRequest<'a> {
        FrameRequest {
            mind_id: "mind",
            memory: serde_json::from_value(json!({
                "space_id": "mind",
                "subject_id": "subject",
                "selection": { "mode": "shared_only" },
                "budget": { "max_items": 1 }
            }))
            .unwrap(),
            counterparty_id: "other",
            scene_ctx: "scene",
            collection: "collection",
            retrieval: RetrievalInput {
                text: "query".into(),
                query: None,
                k: 10,
                per_document_cap: 10,
                visible: VisibleSet::new(),
            },
            budget,
            min_reserve: 0,
            tokenizer: str::len,
            host_ext: Default::default(),
            watermark: None,
        }
    }

    async fn assemble_with(rules: RuleSet, budget: usize) -> MindFrame {
        try_assemble(rules, None, budget)
            .await
            .expect("the frame assembles")
    }

    fn anchored_fact(entry_id: &str, anchor: Value) -> RuleFact {
        RuleFact {
            collection: "collection".into(),
            entry_id: entry_id.into(),
            source_anchor: Some(anchor),
            payload: json!({"text": "fact"}),
        }
    }

    fn fact(entry_id: &str, section_id: &str) -> RuleFact {
        anchored_fact(
            entry_id,
            json!({
                "schema_version": 1,
                "source_id": "source",
                "extensions": {"mindcore": {
                    "document_ref": {"collection": "collection", "entry_id": "spec.doc"},
                    "version": 1,
                    "section_id": section_id,
                    "byte_start": 0,
                    "byte_end": 5,
                    "span_digest": "0".repeat(32),
                }},
            }),
        )
    }

    async fn try_assemble(
        rules: RuleSet,
        fact_verifier: Option<SourceVerifier>,
        budget: usize,
    ) -> Result<MindFrame, SpiError> {
        try_assemble_records(rules, fact_verifier, None, Vec::new(), budget).await
    }

    async fn try_assemble_verified_memory(
        rules: RuleSet,
        records: Vec<crate::PageVector>,
        budget: usize,
    ) -> Result<MindFrame, SpiError> {
        try_assemble_records(rules, None, Some(MemoryVerifier(true)), records, budget).await
    }

    async fn try_assemble_records(
        rules: RuleSet,
        fact_verifier: Option<SourceVerifier>,
        memory_verifier: Option<MemoryVerifier>,
        records: Vec<crate::PageVector>,
        budget: usize,
    ) -> Result<MindFrame, SpiError> {
        let session = Session {
            principal: serde_json::from_value(json!({
                "principal_id": "principal",
                "extensions": {}
            }))
            .unwrap(),
            snapshot: Snapshot {
                content: content(),
                rules,
                fact_verifier,
                memory_verifier,
                records,
                cognition: None,
                fact_knowledge: Vec::new(),
                fact_candidates: Vec::new(),
                search_vector_ready: true,
            },
        };
        let request = request(budget);
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0).unwrap();
        assemble_session(&session, &request, now, None).await
    }

    /// The verifier belongs to the admission: a snapshot that supplies one verifies its Fact and
    /// packs it, for a section and for a whole-document anchor alike.
    #[tokio::test]
    async fn a_snapshot_supplied_verifier_packs_a_document_anchored_fact() {
        let mut rules = ruleset(Vec::new(), Vec::new());
        rules.facts = vec![fact("spec.fact", "rule"), fact("spec.whole", "")];
        let frame = try_assemble(rules, Some(SourceVerifier(true)), 4096)
            .await
            .expect("the frame assembles");
        assert_eq!(
            frame
                .m1
                .iter()
                .map(|rule| rule.entry_id.as_str())
                .collect::<Vec<_>>(),
            ["spec.fact", "spec.whole"]
        );
        assert!(frame.m1.iter().all(|rule| rule.section_id.is_none()));
        assert_eq!(frame.m1[0].body, json!({"text": "fact"}));
    }

    /// Without an admission verifier nothing proves the Fact's bytes, so the frame refuses with
    /// the existing named failure rather than packing an unverified rule.
    #[tokio::test]
    async fn a_fact_without_an_admission_verifier_refuses() {
        let mut rules = ruleset(Vec::new(), Vec::new());
        rules.facts = vec![fact("spec.fact", "rule")];
        match try_assemble(rules, None, 4096).await {
            Err(SpiError::Settlement(refusal)) => {
                assert_eq!(refusal.code, SpokeRejectCode::CapabilityPortMissing);
                assert!(refusal.message.contains("UNANCHORED_HARD_RULE"));
                assert!(refusal.details.is_none(), "the refusal is bodyless");
            }
            other => panic!("an unverifiable Fact must refuse: {other:?}"),
        }
    }

    /// A verifier that rejects the anchor refuses the frame, naming the Fact.
    #[tokio::test]
    async fn a_verifier_that_rejects_the_anchor_refuses_the_frame() {
        let mut rules = ruleset(Vec::new(), Vec::new());
        rules.facts = vec![fact("spec.fact", "rule")];
        match try_assemble(rules, Some(SourceVerifier(false)), 4096).await {
            Err(SpiError::InvalidInput(message)) => {
                assert!(
                    message.contains("UNANCHORED_HARD_RULE") && message.contains("spec.fact"),
                    "{message}"
                );
            }
            other => panic!("a rejected anchor must refuse: {other:?}"),
        }
    }

    /// A stored `quote_span` anchor stays shape-valid — including the null section the old gate
    /// allowed — so the verifier, not the shape gate, refuses it by name when no source proves it.
    #[tokio::test]
    async fn a_legacy_quote_span_anchor_refuses_through_the_verifier() {
        for section in [json!("rule"), Value::Null] {
            let mut rules = ruleset(Vec::new(), Vec::new());
            rules.facts = vec![anchored_fact(
                "spec.legacy",
                json!({
                    "schema_version": 1,
                    "source_id": "source",
                    "extensions": {"mindcore": {"quote_span": {
                        "version": 1,
                        "section_id": section,
                        "byte_start": 0,
                        "byte_end": 5,
                        "span_digest": "0".repeat(32),
                    }}},
                }),
            )];
            match try_assemble(rules, Some(SourceVerifier(false)), 4096).await {
                Err(SpiError::InvalidInput(message)) => {
                    assert!(
                        message.contains("source verification failed")
                            && message.contains("spec.legacy")
                            && !message.contains("invalid source anchor"),
                        "{message}"
                    );
                }
                other => panic!("a legacy quote_span anchor must refuse verification: {other:?}"),
            }
        }
    }

    /// `section_id` is a string on the carrier; a null section names no section and refuses.
    #[tokio::test]
    async fn a_fact_anchor_with_a_null_section_refuses() {
        let mut rules = ruleset(Vec::new(), Vec::new());
        rules.facts = vec![anchored_fact(
            "spec.fact",
            json!({
                "schema_version": 1,
                "source_id": "source",
                "extensions": {"mindcore": {
                    "document_ref": {"collection": "collection", "entry_id": "spec.doc"},
                    "version": 1,
                    "section_id": Value::Null,
                    "byte_start": 0,
                    "byte_end": 5,
                    "span_digest": "0".repeat(32),
                }},
            }),
        )];
        match try_assemble(rules, Some(SourceVerifier(true)), 4096).await {
            Err(SpiError::InvalidInput(message)) => {
                assert!(message.contains("invalid source anchor"), "{message}");
            }
            other => panic!("a null section must refuse: {other:?}"),
        }
    }

    /// A trusted host Memory verifier whose answer is the test's control over verification.
    #[derive(Clone, Copy)]
    struct MemoryVerifier(bool);

    impl MemoryAnchorVerifier for MemoryVerifier {
        fn verify(&self, _: &str, _: &Value, _: &str, _: u64) -> Result<bool, SpiError> {
            Ok(self.0)
        }
    }

    /// A snapshot that binds no Memory verifier cannot prove an anchored record: assembly omits it
    /// from the frame and names it in `unanchored` instead of trusting the anchor. The same record
    /// packs under a verifier that accepts, so only the absent verifier excludes it.
    #[tokio::test]
    async fn a_memory_record_without_an_admission_verifier_is_named_and_not_packed() {
        let rules = ruleset(Vec::new(), Vec::new());
        let frame = try_assemble_records(rules, None, None, vec![anchored_record("rec_one")], 4096)
            .await
            .expect("an unprovable Memory anchor excludes, it does not refuse");
        assert!(
            !frame.m2.iter().any(|item| matches!(
                item,
                FrameItem::Memory { record_id, .. } if record_id == "rec_one"
            )),
            "an unverified Memory record must not enter the frame"
        );
        assert!(
            frame
                .completeness_flags
                .unanchored
                .contains(&"rec_one".to_owned()),
            "{:?}",
            frame.completeness_flags.unanchored
        );

        let rules = ruleset(Vec::new(), Vec::new());
        let frame = try_assemble_verified_memory(rules, vec![anchored_record("rec_one")], 4096)
            .await
            .expect("a verifiable Memory anchor assembles");
        assert!(
            frame.m2.iter().any(|item| matches!(
                item,
                FrameItem::Memory { record_id, .. } if record_id == "rec_one"
            )),
            "the same record packs when the admission supplies an accepting verifier"
        );
        assert!(
            !frame
                .completeness_flags
                .unanchored
                .contains(&"rec_one".to_owned()),
            "{:?}",
            frame.completeness_flags.unanchored
        );
    }

    /// One live Memory record carrying a valid document-backed anchor (the full
    /// `document_ref`/version/range/digest carrier), so only the absent verifier can exclude it.
    fn anchored_record(record_id: &str) -> crate::PageVector {
        crate::PageVector {
            record: serde_json::from_value(json!({
                "schema_version": 1,
                "record_id": record_id,
                "space_id": "space",
                "subject_id": "subject",
                "kind": "fact",
                "content": { "text": "remembered" },
                "scope": { "visibility": "shared" },
                "provenance": {
                    "source_context_ids": ["ctx"],
                    "anchors": [{
                        "schema_version": 1,
                        "source_id": "source",
                        "extensions": {"mindcore": {"quote_span": {
                            "document_ref": {"collection": "collection", "entry_id": "spec.doc"},
                            "version": 1,
                            "section_id": "note",
                            "byte_start": 0,
                            "byte_end": 10,
                            "span_digest": "0".repeat(32),
                        }}},
                    }],
                    "captured_by": "principal",
                    "captured_at": "2026-01-01T00:00:00Z",
                },
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z",
                "revision": 1,
                "extensions": {},
            }))
            .expect("the Memory record"),
            vector: None,
        }
    }

    /// One live Memory record carrying an unrecognized `provenance_kind` beside a valid
    /// document-backed `quote_span`.
    fn unrecognized_kind_record(record_id: &str) -> crate::PageVector {
        let mut record = anchored_record(record_id);
        let mut value = serde_json::to_value(&record.record).expect("record json");
        value["provenance"]["anchors"][0]["extensions"]["mindcore"]["provenance_kind"] =
            json!("unrecognized_kind");
        record.record = serde_json::from_value(value).expect("the Memory record");
        record
    }

    /// The shared release proof predicate: an unrecognized `provenance_kind` beside a valid
    /// `quote_span` packs through the file verifier and its emitted proof is re-asked at release,
    /// so a rejecting verifier refuses instead of releasing without proof.
    #[tokio::test]
    async fn an_unrecognized_provenance_kind_with_a_quote_span_is_reverified_at_release() {
        let principal = || -> Principal {
            serde_json::from_value(json!({
                "principal_id": "principal",
                "extensions": {}
            }))
            .unwrap()
        };
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0).unwrap();
        let request = request(4096);
        let records = vec![unrecognized_kind_record("rec_unknown")];
        let accepting = Session {
            principal: principal(),
            snapshot: Snapshot {
                content: content(),
                rules: ruleset(Vec::new(), Vec::new()),
                fact_verifier: None,
                memory_verifier: Some(MemoryVerifier(true)),
                records: records.clone(),
                cognition: None,
                fact_knowledge: Vec::new(),
                fact_candidates: Vec::new(),
                search_vector_ready: true,
            },
        };
        let (frame, release) = assemble_session_releasing(&accepting, &request, now, None)
            .await
            .expect("a valid quote_span proves the record under the file verifier");
        assert!(
            frame.m2.iter().any(|item| matches!(
                item,
                FrameItem::Memory { record_id, .. } if record_id == "rec_unknown"
            )),
            "the unrecognized kind still packs as a document proof"
        );
        let rejecting = Session {
            principal: principal(),
            snapshot: Snapshot {
                memory_verifier: Some(MemoryVerifier(false)),
                ..accepting.snapshot.clone()
            },
        };
        match release.revalidate(&rejecting, &request).await {
            Err(SpiError::Settlement(refusal)) => {
                assert_eq!(refusal.code, SpokeRejectCode::RevisionConflict);
                assert_eq!(refusal.message, "frame snapshot moved; retry assembly");
            }
            other => panic!("release must re-ask the file verifier and refuse: {other:?}"),
        }
        release
            .revalidate(&accepting, &request)
            .await
            .expect("the proved record still releases under the accepting verifier");
    }

    /// One live Memory record carrying a typed non-file attribution anchor namespace.
    fn attribution_record(record_id: &str, namespace: Value) -> crate::PageVector {
        crate::PageVector {
            record: serde_json::from_value(json!({
                "schema_version": 1,
                "record_id": record_id,
                "space_id": "space",
                "subject_id": "subject",
                "kind": "fact",
                "content": { "text": "remembered" },
                "scope": { "visibility": "shared" },
                "provenance": {
                    "source_context_ids": [],
                    "anchors": [{
                        "schema_version": 1,
                        "source_id": "attribution",
                        "extensions": {"mindcore": namespace},
                    }],
                    "captured_by": "principal",
                    "captured_at": "2026-01-01T00:00:00Z",
                },
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z",
                "revision": 1,
                "extensions": {},
            }))
            .expect("the Memory record"),
            vector: None,
        }
    }

    #[test]
    fn memory_provenance_kind_classifies_typed_and_legacy_anchors() {
        let conversation = attribution_record(
            "rec_conversation",
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_42",
                "turn_id": "turn_7",
                "message_id": "msg_3",
            }),
        );
        let manual = attribution_record(
            "rec_manual",
            json!({
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": "kept",
            }),
        );
        for (record, expected) in [
            (&conversation, MemoryProvenanceKind::ConversationRef),
            (&manual, MemoryProvenanceKind::ManualNote),
        ] {
            let spoke_schemas::RetainedRecord::LiveRecord(live) = &record.record else {
                panic!("the fixture is a live record");
            };
            let anchor = &live.provenance.anchors[0];
            let namespace = anchor
                .extensions
                .0
                .iter()
                .find(|(namespace, _)| namespace.as_str() == "mindcore")
                .map(|(_, member)| member)
                .expect("the mindcore namespace");
            assert_eq!(
                memory_provenance_kind(namespace, anchor.span.is_some()),
                Some(expected)
            );
        }

        let legacy = anchored_record("rec_legacy");
        let spoke_schemas::RetainedRecord::LiveRecord(live) = &legacy.record else {
            panic!("the fixture is a live record");
        };
        let anchor = &live.provenance.anchors[0];
        let namespace = anchor
            .extensions
            .0
            .iter()
            .find(|(namespace, _)| namespace.as_str() == "mindcore")
            .map(|(_, member)| member)
            .expect("the mindcore namespace");
        assert_eq!(
            memory_provenance_kind(namespace, anchor.span.is_some()),
            Some(MemoryProvenanceKind::DocumentSpan)
        );

        // I-000509: an explicit `document_span` needs real byte-range coordinates, and
        // non-document kinds reject a `source_id` member.
        for malformed in [
            json!({ "provenance_kind": "document_span", "quote_span": {} }),
            json!({
                "provenance_kind": "document_span",
                "quote_span": { "start": 5, "end": 2 },
            }),
            json!({
                "provenance_kind": "document_span",
                "quote_span": { "byte_start": 5, "byte_end": 2 },
            }),
            json!({
                "provenance_kind": "conversation_ref",
                "source_id": "conversation:conv_42",
                "conversation_id": "conv_42",
                "turn_id": "turn_7",
                "message_id": "msg_3",
            }),
            json!({
                "provenance_kind": "manual_note",
                "source_id": "manual:operator_7",
                "author_id": "operator_7",
                "note": "kept",
            }),
            json!({ "provenance_kind": "conversation_ref", "conversation_id": "conv_42" }),
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_42",
                "turn_id": "turn_7",
                "message_id": "msg_3",
                "byte_start": 0,
                "byte_end": 4,
            }),
            json!({ "provenance_kind": "manual_note", "author_id": "operator_7" }),
            json!({ "provenance_kind": "manual_note", "author_id": "operator_7", "note": " " }),
            json!({ "provenance_kind": "unknown" }),
            json!({}),
        ] {
            assert_eq!(
                memory_provenance_kind(malformed.as_object().expect("an object"), false),
                None,
                "malformed namespace {malformed}"
            );
        }
    }

    /// Typed attribution anchors need no file verifier and pack with their fields intact; a
    /// document anchor still refuses without its verifier, so only attribution skips file proof.
    #[tokio::test]
    async fn attribution_anchors_pack_without_file_verification() {
        let records = vec![
            attribution_record(
                "rec_conversation",
                json!({
                    "provenance_kind": "conversation_ref",
                    "conversation_id": "conv_42",
                    "turn_id": "turn_7",
                    "message_id": "msg_3",
                }),
            ),
            attribution_record(
                "rec_manual",
                json!({
                    "provenance_kind": "manual_note",
                    "author_id": "operator_7",
                    "note": "kept",
                }),
            ),
        ];
        let rules = ruleset(Vec::new(), Vec::new());
        let frame = try_assemble_records(rules, None, None, records.clone(), 4096)
            .await
            .expect("attribution anchors need no file verifier");
        for (record_id, kind) in [
            ("rec_conversation", "conversation_ref"),
            ("rec_manual", "manual_note"),
        ] {
            let item = frame
                .m2
                .iter()
                .find(|item| matches!(item, FrameItem::Memory { record_id: id, .. } if id == record_id))
                .unwrap_or_else(|| panic!("{record_id} must be packed"));
            let FrameItem::Memory { anchor, .. } = item else {
                unreachable!()
            };
            assert_eq!(
                anchor["extensions"]["mindcore"]["provenance_kind"],
                json!(kind)
            );
            assert!(anchor.get("span").is_none(), "{anchor}");
            assert!(anchor.pointer("/extensions/mindcore/quote_span").is_none());
            assert!(anchor.pointer("/extensions/mindcore/byte_start").is_none());
            assert!(anchor.pointer("/extensions/mindcore/byte_end").is_none());
            assert!(
                !frame
                    .completeness_flags
                    .unanchored
                    .contains(&record_id.to_owned()),
                "{:?}",
                frame.completeness_flags.unanchored
            );
        }

        let rules = ruleset(Vec::new(), Vec::new());
        let frame = try_assemble_records(
            rules,
            None,
            Some(MemoryVerifier(false)),
            vec![anchored_record("rec_document")],
            4096,
        )
        .await
        .expect("a rejected document anchor excludes instead of refusing");
        assert!(!frame
            .m2
            .iter()
            .any(|item| matches!(item, FrameItem::Memory { .. })));
        assert!(frame
            .completeness_flags
            .unanchored
            .contains(&"rec_document".to_owned()));

        let rules = ruleset(Vec::new(), Vec::new());
        let frame = try_assemble_records(
            rules,
            None,
            Some(MemoryVerifier(true)),
            vec![attribution_record(
                "rec_forged",
                json!({
                    "provenance_kind": "manual_note",
                    "author_id": "operator_7",
                    "note": "kept",
                    "byte_start": 0,
                    "byte_end": 4,
                }),
            )],
            4096,
        )
        .await
        .expect("a malformed attribution anchor excludes instead of refusing");
        assert!(!frame
            .m2
            .iter()
            .any(|item| matches!(item, FrameItem::Memory { .. })));
        assert!(frame
            .completeness_flags
            .unanchored
            .contains(&"rec_forged".to_owned()));
    }

    /// The release checkpoint's default is a refusal, not an accept: a snapshot that does not
    /// override it answers the same bodyless admission refusal a revoked scope gives.
    #[tokio::test]
    async fn a_snapshot_that_does_not_override_the_release_checkpoint_refuses() {
        let session = BareSession {
            principal: serde_json::from_value(json!({
                "principal_id": "principal",
                "extensions": {}
            }))
            .unwrap(),
            snapshot: Snapshot {
                content: content(),
                rules: RuleSet {
                    rules: Vec::new(),
                    procedures: Vec::new(),
                    facts: Vec::new(),
                    conflicts: Vec::new(),
                    unanchored: Vec::new(),
                },
                fact_verifier: None,
                memory_verifier: None,
                records: Vec::new(),
                cognition: None,
                fact_knowledge: Vec::new(),
                fact_candidates: Vec::new(),
                search_vector_ready: true,
            },
        };
        let request = request(1000);
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0).unwrap();
        match assemble_session(&session, &request, now, None).await {
            Err(SpiError::Settlement(refusal)) => {
                assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized);
                assert_eq!(refusal.message, "knowledge scope not authorized");
                assert!(refusal.details.is_none(), "the refusal is bodyless");
            }
            other => panic!("the default release checkpoint must refuse: {other:?}"),
        }
    }

    fn continued(truncated: &[String]) -> Vec<Value> {
        truncated
            .iter()
            .filter_map(|entry| serde_json::from_str::<Value>(entry).ok())
            .filter(|entry| entry.get("procedure").is_some())
            .collect()
    }

    /// The hard part keeps its Phase 1A bytes and its own meter; the procedure part rides after
    /// it, metered apart (SPS).
    #[tokio::test]
    async fn the_hard_part_is_byte_identical_beside_a_procedure_part() {
        let phase1a = assemble_with(
            ruleset(vec![rule("keep", "Keep thirty days.")], Vec::new()),
            4096,
        )
        .await;
        let with_procedures = assemble_with(
            ruleset(
                vec![rule("keep", "Keep thirty days.")],
                vec![procedure("first", 10, "Do the first thing.")],
            ),
            4096,
        )
        .await;

        assert_eq!(
            serde_json::to_string(&phase1a.m1).unwrap(),
            r#"[{"collection":"collection","entry_id":"spec.doc","section_id":"keep","kind":"rule","body":"Keep thirty days."}]"#
        );
        assert_eq!(
            serde_json::to_string(&phase1a.m1).unwrap(),
            serde_json::to_string(&with_procedures.m1).unwrap()
        );
        assert!(with_procedures.m1_proc[0].body.is_some());
        assert_eq!(with_procedures.m1_proc[0].section_id, "first");
        assert_eq!(
            phase1a.completeness_flags.token_meter.m1_hard,
            with_procedures.completeness_flags.token_meter.m1_hard
        );
        assert_eq!(phase1a.completeness_flags.token_meter.m1_proc, 0);
        assert!(with_procedures.completeness_flags.token_meter.m1_proc > 0);
        let meter = &with_procedures.completeness_flags.token_meter;
        assert_eq!(
            meter.m2_remain,
            meter.total
                - meter.min_reserve
                - meter.m1_hard
                - meter.m1_proc
                - meter.m0
                - meter.m_delta
        );
    }

    /// An oversized first procedure answers the descriptor and the continuation advances, so the
    /// later procedures still load; nothing halts (SPS).
    #[tokio::test]
    async fn an_oversized_first_procedure_advances_and_later_procedures_load() {
        let oversized = "x".repeat(B_PROC + 100);
        let frame = assemble_with(
            ruleset(
                Vec::new(),
                vec![
                    procedure("big", 0, &oversized),
                    procedure("small", oversized.len() + 10, "ok"),
                ],
            ),
            8192,
        )
        .await;

        assert_eq!(frame.m1_proc.len(), 1);
        let descriptor = frame
            .completeness_flags
            .truncated
            .iter()
            .find_map(|entry| serde_json::from_str::<FrameProcedure>(entry).ok())
            .filter(|procedure| procedure.oversized)
            .expect("oversized descriptor in truncated[]");
        assert_eq!(descriptor.collection, "collection");
        assert_eq!(descriptor.entry_id, "spec.doc");
        assert_eq!(descriptor.section_id, "big");
        assert_eq!(descriptor.kind, "procedure");
        assert_eq!(descriptor.position, 0);
        assert!(descriptor.body.is_none());
        assert_eq!(descriptor.byte_size, oversized.len());
        assert_eq!(descriptor.handle.collection, "collection");
        assert_eq!(descriptor.handle.entry_id, "spec.doc");
        assert_eq!(descriptor.handle.section_id, "big");
        assert_eq!(descriptor.handle.version, 1);
        assert_eq!(descriptor.handle.byte_start, 0);
        assert_eq!(descriptor.handle.byte_end, oversized.len());
        assert_eq!(descriptor.handle.span_digest, "0".repeat(32));
        assert!(!frame.m1_proc[0].oversized);
        assert!(frame.m1_proc[0].body.is_some());
        assert!(!frame.completeness_flags.rule_overflow);
        assert!(!frame.completeness_flags.overflow_halt);
        assert!(continued(&frame.completeness_flags.truncated).is_empty());
    }

    /// Procedures over the part budget are named with their continuation position, never halt,
    /// and never touch the hard part (SPS).
    #[tokio::test]
    async fn procedures_over_the_part_budget_are_named_and_never_halt() {
        let second = "b".repeat(B_PROC);
        let frame = assemble_with(
            ruleset(
                vec![rule("keep", "Keep thirty days.")],
                vec![
                    procedure("first", 10, "Do the first thing."),
                    procedure("second", 100, &second),
                    procedure("third", 100 + second.len() + 10, "and this"),
                ],
            ),
            8192,
        )
        .await;

        assert_eq!(
            frame
                .m1_proc
                .iter()
                .map(|procedure| procedure.section_id.as_str())
                .collect::<Vec<_>>(),
            ["first"]
        );
        assert!(!frame.completeness_flags.rule_overflow);
        assert!(!frame.completeness_flags.overflow_halt);
        let named = continued(&frame.completeness_flags.truncated);
        assert_eq!(named.len(), 2, "{named:?}");
        assert_eq!(named[0]["procedure"][2], "second");
        assert_eq!(named[0]["continue_at"], 100);
        assert_eq!(named[0]["handle"]["version"], 1);
        assert_eq!(named[0]["handle"]["section_id"], "second");
        assert_eq!(named[0]["handle"]["byte_start"], 100);
        assert_eq!(named[1]["procedure"][2], "third");
    }

    /// Hard-rule overflow is the only halt: the halted frame carries the hard part and no
    /// procedure part (SPS).
    #[tokio::test]
    async fn a_hard_overflow_halts_without_the_procedure_part() {
        let frame = assemble_with(
            ruleset(
                vec![rule("keep", "Keep thirty days.")],
                vec![procedure("first", 10, "Do the first thing.")],
            ),
            1,
        )
        .await;

        assert!(frame.completeness_flags.rule_overflow);
        assert!(frame.completeness_flags.overflow_halt);
        assert_eq!(frame.m1.len(), 1);
        assert!(frame.m1_proc.is_empty());
        assert_eq!(frame.completeness_flags.token_meter.m1_proc, 0);
        assert!(frame.m2.is_empty());
    }

    /// An applicable procedure the reader could not pin is named, not loaded (SPS).
    #[tokio::test]
    async fn an_unanchored_procedure_is_named_and_not_packed() {
        let mut rules = ruleset(Vec::new(), Vec::new());
        rules.unanchored.push(RuleConflict {
            collection: "collection".into(),
            entry_id: "spec.doc".into(),
            section_id: "second".into(),
        });
        let frame = assemble_with(rules, 4096).await;

        assert_eq!(
            frame.completeness_flags.unanchored,
            [json!(["collection", "spec.doc", "second"]).to_string()]
        );
        assert!(frame.m1_proc.is_empty());
        assert!(!frame.completeness_flags.rule_overflow);
        assert!(!frame.completeness_flags.overflow_halt);
    }

    struct RecordingMod {
        seen: Mutex<Vec<String>>,
    }

    impl RetrievalMod for RecordingMod {
        fn id(&self) -> &str {
            "recording"
        }

        fn modify(&self, _: &RetrievalModContext<'_>, candidates: &[FrameItem]) -> Vec<FrameItem> {
            *self.seen.lock().unwrap() = candidates
                .iter()
                .map(|item| match item {
                    FrameItem::Knowledge { section_id, .. } => section_id.clone(),
                    FrameItem::Memory { record_id, .. } => record_id.clone(),
                })
                .collect();
            candidates.to_vec()
        }
    }

    /// The one Mod seam sees the ranked M2 candidates only; the procedure part is unreachable.
    #[tokio::test]
    async fn a_retrieval_mod_never_reaches_the_procedure_part() {
        let session = Session {
            principal: serde_json::from_value(json!({
                "principal_id": "principal",
                "extensions": {}
            }))
            .unwrap(),
            snapshot: Snapshot {
                content: content(),
                rules: ruleset(
                    Vec::new(),
                    vec![procedure("first", 10, "Do the first thing.")],
                ),
                fact_verifier: None,
                memory_verifier: None,
                records: Vec::new(),
                cognition: None,
                fact_knowledge: Vec::new(),
                fact_candidates: Vec::new(),
                search_vector_ready: true,
            },
        };
        let modifier = RecordingMod {
            seen: Mutex::new(Vec::new()),
        };
        let request = request(4096);
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0).unwrap();
        let frame = assemble_session(&session, &request, now, Some(&modifier))
            .await
            .expect("the frame assembles");

        assert_eq!(*modifier.seen.lock().unwrap(), ["note"]);
        assert_eq!(frame.m1_proc[0].section_id, "first");
        assert_eq!(frame.mod_hints, ["recording"]);
    }

    #[tokio::test]
    async fn suppressed_reasons_propagate_and_omit_when_empty() {
        let empty = CompletenessFlags::default();
        let empty_json = serde_json::to_value(&empty).unwrap();
        assert!(
            empty_json.get("suppressed_reasons").is_none(),
            "empty suppressed_reasons must be omitted on the wire"
        );

        let mut content = content();
        content.suppressed = vec!["revoked-id".into(), "old-id".into()];
        content
            .suppressed_reasons
            .insert("revoked-id".into(), SuppressionReason::Revoked);
        content
            .suppressed_reasons
            .insert("old-id".into(), SuppressionReason::Superseded);
        content
            .suppressed_reasons
            .insert("both-id".into(), SuppressionReason::SupersededAndRevoked);
        let session = Session {
            principal: serde_json::from_value(json!({
                "principal_id": "principal",
                "extensions": {}
            }))
            .unwrap(),
            snapshot: Snapshot {
                content,
                rules: ruleset(Vec::new(), Vec::new()),
                fact_verifier: None,
                memory_verifier: None,
                records: Vec::new(),
                cognition: None,
                fact_knowledge: Vec::new(),
                fact_candidates: Vec::new(),
                search_vector_ready: true,
            },
        };
        let request = request(4096);
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0).unwrap();
        let frame = assemble_session(&session, &request, now, None)
            .await
            .expect("the frame assembles");
        assert_eq!(
            frame
                .completeness_flags
                .suppressed_reasons
                .get("revoked-id"),
            Some(&SuppressionReason::Revoked)
        );
        assert_eq!(
            frame.completeness_flags.suppressed_reasons.get("old-id"),
            Some(&SuppressionReason::Superseded)
        );
        assert_eq!(
            frame.completeness_flags.suppressed_reasons.get("both-id"),
            Some(&SuppressionReason::SupersededAndRevoked)
        );
        let json = serde_json::to_value(&frame.completeness_flags).unwrap();
        assert_eq!(json["suppressed_reasons"]["revoked-id"], "revoked");
        assert_eq!(json["suppressed_reasons"]["old-id"], "superseded");
        assert_eq!(
            json["suppressed_reasons"]["both-id"],
            "superseded_and_revoked"
        );
    }

    async fn try_assemble_soft(
        cognition: Option<Value>,
        fact_knowledge: Vec<FrameItem>,
        query: Option<crate::VectorQuery>,
        budget: usize,
    ) -> Result<MindFrame, SpiError> {
        let session = Session {
            principal: serde_json::from_value(json!({
                "principal_id": "principal",
                "extensions": {}
            }))
            .unwrap(),
            snapshot: Snapshot {
                content: content(),
                rules: ruleset(Vec::new(), Vec::new()),
                fact_verifier: None,
                memory_verifier: None,
                records: Vec::new(),
                cognition,
                fact_knowledge,
                fact_candidates: Vec::new(),
                search_vector_ready: true,
            },
        };
        let mut request = request(budget);
        request.retrieval.query = query;
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0).unwrap();
        assemble_session(&session, &request, now, None).await
    }

    fn fact_item(entry_id: &str) -> FrameItem {
        FrameItem::Knowledge {
            collection: "collection".into(),
            entry_id: entry_id.into(),
            section_id: String::new(),
            source_id: Some("docs/fact.md".into()),
            quote_span: Some(
                json!({"byte_start": 0, "byte_end": 4, "span_digest": "0".repeat(32)}),
            ),
            version: Some(1),
        }
    }

    fn fact_candidate(
        entry_id: &str,
        text: &str,
        vector: Option<Vec<f32>>,
    ) -> FactKnowledgeCandidate {
        FactKnowledgeCandidate {
            item: fact_item(entry_id),
            text: text.into(),
            vector,
        }
    }

    async fn try_assemble_candidates(
        candidates: Vec<FactKnowledgeCandidate>,
        query_text: &str,
        query: Option<crate::VectorQuery>,
        budget: usize,
    ) -> Result<MindFrame, SpiError> {
        let session = Session {
            principal: serde_json::from_value(json!({
                "principal_id": "principal",
                "extensions": {}
            }))
            .unwrap(),
            snapshot: Snapshot {
                content: content(),
                rules: ruleset(Vec::new(), Vec::new()),
                fact_verifier: None,
                memory_verifier: None,
                records: Vec::new(),
                cognition: None,
                fact_knowledge: Vec::new(),
                fact_candidates: candidates,
                search_vector_ready: false,
            },
        };
        let mut request = request(budget);
        request.retrieval.text = query_text.into();
        request.retrieval.query = query;
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0).unwrap();
        assemble_session(&session, &request, now, None).await
    }

    fn knowledge_ids(items: &[FrameItem]) -> Vec<&str> {
        items
            .iter()
            .map(|item| match item {
                FrameItem::Knowledge { entry_id, .. } => entry_id.as_str(),
                FrameItem::Memory { .. } => panic!("fact_knowledge holds knowledge items only"),
            })
            .collect()
    }

    #[tokio::test]
    async fn fact_knowledge_empty_query_is_entry_id_ascending_even_with_a_vector_query() {
        let frame = try_assemble_candidates(
            vec![
                fact_candidate("fact.b", "alpha", Some(vec![1.0, 0.0])),
                fact_candidate("fact.a", "beta", Some(vec![0.0, 1.0])),
                fact_candidate("fact.c", "gamma", None),
            ],
            "   ",
            Some(embedding_query()),
            4096,
        )
        .await
        .expect("empty-query frame assembles");
        assert_eq!(
            knowledge_ids(&frame.fact_knowledge),
            ["fact.a", "fact.b", "fact.c"]
        );
        assert_eq!(
            frame
                .completeness_flags
                .retrieval_readiness
                .as_ref()
                .unwrap()
                .vector,
            ChannelReadiness::Unavailable,
            "no vector channel ranked anything on an empty query"
        );
    }

    #[tokio::test]
    async fn fact_knowledge_query_without_vectors_ranks_lexically_for_ascii_and_cjk() {
        let frame = try_assemble_candidates(
            vec![
                fact_candidate("fact.plain", "completely unrelated words", None),
                fact_candidate("fact.cjk", "发布策略", None),
                fact_candidate("fact.ascii", "release strategy", None),
            ],
            "发布策略",
            None,
            4096,
        )
        .await
        .expect("lexical frame assembles");
        assert_eq!(knowledge_ids(&frame.fact_knowledge)[0], "fact.cjk");
        assert_eq!(
            frame
                .completeness_flags
                .retrieval_readiness
                .as_ref()
                .unwrap()
                .vector,
            ChannelReadiness::Unavailable
        );

        let frame = try_assemble_candidates(
            vec![
                fact_candidate("fact.a", "irrelevant", None),
                fact_candidate("fact.b", "release strategy notes", None),
                fact_candidate("fact.c", "release strategy notes release", None),
            ],
            "release strategy",
            None,
            4096,
        )
        .await
        .expect("ascii lexical frame assembles");
        assert_eq!(knowledge_ids(&frame.fact_knowledge)[0], "fact.c");
    }

    #[tokio::test]
    async fn fact_knowledge_query_with_matching_vectors_uses_hybrid_rrf_and_serves_vector() {
        let frame = try_assemble_candidates(
            vec![
                fact_candidate("fact.lexical", "north gate", None),
                fact_candidate("fact.vector", "unrelated prose", Some(vec![1.0, 0.0])),
                fact_candidate("fact.other", "other prose", Some(vec![0.0, 1.0])),
            ],
            "north gate",
            Some(embedding_query()),
            4096,
        )
        .await
        .expect("hybrid frame assembles");
        let ids = knowledge_ids(&frame.fact_knowledge);
        assert_eq!(
            ids.last().copied(),
            Some("fact.other"),
            "the vector-opposite entry ranks below both fused channels: {ids:?}"
        );
        assert!(
            ids.contains(&"fact.vector") && ids.contains(&"fact.lexical"),
            "{ids:?}"
        );
        assert_eq!(
            frame
                .completeness_flags
                .retrieval_readiness
                .as_ref()
                .unwrap()
                .vector,
            ChannelReadiness::Served,
            "the vector channel ranked at least one fact candidate"
        );
    }

    #[tokio::test]
    async fn fact_knowledge_query_with_vector_but_no_matching_rows_reports_unavailable() {
        let frame = try_assemble_candidates(
            vec![
                fact_candidate("fact.a", "irrelevant", None),
                fact_candidate("fact.b", "north gate", None),
            ],
            "north gate",
            Some(embedding_query()),
            4096,
        )
        .await
        .expect("frame assembles");
        assert_eq!(knowledge_ids(&frame.fact_knowledge)[0], "fact.b");
        assert_eq!(
            frame
                .completeness_flags
                .retrieval_readiness
                .as_ref()
                .unwrap()
                .vector,
            ChannelReadiness::Unavailable,
            "a query vector with no matching-identity rows never fabricates vector readiness"
        );
    }

    #[tokio::test]
    async fn fact_knowledge_ranks_before_the_shared_budget_loop() {
        let frame = try_assemble_candidates(
            vec![
                fact_candidate("fact.irrelevant", "alpha", None),
                fact_candidate("fact.relevant", "north gate", None),
            ],
            "north gate",
            None,
            40,
        )
        .await
        .expect("budgeted frame assembles");
        assert_eq!(
            knowledge_ids(&frame.fact_knowledge),
            Vec::<&str>::new(),
            "the shared budget omits both oversized serialized items"
        );
        assert!(
            frame
                .completeness_flags
                .truncated
                .contains(&json!(["collection", "fact.irrelevant", ""]).to_string()),
            "{:?}",
            frame.completeness_flags.truncated
        );
        assert!(
            frame
                .completeness_flags
                .truncated
                .contains(&json!(["collection", "fact.relevant", ""]).to_string()),
            "{:?}",
            frame.completeness_flags.truncated
        );
    }

    fn embedding_query() -> crate::VectorQuery {
        crate::VectorQuery {
            vector: vec![1.0, 0.0],
            identity: crate::EmbeddingIdentity {
                provider_id: "local".into(),
                model_id: "axes".into(),
                model_version: "1".into(),
                dim: 2,
            },
        }
    }

    /// AC-1.2: an old serialized frame decodes into the new `MindFrame`, and a frame whose new
    /// optional fields are `None`/empty serializes byte-identically to the old format.
    #[test]
    fn unified_frame_fields_are_optional_and_wire_compatible() {
        let legacy = r#"{"m0":"mind","m1":[],"m1_proc":[],"m2":[],"m_delta":"","mod_hints":[],"completeness_flags":{"rule_overflow":false,"overflow_halt":false,"overflowed_rule_ids":[],"overflow_needed_tokens":0,"overflow_budget":0,"conflict_pending":false,"conflict_ids":[],"suppressed":[],"unanchored":[],"truncated":[],"token_meter":{"total":0,"min_reserve":0,"m0":0,"m1_hard":0,"m1_proc":0,"m2":0,"m_delta":0,"m2_remain":0}},"watermark":{"memory_snapshot":[],"memory_vectors":[],"grant_snapshot":"g","knowledge_rev":0,"projection":[],"document_heads":[],"now":"2026-01-01T00:00:00Z"},"host_ext_keys":[]}"#;
        let frame: MindFrame = serde_json::from_str(legacy).expect("the old frame decodes");
        assert_eq!(frame.cognition, None);
        assert!(frame.fact_knowledge.is_empty());
        assert_eq!(frame.completeness_flags.retrieval_readiness, None);
        assert_eq!(serde_json::to_string(&frame).unwrap(), legacy);

        let readiness = RetrievalReadiness {
            lexical: ChannelReadiness::Served,
            vector: ChannelReadiness::Unavailable,
            truncated: 2,
        };
        assert_eq!(
            serde_json::to_value(&readiness).unwrap(),
            json!({"lexical": "served", "vector": "unavailable", "truncated": 2})
        );
        let mut enriched = frame.clone();
        enriched.cognition = Some(json!({"mind_state_id": "mind"}));
        enriched.fact_knowledge = vec![fact_item("fact.a")];
        enriched.completeness_flags.retrieval_readiness = Some(readiness);
        let value = serde_json::to_value(&enriched).unwrap();
        assert_eq!(value["cognition"]["mind_state_id"], "mind");
        assert_eq!(value["fact_knowledge"][0]["entry_id"], "fact.a");
        assert_eq!(
            value["completeness_flags"]["retrieval_readiness"],
            json!({"lexical": "served", "vector": "unavailable", "truncated": 2})
        );
        assert_eq!(
            serde_json::from_value::<MindFrame>(value).unwrap(),
            enriched
        );
    }

    /// AC-1.2: the unified frame carries carrier cognition, admitted fact knowledge and lexical
    /// retrieval readiness alongside the hard part.
    #[tokio::test]
    async fn assembly_populates_cognition_fact_knowledge_and_readiness() {
        let cognition = Some(json!({"mind_state_id": "mind", "holder_entry_id": "ke_carrier"}));
        let frame = try_assemble_soft(
            cognition.clone(),
            vec![fact_item("fact.a"), fact_item("fact.b")],
            None,
            4096,
        )
        .await
        .expect("the unified frame assembles");
        assert_eq!(frame.cognition, cognition);
        assert_eq!(
            frame.fact_knowledge,
            vec![fact_item("fact.a"), fact_item("fact.b")]
        );
        assert_eq!(
            frame.completeness_flags.retrieval_readiness,
            Some(RetrievalReadiness {
                lexical: ChannelReadiness::Served,
                vector: ChannelReadiness::Unavailable,
                truncated: 0,
            })
        );
        assert!(frame
            .completeness_flags
            .truncated
            .iter()
            .all(|entry| entry != "cognition" && !entry.contains("fact.")));
    }

    /// AC-1.2: a query vector present in the search input reports the vector channel served.
    #[tokio::test]
    async fn hybrid_readiness_reports_the_vector_channel_served() {
        let frame = try_assemble_soft(None, Vec::new(), Some(embedding_query()), 4096)
            .await
            .expect("the hybrid frame assembles");
        assert_eq!(
            frame.completeness_flags.retrieval_readiness,
            Some(RetrievalReadiness {
                lexical: ChannelReadiness::Served,
                vector: ChannelReadiness::Served,
                truncated: 0,
            })
        );
    }

    /// AC-1.2: over-budget soft fields are omitted and named in `truncated`, and a halted frame
    /// keeps them empty instead of reading soft content.
    #[tokio::test]
    async fn over_budget_unified_fields_are_truncated_and_halt_keeps_them_empty() {
        let big_cognition = Some(json!({"text": "x".repeat(200)}));
        let frame = try_assemble_soft(big_cognition.clone(), vec![fact_item("fact.a")], None, 40)
            .await
            .expect("a tight budget truncates instead of refusing");
        assert_eq!(frame.cognition, None);
        assert!(frame.fact_knowledge.is_empty());
        assert!(
            frame
                .completeness_flags
                .truncated
                .contains(&"cognition".to_string()),
            "{:?}",
            frame.completeness_flags.truncated
        );
        assert!(
            frame
                .completeness_flags
                .truncated
                .contains(&json!(["collection", "fact.a", ""]).to_string()),
            "{:?}",
            frame.completeness_flags.truncated
        );

        let session = Session {
            principal: serde_json::from_value(json!({
                "principal_id": "principal",
                "extensions": {}
            }))
            .unwrap(),
            snapshot: Snapshot {
                content: content(),
                rules: ruleset(vec![rule("keep", "Keep thirty days.")], Vec::new()),
                fact_verifier: None,
                memory_verifier: None,
                records: Vec::new(),
                cognition: big_cognition,
                fact_knowledge: vec![fact_item("fact.a")],
                fact_candidates: Vec::new(),
                search_vector_ready: true,
            },
        };
        let request = request(1);
        let now = chrono::TimeZone::with_ymd_and_hms(&Utc, 2026, 1, 1, 0, 0, 0).unwrap();
        let halted = assemble_session(&session, &request, now, None)
            .await
            .expect("the halted frame assembles");
        assert!(halted.completeness_flags.overflow_halt);
        assert_eq!(halted.cognition, None);
        assert!(halted.fact_knowledge.is_empty());
        assert_eq!(halted.completeness_flags.retrieval_readiness, None);
    }
}
