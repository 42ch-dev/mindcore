//! The one journal publisher the crate offers: `journal_dir(root)` writes every journaled
//! file target under `root` at the target's own path.

use std::path::{Component, Path, PathBuf};

use mindcore_spi::SpiError;
use serde_json::Value;

/// A file publisher over `root`: each target's `content` bytes land at `root` joined with the
/// target's `path`, parent directories are created, and `Ok(())` is returned only when every
/// target's exact bytes are durable.
///
/// The root is the host's, not the publisher's: it must exist — durable — before the first
/// publication, because the entry that names it lives in its parent and only the host can
/// establish that durability. A missing root is refused with the requirement named, and the
/// publisher never creates it. Everything the publisher creates is beneath the root.
///
/// Confinement is filesystem resolution, not spelling. A target path that is absolute or
/// carries any `..` — a `ParentDir`, `RootDir` or `Prefix` component — is refused before its
/// first byte. What remains is resolved: the root and every target parent are canonicalized,
/// and a parent whose resolution leaves the canonical root — a symlink below the root
/// pointing outside it, at the destination or anywhere in between — is refused before
/// anything is created or written. The root the publisher serves is the canonical root: a
/// host that passes a symlinked `root` publishes inside what it resolves to. At the target
/// file itself no symlink can redirect the write: the bytes are written to a temporary file
/// created exclusively in the same directory and renamed over the target atomically — rename
/// replaces the directory entry, so a symlink at the target is replaced rather than followed.
/// Refusal applies instead to a symlink at the temporary name and, as above, to an escaping
/// parent chain.
///
/// Durability: each target syncs its file, then every directory the publication created or
/// wrote into beneath the root, deepest first, ending at the canonical root itself —
/// inclusive. The chain is computed from the target's *resolved* parent: a symlink inside the
/// root can redirect the write, and only the resolved chain carries the real parent of every
/// entry the publication dirtied. The chain is a pure function of the target's path and the
/// tree's symlinks, never of which directories happen to exist, so a retry after a
/// publication that failed between creating directories and syncing them syncs the same
/// chain as the attempt that failed. The root's own creation entry is the host's and never
/// the publisher's to sync: the host established it durable before the first publication,
/// which is exactly why the publisher requires the root to exist. On Windows, directory
/// `sync_all` is skipped (`#[cfg(not(windows))]`) because it fails with `ERROR_ACCESS_DENIED`
/// (`os error 5`), while file `sync_all`, atomic rename, and readback verification remain
/// enforced on all platforms.
///
/// Permission requirement: syncing a directory opens it for reading, which POSIX refuses for
/// a search-only directory, so the host must grant read on `root` and everything beneath it.
/// Ancestors above the root need only traversal: the publisher never opens them.
///
/// Target paths are the adapter's own (`records/<id>.md`, `candidates/<id>.md`,
/// `profiles/<digest>.md`): they are confined to `root` as given rather than re-derived here.
///
/// Compare-and-swap: a target that names `prior` — the digest of the bytes the effect expects to
/// be replacing — is published only when the file currently holds exactly those bytes. A target
/// under a required `prior` whose final component is absent, a symlink or any other non-regular
/// entry is refused before it is read, so the predecessor digest can only describe a file inside
/// the root; the rename's own symlink protection still covers a target published without a
/// `prior`. A file whose projection digest differs is refused before
/// the temporary file is written and before the rename, so a stale recovery can never overwrite a
/// newer projection (a tombstone, a later correction) with its own older bytes. The digest is the
/// adapter's own: [`crate::spoke::content_digest`] over the file's content, the same algorithm
/// that names the effect's `digest` and `prior`.
pub fn journal_dir(
    root: impl Into<PathBuf>,
) -> impl Fn(&[Value]) -> Result<(), SpiError> + Send + Sync + 'static {
    let root = root.into();
    move |targets| {
        for target in targets {
            let path = target.get("path").and_then(Value::as_str).ok_or_else(|| {
                SpiError::InvalidInput("a journal target carries no path".to_string())
            })?;
            let content = target
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    SpiError::InvalidInput(format!("journal target {path} carries no content"))
                })?;
            let confined = !Path::new(path).is_absolute()
                && Path::new(path)
                    .components()
                    .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
            if !confined {
                return Err(SpiError::InvalidInput(format!(
                    "journal target {path} is not confined to the journal root"
                )));
            }
            let file = root.join(path);
            let parent = match file.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                _ => root.clone(),
            };
            if std::fs::symlink_metadata(&root).is_err() {
                return Err(SpiError::InvalidInput(format!(
                    "journal root {} does not exist: the host must create it — durable — before publication",
                    root.display()
                )));
            }
            let anchor = deepest_existing_ancestor(&parent);
            if anchor != root && anchor.starts_with(&root) {
                let canonical_root = root.canonicalize().map_err(|error| {
                    SpiError::Settlement(spoke_reject(format!(
                        "the journal root {} could not be resolved: {error}",
                        root.display()
                    )))
                })?;
                let resolved = anchor.canonicalize().map_err(|error| {
                    SpiError::Settlement(spoke_reject(format!(
                        "the directory {} could not be resolved: {error}",
                        anchor.display()
                    )))
                })?;
                if !resolved.starts_with(&canonical_root) {
                    return Err(SpiError::InvalidInput(format!(
                        "journal target {path} resolves outside the journal root"
                    )));
                }
            }
            std::fs::create_dir_all(&parent).map_err(|error| {
                SpiError::Settlement(spoke_reject(format!(
                    "the directory for {path} could not be created: {error}"
                )))
            })?;
            let canonical_root = root.canonicalize().map_err(|error| {
                SpiError::Settlement(spoke_reject(format!(
                    "the journal root {} could not be resolved: {error}",
                    root.display()
                )))
            })?;
            let resolved = parent.canonicalize().map_err(|error| {
                SpiError::Settlement(spoke_reject(format!(
                    "the directory {} could not be resolved: {error}",
                    parent.display()
                )))
            })?;
            if !resolved.starts_with(&canonical_root) {
                return Err(SpiError::InvalidInput(format!(
                    "journal target {path} resolves outside the journal root"
                )));
            }
            if let Ok(metadata) = std::fs::symlink_metadata(&file) {
                if !metadata.file_type().is_file() && !metadata.file_type().is_symlink() {
                    return Err(SpiError::InvalidInput(format!(
                        "journal target {path} already exists as a non-file entry"
                    )));
                }
            }
            if let Some(prior) = target.get("prior").and_then(Value::as_str) {
                // A predecessor digest must describe a file the parent confinement above resolved:
                // reading through a final-component symlink would digest a referent outside the
                // root and let its existence decide the compare-and-swap.
                match std::fs::symlink_metadata(&file) {
                    Ok(metadata) if metadata.file_type().is_file() => {}
                    Ok(_) => {
                        return Err(SpiError::InvalidInput(format!(
                            "journal target {path} is not a regular file, but the publication \
                             replaces a projection its prior digest names"
                        )))
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Err(SpiError::InvalidInput(format!(
                            "journal target {path} is absent, but the publication replaces a \
                             projection its prior digest names"
                        )))
                    }
                    Err(error) => {
                        return Err(SpiError::Settlement(spoke_reject(format!(
                            "journal target {path} could not be inspected: {error}"
                        ))))
                    }
                }
                let current = match std::fs::read_to_string(&file) {
                    Ok(current) => current,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Err(SpiError::InvalidInput(format!(
                            "journal target {path} is absent, but the publication replaces a \
                             projection its prior digest names"
                        )))
                    }
                    Err(error) => {
                        return Err(SpiError::Settlement(spoke_reject(format!(
                            "journal target {path} could not be read: {error}"
                        ))))
                    }
                };
                let landed = crate::spoke::content_digest(&current).map_err(|error| {
                    SpiError::Settlement(spoke_reject(format!(
                        "the projection at {path} could not be digested: {error}"
                    )))
                })?;
                // A retained retry republishes a target that already landed before its settlement
                // was interrupted: its own bytes are not a newer projection to protect.
                let own = crate::spoke::content_digest(content).map_err(|error| {
                    SpiError::Settlement(spoke_reject(format!(
                        "journal target {path} could not be digested: {error}"
                    )))
                })?;
                if landed != prior && landed != own {
                    return Err(SpiError::InvalidInput(format!(
                        "journal target {path} holds another projection than its prior digest \
                         names: refusing to replace newer bytes with older ones"
                    )));
                }
            }
            let temporary = parent.join(format!(
                ".journal-{}-{pathhash:016x}.tmp",
                std::process::id(),
                pathhash = {
                    use std::hash::{Hash, Hasher};
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    file.hash(&mut hasher);
                    hasher.finish()
                }
            ));
            let mut attempts = 0u32;
            let mut temporary_file = loop {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temporary)
                {
                    Ok(temporary_file) => break temporary_file,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        match std::fs::symlink_metadata(&temporary) {
                            Ok(metadata) if metadata.file_type().is_file() => {
                                std::fs::remove_file(&temporary).map_err(|error| {
                                    SpiError::Settlement(spoke_reject(format!(
                                        "the leftover temporary for {path} could not be removed: {error}"
                                    )))
                                })?;
                            }
                            _ => {
                                return Err(SpiError::InvalidInput(format!(
                                    "the temporary file for journal target {path} already exists as a non-file entry"
                                )));
                            }
                        }
                        attempts += 1;
                        if attempts >= 8 {
                            return Err(SpiError::Settlement(spoke_reject(format!(
                                "the temporary file for journal target {path} could not be created exclusively"
                            ))));
                        }
                    }
                    Err(error) => {
                        return Err(SpiError::Settlement(spoke_reject(format!(
                            "journal target {path} could not be written: {error}"
                        ))));
                    }
                }
            };
            use std::io::Write as _;
            temporary_file
                .write_all(content.as_bytes())
                .map_err(|error| {
                    SpiError::Settlement(spoke_reject(format!(
                        "journal target {path} could not be written: {error}"
                    )))
                })?;
            temporary_file.sync_all().map_err(|error| {
                SpiError::Settlement(spoke_reject(format!(
                    "journal target {path} could not be synced: {error}"
                )))
            })?;
            drop(temporary_file);
            std::fs::rename(&temporary, &file).map_err(|error| {
                SpiError::Settlement(spoke_reject(format!(
                    "journal target {path} could not be renamed into place: {error}"
                )))
            })?;
            // Windows refuses `File::open` + `FlushFileBuffers` (`sync_all`) on directories with
            // `ERROR_ACCESS_DENIED` (`os error 5`), so skip directory syncing there while keeping
            // file sync, atomic rename, and readback verification on all platforms.
            #[cfg(not(windows))]
            {
                let mut cursor = Some(resolved.clone());
                while let Some(directory) = cursor {
                    std::fs::File::open(&directory)
                        .and_then(|directory| directory.sync_all())
                        .map_err(|error| {
                            SpiError::Settlement(spoke_reject(format!(
                                "the directory {} could not be synced: {error}",
                                directory.display()
                            )))
                        })?;
                    if directory == canonical_root {
                        break;
                    }
                    cursor = directory.parent().map(Path::to_path_buf);
                }
            }
            let landed = std::fs::read_to_string(&file).map_err(|error| {
                SpiError::Settlement(spoke_reject(format!(
                    "journal target {path} could not be confirmed: {error}"
                )))
            })?;
            if landed != content {
                return Err(SpiError::Settlement(spoke_reject(format!(
                    "journal target {path} did not land with its exact bytes"
                ))));
            }
        }
        Ok(())
    }
}

/// The deepest ancestor of `path` that exists on the filesystem — symlink entries included —
/// or the path itself when it already exists.
///
/// This is the durability anchor of one publication: it existed before the attempt, so the
/// entry that names it is the host's, while every entry below it was created by this
/// publication (on this attempt or an earlier failed one) and must be synced on every
/// attempt — including the entry in this directory that names a freshly created root.
fn deepest_existing_ancestor(path: &Path) -> PathBuf {
    let mut cursor = path.to_path_buf();
    loop {
        if std::fs::symlink_metadata(&cursor).is_ok() {
            return cursor;
        }
        match cursor.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => cursor = parent.to_path_buf(),
            _ => return cursor,
        }
    }
}

/// The publisher's refusal: a retryable `INTERNAL_ERROR` — nothing the settlement leg staged
/// is durable yet, so the same review can be repeated once the medium is writable.
fn spoke_reject(message: String) -> spoke_operations::SpokeReject {
    let mut details = serde_json::Map::new();
    details.insert(
        "retry_class".to_string(),
        Value::String("retryable".to_string()),
    );
    spoke_operations::SpokeReject {
        code: spoke_operations::SpokeRejectCode::InternalError,
        message,
        details: Some(details),
    }
}
