//! The single-instance lock: one daemon per authority root per host.
//!
//! The authority root is a directory — `<store_path>` itself, holding `lock`, the host's memory
//! database and one directory per tenant (`tenant-authority.md` §1.5). The lock is an exclusive
//! advisory lock on `<canonical root>/lock`, taken before anything under the root is opened, so a
//! second instance is refused without running a migration. It names the root's one canonical path,
//! so every way of reaching that root answers the same lock.
//!
//! A host database under the root is refused when it has more than one name. SQLite's write-ahead
//! log is named for the file it belongs to, not for its inode, so a second hard link would open the
//! same bytes under a different `-wal` and miss committed but uncheckpointed pages. The root itself
//! needs no such check: a directory always links to itself and to its parent, and a second hard link
//! to it cannot be created on unix. Each tenant leaf is judged by its `(device, inode)` in
//! [`mindcore_sqlite::TenantAuthorities`].

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

use crate::DaemonError;

/// The held lock. Dropping it releases the lock and leaves the file in place.
#[derive(Debug)]
pub struct StoreLock {
    /// Held only for the lock it carries; the guard keeps it open for its whole life.
    _file: File,
}

/// The guard is `Send`, so `main` may move it into the serving phase.
const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<StoreLock>();
};

impl StoreLock {
    /// Takes the lock for the store at `store_path`, which MUST already be
    /// [`canonical_store_path`]'s answer, or answers [`DaemonError::LockHeld`].
    ///
    /// The caller resolves once and hands the same path to `MindStore::open`, so the lock, the
    /// database and its sidecars all name one file: resolving again here would reopen the door a
    /// re-pointed symlink could walk through between the two calls. A store this run is about to
    /// create is created here first, empty. This runs before `MindStore::open`, so a losing instance
    /// never opens or migrates the store. A store reachable under more than one name is refused.
    pub fn acquire(store_path: &Path) -> Result<Self, DaemonError> {
        Self::acquire_with(store_path, || {})
    }

    /// [`acquire`](Self::acquire) with the probe hook the first-start race test needs.
    ///
    /// `between_check_and_create` runs inside the root-creation step, after the absence check and
    /// before `create_dir` — the exact window a competing start wins in. It is the same acquisition
    /// body either way; the production entry passes a no-op, so no second implementation exists.
    fn acquire_with(
        store_path: &Path,
        between_check_and_create: impl FnOnce(),
    ) -> Result<Self, DaemonError> {
        create_root_with(store_path, between_check_and_create)?;
        refuse_second_name(&host_database(store_path))?;
        let path = lock_path(store_path);
        let mut open = OpenOptions::new();
        open.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600);
        }
        let file = open
            .open(&path)
            .map_err(|error| DaemonError::Store(format!("{}: {error}", path.display())))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(DaemonError::LockHeld(store_path.to_path_buf())),
            Err(TryLockError::Error(error)) => {
                Err(DaemonError::Store(format!("{}: {error}", path.display())))
            }
        }
    }
}

/// Creates the authority root when it is absent, owner-only, holding nothing yet.
///
/// A root that exists as anything but a directory is a start failure naming the path: a file at
/// that name cannot hold the tenants' directories, and every later open would fail after the lock
/// was already taken.
/// The root-creation step, with the probe hook [`StoreLock::acquire_with`] exposes. Production
/// passes a no-op, so the acquisition body is one function for the daemon and the race test.
fn create_root_with(
    root: &Path,
    between_check_and_create: impl FnOnce(),
) -> Result<(), DaemonError> {
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.is_dir() => return Ok(()),
        Ok(_) => {
            return Err(DaemonError::Config(format!(
                "store_path {}: not a directory; the authority root holds the host database and \
                 one directory per tenant",
                root.display()
            )))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(DaemonError::Store(format!("{}: {error}", root.display()))),
    }
    // A competing first start may create the root in this window. That is not a failure: both
    // callers must reach the advisory lock and let it pick the winner, so an `AlreadyExists` that
    // now names a directory is success. Anything else there is the refusal below.
    between_check_and_create();
    match std::fs::create_dir(root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let now_a_directory = std::fs::symlink_metadata(root)
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false);
            if !now_a_directory {
                return Err(DaemonError::Config(format!(
                    "store_path {}: not a directory; the authority root holds the host database \
                     and one directory per tenant",
                    root.display()
                )));
            }
        }
        Err(error) => return Err(DaemonError::Store(format!("{}: {error}", root.display()))),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| DaemonError::Store(format!("{}: {error}", root.display())))?;
    }
    Ok(())
}

/// Refuses a database reachable under more than one name.
///
/// A hard link is another name for the same bytes, and SQLite's `-wal` and `-shm` files are named
/// for the path rather than the inode: a second link would write its own log beside itself and a
/// restart through either name could miss the other's committed pages. One name is the contract, so
/// the second is a start failure, not a narrower kind of support. An absent database has no name to
/// count yet; its open creates it under this one.
fn refuse_second_name(database: &Path) -> Result<(), DaemonError> {
    use std::os::unix::fs::MetadataExt;

    // A link to a single-link regular file keeps `nlink() == 1`, so the count alone would let two
    // roots name one database and hold two different locks. The leaf is judged by its own type
    // first: the host database is a regular file created under this root, never a symlink.
    match std::fs::symlink_metadata(database) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(DaemonError::Config(format!(
                "store_path {}: the host database is a symbolic link; it must be a regular file \
                 under the authority root",
                database.display()
            )))
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(DaemonError::Config(format!(
                "store_path {}: the host database is not a regular file",
                database.display()
            )))
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(DaemonError::Store(format!(
                "{}: {error}",
                database.display()
            )))
        }
    }

    let links = match std::fs::metadata(database) {
        Ok(metadata) => metadata.nlink(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(DaemonError::Store(format!(
                "{}: {error}",
                database.display()
            )))
        }
    };
    if links > 1 {
        return Err(DaemonError::Config(format!(
            "store_path {}: {links} hard links; a database must have exactly one name",
            database.display()
        )));
    }
    Ok(())
}

/// `<canonical root>/lock` — the one lock file a root answers.
fn lock_path(root: &Path) -> PathBuf {
    root.join(LOCK_FILE)
}

/// The lock file's name under the authority root.
const LOCK_FILE: &str = "lock";

/// `store_path`'s canonical spelling — the one path SQLite and its sidecars are named after.
///
/// The lock is taken on this path, and the store must be opened on it too: a store reachable under
/// two names would otherwise get two write-ahead logs.
pub fn canonical_store_path(store_path: &Path) -> Result<PathBuf, DaemonError> {
    resolve(store_path)
}

/// The host's memory database under the authority root.
///
/// The host's own Mind registry lives in the root rather than in a tenant: it is the store a host
/// writes before a peer is admitted, and it holds no tenant's knowledge rows.
pub fn host_database(root: &Path) -> PathBuf {
    root.join(HOST_DATABASE)
}

/// The host memory database's name under the authority root.
const HOST_DATABASE: &str = "host.sqlite3";

/// How many alias hops a store path may take. A chain longer than this is refused rather than
/// walked, so a symlink loop cannot spin here.
const MAX_ALIAS_HOPS: usize = 16;

/// The database's canonical path: the one spelling SQLite and its sidecars are named after.
///
/// `canonicalize` answers it whenever the store exists. Otherwise the final component may itself
/// be a symlink to a database that does not exist yet, so the link is followed by hand: the literal
/// name is precisely what an alias defeats, and a dangling alias of a first-created store must land
/// on the target's name and therefore the target's lock.
fn resolve(store_path: &Path) -> Result<PathBuf, DaemonError> {
    let unresolvable = |cause: std::io::Error| {
        DaemonError::Config(format!("store_path {}: {cause}", store_path.display()))
    };
    let mut path = store_path.to_path_buf();
    for _ in 0..MAX_ALIAS_HOPS {
        if let Ok(real) = std::fs::canonicalize(&path) {
            return Ok(real);
        }
        let name = path
            .file_name()
            .ok_or_else(|| {
                DaemonError::Config(format!(
                    "store_path {}: names no file to lock",
                    store_path.display()
                ))
            })?
            .to_owned();
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let resolved = std::fs::canonicalize(parent).map_err(unresolvable)?;
        let candidate = resolved.join(&name);
        let Ok(metadata) = std::fs::symlink_metadata(&candidate) else {
            return Ok(candidate);
        };
        if !metadata.is_symlink() {
            return Ok(candidate);
        }
        let target = std::fs::read_link(&candidate).map_err(unresolvable)?;
        path = if target.is_absolute() {
            target
        } else {
            resolved.join(target)
        };
    }
    Err(DaemonError::Config(format!(
        "store_path {}: more than {MAX_ALIAS_HOPS} symlink hops",
        store_path.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The temp dir with its own spelling resolved, so comparisons are about lock names and not
    /// about `/var` versus `/private/var`.
    fn resolved(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).expect("resolved path")
    }

    /// The lock path a root's canonical name answers, without creating anything.
    fn lock_file_for(root: &Path) -> PathBuf {
        lock_path(&canonical_store_path(root).expect("the root's canonical path"))
    }

    /// The lock for `root`, resolved once exactly as `main` does it.
    fn acquire(root: &Path) -> Result<StoreLock, DaemonError> {
        let store_path = canonical_store_path(root)?;
        StoreLock::acquire(&store_path)
    }

    /// A held lock answers `LockHeld` naming the root's canonical path.
    fn assert_held(error: &DaemonError, locked: &Path) {
        let canonical = resolved(locked);
        assert!(
            matches!(error, DaemonError::LockHeld(path) if path == &canonical),
            "a held lock is LockHeld naming {canonical:?}: {error:?}"
        );
        assert_eq!(error.exit_code(), 2);
    }

    /// A root's bytes that no attempt may disturb.
    const BYTES: &[u8] = b"root bytes";

    #[test]
    fn a_second_acquire_is_refused_until_the_first_guard_drops() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");

        let first = acquire(&root).expect("first acquire");
        let error = acquire(&root).expect_err("second acquire");
        assert_held(&error, &root);

        drop(first);
        acquire(&root).expect("acquire after the guard dropped");
    }

    /// The root this daemon creates is owner-only whatever the umask is: it holds the host's
    /// database and every tenant's rows. An existing root keeps its own mode.
    #[test]
    fn a_created_root_is_owner_only_and_an_existing_one_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");
        acquire(&root).expect("acquire a root that does not exist");
        let mode = std::fs::metadata(&root)
            .expect("stat the created root")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o700,
            "the created root is {mode:04o}, not owner-only"
        );

        let existing = dir.path().join("existing");
        std::fs::create_dir(&existing).expect("create the root");
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o750))
            .expect("give it its own mode");
        acquire(&existing).expect("acquire an existing root");
        let kept = std::fs::metadata(&existing)
            .expect("stat the existing root")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(kept, 0o750, "an existing root keeps {kept:04o}");
    }

    /// The lock file this daemon creates is owner-only, like the root it names; an existing lock
    /// keeps its own mode.
    #[test]
    fn a_created_lock_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");
        let guard = acquire(&root).expect("acquire");
        let lock = lock_file_for(&root);
        let mode = std::fs::metadata(&lock)
            .expect("stat the lock")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the lock is {mode:04o}, not owner-only");

        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o640))
            .expect("give it its own mode");
        drop(guard);
        acquire(&root).expect("reacquire");
        let kept = std::fs::metadata(&lock)
            .expect("stat the lock")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(kept, 0o640, "an existing lock keeps {kept:04o}");
    }

    /// The lock is `lock` inside the root, not a sibling of it and not the host database.
    #[test]
    fn the_lock_is_a_file_inside_the_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");

        let lock = lock_file_for(&root);
        assert_eq!(
            lock.file_name().and_then(|name| name.to_str()),
            Some("lock"),
            "the lock is named for the root's one name: {}",
            lock.display()
        );
        assert_eq!(
            lock.parent(),
            Some(resolved(dir.path()).join("mind").as_path()),
            "the lock sits inside the canonical root: {}",
            lock.display()
        );

        let first = StoreLock::acquire(&root).expect("acquire");
        assert!(lock.exists(), "the lock file exists while held");
        assert!(!root.join("mind.lock").exists(), "no sibling lock");
        drop(first);
        assert!(lock.exists(), "the lock outlives the guard");
    }

    /// The root holds the host's database and the tenants' directories, so it must be a directory.
    /// A regular file at that name is a config fault naming the path, and it survives untouched.
    #[test]
    fn a_file_at_the_root_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");
        std::fs::write(&root, BYTES).expect("a file at the root's name");

        let error = acquire(&root).expect_err("a file is not a root");
        assert!(
            matches!(&error, DaemonError::Config(message) if message.contains("not a directory")),
            "the refusal names the type: {error:?}"
        );
        assert_eq!(
            std::fs::read(&root).expect("read"),
            BYTES,
            "the file stands"
        );
    }

    /// A fresh root holds nothing but the lock when the lock step returns; the host database is
    /// opened under it by the serving phase.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_fresh_root_holds_only_its_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");

        let first = acquire(&root).expect("acquire a root that does not exist");
        let mut entries: Vec<String> = std::fs::read_dir(&root)
            .expect("read the root")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        entries.sort();
        assert_eq!(entries, vec!["lock".to_string()], "the root holds its lock");

        let database = host_database(&root);
        assert_eq!(
            database,
            root.join("host.sqlite3"),
            "the host database is a file inside the root, not the root itself"
        );
        let opened = mindcore_sqlite::MindStore::open(&database).await;
        assert!(
            opened.is_ok(),
            "the held lock does not starve the host database: {:?}",
            opened.err()
        );
        opened.expect("opened").close().await;

        let error = acquire(&root).expect_err("second acquire");
        assert_held(&error, &root);
        drop(first);
        acquire(&root).expect("acquire after the guard dropped");
    }

    /// A root reached through a symlink is the same directory entry, so it is the same lock.
    #[cfg(unix)]
    #[test]
    fn an_alias_reaches_the_same_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");
        std::fs::create_dir(&root).expect("create the root");
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&root, &alias).expect("symlink");

        assert_eq!(lock_file_for(&root), lock_file_for(&alias));

        let first = acquire(&root).expect("acquire through the real name");
        let error = acquire(&alias).expect_err("acquire through the alias");
        assert_held(&error, &root);

        drop(first);
        acquire(&alias).expect("the alias acquires once the guard drops");
    }

    /// A dangling alias of a root that does not exist yet: acquiring through the alias lands on the
    /// target's name, so the target answers the same lock.
    #[cfg(unix)]
    #[test]
    fn a_dangling_alias_locks_the_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let resolved_dir = resolved(dir.path());
        let root = dir.path().join("mind");
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&root, &alias).expect("dangling symlink");
        assert!(!root.exists(), "the target does not exist yet");

        let first = acquire(&alias).expect("acquire the dangling alias");
        assert!(root.exists(), "the alias created the target");

        let expected = resolved_dir.join("mind").join("lock");
        assert!(
            expected.exists(),
            "the alias locked the target's canonical name: {}",
            expected.display()
        );

        let error = acquire(&root).expect_err("acquire the target");
        assert_held(&error, &root);

        drop(first);
        acquire(&root).expect("acquire after the guard dropped");
    }

    /// A host database with a second name is refused: the link count is the inode's, not the
    /// directory entry's, so a link in the same directory trips it too.
    #[cfg(unix)]
    #[test]
    fn a_host_database_hard_link_in_the_same_directory_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");
        std::fs::create_dir(&root).expect("create the root");
        let database = host_database(&root);
        std::fs::write(&database, BYTES).expect("create the host database");
        std::fs::hard_link(&database, dir.path().join("hard.sqlite3")).expect("hard link");

        let error = StoreLock::acquire(&root).expect_err("a linked database is refused");
        assert!(
            matches!(&error, DaemonError::Config(message)
                if message.contains("hard links") && message.contains("exactly one name")),
            "the refusal names the link count: {error:?}"
        );
        assert_eq!(std::fs::read(&database).expect("read"), BYTES);
    }

    /// The cross-directory case is the same rule, and the second name is refused rather than served
    /// under a narrower guarantee.
    #[cfg(unix)]
    #[test]
    fn a_cross_directory_host_database_hard_link_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");
        std::fs::create_dir(&root).expect("create the root");
        let database = host_database(&root);
        std::fs::write(&database, BYTES).expect("create the host database");
        std::fs::hard_link(&database, elsewhere.path().join("host.sqlite3"))
            .expect("hard link across directories");

        let error = StoreLock::acquire(&root).expect_err("a linked database is refused");
        assert!(
            matches!(&error, DaemonError::Config(message) if message.contains("hard links")),
            "the refusal names the link count: {error:?}"
        );
    }

    /// Resolution happens once, before the lock is taken. A symlink re-pointed after that point
    /// cannot move the root: the caller holds a `PathBuf`, and both the lock and the host database
    /// are named from it, not from the link it was read through.
    #[tokio::test]
    async fn a_symlink_re_pointed_after_resolution_cannot_move_the_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("first");
        let second = elsewhere.path().join("second");
        std::fs::create_dir(&first).expect("create the first root");
        std::fs::create_dir(&second).expect("create the second root");
        let first_database = host_database(&first);
        mindcore_sqlite::MindStore::open(&first_database)
            .await
            .expect("create the first host database")
            .close()
            .await;
        let first_bytes = std::fs::read(&first_database).expect("read the first host database");
        let link = dir.path().join("root");
        std::os::unix::fs::symlink(&first, &link).expect("point the link at the first root");

        let resolved = canonical_store_path(&link).expect("resolve once");
        assert_eq!(
            resolved,
            resolved_of(&first),
            "the link resolves to the first root"
        );

        std::fs::remove_file(&link).expect("unlink the link");
        std::os::unix::fs::symlink(&second, &link).expect("re-point at the second root");

        let guard = StoreLock::acquire(&resolved).expect("lock the resolved path");
        let lock = lock_path(&resolved);
        assert_eq!(
            lock,
            resolved.join("lock"),
            "the lock sits inside the resolved root: {}",
            lock.display()
        );
        let opened = mindcore_sqlite::MindStore::open(&host_database(&resolved))
            .await
            .expect("open the resolved host database");
        opened.close().await;
        assert_eq!(
            std::fs::read(&first_database).expect("read the first host database"),
            first_bytes,
            "the resolved root's database is the one opened"
        );
        assert!(
            !host_database(&second).exists(),
            "the re-pointed target was never touched"
        );
        drop(guard);
    }

    /// `path` resolved, for comparisons that are about identity rather than spelling.
    fn resolved_of(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).expect("canonical path")
    }

    /// A symlink at the host database leaf is refused: it keeps `nlink() == 1`, so two roots could
    /// otherwise name one database and hold two different locks.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_host_database_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");
        std::fs::create_dir(&root).expect("create the root");
        let target = dir.path().join("elsewhere.sqlite3");
        std::fs::write(&target, BYTES).expect("create the target");
        std::os::unix::fs::symlink(&target, host_database(&root)).expect("link the leaf");

        let error = acquire(&root).expect_err("a linked host database is refused");
        assert!(
            matches!(&error, DaemonError::Config(message)
                if message.contains("symbolic link") || message.contains("regular file")),
            "the refusal names the leaf's type: {error:?}"
        );
        assert_eq!(std::fs::read(&target).expect("read"), BYTES);
    }

    /// One first start loses the root-creation race while the winner already holds the lock, and
    /// **that same call** must go on to contend and answer `LockHeld`.
    ///
    /// The whole path is one invocation of [`StoreLock::acquire_with`]: it reaches `create_dir`,
    /// loses with `AlreadyExists` because the winner created the root inside its probe window, then
    /// continues to `try_lock`. The final assertion is on this call's own result, so reverting the
    /// `AlreadyExists` branch fails here — on the losing call — and not on a nearby creation error.
    #[test]
    fn a_competing_root_creation_reaches_the_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("mind");
        assert!(!root.exists(), "the race starts from an absent root");

        // The winner creates the root inside the loser's check/create window and keeps its guard
        // alive past the loser's attempt: the race is "loser loses create_dir while the winner
        // already holds the lock".
        let mut winner = None;
        let loser = StoreLock::acquire_with(&root, || {
            create_root_with(&root, || {}).expect("the winner creates the root");
            winner = Some(StoreLock::acquire(&root).expect("the winner takes the lock"));
        });

        assert!(
            winner.is_some(),
            "the winner holds the lock through the loser's attempt"
        );
        // The losing call lost `create_dir`; its own answer is the contention refusal, naming the
        // root it was given.
        match loser {
            Err(DaemonError::LockHeld(named)) => assert_eq!(
                resolved(&named),
                resolved(&root),
                "the losing call's refusal names its own root"
            ),
            Err(other) => panic!("the losing call must contend, not fail otherwise: {other:?}"),
            Ok(_) => panic!("the losing first start must not acquire the held lock"),
        }
    }

    /// An unusable root parent is a config fault naming the path, not a lock failure.
    #[test]
    fn an_unresolvable_parent_is_a_config_fault() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("absent").join("mind");

        let error = canonical_store_path(&root).expect_err("unresolvable parent");
        assert!(
            matches!(&error, DaemonError::Config(message) if message.contains("store_path")),
            "a missing parent is a config fault naming the path: {error:?}"
        );
        assert_eq!(error.exit_code(), 1);
        assert!(!dir.path().join("absent").exists(), "nothing was created");
    }
}
