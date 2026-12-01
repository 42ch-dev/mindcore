//! Object reads and writes: document blobs, trees, commits, their trailers, and
//! the two attempt sentinels.
//!
//! A document commit holds one document: a tree built from the request path (one
//! blob at the leaf, directories above it), exactly one parent when the document
//! already has a version, and the three `Document-*` trailers. A commit staged with
//! attribution carries six `Write-*` trailers after them and, when the write
//! declared dependencies, one `Write-Dependencies` line. No `Write-*` key shares a
//! prefix with a `Document-*` key, so the addition changes no document read. A
//! tombstone has the empty tree and is the same shape otherwise, which is why `head`
//! answers version and deleted from one commit read whatever the chain length.
//!
//! Record commits — the attempt sentinels here, and the batch, lineage and
//! settlement records their own modules write — use the fixed identity and
//! timestamp zero, so identical record content yields an identical object id and
//! a retried write is idempotent. Only document commits carry a clock.

use gix::actor::SignatureRef;
use gix::hash::ObjectId;
use gix::objs::tree::EntryKind;
use gix::objs::Tree;
use mindcore_spi::knowledge::KnowledgeError;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

/// The identity every commit this store writes carries, in both the author and
/// the committer field.
const IDENTITY_NAME: &str = "mindcore-knowledge";
const IDENTITY_EMAIL: &str = "knowledge@mindcore.invalid";

/// The fixed timestamp of a record commit: the epoch, offset zero.
const RECORD_TIME: &str = "0 +0000";

const LIVE_MARKER: &str = "mindcore-attempt: live";
const REVOKED_MARKER: &str = "mindcore-attempt: revoked";

const TRAILER_VERSION: &str = "Document-Version: ";
const TRAILER_STATE: &str = "Document-State: ";
/// The staged document's address, escaped as one component per field. This is the
/// binding of a staging credential to its address: neither the staging ref name nor
/// the version/state trailers can carry it, and a candidate's `DocumentRef` is a
/// caller-held value. `%` never appears literally in an encoded component (it opens
/// an escape token), so the separator is unambiguous.
const TRAILER_ADDRESS: &str = "Document-Address: ";

// The attribution trailers, written only by `write_document_attributed`. The order
// below is the composition order, and no key shares a prefix with a `Document-*` key,
// so a document reader and an attribution reader never see each other's lines.
const TRAILER_PRINCIPAL: &str = "Write-Principal: ";
const TRAILER_SESSION: &str = "Write-Session: ";
const TRAILER_REQUEST: &str = "Write-Request: ";
const TRAILER_DIGEST: &str = "Write-Digest: ";
const TRAILER_TOOL: &str = "Write-Tool: ";
const TRAILER_COMPILER: &str = "Write-Compiler: ";
const TRAILER_DEPENDENCIES: &str = "Write-Dependencies: ";

/// The longest accepted attribution scalar, in bytes.
const MAX_ATTRIBUTION: usize = 256;
/// The most dependencies one write may declare.
const MAX_DEPENDENCIES: usize = 64;
/// The longest accepted encoded dependency list, in bytes.
const MAX_DEPENDENCIES_TEXT: usize = 4096;

/// What a document commit's trailers say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trailers {
    pub version: u64,
    pub deleted: bool,
    /// The two encoded components naming the document, or `None` for a commit this
    /// store did not write as a document version.
    pub address: Option<(String, String)>,
}

/// One version a write declares it read, as `(collection, entry_id, version)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    pub collection: String,
    pub entry_id: String,
    pub version: u64,
}

/// The host-attested attribution a staged candidate's commit carries.
///
/// The six scalars and the declared dependencies are composed by the store into the
/// commit's trailers, so a caller never hands in a trailer string. [`Attribution::none`]
/// is the absent value: the trait's `stage` path composes no `Write-*` line at all.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attribution {
    pub principal: String,
    pub session: String,
    pub request_id: String,
    pub digest: String,
    pub tool: String,
    pub compiler: String,
    pub dependencies: Vec<Dependency>,
}

impl Attribution {
    /// The absent attribution: no `Write-*` line is composed.
    pub fn none() -> Self {
        Self::default()
    }

    /// The trailer text this attribution contributes, or `""` for [`Self::none`].
    ///
    /// Every value is checked against its grammar here, before any object is written, so
    /// a value that cannot be encoded refuses the stage instead of entering the object
    /// store. A set with some scalars and not others is refused rather than written
    /// partially, because `read_attribution` treats a partial set as corruption.
    fn trailer_lines(&self) -> Result<String, KnowledgeError> {
        if *self == Self::none() {
            return Ok(String::new());
        }
        for (key, value) in [
            (TRAILER_PRINCIPAL, &self.principal),
            (TRAILER_SESSION, &self.session),
            (TRAILER_REQUEST, &self.request_id),
            (TRAILER_TOOL, &self.tool),
            (TRAILER_COMPILER, &self.compiler),
        ] {
            text_value(key, value)?;
        }
        if self.digest.len() != 64
            || !self
                .digest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(KnowledgeError::InvalidDocument(format!(
                "{TRAILER_DIGEST}must be 64 lowercase hex digits"
            )));
        }
        let mut text = format!(
            "{TRAILER_PRINCIPAL}{}\n{TRAILER_SESSION}{}\n{TRAILER_REQUEST}{}\n\
             {TRAILER_DIGEST}{}\n{TRAILER_TOOL}{}\n{TRAILER_COMPILER}{}\n",
            self.principal, self.session, self.request_id, self.digest, self.tool, self.compiler
        );
        if !self.dependencies.is_empty() {
            text.push_str(TRAILER_DEPENDENCIES);
            text.push_str(&encode_dependencies(&self.dependencies)?);
            text.push('\n');
        }
        Ok(text)
    }
}

/// One attribution scalar's grammar: single-line text of 1 to 256 bytes.
fn text_value(key: &str, value: &str) -> Result<(), KnowledgeError> {
    let bytes = value.as_bytes();
    let bad = bytes.is_empty()
        || bytes.len() > MAX_ATTRIBUTION
        || bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n' | 0))
        || bytes.first() == Some(&b' ')
        || bytes.last() == Some(&b' ');
    if bad {
        return Err(KnowledgeError::InvalidDocument(format!(
            "{key}must be 1 to {MAX_ATTRIBUTION} bytes of single-line text"
        )));
    }
    Ok(())
}

/// The encoded dependency list: `enc(collection)/enc(entry_id)@<version>`, comma-separated.
///
/// Both separators are outside the encoder's literal alphabet, so neither can appear in a
/// component and the spelling is unambiguous.
fn encode_dependencies(dependencies: &[Dependency]) -> Result<String, KnowledgeError> {
    if dependencies.len() > MAX_DEPENDENCIES {
        return Err(KnowledgeError::InvalidDocument(format!(
            "at most {MAX_DEPENDENCIES} dependencies per write"
        )));
    }
    let mut triples = Vec::with_capacity(dependencies.len());
    for dependency in dependencies {
        if dependency.version == 0 {
            return Err(KnowledgeError::InvalidDocument(format!(
                "dependency {}/{} has version 0",
                dependency.collection, dependency.entry_id
            )));
        }
        triples.push(format!(
            "{}/{}@{}",
            crate::store::refs::enc("dependency collection", dependency.collection.as_bytes())?,
            crate::store::refs::enc("dependency entry id", dependency.entry_id.as_bytes())?,
            dependency.version
        ));
    }
    let text = triples.join(",");
    if text.len() > MAX_DEPENDENCIES_TEXT {
        return Err(KnowledgeError::InvalidDocument(format!(
            "dependency list is longer than {MAX_DEPENDENCIES_TEXT} bytes"
        )));
    }
    Ok(text)
}

/// The two attempt sentinel object ids, computed once when the store opens.
///
/// A live and a revoked attempt point at one of these, both with the empty tree,
/// no parents, the fixed identity and timestamp zero, so liveness is one ref read
/// plus one id comparison and a released attempt can never be recreated.
#[derive(Clone, Copy, Debug)]
pub struct Sentinels {
    pub live: ObjectId,
    pub revoked: ObjectId,
}

impl Sentinels {
    /// Write both sentinels, or read them back if a previous open wrote them.
    /// Deterministic content makes either path produce the same ids.
    pub fn write(repo: &gix::Repository) -> Result<Self, KnowledgeError> {
        Ok(Self {
            live: sentinel_commit(repo, LIVE_MARKER)?,
            revoked: sentinel_commit(repo, REVOKED_MARKER)?,
        })
    }

    /// Which sentinel `id` is, if either.
    pub fn classify(&self, id: &ObjectId) -> Option<bool> {
        if *id == self.live {
            Some(true)
        } else if *id == self.revoked {
            Some(false)
        } else {
            None
        }
    }
}

/// Write one tree holding `oid` under `name`. The record commits use this to
/// carry their blob; a document commit builds its path tree instead.
pub fn single_entry_tree(
    repo: &gix::Repository,
    name: &str,
    oid: ObjectId,
) -> Result<ObjectId, KnowledgeError> {
    write_tree_node(repo, name, EntryKind::Blob, oid)
}

/// Write one commit with the record identity and timestamp zero, carrying `message`
/// verbatim over the empty tree.
///
/// Test-only: it is how a fixture stores a commit this store would never write — a malformed
/// or hostile one — without going through [`write_document`]'s shape.
#[cfg(test)]
pub fn write_record_document(
    repo: &gix::Repository,
    message: &str,
) -> Result<ObjectId, KnowledgeError> {
    record_commit_with_tree(repo, message, repo.empty_tree().id)
}

/// Write one commit with the record identity and timestamp zero around `tree`.
pub fn record_commit_with_tree(
    repo: &gix::Repository,
    message: &str,
    tree: ObjectId,
) -> Result<ObjectId, KnowledgeError> {
    let signature = SignatureRef {
        name: IDENTITY_NAME.into(),
        email: IDENTITY_EMAIL.into(),
        time: RECORD_TIME,
    };
    let commit = repo
        .new_commit_as(signature, signature, message, tree, Vec::<ObjectId>::new())
        .map_err(provider_failed)?;
    Ok(commit.id().detach())
}

/// One sentinel commit: the record identity and timestamp zero around the empty
/// tree. Same message, same object id, whoever writes it.
fn sentinel_commit(repo: &gix::Repository, message: &str) -> Result<ObjectId, KnowledgeError> {
    record_commit_with_tree(repo, message, repo.empty_tree().id)
}

/// Write one document commit with no attribution, and return its object id.
///
/// Test-only: it is how a fixture writes the candidate the trait's `stage` path produces,
/// without going through [`write_document_attributed`]. Production always composes through
/// the attributed form, which `Attribution::none()` makes equivalent to this one.
#[cfg(test)]
pub fn write_document(
    repo: &gix::Repository,
    document: &mindcore_spi::knowledge::DocumentRef,
    path: &str,
    bytes: &[u8],
    parent: Option<ObjectId>,
    version: u64,
) -> Result<ObjectId, KnowledgeError> {
    write_document_attributed(
        repo,
        document,
        path,
        bytes,
        parent,
        version,
        &Attribution::none(),
    )
}

/// Write one document commit and return its object id.
///
/// `parent` is the previous version of the same document and `version` is its
/// version plus one, or one for a root. Empty `bytes` is the tombstone: no blob,
/// the empty tree, and `Document-State: deleted`.
///
/// `attribution` rides the commit as the `Write-*` trailers; `Attribution::none()` composes
/// exactly the unattributed message. The composition is the store's: a caller names the six
/// scalars and the dependency triples, never a trailer string.
pub fn write_document_attributed(
    repo: &gix::Repository,
    document: &mindcore_spi::knowledge::DocumentRef,
    path: &str,
    bytes: &[u8],
    parent: Option<ObjectId>,
    version: u64,
    attribution: &Attribution,
) -> Result<ObjectId, KnowledgeError> {
    // Checked before the blob and tree: an unencodable attribution refuses the stage and
    // leaves no object behind.
    let write_trailers = attribution.trailer_lines()?;
    let deleted = bytes.is_empty();
    let tree = if deleted {
        repo.empty_tree().id
    } else {
        write_tree(repo, path, bytes)?
    };
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|err| KnowledgeError::ProviderFailed(format!("system clock: {err}")))?
        .as_secs();
    let time = format!("{seconds} +0000");
    let signature = SignatureRef {
        name: IDENTITY_NAME.into(),
        email: IDENTITY_EMAIL.into(),
        time: &time,
    };
    let address = address_of(document)?;
    let mut message = format!(
        "mindcore document v{version}\n\n{TRAILER_VERSION}{version}\n{TRAILER_STATE}{}\n\
         {TRAILER_ADDRESS}{}/{}\n",
        if deleted { "deleted" } else { "live" },
        address.0,
        address.1
    );
    message.push_str(&write_trailers);
    let commit = repo
        .new_commit_as(
            signature,
            signature,
            message,
            tree,
            parent.into_iter().collect::<Vec<_>>(),
        )
        .map_err(provider_failed)?;
    Ok(commit.id().detach())
}

/// Build the path tree from the leaf upwards and write its root. The leaf name
/// is the path's last segment; every earlier segment is a directory.
fn write_tree(
    repo: &gix::Repository,
    path: &str,
    bytes: &[u8],
) -> Result<ObjectId, KnowledgeError> {
    let mut segments = path.split('/').rev();
    let leaf = segments.next().unwrap_or_default();
    if leaf.is_empty() || segments.clone().any(|segment| segment.is_empty()) {
        return Err(KnowledgeError::InvalidDocument(format!(
            "path has an empty segment: {path}"
        )));
    }
    let blob = repo.write_blob(bytes).map_err(provider_failed)?.detach();
    let mut current = write_tree_node(repo, leaf, EntryKind::Blob, blob)?;
    for segment in segments {
        current = write_tree_node(repo, segment, EntryKind::Tree, current)?;
    }
    Ok(current)
}

fn write_tree_node(
    repo: &gix::Repository,
    name: &str,
    kind: EntryKind,
    oid: ObjectId,
) -> Result<ObjectId, KnowledgeError> {
    let tree = Tree {
        entries: vec![gix::objs::tree::Entry {
            mode: kind.into(),
            filename: name.into(),
            oid,
        }],
    };
    repo.write_object(tree)
        .map(|id| id.detach())
        .map_err(provider_failed)
}

/// A process-global tally of the object reads the store performs, so a cost claim can be
/// asserted rather than argued.
///
/// The counters sit on the only four functions that reach an object: `read_document` (blob
/// bytes and the trees above them), `read_trailers` (one commit), `read_attribution` (one
/// commit's message), and `first_parent` (one commit's parent link). Reset, run an operation,
/// read the tally.
///
/// Compiled in every build — an integration test links this crate as an ordinary dependency, so
/// `cfg(test)` would hide the counter from it. Outside a test nothing reads the tally, so the
/// three relaxed increments are the whole cost.
pub mod reads {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DOCUMENTS: AtomicUsize = AtomicUsize::new(0);
    static TRAILERS: AtomicUsize = AtomicUsize::new(0);
    static PARENTS: AtomicUsize = AtomicUsize::new(0);

    /// Zero all three counters.
    pub fn reset() {
        DOCUMENTS.store(0, Ordering::SeqCst);
        TRAILERS.store(0, Ordering::SeqCst);
        PARENTS.store(0, Ordering::SeqCst);
    }

    /// `(document reads, commit reads, parent-link reads)` since the last [`reset`].
    pub fn tally() -> (usize, usize, usize) {
        (
            DOCUMENTS.load(Ordering::SeqCst),
            TRAILERS.load(Ordering::SeqCst),
            PARENTS.load(Ordering::SeqCst),
        )
    }

    pub(crate) fn document() {
        DOCUMENTS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn trailers() {
        TRAILERS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn parent() {
        PARENTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// The document bytes a commit holds: the leaf blob's bytes, or empty for a
/// tombstone's empty tree.
pub fn read_document(repo: &gix::Repository, commit: ObjectId) -> Result<Vec<u8>, KnowledgeError> {
    reads::document();
    let object = commit_object(repo, commit)?;
    document_bytes(repo, object.tree().map_err(provider_failed)?, commit)
}

/// The document bytes a decoded commit's tree holds: the leaf blob's bytes, or
/// empty for a tombstone's empty tree. The commit id is passed for the error
/// messages — a corrupted store names the commit, not a bare "one of the paths
/// was wrong" — and the read is counted by the caller, so a reader that derives
/// several answers from one commit counts the object once.
fn document_bytes<'repo>(
    repo: &'repo gix::Repository,
    mut tree: gix::Tree<'repo>,
    commit: ObjectId,
) -> Result<Vec<u8>, KnowledgeError> {
    loop {
        let only_entry = {
            let mut entries = tree.iter();
            let first = entries.next().transpose().map_err(provider_failed)?;
            if entries.next().is_some() {
                return Err(KnowledgeError::ProviderFailed(format!(
                    "document commit {commit} holds more than one path"
                )));
            }
            first.map(|entry| (entry.kind(), entry.oid().to_owned()))
        };
        let Some((kind, oid)) = only_entry else {
            return Ok(Vec::new());
        };
        match kind {
            EntryKind::Blob => {
                let blob = repo.find_blob(oid).map_err(provider_failed)?;
                return Ok(blob.detach().data);
            }
            EntryKind::Tree => tree = repo.find_tree(oid).map_err(provider_failed)?,
            _ => {
                return Err(KnowledgeError::ProviderFailed(format!(
                    "document commit {commit} holds a non-file entry"
                )))
            }
        }
    }
}

/// The trailers, the document bytes and the attribution of one commit, from one
/// object read.
///
/// A reader that serves a document while proving *which* commit it served needs
/// the three answers to be the same commit's, so the commit is loaded here once
/// and every answer is derived from that load: pairing one commit's bytes with
/// another's attribution would serve a document no reader can explain.
pub(crate) fn read_head(
    repo: &gix::Repository,
    commit: ObjectId,
    #[cfg(test)] tally: &ReadTally,
) -> Result<(Trailers, Vec<u8>, Option<Attribution>), KnowledgeError> {
    let object = commit_object(repo, commit)?;
    let tree = object.tree().map_err(provider_failed)?;
    let message = object.message_raw().map_err(provider_failed)?;
    #[cfg(test)]
    tally.trailers();
    let trailers = trailers_of(commit, message)?;
    let attribution = attribution_of(commit, message)?;
    #[cfg(test)]
    tally.document();
    let bytes = document_bytes(repo, tree, commit)?;
    Ok((trailers, bytes, attribution))
}

/// The object-read tally one read-only view collects.
///
/// The same three counters the contract fixture reads globally, scoped to the
/// view that did the reading: two views cannot pollute each other's answer, so a
/// caller (or a test) can assert what one view read without holding a lock. The
/// tally exists for that assertion alone, so a production build carries none of it.
#[cfg(test)]
pub struct ReadTally {
    documents: AtomicUsize,
    trailers: AtomicUsize,
}

#[cfg(test)]
impl ReadTally {
    pub(crate) fn new() -> Self {
        Self {
            documents: AtomicUsize::new(0),
            trailers: AtomicUsize::new(0),
        }
    }

    fn document(&self) {
        self.documents.fetch_add(1, Ordering::Relaxed);
    }

    fn trailers(&self) {
        self.trailers.fetch_add(1, Ordering::Relaxed);
    }

    /// `(document reads, trailer reads)` since the view was opened.
    ///
    /// A parent counter would be structurally zero here: the view's only entry is `head`, which
    /// reads one commit and never walks to a parent. Counting what is not measured is how an
    /// assertion ends up proving nothing, so the tuple carries the two reads a change could move.
    pub fn tally(&self) -> (usize, usize) {
        (
            self.documents.load(Ordering::Relaxed),
            self.trailers.load(Ordering::Relaxed),
        )
    }
}

/// The version and deleted flag of a document commit, from its trailers.
pub fn read_trailers(repo: &gix::Repository, commit: ObjectId) -> Result<Trailers, KnowledgeError> {
    reads::trailers();
    let object = commit_object(repo, commit)?;
    let message = object.message_raw().map_err(provider_failed)?;
    trailers_of(commit, message)
}

/// The trailer parser both readers share.
fn trailers_of(commit: ObjectId, message: &[u8]) -> Result<Trailers, KnowledgeError> {
    let text = std::str::from_utf8(message).map_err(|_| {
        KnowledgeError::ProviderFailed(format!("commit {commit} has a non-UTF-8 message"))
    })?;
    let mut trailers = Trailers {
        version: 0,
        deleted: false,
        address: None,
    };
    let mut seen_version = false;
    let mut seen_state = false;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix(TRAILER_VERSION) {
            trailers.version = value.parse().map_err(|_| {
                KnowledgeError::ProviderFailed(format!(
                    "commit {commit} has a malformed version trailer"
                ))
            })?;
            seen_version = true;
        } else if let Some(value) = line.strip_prefix(TRAILER_STATE) {
            trailers.deleted = match value {
                "live" => false,
                "deleted" => true,
                _ => {
                    return Err(KnowledgeError::ProviderFailed(format!(
                        "commit {commit} has an unknown state trailer: {value}"
                    )))
                }
            };
            seen_state = true;
        } else if let Some(value) = line.strip_prefix(TRAILER_ADDRESS) {
            let (collection, entry_id) = value.split_once('/').ok_or_else(|| {
                KnowledgeError::ProviderFailed(format!(
                    "commit {commit} has a malformed address trailer"
                ))
            })?;
            trailers.address = Some((collection.to_owned(), entry_id.to_owned()));
        }
    }
    if !seen_version || !seen_state || trailers.address.is_none() {
        return Err(KnowledgeError::ProviderFailed(format!(
            "commit {commit} is not a document commit"
        )));
    }
    // Versions start at one, and zero is this store's spelling for "no head". A
    // stored zero would therefore read as an absent document — a corrupt commit
    // masquerading as a free id — so it is refused here, at the one place every
    // reader passes through.
    if trailers.version == 0 {
        return Err(KnowledgeError::ProviderFailed(format!(
            "commit {commit} carries version 0, which is not a document version"
        )));
    }
    Ok(trailers)
}

/// The attribution a commit carries, or `None` for a commit written without one.
///
/// A commit carrying some but not all of the six scalars is refused: a partial set is a
/// composition fault, and answering it as attribution would let a caller treat an unproven
/// request id as proof. A commit carrying none is the trait-`stage` path — a valid document
/// commit — so this reader proves *attribution* while `read_trailers` proves a document
/// commit, and a caller that needs both asks both.
///
/// Each key may appear at most once: the composer emits one line per key, and two
/// `Write-Request` lines would name two requests the §2.2 receipt check cannot choose between.
pub fn read_attribution(
    repo: &gix::Repository,
    commit: ObjectId,
) -> Result<Option<Attribution>, KnowledgeError> {
    reads::trailers();
    let object = commit_object(repo, commit)?;
    let message = object.message_raw().map_err(provider_failed)?;
    attribution_of(commit, message)
}

/// The `Write-*` trailers of one commit message, or `None` when it carries none.
fn attribution_of(commit: ObjectId, message: &[u8]) -> Result<Option<Attribution>, KnowledgeError> {
    let text = std::str::from_utf8(message).map_err(|_| {
        KnowledgeError::ProviderFailed(format!("commit {commit} has a non-UTF-8 message"))
    })?;
    let keys = [
        TRAILER_PRINCIPAL,
        TRAILER_SESSION,
        TRAILER_REQUEST,
        TRAILER_DIGEST,
        TRAILER_TOOL,
        TRAILER_COMPILER,
    ];
    let mut values: [Option<&str>; 6] = [None; 6];
    let mut dependencies: Option<&str> = None;
    for line in text.lines() {
        if let Some((index, key)) = keys
            .iter()
            .enumerate()
            .find(|(_, key)| line.starts_with(*key))
        {
            if values[index].replace(&line[key.len()..]).is_some() {
                return Err(repeated_attribution(commit));
            }
        } else if let Some(value) = line.strip_prefix(TRAILER_DEPENDENCIES) {
            if dependencies.replace(value).is_some() {
                return Err(repeated_attribution(commit));
            }
        }
    }
    if values.iter().all(|value| value.is_none()) && dependencies.is_none() {
        return Ok(None);
    }
    let mut attribution = Attribution::none();
    for (field, value) in [
        &mut attribution.principal,
        &mut attribution.session,
        &mut attribution.request_id,
        &mut attribution.digest,
        &mut attribution.tool,
        &mut attribution.compiler,
    ]
    .into_iter()
    .zip(values)
    {
        *field = value.ok_or_else(|| partial_attribution(commit))?.to_owned();
    }
    attribution.dependencies = dependencies
        .map(|value| parse_dependencies(commit, value))
        .transpose()?
        .unwrap_or_default();
    // The same grammar the writer enforces, so a hand-written commit cannot answer with a
    // value the store would refuse to compose.
    let lines = attribution
        .trailer_lines()
        .map_err(|error| KnowledgeError::ProviderFailed(format!("commit {commit}: {error}")))?;
    // An empty set of `Write-*` trailers (every value empty) assembles to `none()` and would
    // otherwise read as a complete attribution: a forged empty set would answer as proof-bearing.
    // A commit with no attribution answers `None`, which is what the writer's own contract says.
    if lines.is_empty() {
        return Ok(None);
    }
    Ok(Some(attribution))
}

/// The dependency list a `Write-Dependencies` value spells, in its stored order.
///
/// The parse is strict: the triples it decodes must re-encode to exactly the stored line, so a
/// hand-written value with a literal separator, a lowercase or malformed escape, whitespace, an
/// empty member or a padded version is refused rather than read as a differently-spelled
/// value. That is what keeps the trailer a byte-exact round trip.
fn parse_dependencies(commit: ObjectId, value: &str) -> Result<Vec<Dependency>, KnowledgeError> {
    if value.is_empty() || value.len() > MAX_DEPENDENCIES_TEXT {
        return Err(malformed_dependencies(commit));
    }
    let mut dependencies = Vec::new();
    for triple in value.split(',') {
        let (address, version) = triple
            .split_once('@')
            .ok_or_else(|| malformed_dependencies(commit))?;
        let (collection, entry_id) = address
            .split_once('/')
            .ok_or_else(|| malformed_dependencies(commit))?;
        let version: u64 = version
            .parse()
            .map_err(|_| malformed_dependencies(commit))?;
        let collection = String::from_utf8(crate::store::refs::dec(collection))
            .map_err(|_| malformed_dependencies(commit))?;
        let entry_id = String::from_utf8(crate::store::refs::dec(entry_id))
            .map_err(|_| malformed_dependencies(commit))?;
        dependencies.push(Dependency {
            collection,
            entry_id,
            version,
        });
    }
    // The canonical comparison is the strictness: it covers the escape spelling, the
    // separators, whitespace, empty members, the version's spelling and the count limit that
    // `encode_dependencies` enforces.
    let canonical =
        encode_dependencies(&dependencies).map_err(|_| malformed_dependencies(commit))?;
    if canonical != value {
        return Err(malformed_dependencies(commit));
    }
    Ok(dependencies)
}

fn malformed_dependencies(commit: ObjectId) -> KnowledgeError {
    KnowledgeError::ProviderFailed(format!(
        "commit {commit} has a malformed dependency trailer"
    ))
}

fn partial_attribution(commit: ObjectId) -> KnowledgeError {
    KnowledgeError::ProviderFailed(format!("commit {commit} carries a partial attribution"))
}

fn repeated_attribution(commit: ObjectId) -> KnowledgeError {
    KnowledgeError::ProviderFailed(format!(
        "commit {commit} carries a repeated attribution trailer"
    ))
}

/// A retained record's bytes, with the presence rule every durable reader shares.
///
/// A ref that exists but whose object cannot be read is corruption: answering `NotFound` there
/// would tell a caller the record was never written, and a reader would take the "absent" branch
/// over a store that has lost data. Only a missing **ref** is absence; once the ref is found, an
/// object-level miss is `ProviderFailed` (QC2-06).
pub fn read_record_bytes(
    repo: &gix::Repository,
    name: &str,
    commit: ObjectId,
) -> Result<Vec<u8>, KnowledgeError> {
    read_document(repo, commit).map_err(|error| match error {
        KnowledgeError::NotFound(_) => KnowledgeError::ProviderFailed(format!(
            "ref {name} names commit {commit}, which is missing from the store"
        )),
        other => other,
    })
}

/// The path a document commit's tree spells, `/`-joined leaf-last, or `None` for a tombstone's
/// empty tree.
///
/// A tree this store writes is a single-segment chain, so the spelling is the only thing to report;
/// any other shape is a provider failure rather than an address.
pub fn tree_path(
    repo: &gix::Repository,
    commit: ObjectId,
) -> Result<Option<String>, KnowledgeError> {
    let mut tree = commit_object(repo, commit)?
        .tree()
        .map_err(provider_failed)?;
    let mut segments = Vec::new();
    loop {
        let only = {
            let mut entries = tree.iter();
            let first = entries.next().transpose().map_err(provider_failed)?;
            if entries.next().is_some() {
                return Err(KnowledgeError::ProviderFailed(format!(
                    "document commit {commit} holds more than one path"
                )));
            }
            first.map(|entry| {
                (
                    entry.kind(),
                    entry.oid().to_owned(),
                    entry.filename().to_owned(),
                )
            })
        };
        let Some((kind, oid, name)) = only else {
            return if segments.is_empty() {
                Ok(None)
            } else {
                Err(KnowledgeError::ProviderFailed(format!(
                    "document commit {commit} has a directory without a leaf"
                )))
            };
        };
        let name = name.to_string();
        match kind {
            EntryKind::Tree => {
                segments.push(name);
                tree = repo.find_tree(oid).map_err(provider_failed)?;
            }
            EntryKind::Blob => {
                // The walk descends from the root, so the names arrive root-first already; joining
                // in that order spells the request's path.
                segments.push(name);
                return Ok(Some(segments.join("/")));
            }
            _ => {
                return Err(KnowledgeError::ProviderFailed(format!(
                    "document commit {commit} holds a non-file entry"
                )))
            }
        }
    }
}

/// A commit's full parent list.
///
/// A document commit carries exactly its recorded parent, so the caller compares the whole list:
/// a merge commit is not a document version and must not be mistaken for one whose first parent
/// matches.
pub fn parents(repo: &gix::Repository, commit: ObjectId) -> Result<Vec<ObjectId>, KnowledgeError> {
    let object = commit_object(repo, commit)?;
    Ok(object.parent_ids().map(|id| id.detach()).collect())
}

/// One version's trailers and its first parent, decoded from a single commit read.
///
/// A chain walk needs both facts for every step; asking for them separately loads each commit
/// twice, which is the cost the bounded readers exist to avoid.
///
/// **A missing commit object is a fault here, never an absent version.** The walk arrived at this
/// id from a ref or a parent link, so the chain names it: the version exists and its object does
/// not. Reporting `NotFound` would let every caller that maps that variant onto "the document does
/// not have this version" answer a broken store as a citation the history never carried.
pub fn version_and_parent(
    repo: &gix::Repository,
    commit: ObjectId,
) -> Result<(Trailers, Option<ObjectId>), KnowledgeError> {
    reads::trailers();
    let object = commit_object(repo, commit).map_err(|error| match error {
        KnowledgeError::NotFound(_) => KnowledgeError::ProviderFailed(format!(
            "the chain names commit {commit}, whose object is missing"
        )),
        error => error,
    })?;
    let parent = object.parent_ids().next().map(|id| id.detach());
    let message = object.message_raw().map_err(provider_failed)?;
    Ok((trailers_of(commit, message)?, parent))
}

/// The first parent of a document commit, if it has one.
pub fn first_parent(
    repo: &gix::Repository,
    commit: ObjectId,
) -> Result<Option<ObjectId>, KnowledgeError> {
    reads::parent();
    let object = commit_object(repo, commit)?;
    let parent = object.parent_ids().next().map(|id| id.detach());
    Ok(parent)
}

/// Find a commit, reporting `NotFound` only for an object the object store says
/// is not there.
///
/// The lookup uses `try_find_object`, whose `Ok(None)` is the only absence this
/// store trusts. `find_commit` would instead hand over a `gix::Error`, and a
/// not-found *classification* is not the same fact: `gix-odb` marks a missing
/// delta base of an indexed object as not-found even though the object the caller
/// named exists and merely cannot be decoded. A corrupt pack must stay a
/// `ProviderFailed`, so no caller reads a broken store as an absent version.
///
/// A stored object of another kind is corruption too, and keeps `ProviderFailed`.
/// The repository must not link an alternate object store.
///
/// An `objects/info/alternates` file — relative entries and absolute entries alike — lets a local
/// ref name a commit that is only present in a foreign store, so a read that must refuse would
/// return foreign content. The check sits on the commit load that every object read goes through,
/// so no entry can forget it, and it judges the entry without following a link: anything present
/// at the path — regular file, symlink, dangling link, directory — refuses; only a genuinely
/// absent entry passes. A file planted while a view is open is caught by that view's next load.
pub(crate) fn refuse_alternates(repo: &gix::Repository) -> Result<(), KnowledgeError> {
    // The object directory gix resolved for this repository — not a literal
    // `objects` path guessed from the leaf, so a redirected location is caught too.
    let objects = repo.objects.store_ref().path();
    let alternates = objects.join("info").join("alternates");
    match std::fs::symlink_metadata(&alternates) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(KnowledgeError::ProviderFailed(
            "this repository links an alternate object store, which this store never reads"
                .to_owned(),
        )),
        Err(error) => Err(KnowledgeError::ProviderFailed(format!(
            "this repository has an alternates file that cannot be examined: {error}"
        ))),
    }
}

fn commit_object(
    repo: &gix::Repository,
    commit: ObjectId,
) -> Result<gix::Commit<'_>, KnowledgeError> {
    refuse_alternates(repo)?;
    lookup_object(commit, repo.try_find_object(commit))?
        .try_into_commit()
        .map_err(|error| KnowledgeError::ProviderFailed(error.to_string()))
}

/// Map one object lookup onto presence, absence or a storage fault.
///
/// `Ok(None)` is the only absence: any `Err` is a fault the medium reported, even
/// when its classification says not-found.
fn lookup_object<'repo>(
    commit: ObjectId,
    result: gix::Result<Option<gix::Object<'repo>>>,
) -> Result<gix::Object<'repo>, KnowledgeError> {
    match result {
        Ok(Some(object)) => Ok(object),
        Ok(None) => Err(KnowledgeError::NotFound(format!("commit {commit}"))),
        Err(error) => Err(KnowledgeError::ProviderFailed(format!(
            "reading object {commit}: {error}"
        ))),
    }
}

/// The two encoded components naming `document`.
pub fn address_of(
    document: &mindcore_spi::knowledge::DocumentRef,
) -> Result<(String, String), KnowledgeError> {
    Ok((
        crate::store::refs::enc("collection", document.collection.as_bytes())?,
        crate::store::refs::enc("entry id", document.entry_id.as_bytes())?,
    ))
}

fn provider_failed(error: gix::Error) -> KnowledgeError {
    KnowledgeError::ProviderFailed(error.to_string())
}

/// The attribution a commit message carries and the commit's committer time, from one object read.
///
/// The receipt decider's fallback walk needs both per commit: the time bounds how far back the walk
/// may go, the attribution is the proof it is looking for.
pub fn attribution_and_time(
    repo: &gix::Repository,
    commit: ObjectId,
) -> Result<(Option<Attribution>, i64), KnowledgeError> {
    reads::trailers();
    let object = commit_object(repo, commit)?;
    let seconds = object
        .committer()
        .map_err(|error| KnowledgeError::ProviderFailed(error.to_string()))?
        .time()
        .map_err(|error| KnowledgeError::ProviderFailed(error.to_string()))?
        .seconds;
    let message = object.message_raw().map_err(provider_failed)?;
    let attribution = attribution_of(commit, message)?;
    Ok((attribution, seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn objects_address() -> (String, String) {
        address_of(&document()).expect("address")
    }

    fn document() -> mindcore_spi::knowledge::DocumentRef {
        mindcore_spi::knowledge::DocumentRef {
            collection: "mind".to_owned(),
            entry_id: "doc".to_owned(),
        }
    }

    fn repository() -> (tempfile::TempDir, gix::Repository) {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = gix::init_bare(dir.path()).expect("bare repository");
        (dir, repo)
    }

    /// The raw commit message as gix reads it, so a trailer assertion does not
    /// depend on this module's own parser.
    fn raw_message(repo: &gix::Repository, commit: ObjectId) -> String {
        let object = repo.find_commit(commit).expect("commit");
        let message = object.message_raw().expect("message");
        String::from_utf8(message.to_vec()).expect("utf-8 message")
    }

    fn parent_list(repo: &gix::Repository, commit: ObjectId) -> Vec<ObjectId> {
        repo.find_commit(commit)
            .expect("commit")
            .parent_ids()
            .map(|id| id.detach())
            .collect()
    }

    #[test]
    fn a_root_commit_has_version_one_and_no_parent() {
        let (_dir, repo) = repository();
        let commit =
            write_document(&repo, &document(), "docs/a", b"body", None, 1).expect("commit");

        assert!(parent_list(&repo, commit).is_empty());
        assert_eq!(
            raw_message(&repo, commit),
            "mindcore document v1\n\nDocument-Version: 1\nDocument-State: live\n\
             Document-Address: mind/doc\n"
        );
        assert_eq!(
            read_trailers(&repo, commit).expect("trailers"),
            Trailers {
                version: 1,
                deleted: false,
                address: Some(objects_address())
            }
        );
        assert_eq!(read_document(&repo, commit).expect("bytes"), b"body");
    }

    #[test]
    fn a_tombstone_has_the_empty_tree_and_exactly_one_parent() {
        let (_dir, repo) = repository();
        let root = write_document(&repo, &document(), "docs/a", b"body", None, 1).expect("root");
        let tombstone =
            write_document(&repo, &document(), "docs/a", b"", Some(root), 2).expect("tombstone");

        // Read the stored objects through gix directly: a zero-byte blob, a
        // second parent, or renamed trailers all have to fail here, not merely
        // fail to round-trip through this module's own reader.
        assert_eq!(parent_list(&repo, tombstone), vec![root]);
        assert_eq!(
            raw_message(&repo, tombstone),
            "mindcore document v2\n\nDocument-Version: 2\nDocument-State: deleted\n\
             Document-Address: mind/doc\n"
        );
        let tree = repo
            .find_commit(tombstone)
            .expect("commit")
            .tree()
            .expect("tree");
        assert_eq!(tree.id, repo.empty_tree().id);
        assert_eq!(tree.iter().count(), 0, "a tombstone stores no blob");

        assert_eq!(
            read_trailers(&repo, tombstone).expect("trailers"),
            Trailers {
                version: 2,
                deleted: true,
                address: Some(objects_address())
            }
        );
        assert_eq!(read_document(&repo, tombstone).expect("bytes"), b"");
        assert_eq!(
            raw_message(&repo, root),
            "mindcore document v1\n\nDocument-Version: 1\nDocument-State: live\n\
             Document-Address: mind/doc\n"
        );
    }

    #[test]
    fn a_non_commit_object_is_a_provider_failure_not_an_absent_commit() {
        let (_dir, repo) = repository();
        let blob = repo.write_blob(b"not a commit").expect("blob").detach();

        for result in [
            read_document(&repo, blob).map(|_| ()),
            read_trailers(&repo, blob).map(|_| ()),
            first_parent(&repo, blob).map(|_| ()),
        ] {
            assert!(
                matches!(result, Err(KnowledgeError::ProviderFailed(_))),
                "a stored non-commit is corrupt, not missing: {result:?}"
            );
        }
    }

    #[test]
    fn only_a_missing_object_is_absence_a_lookup_fault_is_not() {
        let commit =
            ObjectId::from_hex(b"0000000000000000000000000000000000000001").expect("object id");

        // The shape a corrupt pack produces: gix-odb classifies a missing delta
        // base as not-found even though the named object is indexed and merely
        // cannot be decoded. Promoting the classification would report a broken
        // store as an absent version.
        let fault = gix::Error::from_error(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing delta base",
        ));
        assert!(fault.is_not_found(), "the fixture must carry the trap");
        assert!(matches!(
            lookup_object(commit, Err(fault)),
            Err(KnowledgeError::ProviderFailed(_))
        ));

        // A corrupt object is a fault on any classification.
        let corrupt = gix::Error::from_error(std::io::Error::other("bad zlib stream"));
        assert!(matches!(
            lookup_object(commit, Err(corrupt)),
            Err(KnowledgeError::ProviderFailed(_))
        ));

        // Genuine absence is the object store answering `None`.
        assert_eq!(
            lookup_object(commit, Ok(None)).map(|_| ()),
            Err(KnowledgeError::NotFound(format!("commit {commit}")))
        );
    }

    #[test]
    fn a_corrupt_loose_object_is_a_provider_failure() {
        let (dir, repo) = repository();
        let commit =
            write_document(&repo, &document(), "docs/a", b"body", None, 1).expect("commit");
        let hex = commit.to_string();
        let loose = dir.path().join("objects").join(&hex[..2]).join(&hex[2..]);
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644))
                .expect("writable object");
            std::fs::write(&loose, b"not a zlib stream").expect("corrupt object");
        }

        // The id is indexed and the object cannot be decoded: an error, never
        // `None`, so it must not be reported as an absent commit.
        assert!(matches!(
            read_trailers(&repo, commit),
            Err(KnowledgeError::ProviderFailed(_))
        ));
    }

    #[test]
    fn an_absent_commit_is_not_found() {
        let (_dir, repo) = repository();
        let missing =
            ObjectId::from_hex(b"0000000000000000000000000000000000000001").expect("object id");
        assert_eq!(
            read_trailers(&repo, missing).map(|_| ()),
            Err(KnowledgeError::NotFound(format!("commit {missing}")))
        );
    }

    #[test]
    fn a_nested_path_stores_the_blob_at_the_leaf() {
        let (_dir, repo) = repository();
        let commit =
            write_document(&repo, &document(), "mind/docs/a", b"nested", None, 1).expect("commit");
        assert_eq!(read_document(&repo, commit).expect("bytes"), b"nested");
        assert_eq!(
            write_document(&repo, &document(), "docs//a", b"x", None, 1),
            Err(KnowledgeError::InvalidDocument(
                "path has an empty segment: docs//a".to_owned()
            ))
        );
    }

    #[test]
    fn sentinels_are_stable_and_distinct() {
        let (_dir, repo) = repository();
        let first = Sentinels::write(&repo).expect("sentinels");
        let reopened = gix::open(repo.path()).expect("reopen");
        let second = Sentinels::write(&reopened).expect("sentinels");
        assert_eq!(first.live, second.live);
        assert_eq!(first.revoked, second.revoked);
        assert_ne!(first.live, first.revoked);
        assert_eq!(first.classify(&first.live), Some(true));
        assert_eq!(first.classify(&first.revoked), Some(false));
        // A record commit has no parents and the empty tree.
        let commit = reopened.find_commit(first.live).expect("commit");
        assert_eq!(commit.parent_ids().count(), 0);
        assert_eq!(
            commit.tree_id().expect("tree").detach(),
            reopened.empty_tree().id
        );
    }

    #[test]
    fn equal_bytes_share_one_blob_and_clocks_stay_out_of_record_commits() {
        let (_dir, repo) = repository();
        let a = write_document(&repo, &document(), "a", b"same", None, 1).expect("a");
        let b = write_document(&repo, &document(), "b", b"same", None, 1).expect("b");
        let a_blob = repo
            .find_commit(a)
            .expect("commit")
            .tree()
            .expect("tree")
            .iter()
            .next()
            .transpose()
            .expect("entry")
            .expect("one entry")
            .oid()
            .to_owned();
        let b_blob = repo
            .find_commit(b)
            .expect("commit")
            .tree()
            .expect("tree")
            .iter()
            .next()
            .transpose()
            .expect("entry")
            .expect("one entry")
            .oid()
            .to_owned();
        assert_eq!(a_blob, b_blob);
        assert_ne!(a, b, "a document commit carries the clock and the path");
    }

    fn attributed() -> Attribution {
        Attribution {
            principal: "p_wren".to_owned(),
            session: "1733020800000000000-4".to_owned(),
            request_id: "6b0f0d1e-4a3c-4f6e-9a52-0d7f2c1b8e44".to_owned(),
            digest: "3f9a1c07d8b2e45f60a1c3d95e7b284f0a6c1d3e9b42f7a8c05d61e2b9f04a37".to_owned(),
            tool: "knowledge-port".to_owned(),
            compiler: "canonical-knowledge/2".to_owned(),
            dependencies: vec![
                Dependency {
                    collection: "mind_wren".to_owned(),
                    entry_id: "spec.escalation".to_owned(),
                    version: 7,
                },
                // Both separators and an escape live in the encoded components, so the
                // comma-separated spelling is proven unambiguous rather than assumed.
                Dependency {
                    collection: "mind/wren".to_owned(),
                    entry_id: "a,b@c".to_owned(),
                    version: 12,
                },
            ],
        }
    }

    #[test]
    fn an_attributed_commit_round_trips_byte_exactly() {
        let (_dir, repo) = repository();
        let attribution = attributed();
        let commit =
            write_document_attributed(&repo, &document(), "docs/a", b"body", None, 1, &attribution)
                .expect("commit");

        assert_eq!(
            raw_message(&repo, commit),
            "mindcore document v1\n\nDocument-Version: 1\nDocument-State: live\n\
             Document-Address: mind/doc\nWrite-Principal: p_wren\n\
             Write-Session: 1733020800000000000-4\n\
             Write-Request: 6b0f0d1e-4a3c-4f6e-9a52-0d7f2c1b8e44\n\
             Write-Digest: 3f9a1c07d8b2e45f60a1c3d95e7b284f0a6c1d3e9b42f7a8c05d61e2b9f04a37\n\
             Write-Tool: knowledge-port\nWrite-Compiler: canonical-knowledge/2\n\
             Write-Dependencies: mind_wren/spec%2Eescalation@7,mind%2Fwren/a%2Cb%40c@12\n"
        );
        // The document reader is unchanged by the added lines.
        assert_eq!(
            read_trailers(&repo, commit).expect("document commit"),
            Trailers {
                version: 1,
                deleted: false,
                address: Some(objects_address())
            }
        );
        assert_eq!(
            read_attribution(&repo, commit).expect("attribution"),
            Some(attribution)
        );
    }

    #[test]
    fn an_attribution_without_dependencies_composes_no_dependency_line() {
        let (_dir, repo) = repository();
        let attribution = Attribution {
            dependencies: Vec::new(),
            ..attributed()
        };
        let commit =
            write_document_attributed(&repo, &document(), "docs/a", b"body", None, 1, &attribution)
                .expect("commit");

        assert!(!raw_message(&repo, commit).contains(TRAILER_DEPENDENCIES));
        assert_eq!(
            read_attribution(&repo, commit).expect("attribution"),
            Some(attribution)
        );
    }

    #[test]
    fn an_all_empty_trailer_set_is_no_attribution() {
        let (_dir, repo) = repository();
        // Six `Write-*` trailers whose values are empty assemble to `Attribution::none()`. The
        // reader must not answer that as a complete attribution: a hand-written commit would then
        // read as proof-bearing.
        let commit = write_record_document(
            &repo,
            "mindcore document v1\n\nDocument-Version: 1\nDocument-State: live\n\
             Document-Address: mind/doc\nWrite-Principal: \nWrite-Session: \n\
             Write-Request: \nWrite-Digest: \nWrite-Tool: \nWrite-Compiler: \n",
        )
        .expect("fixture commit");

        assert_eq!(
            read_attribution(&repo, commit).expect("attribution"),
            None,
            "an empty trailer set is no attribution, not a complete one"
        );
    }

    #[test]
    fn a_partial_attribution_is_refused_on_both_sides() {
        let (_dir, repo) = repository();
        // A commit that is a document version and carries three of the six scalars.
        let commit = write_record_document(
            &repo,
            "mindcore document v1\n\nDocument-Version: 1\nDocument-State: live\n\
             Document-Address: mind/doc\nWrite-Principal: p_wren\n\
             Write-Session: s\nWrite-Tool: knowledge-port\n",
        )
        .expect("fixture commit");

        assert_eq!(
            read_trailers(&repo, commit)
                .expect("document commit")
                .version,
            1
        );
        assert!(matches!(
            read_attribution(&repo, commit),
            Err(KnowledgeError::ProviderFailed(_))
        ));

        // The writer refuses the same shape before it composes a message.
        let partial = Attribution {
            principal: "p_wren".to_owned(),
            ..Attribution::none()
        };
        assert!(matches!(
            write_document_attributed(&repo, &document(), "docs/a", b"body", None, 1, &partial),
            Err(KnowledgeError::InvalidDocument(_))
        ));
    }

    #[test]
    fn an_out_of_grammar_attribution_is_refused() {
        let (_dir, repo) = repository();
        let cases = [
            Attribution {
                digest: "abc".to_owned(),
                ..attributed()
            },
            Attribution {
                session: "s\n".to_owned(),
                ..attributed()
            },
            Attribution {
                principal: " padded".to_owned(),
                ..attributed()
            },
            Attribution {
                dependencies: vec![Dependency {
                    collection: "c".to_owned(),
                    entry_id: "e".to_owned(),
                    version: 0,
                }],
                ..attributed()
            },
        ];
        for attribution in cases {
            assert!(
                matches!(
                    write_document_attributed(
                        &repo,
                        &document(),
                        "docs/a",
                        b"body",
                        None,
                        1,
                        &attribution
                    ),
                    Err(KnowledgeError::InvalidDocument(_))
                ),
                "refused: {attribution:?}"
            );
        }
    }

    #[test]
    fn a_document_commit_without_attribution_reads_as_no_attribution() {
        let (_dir, repo) = repository();
        let commit =
            write_document(&repo, &document(), "docs/a", b"body", None, 1).expect("commit");

        assert!(read_trailers(&repo, commit).is_ok());
        assert_eq!(read_attribution(&repo, commit).expect("attribution"), None);
    }

    #[test]
    fn attribution_does_not_make_a_record_read_as_a_document() {
        let (_dir, repo) = repository();
        let commit = write_record_document(
            &repo,
            &format!(
                "record\n\nWrite-Principal: p\nWrite-Session: s\nWrite-Request: r\n\
                 Write-Digest: {}\nWrite-Tool: t\nWrite-Compiler: c\n",
                "0".repeat(64)
            ),
        )
        .expect("fixture commit");

        assert!(matches!(
            read_trailers(&repo, commit),
            Err(KnowledgeError::ProviderFailed(_))
        ));
        assert!(read_attribution(&repo, commit)
            .expect("attribution")
            .is_some());
    }

    /// A complete, canonical attribution message whose dependency line is the caller's.
    fn attributed_message(dependencies: &str) -> String {
        format!(
            "mindcore document v1\n\nDocument-Version: 1\nDocument-State: live\n\
             Document-Address: mind/doc\nWrite-Principal: p_wren\n\
             Write-Session: 1733020800000000000-4\n\
             Write-Request: 6b0f0d1e-4a3c-4f6e-9a52-0d7f2c1b8e44\n\
             Write-Digest: 3f9a1c07d8b2e45f60a1c3d95e7b284f0a6c1d3e9b42f7a8c05d61e2b9f04a37\n\
             Write-Tool: knowledge-port\nWrite-Compiler: canonical-knowledge/2\n\
             Write-Dependencies: {dependencies}\n"
        )
    }

    #[test]
    fn a_non_canonical_dependency_trailer_is_refused() {
        let (_dir, repo) = repository();
        for non_canonical in [
            // A literal separator the composer escapes.
            "mind_wren/spec/escalation@7",
            // A lowercase escape, and an escape that does not decode at all.
            "mind_wren/spec%2eescalation@7",
            "mind_wren/spec%zzescalation@7",
            // A padded version and trailing whitespace.
            "mind_wren/spec%2Eescalation@07",
            "mind_wren/spec%2Eescalation@7 ",
            // An empty member.
            "/spec%2Eescalation@7",
        ] {
            let commit =
                write_record_document(&repo, &attributed_message(non_canonical)).expect("commit");
            assert!(
                matches!(
                    read_attribution(&repo, commit),
                    Err(KnowledgeError::ProviderFailed(_))
                ),
                "accepted {non_canonical:?}"
            );
        }

        // The canonical spelling of the same triple is accepted, so the check is strictness
        // rather than a blanket refusal.
        let commit =
            write_record_document(&repo, &attributed_message("mind_wren/spec%2Eescalation@7"))
                .expect("commit");
        assert!(read_attribution(&repo, commit)
            .expect("canonical")
            .is_some());
    }

    #[test]
    fn a_repeated_attribution_key_is_refused() {
        let (_dir, repo) = repository();
        let repeated_request = format!(
            "mindcore document v1\n\nDocument-Version: 1\nDocument-State: live\n\
             Document-Address: mind/doc\nWrite-Principal: p_wren\nWrite-Session: s\n\
             Write-Request: first\nWrite-Request: second\nWrite-Digest: {}\n\
             Write-Tool: t\nWrite-Compiler: c\n",
            "0".repeat(64)
        );
        let mut repeated_dependencies = attributed_message("mind_wren/spec%2Eescalation@7");
        repeated_dependencies.push_str("Write-Dependencies: mind_wren/spec%2Eescalation@7\n");

        for message in [repeated_request, repeated_dependencies] {
            let commit = write_record_document(&repo, &message).expect("commit");
            assert!(
                matches!(
                    read_attribution(&repo, commit),
                    Err(KnowledgeError::ProviderFailed(_))
                ),
                "accepted a repeated key: {message}"
            );
        }
    }
}
