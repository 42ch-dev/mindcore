//! `MindStore::open` classifies an existing database before it migrates: a known older set takes
//! the appended files, and every state this build cannot serve is refused by name without a byte of
//! the file being rewritten.

use std::path::Path;

use mindcore_sqlite::{MindStore, SchemaRefusal, SchemaRefusalKind, StoreError};
use spoke_operations::SpokeRejectCode;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, SqliteConnection};

/// A test-owned connection on the same file without the migrator, so a test can build or
/// doctor the database.
///
/// It never sets a journal mode, so a fixture it creates is a real non-WAL (rollback journal)
/// database — the input a refusal must leave untouched.
async fn raw_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .connect()
        .await
        .expect("open a raw connection on the store file")
}

/// The journal mode the file persists, read without setting one.
async fn journal_mode(path: &Path) -> String {
    let mut connection = raw_connection(path).await;
    let mode = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut connection)
        .await
        .expect("read the journal mode");
    connection.close().await.expect("close the test connection");
    mode
}

/// Every version the embedded set carries, in application order.
fn embedded_versions() -> Vec<i64> {
    let mut versions: Vec<i64> = sqlx::migrate!("./migrations")
        .migrations
        .iter()
        .map(|migration| migration.version)
        .collect();
    versions.sort_unstable();
    versions
}

fn refusal(error: StoreError) -> SchemaRefusal {
    match error {
        StoreError::Schema(refusal) => refusal,
        other => panic!("expected a schema refusal, got {other:?}"),
    }
}

fn file_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("read the store file")
}

async fn applied_versions(store: &MindStore) -> Vec<i64> {
    let mut lease = store
        .connection()
        .acquire()
        .await
        .expect("the store's connection");
    sqlx::query_scalar::<_, i64>("SELECT version FROM _sqlx_migrations ORDER BY version")
        .fetch_all(&mut *lease)
        .await
        .expect("read the applied set")
}

/// A version this build does not embed is a newer schema, and the refusal names it without writing.
#[tokio::test]
async fn an_unknown_newer_version_is_refused_without_touching_the_file() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    // A real non-WAL database: the migration set is written by a rollback-journal connection, so
    // the refusal has a header to preserve.
    const NEWER: i64 = 9_999;
    let mut connection = raw_connection(&path).await;
    sqlx::migrate!("./migrations")
        .run(&mut connection)
        .await
        .expect("write the embedded set without WAL");
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (?1, 'written by a newer build', TRUE, X'00', -1)",
    )
    .bind(NEWER)
    .execute(&mut connection)
    .await
    .expect("record the newer migration");
    connection.close().await.expect("close the test connection");
    assert_eq!(
        journal_mode(&path).await,
        "delete",
        "the fixture is a real non-WAL database"
    );

    let before = file_bytes(&path);
    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("a newer schema is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::NewerSchema);
    assert_eq!(refused.kind.as_str(), "schema_newer");
    assert_eq!(refused.version, Some(NEWER));
    assert_eq!(refused.embedded, embedded_versions());
    assert!(
        refused.applied.contains(&NEWER),
        "the applied set names the newer version"
    );
    assert_eq!(
        file_bytes(&path),
        before,
        "a refusal leaves the file byte-identical"
    );
    assert_eq!(
        refusal(MindStore::open(&path).await.err().expect("still refused")).kind,
        SchemaRefusalKind::NewerSchema,
        "the refusal is stable, not a half-migrated state"
    );

    let applied = refused.applied.clone();
    let reject = refused.into_spoke_reject();
    assert_eq!(reject.code, SpokeRejectCode::InvalidStatus);
    assert_eq!(
        reject.message,
        "the database schema is not compatible with this build"
    );
    let details = reject.details.expect("a schema refusal carries details");
    assert_eq!(
        details.get("kind").and_then(|value| value.as_str()),
        Some("schema_newer")
    );
    assert_eq!(
        details.get("version").and_then(|value| value.as_i64()),
        Some(NEWER)
    );
    assert_eq!(
        details
            .get("applied")
            .and_then(|value| value.as_array())
            .map(Vec::len),
        Some(applied.len())
    );
}

/// A failed migration leaves the store unusable, so it refuses as dirty rather than resuming.
#[tokio::test]
async fn an_unfinished_migration_is_refused_as_dirty() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    MindStore::open(&path)
        .await
        .expect("open store")
        .close()
        .await;

    let versions = embedded_versions();
    let interrupted = *versions.last().expect("the embedded set is not empty");
    let mut connection = raw_connection(&path).await;
    sqlx::query("UPDATE _sqlx_migrations SET success = FALSE WHERE version = ?1")
        .bind(interrupted)
        .execute(&mut connection)
        .await
        .expect("mark the last migration unfinished");
    connection.close().await.expect("close the test connection");
    assert_eq!(
        journal_mode(&path).await,
        "wal",
        "a store this build wrote is WAL"
    );

    let before = file_bytes(&path);
    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("a dirty migration is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::DirtySchema);
    assert_eq!(refused.kind.as_str(), "schema_dirty");
    assert_eq!(refused.version, Some(interrupted));
    assert_eq!(refused.applied, versions);
    assert_eq!(
        file_bytes(&path),
        before,
        "a refusal leaves the file byte-identical"
    );
}

/// A file with user tables and an existing but empty migration table is not a fresh store: running
/// 0001 over those tables would partially write the file. It is refused before WAL setup and the
/// migrator, byte for byte.
#[tokio::test]
async fn user_tables_beside_an_empty_migration_table_are_refused_without_migrating() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let mut connection = raw_connection(&path).await;
    sqlx::query("CREATE TABLE foreign_things (thing_id INTEGER PRIMARY KEY)")
        .execute(&mut connection)
        .await
        .expect("write a foreign table");
    sqlx::query(
        "CREATE TABLE _sqlx_migrations (              version BIGINT PRIMARY KEY,              description TEXT NOT NULL,              installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,              success BOOLEAN NOT NULL,              checksum BLOB NOT NULL,              execution_time BIGINT NOT NULL          )",
    )
    .execute(&mut connection)
    .await
    .expect("write an empty migration table");
    connection.close().await.expect("close the test connection");
    assert_eq!(
        journal_mode(&path).await,
        "delete",
        "the fixture is a real non-WAL database"
    );

    let before = file_bytes(&path);
    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("a foreign schema is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::UnrecognizedSchema);
    assert_eq!(refused.kind.as_str(), "schema_unrecognized");
    assert_eq!(refused.version, None);
    assert!(refused.applied.is_empty());
    assert_eq!(refused.embedded, embedded_versions());
    assert_eq!(
        file_bytes(&path),
        before,
        "no migration runs and no byte is written"
    );
}

/// User tables with no migration table are a schema this build did not write; the migration table
/// is not created over it.
#[tokio::test]
async fn a_nonempty_file_without_a_migration_table_is_refused_before_one_is_created() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let mut connection = raw_connection(&path).await;
    sqlx::query("CREATE TABLE foreign_things (thing_id INTEGER PRIMARY KEY)")
        .execute(&mut connection)
        .await
        .expect("write a foreign table");
    connection.close().await.expect("close the test connection");
    assert_eq!(
        journal_mode(&path).await,
        "delete",
        "the fixture is a real non-WAL database"
    );

    let before = file_bytes(&path);
    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("an unrecognized schema is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::UnrecognizedSchema);
    assert_eq!(refused.kind.as_str(), "schema_unrecognized");
    assert_eq!(refused.version, None);
    assert!(refused.applied.is_empty());
    assert_eq!(refused.embedded, embedded_versions());
    assert_eq!(
        file_bytes(&path),
        before,
        "no table is created and no byte is written"
    );

    let mut connection = raw_connection(&path).await;
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .fetch_all(&mut connection)
            .await
            .expect("list the tables");
    connection.close().await.expect("close the test connection");
    assert_eq!(
        tables,
        vec!["foreign_things".to_owned()],
        "the migration table was not created"
    );
}

/// An older database this build knows migrates forward; the appended files are the pending work.
#[tokio::test]
async fn a_known_older_set_takes_the_remaining_migrations() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    let versions = embedded_versions();
    let pending = *versions.last().expect("the embedded set is not empty");
    let older = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version < pending)
                .cloned()
                .collect(),
        ),
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    older
        .run(&mut connection)
        .await
        .expect("write an older database");
    connection.close().await.expect("close the test connection");

    let store = MindStore::open(&path)
        .await
        .expect("a known older set migrates forward");
    assert_eq!(
        applied_versions(&store).await,
        versions,
        "the pending file was applied"
    );
    store.close().await;
    assert_eq!(
        journal_mode(&path).await,
        "wal",
        "a served file is moved to WAL after classification"
    );
}

/// A missing or empty file is a new store, not an unrecognized schema.
#[tokio::test]
async fn new_and_empty_files_open() {
    let temp = tempfile::tempdir().expect("private temporary root");

    let empty = temp.path().join("empty.db");
    std::fs::write(&empty, b"").expect("create an empty file");
    let store = MindStore::open(&empty)
        .await
        .expect("an empty file is a new store");
    assert_eq!(applied_versions(&store).await, embedded_versions());
    store.close().await;
    assert_eq!(
        journal_mode(&empty).await,
        "wal",
        "a new store is left in WAL"
    );

    let absent = temp.path().join("absent.db");
    MindStore::open(&absent)
        .await
        .expect("a missing file is created and migrated")
        .close()
        .await;
}

/// The `-wal` file SQLite pairs with a database.
fn wal_path(path: &Path) -> std::path::PathBuf {
    let mut name = path
        .file_name()
        .expect("the database has a file name")
        .to_os_string();
    name.push("-wal");
    path.with_file_name(name)
}

/// The store root's open lock, beside the database.
fn open_lock_path(path: &Path) -> std::path::PathBuf {
    path.parent()
        .expect("the database has a store root")
        .join(".mindcore-open.lock")
}

/// A database this build wrote, then one newer migration row committed into its `-wal` only: the
/// fixture is copied the way SQLite documents a hot copy, main file and `-wal` together, while the
/// writing connection is still open, so the copy really carries committed uncheckpointed frames.
async fn pending_wal_copy(source: &Path, target: &Path, version: i64) {
    std::fs::create_dir_all(source.parent().expect("the source has a store root"))
        .expect("the source's store root");
    MindStore::open(source)
        .await
        .expect("create the source store")
        .close()
        .await;
    let mut connection = raw_connection(source).await;
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (?1, 'written by a newer build', TRUE, X'00', -1)",
    )
    .bind(version)
    .execute(&mut connection)
    .await
    .expect("record the newer migration in the WAL");
    let pending = std::fs::metadata(wal_path(source)).expect("the fixture leaves a -wal");
    assert!(
        pending.len() > 0,
        "the fixture leaves committed frames in -wal"
    );

    std::fs::create_dir_all(target.parent().expect("the copy has a store root"))
        .expect("the copy's store root");
    std::fs::copy(source, target).expect("copy the main database");
    std::fs::copy(wal_path(source), wal_path(target)).expect("copy the pending -wal");
    // The fixture writer stops after the copy; a checkpoint it runs belongs to the source, not to
    // the copy the refusal is asserted on.
    connection.close().await.expect("close the test connection");
}

/// A refusal of a database whose newer version is committed but uncheckpointed leaves the main
/// database and the pending `-wal` byte-identical once every fixture connection is gone. The `-shm`
/// is rebuildable coordination state and is not asserted.
#[tokio::test]
async fn a_refusal_keeps_a_pending_wal_byte_identical() {
    // A real committed, uncheckpointed pending-WAL fixture, not a clean-closed database.
    const NEWER: i64 = 9_999;
    let temp = tempfile::tempdir().expect("private temporary root");
    let source = temp.path().join("source").join("mindcore.db");
    let copy = temp.path().join("refused").join("mindcore.db");
    pending_wal_copy(&source, &copy, NEWER).await;

    let before_main = file_bytes(&copy);
    let before_wal = file_bytes(&wal_path(&copy));
    let refused = refusal(
        MindStore::open(&copy)
            .await
            .err()
            .expect("a newer schema is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::NewerSchema);
    assert_eq!(refused.version, Some(NEWER));
    assert!(
        refused.applied.contains(&NEWER),
        "the refusal names the version it read through the WAL"
    );
    assert_eq!(
        file_bytes(&copy),
        before_main,
        "the refused main database is not rewritten by the checkpoint on last close"
    );
    assert_eq!(
        file_bytes(&wal_path(&copy)),
        before_wal,
        "the pending -wal is neither checkpointed nor removed"
    );

    let lock = std::fs::File::open(open_lock_path(&copy)).expect("the lock artifact exists");
    assert!(
        lock.try_lock().is_ok(),
        "the refusal released the open lock"
    );
}

/// Cooperating first opens of one fresh store serialize on the root lock, so none of them can read
/// a half-initialized catalog and call a database this build is creating foreign.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_fresh_opens_serialize_on_the_store_root_lock() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(8));
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let path = path.clone();
        let barrier = std::sync::Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            MindStore::open(&path).await.map(|store| store.connection())
        }));
    }
    for task in tasks {
        let connection = task
            .await
            .expect("the open task")
            .expect("a fresh store opens for every cooperating opener");
        let mut lease = connection
            .acquire()
            .await
            .expect("the opened store's connection");
        let applied: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&mut *lease)
                .await
                .expect("read the applied set");
        assert_eq!(applied, embedded_versions(), "one complete migration set");
        drop(lease);
        connection
            .close()
            .await
            .expect("close the opened store's connection");
    }
    assert!(
        open_lock_path(&path).is_file(),
        "the root lock artifact remains"
    );
}

/// The open lock is a persistent, regular, owner-only artifact inside the store root, released on
/// every exit.
#[tokio::test]
async fn the_open_lock_is_persistent_and_owner_only() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    MindStore::open(&path)
        .await
        .expect("open a new store")
        .close()
        .await;

    let lock = open_lock_path(&path);
    let metadata = std::fs::symlink_metadata(&lock).expect("the artifact outlives the open");
    assert!(metadata.file_type().is_file(), "a regular file, not a link");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            metadata.permissions().mode() & 0o077,
            0,
            "no group or other access on the artifact"
        );
    }
    let released = std::fs::File::open(&lock).expect("the artifact is readable");
    assert!(
        released.try_lock().is_ok(),
        "the successful open released the lock"
    );
}

/// A symlink at the lock's name is refused and left where it is: the lock is never taken through a
/// link and nothing is unlinked.
#[cfg(unix)]
#[tokio::test]
async fn a_symlink_at_the_open_lock_is_refused() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    MindStore::open(&path)
        .await
        .expect("open a new store")
        .close()
        .await;
    let lock = open_lock_path(&path);
    std::fs::remove_file(&lock).expect("remove the artifact the first open created");
    let target = temp.path().join("elsewhere");
    std::fs::write(&target, b"keep").expect("the symlink's target");
    std::os::unix::fs::symlink(&target, &lock).expect("plant a symlink at the lock's name");

    let error = MindStore::open(&path)
        .await
        .err()
        .expect("a symlinked lock is refused");
    assert!(
        matches!(error, StoreError::Sqlx(_)),
        "a lock fault is a storage failure, not a schema refusal"
    );
    assert!(
        std::fs::symlink_metadata(&lock)
            .expect("the symlink survives")
            .file_type()
            .is_symlink(),
        "nothing unlinked the symlink"
    );
    assert_eq!(
        std::fs::read(&target).expect("the target survives"),
        b"keep",
        "nothing was written through the link"
    );
}

/// A FIFO at the lock's name is refused without blocking: the artifact must be a regular file, and
/// the open itself is hardened so a FIFO can never stall it.
#[cfg(unix)]
#[tokio::test]
async fn a_fifo_at_the_open_lock_is_refused_without_blocking() {
    use std::os::unix::fs::FileTypeExt;

    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let lock = open_lock_path(&path);
    if !matches!(
        std::process::Command::new("mkfifo").arg(&lock).status(),
        Ok(status) if status.success()
    ) {
        // No `mkfifo` on this host: the symlink case carries the type refusal.
        return;
    }

    let error = match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        MindStore::open(&path),
    )
    .await
    {
        Ok(result) => result
            .err()
            .expect("a non-regular lock artifact is refused"),
        Err(_) => panic!("the open blocked on the FIFO lock artifact"),
    };
    assert!(
        matches!(error, StoreError::Sqlx(_)),
        "a lock fault is a storage failure, not a schema refusal"
    );
    assert!(
        std::fs::symlink_metadata(&lock)
            .expect("the FIFO survives")
            .file_type()
            .is_fifo(),
        "nothing replaced or unlinked the FIFO"
    );
}

/// The lock's name resolves in the canonical store root: a store reached through a linked parent
/// root still takes the one inode both openers can compute.
#[cfg(unix)]
#[tokio::test]
async fn the_open_lock_is_confined_to_the_canonical_store_root() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let real = temp.path().join("real");
    std::fs::create_dir(&real).expect("the canonical store root");
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("a linked store root");

    MindStore::open(&link.join("mindcore.db"))
        .await
        .expect("open through the linked root")
        .close()
        .await;
    assert!(
        real.join(".mindcore-open.lock").is_file(),
        "the artifact sits in the canonical root"
    );
}

/// The public open future is `Send`, which the addon's executor requires.
#[test]
fn the_open_future_is_send() {
    fn assert_send<T: Send>(_: T) {}
    assert_send(MindStore::open(Path::new("unused.db")));
}

/// A direct open that must wait for the store root's lock does not stall a single-threaded
/// executor: the wait happens on the open's startup worker, so this task still runs and can release
/// the lock the worker is waiting for.
#[tokio::test(flavor = "current_thread")]
async fn a_contended_direct_open_does_not_stall_a_single_executor_thread() {
    use std::time::Duration;

    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    MindStore::open(&path)
        .await
        .expect("open a new store")
        .close()
        .await;

    let artifact = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(open_lock_path(&path))
        .expect("the lock artifact");
    artifact.lock().expect("hold the open lock");
    let mut open = Box::pin(MindStore::open(&path));
    tokio::select! {
        _ = &mut open => panic!("the open finished while the lock was held"),
        () = tokio::time::sleep(Duration::from_millis(100)) => {}
    }
    artifact.unlock().expect("release the open lock");
    drop(artifact);

    let store = tokio::time::timeout(Duration::from_secs(30), open)
        .await
        .expect("the open proceeds once the lock is released")
        .expect("a served store");
    store.close().await;
}
