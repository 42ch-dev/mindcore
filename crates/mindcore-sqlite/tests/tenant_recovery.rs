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

async fn authorities(root: &Path) -> Arc<TenantAuthorities> {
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
    let authorities = authorities(&temp.path().join("refused")).await;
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
