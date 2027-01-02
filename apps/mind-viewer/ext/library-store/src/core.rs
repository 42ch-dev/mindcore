//! The viewer-local content-addressed library store, with no Native Shell
//! dependency: libraries, documents keyed by SHA-256 digest, excluded records
//! and run provenance live below one validated root.
//!
//! Every read or write stays inside the root and returns root-relative values
//! only. Writes go through a temporary file in the target directory and a
//! rename, and every path the store touches is checked for symlinks first.

use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The longest document path the store accepts, in UTF-8 bytes.
const MAX_PATH_BYTES: usize = 1_024;

static UNIQUE: AtomicU64 = AtomicU64::new(0);

/// A refused store operation with a stable code and a message that never
/// carries an absolute host path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The store root is relative, has `..` or traverses a symlink.
    InvalidRoot(&'static str),
    /// A caller value other than an id or path is missing or malformed.
    InvalidInput(&'static str),
    /// A library id is malformed.
    InvalidId(&'static str),
    /// A document path is absolute, escapes, or carries a forbidden byte.
    InvalidPath(&'static str),
    /// The requested library, document or run does not exist.
    NotFound(&'static str),
    /// The store could not read or write its own files.
    Io,
}

impl StoreError {
    /// The stable code JS sees (`error.code`).
    pub fn code(&self) -> &'static str {
        match self {
            StoreError::InvalidRoot(_) => "INVALID_ROOT",
            StoreError::InvalidInput(_) => "INVALID_INPUT",
            StoreError::InvalidId(_) => "INVALID_ID",
            StoreError::InvalidPath(_) => "INVALID_PATH",
            StoreError::NotFound(_) => "NOT_FOUND",
            StoreError::Io => "IO",
        }
    }

    fn message(&self) -> &'static str {
        match self {
            StoreError::InvalidRoot(message)
            | StoreError::InvalidInput(message)
            | StoreError::InvalidId(message)
            | StoreError::InvalidPath(message)
            | StoreError::NotFound(message) => message,
            StoreError::Io => "the library store could not read or write its data",
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for StoreError {}

/// One library: its metadata, deduplicated documents and excluded records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Library {
    /// The generated id, only `[a-z0-9_-]`.
    pub id: String,
    /// The display name.
    pub name: String,
    /// The display description, empty when absent.
    pub description: String,
    /// Documents sorted by primary path.
    pub documents: Vec<Document>,
    /// Excluded records sorted by path.
    pub excluded: Vec<Excluded>,
    /// The ISO-8601 UTC creation time.
    pub created_at: String,
    /// The ISO-8601 UTC last-write time.
    pub updated_at: String,
}

/// One admitted document: its primary path, digest, byte size and aliases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    /// The first path the content appeared under.
    pub path: String,
    /// The lowercase hex SHA-256 of the exact UTF-8 bytes.
    pub digest: String,
    /// The exact byte size of the content.
    pub bytes: u64,
    /// Later paths the same content appeared under, in first-seen order.
    pub aliases: Vec<String>,
}

/// One item kept out of the admitted documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Excluded {
    /// The path the container named it by.
    pub path: String,
    /// The declared size in bytes.
    pub bytes: u64,
    /// The exclusion reason code.
    pub reason: String,
    /// The sentence a user reads for that reason.
    pub sentence: String,
}

/// One document handed to `upsert_documents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocInput {
    /// Its display-relative path.
    pub path: String,
    /// Its exact UTF-8 text.
    pub text: String,
}

/// One excluded record handed to `upsert_documents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcludedInput {
    /// The path the container named it by.
    pub path: String,
    /// The declared size in bytes.
    pub bytes: u64,
    /// The exclusion reason code.
    pub reason: String,
    /// The sentence a user reads for that reason.
    pub sentence: String,
}

/// The exact text of one stored document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentText {
    /// The document's primary path.
    pub path: String,
    /// The lowercase hex SHA-256 of the exact bytes.
    pub digest: String,
    /// The exact UTF-8 text.
    pub text: String,
}

/// One matching line of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    /// The document's primary path.
    pub path: String,
    /// The document's digest.
    pub digest: String,
    /// The 1-based line number.
    pub line: u64,
    /// The matching line, trimmed.
    pub snippet: String,
}

/// The provenance of one experiment run, as the caller records it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunInput {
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
    pub embedder_config: serde_json::Value,
    /// The optional self-loop summary.
    pub self_loop_summary: Option<String>,
    /// The optional run note.
    pub note: Option<String>,
}

/// One stored run record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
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
    pub embedder_config: serde_json::Value,
    /// The optional self-loop summary.
    pub self_loop_summary: Option<String>,
    /// The optional run note.
    pub note: Option<String>,
    /// The ISO-8601 UTC creation time.
    pub created_at: String,
}

/// The content-addressed library store rooted at one validated directory.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// Opens the store at `root`, creating it when missing.
    ///
    /// `root` must be absolute, free of `..` and free of symlink components;
    /// anything else is refused with `INVALID_ROOT` without naming the root.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        if !root.is_absolute() {
            return Err(StoreError::InvalidRoot(
                "the library store root must be an absolute path",
            ));
        }
        for component in root.components() {
            if matches!(component, Component::ParentDir) {
                return Err(StoreError::InvalidRoot(
                    "the library store root must not contain `..`",
                ));
            }
        }
        let mut prefix = PathBuf::new();
        for component in root.components() {
            prefix.push(component.as_os_str());
            if prefix.as_os_str().is_empty() {
                continue;
            }
            match fs::symlink_metadata(&prefix) {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() {
                        return Err(StoreError::InvalidRoot(
                            "the library store root must not traverse a symlink",
                        ));
                    }
                    if !metadata.is_dir() {
                        return Err(StoreError::InvalidRoot(
                            "the library store root must be a directory",
                        ));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(StoreError::Io),
            }
        }
        fs::create_dir_all(root).map_err(|_| StoreError::Io)?;
        let metadata = fs::symlink_metadata(root).map_err(|_| StoreError::Io)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(StoreError::InvalidRoot(
                "the library store root must be a directory",
            ));
        }
        let store = Store {
            root: root.to_path_buf(),
        };
        store.ensure_dir(&store.libraries_root())?;
        store.ensure_dir(&store.runs_root())?;
        Ok(store)
    }

    /// Creates an empty library with a generated id.
    pub fn create_library(
        &self,
        name: &str,
        description: Option<&str>,
    ) -> Result<Library, StoreError> {
        if name.trim().is_empty() {
            return Err(StoreError::InvalidInput("a library needs a non-empty name"));
        }
        let id = loop {
            let candidate = new_token("lib");
            if fs::symlink_metadata(self.library_dir(&candidate)).is_err() {
                break candidate;
            }
        };
        let now = now_iso();
        let library = Library {
            id,
            name: name.to_owned(),
            description: description.unwrap_or("").to_owned(),
            documents: Vec::new(),
            excluded: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        };
        self.ensure_dir(&self.libraries_root())?;
        self.ensure_dir(&self.library_dir(&library.id))?;
        self.ensure_dir(&self.blobs_dir(&library.id))?;
        self.save_library(&library)?;
        Ok(library)
    }

    /// Every library, ordered by id.
    pub fn list_libraries(&self) -> Result<Vec<Library>, StoreError> {
        let mut libraries = Vec::new();
        for name in self.list_dirs(&self.libraries_root())? {
            if validate_id(&name).is_err() {
                continue;
            }
            libraries.push(self.load_library(&name)?);
        }
        libraries.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(libraries)
    }

    /// One library by id.
    pub fn get_library(&self, id: &str) -> Result<Library, StoreError> {
        validate_id(id)?;
        self.load_library(id)
    }

    /// Updates a library's name and description; `None` keeps the field.
    pub fn update_meta(
        &self,
        id: &str,
        name: Option<&str>,
        description: Option<&str>,
    ) -> Result<Library, StoreError> {
        validate_id(id)?;
        let mut library = self.load_library(id)?;
        if let Some(name) = name {
            if name.trim().is_empty() {
                return Err(StoreError::InvalidInput("a library needs a non-empty name"));
            }
            library.name = name.to_owned();
        }
        if let Some(description) = description {
            library.description = description.to_owned();
        }
        library.updated_at = now_iso();
        self.save_library(&library)?;
        Ok(library)
    }

    /// Deletes a library and every run recorded for it.
    pub fn delete_library(&self, id: &str) -> Result<(), StoreError> {
        validate_id(id)?;
        let dir = self.library_dir(id);
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StoreError::Io);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound("library not found"));
            }
            Err(_) => return Err(StoreError::Io),
        }
        fs::remove_dir_all(&dir).map_err(|_| StoreError::Io)?;
        self.remove_runs(|record| record.library_id == id)
    }

    /// Adds or replaces documents and excluded records in one library.
    ///
    /// A document whose digest already exists in the library becomes an alias
    /// of the existing document; a path being replaced drops its old record
    /// first. Every input path is validated before anything is written.
    pub fn upsert_documents(
        &self,
        id: &str,
        documents: &[DocInput],
        excluded: &[ExcludedInput],
    ) -> Result<Library, StoreError> {
        validate_id(id)?;
        for document in documents {
            validate_doc_path(&document.path)?;
        }
        let mut library = self.load_library(id)?;
        let mut new_blobs: Vec<(String, Vec<u8>)> = Vec::new();
        for document in documents {
            let bytes = document.text.as_bytes();
            let digest = hex::encode(Sha256::digest(bytes));
            if library
                .documents
                .iter()
                .any(|stored| stored.path == document.path && stored.digest == digest)
            {
                continue;
            }
            remove_path(&mut library, &document.path);
            if let Some(existing) = library
                .documents
                .iter_mut()
                .find(|stored| stored.digest == digest)
            {
                if existing.path != document.path
                    && !existing.aliases.iter().any(|alias| alias == &document.path)
                {
                    existing.aliases.push(document.path.clone());
                }
            } else {
                library.documents.push(Document {
                    path: document.path.clone(),
                    digest: digest.clone(),
                    bytes: bytes.len() as u64,
                    aliases: Vec::new(),
                });
                if !new_blobs.iter().any(|(known, _)| known == &digest) {
                    new_blobs.push((digest, bytes.to_vec()));
                }
            }
        }
        for item in excluded {
            if let Some(existing) = library
                .excluded
                .iter_mut()
                .find(|record| record.path == item.path)
            {
                existing.bytes = item.bytes;
                existing.reason = item.reason.clone();
                existing.sentence = item.sentence.clone();
            } else {
                library.excluded.push(Excluded {
                    path: item.path.clone(),
                    bytes: item.bytes,
                    reason: item.reason.clone(),
                    sentence: item.sentence.clone(),
                });
            }
        }
        library
            .documents
            .sort_by(|left, right| left.path.cmp(&right.path));
        library
            .excluded
            .sort_by(|left, right| left.path.cmp(&right.path));
        library.updated_at = now_iso();
        self.ensure_dir(&self.blobs_dir(id))?;
        for (digest, bytes) in new_blobs {
            let path = self.blob_path(id, &digest);
            if fs::symlink_metadata(&path).is_err() {
                write_atomic(&self.blobs_dir(id), &path, &bytes)?;
            }
        }
        self.save_library(&library)?;
        self.prune_blobs(&library)?;
        Ok(library)
    }

    /// Removes each path: a primary path drops the whole document, an alias
    /// path only drops that alias.
    pub fn remove_documents(&self, id: &str, paths: &[String]) -> Result<Library, StoreError> {
        validate_id(id)?;
        for path in paths {
            validate_doc_path(path)?;
        }
        let mut library = self.load_library(id)?;
        for path in paths {
            let before = library.documents.len();
            library.documents.retain(|document| &document.path != path);
            if library.documents.len() != before {
                continue;
            }
            for document in &mut library.documents {
                document.aliases.retain(|alias| alias != path);
            }
        }
        library.updated_at = now_iso();
        self.save_library(&library)?;
        self.prune_blobs(&library)?;
        Ok(library)
    }

    /// Reads the exact text of a document by its primary path or one of its
    /// aliases.
    pub fn read_document(&self, id: &str, path: &str) -> Result<DocumentText, StoreError> {
        validate_id(id)?;
        validate_doc_path(path)?;
        let library = self.load_library(id)?;
        let document = library
            .documents
            .iter()
            .find(|document| {
                document.path == path || document.aliases.iter().any(|alias| alias == path)
            })
            .ok_or(StoreError::NotFound("document not found"))?;
        let bytes = self
            .read_regular(&self.blob_path(id, &document.digest))?
            .ok_or(StoreError::NotFound("document not found"))?;
        let text = String::from_utf8(bytes).map_err(|_| StoreError::Io)?;
        Ok(DocumentText {
            path: document.path.clone(),
            digest: document.digest.clone(),
            text,
        })
    }

    /// Finds every line containing `query`, case-insensitively.
    ///
    /// Hits are ordered by path code point, then line number. A blank query
    /// answers no hits, and nothing is written.
    pub fn search_documents(&self, id: &str, query: &str) -> Result<Vec<SearchHit>, StoreError> {
        validate_id(id)?;
        let library = self.load_library(id)?;
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let needle = query.to_lowercase();
        let mut hits = Vec::new();
        for document in &library.documents {
            let bytes = self
                .read_regular(&self.blob_path(id, &document.digest))?
                .ok_or(StoreError::Io)?;
            let text = String::from_utf8(bytes).map_err(|_| StoreError::Io)?;
            for (index, line) in text.split('\n').enumerate() {
                if line.to_lowercase().contains(&needle) {
                    hits.push(SearchHit {
                        path: document.path.clone(),
                        digest: document.digest.clone(),
                        line: (index + 1) as u64,
                        snippet: line.trim().to_owned(),
                    });
                }
            }
        }
        hits.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| left.line.cmp(&right.line))
        });
        Ok(hits)
    }

    /// Records one run's provenance against an existing library.
    pub fn record_run(&self, input: RunInput) -> Result<RunRecord, StoreError> {
        validate_id(&input.library_id)?;
        self.load_library(&input.library_id)?;
        let created_at = now_iso();
        let id = loop {
            let candidate = new_token("run");
            if fs::symlink_metadata(self.run_path(&candidate)).is_err() {
                break candidate;
            }
        };
        let record = RunRecord {
            id,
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
            created_at,
        };
        self.ensure_dir(&self.runs_root())?;
        write_atomic(
            &self.runs_root(),
            &self.run_path(&record.id),
            &serde_json::to_vec(&record).map_err(|_| StoreError::Io)?,
        )?;
        Ok(record)
    }

    /// Lists runs, optionally filtered by library and Mind, ordered by
    /// creation time and then id.
    pub fn list_runs(
        &self,
        library_id: Option<&str>,
        mind_id: Option<&str>,
    ) -> Result<Vec<RunRecord>, StoreError> {
        let mut records = self.read_runs()?;
        records.retain(|record| {
            library_id.is_none_or(|id| record.library_id == id)
                && mind_id.is_none_or(|id| record.mind_id == id)
        });
        records.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(records)
    }

    /// Deletes every run recorded for one library.
    pub fn delete_runs_for_library(&self, library_id: &str) -> Result<(), StoreError> {
        validate_id(library_id)?;
        self.remove_runs(|record| record.library_id == library_id)
    }

    fn libraries_root(&self) -> PathBuf {
        self.root.join("libraries")
    }

    fn runs_root(&self) -> PathBuf {
        self.root.join("runs")
    }

    fn library_dir(&self, id: &str) -> PathBuf {
        self.libraries_root().join(id)
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.library_dir(id).join("library.json")
    }

    fn blobs_dir(&self, id: &str) -> PathBuf {
        self.library_dir(id).join("blobs")
    }

    fn blob_path(&self, id: &str, digest: &str) -> PathBuf {
        self.blobs_dir(id).join(digest)
    }

    fn run_path(&self, run_id: &str) -> PathBuf {
        self.runs_root().join(format!("{run_id}.json"))
    }

    /// Deletes blob files whose digest no document in `library` references.
    fn prune_blobs(&self, library: &Library) -> Result<(), StoreError> {
        let referenced: HashSet<&str> = library
            .documents
            .iter()
            .map(|document| document.digest.as_str())
            .collect();
        let dir = self.blobs_dir(&library.id);
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StoreError::Io);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(StoreError::Io),
        }
        for entry in fs::read_dir(&dir).map_err(|_| StoreError::Io)? {
            let entry = entry.map_err(|_| StoreError::Io)?;
            let name = entry.file_name();
            if name.to_str().is_some_and(|name| referenced.contains(name)) {
                continue;
            }
            let path = entry.path();
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() || !metadata.is_file() {
                        return Err(StoreError::Io);
                    }
                    fs::remove_file(&path).map_err(|_| StoreError::Io)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(StoreError::Io),
            }
        }
        Ok(())
    }

    fn ensure_dir(&self, path: &Path) -> Result<(), StoreError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StoreError::Io);
                }
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(path).map_err(|_| StoreError::Io)?;
                let metadata = fs::symlink_metadata(path).map_err(|_| StoreError::Io)?;
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StoreError::Io);
                }
                Ok(())
            }
            Err(_) => Err(StoreError::Io),
        }
    }

    fn load_library(&self, id: &str) -> Result<Library, StoreError> {
        validate_id(id)?;
        let dir = self.library_dir(id);
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StoreError::Io);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(StoreError::NotFound("library not found"));
            }
            Err(_) => return Err(StoreError::Io),
        }
        let bytes = self
            .read_regular(&self.meta_path(id))?
            .ok_or(StoreError::NotFound("library not found"))?;
        let library: Library = serde_json::from_slice(&bytes).map_err(|_| StoreError::Io)?;
        if library.id != id {
            return Err(StoreError::Io);
        }
        Ok(library)
    }

    fn save_library(&self, library: &Library) -> Result<(), StoreError> {
        self.ensure_dir(&self.library_dir(&library.id))?;
        write_atomic(
            &self.library_dir(&library.id),
            &self.meta_path(&library.id),
            &serde_json::to_vec(library).map_err(|_| StoreError::Io)?,
        )
    }

    fn read_regular(&self, path: &Path) -> Result<Option<Vec<u8>>, StoreError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    return Err(StoreError::Io);
                }
                fs::read(path).map(Some).map_err(|_| StoreError::Io)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(StoreError::Io),
        }
    }

    fn list_dirs(&self, path: &Path) -> Result<Vec<String>, StoreError> {
        let mut names = Vec::new();
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StoreError::Io);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(names),
            Err(_) => return Err(StoreError::Io),
        }
        let entries = fs::read_dir(path).map_err(|_| StoreError::Io)?;
        for entry in entries {
            let entry = entry.map_err(|_| StoreError::Io)?;
            let metadata = fs::symlink_metadata(entry.path()).map_err(|_| StoreError::Io)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                continue;
            }
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| StoreError::Io)?;
            names.push(name);
        }
        Ok(names)
    }

    fn read_runs(&self) -> Result<Vec<RunRecord>, StoreError> {
        let mut records = Vec::new();
        let root = self.runs_root();
        match fs::symlink_metadata(&root) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(StoreError::Io);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(records),
            Err(_) => return Err(StoreError::Io),
        }
        let entries = fs::read_dir(&root).map_err(|_| StoreError::Io)?;
        for entry in entries {
            let entry = entry.map_err(|_| StoreError::Io)?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let bytes = self
                .read_regular(&path)?
                .ok_or(StoreError::NotFound("run not found"))?;
            let record: RunRecord = serde_json::from_slice(&bytes).map_err(|_| StoreError::Io)?;
            records.push(record);
        }
        Ok(records)
    }

    fn remove_runs(&self, should_remove: impl Fn(&RunRecord) -> bool) -> Result<(), StoreError> {
        for record in self.read_runs()? {
            if !should_remove(&record) {
                continue;
            }
            let path = self.run_path(&record.id);
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() || !metadata.is_file() {
                        return Err(StoreError::Io);
                    }
                    fs::remove_file(&path).map_err(|_| StoreError::Io)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(StoreError::Io),
            }
        }
        Ok(())
    }
}

/// Writes `bytes` to a temporary sibling and renames it over `target`.
fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    if let Ok(metadata) = fs::symlink_metadata(target) {
        if metadata.file_type().is_symlink() {
            return Err(StoreError::Io);
        }
    }
    let temp = dir.join(format!(
        ".tmp-{}-{}-{}",
        std::process::id(),
        now_nanos(),
        UNIQUE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|_| StoreError::Io)?;
    if file.write_all(bytes).is_err() {
        drop(file);
        let _ = fs::remove_file(&temp);
        return Err(StoreError::Io);
    }
    drop(file);
    if fs::rename(&temp, target).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(StoreError::Io);
    }
    Ok(())
}

/// Removes `path` as a primary document path or an alias.
fn remove_path(library: &mut Library, path: &str) {
    library.documents.retain(|document| document.path != path);
    for document in &mut library.documents {
        document.aliases.retain(|alias| alias != path);
    }
}

/// A generated id or token: a lowercase prefix and lowercase hex digits.
fn new_token(prefix: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(now_nanos().to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(UNIQUE.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("{prefix}-{}", &digest[..16])
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn validate_id(id: &str) -> Result<(), StoreError> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(StoreError::InvalidId("invalid library id"));
    }
    Ok(())
}

fn validate_doc_path(path: &str) -> Result<(), StoreError> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err(StoreError::InvalidPath("invalid document path"));
    }
    if path.starts_with('/') || Path::new(path).is_absolute() {
        return Err(StoreError::InvalidPath(
            "a document path must stay relative to the library",
        ));
    }
    if path.contains('\\') || path.chars().any(|c| c.is_control()) {
        return Err(StoreError::InvalidPath(
            "a document path must not contain a backslash or a control character",
        ));
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(StoreError::InvalidPath(
                "a document path must not contain empty, `.` or `..` segments",
            ));
        }
    }
    Ok(())
}
