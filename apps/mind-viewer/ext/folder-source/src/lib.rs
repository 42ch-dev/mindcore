//! The `folder-source` Native Shell module: one folder the user picked, its
//! bounded descendants and the bytes of the files a listing answered.
//!
//! `FolderSource.pick` shows the system's folder dialog and answers the one
//! selection every later call runs over. The selection is opaque: no method
//! takes a path, no absolute path reaches JS, and the application's manifest
//! declares no `fs.read` root. Traversal, bounds and link refusals live in
//! [`core`], which has no Native Shell dependency and is checked without a
//! dialog.
//!
//! The module only reads. It holds no MindCore dependency, writes nothing,
//! extracts nothing, and reaches no file outside the folder whose handle the
//! pick opened.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

use nsh_core::element::{
    class, native_module, pick_paths, Instance, JsError, JsObject, PropEnum, Registry,
};
use nsh_core::file_dialog::OpenDialog;

mod core;

/// How deep and how wide a listing walks, and how much of each file `read` answers.
///
/// Absent fields take the module's defaults; a field of zero or past the
/// module's cap is refused with `INVALID_INPUT` before the dialog opens.
#[derive(Debug, Clone, JsObject)]
pub struct FolderPickOptions {
    /// The deepest level with entries, up to 32; absent: 16. Direct children of the folder are level 1.
    pub max_depth: Option<u64>,
    /// The most entries a listing answers, up to 20,000; absent: 2,000.
    pub max_entries: Option<u64>,
    /// The largest file `read` answers in bytes, up to 64 MiB; absent: 8 MiB.
    pub max_file_bytes: Option<u64>,
    /// The most bytes `read` answers across this listing's files, up to 256 MiB; absent: 64 MiB.
    pub max_total_bytes: Option<u64>,
}

/// Whether a listed entry is a file within every bound or an entry kept out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum FolderEntryKind {
    /// The entry is a file within every bound: `read` answers its bytes.
    #[prop(rename = "file")]
    File,
    /// The entry is kept out; `reason` says why and `read` refuses it.
    #[prop(rename = "excluded")]
    Excluded,
}

/// Why a listing kept an entry out.
///
/// The byte bounds are `read`'s, not the listing's: a file past them is listed
/// and answers `TOO_LARGE` or `BUDGET_EXHAUSTED` when it is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum FolderReason {
    /// A link, at any level below the selection.
    #[prop(rename = "link")]
    Link,
    /// A directory past the depth bound; it stands for everything below it.
    #[prop(rename = "depth")]
    Depth,
    /// The entry bound: the walk stopped and the listing is truncated.
    #[prop(rename = "entries")]
    Entries,
    /// A directory entry that is no regular file: a socket, a device, a fifo.
    #[prop(rename = "not_file")]
    NotFile,
    /// A name that is no UTF-8, so `read` could not name it.
    #[prop(rename = "not_utf8")]
    NotUtf8,
    /// An entry that changed or vanished while the walk was reading it.
    #[prop(rename = "unreadable")]
    Unreadable,
}

impl From<core::Reason> for FolderReason {
    fn from(reason: core::Reason) -> Self {
        match reason {
            core::Reason::Link => Self::Link,
            core::Reason::Depth => Self::Depth,
            core::Reason::Entries => Self::Entries,
            core::Reason::NotFile => Self::NotFile,
            core::Reason::NotUtf8 => Self::NotUtf8,
            core::Reason::Unreadable => Self::Unreadable,
        }
    }
}

/// One descendant a listing answered: a file within every bound, or an entry
/// it kept out with the reason.
#[derive(Debug, Clone, JsObject)]
pub struct FolderEntry {
    /// The handle `read` takes: the entry's path below the selection.
    pub name: String,
    /// The entry's path below the selection, `/`-separated and sorted by it.
    pub path: String,
    /// Whether this is a file within every bound or an entry kept out.
    pub kind: FolderEntryKind,
    /// The file's size in bytes, or 0 for an entry that has no size to show.
    pub bytes: u64,
    /// Why the entry is kept out; null for a file within every bound.
    pub reason: Option<FolderReason>,
}

/// What one walk of the selection answered.
#[derive(Debug, Clone, JsObject)]
pub struct FolderListing {
    /// Every descendant the walk answered, files and excluded entries alike, sorted by `path`.
    pub entries: Vec<FolderEntry>,
    /// Whether the entry bound stopped the walk before the folder ended.
    pub truncated: bool,
}

/// The bytes of one listed file.
#[derive(Debug, Clone, JsObject)]
pub struct SourceBytes {
    /// The entry name `read` took.
    pub name: String,
    /// The file's bytes as the file holds them now.
    ///
    /// The listing's identity and size are checked, never the content: a rewrite
    /// that keeps both is answered with the new bytes, so the preview that
    /// imports them checks what it received.
    pub bytes: Vec<u8>,
}

/// The one folder dialog: a selection, or null when the user cancelled.
#[class]
pub struct FolderSource;

#[class]
impl FolderSource {
    /// Shows the system's folder dialog and answers the one selection later calls read through.
    ///
    /// `null` is a cancelled dialog. The pick fixes the bounds every listing of
    /// this selection keeps; a bound past the module's cap is refused before the
    /// dialog opens, and the selected folder is resolved once, at the pick.
    pub async fn pick(
        options: Option<FolderPickOptions>,
    ) -> Result<Option<Instance<FolderSelection>>, JsError> {
        let limits = match options {
            Some(options) => core::Limits::new(
                options.max_depth,
                options.max_entries,
                options.max_file_bytes,
                options.max_total_bytes,
            ),
            None => core::Limits::new(None, None, None, None),
        }
        .map_err(throw)?;
        let picked = pick_paths(OpenDialog::folders())
            .await
            .map_err(|detail| JsError::Error(detail).with_code("DIALOG_FAILED"))?;
        let Some(path) = picked.and_then(|paths| paths.into_iter().next()) else {
            return Ok(None);
        };
        let folder = core::Folder::open(&path, limits).map_err(throw)?;
        Ok(Some(Instance::new(FolderSelection {
            state: Arc::new(Selection {
                folder: Mutex::new(Some(folder)),
                closed: AtomicBool::new(false),
            }),
        })))
    }
}

/// What one selection holds: the handle while it is open, and the flag `close`
/// raises so a scan already running stops at its next entry.
#[derive(Debug)]
struct Selection {
    folder: Mutex<Option<core::Folder>>,
    closed: AtomicBool,
}

/// One picked folder: the capability every later call runs over, and the only
/// way the application reaches the bytes below it.
#[class]
pub struct FolderSelection {
    state: Arc<Selection>,
}

#[class]
impl FolderSelection {
    /// Walks the selected folder within the pick's bounds and answers every entry.
    ///
    /// Each excluded entry carries the reason it was kept out; a directory past
    /// the depth bound stands for its whole subtree in one entry. No body is
    /// read and no byte is charged: a caller applies its own name policy to
    /// these paths and reads only what it means to keep.
    pub async fn list(this: Instance<Self>) -> Result<FolderListing, JsError> {
        let state = live(&this)?;
        detach(move || {
            if state.closed.load(Ordering::SeqCst) {
                return Err(core::Failure::closed());
            }
            let stop = || state.closed.load(Ordering::SeqCst);
            let mut folder = state
                .folder
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let listing = folder
                .as_mut()
                .ok_or_else(core::Failure::closed)?
                .list(&stop)?;
            Ok(FolderListing {
                entries: listing.entries.into_iter().map(entry).collect(),
                truncated: listing.truncated,
            })
        })
        .await
    }

    /// The bytes of one file `list` answered.
    ///
    /// The name is a listed handle, never a path: an unseen name, an absolute
    /// name, a `..` segment, a link, or an entry that is no longer the listed
    /// regular file of that size is refused rather than answered. That is
    /// metadata, not byte identity, so the caller checks the content.
    ///
    /// The pick's byte bounds are enforced here, before any allocation or read:
    /// a file past `maxFileBytes` answers `TOO_LARGE` and one whose bytes would
    /// pass `maxTotalBytes` answers `BUDGET_EXHAUSTED`. Reading the same file
    /// again answers its bytes without charging twice.
    pub async fn read(this: Instance<Self>, entry: String) -> Result<SourceBytes, JsError> {
        let state = live(&this)?;
        detach(move || {
            if state.closed.load(Ordering::SeqCst) {
                return Err(core::Failure::closed());
            }
            let mut folder = state
                .folder
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let bytes = folder
                .as_mut()
                .ok_or_else(core::Failure::closed)?
                .read(&entry)?;
            Ok(SourceBytes { name: entry, bytes })
        })
        .await
    }

    /// Releases the selection without waiting for a scan already in flight.
    ///
    /// A closed selection, or one whose object was disposed, refuses every
    /// later call with `HANDLE_CLOSED`. A scan that is running stops at its next
    /// entry and releases the directory handle when it does, so this call never
    /// holds the engine thread behind it.
    pub fn close(&mut self) {
        release(&self.state);
    }
}

/// Raises the closed flag and releases the handle; a scan holding the selection
/// gives it up at its next entry, on a thread that can wait for it.
fn release(state: &Arc<Selection>) {
    state.closed.store(true, Ordering::SeqCst);
    match state.folder.try_lock() {
        Ok(mut folder) => {
            let _ = folder.take();
        }
        Err(TryLockError::Poisoned(poisoned)) => {
            let _ = poisoned.into_inner().take();
        }
        Err(TryLockError::WouldBlock) => {
            let state = Arc::clone(state);
            std::thread::spawn(move || {
                let mut folder = state
                    .folder
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let _ = folder.take();
            });
        }
    }
}

/// One entry below the selection, as JS reads it.
fn entry(entry: core::Entry) -> FolderEntry {
    FolderEntry {
        name: entry.path.clone(),
        path: entry.path,
        kind: match entry.reason {
            Some(_) => FolderEntryKind::Excluded,
            None => FolderEntryKind::File,
        },
        bytes: entry.bytes,
        reason: entry.reason.map(FolderReason::from),
    }
}

/// The selection `this` holds, refusing a disposed instance without borrowing it.
fn live(this: &Instance<FolderSelection>) -> Result<Arc<Selection>, JsError> {
    if this.is_disposed() {
        return Err(JsError::Type("FolderSelection is disposed".to_owned())
            .with_code(core::Failure::closed().code));
    }
    Ok(this.with(|selection| Arc::clone(&selection.state)))
}

/// Runs one selection step off the engine thread and answers its refusal as
/// the JS error that carries the code.
async fn detach<T, F>(work: F) -> Result<T, JsError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, core::Failure> + Send + 'static,
{
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        return runtime
            .spawn_blocking(work)
            .await
            .map_err(|error| JsError::Error(error.to_string()))?
            .map_err(throw);
    }
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("folder-source".to_owned())
        .spawn(move || {
            let _ = send.send(work());
        })
        .map_err(|error| JsError::Error(error.to_string()))?;
    receive
        .await
        .map_err(|_| JsError::Error("the folder read stopped without an answer".to_owned()))?
        .map_err(throw)
}

/// A selection refusal as the JS error that carries its code.
fn throw(failure: core::Failure) -> JsError {
    JsError::Error(failure.message).with_code(failure.code)
}

/// `native` registers the module's classes: the single entry `"folder-source"`.
#[native_module("folder-source")]
fn native(registry: &mut Registry) {
    registry.class::<FolderSource>().class::<FolderSelection>();
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    use nsh_core::element::description::{ExportKind, SetDescription};
    use tempfile::TempDir;

    use super::*;

    fn selection(folder: core::Folder) -> Instance<FolderSelection> {
        Instance::new(FolderSelection {
            state: Arc::new(Selection {
                folder: Mutex::new(Some(folder)),
                closed: AtomicBool::new(false),
            }),
        })
    }

    fn folder(dir: &Path) -> core::Folder {
        core::Folder::open(
            dir,
            core::Limits::new(None, None, None, None).expect("the defaults hold"),
        )
        .expect("the temporary folder opens")
    }

    use std::path::Path;

    #[test]
    fn the_module_exports_only_documented_types() {
        let set = SetDescription::of(&registry()).expect("the module registers one specifier");
        assert_eq!(set.specifier, "folder-source");
        assert_eq!(set.undocumented, Vec::<String>::new());
        let classes: Vec<&str> = set.exports_of(ExportKind::Class).collect();
        assert_eq!(classes, ["FolderSelection", "FolderSource"]);
    }

    #[test]
    fn the_generated_declarations_are_the_bound_surface() {
        let set = SetDescription::of(&registry()).expect("the module registers one specifier");
        let dts = &set.declarations;
        for expected in [
            "export declare class FolderSource",
            "export declare class FolderSelection",
            "export interface FolderPickOptions",
            "export interface FolderEntry",
            "export interface FolderListing",
            "export interface SourceBytes",
            "export type FolderEntryKind = \"file\" | \"excluded\";",
            "static pick(options?: FolderPickOptions | null): Promise<FolderSelection | null>;",
            "list(): Promise<FolderListing>;",
            "read(entry: string): Promise<SourceBytes>;",
            "close(): void;",
            "bytes: Uint8Array;",
            "private constructor();",
            "dispose(): void;",
            "[Symbol.dispose](): void;",
            "maxDepth?: number | null;",
            "maxEntries?: number | null;",
            "maxFileBytes?: number | null;",
            "maxTotalBytes?: number | null;",
            "entries: (FolderEntry)[];",
            "truncated: boolean;",
            "name: string;",
            "path: string;",
            "kind: FolderEntryKind;",
            "bytes: number;",
            "reason?: FolderReason | null;",
        ] {
            assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
        }
        assert!(
            dts.contains(
                "export type FolderReason = \"link\" | \"depth\" | \"entries\" | \"not_file\" | \"not_utf8\" | \"unreadable\";"
            ),
            "missing the reason union in:\n{dts}"
        );
    }

    #[tokio::test]
    async fn the_selection_answers_listed_entries_and_bytes() {
        let dir = TempDir::new().expect("a temporary folder");
        fs::create_dir_all(dir.path().join("笔记")).expect("the folder makes");
        fs::write(dir.path().join("笔记/白湖.md"), "白湖 · 观测".as_bytes())
            .expect("the file writes");
        fs::write(dir.path().join("photo.png"), b"\x89PNG").expect("the file writes");

        let source = selection(folder(dir.path()));
        let listing = FolderSelection::list(source.clone())
            .await
            .expect("the listing answers");
        assert!(!listing.truncated);
        let names: Vec<&str> = listing
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(names, ["photo.png", "笔记/白湖.md"]);
        assert_eq!(listing.entries[0].name, "photo.png");
        assert_eq!(listing.entries[0].kind, FolderEntryKind::File);
        assert_eq!(listing.entries[0].reason, None);

        let bytes = FolderSelection::read(source.clone(), "笔记/白湖.md".to_owned())
            .await
            .expect("the listed file reads");
        assert_eq!(bytes.name, "笔记/白湖.md");
        assert_eq!(bytes.bytes, "白湖 · 观测".as_bytes());

        let failure = FolderSelection::read(source, "ghost.md".to_owned())
            .await
            .expect_err("an unseen name is refused");
        assert_eq!(failure.code(), Some("ENTRY_NOT_LISTED"));
    }

    #[tokio::test]
    async fn the_pick_bounds_answer_at_read() {
        let dir = TempDir::new().expect("a temporary folder");
        fs::write(dir.path().join("a.md"), b"aaaa").expect("the file writes");
        fs::write(dir.path().join("b.md"), b"bbbb").expect("the file writes");
        fs::write(dir.path().join("big.md"), b"0123456789").expect("the file writes");
        let source = selection(
            core::Folder::open(
                dir.path(),
                core::Limits::new(None, None, Some(4), Some(4)).expect("4 bytes is within the cap"),
            )
            .expect("the temporary folder opens"),
        );
        let listing = FolderSelection::list(source.clone())
            .await
            .expect("the listing answers");
        assert_eq!(listing.entries.len(), 3);
        assert!(listing
            .entries
            .iter()
            .all(|entry| entry.kind == FolderEntryKind::File));

        let bytes = FolderSelection::read(source.clone(), "a.md".to_owned())
            .await
            .expect("the listed file reads");
        assert_eq!(bytes.bytes, b"aaaa");
        // A charged file reads again without a second charge.
        FolderSelection::read(source.clone(), "a.md".to_owned())
            .await
            .expect("the charged file reads again");
        let failure = FolderSelection::read(source.clone(), "b.md".to_owned())
            .await
            .expect_err("the batch bound is spent");
        assert_eq!(failure.code(), Some("BUDGET_EXHAUSTED"));
        let failure = FolderSelection::read(source, "big.md".to_owned())
            .await
            .expect_err("the per-file bound refuses it");
        assert_eq!(failure.code(), Some("TOO_LARGE"));
    }

    #[tokio::test]
    async fn a_closed_selection_refuses() {
        let dir = TempDir::new().expect("a temporary folder");
        fs::write(dir.path().join("kept.md"), b"kept").expect("the file writes");
        let source = selection(folder(dir.path()));
        FolderSelection::list(source.clone())
            .await
            .expect("the listing answers");

        source.with_mut(FolderSelection::close);
        let failure = FolderSelection::list(source.clone())
            .await
            .expect_err("a closed selection refuses a listing");
        assert_eq!(failure.code(), Some("HANDLE_CLOSED"));
        let failure = FolderSelection::read(source, "kept.md".to_owned())
            .await
            .expect_err("a closed selection refuses a read");
        assert_eq!(failure.code(), Some("HANDLE_CLOSED"));
    }

    #[test]
    fn a_disposed_selection_refuses() {
        let dir = TempDir::new().expect("a temporary folder");
        let source = selection(folder(dir.path()));
        source.dispose();
        let failure = live(&source).expect_err("a disposed selection refuses");
        assert!(failure.message().contains("disposed"));
        assert_eq!(failure.code(), Some("HANDLE_CLOSED"));
    }

    #[test]
    fn close_does_not_wait_for_a_scan_holding_the_selection() {
        let dir = TempDir::new().expect("a temporary folder");
        fs::write(dir.path().join("kept.md"), b"kept").expect("the file writes");
        let source = selection(folder(dir.path()));
        // A scan in flight holds this lock for its whole walk.
        let scanning = source.with(|selection| Arc::clone(&selection.state));
        let held = scanning.folder.lock().expect("the selection's lock");

        let state = source.with(|selection| Arc::clone(&selection.state));
        let (finished, answered) = std::sync::mpsc::channel();
        let closer = std::thread::spawn(move || {
            release(&state);
            let _ = finished.send(());
        });
        assert!(
            answered
                .recv_timeout(std::time::Duration::from_secs(2))
                .is_ok(),
            "close waited for the scan instead of returning"
        );
        closer.join().expect("the closer finishes");

        drop(held);
        // The flag refuses at once, before the handle itself is released.
        assert!(source.with(|selection| selection.state.closed.load(Ordering::SeqCst)));
    }
}
