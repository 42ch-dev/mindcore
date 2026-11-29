//! Object reads and writes: document blobs, trees, commits, their trailers, and
//! the two attempt sentinels.
//!
//! A document commit holds one document: a tree built from the request path (one
//! blob at the leaf, directories above it), exactly one parent when the document
//! already has a version, and the two trailers `Document-Version` and
//! `Document-State`. A tombstone has the empty tree and is the same shape
//! otherwise, which is why `head` answers version and deleted from one commit
//! read whatever the chain length.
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

/// What a document commit's trailers say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trailers {
    pub version: u64,
    pub deleted: bool,
    /// The two encoded components naming the document, or `None` for a commit this
    /// store did not write as a document version.
    pub address: Option<(String, String)>,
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

/// Write one document commit and return its object id.
///
/// `parent` is the previous version of the same document and `version` is its
/// version plus one, or one for a root. Empty `bytes` is the tombstone: no blob,
/// the empty tree, and `Document-State: deleted`.
pub fn write_document(
    repo: &gix::Repository,
    document: &mindcore_spi::knowledge::DocumentRef,
    path: &str,
    bytes: &[u8],
    parent: Option<ObjectId>,
    version: u64,
) -> Result<ObjectId, KnowledgeError> {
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
    let message = format!(
        "mindcore document v{version}\n\n{TRAILER_VERSION}{version}\n{TRAILER_STATE}{}\n\
         {TRAILER_ADDRESS}{}/{}\n",
        if deleted { "deleted" } else { "live" },
        address.0,
        address.1
    );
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
/// The counters sit on the only three functions that reach an object: `read_document` (blob
/// bytes and the trees above them), `read_trailers` (one commit), and `first_parent` (one
/// commit's parent link). Reset, run an operation, read the tally.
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
    let mut tree = commit_object(repo, commit)?
        .tree()
        .map_err(provider_failed)?;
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
pub fn version_and_parent(
    repo: &gix::Repository,
    commit: ObjectId,
) -> Result<(Trailers, Option<ObjectId>), KnowledgeError> {
    reads::trailers();
    let object = commit_object(repo, commit)?;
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
fn commit_object(
    repo: &gix::Repository,
    commit: ObjectId,
) -> Result<gix::Commit<'_>, KnowledgeError> {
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
}
