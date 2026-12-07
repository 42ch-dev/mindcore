//! Public source-document import: the Mind handle over the existing document gate.
//!
//! The handle composes, it does not write: each import builds the batch's declared document items
//! and hands them to [`mindcore_spoke::entry::batch::documents`] through the split the
//! authenticated port already holds, so validation, compare-and-swap, declarations and receipts are
//! the gate's own. There is no sequential fallback and no per-document retry that could turn one
//! gate decision into several.

use std::collections::BTreeSet;
use std::num::NonZeroUsize;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use mindcore_spi::knowledge::DocumentRef;
use mindcore_spoke::entry::batch::{
    self, BatchIdentity, BatchReceipt, BatchState, CommittedIdentity, DocumentItem, Family,
};
use mindcore_spoke::entry::receipt::Receipt;
use mindcore_spoke::entry::split::{DOCUMENT_LABEL_INVALID, DOCUMENT_PREFIX, DOCUMENT_TYPE};
use mindcore_spoke::{MindHistoryReads, MindKnowledgePort, ServedWriteReceipt};
use mindcore_sqlite::ingest::{self, IngestRun, StartOutcome, STATE_DECLARED};
use mindcore_sqlite::TenantDb;
use spoke_operations::{jcs_sha256_hex, spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{KnowledgeEntry, Scope};

use crate::Mind;

pub use mindcore_sqlite::ingest::IngestChunk;

/// One UTF-8 source document to admit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDocument {
    /// The gate's reserved document id; must start with `spec.`.
    pub entry_id: String,
    /// The exact UTF-8 source text; `read_document` restores it byte for byte.
    pub bytes: String,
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

/// One pinned source version, read back byte-faithfully.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDocumentBytes {
    pub entry_id: String,
    pub version: u64,
    pub bytes: String,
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
    pub sources: Vec<IngestSource>,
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

/// The production report a finished run carries. s01 never writes one; s02 defines its shape, so
/// the journaled JSON is passed through unchanged.
pub type IngestReport = Value;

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
        let items = match document_items(import) {
            SpokeResult::Ok(items) => items,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let identity = BatchIdentity {
            batch_id: import.batch_id.clone(),
            family: Family::Documents,
            correction_round: import.correction_round,
        };
        // The batch binds the request digest itself, so the payload the gate hashed once is the
        // digest the result names. Nothing re-encodes the document items here.
        let (receipt, request_digest) = match batch::documents_with_request_digest(
            split, &scope, &identity, &items, None,
        )
        .await
        {
            SpokeResult::Ok(bound) => bound,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let documents = if receipt.state == BatchState::Committed {
            match admitted(&receipt, &import.documents) {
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
        SpokeResult::Ok(DocumentImportResult {
            request_id,
            request_digest,
            receipt,
            documents,
        })
    }

    /// Read one pinned version of a source document in this Mind's registered collection.
    ///
    /// The read re-admits the caller through the existing scoped history face and restores the
    /// exact original bytes from the canonical source envelope. It accepts no collection, owner or
    /// raw store handle.
    pub async fn read_document(
        &self,
        entry_id: &str,
        version: u64,
    ) -> SpokeResult<SourceDocumentBytes> {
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
        let bytes = match restore_source(entry_id, &document) {
            SpokeResult::Ok(bytes) => bytes,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(SourceDocumentBytes {
            entry_id: entry_id.to_owned(),
            version: revision.version.version,
            bytes,
        })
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
    pub async fn start_ingest(&self, request: &StartIngest) -> SpokeResult<IngestStatus> {
        if let SpokeResult::Reject(reject) = validate_run_id(&request.run_id) {
            return SpokeResult::Reject(reject);
        }
        let (port, authority, requester, scope) = match self.ingest_authority().await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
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
        let chunks = match chunk_sources(&sources) {
            SpokeResult::Ok(chunks) => chunks,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let outcome = ingest::start(
            &authority.pool,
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
                status_of(run)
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
        if let SpokeResult::Reject(reject) = validate_run_id(run_id) {
            return SpokeResult::Reject(reject);
        }
        let (_, authority, requester, scope) = match self.ingest_authority().await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match ingest::status(&authority.pool, &scope.scope_id, &requester, run_id).await {
            SpokeResult::Ok(Some(run)) => status_of(run),
            SpokeResult::Ok(None) => run_not_found(run_id),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Resume one journaled run without executing it: the journal is never evidence, so the
    /// receipt its manifest names is re-read and must still commit exactly the manifest's ordered
    /// sources. The run and its chunks come back unchanged; this call writes no document version,
    /// run row or chunk row. The receipt resolver behind it may still repair its own receipt row
    /// when only the Git decision or head witness is durable.
    pub async fn resume_ingest(&self, run_id: &str) -> SpokeResult<IngestStatus> {
        if let SpokeResult::Reject(reject) = validate_run_id(run_id) {
            return SpokeResult::Reject(reject);
        }
        let (port, authority, requester, scope) = match self.ingest_authority().await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let run = match ingest::status(&authority.pool, &scope.scope_id, &requester, run_id).await {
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
        SpokeResult::Ok(IngestStatus {
            manifest,
            chunks: run.chunks,
            state: run.state,
            report: run.report,
        })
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
        // byte spans twice under different ordinals.
        let mut pinned = BTreeSet::new();
        for document in &import.documents {
            if !pinned.insert((document.entry_id.as_str(), document.version)) {
                return invalid(format!(
                    "the import names document {} at version {} more than once",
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

fn refuse<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "knowledge scope not authorized".to_owned(),
        details: None,
    })
}

/// The envelope's fixed summary line; it names the stored form, not the source.
const ENVELOPE_SUMMARY: &str = "canonical source envelope";

/// The canonical source envelope for one id and its exact bytes: a document the unchanged
/// compiler accepts, holding a base64 copy of the source in one fenced block.
///
/// The document grammar admits only canonical Markdown, so ordinary text carries no metadata
/// block; base64 also keeps fence text, CRLF, lone CR, trailing whitespace and overlong lines out
/// of the grammar's way. The envelope is deterministic — the same id and bytes always yield the
/// same document — so a batch replay answers the same request digest.
fn source_envelope(entry_id: &str, bytes: &[u8]) -> String {
    format!(
        "---\ncanonical_path: docs/{entry_id}\nsummary: {ENVELOPE_SUMMARY}\nkind: source\n---\n\n\
         # Source document\n\n~~~mindcore-source-envelope v1 encoding=base64 length={}\n{}\n~~~\n",
        bytes.len(),
        BASE64.encode(bytes),
    )
}

/// The exact source bytes `entry_id`'s envelope carries, or a refusal when the version is not the
/// canonical envelope this id produces.
fn restore_source(entry_id: &str, document: &str) -> SpokeResult<String> {
    let header = format!(
        "---\ncanonical_path: docs/{entry_id}\nsummary: {ENVELOPE_SUMMARY}\nkind: source\n---\n\n\
         # Source document\n\n~~~mindcore-source-envelope v1 encoding=base64 length="
    );
    let Some(rest) = document.strip_prefix(header.as_str()) else {
        return corrupt_envelope();
    };
    let Some((length, rest)) = rest.split_once('\n') else {
        return corrupt_envelope();
    };
    let Some(encoded) = rest.strip_suffix("\n~~~\n") else {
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

/// The batch's declared items: one envelope per source, with the label rule checked before the
/// gate's declaration so a half-labelled id refuses without pinning the identity. The caller's
/// live grant has already been read, so this parse never runs for a revoked caller.
fn document_items(import: &DocumentImport) -> SpokeResult<Vec<DocumentItem<'static>>> {
    let mut items = Vec::with_capacity(import.documents.len());
    for source in &import.documents {
        if !source.entry_id.starts_with(DOCUMENT_PREFIX) {
            return SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::InvalidInput,
                message: format!("a {DOCUMENT_TYPE} entry id must start with {DOCUMENT_PREFIX}"),
                details: Some(Map::from_iter([(
                    "reason".to_owned(),
                    Value::String(DOCUMENT_LABEL_INVALID.to_owned()),
                )])),
            });
        }
        let entry = match source_entry(&source.entry_id) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        items.push(DocumentItem {
            item_id: source.entry_id.clone(),
            entry,
            collection: None,
            base: None,
            bytes: Some(source_envelope(&source.entry_id, source.bytes.as_bytes()).into_bytes()),
        });
    }
    SpokeResult::Ok(items)
}

/// The document entry the gate projects: a confirmed document with its own source anchor.
fn source_entry(entry_id: &str) -> SpokeResult<KnowledgeEntry> {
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
            "extensions": {"mindcore": {}},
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

/// The committed documents in declared order, projected from the gate's own outcomes.
fn admitted(
    receipt: &BatchReceipt,
    sources: &[SourceDocument],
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
            digest: blake3::hash(source.bytes.as_bytes()).to_hex().to_string(),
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

/// The chunking scheme the run's spans and identities are fixed under.
pub const CHUNK_VERSION: &str = "utf8-lines-v1";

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

/// Every source's chunks, in declared document order and one running ordinal.
fn chunk_sources(sources: &[VerifiedSource]) -> SpokeResult<Vec<IngestChunk>> {
    let mut chunks = Vec::new();
    for source in sources {
        let bytes = source.bytes.as_bytes();
        for (start, end) in spans(&source.bytes) {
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
            });
        }
    }
    SpokeResult::Ok(chunks)
}

/// The half-open byte spans of one source body under [`CHUNK_VERSION`].
///
/// The first newline in the window ends a chunk and stays in it; a line whose newline falls beyond
/// the target is cut at the last code-point boundary at or before it, so no span splits a UTF-8
/// code point and the spans cover `0..bytes.len()` with no gap or overlap.
fn spans(bytes: &str) -> Vec<(usize, usize)> {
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

/// The versioned chunk identity: `chunk_` plus the JCS SHA-256 of the span's coordinates.
fn chunk_identity(
    document_id: &str,
    version: u64,
    ordinal: u32,
    start: usize,
    end: usize,
    digest: &str,
) -> SpokeResult<String> {
    match jcs_sha256_hex(&json!({
        "document_id": document_id,
        "version": version,
        "ordinal": ordinal,
        "start": start,
        "end": end,
        "digest": digest,
        "chunk_version": CHUNK_VERSION,
    })) {
        SpokeResult::Ok(digest) => SpokeResult::Ok(format!("chunk_{digest}")),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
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
    match parse_manifest(run.manifest) {
        SpokeResult::Ok(manifest) => SpokeResult::Ok(IngestStatus {
            manifest,
            chunks: run.chunks,
            state: run.state,
            report: run.report,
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

/// A caller-chosen run handle: 1 to 128 bytes and no control characters. Checked before the
/// authority is read, a receipt is resolved or the id is echoed in a refusal.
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
