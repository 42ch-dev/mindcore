//! Public source-document import: the Mind handle over the existing document gate.
//!
//! The handle composes, it does not write: each import builds the batch's declared document items
//! and hands them to [`mindcore_spoke::entry::batch::documents`] through the split the
//! authenticated port already holds, so validation, compare-and-swap, declarations and receipts are
//! the gate's own. There is no sequential fallback and no per-document retry that could turn one
//! gate decision into several.

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use mindcore_spi::knowledge::DocumentRef;
use mindcore_spoke::entry::batch::{
    self, BatchIdentity, BatchReceipt, BatchState, CommittedIdentity, DocumentItem, Family,
};
use mindcore_spoke::entry::split::{DOCUMENT_LABEL_INVALID, DOCUMENT_PREFIX, DOCUMENT_TYPE};
use mindcore_spoke::MindHistoryReads;
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::KnowledgeEntry;

use crate::Mind;

/// One UTF-8 source document to admit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceDocument {
    /// The gate's reserved document id; must start with `spec.`.
    pub entry_id: String,
    /// The exact UTF-8 source text; `read_document` restores it byte for byte.
    pub bytes: String,
}

/// One document batch: the caller's identity and the sources it declares.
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
        let request_digest = match batch::document_request_digest(&identity, &items, None) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let receipt = match batch::documents(split, &scope, &identity, &items, None).await {
            SpokeResult::Ok(receipt) => receipt,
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
