//! The Knowledge seams: three object-safe traits and their DTOs.
//!
//! [`DocumentStore`] owns storage mechanics, [`Compiler`] deterministic
//! parsing, and [`ReadBinding`] the layered read surface. Every signature
//! names only the DTOs declared here — no storage type, engine handle or
//! associated type appears in one — so an implementation outside this crate
//! binds as `&dyn` and a provider over a different medium compiles unchanged.
//!
//! Implementations live beside this module (`memory.rs`, `readonly.rs`) or in
//! another crate; this module declares the contract only.

pub mod memory;
pub mod readonly;

pub use memory::{MemoryDocumentStore, MemoryReadBinding};
pub use readonly::ReadOnlyDocumentStore;

use async_trait::async_trait;

use crate::retrieval::VectorQuery;

/// Closed Knowledge seam taxonomy. Maps to protocol codes at the boundary.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum KnowledgeError {
    /// The provider cannot perform this operation at all (e.g. a read-only
    /// provider asked to publish). Composition and runtime read the same variant.
    #[error("capability unavailable: {0}")]
    CapabilityUnavailable(&'static str),
    /// A current view's head or compiler version moved beneath it.
    #[error("view is stale")]
    ViewStale,
    /// The named document, version, handle or operation does not exist, or the
    /// caller may not see it.
    #[error("not found: {0}")]
    NotFound(String),
    /// The staging credential does not resolve under the live attempt.
    #[error("staging expired")]
    StagingExpired,
    /// The attempt was released; it can neither stage nor publish.
    #[error("attempt revoked")]
    AttemptRevoked,
    /// A compare-and-swap base no longer names this document's version.
    #[error("stale base for {document}: expected {expected}, current {current}")]
    StaleBase {
        document: String,
        expected: u64,
        current: u64,
    },
    /// A create targeted an id whose head exists, including a tombstone.
    #[error("document already exists: {0}")]
    AlreadyExists(String),
    /// The submitted bytes violate a format or lineage rule.
    #[error("invalid document: {0}")]
    InvalidDocument(String),
    /// The provider or its underlying medium failed.
    #[error("provider failed: {0}")]
    ProviderFailed(String),
    /// The host's blocking service did not finish a Git job.
    ///
    /// The cause travels unchanged so a consumer sees the seam's fixed message and its
    /// `blocking_join_failed`/`retryable` details — never a flattened provider failure.
    #[error("{message}")]
    HostBlockingFailed {
        message: String,
        details: serde_json::Map<String, serde_json::Value>,
    },
    /// A ref edit lost to a concurrent writer's lock. Retryable: the caller skips and tries
    /// again on a later pass, and no durable state was changed by the refused step.
    #[error("ref lock is busy")]
    RefBusy,
}

impl KnowledgeError {
    /// The refusal a host blocking service answered, when this failure is one.
    ///
    /// The message and structured details are the seam's own; the code is fixed to
    /// [`spoke_operations::SpokeRejectCode::InternalError`]. A consumer boundary can project the
    /// failure without flattening its message or details, but must not expect another code through
    /// this variant.
    pub fn host_blocking_refusal(&self) -> Option<spoke_operations::SpokeReject> {
        match self {
            Self::HostBlockingFailed { message, details } => Some(spoke_operations::SpokeReject {
                code: spoke_operations::SpokeRejectCode::InternalError,
                message: message.clone(),
                details: Some(details.clone()),
            }),
            _ => None,
        }
    }
}

/// A document's address. Collection-scoped: the same id may exist in a Mind
/// collection and a shared collection.
///
/// The identity is the two fields, never a joined spelling: `("a/b", "c")` and
/// `("a", "b/c")` are distinct documents that both print as `a/b/c`.
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct DocumentRef {
    pub collection: String,
    pub entry_id: String,
}

/// One document version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentVersion {
    pub document: DocumentRef,
    pub version: u64,
}

/// A document's head: its current version, or none when no head exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentHead {
    pub document: DocumentRef,
    pub version: u64,
    /// True when the head is a tombstone (deleted state trailer).
    pub deleted: bool,
}

/// A pinned commit reference: the commit id the provider assigned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitRef(pub String);

/// A stage request names the document, the candidate bytes, its canonical path,
/// the expected base version (None = absent head) and the live attempt credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageRequest<'a> {
    pub document: &'a DocumentRef,
    pub path: &'a str,
    pub bytes: &'a [u8],
    /// `None` means "no head may exist"; `Some(n)` names that document's version n.
    pub expected_base: Option<u64>,
    pub attempt: &'a AttemptCredential,
}

/// Opaque live-attempt marker handed back by `DocumentStore::begin_attempt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptCredential(pub String);

/// One attempted document's staging credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagingCredential(pub String);

/// The batch decision credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchCredential(pub String);

/// One staged candidate, returned by `stage`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedCandidate {
    pub document: DocumentRef,
    pub commit: CommitRef,
    pub version: u64,
    pub staging: StagingCredential,
}

/// The publication capabilities a provider advertises. The seam's only
/// capability advertisement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreCapabilities {
    /// True when `publish_batch` honours the requested atomicity: all-or-none
    /// under `require_atomic = true`, and free to return per-document outcomes
    /// under `require_atomic = false`.
    pub atomic_multi_publish: bool,
}

/// Why one named target of a decided batch is not published. Closed: a caller
/// branches on it and never parses a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnpublishedReason {
    /// The staged parent is no longer the head, so this candidate cannot publish.
    /// Re-staging against the current head is required; the same credential
    /// can never succeed, because a parent never becomes current again.
    HeadMoved,
    /// This target's compare-and-swap lost to a concurrent writer.
    RefBusy,
    /// The document or version does not exist, or the caller may not see it.
    NotFound,
}

/// A per-document outcome of a related publication.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublishOutcome {
    /// The named commit is the head, or an ancestor of it (reachability).
    Published {
        document: DocumentRef,
        version: u64,
        commit: CommitRef,
    },
    /// Did not publish. `RefBusy` is retryable with the same credential.
    /// `HeadMoved` requires re-staging, because a moved parent never becomes
    /// current again. `NotFound` means the document or version does not exist or
    /// the caller may not see it, so it is not retryable as written.
    Unpublished {
        document: DocumentRef,
        reason: UnpublishedReason,
    },
}

/// The result of `publish_batch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchOutcome {
    pub batch: BatchCredential,
    pub outcomes: Vec<PublishOutcome>,
}

impl BatchOutcome {
    /// `committed` only when the batch named at least one target and every one
    /// is published; `incomplete` otherwise. An empty outcome list is not a
    /// commit: `publish_batch` answers one outcome per candidate, so a provider
    /// that publishes nothing cannot report success.
    pub fn is_committed(&self) -> bool {
        !self.outcomes.is_empty()
            && self
                .outcomes
                .iter()
                .all(|o| matches!(o, PublishOutcome::Published { .. }))
    }
}

/// A lineage record for a cross-document operation, keyed by operation id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineageRecord {
    /// The bare 018 operation id: one ref segment, never a principal-qualified spelling. The
    /// qualified form exists only where it is constructed from `(principal_id, request_id)`.
    pub operation_id: String,
    /// Successor bindings, each naming the old section id and the new one.
    pub bindings: Vec<LineageBinding>,
}

/// The declared identity change a [`LineageBinding`] records.
///
/// The drift classification cannot be recovered from `(from_section, to_section)` alone: a split and
/// a move differ only in how many successors there are and where they live, and a declared delete is
/// indistinguishable from an undeclared removal without the declaration (`derived-views-and-review.md`
/// §3.4). A reader never infers the kind from the binding's shape; a binding whose shape contradicts
/// its kind is a desync of the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineageKind {
    /// An id replaced inside the source document, with an equal or changed body.
    Rename,
    /// A section relocated to another document.
    Move,
    /// A section replaced by two or more successors, in one or more documents.
    Split,
    /// A declared removal, which is intentional rather than inferred.
    Delete,
    /// A section a successor overturns. It names exactly one successor, in the source document
    /// when `target` is `None` and in another one when `Some`.
    Supersedes,
}

impl LineageKind {
    /// The stored spelling: the `kind` member of a retained record's binding.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rename => "rename",
            Self::Move => "move",
            Self::Split => "split",
            Self::Delete => "delete",
            Self::Supersedes => "supersedes",
        }
    }

    /// The kind a stored `kind` member names, or `None` for a spelling this seam does not write.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "rename" => Some(Self::Rename),
            "move" => Some(Self::Move),
            "split" => Some(Self::Split),
            "delete" => Some(Self::Delete),
            "supersedes" => Some(Self::Supersedes),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineageBinding {
    /// The source document: the one that had the section.
    pub document: DocumentRef,
    pub from_section: String,
    /// One successor; a split contributes one binding per successor, all sharing `from_section`.
    pub to_section: String,
    pub kind: LineageKind,
    /// The successor's document: `Some` for a [`LineageKind::Move`], [`LineageKind::Split`] or a
    /// [`LineageKind::Supersedes`] whose successor lives in another document. A rename, a delete
    /// and a same-document supersede name the source document, so they carry `None`.
    pub target: Option<DocumentRef>,
}

/// One entry of a document's change log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeEntry {
    pub version: u64,
    pub commit: CommitRef,
    pub deleted: bool,
}

/// A diff between two versions of one document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentDiff {
    pub from: DocumentVersion,
    pub to: DocumentVersion,
    pub deleted: bool,
    /// Added / removed section ids, in document order.
    pub added_sections: Vec<String>,
    pub removed_sections: Vec<String>,
}

/// One compiled section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    /// Byte range of the identifier token in the source document, half-open and
    /// without the `#` prefix. Carried so a rule that refuses a named document can
    /// point at the id the author wrote rather than at the whole heading line.
    pub id_span: std::ops::Range<usize>,
    pub heading: String,
    /// ATX heading level. The H1 names the document, so every compiled
    /// section is level 2 to 6.
    pub level: u8,
    /// The heading's `kind` attribute; the grammar fixes the token shape only.
    pub kind: String,
    /// Byte range in the source document, half-open.
    pub span: std::ops::Range<usize>,
    /// BLAKE3-128 of the span bytes, so a hydration can prove it returned
    /// the bytes the handle names.
    pub span_digest: String,
    /// BLAKE3-128 of the normalised body after the heading line. An edit never
    /// drifts a section iff it leaves the normalised body bytes unchanged: a
    /// heading, level, position or child edit, or a blank-line edit that only
    /// changes the length of an existing interior run or touches only the body's
    /// leading/trailing boundary runs (interior 0↔1 transitions are significant).
    ///
    /// This is the canonical compiler's promise, not a requirement on every
    /// `Compiler`. It holds for edits that leave the normalised body bytes
    /// unchanged: fence membership comes from the whole document, so the same
    /// body bytes under a list marker and without it can classify differently,
    /// and when the reclassification changes the normalised bytes (fence content
    /// becoming indented code, whose blank runs now collapse) the fingerprints
    /// legitimately differ. A provider over another dialect may promise less.
    pub fingerprint: String,
}

/// The metadata block a compiled document declares, in the key table's fixed
/// field order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetadataCard {
    pub canonical_path: String,
    /// Byte range of the `canonical_path` value in the source document, half-open
    /// and excluding the key, colon and separating space. Carried so a path rule
    /// can point at the value the author wrote.
    pub canonical_path_span: std::ops::Range<usize>,
    pub summary: String,
    pub kind: Option<String>,
    pub tags: Vec<String>,
}

/// The deterministic compilation of one document version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compilation {
    /// The card, or `None` when there is none to report: the bytes are not a UTF-8
    /// document, no metadata block is recognised, or the block parsed but violated a
    /// key rule. A consumer reads it only when `violations` is empty.
    pub metadata: Option<MetadataCard>,
    pub sections: Vec<Section>,
    pub outline: Vec<String>,
    /// Whole-document digest, stable across blank-line edits that only change the length of existing interior runs or touch only boundary runs, outside fences.
    pub digest: String,
    /// Non-empty when the document violates a rule; the compiler never repairs.
    pub violations: Vec<Violation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    pub rule: &'static str,
    pub span: std::ops::Range<usize>,
    pub message: String,
}

/// A pinned handle to a section span: names bytes, not a live view.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SectionHandle {
    pub document: DocumentRef,
    pub version: u64,
    pub section: String,
    /// Half-open byte range in the pinned version.
    pub span: std::ops::Range<usize>,
    /// BLAKE3-128 of the exact span bytes, as lowercase hex.
    pub span_digest: String,
}

/// A current view pinned to a head and compiler version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentView {
    pub document: DocumentRef,
    pub head: u64,
    pub compiler_version: String,
}

/// One ranked search hit, naming a document and one of its sections.
///
/// `PartialEq` only: `score` is an `f64` and carries no total order.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    pub handle: SectionHandle,
    pub score: f64,
}

/// The caller's routing scope. Carried by the reads that take it; it is not a
/// proof of admission in S1 — see [`ReadBinding`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadScope {
    pub mind: String,
    pub collection: String,
}

/// A hydrated span's bytes, with the version they came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HydratedSpan {
    pub handle: SectionHandle,
    pub bytes: Vec<u8>,
}

/// An entry anchored to a section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnchoredEntry {
    pub anchor: SectionHandle,
    pub entry_id: String,
}

/// A drift finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub anchor: SectionHandle,
    pub kind: String,
    pub detail: String,
}

/// Storage mechanics. Object-safe; no storage type appears in any signature.
#[async_trait]
pub trait DocumentStore: Send + Sync {
    /// The publication capabilities this provider advertises.
    fn capabilities(&self) -> StoreCapabilities;

    /// Begin an attempt. The marker is live until released; releasing keeps it
    /// as a revocation marker forever.
    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError>;

    /// Read a document's head, or `None` when no head exists.
    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError>;

    /// Read a document's bytes at one version, tombstone versions included.
    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError>;

    /// Stage one candidate commit against a live attempt and the expected base.
    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError>;

    /// Publish one document by compare-and-swap against its staged parent.
    /// Consumes this candidate's staging credential and no other.
    ///
    /// The refusal order is fixed and a caller may rely on it: `AttemptRevoked`
    /// first (whether or not the staging credential survives), then
    /// `NotFound("attempt")`, then `StagingExpired` if the credential is absent or
    /// belongs to another attempt, then `InvalidDocument` when the candidate
    /// disagrees with its resolved staged record, then `StaleBase` when the staged
    /// parent moved.
    async fn publish(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError>;

    /// Publish a related set. The refusal order is fixed: `AttemptRevoked`,
    /// `NotFound("attempt")`, `CapabilityUnavailable("knowledge.publish.atomic")`
    /// when `require_atomic` is unmet, an empty batch, then a per-candidate pass
    /// **in input order** that answers `StagingExpired` for a missing credential or
    /// Then visit candidates in input order, returning `StagingExpired` if the
    /// current candidate's credential is absent or belongs to another attempt, or
    /// `InvalidDocument` if its document, commit or version differs from the
    /// resolved record, advancing only when both checks pass. Only then: a repeated staging
    /// credential, a duplicate target under `require_atomic`, `StaleBase` for the
    /// first moved parent, an existing decision ref for this `operation_id`, the
    /// lineage id mismatch, and a lineage write failure. Every one of them
    /// precedes the decision ref.
    ///
    /// Publish a related set: one batch decision ref keyed by `operation_id`,
    /// then each head by its own compare-and-swap. A successful result names
    /// exactly one outcome per candidate, in input order, so an empty outcome
    /// list is never a commit. When `lineage` is `Some`, the lineage write is a
    /// precondition of the decision ref, enforced by the provider, and an
    /// `operation_id` that already decided a batch answers `AlreadyExists`
    /// before that write. The decision ref and every staging credential are
    /// retained after the call returns: settling the batch is the concrete
    /// store's obligation, not the seam's.
    async fn publish_batch(
        &self,
        operation_id: &str,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError>;

    /// Discard a staging set, then release the attempt. Order: an already revoked
    /// attempt answers `Ok(())` idempotently; an unknown attempt answers
    /// `NotFound("attempt")`; an attempt that already decided a batch answers
    /// `InvalidDocument("attempt decided a batch")` and loses no credential;
    /// otherwise the revocation marker is written before the staging set is
    /// removed.
    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError>;

    /// Read a lineage record by operation id; survives staging and batch-ref removal.
    async fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError>;

    /// Persist a lineage record. When `publish_batch` is given
    /// `lineage: Some(record)` it requires this to have succeeded before the batch
    /// decision ref exists. A decided operation id answers
    /// `AlreadyExists` and persists nothing — the guard precedes replay, so a
    /// record can never be attached to a decision that did not use it. For an
    /// undecided id, an identical record is idempotent and a different one
    /// answers `AlreadyExists`.
    async fn write_lineage(&self, record: &LineageRecord) -> Result<(), KnowledgeError>;

    /// Changes for one document, oldest first.
    async fn changes(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError>;

    /// Log between two versions, oldest first and inclusive of `to`. `from` must
    /// not be newer than `to`: a reversed range is `InvalidDocument`, and a
    /// version outside the chain is `NotFound`.
    async fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<ChangeEntry>, KnowledgeError>;

    /// Diff between two versions of one document.
    async fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<DocumentDiff, KnowledgeError>;
}

/// Deterministic compilation. Synchronous, pure: no I/O, no model, no clock.
pub trait Compiler: Send + Sync {
    /// The compiler version this implementation produces. Pinned into views.
    fn version(&self) -> &str;

    /// Compile bytes at `self.version()`. Never repairs: rule violations are
    /// returned in `Compilation.violations`; `Err` is reserved for
    /// `ProviderFailed`.
    fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError>;
}

// The compiler version is not a caller parameter: a view records `version()`,
// and a caller that needs another grammar version routes to the provider that
// holds that implementation. S1 ships no product `Compiler` (S2 does).

/// Read operations implemented by a provider rather than an empty projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadCapabilities {
    pub search: bool,
    pub hydrate: bool,
    pub anchored: bool,
    pub findings: bool,
}

/// The read binding. `ensure_view`, `search`, `hydrate`, `anchored` and `findings`
/// take a [`ReadScope`]; `revalidate` does not. The binding is trusted-only in
/// S1: it does not verify admission. `ReadScope` is a routing input, not a proof
/// of authorization — the S6 serve path admits every read before the binding
/// sees it, and a provider assembled without that boundary must enforce the
/// scope itself.
#[async_trait]
pub trait ReadBinding: Send + Sync {
    fn read_capabilities(&self) -> ReadCapabilities;

    /// Open the admitted version only if it is still the current head.
    /// A moved head answers `ViewStale`; a requested version ahead of head or a tombstone answers
    /// `NotFound`.
    async fn ensure_view(
        &self,
        scope: &ReadScope,
        version: &DocumentVersion,
    ) -> Result<CurrentView, KnowledgeError>;

    /// Re-read a view; `ViewStale` when its head or compiler version moved.
    async fn revalidate(&self, view: &CurrentView) -> Result<(), KnowledgeError>;

    /// Rank only the admitted versions, applying `limit` after restricting the set.
    async fn search(
        &self,
        scope: &ReadScope,
        candidates: &[DocumentVersion],
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError>;

    /// Rank only the admitted versions with an optional query embedding: `Some` ranks lexically
    /// plus by vector under that identity and `None` ranks lexically alone. A binding with no
    /// vector channel keeps the lexical ranking.
    async fn search_with_vector(
        &self,
        scope: &ReadScope,
        candidates: &[DocumentVersion],
        query: &str,
        _vector: Option<&VectorQuery>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        self.search(scope, candidates, query, limit).await
    }

    /// Hydrate a span by pinned handle. Never answers `ViewStale`.
    async fn hydrate(
        &self,
        scope: &ReadScope,
        handle: &SectionHandle,
    ) -> Result<HydratedSpan, KnowledgeError>;

    /// Entries anchored to a section.
    async fn anchored(
        &self,
        scope: &ReadScope,
        handle: &SectionHandle,
    ) -> Result<Vec<AnchoredEntry>, KnowledgeError>;

    /// Findings for exactly the admitted document version.
    async fn findings(
        &self,
        scope: &ReadScope,
        version: &DocumentVersion,
    ) -> Result<Vec<Finding>, KnowledgeError>;
}

/// A host authorization check for discovery or a pinned document version.
pub enum ReadTarget<'a> {
    Discovery,
    /// Check the exact version that the subsequent provider read will use.
    Version(&'a DocumentVersion),
}

/// The host re-derives the caller's live grant and the target's visibility.
#[async_trait]
pub trait ReadAdmission: Send + Sync {
    async fn admit(&self, scope: &ReadScope, target: ReadTarget<'_>) -> Result<(), KnowledgeError>;
    /// Construct the visible candidate set before any provider search.
    async fn candidates(&self, scope: &ReadScope) -> Result<Vec<DocumentVersion>, KnowledgeError>;
}

/// Admission boundary around a trusted provider. The host must also revalidate
/// admission in its release transaction; this wrapper is not a release fence.
pub struct AdmittedReadBinding<'a> {
    pub binding: &'a dyn ReadBinding,
    pub admission: &'a dyn ReadAdmission,
}

impl AdmittedReadBinding<'_> {
    async fn admit<'a>(
        &self,
        scope: Option<&'a ReadScope>,
        target: ReadTarget<'_>,
    ) -> Result<&'a ReadScope, KnowledgeError> {
        let scope =
            scope.ok_or_else(|| KnowledgeError::InvalidDocument("missing read scope".into()))?;
        self.admission.admit(scope, target).await?;
        Ok(scope)
    }

    pub async fn ensure_view(
        &self,
        scope: Option<&ReadScope>,
        version: &DocumentVersion,
    ) -> Result<CurrentView, KnowledgeError> {
        let scope = self.admit(scope, ReadTarget::Version(version)).await?;
        let view = self.binding.ensure_view(scope, version).await?;
        if view.document != version.document || view.head != version.version {
            return Err(KnowledgeError::ViewStale);
        }
        Ok(view)
    }

    pub async fn revalidate(
        &self,
        scope: Option<&ReadScope>,
        view: &CurrentView,
    ) -> Result<(), KnowledgeError> {
        let target = DocumentVersion {
            document: view.document.clone(),
            version: view.head,
        };
        self.admit(scope, ReadTarget::Version(&target)).await?;
        self.binding.revalidate(view).await
    }

    pub async fn search(
        &self,
        scope: Option<&ReadScope>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        self.search_with_vector(scope, query, None, limit).await
    }

    /// The admitted search with an optional query embedding: the same discovery, pinned candidate
    /// set, ranking and per-hit re-authorization as [`Self::search`], with the vector channel
    /// active when `vector` is `Some` and lexical-only when it is `None`.
    pub async fn search_with_vector(
        &self,
        scope: Option<&ReadScope>,
        query: &str,
        vector: Option<&VectorQuery>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        let scope = self.admit(scope, ReadTarget::Discovery).await?;
        let candidates = self.admission.candidates(scope).await?;
        let hits = self
            .binding
            .search_with_vector(scope, &candidates, query, vector, limit)
            .await?;
        // The ranking boundary re-derives the complete candidate set on live authority. A
        // candidate that lost its grant, collection or disclosure after the set was built may
        // have ranked, taken a limit slot or shaped the lexical statistics, and dropping its hit
        // below cannot restore what it displaced — so a set that moved refuses the page instead
        // of answering one shaped by it.
        if self.admission.candidates(scope).await? != candidates {
            return Err(KnowledgeError::ViewStale);
        }
        let mut visible = Vec::new();
        for hit in hits {
            let target = DocumentVersion {
                document: hit.handle.document.clone(),
                version: hit.handle.version,
            };
            if !candidates.contains(&target) {
                return Err(KnowledgeError::ProviderFailed(
                    "search returned an unadmitted candidate".into(),
                ));
            }
            match self
                .admission
                .admit(scope, ReadTarget::Version(&target))
                .await
            {
                Ok(()) => visible.push(hit),
                Err(KnowledgeError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(visible)
    }

    pub async fn hydrate(
        &self,
        scope: Option<&ReadScope>,
        handle: &SectionHandle,
    ) -> Result<HydratedSpan, KnowledgeError> {
        let target = DocumentVersion {
            document: handle.document.clone(),
            version: handle.version,
        };
        let scope = self.admit(scope, ReadTarget::Version(&target)).await?;
        self.binding.hydrate(scope, handle).await
    }

    pub async fn anchored(
        &self,
        scope: Option<&ReadScope>,
        handle: &SectionHandle,
    ) -> Result<Vec<AnchoredEntry>, KnowledgeError> {
        let target = DocumentVersion {
            document: handle.document.clone(),
            version: handle.version,
        };
        let scope = self.admit(scope, ReadTarget::Version(&target)).await?;
        self.binding.anchored(scope, handle).await
    }

    pub async fn findings(
        &self,
        scope: Option<&ReadScope>,
        version: &DocumentVersion,
    ) -> Result<Vec<Finding>, KnowledgeError> {
        let scope = self.admit(scope, ReadTarget::Version(version)).await?;
        let findings = self.binding.findings(scope, version).await?;
        if findings.iter().any(|finding| {
            finding.anchor.document != version.document || finding.anchor.version != version.version
        }) {
            return Err(KnowledgeError::ViewStale);
        }
        Ok(findings)
    }
}
