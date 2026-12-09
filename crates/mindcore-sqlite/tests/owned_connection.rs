//! One owned connection per handle: lifecycle, deadline-bound acquisition, close and `Send` leases.
//!
//! Every case runs on a bare executor — `LocalExecutor` or `futures_executor` — with no runtime
//! entered, which is the consumer surface Q02 accepts. Contended acquisitions are polled by hand
//! on the calling thread, so no case leans on a sleep to decide when a waiter registered.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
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

/// Counts wakes, so a case can prove a parked future was woken instead of re-polled on a timer.
struct Counter(AtomicUsize);

impl Wake for Counter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn counting_waker() -> (Arc<Counter>, Waker) {
    let counter = Arc::new(Counter(AtomicUsize::new(0)));
    (Arc::clone(&counter), Waker::from(counter))
}

/// One poll of a future the case drives by hand, on the case's own thread.
fn poll_once<F: Future>(future: &mut Pin<Box<F>>, waker: &Waker) -> Poll<F::Output> {
    future.as_mut().poll(&mut Context::from_waker(waker))
}

fn open(path: &std::path::Path) -> MindStore {
    LocalExecutor::run(MindStore::open(path)).expect("open the store")
}

/// Runs one statement on a fresh lease, then returns the connection.
fn execute(handle: &ConnectionHandle, statement: &'static str) {
    futures_executor::block_on(async {
        let mut lease = handle.acquire().await.expect("a lease");
        sqlx::query(statement)
            .execute(&mut *lease)
            .await
            .expect("run the statement");
    });
}

/// Reads one integer on a fresh lease, then returns the connection.
fn query_i64(handle: &ConnectionHandle, statement: &'static str) -> i64 {
    futures_executor::block_on(async {
        let mut lease = handle.acquire().await.expect("a lease");
        sqlx::query_scalar(statement)
            .fetch_one(&mut *lease)
            .await
            .expect("read the scalar")
    })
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

/// A contended acquisition yields instead of parking the thread that must release the lease.
#[test]
fn a_contended_acquire_leaves_the_polling_thread_free() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

    let (wakes, waker) = counting_waker();
    let mut contended = Box::pin(handle.acquire_with_timeout(Duration::from_secs(5)));
    assert!(
        poll_once(&mut contended, &waker).is_pending(),
        "the contended acquisition yields to the executor instead of blocking it"
    );
    assert_eq!(wakes.0.load(Ordering::SeqCst), 0, "nothing woke it yet");

    // The same thread can now run the release that the blocked design could never reach.
    drop(held);
    assert_eq!(
        wakes.0.load(Ordering::SeqCst),
        1,
        "the returning lease wakes the waiter exactly once"
    );
    match poll_once(&mut contended, &waker) {
        Poll::Ready(Ok(lease)) => drop(lease),
        other => panic!(
            "the woken acquisition is served, not timed out: {:?}",
            other.map(|outcome| outcome.is_ok())
        ),
    }
    LocalExecutor::run(store.close());
}

/// Close yields while a lease is outstanding, so the thread that holds it can still run.
#[test]
fn a_close_leaves_the_polling_thread_free() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the outstanding lease");

    let (wakes, waker) = counting_waker();
    let mut close = Box::pin(handle.close());
    assert!(
        poll_once(&mut close, &waker).is_pending(),
        "close waits for the lease without blocking the polling thread"
    );
    assert!(handle.is_closed(), "the close request is visible at once");
    assert!(
        matches!(
            futures_executor::block_on(handle.acquire()),
            Err(StoreError::ConnectionClosed)
        ),
        "a closing handle refuses new acquisitions while it drains"
    );

    drop(held);
    assert!(
        wakes.0.load(Ordering::SeqCst) > 0,
        "the lease drain woke close"
    );
    LocalExecutor::run(close).expect("close succeeds once the lease returned");
    assert!(handle.is_closed());
}

/// An acquisition whose deadline elapsed never takes the connection a late check-in returns.
#[test]
fn an_expired_waiter_does_not_take_the_returned_connection() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

    let (_, waker) = counting_waker();
    let mut expired = Box::pin(handle.acquire_with_timeout(Duration::from_millis(25)));
    assert!(
        poll_once(&mut expired, &waker).is_pending(),
        "the waiter is queued behind the lease"
    );
    // Past the deadline and still unpolled: the check-in below is the race under test.
    std::thread::sleep(Duration::from_millis(75));
    drop(held);

    assert!(
        matches!(
            poll_once(&mut expired, &waker),
            Poll::Ready(Err(StoreError::AcquireTimeout))
        ),
        "the expired waiter reports its deadline instead of taking the connection"
    );
    let lease = futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
        .expect("the returned connection is still available");
    drop(lease);
    LocalExecutor::run(store.close());
}

/// A cancelled acquisition leaves the queue, so the next waiter is not stalled behind it.
#[test]
fn a_cancelled_acquisition_leaves_the_queue() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

    let (_, waker) = counting_waker();
    let mut cancelled = Box::pin(handle.acquire_with_timeout(Duration::from_secs(30)));
    assert!(poll_once(&mut cancelled, &waker).is_pending());
    drop(cancelled);
    drop(held);

    let lease = futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
        .expect("the connection is not held by the cancelled waiter");
    drop(lease);
    LocalExecutor::run(store.close());
}

/// Re-polling a pending future replaces its waker: an idle wait keeps one registration, and the
/// wake reaches the current waker only.
#[test]
fn repeated_pending_polls_keep_one_waker_per_future() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

    let (replaced, replaced_waker) = counting_waker();
    let (current, current_waker) = counting_waker();
    let mut waiter = Box::pin(handle.acquire_with_timeout(Duration::from_secs(30)));
    for _ in 0..32 {
        assert!(poll_once(&mut waiter, &replaced_waker).is_pending());
    }
    for _ in 0..32 {
        assert!(poll_once(&mut waiter, &current_waker).is_pending());
    }

    // The lease return wakes on this thread, so the count is settled when the drop returns.
    drop(held);
    assert_eq!(
        replaced.0.load(Ordering::SeqCst),
        0,
        "a replaced waker is never woken"
    );
    assert_eq!(
        current.0.load(Ordering::SeqCst),
        1,
        "one pending future holds one registration"
    );
    let lease = futures_executor::block_on(waiter).expect("the woken waiter takes the connection");
    drop(lease);
    LocalExecutor::run(store.close());
}

/// A cancelled poller takes its waker with it, so a later state change wakes nobody for it.
#[test]
fn a_cancelled_poller_leaves_no_waker_behind() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

    let (wakes, waker) = counting_waker();
    let mut waiter = Box::pin(handle.acquire_with_timeout(Duration::from_secs(30)));
    assert!(poll_once(&mut waiter, &waker).is_pending());
    drop(waiter);

    drop(held);
    assert_eq!(
        wakes.0.load(Ordering::SeqCst),
        0,
        "a cancelled poller is not woken"
    );
    let lease = futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
        .expect("the connection is free");
    drop(lease);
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

/// A waiter already queued when close resolves answers the closed error, never a lease.
#[test]
fn close_wakes_a_queued_waiter_with_the_closed_error() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the outstanding lease");

    // Queued, woken by hand: the state under test is a waiter that registered before the close.
    let (wakes, waker) = counting_waker();
    let mut waiter = Box::pin(handle.acquire_with_timeout(Duration::from_secs(5)));
    assert!(
        poll_once(&mut waiter, &waker).is_pending(),
        "the waiter is queued before the close"
    );

    let closer = {
        let handle = handle.clone();
        std::thread::spawn(move || futures_executor::block_on(handle.close()))
    };
    // Close records the request and then wakes the queued waiter; wait for the wake itself, not
    // for the flag that is published just before it.
    wait_until(|| wakes.0.load(Ordering::SeqCst) > 0);
    assert!(handle.is_closed(), "the close request is visible");
    assert!(
        matches!(
            poll_once(&mut waiter, &waker),
            Poll::Ready(Err(StoreError::ConnectionClosed))
        ),
        "a waiter behind a close answers the closed error"
    );

    drop(held);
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
    assert!(matches!(
        futures_executor::block_on(handle.acquire_with_timeout(Duration::ZERO)),
        Err(StoreError::InvalidAcquireTimeout)
    ));
    LocalExecutor::run(store.close());
}

/// A lease may be held across an await, so a transaction borrowing it stays `Send`.
#[test]
fn a_transaction_on_a_lease_stays_send() {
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
    LocalExecutor::run(store.close());
}

/// A rolled-back transaction discards the row it staged on the one connection.
#[test]
fn a_lease_rolls_back_a_staged_row() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE rollback_probe (v INTEGER NOT NULL)");

    futures_executor::block_on(async {
        let mut lease = handle.acquire().await.expect("the lease");
        let mut transaction = lease.transaction().await.expect("a transaction");
        sqlx::query("INSERT INTO rollback_probe (v) VALUES (7)")
            .execute(&mut *transaction)
            .await
            .expect("stage the row");
        let staged: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM rollback_probe")
            .fetch_one(&mut *transaction)
            .await
            .expect("count the staged row");
        assert_eq!(staged, 1, "the transaction sees its staged row");
        transaction.rollback().await.expect("roll back");
    });

    let count: i64 = query_i64(&handle, "SELECT COUNT(*) FROM rollback_probe");
    assert_eq!(count, 0, "the rollback discarded the staged row");
    LocalExecutor::run(store.close());
}

/// Queued acquisitions are served in arrival order; a newcomer never barges ahead.
///
/// Each waiter is polled once before the next one exists, so the ticket order is the loop order
/// rather than a scheduling guess.
#[test]
fn queued_acquirers_are_served_in_arrival_order() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut waiters = Vec::new();
    let mut starts = Vec::new();
    for index in 0..3 {
        let (queued_tx, queued_rx) = channel();
        let (start_tx, start_rx) = channel::<()>();
        let handle = handle.clone();
        let order = Arc::clone(&order);
        waiters.push(std::thread::spawn(move || {
            // Polled once before the next waiter exists: the ticket order is the loop order.
            let (_, waker) = counting_waker();
            let mut future = Box::pin(handle.acquire_with_timeout(Duration::from_secs(5)));
            assert!(
                poll_once(&mut future, &waker).is_pending(),
                "the waiter is queued behind the lease"
            );
            queued_tx.send(()).expect("signal the registration");
            start_rx.recv().expect("the start token");
            let lease = futures_executor::block_on(future).expect("a queued lease");
            order.lock().expect("order lock").push(index);
            drop(lease);
        }));
        queued_rx.recv().expect("the waiter registered");
        starts.push(start_tx);
    }
    for start in starts {
        start.send(()).expect("release the waiters");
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
    let right_handle = right.connection();
    for (handle, value) in [(&left_handle, 11), (&right_handle, 22)] {
        execute(handle, "CREATE TABLE isolation_probe (v INTEGER NOT NULL)");
        futures_executor::block_on(async {
            let mut lease = handle.acquire().await.expect("a lease");
            sqlx::query("INSERT INTO isolation_probe (v) VALUES (?)")
                .bind(value)
                .execute(&mut *lease)
                .await
                .expect("write the store's own row");
        });
    }

    LocalExecutor::run(left.close());
    assert!(left_handle.is_closed());
    let right_value: i64 = query_i64(&right_handle, "SELECT v FROM isolation_probe");
    assert_eq!(right_value, 22, "the surviving store serves its own row");
    LocalExecutor::run(right.close());

    // The closed store's row survives its close: the file reopens with the value it wrote.
    let reopened = open(&left_path);
    let left_value: i64 = query_i64(&reopened.connection(), "SELECT v FROM isolation_probe");
    assert_eq!(left_value, 11, "the closed store's row persisted");
    LocalExecutor::run(reopened.close());

    // A handle dropped without close still releases its connection: the file reopens at once.
    let dropped = open(&left_path);
    let dropped_handle = dropped.connection();
    execute(
        &dropped_handle,
        "CREATE TABLE dropped_probe (v INTEGER NOT NULL)",
    );
    futures_executor::block_on(async {
        let mut lease = dropped_handle.acquire().await.expect("a lease");
        sqlx::query("INSERT INTO dropped_probe (v) VALUES (33)")
            .execute(&mut *lease)
            .await
            .expect("write before the drop");
    });
    drop(dropped);
    drop(dropped_handle);
    let reopened = open(&left_path);
    let dropped_value: i64 = query_i64(&reopened.connection(), "SELECT v FROM dropped_probe");
    assert_eq!(
        dropped_value, 33,
        "the connection dropped without close was released"
    );
    LocalExecutor::run(reopened.close());
}
