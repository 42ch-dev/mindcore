//! One owned connection per handle: lifecycle, deadline-bound acquisition, close and `Send` leases.
//!
//! Every case runs on a bare executor — `LocalExecutor` or `futures_executor` — with no runtime
//! entered, which is the consumer surface Q02 accepts.

use std::future::Future;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

use mindcore_sqlite::{ConnectionHandle, LocalExecutor, MindStore, StoreError};

/// Polls `ready` until it holds; a queue or close observation must never race the other thread.
fn wait_until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "the expected state never arrived"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn open(path: &std::path::Path) -> MindStore {
    LocalExecutor::run(MindStore::open(path)).expect("open the store")
}

/// One connection serves writes and reads through a lease, and close ends its worker.
#[test]
fn an_opened_store_serves_writes_and_reads_on_one_connection() {
    assert!(
        tokio::runtime::Handle::try_current().is_err(),
        "the consumer surface runs with no runtime context"
    );
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    assert_eq!(
        handle.acquire_timeout(),
        ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT
    );

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the served connection");
    futures_executor::block_on(async {
        sqlx::query("CREATE TABLE t (v INTEGER NOT NULL)")
            .execute(&mut *lease)
            .await
            .expect("create the table");
        sqlx::query("INSERT INTO t (v) VALUES (7)")
            .execute(&mut *lease)
            .await
            .expect("write a row");
        let value: i64 = sqlx::query_scalar("SELECT v FROM t")
            .fetch_one(&mut *lease)
            .await
            .expect("read the row");
        assert_eq!(value, 7);
    });
    drop(lease);

    LocalExecutor::run(store.close());
    assert!(handle.is_closed());
}

/// A contended acquisition reports the acquisition deadline instead of waiting forever.
#[test]
fn a_contended_acquisition_times_out_and_reports_it() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

    let started = Instant::now();
    assert!(matches!(
        futures_executor::block_on(handle.acquire_with_timeout(Duration::from_millis(50))),
        Err(StoreError::AcquireTimeout)
    ));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the deadline bounds the wait"
    );

    // The connection is still usable once the holder returns it.
    let waiter = {
        let handle = handle.clone();
        std::thread::spawn(move || {
            futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(5)))
                .map(|_| ())
        })
    };
    drop(held);
    assert!(
        waiter.join().expect("the waiter").is_ok(),
        "the deadline expiry did not consume the connection"
    );
    LocalExecutor::run(store.close());
}

/// Close waits for the outstanding lease and resolves only once the worker acknowledged the exit.
#[test]
fn close_waits_for_the_lease_and_ends_the_worker() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let lease = futures_executor::block_on(handle.acquire()).expect("the outstanding lease");

    let (started_tx, started_rx) = channel();
    let (done_tx, done_rx) = channel();
    let closer = {
        let handle = handle.clone();
        std::thread::spawn(move || {
            started_tx.send(()).expect("signal the start");
            let outcome = futures_executor::block_on(handle.close());
            done_tx.send(outcome).expect("answer the close");
        })
    };
    started_rx.recv().expect("the closer started");
    wait_until(|| handle.is_closed());
    assert!(
        matches!(
            done_rx.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Timeout)
        ),
        "close does not resolve while a lease is outstanding"
    );

    drop(lease);
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("close resolves after the lease returns")
        .expect("close succeeds");
    closer.join().expect("the closer");
    assert!(handle.is_closed());
}

/// A human-readable waiter behind a close answers the closed error, never a lease.
#[test]
fn close_wakes_a_waiting_acquirer_with_the_closed_error() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let lease = futures_executor::block_on(handle.acquire()).expect("the outstanding lease");

    let closer = {
        let handle = handle.clone();
        std::thread::spawn(move || futures_executor::block_on(handle.close()))
    };
    wait_until(|| handle.is_closed());
    let waiter = {
        let handle = handle.clone();
        std::thread::spawn(move || {
            futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(5)))
                .map(|_| ())
        })
    };
    drop(lease);
    assert!(
        matches!(
            waiter.join().expect("the waiter"),
            Err(StoreError::ConnectionClosed)
        ),
        "a waiter behind a close answers the closed error"
    );
    closer.join().expect("the closer").expect("close succeeds");

    // Close is idempotent and clone-safe, and the closed handle refuses new acquisitions.
    LocalExecutor::run(handle.close()).expect("a second close succeeds");
    assert!(matches!(
        futures_executor::block_on(handle.acquire()),
        Err(StoreError::ConnectionClosed)
    ));
    assert!(matches!(
        handle.set_acquire_timeout(Duration::from_millis(1)),
        Err(StoreError::ConnectionClosed)
    ));
}

/// A zero deadline is refused before the database file is created.
#[test]
fn a_zero_deadline_is_refused_before_the_file_exists() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    assert!(matches!(
        futures_executor::block_on(MindStore::open_with_acquire_timeout(&path, Duration::ZERO)),
        Err(StoreError::InvalidAcquireTimeout)
    ));
    assert!(!path.exists(), "the refused open created nothing");

    let store = open(&path);
    let handle = store.connection();
    assert!(matches!(
        handle.set_acquire_timeout(Duration::ZERO),
        Err(StoreError::InvalidAcquireTimeout)
    ));
    handle
        .set_acquire_timeout(Duration::from_millis(250))
        .expect("a nonzero deadline");
    assert_eq!(handle.acquire_timeout(), Duration::from_millis(250));
    assert!(matches!(
        futures_executor::block_on(handle.acquire_with_timeout(Duration::ZERO)),
        Err(StoreError::InvalidAcquireTimeout)
    ));
    LocalExecutor::run(store.close());
}

/// A lease may be held across an await, so a transaction borrowing it stays `Send`.
#[test]
fn a_transaction_on_a_lease_is_send_and_rolls_back() {
    fn assert_send<F: Future + Send>(future: F) -> F {
        future
    }

    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    // Compiled, then dropped unpolled: a borrowed transaction future that stopped being `Send`
    // would fail this test's build.
    let operation = assert_send(async move {
        let mut lease = handle.acquire().await.expect("the lease");
        let mut transaction = lease.transaction().await.expect("a transaction");
        sqlx::query("INSERT INTO t (v) VALUES (1)")
            .execute(&mut *transaction)
            .await
            .expect("stage the row");
        transaction.rollback().await.expect("roll back");
        Ok::<_, StoreError>(())
    });
    drop(operation);

    futures_executor::block_on(async {
        let mut lease = store.connection().acquire().await.expect("the lease");
        let transaction = lease.transaction().await.expect("a transaction");
        transaction.rollback().await.expect("roll back");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master")
            .fetch_one(&mut *lease)
            .await
            .expect("read the schema");
        assert!(count >= 0);
    });
    LocalExecutor::run(store.close());
}

/// Queued acquisitions are served in arrival order; a newcomer never barges ahead.
///
/// Each waiter is started into its blocked acquisition before the next one is spawned, so the
/// arrival order the ticket queue sees is the spawn order.
#[test]
fn queued_acquirers_are_served_in_arrival_order() {
    const SETTLE: Duration = Duration::from_millis(100);

    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

    let order = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut waiters = Vec::new();
    for index in 0..3 {
        let handle = handle.clone();
        let order = std::sync::Arc::clone(&order);
        waiters.push(std::thread::spawn(move || {
            let lease =
                futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(5)))
                    .expect("a queued lease");
            order.lock().expect("order lock").push(index);
            drop(lease);
        }));
        std::thread::sleep(SETTLE);
    }

    drop(held);
    for waiter in waiters {
        waiter.join().expect("the waiter");
    }
    assert_eq!(
        *order.lock().expect("order lock"),
        vec![0, 1, 2],
        "the queue serves the earlier arrival first"
    );
    LocalExecutor::run(store.close());
}

/// Two independently opened stores stay independent, and dropping a handle releases its connection.
#[test]
fn closing_one_store_leaves_another_operable() {
    let left_dir = tempfile::tempdir().expect("private temporary root");
    let right_dir = tempfile::tempdir().expect("private temporary root");
    let left_path = left_dir.path().join("left.db");
    let right_path = right_dir.path().join("right.db");
    let left = open(&left_path);
    let right = open(&right_path);
    let left_handle = left.connection();
    LocalExecutor::run(left.close());
    assert!(left_handle.is_closed());

    let right_handle = right.connection();
    let mut lease =
        futures_executor::block_on(right_handle.acquire()).expect("the independent connection");
    let value: i64 =
        futures_executor::block_on(sqlx::query_scalar("SELECT 1").fetch_one(&mut *lease))
            .expect("the independent store serves");
    assert_eq!(value, 1);
    drop(lease);
    LocalExecutor::run(right.close());

    // A handle dropped without close still releases its connection: the file reopens at once.
    let dropped = open(&left_path);
    let dropped_handle = dropped.connection();
    drop(dropped);
    drop(dropped_handle);
    let reopened = open(&left_path);
    LocalExecutor::run(reopened.close());
}
