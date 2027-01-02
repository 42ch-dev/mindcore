//! Public source-document import: the Mind handle over the existing document gate.
//!
//! The handle composes, it does not write: each import builds the batch's declared document items
//! and hands them to [`crate::spoke::entry::batch::documents`] through the split the
//! authenticated port already holds, so validation, compare-and-swap, declarations and receipts are
//! the gate's own. There is no sequential fallback and no per-document retry that could turn one
//! gate decision into several.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::future::{poll_fn, Future};
use std::num::NonZeroUsize;
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Poll, Waker};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::spoke::entry::batch::{
    self, BatchIdentity, BatchReceipt, BatchState, CommittedIdentity, CommittedItem, DocumentItem,
    Family, MemoryItem,
};
use crate::spoke::entry::receipt::Receipt;
use crate::spoke::entry::split::{DOCUMENT_LABEL_INVALID, DOCUMENT_PREFIX, DOCUMENT_TYPE};
use crate::spoke::{MemoryStage, MindHistoryReads, MindKnowledgePort, ServedWriteReceipt};
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::SpaceId;
use mindcore_base::ir::{MemoryRepository, ReceiptKey, ReceiptRead, ReceiptState};
use mindcore_base::write_lint;
use mindcore_spi::knowledge::{DocumentRef, DocumentVersion};
use mindcore_spi::{
    compose_ingest_review_judge_criteria, evaluate_ingest_review_judge, validate_judge_response,
    HostServices, IngestReviewJudgeOutcome, Judge, JudgeProvenance, JudgeRequest, JudgeThresholds,
    PolicyDecision, PolicyHook, Reasoner, SettlementDraft, SpiError,
};
use mindcore_sqlite::ingest::{
    self, ChunkCheckpoint, IngestRun, ProposalRow, RunKey, StartOutcome, STATE_COMMITTED,
    STATE_COMPLETED, STATE_DECLARED, STATE_FAILED, STATE_PARTIAL, STATE_PENDING, STATE_REJECTED,
};
use mindcore_sqlite::{ConnectionHandle, SqliteMemoryRepository, TenantDb, TransactionGuard};
use spoke_operations::{jcs_sha256_hex, spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::memory_candidates_review_request::Decision;
use spoke_schemas::{KnowledgeEntry, MemoryCandidate, Scope};

use crate::Mind;

use self::methodology::{
    Methodology, ReviewAction, ReviewedClaim, ValidatedAnchor, ValidatedClaim,
};

pub use mindcore_sqlite::ingest::IngestChunk;

pub mod methodology;
pub mod perspective;

mod production;
mod production_judgment;
mod production_report;
mod production_step;
#[cfg(test)]
mod production_step_tests;
pub use production_step::{
    DocumentProgress, DocumentProgressState, IngestRole, IngestRunSummary, IngestStatusView,
    IngestStep, ProductionImportStart, ProductionPinsStart, ProductionStart, RoleReply,
    RoleRequest, RunContributions, SourcePin,
};
#[cfg(test)]
mod production_tests;

/// One UTF-8 source document to admit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDocument {
    /// The gate's reserved document id; must start with `spec.`.
    pub entry_id: String,
    /// The exact UTF-8 source text; `read_document` restores it byte for byte.
    pub bytes: String,
}

/// One source as the new contract takes it: its exact UTF-8 bytes and an optional relative display
/// path, which rides in the source anchor instead of the entry id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDocumentInput {
    pub bytes: String,
    pub path: Option<String>,
}

/// The content identity one source's exact bytes give the document gate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceIdentity {
    /// The gate's reserved document id: [`DOCUMENT_PREFIX`] and the digest prefix below.
    pub entry_id: String,
    /// Lowercase BLAKE3 of the exact UTF-8 source bytes.
    pub digest: String,
}

/// One source's content identity with the two dispositions a caller acts on: whether this Mind
/// holds a live document for that content, and whether a finished perspective run settled it in
/// full. The pure identity above derives from bytes alone; only this projection knows storage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceIdentityView {
    pub entry_id: String,
    pub digest: String,
    pub present: bool,
    pub analyzed: bool,
}

/// The digest hex characters an entry id carries. The store caps an entry id at 64 bytes and the
/// reserved label takes five, so the id keeps the leading 128 bits of the digest, the prefix
/// length this repository's other content identities use.
const SOURCE_ENTRY_DIGEST_HEX: usize = 32;

/// Derive one source's entry id and digest from its exact bytes: equal bytes answer one identity,
/// so changed bytes are a new document and an unchanged one can only be created once.
#[must_use]
pub fn source_identity(bytes: &str) -> SourceIdentity {
    let digest = blake3::hash(bytes.as_bytes()).to_hex().to_string();
    SourceIdentity {
        entry_id: format!("{DOCUMENT_PREFIX}{}", &digest[..SOURCE_ENTRY_DIGEST_HEX]),
        digest,
    }
}

/// One document batch: the caller's identity and the sources it declares.
///
/// An import is **create-only**. Every item is written with no expected base, so a batch can only
/// create a version: an `entry_id` that already exists refuses and keeps its version. A new
/// `correction_round` changes the request identity, never the version fence — it cannot replace an
/// occupied id. To replay a source, resend the original [`batch_id`](Self::batch_id),
/// [`correction_round`](Self::correction_round) and bytes; to change one, choose an id nothing has
/// occupied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentImport {
    pub batch_id: String,
    pub correction_round: u32,
    pub documents: Vec<SourceDocument>,
}

/// One document version an import committed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmittedDocument {
    pub entry_id: String,
    pub version: u64,
    pub commit: String,
    /// Lowercase BLAKE3 of the exact admitted bytes.
    pub digest: String,
}

/// What one import answered: the gate's operation identity and receipt, and the committed
/// documents in declared order. A receipt that did not commit answers no document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentImportResult {
    pub request_id: String,
    pub request_digest: String,
    pub receipt: BatchReceipt,
    pub documents: Vec<AdmittedDocument>,
}

/// What the new path-aware import answers: the gate's unchanged result and the gate's own
/// fresh-versus-retained verdict. `replayed` is true exactly when a terminal receipt already stood
/// for this request when the call arrived, so this call replayed it instead of publishing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceImportResult {
    pub result: DocumentImportResult,
    pub replayed: bool,
}

/// One pinned source version, read back byte-faithfully.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDocumentBytes {
    pub entry_id: String,
    pub version: u64,
    pub bytes: String,
}

/// One pinned source version with the display path its document declared: the read surface
/// [`Mind::read_source`] answers, and the source of a `SourceDocumentView` projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDocumentView {
    pub entry_id: String,
    pub version: u64,
    pub bytes: String,
    /// The first admitted relative path this document declared, or `None` for a pathless document.
    pub path: Option<String>,
}

/// One role's immutable binding: the implementation the run names, under its binding id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleBindingDescriptor {
    pub binding_id: String,
    pub implementation: String,
}

/// The settlement policy the run fixes. s01 stores it and resolves no policy hook.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDescriptor {
    pub policy_id: String,
    pub mode: String,
}

/// One source document a run's manifest fixes, at the version it reads from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestSource {
    pub document_id: String,
    pub version: u64,
    /// Lowercase BLAKE3 of the pinned version's exact source bytes.
    pub digest: String,
}

/// The immutable input one run fixes before any work: its import identity, intent, methodology,
/// both role bindings, settlement policy, concurrency bound and the exact source versions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestManifest {
    /// The document gate request the sources came from, and the digest it declared.
    pub request_id: String,
    pub request_digest: String,
    pub intent: String,
    pub subject_id: String,
    pub methodology_version: String,
    pub extractor: RoleBindingDescriptor,
    pub reviewer: RoleBindingDescriptor,
    pub settlement_policy: PolicyDescriptor,
    pub concurrency: usize,
    /// The chunking scheme the run's spans were produced under.
    pub chunk_version: String,
    /// The prompt generation the run's role replies were produced under. A manifest written
    /// before this field existed carries generation 1, and generation 1 is omitted from the JSON,
    /// so those manifests keep their exact bytes and digest.
    #[serde(
        default = "prompt_version_v1",
        skip_serializing_if = "is_prompt_version_v1"
    )]
    pub prompt_version: u64,
    pub sources: Vec<IngestSource>,
}

/// The prompt generation a manifest written before `prompt_version` existed was produced under.
const V1_PROMPT_VERSION: u64 = 1;

fn prompt_version_v1() -> u64 {
    V1_PROMPT_VERSION
}

fn is_prompt_version_v1(version: &u64) -> bool {
    *version == V1_PROMPT_VERSION
}

/// One production run to journal over documents an import already committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartIngest {
    pub run_id: String,
    pub import: DocumentImportResult,
    pub intent: String,
    pub methodology_version: String,
    pub subject_id: String,
    pub extractor: RoleBindingDescriptor,
    pub reviewer: RoleBindingDescriptor,
    pub settlement_policy: PolicyDescriptor,
    pub concurrency: NonZeroUsize,
}

/// The production report a finished run carries. s01 never wrote one; every field here is read
/// back from the journal that produced it, never from a provider's answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestReport {
    pub run_id: String,
    /// The built-in methodology and prompt generation every role reply was validated under.
    pub methodology: Methodology,
    /// The Mind's collection the settled records belong to.
    pub collection: String,
    pub extractor: RoleBindingDescriptor,
    pub reviewer: RoleBindingDescriptor,
    pub settlement_policy: PolicyDescriptor,
    pub concurrency: usize,
    /// The exact source versions the run read.
    pub sources: Vec<IngestSource>,
    /// Every chunk's recovery state.
    pub chunks: Vec<IngestChunkReport>,
    /// Every proposal's outcome, in chunk ordinal then claim index order.
    pub proposals: Vec<IngestProposalReport>,
}

/// One chunk's recovery state and the digests of its durable role replies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestChunkReport {
    pub chunk_id: String,
    pub document_id: String,
    pub version: u64,
    pub ordinal: u32,
    pub byte_start: u64,
    pub byte_end: u64,
    /// Lowercase BLAKE3 of the chunk's own bytes.
    pub digest: String,
    pub state: String,
    pub extractor_digest: Option<String>,
    pub reviewer_digest: Option<String>,
    /// Why this chunk ended without a record, when it did.
    pub reason: Option<String>,
}

/// What became of one proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalOutcome {
    /// A record was committed.
    Committed,
    /// Nothing was recorded: the reviewer, the policy or a duplicate check refused it.
    Rejected,
    /// A human decision or an uncertain settlement holds it.
    Pending,
    /// Role, validation or settlement work failed.
    Failed,
}

/// One proposal's complete account: its source anchor, both role digests, the reviewer's decision
/// and the outcome settlement reached, or why it reached none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestProposalReport {
    pub proposal_id: String,
    pub chunk_id: String,
    /// The claim's position in the extractor reply.
    pub index: u32,
    pub kind: String,
    pub text: String,
    pub anchor: ValidatedAnchor,
    pub extractor_digest: String,
    /// The reviewer's output digest; `None` when no reviewer output exists.
    pub reviewer_digest: Option<String>,
    /// The reviewer's decision; `None` when no reviewer output exists.
    pub action: Option<ReviewAction>,
    /// The reviewer's stated reason; `None` when no reviewer output exists.
    pub reason: Option<String>,
    pub outcome: ProposalOutcome,
    /// The policy, duplicate, provider or settlement detail behind the outcome.
    pub detail: Option<String>,
    /// The candidate a capture staged, when one exists.
    pub candidate_id: Option<String>,
    /// The records a settled review committed.
    pub record_ids: Vec<String>,
}

/// One role's bound implementation, paired with the descriptor the run must have recorded.
#[derive(Clone)]
pub struct ProviderBinding {
    pub descriptor: RoleBindingDescriptor,
    pub reasoner: Arc<dyn Reasoner>,
}

/// The settlement policy a run fixes, paired with the hook that evaluates it.
#[derive(Clone)]
pub struct PolicyBinding {
    pub descriptor: PolicyDescriptor,
    pub hook: Arc<dyn PolicyHook>,
}

/// One run's collaborators: the extractor and reviewer reasoners and the settlement policy.
#[derive(Clone)]
pub struct IngestProviders {
    pub extractor: ProviderBinding,
    pub reviewer: ProviderBinding,
    pub policy: PolicyBinding,
}

/// One run's journaled state: the immutable manifest, its chunks in ordinal order, the run state
/// and the report a finished run carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestStatus {
    pub manifest: IngestManifest,
    pub chunks: Vec<IngestChunk>,
    pub state: String,
    pub report: Option<IngestReport>,
}

impl Mind {
    /// Import UTF-8 source documents into this Mind through the existing document gate.
    ///
    /// Each source is wrapped in the canonical source envelope described by [`SourceDocument`],
    /// and the batch is validated and declared before the gate's one decision point: an invalid
    /// batch publishes nothing, and a replay of the same identity and bytes resolves from the same
    /// receipt. A handle opened without the authenticated composition, or one whose live grant is
    /// gone, refuses before any request byte is interpreted.
    pub async fn import_documents(
        &self,
        import: &DocumentImport,
    ) -> SpokeResult<DocumentImportResult> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let sources: Vec<DeclaredSource<'_>> = import
            .documents
            .iter()
            .map(DeclaredSource::of_document)
            .collect();
        match self
            .import_declared(&import.batch_id, import.correction_round, &sources, &[])
            .await
        {
            SpokeResult::Ok((result, _)) => SpokeResult::Ok(result),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Import the new contract's path-carrying sources through the same document gate.
    ///
    /// The library derives each source's entry id and digest from its exact bytes, so equal bytes
    /// answer one document, and a path, when present, is written into the source anchor as a
    /// display location rather than into the entry id. The caller's key is the batch identity;
    /// resending the same key, bytes and declared path replays the retained receipt.
    pub async fn import_source_documents(
        &self,
        batch_id: &str,
        documents: &[SourceDocumentInput],
    ) -> SpokeResult<SourceImportResult> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        // Equal bytes declared twice are one document, not a batch that refuses its own duplicate
        // item id: the first declared source is admitted, and the later copies are aliases of it,
        // so the first declared path is the one the document keeps. Sources compare on their full
        // digest, the identity the store and the replay rule both use.
        let mut seen = BTreeSet::new();
        let mut sources = Vec::with_capacity(documents.len());
        // A duplicate the content dedupe leaves out is still a declaration the caller made: the
        // import checks every declared path, so an invalid one on an alias refuses instead of
        // being dropped with the alias.
        let mut aliases: Vec<Option<&str>> = Vec::new();
        for document in documents {
            let source = DeclaredSource::of_input(document);
            if seen.insert(source.digest.clone()) {
                sources.push(source);
            } else {
                aliases.push(source.path);
            }
        }
        match self.import_declared(batch_id, 0, &sources, &aliases).await {
            SpokeResult::Ok((result, replayed)) => {
                SpokeResult::Ok(SourceImportResult { result, replayed })
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Import through the document gate and return the retained display paths in committed order.
    ///
    /// The gate binds the exact source bytes to each commit. A one-version history log checks
    /// disclosure and the commit without loading its blob, even when the head has since moved.
    /// `OUTCOME_UNCERTAIN` with reason `IMPORT_COMMITTED_PATHS_UNAVAILABLE` means the gate
    /// committed but the paths could not be verified. Replay the same batch under the same key
    /// once read access is available; no document or path is disclosed by that refusal.
    pub async fn import_source_documents_with_paths(
        &self,
        batch_id: &str,
        documents: &[SourceDocumentInput],
    ) -> SpokeResult<(SourceImportResult, Vec<Option<String>>)> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let (reads, scope) = match self.source_history() {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let Some(principal) = self.authenticated_principal() else {
            return refuse();
        };
        // Batch admission checks both read and write grants before publication.
        let imported = match self.import_source_documents(batch_id, documents).await {
            SpokeResult::Ok(imported) => imported,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut paths = Vec::with_capacity(imported.result.documents.len());
        for document in &imported.result.documents {
            let pin = DocumentVersion {
                document: DocumentRef {
                    collection: self.row().knowledge.collection.clone(),
                    entry_id: document.entry_id.clone(),
                },
                version: document.version,
            };
            let SpokeResult::Ok(log) = reads.log(principal, &scope, &pin, &pin).await else {
                return import_paths_unavailable();
            };
            if !matches!(log.as_slice(), [change] if !change.deleted && change.commit.0 == document.commit)
            {
                return import_paths_unavailable();
            }
            let SpokeResult::Ok(entry) = self.knowledge_get(&document.entry_id, None).await else {
                return import_paths_unavailable();
            };
            paths.push(declared_path(&entry));
        }
        SpokeResult::Ok((imported, paths))
    }

    /// One source's content identity and the two dispositions a caller decides on, in declared
    /// order: whether this Mind already holds a live document for the content, and whether a
    /// finished perspective run settled it in full.
    ///
    /// The projection is caller-authorized and Mind-scoped: the caller's live `knowledge_read`
    /// grant is read before any row, the answer is limited to this Mind's registered collection
    /// and each document's own disclosure record, and a source this caller cannot see answers
    /// `present: false` rather than an error. The analysis bit is answered only for a source that
    /// is already present in that caller-scoped answer: hidden and absent content both answer
    /// `false`/`false`, and a hidden candidate never reaches the journal read. For a document the
    /// caller may see, `analyzed` is document-level — a finished perspective run whose manifest
    /// pinned exactly these bytes and whose every chunk settled — and never names a run or another
    /// requester. A merely present, partly settled or differently pinned source answers `false`.
    /// Each half of the batch is one bounded query, never one per source. The caller's live
    /// `knowledge_read` grant is read before the batch shape decides anything, so an empty batch
    /// answers an authorized caller with an empty list and a revoked caller with the one fixed
    /// refusal, exactly like every other read of this handle.
    pub async fn source_identities(
        &self,
        documents: &[SourceDocumentInput],
    ) -> SpokeResult<Vec<SourceIdentityView>> {
        let Some(port) = self.knowledge_port() else {
            return refuse();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let (authority, principal) = match port.read_context(&scope).await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // An empty batch is still a read: the grant above is the authority, and the empty answer
        // runs no presence or journal query.
        if documents.is_empty() {
            return SpokeResult::Ok(Vec::new());
        }
        let identities: Vec<SourceIdentity> = documents
            .iter()
            .map(|document| source_identity(&document.bytes))
            .collect();
        let present = match self
            .present_sources(&authority, &principal, &scope, &identities)
            .await
        {
            SpokeResult::Ok(present) => present,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The disclosure boundary is enforced before the journal read: only a source this caller
        // can currently see may reveal its settled analysis, and a hidden or absent candidate
        // costs no journal work and can never answer `analyzed: true`.
        let pins: Vec<ingest::SourcePin<'_>> = identities
            .iter()
            .filter(|identity| present.contains(&identity.entry_id))
            .map(|identity| ingest::SourcePin {
                document_id: identity.entry_id.as_str(),
                digest: identity.digest.as_str(),
            })
            .collect();
        let analyzed: BTreeSet<String> = if pins.is_empty() {
            BTreeSet::new()
        } else {
            match ingest::analyzed_sources(
                &authority.connection,
                &scope.scope_id,
                ingest::PERSPECTIVE_METHODOLOGY_VERSION,
                &pins,
            )
            .await
            {
                SpokeResult::Ok(analyzed) => analyzed,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        SpokeResult::Ok(
            identities
                .into_iter()
                .map(|identity| {
                    let present = present.contains(&identity.entry_id);
                    SourceIdentityView {
                        // Defense in depth: the filtered query already answers nothing for a
                        // hidden source, and the composed bit repeats the gate.
                        analyzed: present && analyzed.contains(&identity.entry_id),
                        present,
                        entry_id: identity.entry_id,
                        digest: identity.digest,
                    }
                })
                .collect(),
        )
    }

    /// The requested sources this Mind's registered collection holds as a live, disclosed
    /// document. One transaction and one id batch: no per-source read, and no error for a source
    /// this caller cannot see.
    async fn present_sources(
        &self,
        authority: &TenantDb,
        principal: &str,
        scope: &Scope,
        identities: &[SourceIdentity],
    ) -> SpokeResult<BTreeSet<String>> {
        let collection = self.row().knowledge.collection.as_str();
        let mut lease = match authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return crate::mind::retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(guard) => guard,
            Err(error) => {
                return crate::mind::retryable_internal(format!(
                    "knowledge read transaction could not begin: {error}"
                ))
            }
        };
        let collections =
            match mindcore_sqlite::admitted_collections_in(&mut guard, &scope.scope_id).await {
                SpokeResult::Ok(collections) => collections,
                SpokeResult::Reject(reject) => {
                    let _ = guard.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
        let present = if collections.iter().any(|admitted| admitted == collection) {
            let ids: Vec<&str> = identities
                .iter()
                .map(|identity| identity.entry_id.as_str())
                .collect();
            match mindcore_sqlite::disclosed_entries_in(&mut guard, collection, &ids, principal)
                .await
            {
                SpokeResult::Ok(present) => present,
                SpokeResult::Reject(reject) => {
                    let _ = guard.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            }
        } else {
            BTreeSet::new()
        };
        let _ = guard.rollback().await;
        SpokeResult::Ok(present)
    }

    /// How many documents this caller may currently see in this Mind's registered collection,
    /// without an analysis and without listing or reading one.
    ///
    /// This is the answer that tells a Mind holding no material from a Mind whose material is
    /// imported but not yet analyzed: [`Self::knowledge_list`] lists ordinary knowledge only, and
    /// no run, receipt or history carries it before a first run. The scope and disclosure boundary
    /// are [`Self::read_source`]'s — the caller's live `knowledge_read` grant is read before any
    /// row, the answer is limited to this Mind's registered collection, and each document is
    /// counted only through its own disclosure record. One committed row is one document: a
    /// version, a replay or a path alias counts once, and an ordinary knowledge entry is not a
    /// document. One aggregate, so no source body is loaded and nothing is written.
    ///
    /// A handle opened without the authenticated composition, or one whose last covering grant is
    /// gone, refuses `NOT_AUTHORIZED` — an unreadable set is never answered as an empty one.
    pub async fn document_count(&self) -> SpokeResult<u64> {
        let Some(port) = self.knowledge_port() else {
            return refuse();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let (authority, principal) = match port.read_context(&scope).await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = self.row().knowledge.collection.as_str();
        let mut lease = match authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return crate::mind::retryable_internal("mind storage is unavailable"),
        };
        let mut guard = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(guard) => guard,
            Err(error) => {
                return crate::mind::retryable_internal(format!(
                    "the document count transaction could not begin: {error}"
                ))
            }
        };
        let collections =
            match mindcore_sqlite::admitted_collections_in(&mut guard, &scope.scope_id).await {
                SpokeResult::Ok(collections) => collections,
                SpokeResult::Reject(reject) => {
                    let _ = guard.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
        let counted = if collections.iter().any(|admitted| admitted == collection) {
            mindcore_sqlite::document_count_in(&mut guard, collection, &principal).await
        } else {
            SpokeResult::Ok(0)
        };
        let _ = guard.rollback().await;
        counted
    }

    /// One import over sources the gate's items already describe: the current encoding, the
    /// recorded-digest probe and the legacy re-encoding it may need, then one decision point.
    async fn import_declared(
        &self,
        batch_id: &str,
        correction_round: u32,
        sources: &[DeclaredSource<'_>],
        aliases: &[Option<&str>],
    ) -> SpokeResult<(DocumentImportResult, bool)> {
        let Some(port) = self.knowledge_port() else {
            return refuse();
        };
        let Some(split) = self.documents_split() else {
            return refuse();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The live grant is read before any byte of the request is interpreted, so a revoked
        // caller gets the one fixed refusal for valid and malformed input alike.
        if let SpokeResult::Reject(reject) = port.batch_context(&scope).await {
            return SpokeResult::Reject(reject);
        }
        // A duplicate the content dedupe left out is a declaration too: its display path is the
        // caller's own claim, refused here before any item is declared or written.
        for path in aliases {
            if let SpokeResult::Reject(reject) = validate_source_path(*path) {
                return SpokeResult::Reject(reject);
            }
        }
        for source in sources {
            let violations = write_lint::lint_document(source.bytes);
            if !violations.is_empty() {
                return crate::mind::write_lint_failed(violations);
            }
        }
        let mut items = match declared_items(sources, EnvelopeFormat::Current) {
            SpokeResult::Ok(items) => items,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let identity = BatchIdentity {
            batch_id: batch_id.to_owned(),
            family: Family::Documents,
            correction_round,
        };
        // The current encoding is declared once here so its digest can be compared with the
        // recorded one. The recorded-digest probe always runs; only the legacy re-encoding is
        // conditional. A declaration recorded before this build wrote version 2 binds the version
        // 1 envelope, and its digest covers those bytes: when the identity is already bound and
        // the current encoding does not reproduce its digest, re-encode the same sources in the
        // legacy envelope and replay only if that encoding is exactly the recorded digest.
        // Unchanged bytes then reach the retained receipt, while changed bytes still conflict
        // instead of redefining the identity.
        let declared = match batch::declare_document_batch(&scope, &identity, &items, None) {
            SpokeResult::Ok(declared) => declared,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let recorded = match split.recorded_request_digest(&scope, &identity).await {
            SpokeResult::Ok(recorded) => recorded,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let Some(recorded) = recorded {
            if declared.request_digest() != recorded.as_str() {
                let legacy = match declared_items(sources, EnvelopeFormat::Legacy) {
                    SpokeResult::Ok(items) => items,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                let legacy_declared =
                    match batch::declare_document_batch(&scope, &identity, &legacy, None) {
                        SpokeResult::Ok(declared) => declared,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                if legacy_declared.request_digest() == recorded.as_str() {
                    items = legacy;
                }
            }
        }
        // The chosen encoding runs through the facade that derives its declaration from these
        // items, so the gate always binds a declaration the items actually describe. The returned
        // digest is the operation digest the receipt was written under.
        let (receipt, request_digest, replayed) =
            match batch::documents_with_admission(split, &scope, &identity, &items, None).await {
                SpokeResult::Ok(bound) => bound,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        let documents = if receipt.state == BatchState::Committed {
            match admitted(&receipt, sources) {
                SpokeResult::Ok(documents) => documents,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        } else {
            Vec::new()
        };
        let request_id = match identity.request_id(scope.scope_id.as_str(), "") {
            SpokeResult::Ok(request_id) => request_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok((
            DocumentImportResult {
                request_id,
                request_digest,
                receipt,
                documents,
            },
            replayed,
        ))
    }

    /// Read one pinned version of a source document in this Mind's registered collection.
    ///
    /// The read re-admits the caller through the existing scoped history face and restores the
    /// exact original bytes from the canonical source envelope. It accepts no collection, owner or
    /// raw store handle, and it answers exactly the version this crate always answered.
    pub async fn read_document(
        &self,
        entry_id: &str,
        version: u64,
    ) -> SpokeResult<SourceDocumentBytes> {
        let (version, bytes) = match self.pinned_source(entry_id, version).await {
            SpokeResult::Ok(source) => source,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(SourceDocumentBytes {
            entry_id: entry_id.to_owned(),
            version,
            bytes,
        })
    }

    /// Read one pinned version of a source document with the display path its document declared.
    ///
    /// The path is answered from the document's own metadata row, so it survives reopening before
    /// any run, and only when the pinned bytes are the content the entry id derives from. The read
    /// re-admits the caller exactly as [`Self::read_document`] does: no path is answered without
    /// the history admission the bytes already require.
    pub async fn read_source(
        &self,
        entry_id: &str,
        version: u64,
    ) -> SpokeResult<SourceDocumentView> {
        self.read_source_at(entry_id, Some(version)).await
    }

    /// Read one source version, or the current one when the caller names none.
    ///
    /// A named version is the pinned read exactly as [`Self::read_source`] answers it. Without a
    /// version the authorized head is resolved first — the real head under the same admission and
    /// disclosure, never a guessed or remembered version — and that resolved version then takes
    /// the same pinned path and byte-integrity checks. A missing or tombstoned head is the one
    /// absence, and another caller or Mind cannot resolve it at all.
    pub async fn read_source_at(
        &self,
        entry_id: &str,
        version: Option<u64>,
    ) -> SpokeResult<SourceDocumentView> {
        let version = match version {
            Some(version) => version,
            None => match self.current_source_version(entry_id).await {
                SpokeResult::Ok(version) => version,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
        };
        let (version, bytes) = match self.pinned_source(entry_id, version).await {
            SpokeResult::Ok(source) => source,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let path = self.declared_source_path(entry_id, &bytes).await;
        SpokeResult::Ok(SourceDocumentView {
            entry_id: entry_id.to_owned(),
            version,
            bytes,
            path,
        })
    }

    fn source_history(&self) -> SpokeResult<(MindHistoryReads, Scope)> {
        let Some(port) = self.knowledge_port() else {
            return refuse();
        };
        let Some(repos) = port.repos() else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the knowledge port was built over a document store of another authority root",
                None,
            );
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let reads = MindHistoryReads::new(Arc::clone(port.authorities()), Arc::clone(repos));
        SpokeResult::Ok((reads, scope))
    }

    /// The document's current authorized head version, resolved through the same history
    /// admission and disclosure a pinned read uses.
    async fn current_source_version(&self, entry_id: &str) -> SpokeResult<u64> {
        let (reads, scope) = match self.source_history() {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let document = DocumentRef {
            collection: self.row().knowledge.collection.clone(),
            entry_id: entry_id.to_owned(),
        };
        reads.current_scoped(&scope, &document).await
    }

    /// The admitted pinned read both source surfaces share: the caller's admission, the disclosed
    /// history revision and the exact original bytes.
    async fn pinned_source(&self, entry_id: &str, version: u64) -> SpokeResult<(u64, String)> {
        let (reads, scope) = match self.source_history() {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let document = DocumentRef {
            collection: self.row().knowledge.collection.clone(),
            entry_id: entry_id.to_owned(),
        };
        let revision = match reads.history_scoped(&scope, &document, version).await {
            SpokeResult::Ok(revision) => revision,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let document = match String::from_utf8(revision.bytes) {
            Ok(document) => document,
            Err(_) => return corrupt_envelope(),
        };
        match restore_source(entry_id, &document) {
            SpokeResult::Ok(bytes) => SpokeResult::Ok((revision.version.version, bytes)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The display path this Mind recorded for one pinned version, or `None` for a pathless or
    /// legacy document.
    ///
    /// The row is the document's own metadata record, written by the publish that admitted it and
    /// create-only afterwards, so a replay, an alias or a later version cannot rewrite the first
    /// admitted path. A pinned version answers the path only when its bytes are the content the
    /// entry id derives from: a version whose bytes moved under a legacy id would otherwise borrow
    /// the path of the document that id once named. The caller has already been admitted to the
    /// document by the history read, and a row the read cannot reach answers no path rather than
    /// failing the bytes it was admitted to.
    async fn declared_source_path(&self, entry_id: &str, bytes: &str) -> Option<String> {
        if source_identity(bytes).entry_id != entry_id {
            return None;
        }
        let entry = match self.knowledge_get(entry_id, None).await {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(_) => return None,
        };
        declared_path(&entry)
    }

    /// Start one production run over documents an import already committed.
    ///
    /// The run is journaled only after the existing gate receipt is re-read, that receipt's
    /// **complete ordered** committed outcome list matches the import's declared sources one for
    /// one, and every pinned version is read back with a matching digest. A missing, changed,
    /// incomplete or uncertain receipt, or a shortened, reordered, extended or retargeted
    /// projection of the same receipt, refuses before any row is written. Repeating a run id with
    /// the same manifest answers the journaled run; a different manifest answers
    /// `IDEMPOTENCY_CONFLICT` without changing it.
    ///
    /// A run is seeded from exactly one wholly committed receipt. A terminal partial import cannot
    /// seed a run over its published subset, and two imports cannot be merged into one run.
    ///
    /// Once journaled, the run executes: every chunk without a durable role checkpoint is
    /// extracted and reviewed outside any storage transaction, then its accepted and revised
    /// claims settle one at a time through the existing capture and review boundaries. The answer
    /// is the returned run with its persisted report, which accounts for every chunk and proposal
    /// whether it committed, was rejected, was held or failed.
    pub async fn start_ingest(&self, request: &StartIngest) -> SpokeResult<IngestStatus> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        // The live grant is read before any part of the request is interpreted, so a denied caller
        // gets the one fixed refusal whatever it asked for.
        let (port, authority, requester, scope) = match self.ingest_authority().await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = validate_run_id(&request.run_id) {
            return SpokeResult::Reject(reject);
        }
        if !methodology::is_supported(&request.methodology_version) {
            return invalid(format!(
                "methodology {} is not served by this runtime",
                request.methodology_version
            ));
        }
        if let SpokeResult::Reject(reject) = validate_concurrency(request.concurrency.get()) {
            return SpokeResult::Reject(reject);
        }
        let sources = match self.verified_sources(&port, &scope, &request.import).await {
            SpokeResult::Ok(sources) => sources,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let manifest = manifest_of(request, &sources);
        let manifest_value = match serde_json::to_value(&manifest) {
            Ok(value) => value,
            Err(_) => return internal("the ingest manifest is not representable"),
        };
        let manifest_digest = match jcs_sha256_hex(&manifest_value) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let chunks = match chunk_sources(&sources, CHUNK_VERSION) {
            SpokeResult::Ok(chunks) => chunks,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let outcome = ingest::start(
            &authority.connection,
            &scope.scope_id,
            &requester,
            &request.run_id,
            &manifest_value,
            &manifest_digest,
            chunks,
        )
        .await;
        match outcome {
            SpokeResult::Ok(StartOutcome::Created(run) | StartOutcome::Existing(run)) => {
                self.advance(&authority, &scope, &requester, run).await
            }
            SpokeResult::Ok(StartOutcome::Conflict) => spoke_reject(
                SpokeRejectCode::IdempotencyConflict,
                format!(
                    "ingest run {} is journaled under a different manifest",
                    request.run_id
                ),
                None,
            ),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// One run's journaled state, read only from this caller's rows. Another requester's run id
    /// answers the same not-found a never-seen id answers.
    pub async fn ingest_status(&self, run_id: &str) -> SpokeResult<IngestStatus> {
        let (_, authority, requester, scope) = match self.ingest_authority().await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = validate_run_id(run_id) {
            return SpokeResult::Reject(reject);
        }
        match ingest::status(&authority.connection, &scope.scope_id, &requester, run_id).await {
            SpokeResult::Ok(Some(run)) => status_of(run),
            SpokeResult::Ok(None) => run_not_found(run_id),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Resume one journaled run: the journal is never evidence, so the receipt its manifest names
    /// is re-read and must still commit exactly the manifest's ordered sources, and every pinned
    /// version is read back with a matching digest. Then the run continues the work its checkpoints
    /// have not finished; a completed role checkpoint is revalidated, never called again.
    ///
    /// A run with nothing left to do — every chunk settled, terminally failed, held for a human or
    /// rejected, and no retryable work — answers its journal unchanged without binding a provider.
    /// One that ended without writing its report persists it from the journal, likewise without a
    /// provider: the report is the only missing part of a terminal run.
    pub async fn resume_ingest(&self, run_id: &str) -> SpokeResult<IngestStatus> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let (port, authority, requester, scope) = match self.ingest_authority().await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = validate_run_id(run_id) {
            return SpokeResult::Reject(reject);
        }
        let run = match ingest::status(&authority.connection, &scope.scope_id, &requester, run_id)
            .await
        {
            SpokeResult::Ok(Some(run)) => run,
            SpokeResult::Ok(None) => return run_not_found(run_id),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let manifest = match parse_manifest(run.manifest.clone()) {
            SpokeResult::Ok(manifest) => manifest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let receipt = match port
            .write_receipt(&scope, &manifest.request_id, Some(&manifest.request_digest))
            .await
        {
            SpokeResult::Ok(receipt) => receipt,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = receipt_covers(
            &receipt,
            manifest
                .sources
                .iter()
                .map(|source| (source.document_id.as_str(), source.version)),
        ) {
            return SpokeResult::Reject(reject);
        }
        self.advance(&authority, &scope, &requester, run).await
    }

    /// The port, tenant authority, requester and scope every ingest journal operation resolves
    /// before it reads a row. The live grant is read first, so a revoked caller never learns
    /// whether a run exists.
    async fn ingest_authority(
        &self,
    ) -> SpokeResult<(Arc<MindKnowledgePort>, Arc<TenantDb>, String, Scope)> {
        let Some(port) = self.knowledge_port() else {
            return refuse();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match port.batch_context(&scope).await {
            SpokeResult::Ok((authority, requester)) => {
                SpokeResult::Ok((Arc::clone(port), authority, requester, scope))
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The import's committed sources, each one read back at its pinned version with a matching
    /// digest. The receipt is resolved before any document is read, and no source the receipt does
    /// not name as committed is admitted.
    async fn verified_sources(
        &self,
        port: &MindKnowledgePort,
        scope: &Scope,
        import: &DocumentImportResult,
    ) -> SpokeResult<Vec<VerifiedSource>> {
        if import.documents.is_empty() {
            return invalid("an ingest run needs at least one source document");
        }
        // One pinned identity is one journaled document: admitting it twice would journal the same
        // byte spans twice under different ordinals. One document is also pinned at one version
        // only, because chunks are read by document id: two versions of one id would silently
        // journal one version's bytes for the other's spans.
        let mut pinned = BTreeSet::new();
        let mut versions: BTreeMap<&str, u64> = BTreeMap::new();
        for document in &import.documents {
            if !pinned.insert((document.entry_id.as_str(), document.version)) {
                return invalid(format!(
                    "the import names document {} at version {} more than once",
                    document.entry_id, document.version
                ));
            }
            if let Some(first) = versions.insert(document.entry_id.as_str(), document.version) {
                return invalid(format!(
                    "the import names document {} at versions {first} and {}; a run pins one \
                     version per document",
                    document.entry_id, document.version
                ));
            }
        }
        let receipt = match port
            .write_receipt(scope, &import.request_id, Some(&import.request_digest))
            .await
        {
            SpokeResult::Ok(receipt) => receipt,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = receipt_covers(
            &receipt,
            import
                .documents
                .iter()
                .map(|document| (document.entry_id.as_str(), document.version)),
        ) {
            return SpokeResult::Reject(reject);
        }
        let mut sources = Vec::with_capacity(import.documents.len());
        for document in &import.documents {
            let pinned = match self
                .read_document(&document.entry_id, document.version)
                .await
            {
                SpokeResult::Ok(pinned) => pinned,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let digest = blake3::hash(pinned.bytes.as_bytes()).to_hex().to_string();
            if digest != document.digest {
                return receipt_refusal();
            }
            sources.push(VerifiedSource {
                document_id: document.entry_id.clone(),
                version: document.version,
                digest,
                bytes: pinned.bytes,
            });
        }
        SpokeResult::Ok(sources)
    }
}

/// The two legs one chunk runs through, each under its own fixed prompt and schema.
#[derive(Clone, Copy)]
enum Role {
    Extractor,
    Reviewer,
}

/// One Mind's in-process execution state: the runs that handle is executing right now.
///
/// A tenant's authority owns one connection and the daemon holds a single-instance lock, so one
/// process is the supported writer per authority. The key is the journal's own [`RunKey`], so
/// two requesters with the same run id never block each other. The state belongs to one opened
/// [`Mind`]: independent opens never share it, while clones of one handle share the same `Arc` and
/// so refuse the same in-flight run. A crashed process leaves no guard behind, and the next call
/// resumes through the durable checkpoints. Cross-process executor leases are Durable Jobs scope.
#[derive(Clone, Default)]
pub(crate) struct IngestState {
    in_flight: Arc<Mutex<BTreeSet<String>>>,
}

pub(crate) struct IngestGuard {
    state: IngestState,
    key: Option<String>,
}

impl IngestGuard {
    pub(crate) fn take(
        state: &IngestState,
        authority: &TenantDb,
        space_id: &str,
        requester: &str,
        run_id: &str,
    ) -> SpokeResult<Self> {
        let key = format!(
            "{}\u{0}{space_id}\u{0}{requester}\u{0}{run_id}",
            authority.directory.display()
        );
        let mut in_flight = state
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !in_flight.insert(key.clone()) {
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                format!("ingest run {run_id} is already executing in this process"),
                Some(Map::from_iter([(
                    "retry_class".to_owned(),
                    Value::String("retryable".to_owned()),
                )])),
            );
        }
        SpokeResult::Ok(Self {
            state: state.clone(),
            key: Some(key),
        })
    }
}

impl Drop for IngestGuard {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        let mut in_flight = self
            .state
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        in_flight.remove(&key);
    }
}

impl Mind {
    /// Drive one journaled run as far as its checkpoints allow, then answer its persisted report.
    ///
    /// Everything a model could answer for is decided before this call writes: the run's manifest
    /// methodology and role/policy descriptors must match the bound providers and the handle must
    /// carry a journal publisher, so a missing or rebound collaborator refuses a run with work left
    /// without a role call or a run-state advance. A run with no work left answers its journal as
    /// it stands; one that never wrote its report persists it without binding a collaborator.
    async fn advance(
        &self,
        authority: &TenantDb,
        scope: &Scope,
        requester: &str,
        run: IngestRun,
    ) -> SpokeResult<IngestStatus> {
        let space_id = scope.scope_id.as_str();
        let key = RunKey {
            space_id,
            requester,
            run_id: run.run_id.as_str(),
        };
        let proposals = match ingest::proposals(&authority.connection, key).await {
            SpokeResult::Ok(proposals) => proposals,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // A run whose every chunk is settled (or held) and whose report belongs to this ended pass
        // has nothing left; one that never wrote its report still has to, because the report is
        // what makes the run terminal.
        let ended_pass = run.report.is_some()
            && matches!(
                run.state.as_str(),
                STATE_COMPLETED | STATE_FAILED | STATE_PARTIAL
            );
        if ended_pass && !unfinished(&run.chunks, &proposals) {
            return status_of(run);
        }
        let manifest = match parse_manifest(run.manifest.clone()) {
            SpokeResult::Ok(manifest) => manifest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The journaled manifest is authoritative for a resumed run, so both values the new-start
        // request had to satisfy are re-checked here before any state advance or model call.
        if let SpokeResult::Reject(reject) = validate_preflight(&manifest) {
            return SpokeResult::Reject(reject);
        }
        // Every chunk and proposal is terminal, so the only work left is the report that makes the
        // run terminal: no collaborator answers for rebuilding it from the journal.
        if !unfinished(&run.chunks, &proposals) {
            if let SpokeResult::Reject(reject) =
                self.persist_report(authority, key, &manifest).await
            {
                return SpokeResult::Reject(reject);
            }
            return match ingest::status(
                &authority.connection,
                space_id,
                requester,
                run.run_id.as_str(),
            )
            .await
            {
                SpokeResult::Ok(Some(run)) => status_of(run),
                _ => internal("the executed ingest run is no longer journaled"),
            };
        }
        let Some(providers) = self.ingest_providers() else {
            return unavailable(format!(
                "ingest run {} has work left and this handle binds no extractor, reviewer or \
                 settlement policy",
                run.run_id
            ));
        };
        if let SpokeResult::Reject(reject) = bindings_match(&manifest, providers) {
            return SpokeResult::Reject(reject);
        }
        if !self.has_journal_publisher() {
            return unavailable(format!(
                "ingest run {} settles through review and this handle has no journal publisher",
                run.run_id
            ));
        }
        let _guard = match IngestGuard::take(
            &self.ingest_state,
            authority,
            space_id,
            requester,
            run.run_id.as_str(),
        ) {
            SpokeResult::Ok(guard) => guard,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = self
            .ensure_ingest_subject(authority, space_id, &manifest.subject_id)
            .await
        {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = self
            .execute(authority, scope, requester, &run, &manifest, providers)
            .await
        {
            return SpokeResult::Reject(reject);
        }
        match ingest::status(
            &authority.connection,
            space_id,
            requester,
            run.run_id.as_str(),
        )
        .await
        {
            SpokeResult::Ok(Some(run)) => status_of(run),
            _ => internal("the executed ingest run is no longer journaled"),
        }
    }

    /// Execute one pass: extract, review, then settle, each chunk under the manifest's concurrency
    /// bound, every provider call outside a storage transaction, and every accepted reply durable
    /// before the step that consumes it.
    async fn execute(
        &self,
        authority: &TenantDb,
        scope: &Scope,
        requester: &str,
        run: &IngestRun,
        manifest: &IngestManifest,
        providers: &IngestProviders,
    ) -> SpokeResult<()> {
        let space_id = scope.scope_id.as_str();
        let run_id = run.run_id.as_str();
        let key = RunKey {
            space_id,
            requester,
            run_id,
        };
        let connection = &authority.connection;
        let concurrency = match NonZeroUsize::new(manifest.concurrency) {
            Some(concurrency) => concurrency,
            None => return invalid("the run's concurrency bound is not positive"),
        };
        // The pinned bytes once, verified against the manifest's own digests: a role never reads
        // material the journal does not name.
        let mut documents: BTreeMap<&str, Arc<String>> = BTreeMap::new();
        for source in &manifest.sources {
            let pinned = match self
                .read_document(&source.document_id, source.version)
                .await
            {
                SpokeResult::Ok(pinned) => pinned,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if blake3::hash(pinned.bytes.as_bytes()).to_hex().to_string() != source.digest {
                return receipt_refusal();
            }
            documents.insert(source.document_id.as_str(), Arc::new(pinned.bytes));
        }
        if let SpokeResult::Reject(reject) = ingest::begin(connection, key).await {
            return SpokeResult::Reject(reject);
        }
        // Chunk selection needs the journaled proposal outcomes: a pending or failed chunk is
        // finished only when none of its proposals is retryable.
        let proposals = match ingest::proposals(connection, key).await {
            SpokeResult::Ok(proposals) => proposals,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };

        // Extract: every unfinished chunk without a durable extractor checkpoint.
        let checkpoints = match ingest::checkpoints(connection, key).await {
            SpokeResult::Ok(checkpoints) => checkpoints,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let by_id: BTreeMap<&str, &ChunkCheckpoint> = checkpoints
            .iter()
            .map(|checkpoint| (checkpoint.chunk_id.as_str(), checkpoint))
            .collect();
        let by_ordinal: BTreeMap<u32, &IngestChunk> = run
            .chunks
            .iter()
            .map(|chunk| (chunk.ordinal, chunk))
            .collect();
        let mut pending = Vec::new();
        let retryable = retryable_chunks(&proposals);
        for chunk in &run.chunks {
            if done(chunk, &retryable) {
                continue;
            }
            let Some(checkpoint) = by_id.get(chunk.chunk_id.as_str()) else {
                return internal("a journaled chunk carries no checkpoint row");
            };
            if checkpoint.extractor_output.is_some() {
                continue;
            }
            pending.push(RoleCall::Extract(chunk));
        }
        // Each reply is validated and checkpointed as it completes, so a slow later call never
        // holds back an earlier durable one, and an interruption resumes only the unfinished calls.
        let mut roles = RoleCalls::new(
            concurrency,
            Role::Extractor,
            manifest,
            run_id,
            &documents,
            pending,
            Arc::clone(&providers.extractor.reasoner),
            None,
            None,
            self.host_services().clone(),
        );
        while let Some(completed) = roles.next().await {
            let (ordinal, _, outcome) = match completed {
                SpokeResult::Ok(completed) => completed,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let Some(chunk) = by_ordinal.get(&ordinal) else {
                return internal("the extractor answered a chunk this run does not journal");
            };
            let Some(document) = documents.get(chunk.document_id.as_str()) else {
                return internal("a chunk names a document the manifest does not");
            };
            let (output, digest) = match outcome {
                Ok(value) => {
                    match methodology::validate_extractor_output(&value, chunk, document) {
                        SpokeResult::Ok(_) => match jcs_sha256_hex(&value) {
                            SpokeResult::Ok(digest) => (value, digest),
                            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                        },
                        SpokeResult::Reject(reject) => {
                            if let SpokeResult::Reject(reject) = ingest::set_chunk_state(
                                connection,
                                key,
                                &chunk.chunk_id,
                                STATE_FAILED,
                                Some(reject.message.as_str()),
                            )
                            .await
                            {
                                return SpokeResult::Reject(reject);
                            }
                            continue;
                        }
                    }
                }
                Err(error) => {
                    // A provider error is transient, so the chunk is left un-failed: the journal
                    // keeps the reason, and a resume re-runs the extractor for it.
                    if let SpokeResult::Reject(reject) = ingest::set_chunk_state(
                        connection,
                        key,
                        &chunk.chunk_id,
                        STATE_DECLARED,
                        Some(format!("the extractor failed: {error}").as_str()),
                    )
                    .await
                    {
                        return SpokeResult::Reject(reject);
                    }
                    continue;
                }
            };
            let output_json = match serde_json::to_string(&output) {
                Ok(output_json) => output_json,
                Err(_) => return internal("the extractor reply is not representable"),
            };
            if let SpokeResult::Reject(reject) = ingest::checkpoint_extractor(
                connection,
                key,
                &chunk.chunk_id,
                &output_json,
                &digest,
            )
            .await
            {
                return SpokeResult::Reject(reject);
            }
        }

        // Review: every unfinished chunk whose extractor checkpoint is durable.
        let run = match reload_run(connection, key).await {
            SpokeResult::Ok(run) => run,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let checkpoints = match ingest::checkpoints(connection, key).await {
            SpokeResult::Ok(checkpoints) => checkpoints,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let by_id: BTreeMap<&str, &ChunkCheckpoint> = checkpoints
            .iter()
            .map(|checkpoint| (checkpoint.chunk_id.as_str(), checkpoint))
            .collect();
        let by_ordinal: BTreeMap<u32, &IngestChunk> = run
            .chunks
            .iter()
            .map(|chunk| (chunk.ordinal, chunk))
            .collect();
        let mut pending = Vec::new();
        for chunk in &run.chunks {
            if done(chunk, &retryable) {
                continue;
            }
            let Some(checkpoint) = by_id.get(chunk.chunk_id.as_str()) else {
                continue;
            };
            let Some(extractor_output) = checkpoint.extractor_output.as_ref() else {
                continue;
            };
            // A completed review checkpoint is authoritative: a resume revalidates and settles
            // the stored decisions instead of paying for the call again.
            if checkpoint.reviewer_output.is_some() {
                continue;
            }
            let Some(document) = documents.get(chunk.document_id.as_str()) else {
                return internal("a chunk names a document the manifest does not");
            };
            let claims = match stored_claims(extractor_output, chunk, document) {
                SpokeResult::Ok(claims) => claims,
                SpokeResult::Reject(reject) => {
                    if let SpokeResult::Reject(reject) = ingest::set_chunk_state(
                        connection,
                        key,
                        &chunk.chunk_id,
                        STATE_FAILED,
                        Some(reject.message.as_str()),
                    )
                    .await
                    {
                        return SpokeResult::Reject(reject);
                    }
                    continue;
                }
            };
            if claims.is_empty() {
                // Nothing to review: the reviewer would have to answer zero decisions, so the
                // chunk is settled on its own evidence.
                if let SpokeResult::Reject(reject) = ingest::set_chunk_state(
                    connection,
                    key,
                    &chunk.chunk_id,
                    STATE_REJECTED,
                    Some("the extractor yielded no claims for this chunk"),
                )
                .await
                {
                    return SpokeResult::Reject(reject);
                }
                continue;
            }
            pending.push(RoleCall::Review(chunk, claims));
        }
        let mut roles = RoleCalls::new(
            concurrency,
            Role::Reviewer,
            manifest,
            run_id,
            &documents,
            pending,
            Arc::clone(&providers.reviewer.reasoner),
            self.judge(),
            Some(IngestJudgeProvenanceCtx {
                connection: connection.clone(),
                space_id: space_id.to_owned(),
                subject_id: manifest.subject_id.clone(),
                requester: requester.to_owned(),
                run_id: run_id.to_owned(),
            }),
            self.host_services().clone(),
        );
        while let Some(completed) = roles.next().await {
            let (ordinal, claims, outcome) = match completed {
                SpokeResult::Ok(completed) => completed,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let Some(chunk) = by_ordinal.get(&ordinal) else {
                return internal("the reviewer answered a chunk this run does not journal");
            };
            let claims = claims.as_slice();
            let Some(extractor_digest) = chunk.extractor_digest.as_deref() else {
                return internal("a checkpointed extractor reply carries no digest");
            };
            let (output, digest) = match outcome {
                Ok(value) => match methodology::validate_reviewer_output(&value, claims) {
                    SpokeResult::Ok(_) => match jcs_sha256_hex(&value) {
                        SpokeResult::Ok(digest) => (value, digest),
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    },
                    SpokeResult::Reject(reject) => {
                        // The extractor checkpoint is durable, so every claim it carries stays
                        // accounted for: an invalid review is a reported failure, not an omission.
                        if let SpokeResult::Reject(reject) = record_unreviewed(
                            connection,
                            key,
                            chunk,
                            claims,
                            extractor_digest,
                            reject.message.as_str(),
                            false,
                        )
                        .await
                        {
                            return SpokeResult::Reject(reject);
                        }
                        if let SpokeResult::Reject(reject) = ingest::set_chunk_state(
                            connection,
                            key,
                            &chunk.chunk_id,
                            STATE_FAILED,
                            Some(reject.message.as_str()),
                        )
                        .await
                        {
                            return SpokeResult::Reject(reject);
                        }
                        continue;
                    }
                },
                Err(error) => {
                    let detail = format!("the reviewer failed: {error}");
                    if let SpokeResult::Reject(reject) = record_unreviewed(
                        connection,
                        key,
                        chunk,
                        claims,
                        extractor_digest,
                        &detail,
                        true,
                    )
                    .await
                    {
                        return SpokeResult::Reject(reject);
                    }
                    if let SpokeResult::Reject(reject) = ingest::set_chunk_state(
                        connection,
                        key,
                        &chunk.chunk_id,
                        STATE_FAILED,
                        Some(detail.as_str()),
                    )
                    .await
                    {
                        return SpokeResult::Reject(reject);
                    }
                    continue;
                }
            };
            let output_json = match serde_json::to_string(&output) {
                Ok(output_json) => output_json,
                Err(_) => return internal("the reviewer reply is not representable"),
            };
            if let SpokeResult::Reject(reject) =
                ingest::checkpoint_reviewer(connection, key, &chunk.chunk_id, &output_json, &digest)
                    .await
            {
                return SpokeResult::Reject(reject);
            }
        }

        self.settle_chunks(
            authority, scope, requester, run_id, manifest, providers, &documents,
        )
        .await
    }

    /// Settle every reviewed chunk one proposal at a time, then persist the report that accounts
    /// for all of them in the same statement that marks the run terminal.
    #[allow(clippy::too_many_arguments)]
    async fn settle_chunks(
        &self,
        authority: &TenantDb,
        scope: &Scope,
        requester: &str,
        run_id: &str,
        manifest: &IngestManifest,
        providers: &IngestProviders,
        documents: &BTreeMap<&str, Arc<String>>,
    ) -> SpokeResult<()> {
        let space_id = scope.scope_id.as_str();
        let key = RunKey {
            space_id,
            requester,
            run_id,
        };
        let connection = &authority.connection;
        let run = match reload_run(connection, key).await {
            SpokeResult::Ok(run) => run,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let checkpoints = match ingest::checkpoints(connection, key).await {
            SpokeResult::Ok(checkpoints) => checkpoints,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let by_id: BTreeMap<&str, &ChunkCheckpoint> = checkpoints
            .iter()
            .map(|checkpoint| (checkpoint.chunk_id.as_str(), checkpoint))
            .collect();
        let proposals = match ingest::proposals(connection, key).await {
            SpokeResult::Ok(proposals) => proposals,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut known: BTreeMap<String, ProposalRow> = proposals
            .iter()
            .map(|proposal| (proposal.proposal_id.clone(), proposal.clone()))
            .collect();
        let retryable = retryable_chunks(&proposals);
        for chunk in &run.chunks {
            if done(chunk, &retryable) {
                continue;
            }
            let Some(checkpoint) = by_id.get(chunk.chunk_id.as_str()) else {
                continue;
            };
            let (Some(extractor_output), Some(reviewer_output)) = (
                checkpoint.extractor_output.as_ref(),
                checkpoint.reviewer_output.as_ref(),
            ) else {
                // The role leg never finished; its chunk already carries that reason.
                continue;
            };
            let Some(document) = documents.get(chunk.document_id.as_str()) else {
                return internal("a chunk names a document the manifest does not");
            };
            let claims = match stored_claims(extractor_output, chunk, document) {
                SpokeResult::Ok(claims) => claims,
                SpokeResult::Reject(reject) => {
                    if let SpokeResult::Reject(reject) = ingest::set_chunk_state(
                        connection,
                        key,
                        &chunk.chunk_id,
                        STATE_FAILED,
                        Some(reject.message.as_str()),
                    )
                    .await
                    {
                        return SpokeResult::Reject(reject);
                    }
                    continue;
                }
            };
            let reviewed = match stored_review(reviewer_output, &claims) {
                SpokeResult::Ok(reviewed) => reviewed,
                SpokeResult::Reject(reject) => {
                    if let SpokeResult::Reject(reject) = ingest::set_chunk_state(
                        connection,
                        key,
                        &chunk.chunk_id,
                        STATE_FAILED,
                        Some(reject.message.as_str()),
                    )
                    .await
                    {
                        return SpokeResult::Reject(reject);
                    }
                    continue;
                }
            };
            let (Some(extractor_digest), Some(reviewer_digest)) = (
                chunk.extractor_digest.clone(),
                chunk.reviewer_digest.clone(),
            ) else {
                return internal("a reviewed chunk carries no role digest");
            };
            let mut outcomes = Vec::with_capacity(reviewed.len());
            // Identical (kind, text, anchor) claims inside one chunk are one proposal: the first
            // settles and the rest are reported as duplicates.
            let mut recorded: BTreeSet<(String, String, u64, u64)> = BTreeSet::new();
            for claim in &reviewed {
                let proposal_id = match proposal_identity(
                    space_id,
                    requester,
                    run_id,
                    &chunk.chunk_id,
                    &extractor_digest,
                    claim.claim.index,
                ) {
                    SpokeResult::Ok(proposal_id) => proposal_id,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                // Identical (kind, text, anchor) claims inside one chunk are one proposal: the
                // first settles and the rest are reported as duplicates. A skipped terminal
                // proposal still claims its identity, so a resumed pass never records a second
                // copy of a claim an earlier pass already settled.
                let duplicate = claim.action != ReviewAction::Reject
                    && !recorded.insert((
                        claim.kind.clone(),
                        claim.text.clone(),
                        claim.claim.anchor.byte_start,
                        claim.claim.anchor.byte_end,
                    ));
                if let Some(existing) = known.get(&proposal_id) {
                    if !retry(existing) {
                        outcomes.push(existing.clone());
                        continue;
                    }
                }
                let prior = known.get(&proposal_id);
                let mut row = if duplicate {
                    proposal_row(
                        &proposal_id,
                        &chunk.chunk_id,
                        claim,
                        &extractor_digest,
                        &reviewer_digest,
                        ProposalOutcome::Rejected,
                        Some(format!(
                            "duplicate of an earlier claim in chunk {}",
                            chunk.chunk_id
                        )),
                        false,
                        None,
                        Vec::new(),
                    )
                } else {
                    match self
                        .settle_proposal(
                            authority,
                            space_id,
                            requester,
                            run_id,
                            manifest,
                            providers,
                            claim,
                            &proposal_id,
                            &extractor_digest,
                            &reviewer_digest,
                            prior,
                        )
                        .await
                    {
                        SpokeResult::Ok(row) => row,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    }
                };
                // A row this pass did not stage keeps the decision an earlier pass recorded: the
                // journal must never overwrite a staged decision with nothing, or a receipt that
                // stays pending could not be replayed and its drop reason would be lost.
                if row.decision.is_none() {
                    row.decision = prior.and_then(|existing| existing.decision.clone());
                }
                if let SpokeResult::Reject(reject) =
                    ingest::record_proposal(connection, key, &row).await
                {
                    return SpokeResult::Reject(reject);
                }
                known.insert(proposal_id, row.clone());
                outcomes.push(row);
            }
            let state = chunk_state(&outcomes);
            let reason = if state == STATE_FAILED {
                outcomes
                    .iter()
                    .find(|proposal| proposal.outcome == OUTCOME_FAILED)
                    .and_then(|proposal| proposal.detail.clone())
            } else {
                None
            };
            if let SpokeResult::Reject(reject) =
                ingest::set_chunk_state(connection, key, &chunk.chunk_id, state, reason.as_deref())
                    .await
            {
                return SpokeResult::Reject(reject);
            }
        }

        // The complete report is durable before the run is reported terminal.
        self.persist_report(authority, key, manifest).await
    }

    /// Persist the report that accounts for every journaled chunk and proposal, then mark the run
    /// terminal. No provider is called: the report is read only from what the journal holds.
    async fn persist_report(
        &self,
        authority: &TenantDb,
        key: RunKey<'_>,
        manifest: &IngestManifest,
    ) -> SpokeResult<()> {
        let connection = &authority.connection;
        let run = match reload_run(connection, key).await {
            SpokeResult::Ok(run) => run,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let proposals = match ingest::proposals(connection, key).await {
            SpokeResult::Ok(proposals) => proposals,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let report = match report_of(
            &run,
            manifest,
            self.row().knowledge.collection.as_str(),
            &proposals,
        ) {
            SpokeResult::Ok(report) => report,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let state = run_state(&run.chunks, &proposals);
        let report_value = match serde_json::to_value(&report) {
            Ok(report) => report,
            Err(_) => return internal("the ingest report is not representable"),
        };
        ingest::finish(connection, key, state, &report_value).await
    }

    /// Settle one accepted or revised claim: capture it under the run's stable batch identity,
    /// read the candidate, evaluate the policy outside any transaction, then settle through the
    /// existing review boundary under its stable review key.
    ///
    /// Every failure becomes a reported row rather than a refusal: a capture refusal, a policy
    /// error or an uncertain settlement is visible in the report instead of looking like success.
    #[allow(clippy::too_many_arguments)]
    async fn settle_proposal(
        &self,
        authority: &TenantDb,
        space_id: &str,
        requester: &str,
        run_id: &str,
        manifest: &IngestManifest,
        providers: &IngestProviders,
        claim: &ReviewedClaim,
        proposal_id: &str,
        extractor_digest: &str,
        reviewer_digest: &str,
        prior: Option<&ProposalRow>,
    ) -> SpokeResult<ProposalRow> {
        let row = |outcome: ProposalOutcome,
                   detail: Option<String>,
                   retryable: bool,
                   candidate_id: Option<String>,
                   record_ids: Vec<String>| {
            proposal_row(
                proposal_id,
                claim.claim.anchor.chunk_id.as_str(),
                claim,
                extractor_digest,
                reviewer_digest,
                outcome,
                detail,
                retryable,
                candidate_id,
                record_ids,
            )
        };
        if claim.action == ReviewAction::Reject {
            return SpokeResult::Ok(row(
                ProposalOutcome::Rejected,
                Some(claim.reason.clone()),
                false,
                None,
                Vec::new(),
            ));
        }
        let batch_id = match jcs_sha256_hex(&json!({
            "space_id": space_id,
            "requester": requester,
            "run_id": run_id,
            "proposal_id": proposal_id,
        })) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let identity = BatchIdentity {
            batch_id: format!("ingest-{batch_id}"),
            family: Family::Memory,
            correction_round: 0,
        };
        let coordinates = match serde_json::to_value(&claim.claim.anchor) {
            Ok(coordinates) => coordinates,
            Err(_) => return internal("the claim's source anchor is not representable"),
        };
        let source_id = match jcs_sha256_hex(&coordinates) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let item = MemoryItem {
            item_id: proposal_id.to_owned(),
            content: json!({ "text": claim.text }),
            kind_hint: Some(Value::String(claim.kind.clone())),
            occurred_at: None,
            source_id: format!("ingest-source:{source_id}"),
            quote_span: json!({
                "start": claim.claim.anchor.byte_start,
                "end": claim.claim.anchor.byte_end,
            }),
        };
        let capture_key = match identity.request_id(space_id, "") {
            SpokeResult::Ok(capture_key) => capture_key,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let review_key = match identity.request_id(space_id, proposal_id) {
            SpokeResult::Ok(review_key) => review_key,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The capture runs on its own immediate-write transaction; the batch's receipt, not this
        // journal, is what a later proposal resolves its staging from.
        let mut lease = match authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return SpokeResult::Ok(row(
                    ProposalOutcome::Pending,
                    Some(format!("the capture transaction could not begin: {error}")),
                    true,
                    None,
                    Vec::new(),
                ))
            }
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => {
                return SpokeResult::Ok(row(
                    ProposalOutcome::Pending,
                    Some(format!("the capture transaction could not begin: {error}")),
                    true,
                    None,
                    Vec::new(),
                ))
            }
        };
        let captured = batch::memory(
            self.memory_adapter(),
            &mut transaction,
            &self.caller_principal(),
            &identity,
            space_id,
            &manifest.subject_id,
            &json!({ "visibility": "shared" }),
            std::slice::from_ref(&item),
        )
        .await;
        let receipt = match captured {
            SpokeResult::Ok(receipt) => receipt,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Ok(row(
                    ProposalOutcome::Failed,
                    Some(format!("the capture refused: {}", reject.message)),
                    false,
                    None,
                    Vec::new(),
                ));
            }
        };
        if let Err(error) = transaction.commit().await {
            return SpokeResult::Ok(row(
                ProposalOutcome::Pending,
                Some(format!("the capture committed an unknown outcome: {error}")),
                true,
                None,
                Vec::new(),
            ));
        }
        // Everything after this point decides from the receipt and the journal, and each of those
        // reads takes the one connection again.
        drop(lease);
        let candidate_id = match receipt.committed.first() {
            Some(CommittedItem {
                identity: CommittedIdentity::Candidate { candidate_id },
                ..
            }) => candidate_id.clone(),
            _ => {
                let detail = match (receipt.incomplete.first(), receipt.skipped.first()) {
                    (Some(item), _) => {
                        format!("the capture refused {}: {}", item.item_id, item.reason)
                    }
                    (_, Some(item)) => {
                        format!("the capture skipped {}: {}", item.item_id, item.reason)
                    }
                    _ => format!("the capture receipt is {:?}", receipt.state),
                };
                return SpokeResult::Ok(row(
                    ProposalOutcome::Failed,
                    Some(detail),
                    false,
                    None,
                    Vec::new(),
                ));
            }
        };
        // A recorded review is the write authority for this proposal: resolve it before reading a
        // candidate a withholding read may refuse, or deciding again under a new policy answer.
        match self
            .recorded_review(authority, space_id, requester, &review_key)
            .await
        {
            SpokeResult::Ok(Some(RecordedReview::Committed { receipt_id, result })) => {
                return recorded_review_row(
                    proposal_id,
                    &claim.claim.anchor.chunk_id,
                    claim,
                    extractor_digest,
                    reviewer_digest,
                    &receipt_id,
                    &result,
                    &capture_key,
                    &candidate_id,
                    recorded_rationale(prior),
                );
            }
            SpokeResult::Ok(Some(RecordedReview::Pending { receipt_id })) => {
                // The staged intent is settled by replaying the recorded decision through the same
                // authorized review operation the first attempt used: it re-checks the live
                // candidate review/records_write grants, replays the identical request and settles
                // the staged receipt in place. A revoked caller is refused here, exactly as a
                // direct review replay refuses.
                let Some(decision) = recorded_decision(prior) else {
                    return invalid(
                        "the journaled proposal carries no recorded settlement decision",
                    );
                };
                let settled = self.review(&candidate_id, &decision, &review_key).await;
                let response = match settled {
                    SpokeResult::Ok(response) => response,
                    SpokeResult::Reject(reject) if admission_refusal(&reject) => {
                        return SpokeResult::Reject(reject)
                    }
                    // A missing candidate and a live admission that hides one answer the same
                    // `NotFound`; only a row that is gone reports the proposal as failed.
                    SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::NotFound => {
                        let recorded = match candidate_recorded(
                            &authority.connection,
                            space_id,
                            &candidate_id,
                        )
                        .await
                        {
                            SpokeResult::Ok(recorded) => recorded,
                            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                        };
                        if recorded {
                            return SpokeResult::Reject(reject);
                        }
                        return SpokeResult::Ok(row(
                            ProposalOutcome::Failed,
                            Some(format!("the candidate was reclaimed: {}", reject.message)),
                            false,
                            Some(candidate_id),
                            Vec::new(),
                        ));
                    }
                    SpokeResult::Reject(reject)
                        if reject.code == SpokeRejectCode::OutcomeUncertain =>
                    {
                        return SpokeResult::Ok(row(
                            ProposalOutcome::Pending,
                            Some(format!("the settlement is uncertain: {}", reject.message)),
                            true,
                            Some(candidate_id),
                            Vec::new(),
                        ))
                    }
                    SpokeResult::Reject(reject) => {
                        return SpokeResult::Ok(row(
                            ProposalOutcome::Failed,
                            Some(format!(
                                "the recorded review could not settle: {}",
                                reject.message
                            )),
                            false,
                            Some(candidate_id),
                            Vec::new(),
                        ))
                    }
                };
                let body = match serde_json::to_value(&response) {
                    Ok(body) => body,
                    Err(_) => return internal("the settled review receipt is not representable"),
                };
                let result = body.get("result").cloned().unwrap_or(Value::Null);
                return recorded_review_row(
                    proposal_id,
                    &claim.claim.anchor.chunk_id,
                    claim,
                    extractor_digest,
                    reviewer_digest,
                    &receipt_id,
                    &result,
                    &capture_key,
                    &candidate_id,
                    recorded_rationale(prior),
                );
            }
            SpokeResult::Ok(Some(RecordedReview::Failed { detail })) => {
                return SpokeResult::Ok(row(
                    ProposalOutcome::Failed,
                    Some(detail),
                    false,
                    Some(candidate_id),
                    Vec::new(),
                ));
            }
            SpokeResult::Ok(Some(RecordedReview::Evicted { status })) => {
                return SpokeResult::Ok(row(
                    ProposalOutcome::Failed,
                    Some(format!("the review receipt was reclaimed ({status})")),
                    false,
                    Some(candidate_id),
                    Vec::new(),
                ));
            }
            SpokeResult::Ok(None) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        let candidate = match self
            .read_candidate(authority, space_id, &candidate_id)
            .await
        {
            SpokeResult::Ok(candidate) => candidate,
            // A revoked or missing grant refuses the run, exactly as a direct read refuses: it is
            // the live admission's answer, not this proposal's settlement failure.
            SpokeResult::Reject(reject) if admission_refusal(&reject) => {
                return SpokeResult::Reject(reject)
            }
            // A read no transaction could answer has no durable effect behind it, so the proposal
            // stays retryable rather than failing the run's accounting for a state no caller saw.
            SpokeResult::Reject(reject) if retryable_read(&reject) => {
                return SpokeResult::Ok(row(
                    ProposalOutcome::Pending,
                    Some(format!(
                        "the candidate could not be read: {}",
                        reject.message
                    )),
                    true,
                    Some(candidate_id),
                    Vec::new(),
                ))
            }
            SpokeResult::Reject(reject) => {
                return SpokeResult::Ok(row(
                    ProposalOutcome::Failed,
                    Some(format!(
                        "the candidate could not be read: {}",
                        reject.message
                    )),
                    false,
                    Some(candidate_id),
                    Vec::new(),
                ))
            }
        };
        // The policy runs with no transaction open.
        let proposed = Decision::Promote {
            content_override: None,
            kind: None,
        };
        let verdict = providers
            .policy
            .hook
            .evaluate_settlement(SettlementDraft::CandidateReview {
                candidate: &candidate,
                proposed: &proposed,
            })
            .await;
        let (decision, settled_outcome, detail) = match verdict {
            Ok(PolicyDecision::AutoSettle) => (proposed, ProposalOutcome::Committed, None),
            Ok(PolicyDecision::RequireHumanReview { reason }) => {
                return SpokeResult::Ok(row(
                    ProposalOutcome::Pending,
                    Some(reason),
                    false,
                    Some(candidate_id),
                    Vec::new(),
                ))
            }
            Ok(PolicyDecision::Reject { reason }) => (
                Decision::Drop {
                    rationale: Some(reason.clone()),
                },
                ProposalOutcome::Rejected,
                Some(reason),
            ),
            Err(error) => {
                return SpokeResult::Ok(row(
                    ProposalOutcome::Failed,
                    Some(format!("the settlement policy failed: {error}")),
                    false,
                    Some(candidate_id),
                    Vec::new(),
                ))
            }
        };
        let decision_value = match serde_json::to_value(&decision) {
            Ok(decision) => decision,
            Err(_) => return internal("the settlement decision is not representable"),
        };
        // The decision and its rationale become producer metadata before settlement crosses into
        // the review boundary: a receipt recovered after an interruption then replays the recorded
        // decision instead of asking the policy again, and a recovered drop keeps its reason.
        let mut staged = row(
            ProposalOutcome::Pending,
            None,
            true,
            Some(candidate_id.clone()),
            Vec::new(),
        );
        staged.capture_receipt_id = Some(capture_key.clone());
        staged.decision = Some(decision_value.clone());
        if let SpokeResult::Reject(reject) = ingest::record_proposal(
            &authority.connection,
            RunKey {
                space_id,
                requester,
                run_id,
            },
            &staged,
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
        let settled = self.review(&candidate_id, &decision, &review_key).await;
        let response = match settled {
            SpokeResult::Ok(response) => response,
            SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::OutcomeUncertain => {
                return SpokeResult::Ok({
                    let mut row = row(
                        ProposalOutcome::Pending,
                        Some(format!("the settlement is uncertain: {}", reject.message)),
                        true,
                        Some(candidate_id),
                        Vec::new(),
                    );
                    row.decision = Some(decision_value);
                    row
                })
            }
            SpokeResult::Reject(reject) => {
                return SpokeResult::Ok({
                    let mut row = row(
                        ProposalOutcome::Failed,
                        Some(format!("the settlement failed: {}", reject.message)),
                        false,
                        Some(candidate_id),
                        Vec::new(),
                    );
                    row.decision = Some(decision_value);
                    row
                })
            }
        };
        let body = match serde_json::to_value(&response) {
            Ok(body) => body,
            Err(_) => return internal("the settled review receipt is not representable"),
        };
        let record_ids = body
            .get("result")
            .and_then(|result| result.get("record_ids"))
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut settled = row(
            settled_outcome,
            detail,
            false,
            Some(candidate_id),
            record_ids,
        );
        settled.capture_receipt_id = Some(capture_key);
        settled.decision = Some(decision_value);
        if let Some(receipt_id) = body.get("receipt_id").and_then(Value::as_str) {
            settled.review_receipt_id = Some(receipt_id.to_owned());
        }
        SpokeResult::Ok(settled)
    }

    /// The review receipt already recorded under one stable review key, if any.
    ///
    /// This is a read of the write authority, not a decision: a resumed pass resolves the receipt
    /// before it reads a candidate (which an unsettled settlement withholds) or asks the policy
    /// again (which could change a decision already recorded).
    async fn recorded_review(
        &self,
        authority: &TenantDb,
        space_id: &str,
        requester: &str,
        review_key: &str,
    ) -> SpokeResult<Option<RecordedReview>> {
        let mut lease = match authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!("the review receipt read could not begin: {error}"))
            }
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(transaction) => transaction,
            Err(error) => {
                return internal(format!("the review receipt read could not begin: {error}"))
            }
        };
        let key = ReceiptKey {
            space: SpaceId::new(space_id),
            requester: CallerId::new(requester),
            operation: "memory.candidates.review".to_owned(),
            idempotency_key: review_key.to_owned(),
        };
        let read = SqliteMemoryRepository
            .review_receipt(&mut transaction, &key)
            .await;
        let _ = transaction.rollback().await;
        match read {
            Ok(None) => SpokeResult::Ok(None),
            Ok(Some(ReceiptRead::Retained(receipt))) => match &receipt.state {
                ReceiptState::Committed { result, .. } => {
                    SpokeResult::Ok(Some(RecordedReview::Committed {
                        receipt_id: receipt.receipt_id.clone(),
                        result: result.clone(),
                    }))
                }
                ReceiptState::Pending => SpokeResult::Ok(Some(RecordedReview::Pending {
                    receipt_id: receipt.receipt_id.clone(),
                })),
                ReceiptState::Failed { error, .. } => {
                    SpokeResult::Ok(Some(RecordedReview::Failed {
                        detail: error.message.clone(),
                    }))
                }
            },
            Ok(Some(ReceiptRead::Evicted { status, .. })) => {
                SpokeResult::Ok(Some(RecordedReview::Evicted { status }))
            }
            Err(_) => internal("the review receipt could not be read"),
        }
    }

    /// Read one captured candidate as the existing typed DTO, on a read this call rolls back.
    async fn read_candidate(
        &self,
        authority: &TenantDb,
        space_id: &str,
        candidate_id: &str,
    ) -> SpokeResult<MemoryCandidate> {
        let mut lease = match authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => return internal(format!("the candidate read could not begin: {error}")),
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(transaction) => transaction,
            Err(error) => return internal(format!("the candidate read could not begin: {error}")),
        };
        let stage = self
            .memory_adapter()
            .get_candidate(
                &mut transaction,
                &self.caller_principal(),
                json!({ "space_id": space_id, "candidate_id": candidate_id }),
            )
            .await;
        let _ = transaction.rollback().await;
        match stage {
            SpokeResult::Ok(MemoryStage::Ready(body)) => {
                match serde_json::from_value(body.get("candidate").cloned().unwrap_or(Value::Null))
                {
                    Ok(candidate) => SpokeResult::Ok(candidate),
                    // A body that is not a candidate is the same answer on every attempt, so it
                    // fails the proposal instead of retrying forever.
                    Err(error) => {
                        invalid(format!("the candidate body is not a candidate: {error}"))
                    }
                }
            }
            SpokeResult::Ok(stage) => internal(format!(
                "the candidate read answered an unexpected stage: {stage:?}"
            )),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Register the run's subject through the existing operation, before any role call.
    async fn ensure_ingest_subject(
        &self,
        authority: &TenantDb,
        space_id: &str,
        subject_id: &str,
    ) -> SpokeResult<()> {
        let mut lease = match authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => return internal(format!("the subject write could not begin: {error}")),
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => return internal(format!("the subject write could not begin: {error}")),
        };
        let stage = self
            .memory_adapter()
            .ensure_subject(
                &mut transaction,
                &self.caller_principal(),
                json!({ "space_id": space_id, "subject_id": subject_id }),
            )
            .await;
        match stage {
            SpokeResult::Ok(_) => match transaction.commit().await {
                Ok(()) => SpokeResult::Ok(()),
                Err(error) => spoke_reject(
                    SpokeRejectCode::OutcomeUncertain,
                    format!("the subject write committed an unknown outcome: {error}"),
                    None,
                ),
            },
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                SpokeResult::Reject(reject)
            }
        }
    }
}

fn refuse<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "knowledge scope not authorized".to_owned(),
        details: None,
    })
}

/// The four proposal outcomes, as the journal stores them.
const OUTCOME_COMMITTED: &str = "committed";
const OUTCOME_REJECTED: &str = "rejected";
const OUTCOME_PENDING: &str = "pending";
const OUTCOME_FAILED: &str = "failed";

/// What one stable review key already recorded, read before any candidate read or policy answer.
enum RecordedReview {
    Committed { receipt_id: String, result: Value },
    Pending { receipt_id: String },
    Failed { detail: String },
    Evicted { status: String },
}

fn outcome_name(outcome: ProposalOutcome) -> &'static str {
    match outcome {
        ProposalOutcome::Committed => OUTCOME_COMMITTED,
        ProposalOutcome::Rejected => OUTCOME_REJECTED,
        ProposalOutcome::Pending => OUTCOME_PENDING,
        ProposalOutcome::Failed => OUTCOME_FAILED,
    }
}

fn action_name(action: ReviewAction) -> &'static str {
    match action {
        ReviewAction::Accept => "accept",
        ReviewAction::Reject => "reject",
        ReviewAction::Revise => "revise",
    }
}

fn parse_action(action: &str) -> SpokeResult<ReviewAction> {
    match action {
        "accept" => SpokeResult::Ok(ReviewAction::Accept),
        "reject" => SpokeResult::Ok(ReviewAction::Reject),
        "revise" => SpokeResult::Ok(ReviewAction::Revise),
        _ => internal("the journaled proposal carries an unknown action"),
    }
}

fn parse_outcome(outcome: &str) -> SpokeResult<ProposalOutcome> {
    match outcome {
        OUTCOME_COMMITTED => SpokeResult::Ok(ProposalOutcome::Committed),
        OUTCOME_REJECTED => SpokeResult::Ok(ProposalOutcome::Rejected),
        OUTCOME_PENDING => SpokeResult::Ok(ProposalOutcome::Pending),
        OUTCOME_FAILED => SpokeResult::Ok(ProposalOutcome::Failed),
        _ => internal("the journaled proposal carries an unknown outcome"),
    }
}

/// Whether a chunk has no work left to this pass: settled, or ended in a way a resume may not
/// retake. A pending chunk whose proposals include a retryable uncertain settlement is still work,
/// and so is a failed chunk whose failure was transient.
fn done(chunk: &IngestChunk, retryable_chunks: &BTreeSet<&str>) -> bool {
    match chunk.state.as_str() {
        STATE_COMMITTED | STATE_REJECTED => true,
        STATE_PENDING | STATE_FAILED => !retryable_chunks.contains(chunk.chunk_id.as_str()),
        _ => false,
    }
}

/// The chunks holding retryable work, collected once per pass so a held corpus costs one pass over
/// the proposals instead of one scan per chunk: an uncertain settlement and a transient failure
/// are retried, a human's hold and a deterministic refusal are not.
fn retryable_chunks(proposals: &[ProposalRow]) -> BTreeSet<&str> {
    proposals
        .iter()
        .filter(|proposal| proposal.retryable)
        .map(|proposal| proposal.chunk_id.as_str())
        .collect()
}

/// Whether a run still has work: any chunk that is not settled or held, or any retryable
/// settlement that a resume retries under its original identity.
fn unfinished(chunks: &[IngestChunk], proposals: &[ProposalRow]) -> bool {
    let retryable = retryable_chunks(proposals);
    chunks.iter().any(|chunk| !done(chunk, &retryable)) || !retryable.is_empty()
}

/// Whether a resumed settlement retries one proposal. A committed, rejected or deterministic
/// failure is done, and a policy deferral is a human's decision; an uncertain settlement and a
/// transient failure are retried under their identity.
fn retry(proposal: &ProposalRow) -> bool {
    match proposal.outcome.as_str() {
        OUTCOME_COMMITTED | OUTCOME_REJECTED => false,
        _ => proposal.retryable,
    }
}

/// The state one settled chunk reports: a failure or a hold outranks a record, and a chunk whose
/// every proposal was rejected recorded nothing.
fn chunk_state(outcomes: &[ProposalRow]) -> &'static str {
    if outcomes
        .iter()
        .any(|proposal| proposal.outcome == OUTCOME_FAILED)
    {
        STATE_FAILED
    } else if outcomes
        .iter()
        .any(|proposal| proposal.outcome == OUTCOME_PENDING)
    {
        STATE_PENDING
    } else if outcomes
        .iter()
        .all(|proposal| proposal.outcome == OUTCOME_REJECTED)
    {
        STATE_REJECTED
    } else {
        STATE_COMMITTED
    }
}

/// The run state one pass reports. `completed` needs complete terminal accounting; `failed` needs
/// no record, nothing held and at least one failure; every other ended state is `partial`.
fn run_state(chunks: &[IngestChunk], proposals: &[ProposalRow]) -> &'static str {
    let terminal = |outcome: &str| matches!(outcome, OUTCOME_COMMITTED | OUTCOME_REJECTED);
    // A run over an empty source has no chunk to fail and no proposal to settle, so it accounts
    // completely: every chunk is settled and every proposal is terminal, vacuously.
    if chunks
        .iter()
        .all(|chunk| matches!(chunk.state.as_str(), STATE_COMMITTED | STATE_REJECTED))
        && proposals.iter().all(|proposal| terminal(&proposal.outcome))
    {
        return STATE_COMPLETED;
    }
    let committed = proposals
        .iter()
        .any(|proposal| proposal.outcome == OUTCOME_COMMITTED);
    let pending = proposals
        .iter()
        .any(|proposal| proposal.outcome == OUTCOME_PENDING);
    let failed = chunks.iter().any(|chunk| chunk.state == STATE_FAILED)
        || proposals
            .iter()
            .any(|proposal| proposal.outcome == OUTCOME_FAILED);
    if failed && !committed && !pending {
        STATE_FAILED
    } else {
        STATE_PARTIAL
    }
}

/// The most role calls one pass keeps in flight. The MVP serves synchronous, bounded concurrency,
/// so a manifest may ask for at most this many: a larger bound is refused before it is journaled.
const MAX_CONCURRENCY: usize = 64;

/// Refuse a concurrency bound the executor cannot honour, before a run is journaled or advanced.
fn validate_concurrency(concurrency: usize) -> SpokeResult<()> {
    if concurrency == 0 {
        return invalid("the run's concurrency bound is not positive");
    }
    if concurrency > MAX_CONCURRENCY {
        return invalid(format!(
            "the run's concurrency bound {concurrency} exceeds the supported maximum \
             {MAX_CONCURRENCY}"
        ));
    }
    SpokeResult::Ok(())
}

/// Refuse a journaled manifest this runtime cannot execute, before any state advance or model call.
///
/// A run persisted by another methodology is not reinterpreted under the current prompts, and a
/// bound the executor cannot honour is not handed to it: both are checked here for start and resume
/// alike, so an unsupported saved run stays exactly as it was journaled.
fn validate_preflight(manifest: &IngestManifest) -> SpokeResult<()> {
    if !methodology::is_supported(&manifest.methodology_version) {
        return invalid(format!(
            "methodology {} is not served by this runtime",
            manifest.methodology_version
        ));
    }
    // shortcut: `prompt_version` is recorded and reported but not gated, because generation 1 is
    // the only one that exists; add the check when a second prompt generation ships.
    validate_concurrency(manifest.concurrency)
}

/// Refuse unless the bound collaborators are the ones the run recorded, before any model call.
fn bindings_match(manifest: &IngestManifest, providers: &IngestProviders) -> SpokeResult<()> {
    if providers.extractor.descriptor != manifest.extractor {
        return invalid(format!(
            "the bound extractor {} is not the run's {}",
            providers.extractor.descriptor.binding_id, manifest.extractor.binding_id
        ));
    }
    if providers.reviewer.descriptor != manifest.reviewer {
        return invalid(format!(
            "the bound reviewer {} is not the run's {}",
            providers.reviewer.descriptor.binding_id, manifest.reviewer.binding_id
        ));
    }
    if providers.policy.descriptor != manifest.settlement_policy {
        return invalid(format!(
            "the bound policy {} is not the run's {}",
            providers.policy.descriptor.policy_id, manifest.settlement_policy.policy_id
        ));
    }
    SpokeResult::Ok(())
}

fn unavailable<T>(message: impl Into<String>) -> SpokeResult<T> {
    invalid(message.into())
}

/// One run row as this pass left it.
async fn reload_run(connection: &ConnectionHandle, key: RunKey<'_>) -> SpokeResult<IngestRun> {
    match ingest::status(connection, key.space_id, key.requester, key.run_id).await {
        SpokeResult::Ok(Some(run)) => SpokeResult::Ok(run),
        SpokeResult::Ok(None) => internal("the journaled ingest run is no longer readable"),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Revalidate one chunk's durable extractor reply against the same bytes it was prompted with.
fn stored_claims(
    output: &str,
    chunk: &IngestChunk,
    document: &str,
) -> SpokeResult<Vec<ValidatedClaim>> {
    match serde_json::from_str::<Value>(output) {
        Ok(value) => methodology::validate_extractor_output(&value, chunk, document),
        Err(_) => internal("the checkpointed extractor reply is not JSON"),
    }
}

/// Revalidate one chunk's durable reviewer reply against the claims it decided.
fn stored_review(output: &str, claims: &[ValidatedClaim]) -> SpokeResult<Vec<ReviewedClaim>> {
    match serde_json::from_str::<Value>(output) {
        Ok(value) => methodology::validate_reviewer_output(&value, claims),
        Err(_) => internal("the checkpointed reviewer reply is not JSON"),
    }
}

/// `prop_` plus the JCS SHA-256 of the claim's stable proposal coordinates.
fn proposal_identity(
    space_id: &str,
    requester: &str,
    run_id: &str,
    chunk_id: &str,
    extractor_digest: &str,
    index: u32,
) -> SpokeResult<String> {
    match jcs_sha256_hex(&json!({
        "space_id": space_id,
        "requester": requester,
        "run_id": run_id,
        "chunk_id": chunk_id,
        "extractor_output_digest": extractor_digest,
        "index": index,
    })) {
        SpokeResult::Ok(digest) => SpokeResult::Ok(format!("prop_{digest}")),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// One proposal row: the extractor's claim, the reviewer's decision and the outcome so far.
#[allow(clippy::too_many_arguments)]
fn proposal_row(
    proposal_id: &str,
    chunk_id: &str,
    claim: &ReviewedClaim,
    extractor_digest: &str,
    reviewer_digest: &str,
    outcome: ProposalOutcome,
    detail: Option<String>,
    retryable: bool,
    candidate_id: Option<String>,
    record_ids: Vec<String>,
) -> ProposalRow {
    ProposalRow {
        proposal_id: proposal_id.to_owned(),
        chunk_id: chunk_id.to_owned(),
        claim_index: claim.claim.index,
        kind: claim.kind.clone(),
        text: claim.text.clone(),
        anchor: serde_json::to_value(&claim.claim.anchor).unwrap_or(Value::Null),
        extractor_digest: extractor_digest.to_owned(),
        reviewer_digest: Some(reviewer_digest.to_owned()),
        action: Some(action_name(claim.action).to_owned()),
        reviewer_reason: Some(claim.reason.clone()),
        outcome: outcome_name(outcome).to_owned(),
        detail,
        retryable,
        candidate_id,
        capture_receipt_id: None,
        review_receipt_id: None,
        record_ids,
        decision: None,
    }
}

/// One proposal row resolved from the review receipt that already recorded it.
#[allow(clippy::too_many_arguments)]
fn recorded_review_row(
    proposal_id: &str,
    chunk_id: &str,
    claim: &ReviewedClaim,
    extractor_digest: &str,
    reviewer_digest: &str,
    receipt_id: &str,
    result: &Value,
    capture_key: &str,
    candidate_id: &str,
    rationale: Option<String>,
) -> SpokeResult<ProposalRow> {
    let outcome = match result.get("outcome").and_then(Value::as_str) {
        Some("dropped") => ProposalOutcome::Rejected,
        Some("promoted") | Some("fragmented") => ProposalOutcome::Committed,
        _ => return internal("the recorded review receipt carries no known outcome"),
    };
    let record_ids = result
        .get("record_ids")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mut row = proposal_row(
        proposal_id,
        chunk_id,
        claim,
        extractor_digest,
        reviewer_digest,
        outcome,
        None,
        false,
        Some(candidate_id.to_owned()),
        record_ids,
    );
    // A receipt confirms the outcome but not why a drop was decided; the recorded policy rationale
    // is the producer metadata that explains it.
    if outcome == ProposalOutcome::Rejected {
        row.detail = rationale;
    }
    row.capture_receipt_id = Some(capture_key.to_owned());
    row.review_receipt_id = Some(receipt_id.to_owned());
    SpokeResult::Ok(row)
}

/// The settlement decision a prior proposal row recorded, when it recorded one.
fn recorded_decision(prior: Option<&ProposalRow>) -> Option<Decision> {
    prior
        .and_then(|proposal| proposal.decision.clone())
        .and_then(|decision| serde_json::from_value(decision).ok())
}

/// Why a recorded drop was decided, from the producer metadata of its staged decision.
fn recorded_rationale(prior: Option<&ProposalRow>) -> Option<String> {
    match recorded_decision(prior) {
        Some(Decision::Drop { rationale }) => rationale,
        _ => None,
    }
}

/// Whether a rejection is the live admission's own answer: a revoked or missing grant must refuse
/// the operation, not be reported as a settlement failure of this proposal. A `NotFound` is told
/// apart by [`candidate_recorded`], because the admission hides a candidate the same way a
/// reclaimed one answers.
fn admission_refusal(reject: &SpokeReject) -> bool {
    matches!(reject.code, SpokeRejectCode::NotAuthorized)
}

/// Whether a refused candidate read is transient. The protocol already states this in
/// `details.retry_class`; a refusal this runtime raised before any transaction existed carries no
/// class at all, and it is the read that could not begin — retryable, like `Reject::internal`.
/// Everything else, including a terminal `INTERNAL_ERROR` such as the withholding refusal, is
/// deterministic and fails the proposal.
fn retryable_read(reject: &SpokeReject) -> bool {
    match reject
        .details
        .as_ref()
        .and_then(|details| details.get("retry_class"))
        .and_then(Value::as_str)
    {
        Some(class) => class == "retryable",
        None => reject.code == SpokeRejectCode::InternalError,
    }
}

/// Whether the candidate row still exists. Only classification depends on it: the review receipt
/// stays the write authority, and a row that is gone is the reclaimed candidate a resume reports.
async fn candidate_recorded(
    connection: &ConnectionHandle,
    space_id: &str,
    candidate_id: &str,
) -> SpokeResult<bool> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return internal("the candidate row could not be read"),
    };
    let recorded: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT 1 FROM memory_candidates WHERE space_id = ? AND candidate_id = ?",
    )
    .bind(space_id)
    .bind(candidate_id)
    .fetch_optional(&mut *lease)
    .await;
    match recorded {
        Ok(recorded) => SpokeResult::Ok(recorded.is_some()),
        Err(_) => internal("the candidate row could not be read"),
    }
}

/// Persist one failed proposal per extracted claim when the reviewer produced no usable decision,
/// so the report accounts for every claim the extractor checkpointed. A provider error is
/// transient and stays retryable; a refusal of the reply itself is deterministic and terminal.
async fn record_unreviewed(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    chunk: &IngestChunk,
    claims: &[ValidatedClaim],
    extractor_digest: &str,
    detail: &str,
    retryable: bool,
) -> SpokeResult<()> {
    for claim in claims {
        let proposal_id = match proposal_identity(
            key.space_id,
            key.requester,
            key.run_id,
            &chunk.chunk_id,
            extractor_digest,
            claim.index,
        ) {
            SpokeResult::Ok(proposal_id) => proposal_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let anchor = match serde_json::to_value(&claim.anchor) {
            Ok(anchor) => anchor,
            Err(_) => return internal("the claim's source anchor is not representable"),
        };
        let row = ProposalRow {
            proposal_id,
            chunk_id: chunk.chunk_id.clone(),
            claim_index: claim.index,
            kind: claim.kind.clone(),
            text: claim.text.clone(),
            anchor,
            extractor_digest: extractor_digest.to_owned(),
            // No reviewer output exists, so the journal credits none: the failed outcome and the
            // detail name the missing review until a retry records the real reply.
            reviewer_digest: None,
            action: None,
            reviewer_reason: None,
            outcome: outcome_name(ProposalOutcome::Failed).to_owned(),
            detail: Some(detail.to_owned()),
            retryable,
            candidate_id: None,
            capture_receipt_id: None,
            review_receipt_id: None,
            record_ids: Vec::new(),
            decision: None,
        };
        if let SpokeResult::Reject(reject) = ingest::record_proposal(connection, key, &row).await {
            return SpokeResult::Reject(reject);
        }
    }
    SpokeResult::Ok(())
}

/// The chunk's own coordinates, shared by both role payloads.
fn chunk_payload(chunk: &IngestChunk) -> Value {
    json!({
        "document_id": chunk.document_id,
        "version": chunk.version,
        "chunk_id": chunk.chunk_id,
        "byte_start": chunk.start,
        "byte_end": chunk.end,
        "digest": chunk.digest,
        "chunk_version": CHUNK_VERSION,
    })
}

/// The chunk's exact text, which is the only material a role is asked about.
fn span_text<'a>(chunk: &IngestChunk, document: &'a str) -> &'a str {
    let (Ok(start), Ok(end)) = (usize::try_from(chunk.start), usize::try_from(chunk.end)) else {
        return "";
    };
    document.get(start..end).unwrap_or_default()
}

fn extractor_payload(
    manifest: &IngestManifest,
    run_id: &str,
    chunk: &IngestChunk,
    document: &str,
) -> String {
    json!({
        "run_id": run_id,
        "intent": manifest.intent,
        "subject_id": manifest.subject_id,
        "methodology_version": manifest.methodology_version,
        "document": chunk_payload(chunk),
        "chunk_text": span_text(chunk, document),
    })
    .to_string()
}

fn reviewer_payload(
    manifest: &IngestManifest,
    run_id: &str,
    chunk: &IngestChunk,
    claims: &[ValidatedClaim],
    document: &str,
) -> String {
    let claims: Vec<Value> = claims
        .iter()
        .map(|claim| {
            json!({
                "index": claim.index,
                "kind": claim.kind,
                "content": { "text": claim.text },
                "anchor": {
                    "chunk_id": claim.anchor.chunk_id,
                    "byte_start": claim.anchor.byte_start,
                    "byte_end": claim.anchor.byte_end,
                },
            })
        })
        .collect();
    json!({
        "run_id": run_id,
        "intent": manifest.intent,
        "subject_id": manifest.subject_id,
        "methodology_version": manifest.methodology_version,
        "document": chunk_payload(chunk),
        "chunk_text": span_text(chunk, document),
        "claims": claims,
    })
    .to_string()
}

/// One role call a phase still owes, as the material its payload is built from.
enum RoleCall<'a> {
    Extract(&'a IngestChunk),
    Review(&'a IngestChunk, Vec<ValidatedClaim>),
}

/// One completed role call: its chunk ordinal, the claims a reviewer decided, and the reply.
type PhaseReply = (u32, Vec<ValidatedClaim>, Result<Value, SpiError>);

/// One completed role call as its thread hands it back: `Err(())` is a panic the seam mapped to
/// the phase's join failure.
type RoleOutcome = Result<PhaseReply, ()>;

/// The answers one phase has not taken yet, with the phase's waiter parked on them.
#[derive(Default)]
struct RoleReplies {
    state: Mutex<PhaseReplyState>,
}

#[derive(Default)]
struct PhaseReplyState {
    done: VecDeque<RoleOutcome>,
    waiters: Vec<Waker>,
}

impl RoleReplies {
    /// Hand one answer back and wake the phase waiting for it.
    fn push(&self, outcome: RoleOutcome) {
        let wakers = {
            let mut state = self.state.lock().expect("the role replies");
            state.done.push_back(outcome);
            std::mem::take(&mut state.waiters)
        };
        for waker in wakers {
            waker.wake();
        }
    }

    /// The next answer, in completion order.
    async fn pop(&self) -> Option<RoleOutcome> {
        poll_fn(|cx| {
            let mut state = self.state.lock().expect("the role replies");
            if let Some(outcome) = state.done.pop_front() {
                return Poll::Ready(Some(outcome));
            }
            if !state
                .waiters
                .iter()
                .any(|waker| waker.will_wake(cx.waker()))
            {
                state.waiters.push(cx.waker().clone());
            }
            Poll::Pending
        })
        .await
    }
}

/// The mark a phase's in-flight calls observe when the phase is dropped.
#[derive(Default)]
struct RoleCancellation {
    state: Mutex<RoleCancelState>,
    /// Signalled when an admitted provider poll leaves, so a cancellation can wait it out.
    idle: Condvar,
}

#[derive(Default)]
struct RoleCancelState {
    cancelled: bool,
    /// The next registration id, so a call can replace its own parked waker.
    next_id: u64,
    /// Provider polls admitted by the cancellation protocol and not yet returned.
    in_poll: usize,
    /// One waker per parked call, keyed by its registration id.
    parked: HashMap<u64, Waker>,
}

/// One call's handle on the phase mark: its registration id and whether it owns an admitted poll.
#[derive(Default)]
struct CallRegistration {
    id: Option<u64>,
    in_poll: bool,
}

impl RoleCancellation {
    /// Raise the mark and wake every call parked on its own provider.
    ///
    /// A provider poll already admitted is not preempted: the wait ends only once that poll
    /// returned, so no new poll can start after this returns.
    fn cancel(&self) {
        let wakers = {
            let mut state = self.state.lock().expect("the role cancellation");
            state.cancelled = true;
            while state.in_poll > 0 {
                state = self.idle.wait(state).expect("the role cancellation");
            }
            let mut wakers = Vec::with_capacity(state.parked.len());
            for (_, waker) in state.parked.drain() {
                wakers.push(waker);
            }
            wakers
        };
        for waker in wakers {
            waker.wake();
        }
    }

    fn cancelled(&self) -> bool {
        self.state.lock().expect("the role cancellation").cancelled
    }

    /// Admit one provider poll, answering `true` when the phase is already cancelled.
    fn begin_poll(&self, call: &mut CallRegistration) -> bool {
        let mut state = self.state.lock().expect("the role cancellation");
        if state.cancelled {
            return true;
        }
        state.in_poll += 1;
        call.in_poll = true;
        false
    }

    /// Leave the admitted poll and release a cancellation waiting for it.
    fn end_poll(&self, call: &mut CallRegistration) {
        if !call.in_poll {
            return;
        }
        let mut state = self.state.lock().expect("the role cancellation");
        call.in_poll = false;
        state.in_poll -= 1;
        if state.in_poll == 0 {
            self.idle.notify_all();
        }
    }

    /// Park this call for a cancellation wake, replacing what it already registered.
    ///
    /// The cancelled check and the registration are one critical section, so a cancellation can
    /// never land between them unheard.
    fn park(&self, call: &mut CallRegistration, waker: Waker) -> bool {
        let mut state = self.state.lock().expect("the role cancellation");
        if state.cancelled {
            return true;
        }
        let id = match call.id {
            Some(id) => id,
            None => {
                let id = state.next_id;
                state.next_id += 1;
                call.id = Some(id);
                id
            }
        };
        state.parked.insert(id, waker);
        false
    }

    /// Remove this call's registration once its provider answered.
    fn unpark(&self, call: &CallRegistration) {
        let Some(id) = call.id else {
            return;
        };
        let mut state = self.state.lock().expect("the role cancellation");
        state.parked.remove(&id);
    }

    /// How many calls are parked on the mark, for the registration regressions.
    #[cfg(test)]
    fn parked(&self) -> usize {
        self.state
            .lock()
            .expect("the role cancellation")
            .parked
            .len()
    }
}

/// The role calls of one phase, keeping at most `bound` of them in flight.
///
/// A payload exists only while its call is in flight and a reply is handed to the caller as soon as
/// it joins, so the caller checkpoints it before the phase ends; a slow later call never withholds
/// an earlier completed one, and neither the payloads nor the finished replies outgrow the bounded
/// working set.
///
/// Each call runs on its own plain thread, so a phase parked on a checkpoint or journal write never
/// stops the other calls already in flight. The thread never looks a runtime up: a host that
/// installed its executor gets the call on that executor through its own [`Completion`], so a
/// provider that needs the host's ambient runtime keeps it; a default or inline composition has no
/// host async facility, so the call is polled on the thread with the runtime-neutral driver. A
/// panic is caught at that boundary and answered as the phase's join failure. Dropping the phase
/// raises its cancellation mark, and each call drops its future at its next poll instead of handing
/// back a reply nobody reads.
#[derive(Clone)]
struct IngestJudgeProvenanceCtx {
    connection: ConnectionHandle,
    space_id: String,
    subject_id: String,
    requester: String,
    run_id: String,
}

struct RoleCalls<'a> {
    bound: usize,
    role: Role,
    manifest: &'a IngestManifest,
    run_id: &'a str,
    documents: &'a BTreeMap<&'a str, Arc<String>>,
    pending: std::vec::IntoIter<RoleCall<'a>>,
    reasoner: Arc<dyn Reasoner>,
    judge: Option<Arc<dyn Judge>>,
    judge_prov: Option<IngestJudgeProvenanceCtx>,
    services: HostServices,
    replies: Arc<RoleReplies>,
    cancellation: Arc<RoleCancellation>,
    in_flight: usize,
}

impl Drop for RoleCalls<'_> {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl<'a> RoleCalls<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        bound: NonZeroUsize,
        role: Role,
        manifest: &'a IngestManifest,
        run_id: &'a str,
        documents: &'a BTreeMap<&'a str, Arc<String>>,
        pending: Vec<RoleCall<'a>>,
        reasoner: Arc<dyn Reasoner>,
        judge: Option<Arc<dyn Judge>>,
        judge_prov: Option<IngestJudgeProvenanceCtx>,
        services: HostServices,
    ) -> Self {
        Self {
            bound: bound.get(),
            role,
            manifest,
            run_id,
            documents,
            pending: pending.into_iter(),
            reasoner,
            judge,
            judge_prov,
            services,
            replies: Arc::new(RoleReplies::default()),
            cancellation: Arc::new(RoleCancellation::default()),
            in_flight: 0,
        }
    }

    /// The next completed reply, after filling the free slots of the bounded set.
    async fn next(&mut self) -> Option<SpokeResult<PhaseReply>> {
        while self.in_flight < self.bound {
            let Some(call) = self.pending.next() else {
                break;
            };
            let (chunk, claims, payload) = match call {
                RoleCall::Extract(chunk) => {
                    let Some(document) = self.documents.get(chunk.document_id.as_str()) else {
                        return Some(internal("a chunk names a document the manifest does not"));
                    };
                    (
                        chunk,
                        Vec::new(),
                        extractor_payload(self.manifest, self.run_id, chunk, document),
                    )
                }
                RoleCall::Review(chunk, claims) => {
                    let Some(document) = self.documents.get(chunk.document_id.as_str()) else {
                        return Some(internal("a chunk names a document the manifest does not"));
                    };
                    let payload =
                        reviewer_payload(self.manifest, self.run_id, chunk, &claims, document);
                    (chunk, claims, payload)
                }
            };
            let ordinal = chunk.ordinal;
            let chunk_id = chunk.chunk_id.clone();
            let role = self.role;
            let reasoner = Arc::clone(&self.reasoner);
            let judge = self.judge.clone();
            let judge_prov = self.judge_prov.clone();
            let services = self.services.clone();
            let replies = Arc::clone(&self.replies);
            let cancellation = Arc::clone(&self.cancellation);
            self.in_flight += 1;
            // One thread per in-flight call: the phase's checkpoint and journal awaits never park
            // the provider calls already running, and the panic boundary is this thread's own.
            std::thread::spawn(move || {
                let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Some(ref judge) = judge {
                        drive_role_call_with_judge(
                            &services,
                            role,
                            &reasoner,
                            judge,
                            judge_prov,
                            &chunk_id,
                            payload,
                            ordinal,
                            claims,
                            &cancellation,
                        )
                    } else {
                        drive_role_call(
                            &services,
                            role,
                            &reasoner,
                            payload,
                            ordinal,
                            claims,
                            &cancellation,
                        )
                    }
                }));
                match answer {
                    Ok(Ok(Some(reply))) => replies.push(Ok(reply)),
                    // A cancelled phase reads nothing back, so the dropped future is the cleanup.
                    Ok(Ok(None)) => {}
                    Ok(Err(())) | Err(_) => replies.push(Err(())),
                }
            });
        }
        if self.in_flight == 0 {
            return None;
        }
        let outcome = self.replies.pop().await?;
        self.in_flight -= 1;
        Some(match outcome {
            Ok(reply) => SpokeResult::Ok(reply),
            Err(()) => internal("a role call failed to join: the role call panicked"),
        })
    }
}

/// Run one role call where the host says async work belongs.
///
/// A host that installed an executor receives the call through its own [`Completion`], so a
/// provider that needs the host's ambient runtime keeps it and the thread waits for that executor.
/// A default or inline composition has no host async facility, so the call is polled here with the
/// runtime-neutral driver. `Ok(None)` is a call the dropped phase no longer reads; `Err(())` is a
/// panic or a host join failure.
fn drive_role_call(
    services: &HostServices,
    role: Role,
    reasoner: &Arc<dyn Reasoner>,
    payload: String,
    ordinal: u32,
    claims: Vec<ValidatedClaim>,
    cancellation: &Arc<RoleCancellation>,
) -> Result<Option<PhaseReply>, ()> {
    // The phase may have been dropped before this call started: never submit work nobody reads.
    if cancellation.cancelled() {
        return Ok(None);
    }
    let reasoner = Arc::clone(reasoner);
    let work = async move {
        let request = match role {
            Role::Extractor => methodology::extract_request(&payload),
            Role::Reviewer => methodology::review_request(&payload),
        };
        let reply = reasoner.reason_structured(request).await;
        (ordinal, claims, reply)
    };
    if services.completion_is_inline() {
        return Ok(futures_executor::block_on(poll_cancellable(
            work,
            Arc::clone(cancellation),
        )));
    }
    // The phase's mark travels into the host-submitted future: the host executor polls the call
    // with the same cancellation protocol, and answers a cancelled outcome through the erased
    // completion instead of a reply nobody reads.
    let cancellation = Arc::clone(cancellation);
    let task = Box::pin(async move {
        Box::new(poll_cancellable(work, cancellation).await) as Box<dyn Any + Send>
    });
    let answer = services
        .completion()
        .complete_erased(task)
        .map_err(|_| ())?;
    answer
        .downcast::<Option<PhaseReply>>()
        .map(|outcome| *outcome)
        .map_err(|_| ())
}

/// Persist one zero-migration `OD-005` judge provenance row inside an active
/// SQLite write transaction so checkpoint state and provenance commit or roll back together.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_ingest_judge_provenance_in(
    transaction: &mut TransactionGuard<'_>,
    space_id: &str,
    subject_id: &str,
    requester: &str,
    run_id: &str,
    target_id: &str,
    call_index: usize,
    provenance: &JudgeProvenance,
) -> Result<(), SpiError> {
    let space = SpaceId::new(space_id.to_owned());
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let digest = blake3::hash(
        format!(
            "{space_id}:{subject_id}:{run_id}:{target_id}:{call_index}:{}:{}",
            provenance.model, provenance.route
        )
        .as_bytes(),
    )
    .to_hex();
    let receipt_id = format!("jdg_{}", &digest.as_str()[..24]);
    let mut result = serde_json::to_value(provenance)
        .map_err(|error| SpiError::InvalidInput(format!("judge provenance encode: {error}")))?;
    if let Some(object) = result.as_object_mut() {
        object.insert("target_id".to_string(), json!(target_id));
    }
    let existing = SqliteMemoryRepository
        .journal_intent(transaction, &space, &receipt_id)
        .await
        .map_err(|error| SpiError::JudgeFailed(format!("judge provenance read failed: {error}")))?;
    if existing.is_none() {
        let marker = mindcore_base::ir::MemoryJournalRow {
            seq: 0,
            receipt_id,
            space_id: space,
            subject_id: mindcore_base::ids::SubjectId::new(subject_id.to_owned()),
            requester: CallerId::new(requester.to_owned()),
            operation: "mindcore.judge.decision".to_string(),
            idempotency_key: Some(run_id.to_owned()),
            state: "applied".to_string(),
            targets: Vec::new(),
            result: Some(result),
            created_at: now.clone(),
            updated_at: now,
        };
        SqliteMemoryRepository
            .insert_journal_intent(transaction, &marker)
            .await
            .map_err(|error| {
                SpiError::JudgeFailed(format!("judge provenance insert failed: {error}"))
            })?;
    }
    Ok(())
}

/// Persist zero-migration `OD-005` judge provenance for an `ingest` decision inside
/// `memory_journal` (`op = "mindcore.judge.decision"`, `receipt_id = "jdg_<blake3 24hex>"`).
///
/// `call_index` distinguishes multiple Judge calls targeting the same chunk and route
/// (e.g. multiple claims in one chunk sharing `"judge_ingest_review_accept"`), while
/// preserving exact idempotency on replay.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_ingest_judge_provenance(
    connection: &ConnectionHandle,
    space_id: &str,
    subject_id: &str,
    requester: &str,
    run_id: &str,
    target_id: &str,
    call_index: usize,
    provenance: &JudgeProvenance,
) -> Result<(), SpiError> {
    let mut lease = connection
        .acquire()
        .await
        .map_err(|_| SpiError::JudgeFailed("storage unavailable for judge provenance".into()))?;
    let mut transaction = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
        .await
        .map_err(|error| {
            SpiError::JudgeFailed(format!("judge provenance transaction failed: {error}"))
        })?;
    if let Err(error) = record_ingest_judge_provenance_in(
        &mut transaction,
        space_id,
        subject_id,
        requester,
        run_id,
        target_id,
        call_index,
        provenance,
    )
    .await
    {
        let _ = transaction.rollback().await;
        return Err(error);
    }
    transaction
        .commit()
        .await
        .map_err(|error| SpiError::JudgeFailed(format!("judge provenance commit failed: {error}")))
}

/// Evaluate each extracted claim in an `IngestReview` payload with `judge`.
///
/// Returns `Ok(Some((value, provenances)))` when every claim resolves to a
/// high-certainty `accept` or `reject` decision without redlines or revision
/// requests; returns `Ok(None)` when any claim must escalate to `Reasoner`;
/// propagates any `SpiError` unchanged (never coerces errors to `reject` or `accept`).
pub(crate) async fn try_judge_ingest_review(
    judge: &dyn Judge,
    payload: &str,
    include_kind_field: bool,
) -> Result<Option<(Value, Vec<JudgeProvenance>)>, SpiError> {
    let Ok(parsed) = serde_json::from_str::<Value>(payload) else {
        return Ok(None);
    };
    let (items, source_context): (&[Value], Value) = if let (Some(claims), Some(chunk_text)) = (
        parsed.get("claims").and_then(Value::as_array),
        parsed.get("chunk_text").and_then(Value::as_str),
    ) {
        (claims.as_slice(), Value::String(chunk_text.to_owned()))
    } else if let (Some(judgments), Some(batch_items)) = (
        parsed.get("judgments").and_then(Value::as_array),
        parsed.get("batch_items"),
    ) {
        // Judgment review leg (`document_id: None`, `reviewer_schema_for(false)`).
        let current = parsed
            .get("current_judgments")
            .cloned()
            .unwrap_or_else(|| json!([]));
        (
            judgments.as_slice(),
            json!({ "batch_items": batch_items, "current_judgments": current }),
        )
    } else {
        return Ok(None);
    };
    if items.is_empty() {
        return Ok(None);
    }
    let criteria = compose_ingest_review_judge_criteria()?;
    let thresholds = JudgeThresholds::default();
    let mut decisions = Vec::with_capacity(items.len());
    let mut provenances = Vec::with_capacity(items.len());
    for claim in items {
        let Some(index) = claim.get("index").and_then(Value::as_u64) else {
            return Ok(None);
        };
        let request = JudgeRequest {
            model: None,
            state: json!({
                "claim": claim,
                "source_chunk": &source_context,
            }),
            questions: criteria.questions.clone(),
            assets: None,
        };
        let response = judge.evaluate(&request).await?;
        validate_judge_response(&request, &response)?;
        let (action, reason, route) =
            match evaluate_ingest_review_judge(&criteria, &response, &thresholds)? {
                IngestReviewJudgeOutcome::Accept { reason } => {
                    ("accept", reason, "judge_ingest_review_accept")
                }
                IngestReviewJudgeOutcome::Reject { reason } => {
                    ("reject", reason, "judge_ingest_review_reject")
                }
                IngestReviewJudgeOutcome::EscalateToReasoner { .. } => return Ok(None),
            };
        provenances.push(JudgeProvenance::from_response(
            &criteria, &response, route, false, None,
        ));
        let mut entry = serde_json::Map::new();
        entry.insert("index".to_owned(), json!(index));
        entry.insert("action".to_owned(), json!(action));
        entry.insert("reason".to_owned(), json!(reason));
        if include_kind_field {
            entry.insert("kind".to_owned(), Value::Null);
        }
        entry.insert("content".to_owned(), Value::Null);
        decisions.push(Value::Object(entry));
    }
    Ok(Some((json!({ "decisions": decisions }), provenances)))
}

#[allow(clippy::too_many_arguments)]
fn drive_role_call_with_judge(
    services: &HostServices,
    role: Role,
    reasoner: &Arc<dyn Reasoner>,
    judge: &Arc<dyn Judge>,
    judge_prov: Option<IngestJudgeProvenanceCtx>,
    chunk_id: &str,
    payload: String,
    ordinal: u32,
    claims: Vec<ValidatedClaim>,
    cancellation: &Arc<RoleCancellation>,
) -> Result<Option<PhaseReply>, ()> {
    if cancellation.cancelled() {
        return Ok(None);
    }
    if !matches!(role, Role::Reviewer) {
        return drive_role_call(
            services,
            role,
            reasoner,
            payload,
            ordinal,
            claims,
            cancellation,
        );
    }
    let reasoner = Arc::clone(reasoner);
    let judge = Arc::clone(judge);
    let chunk_id = chunk_id.to_owned();
    let work = async move {
        let reply = match try_judge_ingest_review(judge.as_ref(), &payload, false).await {
            Ok(Some((value, provenances))) => {
                if let Some(ctx) = judge_prov {
                    for (call_index, prov) in provenances.iter().enumerate() {
                        if let Err(err) = record_ingest_judge_provenance(
                            &ctx.connection,
                            &ctx.space_id,
                            &ctx.subject_id,
                            &ctx.requester,
                            &ctx.run_id,
                            &chunk_id,
                            call_index,
                            prov,
                        )
                        .await
                        {
                            return (ordinal, claims, Err(err));
                        }
                    }
                }
                Ok(value)
            }
            Ok(None) => {
                let request = methodology::review_request(&payload);
                reasoner.reason_structured(request).await
            }
            Err(error) => Err(error),
        };
        (ordinal, claims, reply)
    };
    if services.completion_is_inline() {
        return Ok(futures_executor::block_on(poll_cancellable(
            work,
            Arc::clone(cancellation),
        )));
    }
    let cancellation = Arc::clone(cancellation);
    let task = Box::pin(async move {
        Box::new(poll_cancellable(work, cancellation).await) as Box<dyn Any + Send>
    });
    let answer = services
        .completion()
        .complete_erased(task)
        .map_err(|_| ())?;
    answer
        .downcast::<Option<PhaseReply>>()
        .map(|outcome| *outcome)
        .map_err(|_| ())
}

/// Test-only: a pause between a poll's admission and the provider poll, armed per call thread, so a
/// regression can force a cancellation into exactly that window.
#[cfg(test)]
mod admission_probe {
    use std::cell::RefCell;
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Condvar, Mutex};

    /// The "admitted" signal and the release switch one armed pause waits on.
    pub(crate) type Probe = (Sender<()>, Arc<(Mutex<bool>, Condvar)>);

    thread_local! {
        static ARMED: RefCell<Option<Probe>> = const { RefCell::new(None) };
    }

    /// Arm the pause on this thread: its next admitted provider poll parks here once.
    pub(crate) fn arm(probe: Probe) {
        ARMED.with(|armed| *armed.borrow_mut() = Some(probe));
    }

    /// Park after the poll admission, before the provider is polled.
    pub(crate) fn pause() {
        let probe = ARMED.with(|armed| armed.borrow_mut().take());
        let Some((entered, release)) = probe else {
            return;
        };
        let _ = entered.send(());
        let (lock, wake) = &*release;
        let mut released = lock.lock().expect("the admission probe");
        while !*released {
            released = wake.wait(released).expect("the admission probe");
        }
    }
}

/// One admitted provider poll: leaving it (including by unwind) releases the cancellation wait.
struct PollAdmission<'a> {
    cancellation: &'a RoleCancellation,
    call: &'a mut CallRegistration,
}

impl Drop for PollAdmission<'_> {
    fn drop(&mut self) {
        self.cancellation.end_poll(self.call);
    }
}

/// Poll one role call under its phase's cancellation mark.
///
/// The mark is checked before the provider is polled; when the provider is pending the wake
/// registration and the cancelled check are one critical section, and the registration is removed
/// when the call answers. `None` is the cancelled outcome both drivers hand back.
fn poll_cancellable<F: Future<Output = PhaseReply>>(
    work: F,
    cancellation: Arc<RoleCancellation>,
) -> impl Future<Output = Option<PhaseReply>> {
    let mut work = Box::pin(work);
    let mut call = CallRegistration::default();
    poll_fn(move |cx| {
        // Admission and cancellation are serialized on the mark's one lock: no new provider poll
        // starts once a cancellation returned, and an admitted poll is never preempted.
        if cancellation.begin_poll(&mut call) {
            return Poll::Ready(None);
        }
        // The admission exits on unwind too: a panicking provider must not leave the mark waiting
        // for a poll that will never return.
        let ready = {
            let _admission = PollAdmission {
                cancellation: &cancellation,
                call: &mut call,
            };
            #[cfg(test)]
            admission_probe::pause();
            work.as_mut().poll(cx)
        };
        match ready {
            Poll::Ready(reply) => {
                cancellation.unpark(&call);
                Poll::Ready(Some(reply))
            }
            Poll::Pending => {
                if cancellation.park(&mut call, cx.waker().clone()) {
                    Poll::Ready(None)
                } else {
                    Poll::Pending
                }
            }
        }
    })
}

/// The complete report of one run, read only from what the journal holds.
fn report_of(
    run: &IngestRun,
    manifest: &IngestManifest,
    collection: &str,
    proposals: &[ProposalRow],
) -> SpokeResult<IngestReport> {
    let mut chunks = Vec::with_capacity(run.chunks.len());
    for chunk in &run.chunks {
        chunks.push(IngestChunkReport {
            chunk_id: chunk.chunk_id.clone(),
            document_id: chunk.document_id.clone(),
            version: chunk.version,
            ordinal: chunk.ordinal,
            byte_start: chunk.start,
            byte_end: chunk.end,
            digest: chunk.digest.clone(),
            state: chunk.state.clone(),
            extractor_digest: chunk.extractor_digest.clone(),
            reviewer_digest: chunk.reviewer_digest.clone(),
            reason: chunk.reason.clone(),
        });
    }
    let mut entries = Vec::with_capacity(proposals.len());
    for proposal in proposals {
        let action = match proposal.action.as_deref() {
            Some(action) => match parse_action(action) {
                SpokeResult::Ok(action) => Some(action),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
            None => None,
        };
        let outcome = match parse_outcome(&proposal.outcome) {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let anchor: ValidatedAnchor = match serde_json::from_value(proposal.anchor.clone()) {
            Ok(anchor) => anchor,
            Err(_) => return internal("the journaled proposal anchor is not readable"),
        };
        entries.push(IngestProposalReport {
            proposal_id: proposal.proposal_id.clone(),
            chunk_id: proposal.chunk_id.clone(),
            index: proposal.claim_index,
            kind: proposal.kind.clone(),
            text: proposal.text.clone(),
            anchor,
            extractor_digest: proposal.extractor_digest.clone(),
            reviewer_digest: proposal.reviewer_digest.clone(),
            action,
            reason: proposal.reviewer_reason.clone(),
            outcome,
            detail: proposal.detail.clone(),
            candidate_id: proposal.candidate_id.clone(),
            record_ids: proposal.record_ids.clone(),
        });
    }
    SpokeResult::Ok(IngestReport {
        run_id: run.run_id.clone(),
        // The descriptor the run was prompted under, not the one this build carries: a rebuilt
        // report must state the provenance the journal recorded.
        methodology: Methodology {
            methodology_version: manifest.methodology_version.clone(),
            prompt_version: manifest.prompt_version,
            chunk_version: manifest.chunk_version.clone(),
        },
        collection: collection.to_owned(),
        extractor: manifest.extractor.clone(),
        reviewer: manifest.reviewer.clone(),
        settlement_policy: manifest.settlement_policy.clone(),
        concurrency: manifest.concurrency,
        sources: manifest.sources.clone(),
        chunks,
        proposals: entries,
    })
}

/// The envelope's fixed summary line; it names the stored form, not the source.
const ENVELOPE_SUMMARY: &str = "canonical source envelope";

/// The envelope fence through its version token and encoding: the writer and the reader spell the
/// fence through these two halves, so a version the reader does not know is a refusal rather than
/// a silent misread.
const ENVELOPE_FENCE: &str = "~~~mindcore-source-envelope v";
const ENVELOPE_ENCODING: &str = " encoding=base64 length=";

/// The envelope version this build writes. Version 2 adds the searchable prose section; version 1
/// wrote the base64 fence and nothing else, and both still read back.
const ENVELOPE_VERSION: &str = "2";
/// The envelope version an earlier build wrote. A declaration recorded then replays in it.
const ENVELOPE_VERSION_V1: &str = "1";

/// Which envelope encoding a document item carries. New writes use [`EnvelopeFormat::Current`]; a
/// retained batch declaration keeps the [`EnvelopeFormat::Legacy`] form it was bound in, so the
/// same sources replay to the same request digest.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EnvelopeFormat {
    Current,
    Legacy,
}

impl EnvelopeFormat {
    fn version(self) -> &'static str {
        match self {
            EnvelopeFormat::Current => ENVELOPE_VERSION,
            EnvelopeFormat::Legacy => ENVELOPE_VERSION_V1,
        }
    }
}

/// The one section the envelope offers to search. Its id is fixed, so a document has at most one.
const ENVELOPE_SECTION: &str = "## source text {#source kind=text}";

/// The canonical source envelope for one id and its exact bytes: a document the unchanged
/// compiler accepts, holding a base64 copy of the source in one fenced block and, after it, one
/// ordinary section carrying a searchable projection of the same text.
///
/// The document grammar admits only canonical Markdown, so ordinary text carries no metadata
/// block; base64 also keeps fence text, CRLF, lone CR, trailing whitespace and overlong lines out
/// of the grammar's way, and it stays the only authority `restore_source` reads — the prose
/// section is a lossy projection for ranking and is never reversed. The envelope is
/// deterministic — the same id and bytes always yield the same document — so a batch replay
/// answers the same request digest.
///
/// `version` is explicit: version 1 wrote the base64 fence alone and version 2 appends the
/// searchable prose section, so a retained declaration replays in the version it was written in
/// and the same sources keep the same request digest.
fn source_envelope_versioned(version: &str, entry_id: &str, bytes: &[u8]) -> String {
    let base = format!(
        "---\ncanonical_path: docs/{entry_id}\nsummary: {ENVELOPE_SUMMARY}\nkind: source\n---\n\n\
         # Source document\n\n\
         {ENVELOPE_FENCE}{version}{ENVELOPE_ENCODING}{}\n{}\n~~~\n",
        bytes.len(),
        BASE64.encode(bytes),
    );
    if version == ENVELOPE_VERSION_V1 {
        return base;
    }
    format!("{base}\n{ENVELOPE_SECTION}\n\n{}", envelope_prose(bytes))
}

/// The source's text as one deterministic, lossy canonical section body: the projection search
/// ranks, never the bytes a reader restores.
///
/// Line breaks are normalised (`\r\n` and a lone `\r` both end a line), control characters are
/// replaced before any trimming, a trailing space or tab is dropped, `<` is escaped so no stored
/// text is inline HTML, and a line whose container content could open a heading, a fence or a
/// setext underline is escaped, so no source text can inject structure into the envelope.
/// Normalising first matters: a form feed at the end of a line becomes a space and is then
/// trimmed, instead of becoming a trailing space the compiler rejects. Ordinary prose keeps its
/// words, which is what makes the encrypted copy searchable at all.
fn envelope_prose(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut prose = String::with_capacity(text.len());
    for (position, line) in text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .enumerate()
    {
        if position > 0 {
            prose.push('\n');
        }
        let line: String = line
            .chars()
            .map(|character| match character {
                // Control characters are not text the grammar or the tokenizer read.
                control if control.is_control() && control != '\t' => ' ',
                other => other,
            })
            .collect();
        let line = line.trim_end_matches([' ', '\t']);
        let marker = structural_marker(line);
        for (index, character) in line.char_indices() {
            if Some(index) == marker {
                prose.push('\\');
            }
            if character == '<' {
                prose.push_str("&lt;");
            } else {
                prose.push(character);
            }
        }
    }
    prose
}

/// The byte offset where `line` could open a Markdown block, after the container markers a list
/// item or blockquote may carry: indentation, one or more `>` quotes, unordered and ordered list
/// markers and a task box. At the first content byte, a `#`, `~` or backtick marker is escaped,
/// and so is a thematic break or a `-`/`=` line that is a setext underline or a rule. One backslash
/// at that offset keeps the marker literal text; a marker inside a container is escaped where it
/// sits.
fn structural_marker(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut offset = 0;
    loop {
        while matches!(bytes.get(offset), Some(b' ' | b'\t')) {
            offset += 1;
        }
        // A thematic break (`***`, `* * *`, `- - -`, `___`) opens a rule in whatever container
        // holds it, whichever marker it uses, and the compiler's own predicate decides that line.
        if crate::knowledge::compiler::thematic_break(&bytes[offset..]) {
            return Some(offset);
        }
        // A line that is only `-` or `=` is a setext underline or a rule in whatever container
        // holds it, so it must be escaped before `-` could be read as an empty list marker.
        if matches!(bytes.get(offset), Some(b'-' | b'=')) {
            let marker = bytes[offset];
            if bytes[offset..].iter().all(|byte| *byte == marker) {
                return Some(offset);
            }
        }
        match bytes.get(offset) {
            Some(b'>') => {
                offset += 1;
            }
            Some(b'-' | b'+' | b'*') if item_content(bytes, offset + 1) => {
                offset += 1;
            }
            Some(b'[') if task_box(bytes, offset) => {
                offset += 3;
            }
            Some(byte) if byte.is_ascii_digit() => {
                let digits = bytes[offset..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
                if digits > 9
                    || !matches!(bytes.get(offset + digits), Some(b'.' | b')'))
                    || !item_content(bytes, offset + digits + 1)
                {
                    return None;
                }
                offset += digits + 1;
            }
            Some(b'#' | b'~' | b'`') => return Some(offset),
            _ => return None,
        }
    }
}

/// Whether the byte at `at` follows a list marker: a space, a tab or the end of the line.
fn item_content(bytes: &[u8], at: usize) -> bool {
    matches!(bytes.get(at), None | Some(b' ' | b'\t'))
}

/// Whether `[ ]`, `[x]` or `[X]` starts at `at` and is followed by a list item's content.
fn task_box(bytes: &[u8], at: usize) -> bool {
    matches!(bytes.get(at + 1), Some(b' ' | b'x' | b'X'))
        && bytes.get(at + 2) == Some(&b']')
        && item_content(bytes, at + 3)
}

/// The exact source bytes `entry_id`'s envelope carries, or a refusal when the version is not the
/// canonical envelope this id produces.
///
/// Both envelope versions read back: version 1 ends at its fence, version 2 carries the prose
/// section after it. The prose is never read — the base64 copy is the only authority for bytes.
fn restore_source(entry_id: &str, document: &str) -> SpokeResult<String> {
    let header = format!(
        "---\ncanonical_path: docs/{entry_id}\nsummary: {ENVELOPE_SUMMARY}\nkind: source\n---\n\n\
         # Source document\n\n{ENVELOPE_FENCE}"
    );
    let Some(rest) = document.strip_prefix(header.as_str()) else {
        return corrupt_envelope();
    };
    let Some((version, rest)) = rest.split_once(ENVELOPE_ENCODING) else {
        return corrupt_envelope();
    };
    if version != "1" && version != ENVELOPE_VERSION {
        return corrupt_envelope();
    }
    let Some((length, rest)) = rest.split_once('\n') else {
        return corrupt_envelope();
    };
    let Some((encoded, tail)) = rest.split_once("\n~~~\n") else {
        return corrupt_envelope();
    };
    let Ok(parsed) = length.parse::<usize>() else {
        return corrupt_envelope();
    };
    // Canonical decimal is the only spelling the writer emits; `01` and `+1` parse to the same
    // number, so the token itself has to match the parsed value's rendering.
    if parsed.to_string() != length {
        return corrupt_envelope();
    }
    let Ok(bytes) = BASE64.decode(encoded) else {
        return corrupt_envelope();
    };
    if bytes.len() != parsed {
        return corrupt_envelope();
    }
    // The reader accepts exactly what the deterministic writer emits. Version 1 ends at its
    // fence. Version 2's tail is the fixed section heading over the projection of these same
    // bytes, so any other tail — an appended section, a rewritten projection, trailing text — is
    // not that envelope, even though the fenced bytes would still decode.
    if version == "1" {
        if !tail.is_empty() {
            return corrupt_envelope();
        }
    } else if tail != format!("\n{ENVELOPE_SECTION}\n\n{}", envelope_prose(&bytes)) {
        return corrupt_envelope();
    }
    match String::from_utf8(bytes) {
        Ok(source) => SpokeResult::Ok(source),
        Err(_) => spoke_reject(
            SpokeRejectCode::InvalidInput,
            "the pinned source envelope is not UTF-8 text",
            None,
        ),
    }
}

fn corrupt_envelope<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        "the pinned document version is not a canonical source envelope",
        None,
    )
}

/// One source an import declares: the entry the gate will see, the digest of its exact bytes and
/// the optional display path the new contract carries beside them.
struct DeclaredSource<'a> {
    entry_id: String,
    digest: String,
    bytes: &'a str,
    path: Option<&'a str>,
}

impl<'a> DeclaredSource<'a> {
    /// An existing [`SourceDocument`]: the caller names the entry and carries no path.
    fn of_document(source: &'a SourceDocument) -> Self {
        Self {
            entry_id: source.entry_id.clone(),
            digest: blake3::hash(source.bytes.as_bytes()).to_hex().to_string(),
            bytes: &source.bytes,
            path: None,
        }
    }

    /// A new-contract [`SourceDocumentInput`]: the library derives the entry and keeps the path.
    fn of_input(document: &'a SourceDocumentInput) -> Self {
        let identity = source_identity(&document.bytes);
        Self {
            entry_id: identity.entry_id,
            digest: identity.digest,
            bytes: &document.bytes,
            path: document.path.as_deref(),
        }
    }
}

/// The declared items of either source shape, in declared order: the label rule is checked before
/// the gate's declaration so a half-labelled id refuses without pinning the identity. The
/// caller's live grant has already been read, so this parse never runs for a revoked caller.
fn declared_items(
    sources: &[DeclaredSource<'_>],
    format: EnvelopeFormat,
) -> SpokeResult<Vec<DocumentItem<'static>>> {
    let mut items = Vec::with_capacity(sources.len());
    for source in sources {
        match source_item_in(&source.entry_id, source.bytes, source.path, None, format) {
            SpokeResult::Ok(item) => items.push(item),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    SpokeResult::Ok(items)
}

/// One source as the gate's declared item: the reserved label checked, then its canonical source
/// envelope. Both the batch import and a single facade document write build their item here, so
/// one source is declared identically whichever surface admitted it.
pub(crate) fn source_item(
    source: &SourceDocument,
    base: Option<u64>,
) -> SpokeResult<DocumentItem<'static>> {
    source_item_in(
        &source.entry_id,
        &source.bytes,
        None,
        base,
        EnvelopeFormat::Current,
    )
}

fn source_item_in(
    entry_id: &str,
    bytes: &str,
    path: Option<&str>,
    base: Option<u64>,
    format: EnvelopeFormat,
) -> SpokeResult<DocumentItem<'static>> {
    let Some(suffix) = entry_id.strip_prefix(DOCUMENT_PREFIX) else {
        return SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: format!("a {DOCUMENT_TYPE} entry id must start with {DOCUMENT_PREFIX}"),
            details: Some(Map::from_iter([(
                "reason".to_owned(),
                Value::String(DOCUMENT_LABEL_INVALID.to_owned()),
            )])),
        });
    };
    if let SpokeResult::Reject(reject) = validate_source_id(entry_id, suffix) {
        return SpokeResult::Reject(reject);
    }
    let entry = match source_entry(entry_id, path) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    SpokeResult::Ok(DocumentItem {
        item_id: entry_id.to_owned(),
        entry,
        collection: None,
        base,
        bytes: Some(
            source_envelope_versioned(format.version(), entry_id, bytes.as_bytes()).into_bytes(),
        ),
    })
}

/// The most bytes a source entry id may occupy. The envelope writes the id into a metadata line
/// and a `canonical_path`, so the domain is fixed here before any envelope exists.
const MAX_SOURCE_ID_BYTES: usize = 200;

/// Refuse an entry id whose bytes would not survive the envelope it is written into: the reserved
/// prefix with a nonempty suffix, at most [`MAX_SOURCE_ID_BYTES`] bytes, no whitespace or control
/// characters, and neither metadata nor fence delimiter. `suffix` is the id's own tail after the
/// reserved prefix, which the caller already split off.
fn validate_source_id(entry_id: &str, suffix: &str) -> SpokeResult<()> {
    if suffix.is_empty() {
        return invalid("a source document id needs a nonempty suffix after spec.");
    }
    if entry_id.len() > MAX_SOURCE_ID_BYTES {
        return invalid(format!(
            "the source document id is {} bytes; the domain is at most {MAX_SOURCE_ID_BYTES}",
            entry_id.len()
        ));
    }
    if entry_id
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return invalid("a source document id carries no whitespace or control characters");
    }
    if entry_id.contains("---") || entry_id.contains("~~~") {
        return invalid("a source document id carries no metadata or fence delimiter");
    }
    SpokeResult::Ok(())
}

/// The document entry the gate projects: a confirmed document with its own source anchor. A path,
/// when the new contract carried one, rides in `source_anchor.extensions.mindcore.path`; without
/// it the anchor is exactly the one an existing import declared.
fn source_entry(entry_id: &str, path: Option<&str>) -> SpokeResult<KnowledgeEntry> {
    if let SpokeResult::Reject(reject) = validate_source_path(path) {
        return SpokeResult::Reject(reject);
    }
    let mut namespace = Map::new();
    if let Some(path) = path {
        namespace.insert(PATH_MEMBER.to_owned(), Value::String(path.to_owned()));
    }
    let mut anchor_extensions = Map::new();
    anchor_extensions.insert(PATH_ANCHOR_NAMESPACE.to_owned(), Value::Object(namespace));
    let anchor_extensions = Value::Object(anchor_extensions);
    match serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": DOCUMENT_TYPE,
        "canonical_name": format!("docs/{entry_id}.md"),
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": anchor_extensions,
        },
    })) {
        Ok(entry) => SpokeResult::Ok(entry),
        Err(error) => spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!("the source document entry is invalid: {error}"),
            None,
        ),
    }
}

/// The display path a source declares, refused when the public contract cannot promise it. Every
/// declared path rides through this one rule, a pathless source trivially.
fn validate_source_path(path: Option<&str>) -> SpokeResult<()> {
    if let Some(path) = path {
        if let Err(reason) = mindcore_base::knowledge::validate_display_path(path) {
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                format!("the source display path is invalid: {reason}"),
                None,
            );
        }
    }
    SpokeResult::Ok(())
}

/// The source-anchor extension namespace and the member that carries a document's display path.
const PATH_ANCHOR_NAMESPACE: &str = "mindcore";
const PATH_MEMBER: &str = "path";

/// The display path a document's declared source anchor carries, when it carries one. The typed
/// access keeps the extension namespace and member one definition, so a future rename cannot leave
/// the read answering nothing.
fn declared_path(entry: &KnowledgeEntry) -> Option<String> {
    let namespace = entry
        .source_anchor
        .as_ref()?
        .extensions
        .0
        .get(&path_anchor_key())?;
    let path = namespace.get(PATH_MEMBER)?.as_str()?;
    // A row written before the bound existed is not a display path the contract can answer.
    mindcore_base::knowledge::validate_display_path(path)
        .is_ok()
        .then(|| path.to_owned())
}

fn path_anchor_key() -> spoke_schemas::knowledge_entry::ExtensionKey {
    PATH_ANCHOR_NAMESPACE
        .try_into()
        .expect("the source anchor namespace matches the extension grammar")
}

/// The committed documents in declared order, projected from the gate's own outcomes.
fn admitted(
    receipt: &BatchReceipt,
    sources: &[DeclaredSource<'_>],
) -> SpokeResult<Vec<AdmittedDocument>> {
    let mut documents = Vec::with_capacity(receipt.committed.len());
    for committed in &receipt.committed {
        let Some(source) = sources.get(committed.position) else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the gate answered a position this import did not declare",
                None,
            );
        };
        let CommittedIdentity::Document {
            entry_id,
            version,
            commit,
            ..
        } = &committed.identity
        else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the gate answered a non-document identity for a document batch",
                None,
            );
        };
        if entry_id != &source.entry_id {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the gate answered a document this import did not declare",
                None,
            );
        }
        documents.push(AdmittedDocument {
            entry_id: entry_id.clone(),
            version: *version,
            commit: commit.clone(),
            digest: source.digest.clone(),
        });
    }
    SpokeResult::Ok(documents)
}

/// One import source whose receipt and pinned bytes have been verified for this run.
struct VerifiedSource {
    document_id: String,
    version: u64,
    digest: String,
    bytes: String,
}

/// The chunking scheme the v1 run's spans and identities are fixed under.
pub const CHUNK_VERSION: &str = "utf8-lines-v1";

/// The chunking scheme a fresh production run fixes: adjacent complete lines gathered greedily up
/// to the byte target, so evidence that spans lines in a short document stays citable within one
/// chunk instead of being split at its first newline. Its partition differs from [`CHUNK_VERSION`],
/// so it has its own identity and never reinterprets a v1 run's stored spans.
pub(crate) const PRODUCTION_CHUNK_VERSION: &str = "utf8-window-v1";

/// The byte target a chunk is cut at when a line crosses it.
const CHUNK_TARGET: usize = 4096;

/// The immutable manifest of one run, built only from verified sources.
fn manifest_of(request: &StartIngest, sources: &[VerifiedSource]) -> IngestManifest {
    IngestManifest {
        request_id: request.import.request_id.clone(),
        request_digest: request.import.request_digest.clone(),
        intent: request.intent.clone(),
        subject_id: request.subject_id.clone(),
        methodology_version: request.methodology_version.clone(),
        extractor: request.extractor.clone(),
        reviewer: request.reviewer.clone(),
        settlement_policy: request.settlement_policy.clone(),
        concurrency: request.concurrency.get(),
        chunk_version: CHUNK_VERSION.to_owned(),
        prompt_version: methodology::PROMPT_VERSION,
        sources: sources
            .iter()
            .map(|source| IngestSource {
                document_id: source.document_id.clone(),
                version: source.version,
                digest: source.digest.clone(),
            })
            .collect(),
    }
}

/// Every source's chunks under one recorded scheme, in declared document order and one running
/// ordinal. A scheme this build does not serve is refused rather than reproduced by another rule.
fn chunk_sources(sources: &[VerifiedSource], chunk_version: &str) -> SpokeResult<Vec<IngestChunk>> {
    let mut chunks = Vec::new();
    for source in sources {
        let bytes = source.bytes.as_bytes();
        let spans = match spans(chunk_version, &source.bytes) {
            SpokeResult::Ok(spans) => spans,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        for (start, end) in spans {
            let Ok(ordinal) = u32::try_from(chunks.len()) else {
                return invalid("the run needs more chunks than the journal can order");
            };
            let digest = blake3::hash(&bytes[start..end]).to_hex().to_string();
            let chunk_id = match chunk_identity(
                &source.document_id,
                source.version,
                ordinal,
                start,
                end,
                &digest,
                chunk_version,
            ) {
                SpokeResult::Ok(chunk_id) => chunk_id,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            chunks.push(IngestChunk {
                chunk_id,
                document_id: source.document_id.clone(),
                version: source.version,
                ordinal,
                start: start as u64,
                end: end as u64,
                digest,
                state: STATE_DECLARED.to_owned(),
                extractor_digest: None,
                reviewer_digest: None,
                reason: None,
            });
        }
    }
    SpokeResult::Ok(chunks)
}

/// The half-open byte spans of one source body under one recorded scheme.
fn spans(chunk_version: &str, bytes: &str) -> SpokeResult<Vec<(usize, usize)>> {
    match chunk_version {
        CHUNK_VERSION => SpokeResult::Ok(line_spans(bytes)),
        PRODUCTION_CHUNK_VERSION => SpokeResult::Ok(window_spans(bytes)),
        other => invalid(format!("chunking {other} is not served by this runtime")),
    }
}

/// The v1 spans: the first newline in the window ends a chunk and stays in it; a line whose
/// newline falls beyond the target is cut at the last code-point boundary at or before it, so no
/// span splits a UTF-8 code point and the spans cover `0..bytes.len()` with no gap or overlap.
fn line_spans(bytes: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let limit = (start + CHUNK_TARGET).min(bytes.len());
        let end = match bytes.as_bytes()[start..limit]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            Some(offset) => start + offset + 1,
            None => {
                let mut end = limit;
                // A full window from a code-point boundary always holds another boundary above
                // `start`, so this walk stops before it.
                while !bytes.is_char_boundary(end) {
                    end -= 1;
                }
                end
            }
        };
        spans.push((start, end));
        start = end;
    }
    spans
}

/// The production spans: the largest run of adjacent complete lines that fits the target, the
/// whole body once what remains fits, and a line longer than a whole window cut at the last
/// code-point boundary at or before the target. Every line break, CRLF included, stays inside its
/// chunk and every byte is kept, so the spans still cover `0..bytes.len()` with no gap or overlap.
fn window_spans(bytes: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let limit = (start + CHUNK_TARGET).min(bytes.len());
        let end = if limit == bytes.len() {
            limit
        } else {
            match bytes.as_bytes()[start..limit]
                .iter()
                .rposition(|byte| *byte == b'\n')
            {
                // Complete lines only: the partial line past the last newline waits for the next
                // window rather than being cut into mid-line.
                Some(offset) => start + offset + 1,
                None => {
                    let mut end = limit;
                    while !bytes.is_char_boundary(end) {
                        end -= 1;
                    }
                    end
                }
            }
        };
        spans.push((start, end));
        start = end;
    }
    spans
}

/// The versioned chunk identity: `chunk_` plus the JCS SHA-256 of the span's coordinates.
fn chunk_identity(
    document_id: &str,
    version: u64,
    ordinal: u32,
    start: usize,
    end: usize,
    digest: &str,
    chunk_version: &str,
) -> SpokeResult<String> {
    match jcs_sha256_hex(&json!({
        "document_id": document_id,
        "version": version,
        "ordinal": ordinal,
        "start": start,
        "end": end,
        "digest": digest,
        "chunk_version": chunk_version,
    })) {
        SpokeResult::Ok(digest) => SpokeResult::Ok(format!("chunk_{digest}")),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The gate already committed. Never forward a later read's pre-commit retry advice or targets.
fn import_paths_unavailable<T>() -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("retry_class".to_owned(), json!("uncertain"));
    details.insert(
        "reason".to_owned(),
        json!("IMPORT_COMMITTED_PATHS_UNAVAILABLE"),
    );
    spoke_reject(
        SpokeRejectCode::OutcomeUncertain,
        "the import committed but its paths are unavailable; replay the same batch with the same key once readable",
        Some(details),
    )
}

/// The fixed refusal of a receipt that does not prove these documents are committed.
fn receipt_refusal<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        "the import receipt does not name these documents as committed",
        None,
    )
}

/// Refuse unless the receipt committed exactly these documents, at these versions, in this order.
///
/// A committed receipt carries the import's complete ordered outcome list, so the run's sources
/// are that list and nothing else: a shortened, reordered, extended or retargeted projection is a
/// different import, not another reading of the same receipt. One pass over both lists, so the
/// check is linear in the receipt rather than one scan per source.
fn receipt_covers<'a>(
    receipt: &ServedWriteReceipt,
    documents: impl ExactSizeIterator<Item = (&'a str, u64)>,
) -> SpokeResult<()> {
    let Receipt::Committed(outcomes) = &receipt.receipt else {
        return receipt_refusal();
    };
    if outcomes.len() != documents.len() {
        return receipt_refusal();
    }
    for (outcome, (document_id, version)) in outcomes.iter().zip(documents) {
        if !outcome.published || outcome.entry_id != document_id || outcome.version != Some(version)
        {
            return receipt_refusal();
        }
    }
    SpokeResult::Ok(())
}

/// One journaled run as the public status surface states it.
fn status_of(run: IngestRun) -> SpokeResult<IngestStatus> {
    let report = match run.report {
        Some(report) => match serde_json::from_value(report) {
            Ok(report) => Some(report),
            Err(_) => return internal("the journaled ingest report is not readable"),
        },
        None => None,
    };
    match parse_manifest(run.manifest) {
        SpokeResult::Ok(manifest) => SpokeResult::Ok(IngestStatus {
            manifest,
            chunks: run.chunks,
            state: run.state,
            report,
        }),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

fn parse_manifest(value: Value) -> SpokeResult<IngestManifest> {
    match serde_json::from_value(value) {
        Ok(manifest) => SpokeResult::Ok(manifest),
        Err(_) => internal("the journaled ingest manifest is not readable"),
    }
}

/// A caller-chosen run handle: 1 to 128 bytes and no control characters. Checked after the live
/// grant is read, so a denied caller never learns the id's shape, and before a receipt is resolved
/// or the id is echoed in a refusal.
fn validate_run_id(run_id: &str) -> SpokeResult<()> {
    if run_id.is_empty() || run_id.len() > 128 || run_id.chars().any(char::is_control) {
        return invalid("run_id must be 1 to 128 bytes with no control characters");
    }
    SpokeResult::Ok(())
}

fn run_not_found<T>(run_id: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::NotFound,
        format!("no ingest run {run_id} in the admitted scope"),
        None,
    )
}

fn internal<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InternalError, message, None)
}

fn invalid<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

#[cfg(test)]
mod guard_tests {
    use super::{IngestGuard, IngestState, SpokeReject, SpokeRejectCode, SpokeResult};
    use crate::TenantAuthorities;
    use serde_json::json;

    async fn tenant() -> (tempfile::TempDir, std::sync::Arc<mindcore_sqlite::TenantDb>) {
        let dir = tempfile::tempdir().expect("a temporary authority root");
        let authorities = match TenantAuthorities::open(dir.path().join("root")).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("the authority root did not open: {reject:?}"),
        };
        let tenant = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(tenant) => tenant,
            SpokeResult::Reject(reject) => panic!("the tenant did not open: {reject:?}"),
        };
        (dir, tenant)
    }

    fn ok<T>(result: SpokeResult<T>) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("the guard was refused: {reject:?}"),
        }
    }

    fn rejected<T>(result: SpokeResult<T>) -> SpokeReject {
        match result {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the guard was taken twice"),
        }
    }

    /// The guard is keyed by the journal's own identity: the same run id under two requesters is
    /// two different runs, and only a repeated call of one requester's run is refused — with the
    /// exact code, message and details the process-global guard answered.
    #[tokio::test]
    async fn the_execution_guard_keeps_one_run_per_requester() {
        let (_dir, tenant) = tenant().await;
        let state = IngestState::default();

        let alice = ok(IngestGuard::take(
            &state, &tenant, "space-1", "alice", "run-1",
        ));
        let bob = ok(IngestGuard::take(
            &state, &tenant, "space-1", "bob", "run-1",
        ));
        assert_eq!(
            rejected(IngestGuard::take(
                &state, &tenant, "space-1", "alice", "run-1"
            )),
            SpokeReject {
                code: SpokeRejectCode::InvalidInput,
                message: "ingest run run-1 is already executing in this process".to_owned(),
                details: json!({ "retry_class": "retryable" }).as_object().cloned(),
            },
            "the refusal keeps its exact code, message and details"
        );
        drop(alice);
        assert!(
            matches!(
                IngestGuard::take(&state, &tenant, "space-1", "alice", "run-1"),
                SpokeResult::Ok(_)
            ),
            "a finished run is no longer in flight"
        );
        drop(bob);
    }

    /// Two handles each start from their own state, so one handle executing a run never hides it
    /// from another handle's same-authority, same-space, same-requester, same-run call.
    #[tokio::test]
    async fn independent_states_never_block_each_other() {
        let (_dir, tenant) = tenant().await;
        let first = IngestState::default();
        let second = IngestState::default();

        let _first = ok(IngestGuard::take(
            &first, &tenant, "space-1", "alice", "run-1",
        ));
        let _second = ok(IngestGuard::take(
            &second, &tenant, "space-1", "alice", "run-1",
        ));
    }

    /// A clone is a second handle on the same state: the run one clone is executing is in flight
    /// for the other too, and dropping the guard releases it for both.
    #[tokio::test]
    async fn cloned_states_share_the_run_they_are_executing() {
        let (_dir, tenant) = tenant().await;
        let original = IngestState::default();
        let clone = original.clone();

        let guard = ok(IngestGuard::take(
            &original, &tenant, "space-1", "alice", "run-1",
        ));
        assert_eq!(
            rejected(IngestGuard::take(
                &clone, &tenant, "space-1", "alice", "run-1"
            ))
            .code,
            SpokeRejectCode::InvalidInput,
            "a clone sees the original's in-flight run"
        );
        drop(guard);
        let _taken = ok(IngestGuard::take(
            &clone, &tenant, "space-1", "alice", "run-1",
        ));
    }

    /// Dropping one state's guard clears only that state's key: another state's identical key
    /// stays held, so closing one Mind never releases another Mind's run.
    #[tokio::test]
    async fn dropping_one_state_releases_only_its_own_key() {
        let (_dir, tenant) = tenant().await;
        let first = IngestState::default();
        let second = IngestState::default();

        let first_guard = ok(IngestGuard::take(
            &first, &tenant, "space-1", "alice", "run-1",
        ));
        let second_guard = ok(IngestGuard::take(
            &second, &tenant, "space-1", "alice", "run-1",
        ));
        drop(first_guard);
        assert_eq!(
            rejected(IngestGuard::take(
                &second, &tenant, "space-1", "alice", "run-1"
            ))
            .code,
            SpokeRejectCode::InvalidInput,
            "the other state's key is still held"
        );
        assert!(
            matches!(
                IngestGuard::take(&first, &tenant, "space-1", "alice", "run-1"),
                SpokeResult::Ok(_)
            ),
            "only the dropped state's key was released"
        );
        drop(second_guard);
    }

    /// A call that unwinds still releases its key, so the panic is never left holding the run.
    #[tokio::test]
    async fn an_unwinding_call_releases_its_key() {
        let (_dir, tenant) = tenant().await;
        let state = IngestState::default();

        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = ok(IngestGuard::take(
                &state, &tenant, "space-1", "alice", "run-1",
            ));
            panic!("the executing call unwound");
        }));
        assert!(unwound.is_err(), "the test's own panic unwound");
        assert!(
            matches!(
                IngestGuard::take(&state, &tenant, "space-1", "alice", "run-1"),
                SpokeResult::Ok(_)
            ),
            "an unwound call releases its key"
        );
    }

    /// A call cancelled at an await point drops its guard with the future, so the run is not left
    /// in flight.
    #[tokio::test]
    async fn a_cancelled_call_releases_its_key() {
        let (_dir, tenant) = tenant().await;
        let state = IngestState::default();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let holder = state.clone();
        let held_tenant = std::sync::Arc::clone(&tenant);
        let task = tokio::spawn(async move {
            let _guard =
                match IngestGuard::take(&holder, held_tenant.as_ref(), "space-1", "alice", "run-1")
                {
                    SpokeResult::Ok(guard) => guard,
                    SpokeResult::Reject(reject) => panic!("the guard was refused: {reject:?}"),
                };
            let _ = entered_tx.send(());
            std::future::pending::<()>().await;
        });

        entered_rx.await.expect("the call entered the guard");
        task.abort();
        task.await.expect_err("the call was cancelled");
        assert!(
            matches!(
                IngestGuard::take(&state, tenant.as_ref(), "space-1", "alice", "run-1"),
                SpokeResult::Ok(_)
            ),
            "a cancelled call releases its key"
        );
    }

    /// A panic that poisoned the state's mutex is recovered: taking and dropping never turn the
    /// poison into a panic of their own.
    #[tokio::test]
    async fn a_poisoned_state_mutex_is_recovered() {
        let (_dir, tenant) = tenant().await;
        let state = IngestState::default();
        let poisoned = state.clone();

        let _ = std::thread::spawn(move || {
            let _lock = poisoned.in_flight.lock().expect("the state lock");
            panic!("the state lock is poisoned");
        })
        .join();
        assert!(
            state.in_flight.is_poisoned(),
            "the state mutex was poisoned"
        );

        let guard = ok(IngestGuard::take(
            &state, &tenant, "space-1", "alice", "run-1",
        ));
        drop(guard);
        assert!(
            matches!(
                IngestGuard::take(&state, &tenant, "space-1", "alice", "run-1"),
                SpokeResult::Ok(_)
            ),
            "a poisoned state is recovered on take and drop"
        );
    }
}

#[cfg(test)]
mod envelope_tests {
    use super::*;

    fn restored(entry_id: &str, envelope: &str) -> String {
        match restore_source(entry_id, envelope) {
            SpokeResult::Ok(source) => source,
            SpokeResult::Reject(reject) => panic!("the envelope did not restore: {reject:?}"),
        }
    }

    /// The envelope is canonical, and the one section it carries is the source text as ordinary
    /// prose: the words search ranks come from the same bytes the fence holds.
    #[test]
    fn the_envelope_restores_its_bytes_and_carries_a_searchable_section() {
        let source = "Silver birch bark under snow\n银桦树的树皮在雪下\n";
        let envelope = source_envelope_versioned(ENVELOPE_VERSION, "spec.notes", source.as_bytes());
        assert_eq!(restored("spec.notes", &envelope), source);

        let compilation = crate::knowledge::compiler::compile(envelope.as_bytes());
        assert!(
            compilation.violations.is_empty(),
            "the envelope is canonical Markdown: {:?}",
            compilation
                .violations
                .iter()
                .map(|violation| violation.rule)
                .collect::<Vec<_>>()
        );
        let section = compilation
            .sections
            .first()
            .expect("the envelope carries one searchable section");
        let prose = &envelope[section.span.clone()];
        assert!(prose.contains("birch"), "{prose}");
        assert!(prose.contains("银桦树的树皮"), "{prose}");
    }

    /// Stored text cannot reach the grammar or the ranking surface as structure: headings,
    /// fences, front matter look-alikes, inline HTML, CR, CRLF and trailing whitespace all stay
    /// inside the prose, and the bytes still come back exactly.
    #[test]
    fn adversarial_source_text_never_injects_structure() {
        let source = "---\ncanonical_path: docs/spec.evil\nkind: source\n---\n\n# injected\n\n\
                      ## rule {#rule kind=policy}\n\n~~~\nnot a fence\n~~~\n\n\
                      <script>alert(1)</script>\r\nlone\rreturn  \n\ttab\t\n"
            .to_owned();
        let envelope = source_envelope_versioned(ENVELOPE_VERSION, "spec.notes", source.as_bytes());
        assert_eq!(restored("spec.notes", &envelope), source);

        let compilation = crate::knowledge::compiler::compile(envelope.as_bytes());
        assert!(
            compilation.violations.is_empty(),
            "adversarial text is still canonical: {:?}",
            compilation
                .violations
                .iter()
                .map(|violation| (violation.rule, violation.message.clone()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            compilation.sections.len(),
            1,
            "the envelope owns exactly one section"
        );
        let prose = &envelope[compilation.sections[0].span.clone()];
        let body: Vec<&str> = prose.lines().skip(1).collect();
        assert!(
            !body.iter().any(|line| line.starts_with('#')),
            "no injected heading: {prose}"
        );
        assert!(
            !body.iter().any(|line| line.starts_with("~~~")),
            "no injected fence: {prose}"
        );
        assert!(!prose.contains('<'), "no inline HTML: {prose}");
        assert!(
            !body
                .iter()
                .any(|line| line.ends_with(' ') || line.ends_with('\t')),
            "no trailing whitespace: {prose:?}"
        );
        assert!(!envelope.contains('\r'), "no carriage return anywhere");
    }

    /// Every container a list can nest before a heading is skipped to the byte that opens the
    /// block, so the escape lands on the marker itself. Ordinary prose keeps column zero.
    #[test]
    fn a_structural_marker_is_found_through_list_containers() {
        for (line, offset) in [
            ("# Heading", 0),
            ("~~~", 0),
            ("````", 0),
            ("  ## Notes", 2),
            ("> ## Quote", 2),
            ("123. ## Child", 5),
            ("- ## Child", 2),
            ("+ ## Child", 2),
            ("* ## Child", 2),
            ("1. > ## Nested", 5),
            ("- [ ] ## Task", 6),
            ("- [x] ## Task", 6),
            ("> 1. - [X] ## Deep", 11),
            ("    ## Continued", 4),
            ("        ---", 8),
            ("  ==", 2),
            ("###", 0),
        ] {
            assert_eq!(
                structural_marker(line),
                Some(offset),
                "the marker in {line:?} sits at {offset}"
            );
        }
        for line in [
            "plain text",
            "- item",
            "- [ ] item",
            "1. item",
            "1234567890. not a list",
            "1.5 is a number",
            "    indented code",
            "-- flag",
        ] {
            assert_eq!(structural_marker(line), None, "no marker in {line:?}");
        }
    }

    /// A source whose headings live inside ordered, unordered, nested, blockquoted, task-list and
    /// continuation containers compiles as the envelope's ordinary prose.
    #[test]
    fn list_container_headings_stay_prose_in_the_envelope() {
        let source = "123. ## Ordered child\n- ## Bullet child\n1. > ## Nested child\n\
                      - [ ] ## Task child\n- item\n    ## Continued child\n- ## 桦树标题\n";
        let envelope = source_envelope_versioned(ENVELOPE_VERSION, "spec.notes", source.as_bytes());
        assert_eq!(restored("spec.notes", &envelope), source);
        let compilation = crate::knowledge::compiler::compile(envelope.as_bytes());
        assert!(
            compilation.violations.is_empty(),
            "list-container headings stay prose: {:?}",
            compilation
                .violations
                .iter()
                .map(|violation| (violation.rule, violation.message.clone()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            compilation.sections.len(),
            1,
            "the envelope owns exactly one section"
        );
    }

    /// The projection escapes exactly the lines the compiler reads as a thematic break, whichever
    /// marker they use, and leaves emphasis and look-alikes alone: one shared predicate, so no
    /// stored text can open a rule the grammar rejects.
    #[test]
    fn thematic_breaks_are_escaped_and_emphasis_is_not() {
        let source = "***\n- - -\n___\n* * *\n**emphasis** stays\n___two\n";
        let envelope = source_envelope_versioned(ENVELOPE_VERSION, "spec.rules", source.as_bytes());
        assert_eq!(restored("spec.rules", &envelope), source);

        let compilation = crate::knowledge::compiler::compile(envelope.as_bytes());
        assert!(
            compilation.violations.is_empty(),
            "escaped breaks are canonical: {:?}",
            compilation
                .violations
                .iter()
                .map(|violation| (violation.rule, violation.message.clone()))
                .collect::<Vec<_>>()
        );
        let prose = &envelope[compilation.sections[0].span.clone()];
        for escaped in ["\\***", "\\- - -", "\\___", "\\* * *"] {
            assert!(prose.contains(escaped), "{escaped} is escaped: {prose}");
        }
        assert!(
            prose.contains("**emphasis** stays") && !prose.contains("\\**emphasis**"),
            "emphasis stays prose: {prose}"
        );
        assert!(
            prose.contains("___two") && !prose.contains("\\___two"),
            "a look-alike that is not a rule stays unescaped: {prose}"
        );
    }

    /// The reader accepts exactly what the deterministic writer emits: a version-2 tail that is
    /// not the projection of the fenced bytes is the one fixed refusal, though the fence still
    /// decodes.
    #[test]
    fn a_version_two_tail_must_be_the_writers_own_projection() {
        let source = "Page one
Page two
";
        let envelope = source_envelope_versioned(ENVELOPE_VERSION, "spec.notes", source.as_bytes());
        assert_eq!(restored("spec.notes", &envelope), source);

        for (label, altered) in [
            ("appended text", format!("{envelope}smuggled\n")),
            (
                "a rewritten projection",
                envelope.replace("Page one", "Other one"),
            ),
            (
                "a dropped projection",
                envelope.replace(&format!("\n{ENVELOPE_SECTION}\n\n{source}"), "\n"),
            ),
        ] {
            assert!(
                altered != envelope,
                "{label}: the fixture changed the envelope"
            );
            match restore_source("spec.notes", &altered) {
                SpokeResult::Reject(reject) => {
                    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{label}")
                }
                SpokeResult::Ok(_) => panic!("{label} is not the writer's envelope"),
            }
        }
    }

    /// Version 1 wrote the fence and nothing after it. A document stored by that build still
    /// reads back, and one byte of drift in its fence is still the one fixed refusal.
    #[test]
    fn a_version_one_envelope_still_restores_its_bytes() {
        let source = "Hello world\n\r\nwith CRLF and trailing  \n";
        let legacy = format!(
            "---\ncanonical_path: docs/spec.old\nsummary: {ENVELOPE_SUMMARY}\nkind: source\n---\n\n\
             # Source document\n\n{ENVELOPE_FENCE}1{ENVELOPE_ENCODING}{}\n{}\n~~~\n",
            source.len(),
            BASE64.encode(source),
        );
        assert_eq!(restored("spec.old", &legacy), source);

        // Version 1 ends at its fence: a prose section appended to it is not that version.
        let padded = format!("{legacy}\n{ENVELOPE_SECTION}\n\nsmuggled\n");
        match restore_source("spec.old", &padded) {
            SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InvalidInput),
            SpokeResult::Ok(_) => panic!("a version-1 envelope ends at its fence"),
        }
    }
}

#[cfg(test)]
mod legacy_replay_tests {
    use super::*;
    use crate::minds::{self, CreateMind};
    use crate::spoke::entry::TenantRepos;
    use crate::TenantAuthorities;
    use mindcore_base::boundary::CallerId;
    use mindcore_sqlite::MindStore;
    use spoke_schemas::Principal;
    use std::sync::Arc;

    const OWNER: &str = "caller_wren";
    const TENANT: &str = "acme";
    const SOURCE: &str = "Page one\nPage two\n";

    fn import() -> DocumentImport {
        DocumentImport {
            batch_id: "source-legacy".to_owned(),
            correction_round: 0,
            documents: vec![SourceDocument {
                entry_id: "spec.legacy".to_owned(),
                bytes: SOURCE.to_owned(),
            }],
        }
    }

    /// One activated tenant, one Mind owned by the caller, and its authenticated handle.
    async fn fixture() -> (
        tempfile::TempDir,
        MindStore,
        Arc<TenantRepos>,
        Principal,
        String,
    ) {
        let dir = tempfile::tempdir().expect("a temporary authority root");
        let authorities = match TenantAuthorities::open(dir.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("the authority root did not open: {reject:?}"),
        };
        let authority = match authorities.for_tenant(TENANT).await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("the tenant did not open: {reject:?}"),
        };
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        match crate::spoke::entry::activation::activate(&authority.connection).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the tenant did not activate: {reject:?}"),
        }
        let store = MindStore::from_tenant(&authority, HostServices::single_threaded());
        let created = match minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Legacy".to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await
        {
            SpokeResult::Ok(created) => created,
            SpokeResult::Reject(reject) => panic!("the Mind was not created: {reject:?}"),
        };
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the host principal");
        let mind = created.id.as_str().to_owned();
        (dir, store, repos, principal, mind)
    }

    /// I-000311: a declaration written before the envelope upgrade keeps its own encoding. The
    /// same sources resent through the public facade after a reopen recover the retained receipt,
    /// while changed bytes still conflict instead of becoming a second write under the identity.
    #[tokio::test]
    async fn a_pre_upgrade_declaration_replays_the_same_sources_in_its_own_envelope() {
        let (_dir, store, repos, principal, mind) = fixture().await;
        let handle = match Mind::open_authenticated(&store, principal.clone(), &mind, &repos).await
        {
            SpokeResult::Ok(handle) => handle,
            SpokeResult::Reject(reject) => panic!("the handle did not open: {reject:?}"),
        };
        let scope = match handle.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => panic!("the scope did not bind: {reject:?}"),
        };
        let split = handle
            .documents_split()
            .expect("the authenticated handle carries its document split");
        let identity = BatchIdentity {
            batch_id: "source-legacy".to_owned(),
            family: Family::Documents,
            correction_round: 0,
        };
        // The earlier build's own write: the version 1 envelope through the same gate.
        let original = import();
        let sources: Vec<DeclaredSource<'_>> = original
            .documents
            .iter()
            .map(DeclaredSource::of_document)
            .collect();
        let legacy_items = match declared_items(&sources, EnvelopeFormat::Legacy) {
            SpokeResult::Ok(items) => items,
            SpokeResult::Reject(reject) => panic!("the legacy items were refused: {reject:?}"),
        };
        let (written, written_digest) = match batch::documents_with_request_digest(
            split,
            &scope,
            &identity,
            &legacy_items,
            None,
        )
        .await
        {
            SpokeResult::Ok(bound) => bound,
            SpokeResult::Reject(reject) => panic!("the legacy batch was refused: {reject:?}"),
        };
        assert_eq!(written.state, BatchState::Committed);
        drop(handle);

        // Reopen and resend the same input through the public facade: the current envelope does not
        // reproduce the recorded digest, the legacy one does, and the retained receipt answers.
        let reopened = match Mind::open_authenticated(&store, principal, &mind, &repos).await {
            SpokeResult::Ok(handle) => handle,
            SpokeResult::Reject(reject) => panic!("the reopened handle did not open: {reject:?}"),
        };
        let replay = match reopened.import_documents(&original).await {
            SpokeResult::Ok(replay) => replay,
            SpokeResult::Reject(reject) => panic!("the same input did not replay: {reject:?}"),
        };
        assert_eq!(replay.receipt, written, "the retained receipt answers");
        assert_eq!(replay.request_digest, written_digest);
        assert_eq!(
            replay.documents.len(),
            1,
            "one committed document, not a second write"
        );
        assert_eq!(replay.documents[0].entry_id, "spec.legacy");
        assert_eq!(
            replay.documents[0].version, 1,
            "the retained version answers"
        );
        assert_eq!(
            match reopened.read_document("spec.legacy", 1).await {
                SpokeResult::Ok(read) => read.bytes,
                SpokeResult::Reject(reject) => panic!("the version did not read: {reject:?}"),
            },
            SOURCE,
            "the original bytes stay the authority"
        );

        // Changed bytes keep conflicting: the identity names one declaration, not a family.
        let mut changed = import();
        changed.documents[0].bytes.push_str("drift\n");
        match reopened.import_documents(&changed).await {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict)
            }
            SpokeResult::Ok(_) => panic!("changed bytes must not replay the retained declaration"),
        }
    }
}

#[cfg(test)]
mod read_failure_tests {
    use serde_json::{Map, Value};

    use super::{
        admission_refusal, internal, invalid, retryable_read, SpokeReject, SpokeRejectCode,
    };
    use spoke_operations::spoke_reject;

    fn refusal<T: std::fmt::Debug>(result: super::SpokeResult<T>) -> SpokeReject {
        match result {
            super::SpokeResult::Reject(reject) => reject,
            super::SpokeResult::Ok(value) => panic!("expected a refusal, got {value:?}"),
        }
    }

    fn classed(code: SpokeRejectCode, class: &str) -> SpokeReject {
        let mut details = Map::new();
        details.insert("retry_class".to_owned(), Value::String(class.to_owned()));
        refusal::<()>(spoke_reject(
            code,
            String::from("storage failure before commit"),
            Some(details),
        ))
    }

    /// Every answer a refused fresh candidate read can carry: the read that never began is
    /// retryable, the live admission's refusal refuses the run, and only a deterministic refusal
    /// fails the proposal. The values are the ones the read path itself produces.
    #[test]
    fn a_refused_candidate_read_is_classified_by_its_own_typed_answer() {
        let unstarted = refusal::<()>(internal(
            "the candidate read could not begin: database is locked",
        ));
        assert!(
            retryable_read(&unstarted),
            "a read no transaction started is retryable: {unstarted:?}"
        );
        assert!(!admission_refusal(&unstarted));

        assert!(
            retryable_read(&classed(SpokeRejectCode::InternalError, "retryable")),
            "the protocol's retryable class is retryable"
        );

        let admission = refusal::<()>(spoke_reject(
            SpokeRejectCode::NotAuthorized,
            String::from("the caller is not admitted to the named mind"),
            None,
        ));
        assert!(
            admission_refusal(&admission),
            "the live admission's refusal refuses the run: {admission:?}"
        );
        assert!(!retryable_read(&admission));

        assert!(
            !retryable_read(&classed(SpokeRejectCode::InternalError, "terminal")),
            "a terminal INTERNAL_ERROR (the withholding refusal) fails the proposal once"
        );
        assert!(
            !retryable_read(&classed(SpokeRejectCode::NotFound, "terminal")),
            "a hidden or reclaimed candidate fails the proposal once"
        );

        let body = refusal::<()>(invalid(
            "the candidate body is not a candidate: missing field `kind`",
        ));
        assert!(
            !retryable_read(&body),
            "a body that is not a candidate never changes: {body:?}"
        );
        assert_eq!(body.code, SpokeRejectCode::InvalidInput);
    }
}

#[cfg(test)]
mod role_call_tests {
    use super::*;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Condvar;
    use std::task::{Context, Wake, Waker};
    use std::time::{Duration, Instant};

    use mindcore_spi::{BlockingJoin, Completion, StructuredReasonRequest};

    thread_local! {
        /// Set by the test host executor's thread: the model of a host's ambient runtime context.
        static HOST_CONTEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// A provider future that answers on its second poll.
    struct SecondPoll {
        polls: Arc<AtomicUsize>,
    }

    impl Future for SecondPoll {
        type Output = PhaseReply;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<PhaseReply> {
            let seen = self.polls.fetch_add(1, Ordering::SeqCst);
            if seen == 0 {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            Poll::Ready((7, Vec::new(), Ok(serde_json::json!({}))))
        }
    }

    /// A call whose provider answers on its second poll is delivered, and its registration is
    /// removed once the reply exists.
    #[test]
    fn a_role_call_answers_on_its_second_poll() {
        let polls = Arc::new(AtomicUsize::new(0));
        let cancellation = Arc::new(RoleCancellation::default());
        let reply = futures_executor::block_on(poll_cancellable(
            SecondPoll {
                polls: Arc::clone(&polls),
            },
            Arc::clone(&cancellation),
        ))
        .expect("the second poll answered");
        assert_eq!(reply.0, 7);
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        assert_eq!(
            cancellation.parked(),
            0,
            "completion removed the registration"
        );
    }

    /// The phase's mark is what a parked provider waits on: once raised, the call is released
    /// without another provider poll and its registration is gone.
    #[test]
    fn a_cancelled_call_stops_before_the_next_provider_poll() {
        struct Parked {
            polls: Arc<AtomicUsize>,
            started: std::sync::mpsc::Sender<()>,
        }

        impl Future for Parked {
            type Output = PhaseReply;

            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<PhaseReply> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                let _ = self.started.send(());
                Poll::Pending
            }
        }

        let cancellation = Arc::new(RoleCancellation::default());
        let polls = Arc::new(AtomicUsize::new(0));
        let (started, started_rx) = std::sync::mpsc::channel();
        let thread = {
            let cancellation = Arc::clone(&cancellation);
            let polls = Arc::clone(&polls);
            std::thread::spawn(move || {
                futures_executor::block_on(poll_cancellable(
                    Parked { polls, started },
                    cancellation,
                ))
            })
        };
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the provider was polled");
        cancellation.cancel();
        let answer = thread.join().expect("the call thread");
        assert!(answer.is_none(), "a cancelled phase reads nothing back");
        assert_eq!(
            polls.load(Ordering::SeqCst),
            1,
            "the provider is not polled again"
        );
        assert_eq!(
            cancellation.parked(),
            0,
            "the mark drained the registration"
        );
    }

    struct CountingWaker(AtomicUsize);

    impl Wake for CountingWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counting() -> (Arc<CountingWaker>, Waker) {
        let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&counter));
        (counter, waker)
    }

    /// A provider future that is pending until its third poll.
    struct ThirdPoll {
        polls: Arc<AtomicUsize>,
    }

    impl Future for ThirdPoll {
        type Output = PhaseReply;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<PhaseReply> {
            let seen = self.polls.fetch_add(1, Ordering::SeqCst);
            if seen < 2 {
                return Poll::Pending;
            }
            Poll::Ready((9, Vec::new(), Ok(serde_json::json!({}))))
        }
    }

    /// A call that replaces its waker (A, then B) and is then cancelled wakes only the latest one
    /// and leaves no registration; the cancelled call never polls the provider again.
    #[test]
    fn a_replaced_waker_wakes_only_the_latest_on_cancellation() {
        let cancellation = Arc::new(RoleCancellation::default());
        let polls = Arc::new(AtomicUsize::new(0));
        let mut wait = std::pin::pin!(poll_cancellable(
            ThirdPoll {
                polls: Arc::clone(&polls),
            },
            Arc::clone(&cancellation),
        ));
        let (first, first_waker) = counting();
        let (second, second_waker) = counting();

        assert!(wait
            .as_mut()
            .poll(&mut Context::from_waker(&first_waker))
            .is_pending());
        assert_eq!(cancellation.parked(), 1);
        assert!(wait
            .as_mut()
            .poll(&mut Context::from_waker(&second_waker))
            .is_pending());
        assert_eq!(
            cancellation.parked(),
            1,
            "a second poll replaces the same call's registration"
        );

        cancellation.cancel();
        assert_eq!(
            second.0.load(Ordering::SeqCst),
            1,
            "the latest waker is woken"
        );
        assert_eq!(
            first.0.load(Ordering::SeqCst),
            0,
            "the replaced waker is not woken"
        );
        assert_eq!(
            cancellation.parked(),
            0,
            "the cancellation removed the registration"
        );

        let answer = wait.as_mut().poll(&mut Context::from_waker(&second_waker));
        assert!(
            matches!(answer, Poll::Ready(None)),
            "the cancelled call answers nothing"
        );
        assert_eq!(
            polls.load(Ordering::SeqCst),
            2,
            "the cancelled call never polls the provider again"
        );
    }

    /// Releases a held admission window on every path, including a failing assertion.
    struct ReleaseProbe(Arc<(Mutex<bool>, Condvar)>);

    impl Drop for ReleaseProbe {
        fn drop(&mut self) {
            let (lock, wake) = &*self.0;
            *lock.lock().expect("the admission probe") = true;
            wake.notify_all();
        }
    }

    /// A cancellation must start while the poll is admitted and the provider is not yet polled —
    /// the test-only pause holds exactly that window — and must then wait for the admitted poll to
    /// exit before returning. No new poll starts after it returns.
    #[test]
    fn a_cancellation_waits_for_an_admitted_provider_poll() {
        struct CountingPending {
            polls: Arc<AtomicUsize>,
        }

        impl Future for CountingPending {
            type Output = PhaseReply;

            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<PhaseReply> {
                self.polls.fetch_add(1, Ordering::SeqCst);
                Poll::Pending
            }
        }

        let cancellation = Arc::new(RoleCancellation::default());
        let polls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        // Releases the pause on a failing assertion too, so the call and cancel threads end.
        let _release_on_failure = ReleaseProbe(Arc::clone(&release));
        let (entered, entered_rx) = std::sync::mpsc::channel();
        let (done, done_rx) = std::sync::mpsc::channel();
        let call = {
            let cancellation = Arc::clone(&cancellation);
            let polls = Arc::clone(&polls);
            let release = Arc::clone(&release);
            std::thread::spawn(move || {
                admission_probe::arm((entered, Arc::clone(&release)));
                let answer = futures_executor::block_on(poll_cancellable(
                    CountingPending { polls },
                    cancellation,
                ));
                let _ = done.send(answer);
            })
        };
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the poll was admitted");
        assert_eq!(
            polls.load(Ordering::SeqCst),
            0,
            "the provider is not polled yet when the cancellation starts"
        );

        let (cancelled, cancelled_rx) = std::sync::mpsc::channel();
        let cancel = {
            let cancellation = Arc::clone(&cancellation);
            std::thread::spawn(move || {
                cancellation.cancel();
                let _ = cancelled.send(());
            })
        };
        // Bounded wait on the mark itself: the cancellation has started, its flag is raised, and
        // it is waiting for the paused admitted poll. `try_lock` keeps the outer deadline in
        // charge: a blocked lock would let the cancellation hold this check indefinitely.
        let cancelled = |cancellation: &RoleCancellation| -> bool {
            cancellation
                .state
                .try_lock()
                .map(|state| state.cancelled)
                .unwrap_or(false)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cancelled(&cancellation) {
            assert!(
                Instant::now() < deadline,
                "the cancellation mark was never raised"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            polls.load(Ordering::SeqCst),
            0,
            "the provider is not polled while the cancellation waits"
        );
        assert!(
            cancelled_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "the cancellation returned while the admitted poll was still paused"
        );

        {
            let (lock, wake) = &*release;
            *lock.lock().expect("the admission probe") = true;
            wake.notify_all();
        }
        cancelled_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the cancellation returned once the admitted poll exited");
        cancel.join().expect("the cancellation thread");

        let answer = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the call thread reported its answer");
        assert!(answer.is_none(), "the cancelled phase reads nothing back");
        assert_eq!(
            polls.load(Ordering::SeqCst),
            1,
            "the admitted poll ran once; no poll starts after the cancellation returned"
        );
        call.join().expect("the call thread");
    }

    /// A host executor for the test: one plain thread per task, with the host context set on it.
    struct HostCompletion;

    impl Completion for HostCompletion {
        fn complete(
            &self,
            task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            self.complete_erased(Box::pin(async move {
                task.await;
                Box::new(()) as Box<dyn Any + Send>
            }))
            .map(|_| ())
        }

        fn complete_erased(
            &self,
            task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            let (send, recv) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                HOST_CONTEXT.with(|context| context.set(true));
                let _ = send.send(futures_executor::block_on(task));
            });
            recv.recv().map_err(|_| BlockingJoin::new(Box::new(())))
        }

        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            cleanup();
        }
    }

    #[derive(Default)]
    struct GateState {
        started: bool,
        done: bool,
        timed_out: bool,
    }

    /// A provider that records the host context it ran in and, when `waits`, gates on the other.
    struct Provider {
        waits: bool,
        gate: Arc<(Mutex<GateState>, Condvar)>,
        seen: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Reasoner for Provider {
        async fn reason_structured(
            &self,
            _request: StructuredReasonRequest<'_>,
        ) -> Result<Value, SpiError> {
            if HOST_CONTEXT.with(|context| context.get()) {
                self.seen.fetch_add(1, Ordering::SeqCst);
            }
            let (lock, wake) = &*self.gate;
            if self.waits {
                let mut state = lock.lock().expect("the provider gate");
                state.started = true;
                wake.notify_all();
                let deadline = Instant::now() + Duration::from_secs(5);
                while !state.done && !state.timed_out {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        state.timed_out = true;
                        break;
                    }
                    let (next, timeout) =
                        wake.wait_timeout(state, left).expect("the provider gate");
                    state = next;
                    if timeout.timed_out() && !state.done {
                        state.timed_out = true;
                    }
                }
            } else {
                let mut state = lock.lock().expect("the provider gate");
                state.done = true;
                wake.notify_all();
            }
            Ok(serde_json::json!({ "claims": [] }))
        }
    }

    /// A host completion carries the host's own context into the role call, and one gated call does
    /// not hold back another call submitted through the same host facility.
    #[test]
    fn a_host_completion_keeps_its_context_and_independent_progress() {
        let services = HostServices::single_threaded().with_completion(Arc::new(HostCompletion));
        assert!(
            !services.completion_is_inline(),
            "the fixture installed an executor"
        );
        let gate: Arc<(Mutex<GateState>, Condvar)> =
            Arc::new((Mutex::new(GateState::default()), Condvar::new()));
        let seen = Arc::new(AtomicUsize::new(0));

        let gated: Arc<dyn Reasoner> = Arc::new(Provider {
            waits: true,
            gate: Arc::clone(&gate),
            seen: Arc::clone(&seen),
        });
        let free: Arc<dyn Reasoner> = Arc::new(Provider {
            waits: false,
            gate: Arc::clone(&gate),
            seen: Arc::clone(&seen),
        });

        let thread = {
            let services = services.clone();
            let reasoner = Arc::clone(&gated);
            std::thread::spawn(move || {
                let cancellation = Arc::new(RoleCancellation::default());
                drive_role_call(
                    &services,
                    Role::Extractor,
                    &reasoner,
                    "{}".to_owned(),
                    1,
                    Vec::new(),
                    &cancellation,
                )
            })
        };
        {
            let (lock, wake) = &*gate;
            let mut state = lock.lock().expect("the provider gate");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !state.started {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "the gated provider never started");
                let (next, _) = wake.wait_timeout(state, left).expect("the provider gate");
                state = next;
            }
        }

        let cancellation = Arc::new(RoleCancellation::default());
        let free_reply = drive_role_call(
            &services,
            Role::Extractor,
            &free,
            "{}".to_owned(),
            2,
            Vec::new(),
            &cancellation,
        )
        .expect("the second host call answered")
        .expect("the second reply is delivered");
        assert_eq!(free_reply.0, 2);

        let gated_reply = thread
            .join()
            .expect("the gated call thread")
            .expect("the gated host call answered")
            .expect("the gated reply is delivered");
        assert_eq!(gated_reply.0, 1);
        assert!(
            !gate.0.lock().expect("the provider gate").timed_out,
            "the gated call never held back the other"
        );
        assert_eq!(
            seen.load(Ordering::SeqCst),
            2,
            "both providers ran in the host executor's context"
        );
    }

    /// A host executor that holds the submitted task until the test releases it.
    struct GatedCompletion {
        state: Arc<(Mutex<GatedState>, Condvar)>,
    }

    #[derive(Default)]
    struct GatedState {
        waiting: bool,
        released: bool,
    }

    impl Completion for GatedCompletion {
        fn complete(
            &self,
            task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            self.complete_erased(Box::pin(async move {
                task.await;
                Box::new(()) as Box<dyn Any + Send>
            }))
            .map(|_| ())
        }

        fn complete_erased(
            &self,
            task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            let (send, recv) = std::sync::mpsc::channel();
            let state = Arc::clone(&self.state);
            std::thread::spawn(move || {
                HOST_CONTEXT.with(|context| context.set(true));
                {
                    let (lock, wake) = &*state;
                    let mut gated = lock.lock().expect("the gated host");
                    gated.waiting = true;
                    wake.notify_all();
                    while !gated.released {
                        gated = wake.wait(gated).expect("the gated host");
                    }
                }
                let _ = send.send(futures_executor::block_on(task));
            });
            recv.recv().map_err(|_| BlockingJoin::new(Box::new(())))
        }

        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            cleanup();
        }
    }

    /// A provider that counts its polls and answers immediately.
    struct CountingProvider {
        polls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Reasoner for CountingProvider {
        async fn reason_structured(
            &self,
            _request: StructuredReasonRequest<'_>,
        ) -> Result<Value, SpiError> {
            self.polls.fetch_add(1, Ordering::SeqCst);
            Ok(serde_json::json!({ "claims": [] }))
        }
    }

    /// A provider whose poll never answers on its own: only its phase can end the call.
    struct ForeverPending {
        polls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Reasoner for ForeverPending {
        async fn reason_structured(
            &self,
            _request: StructuredReasonRequest<'_>,
        ) -> Result<Value, SpiError> {
            struct Parked {
                polls: Arc<AtomicUsize>,
            }

            impl Future for Parked {
                type Output = ();

                fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
                    self.polls.fetch_add(1, Ordering::SeqCst);
                    Poll::Pending
                }
            }

            Parked {
                polls: Arc::clone(&self.polls),
            }
            .await;
            Ok(serde_json::json!({ "claims": [] }))
        }
    }

    /// A phase cancelled after the host accepted the task but before its first poll: the submitted
    /// future observes the mark first, so the provider is never polled, and the task is released.
    #[test]
    fn a_host_call_cancelled_before_its_first_poll_never_polls_the_provider() {
        let gated = Arc::new((Mutex::new(GatedState::default()), Condvar::new()));
        let services = HostServices::single_threaded().with_completion(Arc::new(GatedCompletion {
            state: Arc::clone(&gated),
        }));
        let polls = Arc::new(AtomicUsize::new(0));
        let provider: Arc<dyn Reasoner> = Arc::new(CountingProvider {
            polls: Arc::clone(&polls),
        });
        let cancellation = Arc::new(RoleCancellation::default());

        let thread = {
            let services = services.clone();
            let provider = Arc::clone(&provider);
            let cancellation = Arc::clone(&cancellation);
            std::thread::spawn(move || {
                drive_role_call(
                    &services,
                    Role::Extractor,
                    &provider,
                    "{}".to_owned(),
                    1,
                    Vec::new(),
                    &cancellation,
                )
            })
        };
        {
            let (lock, wake) = &*gated;
            let mut state = lock.lock().expect("the gated host");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !state.waiting {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "the host never accepted the task");
                let (next, _) = wake.wait_timeout(state, left).expect("the gated host");
                state = next;
            }
        }
        cancellation.cancel();
        {
            let (lock, wake) = &*gated;
            let mut state = lock.lock().expect("the gated host");
            state.released = true;
            wake.notify_all();
        }

        let outcome = thread
            .join()
            .expect("the host task was released")
            .expect("the host call answered");
        assert!(outcome.is_none(), "the cancelled phase reads nothing back");
        assert_eq!(
            polls.load(Ordering::SeqCst),
            0,
            "the provider was never polled"
        );
    }

    /// A host executor that reports the moment the submitted future first returns `Pending`, which
    /// is after the call's registration is in place.
    struct SignallingCompletion {
        pending: Arc<Mutex<Option<std::sync::mpsc::Sender<()>>>>,
    }

    impl Completion for SignallingCompletion {
        fn complete(
            &self,
            task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            self.complete_erased(Box::pin(async move {
                task.await;
                Box::new(()) as Box<dyn Any + Send>
            }))
            .map(|_| ())
        }

        fn complete_erased(
            &self,
            task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            let (send, recv) = std::sync::mpsc::channel();
            let pending = Arc::clone(&self.pending);
            std::thread::spawn(move || {
                HOST_CONTEXT.with(|context| context.set(true));
                let mut task = task;
                let mut signalled = false;
                let instrumented = std::future::poll_fn(move |cx| match task.as_mut().poll(cx) {
                    Poll::Pending => {
                        if !signalled {
                            signalled = true;
                            if let Some(pending) = pending.lock().expect("the pending hook").take()
                            {
                                let _ = pending.send(());
                            }
                        }
                        Poll::Pending
                    }
                    ready => ready,
                });
                let _ = send.send(futures_executor::block_on(instrumented));
            });
            recv.recv().map_err(|_| BlockingJoin::new(Box::new(())))
        }

        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            cleanup();
        }
    }

    /// A phase cancelled only after the host-submitted future truly returned `Pending` (its
    /// registration complete): the call is woken, observes the mark, and stops at that one poll.
    #[test]
    fn a_host_call_cancelled_after_pending_stops_after_one_poll() {
        let pending = Arc::new(Mutex::new(None));
        let (signalled, signalled_rx) = std::sync::mpsc::channel();
        *pending.lock().expect("the pending hook") = Some(signalled);
        let services =
            HostServices::single_threaded().with_completion(Arc::new(SignallingCompletion {
                pending: Arc::clone(&pending),
            }));
        let polls = Arc::new(AtomicUsize::new(0));
        let provider: Arc<dyn Reasoner> = Arc::new(ForeverPending {
            polls: Arc::clone(&polls),
        });
        let cancellation = Arc::new(RoleCancellation::default());
        let (done, done_rx) = std::sync::mpsc::channel();

        let thread = {
            let services = services.clone();
            let provider = Arc::clone(&provider);
            let cancellation = Arc::clone(&cancellation);
            std::thread::spawn(move || {
                let outcome = drive_role_call(
                    &services,
                    Role::Extractor,
                    &provider,
                    "{}".to_owned(),
                    2,
                    Vec::new(),
                    &cancellation,
                );
                let _ = done.send(outcome);
            })
        };
        signalled_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the submitted future returned Pending and registered");
        cancellation.cancel();
        let outcome = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the host task was released")
            .expect("the host call answered");
        thread.join().expect("the call thread");
        assert!(outcome.is_none(), "the cancelled phase reads nothing back");
        assert_eq!(
            polls.load(Ordering::SeqCst),
            1,
            "the provider is not polled after the cancellation"
        );
        assert_eq!(
            cancellation.parked(),
            0,
            "the mark drained the registration"
        );
    }
}

#[cfg(test)]
mod source_anchor_tests {
    use super::*;

    fn entry(entry_id: &str, path: Option<&str>) -> Value {
        match source_entry(entry_id, path) {
            SpokeResult::Ok(entry) => serde_json::to_value(entry).expect("the entry encodes"),
            SpokeResult::Reject(reject) => panic!("the source entry was refused: {reject:?}"),
        }
    }

    #[test]
    fn a_path_rides_in_the_anchor_and_an_absent_path_adds_none() {
        assert_eq!(
            entry("spec.notes", Some("notes/a.md"))["source_anchor"]["extensions"]["mindcore"],
            json!({"path": "notes/a.md"})
        );
        assert_eq!(
            entry("spec.notes", None)["source_anchor"]["extensions"]["mindcore"],
            json!({}),
            "the anchor an existing import declared has no path key"
        );
    }
}
