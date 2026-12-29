//! The open lock: one advisory lock per store root, held across the initialization window.
//!
//! The artifact is created once and kept — its existence is bookkeeping, the advisory lock on the
//! opened file is the lock — so a later opener always meets the same inode. It lives inside the
//! canonical store root, is refused when anything but a regular file occupies the name, and is
//! created owner-only on unix. Closing the handle releases the lock; nothing deletes, truncates or
//! follows the file.
//!
//! It is advisory: a bare SQLite writer that never takes it is outside the promise. What it
//! serializes is every cooperating opener — direct, tenant and concurrent — for the whole
//! classification-and-migration window, which is what lets one catalog snapshot be authoritative
//! and keeps a refusal from being followed by another opener's write.
//!
//! Beside that advisory lock, the process itself serves each canonical database file at most
//! once: an open claims its key here before the root lock, and a second independent open is
//! refused instead of being serialized and served. The claim is handed to the connection worker,
//! so the key is released only when the last handle's worker exits.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::connection::{AccessMode, StoreError};

/// The artifact's name inside a store root.
const LOCK_NAME: &str = ".mindcore-open.lock";

/// Suffix for the per-database companion writer lock artifact inside the canonical store root:
/// `<store-dir>/.<db-file-name>.writer.lock`.
///
/// Separate from both the database file (macOS shares `flock` with SQLite's lock space and
/// deadlocks) and `.mindcore-open.lock` (held only across the initialization/migration window).
/// Keying the name by the resolved database leaf allows independent databases to coexist in the
/// same directory (e.g., `seam.db` beside `other.db`, or multiple temp databases in `TMPDIR`).
const WRITER_LOCK_SUFFIX: &str = ".writer.lock";

/// Returns the companion writer lock path derived from an already-canonical database path.
pub(crate) fn writer_lock_path(canonical: &Path) -> PathBuf {
    let root = parent_root(canonical);
    let mut name = OsString::from(".");
    match canonical.file_name() {
        Some(leaf) if !leaf.is_empty() => name.push(leaf),
        _ => name.push("mindcore"),
    }
    name.push(WRITER_LOCK_SUFFIX);
    root.join(name)
}

/// Unique identifier for one live [`OwnerToken`] registration in [`OWNERS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnerId(u64);

struct OwnerEntry {
    id: OwnerId,
    mode: AccessMode,
    keys: Vec<PathBuf>,
}

struct OwnerRegistry {
    next_id: u64,
    entries: Vec<OwnerEntry>,
}

/// Unified in-process ownership authority covering both direct (`MindStore`) and tenant
/// (`TenantDb`) database opens, distinguishing exclusive `ReadWrite` writers from shared
/// `ReadOnly` readers.
static OWNERS: Mutex<OwnerRegistry> = Mutex::new(OwnerRegistry {
    next_id: 1,
    entries: Vec::new(),
});

/// Resolves the database path once: the canonical store root plus the leaf file name.
///
/// Callers must pass this single resolved path to both the lock files and SQLite so a symlink
/// re-pointed between two resolutions cannot split the lock from the database.
pub(crate) fn canonical_database_path(database: &Path) -> Result<PathBuf, StoreError> {
    canonical_path(database).map_err(io_failure)
}

/// Checks that an existing database leaf is a regular file and neither a symbolic link nor a hard
/// link (`nlink() > 1`).
///
/// An absent leaf is allowed here so callers decide whether to create it (`ReadWrite`) or report
/// [`StoreError::NotInitialized`] (`ReadOnly`). Hard links defeat name-derived locks and let
/// SQLite open one inode under two WAL names.
pub(crate) fn check_database_leaf(canonical: &Path) -> Result<(), StoreError> {
    match std::fs::symlink_metadata(canonical) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io_failure(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is a symbolic link", canonical.display()),
        ))),
        Ok(metadata) if !metadata.is_file() => Err(io_failure(not_a_regular_file(canonical))),
        Ok(metadata) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.nlink() > 1 {
                    return Err(StoreError::HardLinkRefused(canonical.to_path_buf()));
                }
            }
            let _ = metadata;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_failure(error)),
    }
}

/// Holds the unified in-process owner claim and, for `ReadWrite` opens, the cross-process
/// companion writer lock for the lifetime of a connection worker.
pub(crate) struct OwnerGuard {
    // Declaration order is load-bearing: Rust drops fields top-to-bottom, so `_writer_lock`
    // explicitly calls `unlock()` to release the OS advisory lock BEFORE `_owner` removes the
    // in-process claim from `OWNERS`. Reversing this would allow another thread in this process
    // to claim `_owner` and hit a spurious self-inflicted `WriterLocked`.
    _writer_lock: Option<WriterLock>,
    _owner: OwnerToken,
}

impl OwnerGuard {
    pub(crate) fn new(owner: OwnerToken, writer_lock: Option<WriterLock>) -> Self {
        Self {
            _writer_lock: writer_lock,
            _owner: owner,
        }
    }
}

/// Non-blocking exclusive advisory lock on `<store-dir>/.<db-file-name>.writer.lock`.
///
/// Created owner-only on Unix, refused if anything other than a regular file occupies the name,
/// and never unlinked, truncated, or followed. Held until the owning worker tears down.
pub(crate) struct WriterLock {
    /// Held for its advisory lock; unlocked on drop and left in place.
    artifact: File,
}

impl WriterLock {
    /// Attempts a non-blocking exclusive advisory lock for `canonical` (already resolved once).
    pub(crate) fn try_acquire(canonical: &Path) -> Result<Self, StoreError> {
        let artifact = open_artifact(&writer_lock_path(canonical)).map_err(io_failure)?;
        match artifact.try_lock() {
            Ok(()) => Ok(Self { artifact }),
            Err(std::fs::TryLockError::WouldBlock) => {
                Err(StoreError::WriterLocked(canonical.to_path_buf()))
            }
            Err(std::fs::TryLockError::Error(error)) => Err(io_failure(error)),
        }
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        // Explicitly release the advisory lock before closing the fd: on Unix, a concurrent
        // `fork()`/`exec()` in another thread briefly duplicates the open file description even
        // with `O_CLOEXEC`, which would otherwise keep the `flock` held past `close()` and make
        // an immediate reopen spuriously fail with `WriterLocked`. On `SIGKILL`, `Drop` does not
        // run and the kernel releases the lock as the process exits.
        let _ = self.artifact.unlock();
    }
}

/// This process's claim on one database file, carried by its connection worker.
///
/// A claim holds the file's physical identity when the file exists — `inode:<dev>:<ino>` on unix,
/// `win:file:` + volume serial + NTFS 64-bit file index on Windows — and always its canonical
/// parent-plus-name key, so the same path is refused even while the identifier is being created.
/// `ReadWrite` claims are exclusive among `ReadWrite` owners (across both direct `MindStore` and
/// `TenantDb` opens); `ReadOnly` claims are recorded without taking the writer lock or conflicting
/// with a writer or other readers. Every handle clone shares the worker, so the claim lasts
/// exactly as long as the served connection: a clone that survives a dropped store or
/// `TenantAuthorities` keeps the claim and writer lock held until the worker exits.
pub(crate) struct OwnerToken {
    id: OwnerId,
}

impl OwnerToken {
    /// Claims `database`'s keys in `ReadWrite` mode, or names the canonical path another writer
    /// already serves.
    ///
    /// The claim is taken before the root lock and before any SQLite work, so a second independent
    /// open is refused without affecting the owner or touching the file.
    #[cfg(test)]
    pub(crate) fn claim(database: &Path) -> Result<Self, StoreError> {
        let canonical = canonical_path(database).map_err(io_failure)?;
        Self::claim_canonical(&canonical)
    }

    /// [`Self::claim`] for a path already resolved once via [`canonical_database_path`].
    pub(crate) fn claim_canonical(canonical: &Path) -> Result<Self, StoreError> {
        Self::claim_canonical_with_mode(canonical, AccessMode::ReadWrite)
    }

    /// Claims `canonical` under the requested [`AccessMode`] in the unified owner registry.
    ///
    /// `ReadWrite` conflicts only with another live `ReadWrite` claim sharing any canonical or
    /// physical identity key; `ReadOnly` never conflicts with an existing writer or reader.
    pub(crate) fn claim_canonical_with_mode(
        canonical: &Path,
        mode: AccessMode,
    ) -> Result<Self, StoreError> {
        let keys = claim_keys(canonical).map_err(io_failure)?;
        let mut registry = OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if mode == AccessMode::ReadWrite {
            let conflicted = registry.entries.iter().any(|entry| {
                entry.mode == AccessMode::ReadWrite
                    && keys.iter().any(|key| entry.keys.contains(key))
            });
            if conflicted {
                drop(registry);
                return Err(StoreError::AlreadyOpen(canonical.to_path_buf()));
            }
        }
        let id = OwnerId(registry.next_id);
        registry.next_id += 1;
        registry.entries.push(OwnerEntry { id, mode, keys });
        drop(registry);
        Ok(Self { id })
    }

    /// The file's physical identity at `database`, if the leaf exists and is not a symlink.
    fn existing_identity(database: &Path) -> Option<(PathBuf, PathBuf)> {
        let canonical = canonical_path(database).ok()?;
        let metadata = std::fs::symlink_metadata(&canonical).ok()?;
        if metadata.file_type().is_symlink() {
            return None;
        }
        let identity = physical_identity(&canonical, &metadata);
        Some((canonical, identity))
    }

    /// Refuses when the existing file's physical identity is already held by another live writer.
    ///
    /// Called under the root lock before SQLite initialization, so a concurrent first open under a
    /// case alias or hard link cannot register a second owner once the first created the inode.
    pub(crate) fn ensure_identity_free(&self, database: &Path) -> Result<(), StoreError> {
        let Some((canonical, identity)) = Self::existing_identity(database) else {
            return Ok(());
        };
        let registry = OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let conflicted = registry.entries.iter().any(|entry| {
            entry.id != self.id
                && entry.mode == AccessMode::ReadWrite
                && entry.keys.contains(&identity)
        });
        drop(registry);
        if conflicted {
            Err(StoreError::AlreadyOpen(canonical))
        } else {
            Ok(())
        }
    }

    /// Adds the file's physical identity once initialization created it: a claim on a file that
    /// did not exist yet held only its path key, and a hard link or a case variant of that file
    /// must meet the same owner. Refuses fail-closed when another live writer already holds the
    /// inode rather than silently continuing without the identity key.
    pub(crate) fn with_identity(self, database: &Path) -> Result<Self, StoreError> {
        let Some((canonical, identity)) = Self::existing_identity(database) else {
            return Ok(self);
        };
        let mut registry = OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let is_writer = registry
            .entries
            .iter()
            .find(|entry| entry.id == self.id)
            .map(|entry| entry.mode == AccessMode::ReadWrite)
            .unwrap_or(false);
        let taken_by_other_writer = is_writer
            && registry.entries.iter().any(|entry| {
                entry.id != self.id
                    && entry.mode == AccessMode::ReadWrite
                    && entry.keys.contains(&identity)
            });
        if taken_by_other_writer {
            drop(registry);
            return Err(StoreError::AlreadyOpen(canonical));
        }
        if let Some(entry) = registry
            .entries
            .iter_mut()
            .find(|entry| entry.id == self.id)
        {
            if !entry.keys.contains(&identity) {
                entry.keys.push(identity);
            }
        }
        drop(registry);
        Ok(self)
    }
}

impl Drop for OwnerToken {
    fn drop(&mut self) {
        OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .retain(|entry| entry.id != self.id);
    }
}

/// Test-only inspection helpers for the unified ownership registry.
#[cfg(test)]
pub(crate) fn has_owner(canonical: &Path, mode: AccessMode) -> bool {
    let keys = claim_keys(canonical).unwrap_or_else(|_| vec![canonical.to_path_buf()]);
    OWNERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entries
        .iter()
        .any(|entry| entry.mode == mode && keys.iter().any(|key| entry.keys.contains(key)))
}

/// Test-only check whether the companion writer lock file is currently locked by another open fd.
#[cfg(test)]
pub(crate) fn is_writer_lock_held(canonical: &Path) -> bool {
    let path = writer_lock_path(canonical);
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
    else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(_)) => false,
    }
}

/// The lock held for one initialization window.
pub(crate) struct OpenLock {
    /// Held for its advisory lock; dropping it releases the lock and leaves the file in place.
    _artifact: File,
}

impl OpenLock {
    /// Locks the canonical store root that holds `database`, before any SQLite connection exists.
    #[cfg(test)]
    pub(crate) fn acquire(database: &Path) -> io::Result<Self> {
        let root = canonical_root(database)?;
        let artifact = open_artifact(&root.join(LOCK_NAME))?;
        artifact.lock()?;
        Ok(Self {
            _artifact: artifact,
        })
    }

    /// Exclusive blocking lock for a canonical database path already resolved once.
    pub(crate) fn acquire_from_canonical(canonical: &Path) -> io::Result<Self> {
        let root = parent_root(canonical);
        let artifact = open_artifact(&root.join(LOCK_NAME))?;
        artifact.lock()?;
        Ok(Self {
            _artifact: artifact,
        })
    }

    /// Acquires a shared lock on `.mindcore-open.lock` **only if it already exists**.
    ///
    /// A read-only open must never create files in the store directory. If the lock file exists
    /// and is a regular file, opening it read-only and taking a shared advisory lock waits for any
    /// in-flight cooperating writer initialization without blocking concurrent readers.
    pub(crate) fn acquire_shared_if_exists(canonical: &Path) -> io::Result<Option<Self>> {
        let lock_path = parent_root(canonical).join(LOCK_NAME);
        match std::fs::symlink_metadata(&lock_path) {
            Ok(metadata) => check_lock_metadata(&lock_path, &metadata)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let mut open = OpenOptions::new();
        open.read(true);
        hardened(&mut open);
        let artifact = match open.open(&lock_path) {
            Ok(artifact) => artifact,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        check_lock_metadata(&lock_path, &artifact.metadata()?)?;
        artifact.lock_shared()?;
        Ok(Some(Self {
            _artifact: artifact,
        }))
    }
}

/// Parent directory of an already-canonical database path.
fn parent_root(canonical: &Path) -> &Path {
    match canonical.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// The canonical parent directory of `database`: the store root both openers must share.
fn canonical_root(database: &Path) -> io::Result<PathBuf> {
    let parent = match database.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    parent.canonicalize()
}

/// The requested database's canonical path: the canonical store root plus the file name, so a
/// relative path or a linked directory names the same file as its canonical form.
fn canonical_path(database: &Path) -> io::Result<PathBuf> {
    Ok(canonical_root(database)?.join(database.file_name().unwrap_or_default()))
}

/// The keys one claim holds. A symbolic link at the leaf is refused rather than followed: its
/// canonical form would name the target, so the target's owner and the link would be claimed as
/// two databases over one file. An existing file adds its physical identity; an absent leaf is
/// named by parent plus name, and the open lock serializes the window that creates it.
fn claim_keys(canonical: &Path) -> io::Result<Vec<PathBuf>> {
    match std::fs::symlink_metadata(canonical) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is a symbolic link", canonical.display()),
        )),
        Ok(metadata) => {
            let identity = physical_identity(canonical, &metadata);
            let mut keys = vec![canonical.to_path_buf()];
            if identity != canonical {
                keys.push(identity);
            }
            Ok(keys)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(vec![canonical.to_path_buf()]),
        Err(error) => Err(error),
    }
}

/// The file's physical identity: the Unix device and inode, so a case variant or a hard link of
/// one file meets the same owner. On Windows the identity is the Win32 volume serial number plus
/// the 64-bit NTFS file index from `GetFileInformationByHandle`, shared with
/// [`crate::tenants::storage_identity`] so both ownership registries agree on one file; that
/// 64-bit file index is an NTFS/ReFS volume-scoped identifier (other Windows filesystems may
/// report a different or unstable index). Other platforms fall back to the canonicalized path.
#[cfg(unix)]
fn physical_identity(_canonical: &Path, metadata: &std::fs::Metadata) -> PathBuf {
    use std::os::unix::fs::MetadataExt;

    PathBuf::from(format!("inode:{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn physical_identity(canonical: &Path, _metadata: &std::fs::Metadata) -> PathBuf {
    match crate::tenants::storage_identity(canonical) {
        Ok(Some(identity)) => {
            PathBuf::from(format!("win:file:{}:{}", identity.device, identity.inode))
        }
        _ => canonical.to_path_buf(),
    }
}

#[cfg(not(any(unix, windows)))]
fn physical_identity(canonical: &Path, _metadata: &std::fs::Metadata) -> PathBuf {
    std::fs::canonicalize(canonical).unwrap_or_else(|_| canonical.to_path_buf())
}

/// An identity computation's own failure is a storage failure of the open, like the root lock's.
fn io_failure(error: io::Error) -> StoreError {
    StoreError::Sqlx(sqlx::Error::Io(error))
}

/// Opens the lock artifact, creating it owner-only when absent and refusing anything but a
/// regular file at the name. Nothing is followed, unlinked or truncated.
fn open_artifact(path: &Path) -> io::Result<File> {
    let mut create = OpenOptions::new();
    create.read(true).write(true).create_new(true);
    hardened(&mut create);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        create.mode(0o600);
    }
    let artifact = match create.open(path) {
        Ok(artifact) => artifact,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = std::fs::symlink_metadata(path)?;
            check_lock_metadata(path, &existing)?;
            let mut open = OpenOptions::new();
            open.read(true).write(true);
            hardened(&mut open);
            open.open(path)?
        }
        Err(error) => Err(error)?,
    };
    // The name can be swapped between the type check and the open: the handle's own type and link
    // count are the ones the lock is taken on, so a link, hard link or FIFO that slipped through is
    // refused here.
    check_lock_metadata(path, &artifact.metadata()?)?;
    Ok(artifact)
}

/// Refuses lock artifacts that are not regular files or have multiple hard links (`nlink() > 1`).
fn check_lock_metadata(path: &Path, metadata: &std::fs::Metadata) -> io::Result<()> {
    if !metadata.is_file() {
        return Err(not_a_regular_file(path));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has multiple hard links", path.display()),
            ));
        }
    }
    Ok(())
}

fn not_a_regular_file(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} is not a regular file", path.display()),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    /// I-000410: two owners that claimed different name spellings while the leaf was absent must
    /// not both serve once the one inode appears. The second registration refuses the already-held
    /// inode instead of silently dropping its identity key.
    #[test]
    fn overlapping_first_open_refuses_the_second_identity_registration() {
        let temp = tempfile::tempdir().expect("private temporary root");
        let first_path = temp.path().join("mindcore.db");
        let alias_path = temp.path().join("alias.db");
        let first_canonical = canonical_path(&first_path).expect("first canonical path");
        let alias_canonical = canonical_path(&alias_path).expect("alias canonical path");

        // Both claims are taken while the leaf is absent, so each holds only its name key.
        let first_owner = OwnerToken::claim_canonical(&first_canonical).expect("the first claim");
        let second_owner = OwnerToken::claim_canonical(&alias_canonical).expect("the alias claim");

        // The first opener creates the file; the alias resolves to the same inode.
        std::fs::write(&first_canonical, b"").expect("create the first leaf");
        std::fs::hard_link(&first_canonical, &alias_canonical).expect("link the alias");
        first_owner
            .ensure_identity_free(&first_canonical)
            .expect("the first identity is free");
        let first_owner = first_owner
            .with_identity(&first_canonical)
            .expect("the first owner registers the inode");

        assert!(matches!(
            second_owner.ensure_identity_free(&alias_canonical),
            Err(StoreError::AlreadyOpen(_))
        ));
        assert!(matches!(
            second_owner.with_identity(&alias_canonical),
            Err(StoreError::AlreadyOpen(_))
        ));
        drop(first_owner);
    }

    #[test]
    fn writer_lock_path_preserves_non_utf8_file_name() {
        let dir = Path::new("/tmp/store");
        let leaf = OsString::from_vec(vec![b'd', b'b', 0xFF, 0xFE]);
        let path = dir.join(&leaf);
        let lock = writer_lock_path(&path);
        assert_eq!(lock.parent(), Some(dir));
        let lock_name = lock.file_name().expect("lock file name").as_bytes();
        let mut expected = b".db".to_vec();
        expected.extend_from_slice(&[0xFF, 0xFE]);
        expected.extend_from_slice(b".writer.lock");
        assert_eq!(lock_name, expected.as_slice());
    }
}

/// Keeps the artifact's open from following a link or blocking on a FIFO: the close/open ordering
/// of the record and the name cannot be observed atomically through the path alone.
fn hardened(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    let _ = options;
}
