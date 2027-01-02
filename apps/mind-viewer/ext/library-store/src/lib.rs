//! The `library-store` Native Shell module: the viewer-local content-addressed
//! library store, exposed to the application through one class and one handle.
//!
//! `LibraryStore.open(root)` validates and opens the root the application
//! passes and answers a `LibraryHandle` whose methods create and update
//! libraries, upsert and remove documents, read and search exact text, and
//! record experiment provenance. No method returns an absolute host path, and
//! no crate named `mindcore*` is a dependency. Validation and persistence live
//! in [`core`], which has no Native Shell dependency.

pub mod core;

use std::path::Path;

use nsh_core::element::{class, native_module, Instance, JsError, JsObject, Registry};

/// A library's metadata, documents and excluded records, as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryRecord {
    /// The generated library id.
    pub id: String,
    /// The display name.
    pub name: String,
    /// The display description, empty when absent.
    pub description: String,
    /// Documents sorted by primary path.
    pub documents: Vec<LibraryDocument>,
    /// Excluded records sorted by path.
    pub excluded: Vec<LibraryExcluded>,
    /// The ISO-8601 UTC creation time.
    pub created_at: String,
    /// The ISO-8601 UTC last-write time.
    pub updated_at: String,
}

/// One stored document: its primary path, digest, size and aliases.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryDocument {
    /// The first path the content appeared under.
    pub path: String,
    /// The lowercase hex SHA-256 of the exact UTF-8 bytes.
    pub digest: String,
    /// The exact byte size of the content.
    pub bytes: u64,
    /// Later paths the same content appeared under.
    pub aliases: Vec<String>,
}

/// One item kept out of the admitted documents.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryExcluded {
    /// The path the container named it by.
    pub path: String,
    /// The declared size in bytes.
    pub bytes: u64,
    /// The exclusion reason code.
    pub reason: String,
    /// The sentence a user reads for that reason.
    pub sentence: String,
}

/// One document to add or replace.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryDocInput {
    /// Its display-relative path.
    pub path: String,
    /// Its exact UTF-8 text.
    pub text: String,
}

/// One excluded record to add or replace.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryExcludedInput {
    /// The path the container named it by.
    pub path: String,
    /// The declared size in bytes.
    pub bytes: u64,
    /// The exclusion reason code.
    pub reason: String,
    /// The sentence a user reads for that reason.
    pub sentence: String,
}

/// The documents and excluded records one upsert call carries.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryUpsertInput {
    /// Documents to add or replace.
    pub documents: Vec<LibraryDocInput>,
    /// Excluded records to add or replace.
    pub excluded: Vec<LibraryExcludedInput>,
}

/// The exact text of one stored document.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryDocumentText {
    /// The document's primary path.
    pub path: String,
    /// The lowercase hex SHA-256 of the exact bytes.
    pub digest: String,
    /// The exact UTF-8 text.
    pub text: String,
}

/// One matching line of a search.
#[derive(Debug, Clone, JsObject)]
pub struct LibrarySearchHit {
    /// The document's primary path.
    pub path: String,
    /// The document's digest.
    pub digest: String,
    /// The 1-based line number.
    pub line: u64,
    /// The matching line, trimmed.
    pub snippet: String,
}

/// One experiment run's provenance, as the caller records it.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryRunInput {
    /// The library the run read.
    pub library_id: String,
    /// The Mind the run worked on.
    pub mind_id: String,
    /// The caller's run identifier.
    pub run_id: String,
    /// The document digests the run used.
    pub doc_digests: Vec<String>,
    /// The harness name.
    pub harness: String,
    /// The harness tier.
    pub tier: String,
    /// The model name.
    pub model: String,
    /// The embedder configuration, kept as JSON.
    #[prop(ts = "Record<string, unknown>")]
    pub embedder_config: serde_json::Value,
    /// The optional self-loop summary.
    pub self_loop_summary: Option<String>,
    /// The optional run note.
    pub note: Option<String>,
}

/// One stored run record.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryRunProvenance {
    /// The generated record id.
    pub id: String,
    /// The library the run read.
    pub library_id: String,
    /// The Mind the run worked on.
    pub mind_id: String,
    /// The caller's run identifier.
    pub run_id: String,
    /// The document digests the run used.
    pub doc_digests: Vec<String>,
    /// The harness name.
    pub harness: String,
    /// The harness tier.
    pub tier: String,
    /// The model name.
    pub model: String,
    /// The embedder configuration, kept as JSON.
    #[prop(ts = "Record<string, unknown>")]
    pub embedder_config: serde_json::Value,
    /// The optional self-loop summary.
    pub self_loop_summary: Option<String>,
    /// The optional run note.
    pub note: Option<String>,
    /// The ISO-8601 UTC creation time.
    pub created_at: String,
}

/// The optional filters one `listRuns` call carries; both given is an AND.
#[derive(Debug, Clone, JsObject)]
pub struct LibraryRunFilter {
    /// Keep runs recorded for this library.
    pub library_id: Option<String>,
    /// Keep runs recorded for this Mind.
    pub mind_id: Option<String>,
}

impl From<core::Library> for LibraryRecord {
    fn from(library: core::Library) -> Self {
        LibraryRecord {
            id: library.id,
            name: library.name,
            description: library.description,
            documents: library.documents.into_iter().map(Into::into).collect(),
            excluded: library.excluded.into_iter().map(Into::into).collect(),
            created_at: library.created_at,
            updated_at: library.updated_at,
        }
    }
}

impl From<core::Document> for LibraryDocument {
    fn from(document: core::Document) -> Self {
        LibraryDocument {
            path: document.path,
            digest: document.digest,
            bytes: document.bytes,
            aliases: document.aliases,
        }
    }
}

impl From<core::Excluded> for LibraryExcluded {
    fn from(excluded: core::Excluded) -> Self {
        LibraryExcluded {
            path: excluded.path,
            bytes: excluded.bytes,
            reason: excluded.reason,
            sentence: excluded.sentence,
        }
    }
}

impl From<LibraryDocInput> for core::DocInput {
    fn from(input: LibraryDocInput) -> Self {
        core::DocInput {
            path: input.path,
            text: input.text,
        }
    }
}

impl From<LibraryExcludedInput> for core::ExcludedInput {
    fn from(input: LibraryExcludedInput) -> Self {
        core::ExcludedInput {
            path: input.path,
            bytes: input.bytes,
            reason: input.reason,
            sentence: input.sentence,
        }
    }
}

impl From<core::DocumentText> for LibraryDocumentText {
    fn from(document: core::DocumentText) -> Self {
        LibraryDocumentText {
            path: document.path,
            digest: document.digest,
            text: document.text,
        }
    }
}

impl From<core::SearchHit> for LibrarySearchHit {
    fn from(hit: core::SearchHit) -> Self {
        LibrarySearchHit {
            path: hit.path,
            digest: hit.digest,
            line: hit.line,
            snippet: hit.snippet,
        }
    }
}

impl From<LibraryRunInput> for core::RunInput {
    fn from(input: LibraryRunInput) -> Self {
        core::RunInput {
            library_id: input.library_id,
            mind_id: input.mind_id,
            run_id: input.run_id,
            doc_digests: input.doc_digests,
            harness: input.harness,
            tier: input.tier,
            model: input.model,
            embedder_config: input.embedder_config,
            self_loop_summary: input.self_loop_summary,
            note: input.note,
        }
    }
}

impl From<core::RunRecord> for LibraryRunProvenance {
    fn from(record: core::RunRecord) -> Self {
        LibraryRunProvenance {
            id: record.id,
            library_id: record.library_id,
            mind_id: record.mind_id,
            run_id: record.run_id,
            doc_digests: record.doc_digests,
            harness: record.harness,
            tier: record.tier,
            model: record.model,
            embedder_config: record.embedder_config,
            self_loop_summary: record.self_loop_summary,
            note: record.note,
            created_at: record.created_at,
        }
    }
}

/// Opens a viewer-local library store under one root directory.
#[class]
pub struct LibraryStore;

#[class]
impl LibraryStore {
    /// Opens the library store under `root`, creating it when missing.
    ///
    /// `root` must be an absolute path with no `..` and no symlink component;
    /// any other root is refused with `INVALID_ROOT`.
    pub fn open(root: String) -> Result<Instance<LibraryHandle>, JsError> {
        let store = core::Store::open(Path::new(&root)).map_err(throw)?;
        Ok(Instance::new(LibraryHandle { store }))
    }
}

/// The open library store: every library operation runs through this handle.
#[class]
pub struct LibraryHandle {
    store: core::Store,
}

#[class]
impl LibraryHandle {
    /// Creates an empty library with a generated id and answers it.
    pub fn create(
        this: Instance<Self>,
        name: String,
        description: Option<String>,
    ) -> Result<LibraryRecord, JsError> {
        let store = live(&this)?;
        store
            .create_library(&name, description.as_deref())
            .map(Into::into)
            .map_err(throw)
    }

    /// Lists every library, ordered by id.
    pub fn list(this: Instance<Self>) -> Result<Vec<LibraryRecord>, JsError> {
        let store = live(&this)?;
        store
            .list_libraries()
            .map(|libraries| libraries.into_iter().map(Into::into).collect())
            .map_err(throw)
    }

    /// Answers one library by id.
    pub fn get(this: Instance<Self>, id: String) -> Result<LibraryRecord, JsError> {
        let store = live(&this)?;
        store.get_library(&id).map(Into::into).map_err(throw)
    }

    /// Updates a library's name and/or description; `null` keeps a field.
    pub fn update_meta(
        this: Instance<Self>,
        id: String,
        name: Option<String>,
        description: Option<String>,
    ) -> Result<LibraryRecord, JsError> {
        let store = live(&this)?;
        store
            .update_meta(&id, name.as_deref(), description.as_deref())
            .map(Into::into)
            .map_err(throw)
    }

    /// Deletes a library and every run recorded for it.
    pub fn delete(this: Instance<Self>, id: String) -> Result<(), JsError> {
        let store = live(&this)?;
        store.delete_library(&id).map_err(throw)
    }

    /// Adds or replaces documents (deduplicated by SHA-256) and excluded
    /// records, and answers the updated library.
    pub fn upsert_documents(
        this: Instance<Self>,
        id: String,
        input: LibraryUpsertInput,
    ) -> Result<LibraryRecord, JsError> {
        let store = live(&this)?;
        let documents: Vec<core::DocInput> = input.documents.into_iter().map(Into::into).collect();
        let excluded: Vec<core::ExcludedInput> =
            input.excluded.into_iter().map(Into::into).collect();
        store
            .upsert_documents(&id, &documents, &excluded)
            .map(Into::into)
            .map_err(throw)
    }

    /// Removes each path: a primary path drops the document, an alias path
    /// only drops that alias, and answers the updated library.
    pub fn remove_documents(
        this: Instance<Self>,
        id: String,
        paths: Vec<String>,
    ) -> Result<LibraryRecord, JsError> {
        let store = live(&this)?;
        store
            .remove_documents(&id, &paths)
            .map(Into::into)
            .map_err(throw)
    }

    /// Reads the exact text of a document by primary path or alias.
    pub fn read_document(
        this: Instance<Self>,
        id: String,
        path: String,
    ) -> Result<LibraryDocumentText, JsError> {
        let store = live(&this)?;
        store
            .read_document(&id, &path)
            .map(Into::into)
            .map_err(throw)
    }

    /// Finds every line containing `query`, case-insensitively, ordered by path
    /// code point and then line number.
    pub fn search(
        this: Instance<Self>,
        id: String,
        query: String,
    ) -> Result<Vec<LibrarySearchHit>, JsError> {
        let store = live(&this)?;
        store
            .search_documents(&id, &query)
            .map(|hits| hits.into_iter().map(Into::into).collect())
            .map_err(throw)
    }

    /// Records one run's provenance against an existing library.
    pub fn record_run(
        this: Instance<Self>,
        input: LibraryRunInput,
    ) -> Result<LibraryRunProvenance, JsError> {
        let store = live(&this)?;
        store
            .record_run(input.into())
            .map(Into::into)
            .map_err(throw)
    }

    /// Lists runs, optionally filtered by library and/or Mind, ordered by
    /// creation time and then id.
    pub fn list_runs(
        this: Instance<Self>,
        filter: LibraryRunFilter,
    ) -> Result<Vec<LibraryRunProvenance>, JsError> {
        let store = live(&this)?;
        store
            .list_runs(filter.library_id.as_deref(), filter.mind_id.as_deref())
            .map(|records| records.into_iter().map(Into::into).collect())
            .map_err(throw)
    }

    /// Deletes every run recorded for one library.
    pub fn delete_runs_for_library(
        this: Instance<Self>,
        library_id: String,
    ) -> Result<(), JsError> {
        let store = live(&this)?;
        store.delete_runs_for_library(&library_id).map_err(throw)
    }
}

fn live(this: &Instance<LibraryHandle>) -> Result<core::Store, JsError> {
    if this.is_disposed() {
        return Err(
            JsError::Type("LibraryHandle is disposed".to_owned()).with_code("HANDLE_CLOSED")
        );
    }
    Ok(this.with(|handle| handle.store.clone()))
}

fn throw(error: core::StoreError) -> JsError {
    JsError::Error(error.to_string()).with_code(error.code())
}

/// `native` registers the module's classes under the one specifier `"library-store"`.
#[native_module("library-store")]
fn native(registry: &mut Registry) {
    registry.class::<LibraryStore>().class::<LibraryHandle>();
}

#[cfg(test)]
mod tests {
    use nsh_core::element::description::{ExportKind, SetDescription};

    use super::*;

    #[test]
    fn the_module_exports_only_documented_types() {
        let set = SetDescription::of(&registry()).expect("the module registers one specifier");
        assert_eq!(set.specifier, "library-store");
        assert_eq!(set.undocumented, Vec::<String>::new());
        let mut classes: Vec<&str> = set.exports_of(ExportKind::Class).collect();
        classes.sort_unstable();
        assert_eq!(classes, ["LibraryHandle", "LibraryStore"]);
    }
}
