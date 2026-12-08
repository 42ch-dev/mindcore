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

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// The artifact's name inside a store root.
const LOCK_NAME: &str = ".mindcore-open.lock";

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

/// Opens the lock artifact, creating it owner-only when absent and refusing anything but a
/// regular file at the name. Nothing is followed, unlinked or truncated.
fn open_artifact(path: &Path) -> io::Result<File> {
    let mut create = OpenOptions::new();
    create.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        create.mode(0o600);
    }
    match create.open(path) {
        Ok(artifact) => Ok(artifact),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = std::fs::symlink_metadata(path)?;
            if !existing.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} is not a regular file", path.display()),
                ));
            }
            OpenOptions::new().read(true).write(true).open(path)
        }
        Err(error) => Err(error),
    }
}
