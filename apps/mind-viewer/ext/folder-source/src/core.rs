//! The selection's behaviour: one directory handle, its bounded descendants
//! and the bytes of the files a listing answered.
//!
//! This module has no Native Shell dependency, so every rule below is
//! checked over real folders without a dialog. `open` resolves the folder the
//! user picked, once, and holds it open; every step below it is an `openat`
//! from that handle with `O_NOFOLLOW`, so a link, a component swapped for one
//! and a `..` or absolute name are refused here rather than narrowed later.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs::File;
use std::io::{Read, Result as IoResult};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Component, Path};

use rustix::fs::{fstat, open, openat, statat, AtFlags, Dir, FileType, Mode, OFlags, Stat};

/// The deepest directory level a listing walks; a deeper pick option is refused.
pub const MAX_DEPTH: u32 = 32;
/// The most entries one listing answers, files and exclusions together.
pub const MAX_ENTRIES: u64 = 20_000;
/// The largest file a listing answers; a larger pick option is refused.
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// The most bytes a listing answers across all its files.
pub const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// What a pick fixed for every later listing of the one selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The deepest level with entries; files directly in the folder are level 1.
    pub max_depth: u32,
    /// The most entries a listing answers before it stops and marks itself truncated.
    pub max_entries: usize,
    /// The largest file a listing answers.
    pub max_file_bytes: u64,
    /// The most bytes a listing answers across its files.
    pub max_total_bytes: u64,
}

impl Limits {
    /// The limits a pick asked for: an absent field takes its default, and a
    /// field of zero or past its cap is refused before the dialog opens.
    pub fn new(
        max_depth: Option<u64>,
        max_entries: Option<u64>,
        max_file_bytes: Option<u64>,
        max_total_bytes: Option<u64>,
    ) -> Result<Self, Failure> {
        Ok(Self {
            max_depth: bounded("maxDepth", max_depth, u64::from(MAX_DEPTH), 16)? as u32,
            max_entries: {
                let entries = bounded("maxEntries", max_entries, MAX_ENTRIES, 2_000)?;
                usize::try_from(entries).map_err(|_| {
                    Failure::invalid("`maxEntries` is past what this platform holds")
                })?
            },
            max_file_bytes: bounded(
                "maxFileBytes",
                max_file_bytes,
                MAX_FILE_BYTES,
                8 * 1024 * 1024,
            )?,
            max_total_bytes: bounded(
                "maxTotalBytes",
                max_total_bytes,
                MAX_TOTAL_BYTES,
                64 * 1024 * 1024,
            )?,
        })
    }
}

/// One field of [`Limits::new`]: its caller's value, or the default, once it
/// is a positive value within `cap`.
fn bounded(
    field: &'static str,
    given: Option<u64>,
    cap: u64,
    default: u64,
) -> Result<u64, Failure> {
    let value = given.unwrap_or(default);
    if value == 0 || value > cap {
        return Err(Failure::invalid(format!(
            "`{field}` must be between 1 and {cap}"
        )));
    }
    Ok(value)
}

/// Why a listing kept an entry out.
///
/// The byte bounds are not here: a listing charges nothing, and `read` answers
/// `TOO_LARGE` or `BUDGET_EXHAUSTED` for a file it will not hand over, after
/// the caller has applied its own name policy to the listed paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// A link, at any level below the selection.
    Link,
    /// A directory whose contents would pass the depth bound; the entry stands
    /// for its whole subtree.
    Depth,
    /// The entry bound: the walk stopped and `Listing::truncated` is set.
    Entries,
    /// A directory entry that is no regular file: a socket, a device, a fifo.
    NotFile,
    /// A name that is no UTF-8, so `read` could not name it.
    NotUtf8,
    /// An entry that changed or vanished while the walk was reading it.
    Unreadable,
}

impl Reason {
    /// The wire string the listing answers for this reason.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Depth => "depth",
            Self::Entries => "entries",
            Self::NotFile => "not_file",
            Self::NotUtf8 => "not_utf8",
            Self::Unreadable => "unreadable",
        }
    }
}

/// One descendant a listing answered: a file within every bound, or an entry
/// it kept out with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The path below the selection, `/`-separated; the handle `read` takes.
    pub path: String,
    /// The file's size in bytes, or 0 for an entry that has no size to show.
    pub bytes: u64,
    /// Why the entry is kept out; `None` for a file within every bound.
    pub reason: Option<Reason>,
}

/// What one walk of the selection answered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// The entries, sorted by [`Entry::path`] so folder and ZIP intake agree.
    ///
    /// A listing charges no bytes: `read` answers the bounds, in the order the
    /// caller reads, so a caller that refuses a name never pays for its body.
    pub entries: Vec<Entry>,
    /// Whether the entry bound stopped the walk before the folder ended.
    pub truncated: bool,
}

/// A refusal: the message a caller sees and the `code` it branches on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The wire code (`INVALID_INPUT`, `ENTRY_CHANGED`, ...).
    pub code: &'static str,
    /// What happened, in one sentence.
    pub message: String,
}

impl Failure {
    /// A caller's value the module does not accept.
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "INVALID_INPUT",
            message: message.into(),
        }
    }

    /// The picked path is no folder this process can hold open.
    fn not_a_directory(message: impl Into<String>) -> Self {
        Self {
            code: "NOT_A_DIRECTORY",
            message: message.into(),
        }
    }

    /// The name is not one this selection listed.
    fn not_listed(name: &str) -> Self {
        Self {
            code: "ENTRY_NOT_LISTED",
            message: format!("`{name}` is not an entry this selection listed"),
        }
    }

    /// The listed entry's identity, size or kind no longer matches the listing.
    ///
    /// This is not byte identity: a file rewritten in place to the same size
    /// still passes, so a caller checks the content it receives.
    fn changed(name: &str) -> Self {
        Self {
            code: "ENTRY_CHANGED",
            message: format!("`{name}` no longer matches the entry the listing answered"),
        }
    }

    /// The selection was closed, or closed while the call was running.
    pub fn closed() -> Self {
        Self {
            code: "HANDLE_CLOSED",
            message: "the folder selection is closed".to_owned(),
        }
    }

    /// The bytes of a listed file could not be read.
    fn read_failed(name: &str, error: std::io::Error) -> Self {
        Self {
            code: "READ_FAILED",
            message: format!("cannot read `{name}`: {error}"),
        }
    }

    /// The listed file is larger than the per-file bound, so it was not read.
    fn too_large(name: &str, size: u64, cap: u64) -> Self {
        Self {
            code: "TOO_LARGE",
            message: format!("`{name}` is {size} bytes, past the {cap}-byte per-file bound"),
        }
    }

    /// Reading the listed file would pass the batch's byte bound.
    fn budget_exhausted(name: &str, cap: u64) -> Self {
        Self {
            code: "BUDGET_EXHAUSTED",
            message: format!("reading `{name}` would pass the {cap}-byte batch bound"),
        }
    }
}

/// One picked folder: the handle the pick opened, the limits it fixed and the
/// files its last listing answered.
#[derive(Debug)]
pub struct Folder {
    root: OwnedFd,
    limits: Limits,
    /// Every file the last listing answered, with the identity and size `read`
    /// verifies before it returns bytes.
    answered: BTreeMap<String, Stat>,
    /// The files this listing's `read` has already charged, so a second read of
    /// the same file is not charged again.
    charged: BTreeSet<String>,
    /// The bytes this listing's reads have charged so far.
    total: u64,
}

impl Folder {
    /// Opens `path` as one selection.
    ///
    /// The pick itself is the user's choice, so its links are resolved once
    /// here; every descendant after that is reached without following one.
    pub fn open(path: &Path, limits: Limits) -> Result<Self, Failure> {
        let resolved = std::fs::canonicalize(path).map_err(|error| {
            Failure::not_a_directory(format!("cannot open the folder: {error}"))
        })?;
        let root = open(
            resolved.as_path(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| Failure::not_a_directory(format!("cannot open the folder: {error}")))?;
        Ok(Self {
            root,
            limits,
            answered: BTreeMap::new(),
            charged: BTreeSet::new(),
            total: 0,
        })
    }

    /// Walks the whole folder within the pick's limits and answers every entry.
    ///
    /// No body is read and no byte is charged here: the per-file and batch
    /// bounds are `read`'s, so a caller's name policy decides which files are
    /// worth reading before any of them is paid for.
    ///
    /// `stop` is polled before every entry: once it answers `true` the walk
    /// answers [`Failure::closed`] and the previous listing stays readable.
    /// A second complete call replaces what the first answered, so a name this
    /// listing no longer holds is no longer readable, and the batch's charge
    /// starts again.
    pub fn list(&mut self, stop: &(dyn Fn() -> bool + Sync)) -> Result<Listing, Failure> {
        let mut walk = Walk {
            limits: self.limits,
            entries: Vec::new(),
            stats: BTreeMap::new(),
        };
        let end = walk
            .directory(&self.root, "", 0, stop)
            .map_err(|error| Failure {
                code: "LIST_FAILED",
                message: format!("cannot list the folder: {error}"),
            })?;
        if end == WalkEnd::Cancelled {
            return Err(Failure::closed());
        }
        walk.entries
            .sort_unstable_by(|left, right| left.path.cmp(&right.path));
        self.answered = walk.stats;
        self.charged.clear();
        self.total = 0;
        Ok(Listing {
            entries: walk.entries,
            truncated: end == WalkEnd::Truncated,
        })
    }

    /// The bytes of one file the last listing answered.
    ///
    /// The name is a listed handle, never a path: an unseen, absolute or parent
    /// name is refused, and the entry is opened again without following a link
    /// from the handle the pick opened, with `O_NONBLOCK` so a name swapped for
    /// a FIFO cannot stall the call.
    ///
    /// The entry is refused unless it is still a regular file of the listed
    /// identity and size. That is metadata, not byte identity: a file rewritten
    /// in place to the same size is answered with its current bytes, and the
    /// caller that imports those bytes checks their content.
    ///
    /// The bounds are here, not in the listing: a file past the per-file bound
    /// answers `TOO_LARGE` and one whose bytes would pass the batch's bound
    /// answers `BUDGET_EXHAUSTED`, both before any allocation or read. Reading
    /// the same file again answers its bytes without charging twice.
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>, Failure> {
        if !is_entry_name(name) {
            return Err(Failure::invalid(
                "`read` takes one entry name `list` answered, never a path",
            ));
        }
        let Some(listed) = self.answered.get(name) else {
            return Err(Failure::not_listed(name));
        };
        let file = open_below(&self.root, name).map_err(|_| Failure::changed(name))?;
        let opened = fstat(&file).map_err(|_| Failure::changed(name))?;
        if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile
            || opened.st_dev != listed.st_dev
            || opened.st_ino != listed.st_ino
            || opened.st_size != listed.st_size
        {
            return Err(Failure::changed(name));
        }
        let size = u64::try_from(opened.st_size).unwrap_or(u64::MAX);
        let charged = self.charged.contains(name);
        if !charged {
            if size > self.limits.max_file_bytes {
                return Err(Failure::too_large(name, size, self.limits.max_file_bytes));
            }
            if self.total.saturating_add(size) > self.limits.max_total_bytes {
                return Err(Failure::budget_exhausted(name, self.limits.max_total_bytes));
            }
        }
        let length = usize::try_from(size).map_err(|_| Failure::changed(name))?;
        // Exactly the size the listing answered: one allocation, no growth.
        let mut bytes = vec![0_u8; length];
        File::from(file)
            .read_exact(&mut bytes)
            .map_err(|error| Failure::read_failed(name, error))?;
        if !charged {
            self.charged.insert(name.to_owned());
            self.total += size;
        }
        Ok(bytes)
    }
}

/// How one directory's walk ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WalkEnd {
    /// Every entry within the bounds was answered.
    Complete,
    /// The entry bound stopped the walk.
    Truncated,
    /// `stop` asked to stop.
    Cancelled,
}

/// One walk in progress: what it answered so far and the metadata `read` must
/// find again.
struct Walk {
    limits: Limits,
    entries: Vec<Entry>,
    stats: BTreeMap<String, Stat>,
}

impl Walk {
    /// Answers `dir`'s entries, `relative` being its path below the selection
    /// and `depth` its level.
    ///
    /// An error from the directory stream itself is the caller's to answer as
    /// an `unreadable` directory.
    fn directory(
        &mut self,
        dir: &OwnedFd,
        relative: &str,
        depth: u32,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> IoResult<WalkEnd> {
        if stop() {
            return Ok(WalkEnd::Cancelled);
        }
        let mut reader = Dir::read_from(dir)?;
        for item in reader.by_ref() {
            if stop() {
                return Ok(WalkEnd::Cancelled);
            }
            let item = item?;
            let raw = item.file_name().to_bytes();
            if raw == b"." || raw == b".." {
                continue;
            }
            let path = match std::str::from_utf8(raw) {
                Ok(name) => join(relative, name),
                Err(_) => {
                    // No UTF-8 name is no handle `read` can take, so it is
                    // listed as excluded under its lossy spelling.
                    let shown = String::from_utf8_lossy(raw);
                    if !self.exclude(join(relative, &shown), 0, Reason::NotUtf8) {
                        return Ok(WalkEnd::Truncated);
                    }
                    continue;
                }
            };
            let stat = match statat(dir, item.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => stat,
                Err(_) => {
                    if !self.exclude(path, 0, Reason::Unreadable) {
                        return Ok(WalkEnd::Truncated);
                    }
                    continue;
                }
            };
            let kind = FileType::from_raw_mode(stat.st_mode);
            if kind == FileType::Symlink {
                if !self.exclude(path, 0, Reason::Link) {
                    return Ok(WalkEnd::Truncated);
                }
                continue;
            }
            if kind == FileType::Directory {
                if depth + 1 >= self.limits.max_depth {
                    // Its contents would pass the bound: one entry stands for
                    // the whole subtree instead of walking it.
                    if !self.exclude(path, 0, Reason::Depth) {
                        return Ok(WalkEnd::Truncated);
                    }
                    continue;
                }
                let child = match openat(
                    dir,
                    item.file_name(),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                ) {
                    Ok(child) => child,
                    Err(_) => {
                        if !self.exclude(path, 0, Reason::Unreadable) {
                            return Ok(WalkEnd::Truncated);
                        }
                        continue;
                    }
                };
                // The handle must be the very directory that was stat'ed, or a
                // swap went in between and nothing below it is this listing's.
                let same = fstat(&child)
                    .map(|opened| opened.st_dev == stat.st_dev && opened.st_ino == stat.st_ino)
                    .unwrap_or(false);
                if !same {
                    if !self.exclude(path, 0, Reason::Unreadable) {
                        return Ok(WalkEnd::Truncated);
                    }
                    continue;
                }
                let end = match self.directory(&child, &path, depth + 1, stop) {
                    Ok(end) => end,
                    Err(_) => {
                        // The directory could not be read after it opened:
                        // answering nothing would hide a whole subtree.
                        if !self.exclude(path, 0, Reason::Unreadable) {
                            return Ok(WalkEnd::Truncated);
                        }
                        continue;
                    }
                };
                if end != WalkEnd::Complete {
                    return Ok(end);
                }
                // The name must still resolve to the directory that was read:
                // one removed or replaced while it was read would otherwise
                // answer an empty or partial subtree as if it were whole.
                let still = statat(dir, item.file_name(), AtFlags::SYMLINK_NOFOLLOW)
                    .map(|now| now.st_dev == stat.st_dev && now.st_ino == stat.st_ino)
                    .unwrap_or(false);
                if !still && !self.exclude(path, 0, Reason::Unreadable) {
                    return Ok(WalkEnd::Truncated);
                }
                continue;
            }
            if kind != FileType::RegularFile {
                if !self.exclude(path, 0, Reason::NotFile) {
                    return Ok(WalkEnd::Truncated);
                }
                continue;
            }
            // Every file reached here is within the depth bound: the walk only
            // descends into a directory whose contents are. Its size is
            // answered, and `read` decides what that size may cost.
            let size = u64::try_from(stat.st_size).unwrap_or(u64::MAX);
            if !self.include(path, size, stat) {
                return Ok(WalkEnd::Truncated);
            }
        }
        Ok(WalkEnd::Complete)
    }

    /// Answers `path` as an excluded entry; `false` once the bound stopped the walk.
    fn exclude(&mut self, path: String, bytes: u64, reason: Reason) -> bool {
        self.push(Entry {
            path,
            bytes,
            reason: Some(reason),
        })
    }

    /// Answers `path` as a file; `read` applies the bounds when it is asked for.
    fn include(&mut self, path: String, bytes: u64, stat: Stat) -> bool {
        if !self.push(Entry {
            path: path.clone(),
            bytes,
            reason: None,
        }) {
            return false;
        }
        self.stats.insert(path, stat);
        true
    }

    /// Adds one entry, or the one entry-bound marker that ends the walk.
    fn push(&mut self, entry: Entry) -> bool {
        if self.entries.len() >= self.limits.max_entries {
            self.entries.push(Entry {
                path: entry.path,
                bytes: 0,
                reason: Some(Reason::Entries),
            });
            return false;
        }
        self.entries.push(entry);
        true
    }
}

/// Whether `name` is one entry name a listing could have answered: a relative
/// path of ordinary components, never absolute, never `.` or `..`.
fn is_entry_name(name: &str) -> bool {
    if name.is_empty() || name.contains('\0') {
        return false;
    }
    Path::new(name)
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
}

/// `relative` and `name` as one `/`-separated path below the selection.
fn join(relative: &str, name: &str) -> String {
    if relative.is_empty() {
        name.to_owned()
    } else {
        format!("{relative}/{name}")
    }
}

/// Opens `name`'s file from `root`, one component at a time without following
/// a link, and refuses anything that is not a directory on the way.
///
/// The last component is opened `O_NONBLOCK`: a name swapped for a FIFO
/// opens at once and is then refused as no regular file, instead of
/// waiting for a writer that never comes.
fn open_below(root: &OwnedFd, name: &str) -> IoResult<OwnedFd> {
    let mut current = root.try_clone()?;
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        let last = parts.peek().is_none();
        let mut flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        if last {
            flags |= OFlags::NONBLOCK;
        } else {
            flags |= OFlags::DIRECTORY;
        }
        let component = CString::new(part)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        current = openat(current.as_fd(), component.as_c_str(), flags, Mode::empty())?;
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;

    /// Limits wide enough for a case that tests one bound on its own.
    fn limits() -> Limits {
        Limits::new(None, None, None, None).expect("the defaults are within the caps")
    }

    /// A walk that is never asked to stop.
    fn keep_going() -> impl Fn() -> bool + Sync {
        || false
    }

    fn folder(dir: &TempDir) -> Folder {
        Folder::open(dir.path(), limits()).expect("the temporary folder opens")
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("the parent makes");
        }
        fs::write(path, bytes).expect("the fixture writes");
    }

    fn entry_of<'a>(listing: &'a Listing, path: &str) -> &'a Entry {
        listing
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("no entry `{path}` in {:?}", listing.entries))
    }

    fn reason(listing: &Listing, path: &str) -> Option<Reason> {
        listing
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("no entry `{path}` in {:?}", listing.entries))
            .reason
    }

    #[test]
    fn a_link_is_excluded_and_never_read() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "kept.md", b"kept");
        write(dir.path(), "real/inside.md", b"inside");
        symlink(dir.path().join("real"), dir.path().join("folder-link")).expect("a folder link");
        symlink(dir.path().join("kept.md"), dir.path().join("file-link.md")).expect("a file link");

        let mut source = folder(&dir);
        let listing = source.list(&keep_going()).expect("the listing answers");
        assert_eq!(reason(&listing, "folder-link"), Some(Reason::Link));
        assert_eq!(reason(&listing, "file-link.md"), Some(Reason::Link));
        assert!(listing
            .entries
            .iter()
            .all(|entry| !entry.path.starts_with("folder-link/")));
        assert_eq!(reason(&listing, "real/inside.md"), None);

        let failure = source.read("folder-link").expect_err("a link is no entry");
        assert_eq!(failure.code, "ENTRY_NOT_LISTED");
        let failure = source.read("file-link.md").expect_err("a link is no entry");
        assert_eq!(failure.code, "ENTRY_NOT_LISTED");
    }

    #[test]
    fn a_parent_segment_and_an_absolute_name_are_refused() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "kept.md", b"kept");
        let mut source = folder(&dir);
        source.list(&keep_going()).expect("the listing answers");

        for name in [
            "../kept.md",
            "/etc/passwd",
            "a/../../kept.md",
            ".",
            "..",
            "",
        ] {
            let failure = source
                .read(name)
                .expect_err("only one entry name is accepted");
            assert_eq!(failure.code, "INVALID_INPUT", "`{name}`");
        }
    }

    #[test]
    fn the_depth_bound_excludes_a_directory_once() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "top.md", b"top");
        write(dir.path(), "one/deep.md", b"deep");
        write(dir.path(), "one/two/deeper.md", b"deeper");

        let mut flat = Folder::open(
            dir.path(),
            Limits::new(Some(1), None, None, None).expect("depth 1 is within the cap"),
        )
        .expect("the folder opens");
        let listing = flat.list(&keep_going()).expect("the listing answers");
        assert_eq!(reason(&listing, "top.md"), None);
        assert_eq!(reason(&listing, "one"), Some(Reason::Depth));
        assert!(listing
            .entries
            .iter()
            .all(|entry| !entry.path.starts_with("one/")));

        let mut two = Folder::open(
            dir.path(),
            Limits::new(Some(2), None, None, None).expect("depth 2 is within the cap"),
        )
        .expect("the folder opens");
        let listing = two.list(&keep_going()).expect("the listing answers");
        assert_eq!(reason(&listing, "one/deep.md"), None);
        assert_eq!(reason(&listing, "one/two"), Some(Reason::Depth));
        assert!(listing
            .entries
            .iter()
            .all(|entry| !entry.path.starts_with("one/two/")));
    }

    #[test]
    fn the_per_file_bound_refuses_at_read_and_lists_every_file() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "big.md", &[b'x'; 10]);
        write(dir.path(), "third.md", b"12345");
        write(dir.path(), "small.md", b"1234");

        let mut source = Folder::open(
            dir.path(),
            Limits::new(None, None, Some(4), None).expect("4 bytes is within the cap"),
        )
        .expect("the folder opens");
        let listing = source.list(&keep_going()).expect("the listing answers");
        // The listing gates no size: the caller's name policy decides first.
        assert_eq!(reason(&listing, "big.md"), None);
        assert_eq!(reason(&listing, "third.md"), None);
        assert_eq!(reason(&listing, "small.md"), None);
        assert_eq!(entry_of(&listing, "big.md").bytes, 10);
        assert_eq!(source.read("big.md").unwrap_err().code, "TOO_LARGE");
        assert_eq!(source.read("third.md").unwrap_err().code, "TOO_LARGE");
        assert_eq!(
            source.read("small.md").expect("the small file reads"),
            b"1234".as_slice()
        );
    }

    #[test]
    fn the_batch_bound_is_charged_by_reads_in_their_order() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "a.md", &[b'a'; 10]);
        write(dir.path(), "b.md", &[b'b'; 10]);

        let mut source = Folder::open(
            dir.path(),
            Limits::new(None, None, None, Some(15)).expect("15 bytes is within the cap"),
        )
        .expect("the folder opens");
        let listing = source.list(&keep_going()).expect("the listing answers");
        assert_eq!(reason(&listing, "a.md"), None);
        assert_eq!(reason(&listing, "b.md"), None);

        assert_eq!(
            source.read("a.md").expect("the first read fits"),
            [b'a'; 10].as_slice()
        );
        assert_eq!(source.read("b.md").unwrap_err().code, "BUDGET_EXHAUSTED");
        // The same file again is already charged: it answers without a second charge.
        assert_eq!(
            source.read("a.md").expect("the charged file reads again"),
            [b'a'; 10].as_slice()
        );
        assert_eq!(source.read("b.md").unwrap_err().code, "BUDGET_EXHAUSTED");
    }

    #[test]
    fn the_entry_bound_stops_the_walk_and_marks_it_truncated() {
        let dir = TempDir::new().expect("a temporary folder");
        for name in ["a.md", "b.md", "c.md", "d.md"] {
            write(dir.path(), name, b"x");
        }

        let mut source = Folder::open(
            dir.path(),
            Limits::new(None, Some(2), None, None).expect("2 entries is within the cap"),
        )
        .expect("the folder opens");
        let listing = source.list(&keep_going()).expect("the listing answers");
        assert!(listing.truncated);
        assert_eq!(listing.entries.len(), 3, "{:?}", listing.entries);
        assert_eq!(
            listing
                .entries
                .iter()
                .filter(|entry| entry.reason == Some(Reason::Entries))
                .count(),
            1
        );
    }

    #[test]
    fn a_multibyte_name_and_content_round_trip() {
        let dir = TempDir::new().expect("a temporary folder");
        let content = "白湖科考站 · 十月观测\n第二行".as_bytes();
        write(dir.path(), "笔记/白湖 观测.md", content);

        let mut source = folder(&dir);
        let listing = source.list(&keep_going()).expect("the listing answers");
        let name = "笔记/白湖 观测.md";
        assert_eq!(reason(&listing, name), None);

        let bytes = source.read(name).expect("the listed file reads");
        assert_eq!(bytes, content);
    }

    #[test]
    fn a_read_of_a_name_the_listing_did_not_answer_is_refused() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "kept.md", b"kept");
        let mut source = folder(&dir);
        source.list(&keep_going()).expect("the listing answers");

        let failure = source
            .read("ghost.md")
            .expect_err("an unseen name is refused");
        assert_eq!(failure.code, "ENTRY_NOT_LISTED");
    }

    #[test]
    fn a_component_swapped_for_a_link_before_the_read_is_refused() {
        let dir = TempDir::new().expect("a temporary folder");
        let elsewhere = TempDir::new().expect("a second temporary folder");
        write(dir.path(), "docs/kept.md", b"the picked folder's bytes");
        write(elsewhere.path(), "kept.md", b"out-of-scope bytes");

        let mut source = folder(&dir);
        let listing = source.list(&keep_going()).expect("the listing answers");
        assert_eq!(reason(&listing, "docs/kept.md"), None);
        assert_eq!(
            source
                .read("docs/kept.md")
                .expect("it reads before the swap"),
            b"the picked folder's bytes".as_slice()
        );

        // Swap the parent for a link to a folder that holds the same name, then
        // swap the file itself for a link: neither may answer the first bytes.
        fs::rename(dir.path().join("docs"), dir.path().join("docs-away"))
            .expect("the folder moves");
        symlink(elsewhere.path(), dir.path().join("docs")).expect("a folder link");
        let failure = source
            .read("docs/kept.md")
            .expect_err("a swapped component is refused");
        assert_eq!(failure.code, "ENTRY_CHANGED");

        fs::remove_file(dir.path().join("docs")).expect("the link goes");
        fs::rename(dir.path().join("docs-away"), dir.path().join("docs"))
            .expect("the folder returns");
        let replacement = elsewhere.path().join("kept.md");
        fs::remove_file(dir.path().join("docs/kept.md")).expect("the file goes");
        symlink(&replacement, dir.path().join("docs/kept.md")).expect("a file link");
        let failure = source
            .read("docs/kept.md")
            .expect_err("a swapped file is refused");
        assert_eq!(failure.code, "ENTRY_CHANGED");
    }

    #[test]
    fn a_file_rewritten_to_another_size_is_refused_on_its_metadata() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "kept.md", b"first");
        let mut source = folder(&dir);
        source.list(&keep_going()).expect("the listing answers");

        write(dir.path(), "kept.md", b"second, longer");
        let failure = source
            .read("kept.md")
            .expect_err("the listing's size no longer holds");
        assert_eq!(failure.code, "ENTRY_CHANGED");
    }

    #[test]
    fn a_listing_told_to_stop_answers_closed_and_keeps_the_last_one() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "a.md", b"a");
        write(dir.path(), "b.md", b"b");
        let mut source = folder(&dir);
        source
            .list(&keep_going())
            .expect("the first listing answers");

        let polls = std::sync::atomic::AtomicUsize::new(0);
        let stop = || polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1;
        let failure = source
            .list(&stop)
            .expect_err("a stopped walk answers closed");
        assert_eq!(failure.code, "HANDLE_CLOSED");
        assert_eq!(
            source.read("a.md").expect("the first listing still holds"),
            b"a".as_slice()
        );
    }

    #[test]
    fn a_name_swapped_for_a_fifo_is_refused_without_waiting() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "kept.md", b"kept");
        let mut source = folder(&dir);
        source.list(&keep_going()).expect("the listing answers");

        // `O_NONBLOCK` on the last component is what keeps this open from
        // waiting for a writer that never comes; the kind check refuses it.
        std::fs::remove_file(dir.path().join("kept.md")).expect("the file goes");
        let made = std::process::Command::new("mkfifo")
            .arg(dir.path().join("kept.md"))
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "mkfifo failed");
        let failure = source
            .read("kept.md")
            .expect_err("a fifo is no regular file");
        assert_eq!(failure.code, "ENTRY_CHANGED");
    }

    #[test]
    fn a_same_size_rewrite_is_served_with_the_current_bytes() {
        // The listing's check is identity and size, never the bytes: a rewrite
        // that keeps both is answered with the current content, so the preview
        // that imports these bytes owns checking them.
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "kept.md", b"first");
        let mut source = folder(&dir);
        source.list(&keep_going()).expect("the listing answers");

        write(dir.path(), "kept.md", b"other");
        assert_eq!(
            source.read("kept.md").expect("the listed file reads"),
            b"other".as_slice()
        );
    }

    #[test]
    fn a_socket_is_not_a_file() {
        let dir = TempDir::new().expect("a temporary folder");
        let _socket = std::os::unix::net::UnixListener::bind(dir.path().join("feed.sock"))
            .expect("the socket binds");
        let mut source = folder(&dir);
        let listing = source.list(&keep_going()).expect("the listing answers");
        assert_eq!(reason(&listing, "feed.sock"), Some(Reason::NotFile));
        let failure = source
            .read("feed.sock")
            .expect_err("a socket is no file to read");
        assert_eq!(failure.code, "ENTRY_NOT_LISTED");
    }

    #[test]
    fn a_name_that_is_no_utf8_is_excluded() {
        use std::os::unix::ffi::OsStrExt;

        let dir = TempDir::new().expect("a temporary folder");
        let name = std::ffi::OsStr::from_bytes(b"bad-\xff.md");
        if let Err(error) = std::fs::write(dir.path().join(name), b"bytes") {
            // APFS and HFS+ refuse a name that is no UTF-8, so this branch is
            // reachable on a volume that allows one (the Linux lanes), not here.
            eprintln!("skipped: this filesystem refuses a non-UTF-8 name: {error}");
            return;
        }

        let mut source = folder(&dir);
        let listing = source.list(&keep_going()).expect("the listing answers");
        let entry = listing
            .entries
            .iter()
            .find(|entry| entry.reason == Some(Reason::NotUtf8))
            .expect("the invalid name is listed");
        assert_eq!(entry.path, "bad-\u{fffd}.md");
        let failure = source
            .read(&entry.path)
            .expect_err("a lossy spelling is no handle");
        assert_eq!(failure.code, "ENTRY_NOT_LISTED");
    }

    #[test]
    fn an_unreadable_directory_is_answered_not_silently_skipped() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "open/kept.md", b"kept");
        write(dir.path(), "shut/hidden.md", b"hidden");
        let shut = dir.path().join("shut");
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000))
            .expect("the folder closes");

        let mut source = folder(&dir);
        let listing = source.list(&keep_going()).expect("the listing answers");
        assert_eq!(reason(&listing, "shut"), Some(Reason::Unreadable));
        assert!(listing
            .entries
            .iter()
            .all(|entry| !entry.path.starts_with("shut/")));
        assert_eq!(reason(&listing, "open/kept.md"), None);

        // The temporary folder is removed by its own drop.
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o700))
            .expect("the folder opens again");
    }

    #[test]
    fn a_directory_that_vanished_is_marked_not_answered_empty() {
        let dir = TempDir::new().expect("a temporary folder");
        std::fs::create_dir(dir.path().join("gone")).expect("the folder makes");
        let gone = dir.path().join("gone");
        let mut source = folder(&dir);

        // The walk polls before every entry, so the second poll happens inside
        // `gone` with its handle already open: removing it there is the exact
        // window in which an empty answer would be a lie.
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let stop = || {
            if polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                std::fs::remove_dir(&gone).expect("the empty folder goes");
            }
            false
        };
        let listing = source.list(&stop).expect("the listing answers");
        assert_eq!(reason(&listing, "gone"), Some(Reason::Unreadable));
        assert!(listing
            .entries
            .iter()
            .all(|entry| !entry.path.starts_with("gone/")));
    }

    #[test]
    fn a_second_listing_answers_the_same_entries() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "a.md", b"a");
        write(dir.path(), "b.md", b"b");
        write(dir.path(), "sub/c.md", b"c");
        let mut source = folder(&dir);

        let first = source
            .list(&keep_going())
            .expect("the first listing answers");
        let second = source
            .list(&keep_going())
            .expect("the second listing answers");
        assert_eq!(first, second);
        assert!(!second.entries.is_empty());
        assert_eq!(
            source.read("sub/c.md").expect("the second listing reads"),
            b"c".as_slice()
        );
    }

    #[test]
    fn a_file_nobody_reads_never_charges_the_notes_their_budget() {
        let dir = TempDir::new().expect("a temporary folder");
        write(dir.path(), "IMG_0001.jpg", &[b'p'; 100]);
        write(dir.path(), "IMG_0002.jpg", b"jpeg");
        write(dir.path(), "map.pdf", b"%PDF");
        write(dir.path(), "note-a.md", b"# Markdown");
        write(dir.path(), "note-b.txt", b"plain text");
        write(dir.path(), "tail.txt", b"x");

        let mut source = Folder::open(
            dir.path(),
            Limits::new(None, None, None, Some(20)).expect("the two notes fit exactly"),
        )
        .expect("the folder opens");
        let listing = source.list(&keep_going()).expect("the listing answers");
        let paths = listing.entries.iter().map(|entry| entry.path.as_str());
        assert!(paths.eq([
            "IMG_0001.jpg",
            "IMG_0002.jpg",
            "map.pdf",
            "note-a.md",
            "note-b.txt",
            "tail.txt",
        ]));
        assert!(listing.entries.iter().all(|entry| entry.reason.is_none()));

        // A refused body is not charged either: the notes still fit after it.
        assert_eq!(
            source.read("IMG_0001.jpg").unwrap_err().code,
            "BUDGET_EXHAUSTED"
        );
        assert_eq!(
            source.read("note-a.md").expect("the first note reads"),
            b"# Markdown"
        );
        assert_eq!(
            source.read("note-b.txt").expect("the second note reads"),
            b"plain text"
        );
        assert_eq!(
            source.read("tail.txt").unwrap_err().code,
            "BUDGET_EXHAUSTED"
        );

        // The module charges actual reads, even if the caller chooses a photo.
        source.list(&keep_going()).expect("a fresh listing");
        assert_eq!(source.read("IMG_0002.jpg").unwrap(), b"jpeg");
        assert_eq!(source.read("note-a.md").unwrap(), b"# Markdown");
        assert_eq!(
            source.read("note-b.txt").unwrap_err().code,
            "BUDGET_EXHAUSTED"
        );
    }

    #[test]
    fn limits_past_the_caps_are_refused_and_defaults_hold() {
        let defaults = Limits::new(None, None, None, None).expect("the defaults hold");
        assert_eq!(defaults.max_entries, 2_000);
        assert!(defaults.max_depth <= MAX_DEPTH);

        for failure in [
            Limits::new(Some(u64::from(MAX_DEPTH) + 1), None, None, None),
            Limits::new(None, Some(MAX_ENTRIES + 1), None, None),
            Limits::new(None, None, Some(MAX_FILE_BYTES + 1), None),
            Limits::new(None, None, None, Some(MAX_TOTAL_BYTES + 1)),
            Limits::new(Some(0), None, None, None),
        ] {
            assert_eq!(failure.expect_err("past the cap").code, "INVALID_INPUT");
        }
    }
}
