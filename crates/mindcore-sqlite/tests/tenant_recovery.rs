//! Tenant authority recovery over a real authority root: a newer authority is refused with its
//! typed facts while a pending `-wal` keeps its bytes, and cooperating first opens of one tenant
//! serialize on the store root's open lock instead of mistaking a fresh authority for a foreign one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mindcore_sqlite::{MindStore, TenantAuthorities};
use spoke_operations::{SpokeReject, SpokeResult};
use sqlx::SqlitePool;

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

async fn raw_pool(path: &Path) -> SqlitePool {
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(sqlx::sqlite::SqliteConnectOptions::new().filename(path))
        .await
        .expect("open a raw pool on the authority")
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
    let pool = raw_pool(&source).await;
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (?1, 'written by a newer build', TRUE, X'00', -1)",
    )
    .bind(NEWER)
    .execute(&pool)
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
    pool.close().await;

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

/// Two independent openers — each with its own cache, as two `open_authenticated_client` calls are
/// — cannot serialize on the per-instance cache lock, so the root's open lock is what keeps a fresh
/// tenant authority from being classified as foreign.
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
                SpokeResult::Ok(db) => Ok(db.pool.clone()),
                SpokeResult::Reject(reject) => Err(format!("{}: {}", reject.code, reject.message)),
            }
        }));
    }
    for task in tasks {
        let pool = task
            .await
            .expect("the open task")
            .expect("a fresh tenant authority opens for every cooperating caller");
        let applied: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .expect("read the applied set");
        assert_eq!(applied, embedded_versions(), "one complete migration set");
        pool.close().await;
    }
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
) -> Result<SqlitePool, String> {
    let authorities = match TenantAuthorities::open(root).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => return Err(format!("{}: {}", reject.code, reject.message)),
    };
    barrier.wait().await;
    match authorities.for_tenant(TENANT).await {
        SpokeResult::Ok(db) => Ok(db.pool.clone()),
        SpokeResult::Reject(reject) => Err(format!("{}: {}", reject.code, reject.message)),
    }
}

/// Q08-AC13: two independent tenant caches race the first open of one authority on a
/// single-threaded executor. Each open's whole window runs on its startup worker, so neither can
/// hold the only executor thread while waiting for the lock the other must release.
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
    for pool in [
        first.expect("the first caller is served"),
        second.expect("the second caller is served"),
    ] {
        let applied: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&pool)
                .await
                .expect("read the applied set");
        assert_eq!(applied, embedded_versions(), "one complete migration set");
        pool.close().await;
    }
}

/// The applied set the authority at `path` records, or `None` while it is still being created.
async fn applied_at(path: &Path) -> Option<Vec<i64>> {
    let pool = raw_pool(path).await;
    let applied = sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
        .fetch_all(&pool)
        .await
        .ok();
    pool.close().await;
    applied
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

    // The worker finishes on its own: it commits the full set and releases the lock.
    let started = std::time::Instant::now();
    loop {
        if applied_at(&database).await.as_deref() == Some(&embedded_versions()[..]) {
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
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&later.pool)
            .await
            .expect("read the applied set");
    assert_eq!(applied, embedded_versions(), "the later open is served");
    later.pool.close().await;
}

/// A tenant open whose caller is cancelled leaves no registration behind: the identity can be
/// claimed again under another name. The pool-close-before-unlock order is proven by the unit
/// regression `tenants::delivery_tests::cancelled_tenant_delivery_rolls_back_claim_and_closes_pool_before_unlock`
/// (Q08-AC15).
#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_tenant_open_leaves_no_registration_for_a_second_name() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let root = temp.path().join("root");
    let database = authority(&root);
    let lock_path = database
        .parent()
        .expect("the tenant directory")
        .join(".mindcore-open.lock");
    std::fs::create_dir_all(lock_path.parent().expect("the tenant directory"))
        .expect("the tenant directory");
    let artifact = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .expect("the lock artifact");
    artifact.lock().expect("hold the open lock");

    let authorities = open_authorities(&root).await;
    let cancelled = tokio::spawn({
        let authorities = Arc::clone(&authorities);
        async move { authorities.for_tenant(TENANT).await }
    });
    // The open reaches the lock wait on its worker, then its caller is dropped.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    cancelled.abort();
    let _ = cancelled.await;
    artifact.unlock().expect("release the open lock");
    drop(artifact);

    // The worker settles the open on its own before it releases the lock, so the lock is free.
    wait_for_release(&lock_path).await;

    // No registration survives, pending or committed: the same inode can be claimed as a second
    // tenant, which a leftover claim under `wren` would refuse.
    let shadow = root.join("tenants").join("shadow");
    std::fs::create_dir_all(&shadow).expect("the shadow tenant directory");
    std::fs::hard_link(&database, shadow.join("authority.sqlite3"))
        .expect("a second name for the authority");
    let shadow_db = match authorities.for_tenant("shadow").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!(
            "the cancelled open left no registration behind: {}: {}",
            reject.code, reject.message
        ),
    };
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&shadow_db.pool)
            .await
            .expect("read the applied set");
    assert_eq!(
        applied,
        embedded_versions(),
        "the cancelled worker still migrated the authority"
    );
    shadow_db.pool.close().await;

    // The probe is not vacuous: a registration a served open committed refuses the same second name.
    let held_root = temp.path().join("held");
    let held = open_authorities(&held_root).await;
    match held.for_tenant(TENANT).await {
        SpokeResult::Ok(db) => db.pool.close().await,
        SpokeResult::Reject(reject) => {
            panic!("the held tenant opens: {}: {}", reject.code, reject.message)
        }
    }
    let mirror = held_root.join("tenants").join("mirror");
    std::fs::create_dir_all(&mirror).expect("the mirror tenant directory");
    std::fs::hard_link(authority(&held_root), mirror.join("authority.sqlite3"))
        .expect("a second name for the held authority");
    match held.for_tenant("mirror").await {
        SpokeResult::Ok(db) => {
            db.pool.close().await;
            panic!("a committed registration must refuse the second name");
        }
        SpokeResult::Reject(_) => {}
    }
}
