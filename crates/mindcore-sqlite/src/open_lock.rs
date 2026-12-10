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

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::connection::StoreError;

/// The artifact's name inside a store root.
const LOCK_NAME: &str = ".mindcore-open.lock";

/// The canonical keys one process currently serves, one exclusive claim each.
static OWNERS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// This process's exclusive claim on one database file, carried by its connection worker.
///
/// A claim holds the file's physical identity when the file exists — `inode:<dev>:<ino>` on unix,
/// the canonicalized full path elsewhere — and always its canonical parent-plus-name key, so the
/// same path is refused even while the identifier is being created. Every handle clone shares the
/// worker, so the claim lasts exactly as long as the served connection: a clone that survives a
/// dropped store keeps the keys claimed, and they are free again only after the worker exits.
pub(crate) struct OwnerToken {
    keys: Vec<PathBuf>,
}

impl OwnerToken {
    /// Claims `database`'s keys, or names the canonical path another open already serves.
    ///
    /// The claim is taken before the root lock and before any SQLite work, so a second independent
    /// open is refused without affecting the owner or touching the file.
    pub(crate) fn claim(database: &Path) -> Result<Self, StoreError> {
        let canonical = canonical_path(database).map_err(io_failure)?;
        let keys = claim_keys(&canonical).map_err(io_failure)?;
        let mut owners = OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if keys.iter().any(|key| owners.contains(key)) {
            drop(owners);
            return Err(StoreError::AlreadyOpen(canonical));
        }
        owners.extend(keys.iter().cloned());
        drop(owners);
        Ok(Self { keys })
    }

    /// Adds the file's physical identity once initialization created it: a claim on a file that
    /// did not exist yet held only its path key, and a hard link or a case variant of that file
    /// must meet the same owner.
    pub(crate) fn with_identity(mut self, database: &Path) -> Self {
        let Ok(canonical) = canonical_path(database) else {
            return self;
        };
        let Ok(metadata) = std::fs::symlink_metadata(&canonical) else {
            return self;
        };
        if metadata.file_type().is_symlink() {
            return self;
        }
        let identity = physical_identity(&canonical, &metadata);
        if self.keys.contains(&identity) {
            return self;
        }
        let mut owners = OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !owners.contains(&identity) {
            owners.push(identity.clone());
            self.keys.push(identity);
        }
        self
    }
}

impl Drop for OwnerToken {
    fn drop(&mut self) {
        OWNERS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|claimed| !self.keys.contains(claimed));
    }
}

/// The lock held for one initialization window.
pub(crate) struct OpenLock {
    /// Held for its advisory lock; dropping it releases the lock and leaves the file in place.
    _artifact: File,
}

impl OpenLock {
    /// Locks the canonical store root that holds `database`, before any SQLite connection exists.
    pub(crate) fn acquire(database: &Path) -> io::Result<Self> {
        let root = canonical_root(database)?;
        let artifact = open_artifact(&root.join(LOCK_NAME))?;
        artifact.lock()?;
        Ok(Self {
            _artifact: artifact,
        })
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
/// one file meets the same owner. On other platforms the canonicalized full path is the best
/// available name; a case variant that canonicalization does not fold stays a different key.
#[cfg(unix)]
fn physical_identity(_canonical: &Path, metadata: &std::fs::Metadata) -> PathBuf {
    use std::os::unix::fs::MetadataExt;

    PathBuf::from(format!("inode:{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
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
            if !existing.is_file() {
                return Err(not_a_regular_file(path));
            }
            let mut open = OpenOptions::new();
            open.read(true).write(true);
            hardened(&mut open);
            open.open(path)?
        }
        Err(error) => Err(error)?,
    };
    // The name can be swapped between the type check and the open: the handle's own type is the
    // one the lock is taken on, so a link or a FIFO that slipped through is refused here.
    if !artifact.metadata()?.is_file() {
        return Err(not_a_regular_file(path));
    }
    Ok(artifact)
}

fn not_a_regular_file(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{} is not a regular file", path.display()),
    )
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
