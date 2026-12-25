//! Deterministic, instance-isolated tests for unified `MindStore` / `TenantDb` ownership
//! (`I-000406`) and worker-owned teardown ordering (`I-000407`).
//!
//! Every test owns its own `TempDir`, its own database handle, and its own per-instance probe and
//! fault injection hooks; no process-global switches are used.

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use spoke_operations::{SpokeRejectCode, SpokeResult};

use crate::connection::{AccessMode, ConnectionHandle, StoreError};
use crate::executor::LocalExecutor;
use crate::open_lock::{canonical_database_path, has_owner, is_writer_lock_held, OpenLock};
use crate::store::{MindStore, OpenMode};
use crate::tenants::TenantAuthorities;

/// Instance-scoped teardown event recorder that also asserts real ownership, OS lock, and exit
/// invariants at the exact instant each teardown callback executes.
struct TeardownRecorder {
    events: Mutex<Vec<&'static str>>,
    cv: Condvar,
}

impl TeardownRecorder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            cv: Condvar::new(),
        })
    }

    fn attach(self: &Arc<Self>, handle: &ConnectionHandle, canonical: std::path::PathBuf) {
        let recorder = Arc::clone(self);
        let handle_for_check = handle.clone();
        // Avoid keeping a strong `ConnectionHandle` inside the probe (which would prevent
        // last-handle drop tests from triggering!). Wait for exit state via owner/lock checks
        // and external `is_exited()` assertions instead.
        drop(handle_for_check);
        handle.set_teardown_probe(Arc::new(move |event| {
            match event {
                "connection-closed" => {
                    assert!(
                        has_owner(&canonical, AccessMode::ReadWrite),
                        "owner claim must remain held when connection finishes closing"
                    );
                    assert!(
                        is_writer_lock_held(&canonical),
                        "OS companion writer lock must remain held when connection finishes closing"
                    );
                }
                "owner-released" => {
                    assert!(
                        !has_owner(&canonical, AccessMode::ReadWrite),
                        "owner claim must be released at owner-released milestone"
                    );
                    assert!(
                        !is_writer_lock_held(&canonical),
                        "OS companion writer lock must be released before owner-released milestone"
                    );
                }
                "exit-acked" => {
                    assert!(
                        !has_owner(&canonical, AccessMode::ReadWrite),
                        "owner claim must already be free before exit ack"
                    );
                    assert!(
                        !is_writer_lock_held(&canonical),
                        "OS companion writer lock must already be free before exit ack"
                    );
                }
                other => panic!("unexpected teardown event: {other}"),
            }
            let mut events = recorder.events.lock().expect("recorder lock");
            events.push(event);
            recorder.cv.notify_all();
        }));
    }

    fn wait_for_exit_ack(&self) -> Vec<&'static str> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = self.events.lock().expect("recorder lock");
        while !events.contains(&"exit-acked") {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .expect("timed out waiting for worker teardown exit-acked");
            let (guard, _) = self
                .cv
                .wait_timeout(events, remaining)
                .expect("recorder lock");
            events = guard;
        }
        events.clone()
    }

    fn snapshot(&self) -> Vec<&'static str> {
        self.events.lock().expect("recorder lock").clone()
    }
}

fn tenant_db_path(root: &Path, tenant: &str) -> std::path::PathBuf {
    canonical_database_path(&root.join("tenants").join(tenant).join("authority.sqlite3"))
        .expect("canonical tenant db path")
}

// ---------------------------------------------------------------------------
// I-000406: Unified internal ownership authority (MindStore + TenantDb)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mindstore_then_tenant_rw_open_on_same_db_is_refused() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let tenant_dir = root.join("tenants").join("acme");
    std::fs::create_dir_all(&tenant_dir).expect("create tenant dir");
    let db_path = tenant_dir.join("authority.sqlite3");

    let store = MindStore::open(&db_path)
        .await
        .expect("open direct MindStore");
    let canonical = canonical_database_path(&db_path).expect("canonical path");
    assert!(has_owner(&canonical, AccessMode::ReadWrite));
    assert!(is_writer_lock_held(&canonical));

    let authorities = match TenantAuthorities::open(root.clone()).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => panic!("open authorities: {reject:?}"),
    };
    match authorities.for_tenant("acme").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
            assert!(
                reject.message.contains("already open"),
                "expected already-open refusal, got: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => {
            panic!("TenantDb must not open a DB already owned ReadWrite by MindStore")
        }
    }

    // Direct owner continues serving unaffected.
    let mut lease = store.connection().acquire().await.expect("lease");
    let ok: i64 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&mut *lease)
        .await
        .expect("query");
    assert_eq!(ok, 1);
    drop(lease);

    // Once MindStore closes, TenantAuthorities can open the same DB cleanly.
    store.close().await;
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));

    let tenant = match authorities.for_tenant("acme").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("tenant reopen after close failed: {reject:?}"),
    };
    assert!(has_owner(&canonical, AccessMode::ReadWrite));
    assert!(is_writer_lock_held(&canonical));
    tenant.connection.close().await.expect("close tenant");
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
}

#[tokio::test]
async fn tenant_then_mindstore_rw_is_refused_and_read_only_coexists() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let authorities = match TenantAuthorities::open(root.clone()).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => panic!("open authorities: {reject:?}"),
    };
    let tenant = match authorities.for_tenant("acme").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("open tenant: {reject:?}"),
    };
    let canonical = tenant_db_path(&root, "acme");
    assert!(has_owner(&canonical, AccessMode::ReadWrite));
    assert!(is_writer_lock_held(&canonical));

    // Direct ReadWrite open meets the unified owner authority.
    let err = MindStore::open(&canonical)
        .await
        .err()
        .expect("direct RW open must be refused while TenantDb owns the DB");
    assert!(
        matches!(err, StoreError::AlreadyOpen(_)),
        "expected AlreadyOpen, got {err:?}"
    );

    // Direct ReadOnly open must NOT be blocked or false-refused by the existing RW owner.
    let reader = MindStore::open_with_mode(&canonical, OpenMode::ReadOnly)
        .await
        .expect("ReadOnly open must coexist with live ReadWrite TenantDb");
    assert_eq!(reader.access_mode(), AccessMode::ReadOnly);
    assert!(has_owner(&canonical, AccessMode::ReadOnly));
    assert!(has_owner(&canonical, AccessMode::ReadWrite));

    let mut lease = reader.connection().acquire().await.expect("reader lease");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&mut *lease)
        .await
        .expect("read migration count");
    assert!(count > 0);
    drop(lease);

    // Closing the reader drops only its ReadOnly claim, leaving the RW tenant intact.
    reader.close().await;
    assert!(!has_owner(&canonical, AccessMode::ReadOnly));
    assert!(has_owner(&canonical, AccessMode::ReadWrite));
    assert!(is_writer_lock_held(&canonical));

    tenant.connection.close().await.expect("close tenant");
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
}

#[tokio::test]
async fn tenant_cached_handle_and_surviving_clone_retain_unified_ownership() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let authorities = match TenantAuthorities::open(root.clone()).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => panic!("open authorities: {reject:?}"),
    };
    let first = match authorities.for_tenant("acme").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("first open: {reject:?}"),
    };
    let second = match authorities.for_tenant("acme").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("second open must return cached handle: {reject:?}"),
    };
    assert!(
        Arc::ptr_eq(&first, &second),
        "repeated calls on the same TenantAuthorities must return the cached TenantDb"
    );

    let survivor = first.connection.clone();
    let canonical = tenant_db_path(&root, "acme");
    drop(first);
    drop(second);
    drop(authorities);

    // Dropping TenantAuthorities and all TenantDb Arcs while a ConnectionHandle clone survives
    // must keep BOTH the unified owner claim and the OS writer lock held.
    assert!(has_owner(&canonical, AccessMode::ReadWrite));
    assert!(is_writer_lock_held(&canonical));
    assert!(matches!(
        MindStore::open(&canonical).await,
        Err(StoreError::AlreadyOpen(_))
    ));

    survivor.close().await.expect("close surviving clone");
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));

    MindStore::open(&canonical)
        .await
        .expect("reopen after surviving clone closed")
        .close()
        .await;
}

#[cfg(unix)]
#[tokio::test]
async fn tenant_cross_tenant_hardlink_symlink_and_standalone_hardlink_refused() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let authorities = match TenantAuthorities::open(root.clone()).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => panic!("open authorities: {reject:?}"),
    };
    let acme = match authorities.for_tenant("acme").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("open acme: {reject:?}"),
    };
    let acme_db = tenant_db_path(&root, "acme");

    // Cross-tenant hard link.
    let hard_dir = root.join("tenants").join("hardalias");
    std::fs::create_dir_all(&hard_dir).expect("create hardalias dir");
    std::fs::hard_link(&acme_db, hard_dir.join("authority.sqlite3")).expect("create hard link");
    match authorities.for_tenant("hardalias").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
            assert!(
                reject.message.contains("acme") && reject.message.contains("hardalias"),
                "refusal should name both tenants: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => panic!("cross-tenant hard link must be refused"),
    }

    // Cross-tenant symlink.
    let sym_dir = root.join("tenants").join("symalias");
    std::fs::create_dir_all(&sym_dir).expect("create symalias dir");
    std::os::unix::fs::symlink(&acme_db, sym_dir.join("authority.sqlite3"))
        .expect("create symlink");
    match authorities.for_tenant("symalias").await {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InternalError),
        SpokeResult::Ok(_) => panic!("cross-tenant symlink must be refused"),
    }

    // Standalone hard link to an external file (not claimed by another tenant).
    let external = temp.path().join("external.db");
    MindStore::open(&external)
        .await
        .expect("create external db")
        .close()
        .await;
    let standalone_dir = root.join("tenants").join("standalone");
    std::fs::create_dir_all(&standalone_dir).expect("create standalone dir");
    std::fs::hard_link(&external, standalone_dir.join("authority.sqlite3"))
        .expect("hard link external db");
    match authorities.for_tenant("standalone").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
            assert!(
                reject.message.contains("hard links"),
                "expected hard-link refusal, got: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => panic!("standalone hard-linked tenant DB must be refused"),
    }

    acme.connection.close().await.expect("close acme");
}

// ---------------------------------------------------------------------------
// I-000407: Worker-owned teardown ordering (close -> release -> ack exit)
// ---------------------------------------------------------------------------

#[test]
fn last_handle_drop_parked_closes_before_release_before_ack() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("last_drop_parked.db");
    let canonical = canonical_database_path(&path).expect("canonical path");
    let store = LocalExecutor::run(MindStore::open(&path)).expect("open store");
    let handle = store.connection();
    let recorder = TeardownRecorder::new();
    recorder.attach(&handle, canonical.clone());

    drop(store);
    drop(handle);

    let events = recorder.wait_for_exit_ack();
    assert_eq!(
        events,
        vec!["connection-closed", "owner-released", "exit-acked"]
    );
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
}

#[test]
fn last_handle_drop_with_lease_waits_then_closes_before_release_before_ack() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("last_drop_lease.db");
    let canonical = canonical_database_path(&path).expect("canonical path");
    let store = LocalExecutor::run(MindStore::open(&path)).expect("open store");
    let handle = store.connection();
    let recorder = TeardownRecorder::new();
    recorder.attach(&handle, canonical.clone());

    let lease = LocalExecutor::run(handle.acquire()).expect("acquire lease");
    drop(store);
    drop(handle);

    // While the lease lives, the worker must NOT close, release ownership, or unlock the OS lock.
    std::thread::sleep(Duration::from_millis(50));
    assert!(recorder.snapshot().is_empty());
    assert!(has_owner(&canonical, AccessMode::ReadWrite));
    assert!(is_writer_lock_held(&canonical));

    // Dropping the lease lets the worker finish teardown cleanly.
    drop(lease);
    let events = recorder.wait_for_exit_ack();
    assert_eq!(
        events,
        vec!["connection-closed", "owner-released", "exit-acked"]
    );
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
}

#[test]
fn worker_panic_unwind_parked_closes_before_release_before_ack() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("panic_parked.db");
    let canonical = canonical_database_path(&path).expect("canonical path");
    let store = LocalExecutor::run(MindStore::open(&path)).expect("open store");
    let handle = store.connection();
    let recorder = TeardownRecorder::new();
    recorder.attach(&handle, canonical.clone());

    handle.trigger_worker_panic();
    LocalExecutor::run(handle.close()).expect("close observes worker unwind exit");
    assert!(handle.is_exited());

    let events = recorder.wait_for_exit_ack();
    assert_eq!(
        events,
        vec!["connection-closed", "owner-released", "exit-acked"]
    );
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
    drop(store);
}

#[test]
fn worker_panic_unwind_with_lease_waits_then_closes_before_release_before_ack() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("panic_lease.db");
    let canonical = canonical_database_path(&path).expect("canonical path");
    let store = LocalExecutor::run(MindStore::open(&path)).expect("open store");
    let handle = store.connection();
    let recorder = TeardownRecorder::new();
    recorder.attach(&handle, canonical.clone());

    let lease = LocalExecutor::run(handle.acquire()).expect("acquire lease");
    handle.trigger_worker_panic();

    // Wait for ExitGuard to mark closed while awaiting the outstanding lease.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !handle.is_closed() {
        assert!(Instant::now() < deadline, "worker did not mark closed");
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        !handle.is_exited(),
        "ExitGuard must not acknowledge exit while lease holds open connection"
    );
    assert!(recorder.snapshot().is_empty());
    assert!(has_owner(&canonical, AccessMode::ReadWrite));
    assert!(is_writer_lock_held(&canonical));

    drop(lease);
    LocalExecutor::run(handle.close()).expect("close after lease return");
    assert!(handle.is_exited());

    let events = recorder.wait_for_exit_ack();
    assert_eq!(
        events,
        vec!["connection-closed", "owner-released", "exit-acked"]
    );
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
    drop(store);
}

#[test]
fn close_send_failure_still_closes_before_release_before_ack() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("close_send_fail.db");
    let canonical = canonical_database_path(&path).expect("canonical path");
    let store = LocalExecutor::run(MindStore::open(&path)).expect("open store");
    let handle = store.connection();
    let recorder = TeardownRecorder::new();
    recorder.attach(&handle, canonical.clone());

    handle.fail_next_close_send();
    LocalExecutor::run(handle.close()).expect("close completes via worker teardown");
    assert!(handle.is_exited());

    let events = recorder.wait_for_exit_ack();
    assert_eq!(
        events,
        vec!["connection-closed", "owner-released", "exit-acked"]
    );
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
    drop(store);
}

#[test]
fn wake_send_failure_still_closes_before_release_before_ack() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("wake_send_fail.db");
    let canonical = canonical_database_path(&path).expect("canonical path");
    let store = LocalExecutor::run(MindStore::open(&path)).expect("open store");
    let handle = store.connection();
    let recorder = TeardownRecorder::new();
    recorder.attach(&handle, canonical.clone());

    let lease = LocalExecutor::run(handle.acquire()).expect("acquire lease");
    handle.fail_next_wake_send();
    let err = LocalExecutor::run(handle.acquire())
        .err()
        .expect("wake failure must close and refuse acquire");
    assert!(matches!(err, StoreError::ConnectionClosed));
    assert!(handle.is_closed());
    assert!(
        !handle.is_exited(),
        "wake failure must not acknowledge exit before lease returns and closes"
    );
    assert!(has_owner(&canonical, AccessMode::ReadWrite));
    assert!(is_writer_lock_held(&canonical));

    drop(lease);
    LocalExecutor::run(handle.close()).expect("close resolves after worker teardown");
    assert!(handle.is_exited());

    let events = recorder.wait_for_exit_ack();
    assert_eq!(
        events,
        vec!["connection-closed", "owner-released", "exit-acked"]
    );
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
    drop(store);
}

#[tokio::test]
async fn startup_handover_send_failure_closes_and_releases_all_locks() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("root");
    let authorities = match TenantAuthorities::open(root.clone()).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => panic!("open authorities: {reject:?}"),
    };
    let tenant_dir = root.join("tenants").join("acme");
    std::fs::create_dir_all(&tenant_dir).expect("create tenant dir");
    let db_path = tenant_dir.join("authority.sqlite3");
    let canonical = canonical_database_path(&db_path).expect("canonical path");

    crate::tenants::run_tenant_worker_unclaimed_for_test("acme", &canonical, &authorities)
        .expect("unclaimed tenant startup settles cleanly");

    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
    drop(OpenLock::acquire(&canonical).expect("open lock released"));

    let db = match authorities.for_tenant("acme").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("subsequent open succeeds: {reject:?}"),
    };
    db.connection.close().await.expect("close tenant");
}

#[test]
fn panic_during_exit_guard_close_still_releases_owner_and_acks_exit() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("close_panic.db");
    let canonical = canonical_database_path(&path).expect("canonical path");
    let store = LocalExecutor::run(MindStore::open(&path)).expect("open store");
    let handle = store.connection();
    let recorder = TeardownRecorder::new();
    recorder.attach(&handle, canonical.clone());

    handle.panic_in_close();
    LocalExecutor::run(handle.close()).expect("close completes despite panic in Phase 3");
    assert!(handle.is_exited());

    let events = recorder.wait_for_exit_ack();
    assert_eq!(
        events,
        vec!["connection-closed", "owner-released", "exit-acked"]
    );
    assert!(!has_owner(&canonical, AccessMode::ReadWrite));
    assert!(!is_writer_lock_held(&canonical));
    drop(store);
}
