//! Tenant authority recovery over a real authority root: a newer authority is refused with its
//! typed facts while a pending `-wal` keeps its bytes, and cooperating first opens of one tenant
//! serialize on the store root's open lock instead of mistaking a fresh authority for a foreign one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mindcore_sqlite::ConnectionHandle;
use mindcore_sqlite::{MindStore, TenantAuthorities};
use spoke_operations::{SpokeReject, SpokeResult};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, SqliteConnection};

const TENANT: &str = "wren";
/// A version this build does not embed, committed by a newer writer.
const NEWER: i64 = 9_999;

fn authority(root: &Path) -> PathBuf {
    root.join("tenants").join(TENANT).join("authority.sqlite3")
}

/// The `-wal` file SQLite pairs with a database.
fn wal_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .expect("the database has a file name")
        .to_os_string();
    name.push("-wal");
    path.with_file_name(name)
}

async fn raw_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .connect()
        .await
        .expect("open a raw connection on the authority")
}

fn embedded_versions() -> Vec<i64> {
    let mut versions: Vec<i64> = sqlx::migrate!("./migrations")
        .migrations
        .iter()
        .map(|migration| migration.version)
        .collect();
    versions.sort_unstable();
    versions
}

async fn open_authorities(root: &Path) -> Arc<TenantAuthorities> {
    match TenantAuthorities::open(root.to_path_buf()).await {
        SpokeResult::Ok(authorities) => Arc::new(authorities),
        SpokeResult::Reject(reject) => panic!("the authority root opens: {reject:?}"),
    }
}

fn refused(result: SpokeResult<Arc<mindcore_sqlite::TenantDb>>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a newer authority must not open"),
    }
}

/// A newer authority whose committed frames are still only in its `-wal` is refused with the
/// pending WAL intact: the tenant open path takes the same locked, no-checkpoint initialization as
/// a direct store open.
#[tokio::test]
async fn a_newer_tenant_authority_keeps_a_pending_wal_byte_identical() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let source = authority(&temp.path().join("source"));
    std::fs::create_dir_all(source.parent().expect("the tenant directory"))
        .expect("the tenant directory");
    MindStore::open(&source)
        .await
        .expect("create the tenant authority")
        .close()
        .await;
    // Commit a newer migration row into this authority's `-wal` only, then copy the hot authority
    // the way SQLite documents: the database and its `-wal` together, while the writer is open.
    let mut connection = raw_connection(&source).await;
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (?1, 'written by a newer build', TRUE, X'00', -1)",
    )
    .bind(NEWER)
    .execute(&mut connection)
    .await
    .expect("record the newer migration in the WAL");
    assert!(
        std::fs::metadata(wal_path(&source))
            .expect("the fixture leaves a -wal")
            .len()
            > 0,
        "the fixture leaves committed frames in -wal"
    );
    let copy = authority(&temp.path().join("refused"));
    std::fs::create_dir_all(copy.parent().expect("the copy's tenant directory"))
        .expect("the copy's tenant directory");
    std::fs::copy(&source, &copy).expect("copy the main database");
    std::fs::copy(wal_path(&source), wal_path(&copy)).expect("copy the pending -wal");
    connection.close().await.expect("close the raw connection");

    let before_main = std::fs::read(&copy).expect("read the copied authority");
    let before_wal = std::fs::read(wal_path(&copy)).expect("read the copied -wal");
    let authorities = open_authorities(&temp.path().join("refused")).await;
    let reject = refused(authorities.for_tenant(TENANT).await);
    let details = reject.details.expect("the refusal carries its facts");
    assert_eq!(
        details.get("kind").and_then(|value| value.as_str()),
        Some("schema_newer"),
        "the tenant refusal names the typed kind"
    );
    assert_eq!(
        details.get("version").and_then(|value| value.as_i64()),
        Some(NEWER),
        "the tenant refusal names the offending version"
    );
    assert_eq!(
        std::fs::read(&copy).expect("read the refused authority"),
        before_main,
        "the refused authority is not rewritten by the checkpoint on last close"
    );
    assert_eq!(
        std::fs::read(wal_path(&copy)).expect("read the refused -wal"),
        before_wal,
        "the pending -wal is neither checkpointed nor removed"
    );
}

/// Multiple independent openers racing the first open of one tenant serialize initialization on
/// the root open lock and enforce unified single-writer ownership: exactly one succeeds and serves
/// a complete migration set, while every other independent opener is refused cleanly with the
/// already-open or writer-locked refusal instead of silently opening duplicate writable connections.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_first_opens_of_one_tenant_serialize_on_the_root_lock() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let root = temp.path().join("root");
    let barrier = Arc::new(tokio::sync::Barrier::new(6));
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let root = root.clone();
        let barrier = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            let authorities = match TenantAuthorities::open(root).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => {
                    return Err(format!("{}: {}", reject.code, reject.message))
                }
            };
            barrier.wait().await;
            match authorities.for_tenant(TENANT).await {
                SpokeResult::Ok(db) => Ok(db.connection.clone()),
                SpokeResult::Reject(reject) => Err(format!("{}: {}", reject.code, reject.message)),
            }
        }));
    }
    let mut winners = Vec::new();
    let mut refused_count = 0usize;
    for task in tasks {
        match task.await.expect("the open task") {
            Ok(connection) => winners.push(connection),
            Err(message) => {
                assert!(
                    message.contains("already open") || message.contains("writer lock"),
                    "unexpected refusal for losing concurrent opener: {message}"
                );
                refused_count += 1;
            }
        }
    }
    assert_eq!(
        winners.len(),
        1,
        "exactly one independent ReadWrite opener wins unified ownership"
    );
    assert_eq!(
        refused_count, 5,
        "the five losing openers are refused cleanly"
    );
    let connection = winners.pop().expect("winning connection");
    let mut lease = connection
        .acquire()
        .await
        .expect("the authority's connection");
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
        .expect("close the authority's connection");
    assert!(
        root.join("tenants")
            .join(TENANT)
            .join(".mindcore-open.lock")
            .is_file(),
        "the tenant directory holds the persistent open lock"
    );
}

/// One independent caller's first open of the tenant, after a shared barrier.
async fn first_open(
    root: PathBuf,
    barrier: Arc<tokio::sync::Barrier>,
) -> Result<ConnectionHandle, String> {
    let authorities = match TenantAuthorities::open(root).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => return Err(format!("{}: {}", reject.code, reject.message)),
    };
    barrier.wait().await;
    match authorities.for_tenant(TENANT).await {
        SpokeResult::Ok(db) => Ok(db.connection.clone()),
        SpokeResult::Reject(reject) => Err(format!("{}: {}", reject.code, reject.message)),
    }
}

/// Q08-AC13: two independent tenant caches race the first open of one authority on a
/// single-threaded executor. Each open's whole window runs on its startup worker, so neither can
/// hold the only executor thread while waiting for the lock the other must release; exactly one
/// wins unified ReadWrite ownership and the other is refused cleanly without deadlock.
#[tokio::test(flavor = "current_thread")]
async fn concurrent_first_opens_of_one_tenant_complete_on_a_single_executor_thread() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let root = temp.path().join("root");
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let (first, second) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(
            first_open(root.clone(), Arc::clone(&barrier)),
            first_open(root.clone(), Arc::clone(&barrier)),
        )
    })
    .await
    .expect("both first opens finish on one executor thread");
    let (winner, loser) = match (first, second) {
        (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
        (Ok(_), Ok(_)) => panic!("two independent ReadWrite tenant openers must not both succeed"),
        (Err(first), Err(second)) => {
            panic!("one concurrent opener must win, got: {first}; {second}")
        }
    };
    assert!(
        loser.contains("already open") || loser.contains("writer lock"),
        "unexpected refusal for losing concurrent opener: {loser}"
    );
    let mut lease = winner.acquire().await.expect("the authority's connection");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *lease)
            .await
            .expect("read the applied set");
    assert_eq!(applied, embedded_versions(), "one complete migration set");
    drop(lease);
    winner
        .close()
        .await
        .expect("close the authority's connection");
}

/// A probe connection on the authority that never creates it: an absent file is an error, not a new file.
async fn probe_connection(path: &Path) -> Result<SqliteConnection, sqlx::Error> {
    SqliteConnectOptions::new().filename(path).connect().await
}

/// The applied set the authority records, or `None` while its worker has not created or finished it.
///
/// The worker creates the directory and the file under the store root's lock, so a poll that
/// arrives first sees "unable to open database file" (SQLite 14) and a poll that arrives during the
/// migration sees "no such table" (SQLite 1); both mean "not yet". Any other answer — a schema
/// refusal, a bad file, a broken statement — is surfaced, so this wait cannot hide a real failure.
async fn applied_at(path: &Path) -> Option<Vec<i64>> {
    if !path.is_file() {
        return None;
    }
    let mut connection = match probe_connection(path).await {
        Ok(connection) => connection,
        Err(sqlx::Error::Database(database)) if database.code().as_deref() == Some("14") => {
            return None
        }
        Err(error) => panic!("open the authority for polling: {error}"),
    };
    let applied = sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
        .fetch_all(&mut connection)
        .await;
    connection
        .close()
        .await
        .expect("close the polled authority");
    match applied {
        Ok(applied) => Some(applied),
        Err(sqlx::Error::Database(database)) if database.code().as_deref() == Some("1") => None,
        Err(error) => panic!("read the applied set while polling: {error}"),
    }
}

/// Waits until the lock artifact can be taken, bounded: the dropped open's worker must be done.
async fn wait_for_release(path: &Path) {
    let started = std::time::Instant::now();
    loop {
        let artifact = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .expect("the lock artifact exists");
        if artifact.try_lock().is_ok() {
            return;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "the dropped open's worker did not release the open lock"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// A caller that drops its open does not cancel the startup worker: the window still commits,
/// closes its connection and releases the lock, so the authority it migrated serves a later open.
#[tokio::test(flavor = "current_thread")]
async fn a_dropped_tenant_open_still_finishes_and_releases_the_lock() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let root = temp.path().join("root");
    let database = authority(&root);
    let artifact_path = database
        .parent()
        .expect("the tenant directory")
        .join(".mindcore-open.lock");
    std::fs::create_dir_all(artifact_path.parent().expect("the tenant directory"))
        .expect("the tenant directory");
    let artifact = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&artifact_path)
        .expect("the lock artifact");
    artifact.lock().expect("hold the open lock");

    let authorities = open_authorities(&root).await;
    let dropped = tokio::spawn({
        let authorities = Arc::clone(&authorities);
        async move { authorities.for_tenant(TENANT).await }
    });
    // Let the open reach the lock wait, then drop its caller while the worker still waits.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    dropped.abort();
    let _ = dropped.await;
    artifact.unlock().expect("release the open lock");
    drop(artifact);

    // The worker finishes on its own: it commits the full set and releases the lock. The poll is
    // tolerant of the transient window before the worker creates the file and its table, and
    // surfaces every other answer.
    let expected = embedded_versions();
    let started = std::time::Instant::now();
    loop {
        if applied_at(&database).await.as_deref() == Some(&expected[..]) {
            break;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "the dropped open's worker did not finish its migration"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    wait_for_release(&artifact_path).await;

    let later = match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        authorities.for_tenant(TENANT),
    )
    .await
    .expect("the later open finishes")
    {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => {
            panic!(
                "the later open is served: {}: {}",
                reject.code, reject.message
            )
        }
    };
    let mut lease = later
        .connection
        .acquire()
        .await
        .expect("the later authority's connection");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *lease)
            .await
            .expect("read the applied set");
    assert_eq!(applied, embedded_versions(), "the later open is served");
    drop(lease);
    later
        .connection
        .close()
        .await
        .expect("close the later authority's connection");
}
