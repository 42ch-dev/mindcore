//! One owned connection per handle: lifecycle, deadline-bound acquisition, close and `Send` leases.
//!
//! Every case runs on a bare executor — `LocalExecutor` or `futures_executor` — with no runtime
//! entered, which is the consumer surface Q02 accepts. Contended acquisitions are polled by hand
//! on the calling thread, so no case leans on a sleep to decide when a waiter registered.

use std::any::Any;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use mindcore_spi::retrieval::{RetrievalChannel, RetrievalInput, VectorQuery, VisibleSet};
use mindcore_spi::EmbeddingIdentity;
use mindcore_spi::{
    off_caller_owned, Blocking, BlockingJoin, BlockingOutcome, Cancelled, DeadlineTimer,
    HostServices, Timer,
};
use mindcore_sqlite::{ConnectionHandle, LocalExecutor, MindStore, StoreError, TransactionGuard};
use spoke_operations::{SpokeRejectCode, SpokeResult};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::Connection as _;
use sqlx::{Sqlite, Transaction};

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
fn poll_once<F: Future + ?Sized>(future: &mut Pin<Box<F>>, waker: &Waker) -> Poll<F::Output> {
    future.as_mut().poll(&mut Context::from_waker(waker))
}

fn open(path: &std::path::Path) -> MindStore {
    LocalExecutor::run(MindStore::open(path)).expect("open the store")
}

/// Reopens a file whose last handle was dropped.
///
/// The drop only asks the worker to exit: the claim on the file is carried by that worker and is
/// free once it has actually finished, so the reopen polls, bounded, instead of assuming the
/// teardown ran on the dropping thread. Any error other than the claim still standing fails at
/// once, and a claim that never clears fails with the path the test waited on.
fn open_until_released(path: &std::path::Path) -> MindStore {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match LocalExecutor::run(MindStore::open(path)) {
            Ok(store) => return store,
            Err(StoreError::AlreadyOpen(_)) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!(
                "the dropped store never released {}: {error:?}",
                path.display()
            ),
        }
    }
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

    // A handle dropped without close still releases its connection, but the drop only schedules the
    // worker's exit: the file reopens once the worker has released its claim, which the reopen
    // waits for.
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
    let reopened = open_until_released(&left_path);
    let dropped_value: i64 = query_i64(&reopened.connection(), "SELECT v FROM dropped_probe");
    assert_eq!(
        dropped_value, 33,
        "the connection dropped without close was released"
    );
    LocalExecutor::run(reopened.close());
}

/// A host worker that runs its job on a thread of its own, so a caller's future can be dropped
/// while the job still owns the connection. The job starts before `call` returns, as the seam
/// requires.
struct Deferred;

/// One job's erased answer.
type ErasedOutcome = Result<Box<dyn Any + Send>, BlockingJoin>;

/// The slot's contents: the answer once written, and the waker waiting for it.
#[derive(Default)]
struct SlotState {
    outcome: Option<ErasedOutcome>,
    waker: Option<Waker>,
}

/// One job's erased answer, written by its thread and read by the host's future.
#[derive(Default)]
struct OutcomeSlot {
    state: std::sync::Mutex<SlotState>,
}

impl OutcomeSlot {
    fn set(&self, outcome: ErasedOutcome) {
        let mut state = self.state.lock().expect("the outcome slot");
        state.outcome = Some(outcome);
        let waker = state.waker.take();
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// The future a [`Deferred`] worker hands out: ready once the job thread wrote its answer.
struct SlotFuture {
    slot: Arc<OutcomeSlot>,
}

impl Future for SlotFuture {
    type Output = ErasedOutcome;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.slot.state.lock().expect("the outcome slot");
        if let Some(outcome) = state.outcome.take() {
            return Poll::Ready(outcome);
        }
        state.waker = Some(context.waker().clone());
        Poll::Pending
    }
}

impl Blocking for Deferred {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>> {
        let slot = Arc::new(OutcomeSlot::default());
        let writer = Arc::clone(&slot);
        std::thread::spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(job)).map_err(BlockingJoin::new);
            writer.set(outcome);
        });
        BlockingOutcome::new(Box::pin(SlotFuture { slot }))
    }
}

/// A timer that never fires: these cases observe no deadline of their own.
struct NeverTimer;

impl Timer for NeverTimer {
    fn sleep(&self, _duration: Duration) -> DeadlineTimer {
        DeadlineTimer::new(Box::pin(std::future::pending()))
    }
}

/// Runs one `run_blocking` job with the cancellation mark an accepted Q01 submission would hand
/// it, on the explicit single-threaded host.
fn run_blocking_job<R: Send + 'static>(
    handle: &ConnectionHandle,
    job: impl FnOnce(Cancelled) -> R + Send + 'static,
) -> Result<R, StoreError> {
    let handle = handle.clone();
    futures_executor::block_on(off_caller_owned(
        &HostServices::single_threaded(),
        move |cancelled| handle.run_blocking(cancelled, job),
    ))
    .expect("the inline host accepts and finishes the job")
}

/// The job owns the only connection for its whole run: a second acquisition cannot be served,
/// and the lease is returned when it finishes.
#[test]
fn a_run_blocking_job_holds_the_only_connection() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();

    let job_handle = handle.clone();
    let reentry = run_blocking_job(&handle, move |mark| {
        assert!(!mark.is_cancelled(), "an accepted job starts uncancelled");
        LocalExecutor::run(job_handle.acquire_with_timeout(Duration::from_millis(25))).map(|_| ())
    })
    .expect("the job runs on the served connection");
    assert!(
        matches!(reentry, Err(StoreError::AcquireTimeout)),
        "a job holding the lease cannot acquire the handle again, and no second connection exists"
    );

    let lease = futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
        .expect("the job returned its lease");
    drop(lease);
    LocalExecutor::run(store.close());
}

/// A job that cannot acquire owns no connection and does not run; the failure is reported.
#[test]
fn a_run_blocking_job_is_refused_when_the_connection_is_held() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    handle
        .set_acquire_timeout(Duration::from_millis(25))
        .expect("a nonzero deadline");
    let held = futures_executor::block_on(handle.acquire()).expect("the held lease");

    let ran = Arc::new(AtomicUsize::new(0));
    let job_ran = Arc::clone(&ran);
    let outcome = run_blocking_job(&handle, move |_| {
        job_ran.fetch_add(1, Ordering::SeqCst);
    });
    assert!(
        matches!(outcome, Err(StoreError::AcquireTimeout)),
        "the acquisition failure is reported instead of the job running elsewhere"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "a job that never acquired did not run"
    );

    drop(held);
    let lease = futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
        .expect("the refused job left the connection free");
    drop(lease);
    LocalExecutor::run(store.close());
}

/// The handle and its job cross a worker boundary: both are `Send`, and the job returns a value.
#[test]
fn a_run_blocking_job_crosses_a_thread() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();

    let job_handle = handle.clone();
    let answer = std::thread::spawn(move || run_blocking_job(&job_handle, move |_mark| 41 + 1))
        .join()
        .expect("the job thread");
    assert_eq!(answer.expect("the job runs"), 42);
    LocalExecutor::run(store.close());
}

/// Dropping the awaiting caller only raises the mark: the accepted job still owns the lease until
/// it finishes, observes the cancellation, and returns the connection afterwards.
#[test]
fn a_dropped_caller_only_marks_cancellation() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let services = HostServices::new(Arc::new(NeverTimer), Arc::new(Deferred));

    let (started_tx, started_rx) = channel();
    let (release_tx, release_rx) = channel::<()>();
    let (saw_tx, saw_rx) = channel();
    let job_handle = handle.clone();
    let awaiting = off_caller_owned(&services, move |cancelled: Cancelled| {
        job_handle.run_blocking(cancelled, move |mark| {
            started_tx.send(()).expect("signal the start");
            release_rx.recv().expect("the release token");
            saw_tx.send(mark.is_cancelled()).expect("report the mark");
        })
    });

    let (_, waker) = counting_waker();
    let mut awaiting = Box::pin(awaiting);
    assert!(
        poll_once(&mut awaiting, &waker).is_pending(),
        "the job is accepted and still running"
    );
    started_rx.recv().expect("the job started");
    drop(awaiting);

    // The drop raised the mark and nothing else: the job still holds the only connection.
    assert!(
        matches!(
            futures_executor::block_on(handle.acquire_with_timeout(Duration::from_millis(25))),
            Err(StoreError::AcquireTimeout)
        ),
        "a dropped caller releases no lease"
    );
    release_tx.send(()).expect("let the job finish");
    assert!(
        saw_rx.recv().expect("the job's observation"),
        "the job observes the cancellation and decides for itself"
    );

    let lease = futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
        .expect("the job returned the lease after finishing its own cleanup");
    drop(lease);
    LocalExecutor::run(store.close());
}

/// Close waits for a running `run_blocking` job: the job's lease is the connection's last owner.
#[test]
fn close_waits_for_a_run_blocking_job() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let services = HostServices::new(Arc::new(NeverTimer), Arc::new(Deferred));

    let (started_tx, started_rx) = channel();
    let (release_tx, release_rx) = channel::<()>();
    let job_handle = handle.clone();
    let awaiting = off_caller_owned(&services, move |cancelled: Cancelled| {
        job_handle.run_blocking(cancelled, move |_mark| {
            started_tx.send(()).expect("signal the start");
            release_rx.recv().expect("the release token");
        })
    });
    let (_, waker) = counting_waker();
    let mut awaiting = Box::pin(awaiting);
    assert!(poll_once(&mut awaiting, &waker).is_pending());
    started_rx.recv().expect("the job started");

    let (done_tx, done_rx) = channel();
    let closer = {
        let handle = handle.clone();
        std::thread::spawn(move || {
            let outcome = futures_executor::block_on(handle.close());
            done_tx.send(outcome).expect("answer the close");
        })
    };
    wait_until(|| handle.is_closed());
    assert!(
        matches!(
            done_rx.recv_timeout(Duration::from_millis(100)),
            Err(RecvTimeoutError::Timeout)
        ),
        "close does not resolve while the job holds the lease"
    );

    release_tx.send(()).expect("let the job finish");
    done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("close resolves after the job returns the lease")
        .expect("close succeeds");
    closer.join().expect("the closer");
    assert!(matches!(
        futures_executor::block_on(handle.acquire()),
        Err(StoreError::ConnectionClosed)
    ));
}

/// A panic in the job unwinds through the lease: the connection returns and the store stays open.
#[test]
fn a_panicking_run_blocking_job_returns_the_lease() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    let services = HostServices::new(Arc::new(NeverTimer), Arc::new(Deferred));

    let job_handle = handle.clone();
    let outing = futures_executor::block_on(off_caller_owned(&services, move |cancelled| {
        job_handle.run_blocking(cancelled, |_mark| panic!("the job panics"))
    }));
    assert!(
        outing.is_err(),
        "the host answers the panic as a join failure, never as a value"
    );

    let lease = futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
        .expect("the unwind returned the lease before the host answered");
    drop(lease);
    assert!(
        !handle.is_closed(),
        "a panic alone does not retire the connection"
    );
    LocalExecutor::run(store.close());
}

/// A retired lease closes the handle: the quarantine of an unproven connection, and no reuse.
#[test]
fn a_retired_lease_closes_the_handle() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    lease.retire();
    drop(lease);
    assert!(handle.is_closed(), "a retired connection closes its handle");
    assert!(
        matches!(
            futures_executor::block_on(handle.acquire()),
            Err(StoreError::ConnectionClosed)
        ),
        "a later acquisition cannot reuse the retired connection"
    );
    futures_executor::block_on(handle.close()).expect("the retired connection closed cleanly");
}

/// A fenced commit is observed, keeps the row, and leaves the connection serving.
#[test]
fn a_fenced_commit_keeps_the_connection_serving() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE commit_probe (v INTEGER NOT NULL)");

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    lease
        .fenced_until(
            Instant::now() + Duration::from_secs(5),
            |transaction| {
                futures_executor::block_on(
                    sqlx::query("INSERT INTO commit_probe (v) VALUES (7)")
                        .execute(&mut **transaction),
                )
                .expect("stage the row");
            },
            |_| true,
        )
        .expect("the commit is observed");
    drop(lease);

    assert_eq!(
        query_i64(&handle, "SELECT COUNT(*) FROM commit_probe"),
        1,
        "an observed commit keeps its row"
    );
    assert!(
        !handle.is_closed(),
        "an observed commit leaves the connection serving"
    );
    LocalExecutor::run(store.close());
}

/// A fenced rollback is observed and discards the staged row on the same connection.
#[test]
fn a_fenced_rollback_discards_the_staged_row() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(
        &handle,
        "CREATE TABLE rollback_decision (v INTEGER NOT NULL)",
    );

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    lease
        .fenced_until(
            Instant::now() + Duration::from_secs(5),
            |transaction| {
                futures_executor::block_on(
                    sqlx::query("INSERT INTO rollback_decision (v) VALUES (7)")
                        .execute(&mut **transaction),
                )
                .expect("stage the row");
            },
            |_| false,
        )
        .expect("the rollback is observed");
    drop(lease);

    assert_eq!(
        query_i64(&handle, "SELECT COUNT(*) FROM rollback_decision"),
        0,
        "an observed rollback discards its row"
    );
    assert!(!handle.is_closed(), "a rollback is a terminal answer");
    LocalExecutor::run(store.close());
}

/// A failing terminal statement is reported rather than swallowed by SQLx's queued rollback, and
/// the unproven connection is retired instead of reused.
#[test]
fn a_failed_commit_is_reported_and_retires_the_connection() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE parent (id INTEGER PRIMARY KEY)");
    execute(
        &handle,
        "CREATE TABLE child (\
             id INTEGER PRIMARY KEY, \
             parent INTEGER NOT NULL REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED\
         )",
    );

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    let outcome = lease.fenced_until(
        Instant::now() + Duration::from_secs(5),
        |transaction| {
            futures_executor::block_on(
                sqlx::query("INSERT INTO child (id, parent) VALUES (1, 99)")
                    .execute(&mut **transaction),
            )
            .expect("stage the orphaned row");
        },
        |_| true,
    );
    assert!(
        lease.is_retired(),
        "the deferred COMMIT failure is observable while the lease is still held"
    );
    drop(lease);

    assert!(
        matches!(
            &outcome,
            Err(StoreError::Sqlx(sqlx::Error::Database(database)))
                if database.code().as_deref() == Some("787")
        ),
        "the deferred foreign-key violation is surfaced at COMMIT, not treated as a completion: {outcome:?}"
    );
    assert!(
        handle.is_closed(),
        "a connection whose terminal state is unproven is retired"
    );
    assert!(
        matches!(
            futures_executor::block_on(handle.acquire()),
            Err(StoreError::ConnectionClosed)
        ),
        "the retired connection is never served again"
    );
    futures_executor::block_on(handle.close()).expect("close resolves after the retire");
}

/// A panic in the work leaves no staged row on the same lease. The end state alone cannot tell an
/// observed rollback from SQLx's queued one, so the in-crate unit regression asserts the terminal
/// future answered before the unwind; this case asserts the product-visible outcome.
#[test]
fn a_panicking_fenced_job_rolls_back_first() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE panic_probe (v INTEGER NOT NULL)");

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let _ = lease.fenced_until(
            Instant::now() + Duration::from_secs(5),
            |transaction| {
                futures_executor::block_on(
                    sqlx::query("INSERT INTO panic_probe (v) VALUES (7)")
                        .execute(&mut **transaction),
                )
                .expect("stage the row");
                panic!("the work is refused");
            },
            |_| true,
        );
    }));
    assert!(outcome.is_err(), "the panic resumes to the caller");

    let count: i64 = futures_executor::block_on(
        sqlx::query_scalar("SELECT COUNT(*) FROM panic_probe").fetch_one(&mut *lease),
    )
    .expect("the same lease still answers");
    assert_eq!(count, 0, "the staged row did not survive the panic");
    drop(lease);
    assert!(!handle.is_closed(), "an observed rollback does not retire");
    LocalExecutor::run(store.close());
}

/// A panic in the decision closure discards the staged row and leaves the lease usable; the
/// observation ordering is covered by the in-crate unit regression.
#[test]
fn a_panicking_fenced_decision_rolls_back_before_resuming() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE decision_probe (v INTEGER NOT NULL)");

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let _ = lease.fenced_until(
            Instant::now() + Duration::from_secs(5),
            |transaction| {
                futures_executor::block_on(
                    sqlx::query("INSERT INTO decision_probe (v) VALUES (7)")
                        .execute(&mut **transaction),
                )
                .expect("stage the row");
            },
            |_| panic!("the decision is refused"),
        );
    }));
    assert!(outcome.is_err(), "the decision panic resumes to the caller");
    assert!(!lease.is_retired(), "an observed rollback does not retire");

    let count: i64 = futures_executor::block_on(
        sqlx::query_scalar("SELECT COUNT(*) FROM decision_probe").fetch_one(&mut *lease),
    )
    .expect("the same lease still answers");
    assert_eq!(count, 0, "the decision panic discarded the staged row");
    drop(lease);
    assert!(
        !handle.is_closed(),
        "an observed rollback leaves the handle serving"
    );
    LocalExecutor::run(store.close());
}

/// A failed `BEGIN` is not a terminal failure: the lease stays unretired and usable once the
/// external writer releases the fence.
#[test]
fn a_failed_begin_leaves_the_lease_unretired_and_usable() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    // A second connection holds the write fence, so the handle's `BEGIN IMMEDIATE` meets a busy
    // database instead of waiting.
    let mut blocker = futures_executor::block_on(async {
        let mut connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                .await
                .expect("open the blocking connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut connection)
            .await
            .expect("the blocker takes the write fence");
        connection
    });

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 0").execute(&mut *lease))
        .expect("answer a busy BEGIN at once");

    let ran = Arc::new(AtomicUsize::new(0));
    let ran_in_work = Arc::clone(&ran);
    let outcome = lease.fenced_until(
        Instant::now() + Duration::from_millis(150),
        move |_| {
            ran_in_work.fetch_add(1, Ordering::SeqCst);
        },
        |_| true,
    );
    assert!(
        matches!(outcome, Err(StoreError::FenceTimeout)),
        "the busy BEGIN is reported as the fence's own deadline"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "a failed BEGIN never runs the work"
    );
    assert!(
        !lease.is_retired(),
        "a failed BEGIN leaves the connection provable and unretired"
    );

    // The blocker clears, and the same lease begins and commits a fence.
    futures_executor::block_on(async {
        sqlx::query("ROLLBACK")
            .execute(&mut blocker)
            .await
            .expect("release the write fence");
        blocker.close().await.expect("close the blocker");
    });
    lease
        .fenced_until(
            Instant::now() + Duration::from_secs(5),
            |transaction| {
                futures_executor::block_on(
                    sqlx::query("CREATE TABLE begin_probe (v INTEGER NOT NULL)")
                        .execute(&mut **transaction),
                )
                .expect("stage the statement");
            },
            |_| true,
        )
        .expect("the lease still begins and commits");
    // The failed BEGIN left the deadline's policy installed and the connection's own one recorded;
    // the fence above restores the recorded value, never the temporary one it would read back.
    let policy: i64 = futures_executor::block_on(
        sqlx::query_scalar("PRAGMA busy_timeout").fetch_one(&mut *lease),
    )
    .expect("read the connection's own policy");
    assert_eq!(
        policy, 0,
        "a fence after a failed BEGIN keeps the connection's configured policy"
    );
    drop(lease);
    assert!(
        !handle.is_closed(),
        "a failed BEGIN does not retire the handle"
    );
    LocalExecutor::run(store.close());
}

/// The caller's deadline — not the connection's configured busy policy — bounds the wait for the
/// write fence, and the configured policy is back before the work would have run.
#[test]
fn a_contended_begin_is_bounded_by_the_fence_deadline_and_restores_the_timeout() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    let mut blocker = futures_executor::block_on(async {
        let mut connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                .await
                .expect("open the blocking connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut connection)
            .await
            .expect("the blocker takes the write fence");
        connection
    });

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    // A policy that would answer a busy BEGIN at once: only a deadline handed to SQLite can make
    // this wait, so an immediate answer would prove the deadline never reached the fence.
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 0").execute(&mut *lease))
        .expect("configure the connection's own policy");

    let started = Instant::now();
    let outcome = lease.fenced_until(
        Instant::now() + Duration::from_millis(250),
        |_| panic!("a fence that never opened must not run its work"),
        |_| true,
    );
    let elapsed = started.elapsed();
    assert!(
        matches!(outcome, Err(StoreError::FenceTimeout)),
        "the contended BEGIN answers the fence's own deadline"
    );
    assert!(
        elapsed >= Duration::from_millis(200),
        "the fence waited for the caller's deadline instead of the configured policy: {elapsed:?}"
    );
    assert!(
        elapsed <= Duration::from_millis(250) + Duration::from_secs(1),
        "the fence did not outlive the caller's deadline by more than its margin: {elapsed:?}"
    );
    assert!(
        !lease.is_retired(),
        "a fence the deadline stopped leaves the connection provable"
    );
    drop(lease);
    // The connection is served again only on its own policy: the deadline's is displaced for the
    // `BEGIN` alone, and the lease's return restores the configured one.
    assert_eq!(
        query_i64(&handle, "PRAGMA busy_timeout"),
        0,
        "the configured busy timeout is restored before the connection is served again"
    );

    // The blocker clears: the connection, on its own policy, opens and commits a fence.
    futures_executor::block_on(async {
        sqlx::query("ROLLBACK")
            .execute(&mut blocker)
            .await
            .expect("release the write fence");
        blocker.close().await.expect("close the blocker");
    });
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    lease
        .fenced_until(
            Instant::now() + Duration::from_millis(250),
            |transaction| {
                futures_executor::block_on(
                    sqlx::query("CREATE TABLE deadline_probe (v INTEGER NOT NULL)")
                        .execute(&mut **transaction),
                )
                .expect("stage the statement");
            },
            |_| true,
        )
        .expect("the lease still begins and commits");
    drop(lease);
    assert!(
        !handle.is_closed(),
        "a fence the deadline stopped does not retire the handle"
    );
    LocalExecutor::run(store.close());
}

/// A request whose answer is the caller's own — an empty batch, an empty staged set, an invalid
/// query vector — resolves before the connection is asked for, so a contended store cannot turn it
/// into a storage failure.
#[test]
fn empty_and_invalid_helper_requests_answer_before_the_connection() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    // This test holds the only lease and the handle's deadline is short, so a request that waited
    // for the connection at all would answer `InternalError` instead.
    let held = futures_executor::block_on(handle.acquire()).expect("the lease");
    handle
        .set_acquire_timeout(Duration::from_millis(20))
        .expect("a short deadline");

    let unknown = futures_executor::block_on(mindcore_sqlite::batch::admit_batch(&handle, &[]));
    assert!(
        matches!(&unknown, SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::InvalidInput),
        "an empty batch is the caller's own refusal, not the store's"
    );

    let staged = futures_executor::block_on(mindcore_sqlite::entry::record_staged_commits(
        &handle,
        "peer.acme",
        "req-empty-witness",
        1,
        &[],
    ));
    assert!(
        matches!(staged, SpokeResult::Ok(true)),
        "an empty staged set writes nothing and answers its no-op"
    );

    let retrieval = mindcore_sqlite::retrieval::SqliteRetrieval::new(handle.clone());
    let invalid = RetrievalInput {
        text: "the query".to_string(),
        query: Some(VectorQuery {
            vector: vec![1.0, 0.0],
            identity: EmbeddingIdentity {
                provider_id: "test".to_string(),
                model_id: "test".to_string(),
                model_version: "1".to_string(),
                dim: 3,
            },
        }),
        k: 5,
        per_document_cap: 2,
        visible: VisibleSet::new(),
    };
    let refused = futures_executor::block_on(retrieval.search("mind_m", &invalid));
    assert!(
        matches!(&refused, SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::InvalidInput),
        "an invalid query vector is the caller's own refusal, not the store's"
    );

    drop(held);
    LocalExecutor::run(store.close());
}

/// A drop-time busy-policy restore the connection did not answer leaves its policy unproven, so
/// the handle closes instead of serving it to the next acquisition.
#[test]
fn a_failed_drop_time_restore_closes_the_handle() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    // A second connection holds the write fence, so the handle's `BEGIN IMMEDIATE` is refused with
    // the deadline's policy installed and the connection's own policy recorded on the lease.
    let mut blocker = futures_executor::block_on(async {
        let mut connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(&path))
                .await
                .expect("open the blocking connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut connection)
            .await
            .expect("the blocker takes the write fence");
        connection
    });
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 0").execute(&mut *lease))
        .expect("answer a busy BEGIN at once");
    let outcome = lease.fenced_until(
        Instant::now() + Duration::from_millis(50),
        |_| panic!("a fence that never opened runs no work"),
        |_| true,
    );
    assert!(
        matches!(outcome, Err(StoreError::FenceTimeout)),
        "the busy BEGIN is the fence's own refusal"
    );

    lease.refuse_next_policy_restore();
    drop(lease);
    assert!(
        handle.is_closed(),
        "an unproven busy policy closes the handle instead of serving it again"
    );

    futures_executor::block_on(async {
        sqlx::query("ROLLBACK")
            .execute(&mut blocker)
            .await
            .expect("release the write fence");
        blocker.close().await.expect("close the blocker");
    });
    LocalExecutor::run(store.close());
}

/// A commit the database refused can leave its transaction open, so the lease quarantines itself and
/// the handle closes: no later acquisition runs inside a transaction nothing ended.
#[test]
fn a_failed_commit_quarantines_the_connection() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(async {
        for statement in [
            "PRAGMA foreign_keys = ON",
            "CREATE TABLE probe_parent (id INTEGER PRIMARY KEY)",
            "CREATE TABLE probe_child (id INTEGER PRIMARY KEY, parent INTEGER NOT NULL \
             REFERENCES probe_parent (id) DEFERRABLE INITIALLY DEFERRED)",
        ] {
            sqlx::query(statement)
                .execute(&mut *lease)
                .await
                .expect("a statement of the probe schema");
        }
        lease
            .begin_transaction("BEGIN IMMEDIATE")
            .await
            .expect("the transaction opens");
        // Deferred, so the violation is the commit's own refusal — and SQLite keeps the
        // transaction open after it, which is exactly the state a later acquisition must not see.
        sqlx::query("INSERT INTO probe_child (id, parent) VALUES (1, 99)")
            .execute(&mut *lease)
            .await
            .expect("the violating row is staged");
    });
    assert!(
        futures_executor::block_on(lease.commit_transaction()).is_err(),
        "the deferred violation refuses the commit"
    );
    assert!(
        lease.is_retired(),
        "an unobserved commit quarantines the lease before it returns"
    );
    drop(lease);
    assert!(
        handle.is_closed(),
        "the quarantined connection is closed, never served again"
    );
    LocalExecutor::run(store.close());
}

/// A caller that returns without ending its transaction — an early refusal, a failed statement, a
/// cancelled future — leaves the rollback to the lease's return, which observes it before the
/// connection is served again.
#[test]
fn an_unended_transaction_is_rolled_back_before_the_connection_is_served_again() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    futures_executor::block_on(async {
        let mut lease = handle.acquire().await.expect("the lease");
        sqlx::query("CREATE TABLE probe_owed (v INTEGER NOT NULL)")
            .execute(&mut *lease)
            .await
            .expect("create the table");
    });
    {
        let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
        futures_executor::block_on(lease.begin_transaction("BEGIN IMMEDIATE"))
            .expect("the transaction opens");
        futures_executor::block_on(
            sqlx::query("INSERT INTO probe_owed (v) VALUES (7)").execute(&mut *lease),
        )
        .expect("stage the row");
        // The caller returns here, as an early refusal does: no terminal was driven.
    }
    assert!(
        !handle.is_closed(),
        "an observed rollback leaves the connection serving"
    );
    futures_executor::block_on(async {
        let mut lease = handle
            .acquire()
            .await
            .expect("the connection is still served");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM probe_owed")
            .fetch_one(&mut *lease)
            .await
            .expect("count the rows");
        assert_eq!(
            count, 0,
            "the unended transaction was rolled back, not left open"
        );
        lease
            .begin_transaction("BEGIN IMMEDIATE")
            .await
            .expect("the connection is outside any transaction");
        lease
            .rollback_transaction()
            .await
            .expect("end the probe transaction");
    });
    LocalExecutor::run(store.close());
}

/// An independent writer holding the database's write fence, so the handle's `BEGIN IMMEDIATE`
/// stays in flight on the worker instead of answering at once.
fn hold_write_fence(path: &std::path::Path) -> SqliteConnection {
    futures_executor::block_on(async {
        let mut connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                .await
                .expect("open the blocking connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut connection)
            .await
            .expect("the blocker takes the write fence");
        connection
    })
}

/// Releases the blocker's fence and closes it, so the handle's queued `BEGIN` can finish.
fn release_write_fence(mut blocker: SqliteConnection) {
    futures_executor::block_on(async {
        sqlx::query("ROLLBACK")
            .execute(&mut blocker)
            .await
            .expect("release the write fence");
        blocker.close().await.expect("close the blocker");
    });
}

/// Proves the connection is never served again after the lease return.
fn assert_refused_after_return(handle: &ConnectionHandle) {
    assert!(handle.is_closed(), "the returned lease closed the handle");
    assert!(
        matches!(
            futures_executor::block_on(handle.acquire()),
            Err(StoreError::ConnectionClosed)
        ),
        "no acquisition is served after an unread BEGIN answer"
    );
}

/// A helper future cancelled while `BEGIN` is in flight hands back a connection whose transaction
/// state nobody proved. The writer keeps the fence through the return, so a statement driven from
/// `Drop` would have to wait out the handle's own busy policy for the worker to answer it: the
/// lease closes the handle instead, and no later acquisition is served.
#[test]
fn a_cancelled_begin_closes_the_connection_without_waiting_on_the_worker() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    // The independent writer holds the write fence for the whole cancellation and return, so the
    // worker cannot answer the queued statement until this case is over.
    let blocker = hold_write_fence(&path);
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 10000").execute(&mut *lease))
        .expect("the busy BEGIN waits the whole fence");

    let (_counter, waker) = counting_waker();
    let mut begin = Box::pin(lease.begin_transaction("BEGIN IMMEDIATE"));
    assert!(
        poll_once(&mut begin, &waker).is_pending(),
        "the fence holds the BEGIN on the worker, its answer unread"
    );
    // Wait for the library's own stage record instead of inferring it from the poll. The `PRAGMA`
    // above ran to completion, so the connection's command stream is drained in this case and the
    // first suspension is the handoff; the counter itself only counts suspensions.
    wait_until(|| handle.begin_suspensions() >= 1);
    // Cancelled like an outer deadline would, with the fence still held.
    drop(begin);

    let returning = Instant::now();
    drop(lease);
    let waited = returning.elapsed();
    assert!(
        waited < Duration::from_secs(2),
        "the lease return waited on the worker instead of closing the connection: {waited:?}"
    );
    assert_refused_after_return(&handle);

    release_write_fence(blocker);
    LocalExecutor::run(store.close());
}

/// A panic takes the same policy: the unwind, not the caller, returns the lease while the fence
/// still holds the statement, so the return must close the connection rather than wait on the
/// worker, and no later acquisition is served.
#[test]
fn a_panic_while_begin_is_in_flight_closes_the_connection_without_waiting_on_the_worker() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    let blocker = hold_write_fence(&path);
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 10000").execute(&mut *lease))
        .expect("the busy BEGIN waits the whole fence");

    let (_counter, waker) = counting_waker();
    let probe = handle.clone();
    let returning = Instant::now();
    let outcome = catch_unwind(AssertUnwindSafe(move || {
        let mut lease = lease;
        let mut begin = Box::pin(lease.begin_transaction("BEGIN IMMEDIATE"));
        assert!(
            poll_once(&mut begin, &waker).is_pending(),
            "the fence holds the BEGIN on the worker, its answer unread"
        );
        // The `PRAGMA` before this scope ran to completion, so the command stream is drained here
        // and the first suspension is the handoff; the counter itself only counts suspensions.
        wait_until(|| probe.begin_suspensions() >= 1);
        panic!("the helper panicked while BEGIN was in flight");
    }));
    let waited = returning.elapsed();
    assert!(outcome.is_err(), "the helper panic reaches its caller");
    assert!(
        waited < Duration::from_secs(2),
        "the unwind waited on the worker instead of closing the connection: {waited:?}"
    );
    assert_refused_after_return(&handle);

    release_write_fence(blocker);
    LocalExecutor::run(store.close());
}

/// The cancellation lands while the worker still holds the queued `BEGIN`, so its answer is never
/// read. Clearing the fence with the lease still held proves the worker runs it anyway: the next
/// statement in that queue finds the connection inside the transaction nobody observed. Returning
/// that connection must never serve it again.
#[test]
fn the_worker_runs_an_unobserved_begin_and_the_connection_is_never_served_again() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    let blocker = hold_write_fence(&path);
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 10000").execute(&mut *lease))
        .expect("the busy BEGIN waits the whole fence");

    let (_counter, waker) = counting_waker();
    let mut begin = Box::pin(lease.begin_transaction("BEGIN IMMEDIATE"));
    assert!(
        poll_once(&mut begin, &waker).is_pending(),
        "the fence holds the BEGIN on the worker, its answer unread"
    );
    drop(begin);

    // The queue keeps its order, so these statements answer only after the worker ran the
    // unobserved BEGIN: a rollback that applies is the transaction it opened.
    release_write_fence(blocker);
    let ran = futures_executor::block_on(sqlx::query("ROLLBACK").execute(&mut *lease));
    assert!(
        ran.is_ok(),
        "the worker ran the unobserved BEGIN: the connection was inside its transaction"
    );

    drop(lease);
    assert_refused_after_return(&handle);
    LocalExecutor::run(store.close());
}

/// An unproven begin outlives the cancelled caller: a second `begin_transaction` on that lease
/// cannot answer inside the transaction the first one left, and must not forget that it exists. It
/// quarantines the lease, and returning it closes the handle instead of serving it.
#[test]
fn a_second_begin_on_an_unproven_lease_quarantines_it() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    let blocker = hold_write_fence(&path);
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 10000").execute(&mut *lease))
        .expect("the busy BEGIN waits the whole fence");

    let (_counter, waker) = counting_waker();
    let mut begin = Box::pin(lease.begin_transaction("BEGIN IMMEDIATE"));
    assert!(
        poll_once(&mut begin, &waker).is_pending(),
        "the fence holds the BEGIN on the worker, its answer unread"
    );
    // The `PRAGMA` above drained the command stream, so the first suspension is the handoff here.
    wait_until(|| handle.begin_suspensions() >= 1);
    drop(begin);

    // The fence clears with the lease still held, so the worker opens the transaction whose answer
    // nobody read: the second call must refuse instead of answering inside it.
    release_write_fence(blocker);
    let second = futures_executor::block_on(lease.begin_transaction("BEGIN IMMEDIATE"));
    assert!(
        matches!(&second, Err(sqlx::Error::Protocol(_))),
        "the second BEGIN is refused, not run: {second:?}"
    );

    drop(lease);
    assert_refused_after_return(&handle);
    LocalExecutor::run(store.close());
}

/// A guard that commits ends its transaction and leaves the same lease serving the next one.
#[test]
fn a_guard_commits_and_its_lease_opens_the_next_transaction() {
    fn assert_send<T: Send>(_: &T) {}
    fn assert_static_send<T: Send>() {}
    assert_static_send::<TransactionGuard<'static>>();

    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_commit (v INTEGER NOT NULL)");

    futures_executor::block_on(async {
        let mut lease = handle.acquire().await.expect("the lease");
        let mut guard = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("the guard opens");
        // The guarded transaction stays `Send` for a lease borrowed from this stack, which is what
        // holding it across an await in a spawned job needs.
        assert_send(&guard);
        sqlx::query("INSERT INTO guard_commit (v) VALUES (7)")
            .execute(&mut **guard)
            .await
            .expect("stage the row");
        guard.commit().await.expect("the commit answers");
        assert!(
            !lease.is_retired(),
            "an observed commit leaves the lease serving"
        );
        // The obligation was cleared, so this same lease opens the next transaction.
        let next = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("the next transaction opens");
        next.rollback().await.expect("the probe rolls back");
    });

    assert!(!handle.is_closed(), "the handle still serves");
    assert_eq!(
        query_i64(&handle, "SELECT COUNT(*) FROM guard_commit"),
        1,
        "the committed row stands"
    );
    LocalExecutor::run(store.close());
}

/// A guard that rolls back discards the staged row and leaves the same lease serving.
#[test]
fn a_guard_rolls_back_and_releases_its_lease() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_rollback (v INTEGER NOT NULL)");

    futures_executor::block_on(async {
        let mut lease = handle.acquire().await.expect("the lease");
        let mut guard = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("the guard opens");
        sqlx::query("INSERT INTO guard_rollback (v) VALUES (7)")
            .execute(&mut **guard)
            .await
            .expect("stage the row");
        let staged: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM guard_rollback")
            .fetch_one(&mut **guard)
            .await
            .expect("count the staged row");
        assert_eq!(staged, 1, "the transaction sees its staged row");
        guard.rollback().await.expect("the rollback answers");
        assert!(
            !lease.is_retired(),
            "an observed rollback leaves the lease serving"
        );
        let next = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("the next transaction opens");
        next.rollback().await.expect("the probe rolls back");
    });

    assert_eq!(
        query_i64(&handle, "SELECT COUNT(*) FROM guard_rollback"),
        0,
        "the rollback discarded the staged row"
    );
    LocalExecutor::run(store.close());
}

/// A refused `BEGIN` leaves the lease unretired and usable, so a caller may answer contention and
/// try again on the same connection instead of losing it.
#[test]
fn a_refused_guard_begin_leaves_the_lease_usable() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_refused (v INTEGER NOT NULL)");

    let blocker = hold_write_fence(&path);
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 0").execute(&mut *lease))
        .expect("answer a busy BEGIN at once");
    let refused =
        futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"))
            .map(|_guard| ());
    assert!(refused.is_err(), "the held write fence refuses the BEGIN");
    assert!(
        !lease.is_retired(),
        "a refused BEGIN leaves the lease usable"
    );

    release_write_fence(blocker);
    futures_executor::block_on(async {
        let mut guard = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("the fence is free, so the next BEGIN opens");
        sqlx::query("INSERT INTO guard_refused (v) VALUES (7)")
            .execute(&mut **guard)
            .await
            .expect("the refused BEGIN opened no transaction, so this row is outside one");
        guard.commit().await.expect("the next transaction commits");
    });
    assert!(
        !handle.is_closed(),
        "a refused BEGIN never closes the handle"
    );
    // The lease must return before a second acquisition and before close, which waits for every
    // outstanding lease.
    drop(lease);
    assert_eq!(
        query_i64(&handle, "SELECT COUNT(*) FROM guard_refused"),
        1,
        "the transaction the same lease opened afterwards committed its row"
    );
    LocalExecutor::run(store.close());
}

/// A commit the database refused can leave its transaction open, so the guard quarantines the lease
/// and the handle closes instead of serving a connection nothing ended.
#[test]
fn a_refused_guard_commit_quarantines_the_connection() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(async {
        for statement in [
            "PRAGMA foreign_keys = ON",
            "CREATE TABLE guard_parent (id INTEGER PRIMARY KEY)",
            "CREATE TABLE guard_child (id INTEGER PRIMARY KEY, parent INTEGER NOT NULL \
             REFERENCES guard_parent (id) DEFERRABLE INITIALLY DEFERRED)",
        ] {
            sqlx::query(statement)
                .execute(&mut *lease)
                .await
                .expect("a statement of the probe schema");
        }
    });
    let mut guard =
        futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"))
            .expect("the transaction opens");
    // Deferred, so the violation is the commit's own refusal.
    futures_executor::block_on(
        sqlx::query("INSERT INTO guard_child (id, parent) VALUES (1, 99)").execute(&mut **guard),
    )
    .expect("the violating row is staged");
    assert!(
        futures_executor::block_on(guard.commit()).is_err(),
        "the deferred violation refuses the commit"
    );
    assert!(
        lease.is_retired(),
        "a refused terminal quarantines the lease before it returns"
    );

    drop(lease);
    assert!(
        handle.is_closed(),
        "the quarantined connection is closed, never served again"
    );
    LocalExecutor::run(store.close());
}

/// A guard that ends without a terminal closes the connection instead of parking it: the drop runs
/// no statement and waits for no worker, and closing rolls back what the transaction left open.
#[test]
fn a_guard_dropped_without_a_terminal_closes_the_connection_instead_of_reusing_it() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_drop (v INTEGER NOT NULL)");

    {
        let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
        {
            let mut guard =
                futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"))
                    .expect("the guard opens");
            futures_executor::block_on(
                sqlx::query("INSERT INTO guard_drop (v) VALUES (7)").execute(&mut **guard),
            )
            .expect("stage the row");
            // Ends without a terminal, as an early refusal or a cancelled caller does.
        }
        assert!(
            lease.is_retired(),
            "the dropped guard quarantines the lease before it returns"
        );
    }
    assert_refused_after_return(&handle);
    LocalExecutor::run(store.close());

    // Nothing was reacquired, and closing rolled the unended transaction back on the file.
    let mut reopened = futures_executor::block_on(SqliteConnection::connect_with(
        &SqliteConnectOptions::new().filename(&path),
    ))
    .expect("reopen the file");
    let count: i64 = futures_executor::block_on(
        sqlx::query_scalar("SELECT COUNT(*) FROM guard_drop").fetch_one(&mut reopened),
    )
    .expect("count the rows");
    assert_eq!(count, 0, "closing rolled the unended transaction back");
    futures_executor::block_on(reopened.close()).expect("close the reopened connection");
}

/// A guard cancelled while its `BEGIN` is in flight leaves the connection's transaction state
/// unproven, so the lease return closes the connection rather than waiting on the worker.
#[test]
fn a_cancelled_guard_begin_closes_the_connection_without_waiting_on_the_worker() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    let blocker = hold_write_fence(&path);
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 10000").execute(&mut *lease))
        .expect("the busy BEGIN waits the whole fence");

    let (_counter, waker) = counting_waker();
    let mut begin = Box::pin(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"));
    // The guard drains the command channel before it builds the transaction, so the BEGIN reaches
    // the worker on a later poll; the held fence keeps it there.
    wait_until(|| {
        assert!(
            poll_once(&mut begin, &waker).is_pending(),
            "the fence holds the BEGIN on the worker, its answer unread"
        );
        handle.begin_suspensions() >= 1
    });
    // Cancelled like an outer deadline would, with the fence still held.
    drop(begin);

    let returning = Instant::now();
    drop(lease);
    let waited = returning.elapsed();
    assert!(
        waited < Duration::from_secs(2),
        "the lease return waited on the worker instead of closing the connection: {waited:?}"
    );
    assert_refused_after_return(&handle);

    release_write_fence(blocker);
    LocalExecutor::run(store.close());
}

/// A terminal the caller cancels before it runs owes nothing: the guard drops inside the cancelled
/// future and quarantines the lease, so the connection closes instead of being served with a
/// transaction nobody ended. A cancellation that crosses the terminal's own await reaches the same
/// drop.
fn assert_a_cancelled_terminal_quarantines(rollback: bool) {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_cancel (v INTEGER NOT NULL)");

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(async {
        let mut guard = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("the guard opens");
        sqlx::query("INSERT INTO guard_cancel (v) VALUES (7)")
            .execute(&mut **guard)
            .await
            .expect("stage the row");
        // Cancelled like an outer deadline: the terminal future is never polled.
        let pending: Pin<Box<dyn Future<Output = Result<(), sqlx::Error>>>> = if rollback {
            Box::pin(guard.rollback())
        } else {
            Box::pin(guard.commit())
        };
        drop(pending);
    });
    assert!(
        lease.is_retired(),
        "a cancelled terminal quarantines the lease"
    );

    drop(lease);
    assert!(
        handle.is_closed(),
        "the quarantined connection is closed, never parked"
    );
    assert!(matches!(
        futures_executor::block_on(handle.acquire()),
        Err(StoreError::ConnectionClosed)
    ));
    LocalExecutor::run(store.close());
}

#[test]
fn a_cancelled_guard_commit_quarantines_the_connection() {
    assert_a_cancelled_terminal_quarantines(false);
}

#[test]
fn a_cancelled_guard_rollback_quarantines_the_connection() {
    assert_a_cancelled_terminal_quarantines(true);
}

/// The adapter's settlement shape: a helper that takes `&mut Transaction<'_, Sqlite>` and executes
/// through it, exactly as the repository settlement helpers do.
async fn stage_settlement(transaction: &mut Transaction<'_, Sqlite>) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO guard_settle (v) VALUES (7)")
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

/// The adapter settlement signature takes the guard by deref coercion, and its work becomes
/// visible only through the guard's observed commit.
#[test]
fn an_adapter_settlement_signature_takes_the_guard_and_commits_through_it() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_settle (v INTEGER NOT NULL)");

    futures_executor::block_on(async {
        let mut lease = handle.acquire().await.expect("the lease");
        let mut guard = TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("the guard opens");
        // The guard reaches the adapter signature by deref coercion, exactly as a `&mut Transaction`
        // does at today's call sites.
        stage_settlement(&mut guard)
            .await
            .expect("the settlement signature accepts the guard");
        guard.commit().await.expect("the commit answers");
    });

    assert_eq!(
        query_i64(&handle, "SELECT COUNT(*) FROM guard_settle"),
        1,
        "the settlement row landed through the guard's observed commit"
    );
    LocalExecutor::run(store.close());
}

/// A lease a fence left on the deadline's busy policy returns retired: the quarantine path closes
/// the connection without driving the restore statement on the dropping thread.
#[test]
fn a_quarantined_lease_closes_instead_of_restoring_the_busy_policy() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_policy (v INTEGER NOT NULL)");

    let blocker = hold_write_fence(&path);
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 0").execute(&mut *lease))
        .expect("answer a busy BEGIN at once");
    let refused = lease.fenced_until(
        Instant::now() + Duration::from_millis(50),
        |_| panic!("a fence that never opened runs no work"),
        |_| true,
    );
    assert!(
        matches!(refused, Err(StoreError::FenceTimeout)),
        "the busy BEGIN is the fence's own refusal"
    );
    // The failed fence left the deadline's policy installed and recorded the configured one, so a
    // returning lease would restore it — unless it is quarantined first.
    release_write_fence(blocker);
    let mut guard =
        futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"))
            .expect("the fence is free, so the guard opens");
    futures_executor::block_on(
        sqlx::query("INSERT INTO guard_policy (v) VALUES (7)").execute(&mut **guard),
    )
    .expect("stage the row");
    // Ends without a terminal: the quarantine, not the recorded policy, decides the return.
    drop(guard);
    assert!(
        lease.is_retired(),
        "the dropped guard quarantines the lease"
    );
    drop(lease);

    assert_eq!(
        handle.policy_restores(),
        0,
        "a quarantined lease ran no restore statement on the dropping thread"
    );
    assert!(
        handle.is_closed(),
        "the quarantined connection is closed, never served with a stale policy"
    );
    LocalExecutor::run(store.close());
}

/// Holds a read transaction on an independent connection: in rollback-journal mode the terminal's
/// exclusive lock cannot be granted while it stands, so a terminal's first answer stays pending
/// instead of racing a fast worker.
fn hold_read_lock(path: &std::path::Path, statement: &'static str) -> SqliteConnection {
    futures_executor::block_on(async {
        let mut connection =
            SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                .await
                .expect("open the reading connection");
        sqlx::query("BEGIN")
            .execute(&mut connection)
            .await
            .expect("the reader opens");
        sqlx::query(statement)
            .fetch_one(&mut connection)
            .await
            .expect("the reader takes its shared lock");
        connection
    })
}

fn release_read_lock(mut reader: SqliteConnection) {
    futures_executor::block_on(async {
        sqlx::query("ROLLBACK")
            .execute(&mut reader)
            .await
            .expect("release the read lock");
        reader.close().await.expect("close the reader");
    })
}

/// A terminal cancelled across its own await quarantines the lease: after `finish` began, with the
/// real terminal dispatched and the guard cancelled before it observed an answer.
///
/// A commit takes the exclusive lock, so an independent reader's shared one keeps its answer owed
/// until the test releases it. A rollback takes no lock at all — it discards the journal and
/// releases what the transaction held — so no holder can keep it owed, and SQLite can answer it
/// inside the terminal's first poll: the handle's own terminal hold pauses the guard past that
/// poll, so the cancel lands on a dispatched rollback either way.
fn assert_a_pending_terminal_quarantines(rollback: bool) {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();
    {
        let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
        futures_executor::block_on(async {
            sqlx::query("CREATE TABLE guard_inflight (v INTEGER NOT NULL)")
                .execute(&mut *lease)
                .await
                .expect("create the table");
            // The rollback journal makes the reader's shared lock block the commit's exclusive
            // one; the case then decides the pending poll, never the worker's speed.
            sqlx::query("PRAGMA journal_mode = DELETE")
                .execute(&mut *lease)
                .await
                .expect("switch to the rollback journal");
        });
    }

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    let mut guard =
        futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"))
            .expect("the guard opens");
    futures_executor::block_on(
        sqlx::query("INSERT INTO guard_inflight (v) VALUES (7)").execute(&mut **guard),
    )
    .expect("stage the row");
    // Only the commit needs a holder: it waits for the exclusive lock the reader's shared one blocks.
    let reader = (!rollback).then(|| hold_read_lock(&path, "SELECT COUNT(*) FROM guard_inflight"));
    let hold = rollback.then(|| handle.hold_next_finish());

    let (_counter, waker) = counting_waker();
    let mut terminal: Pin<Box<dyn Future<Output = Result<(), sqlx::Error>>>> = if rollback {
        // Answered `Pending` by the case, never by the worker: the first poll leaves the rollback
        // untouched, and a later one would drive it. The drop below cancels it in that window.
        let mut inner = Box::pin(guard.rollback());
        let mut first = true;
        Box::pin(std::future::poll_fn(move |context: &mut Context<'_>| {
            if std::mem::take(&mut first) {
                return Poll::Pending;
            }
            inner.as_mut().poll(context)
        }))
    } else {
        Box::pin(guard.commit())
    };
    if let Some(hold) = hold.as_ref() {
        // The hold sits past the real rollback future's first poll, so the cancel below abandons a
        // rollback SQLx had already sent. The worker can answer a lock-free rollback inside that
        // poll — then the suspension counter stays at zero and the hold withholds a sent answer —
        // so the loop waits for the pause instead of assuming which of the two it got.
        while !hold.entered() {
            assert!(
                poll_once(&mut terminal, &waker).is_pending(),
                "the terminal stays pending until it reaches the hold"
            );
        }
    } else {
        // The terminal drains the command channel first, so it only reaches the worker on a later
        // poll; the reader keeps its answer owed from there. The recorded suspension proves the
        // cancel below lands while the terminal is in flight.
        while handle.terminal_suspensions() == 0 {
            assert!(
                poll_once(&mut terminal, &waker).is_pending(),
                "the reader holds the terminal's answer"
            );
        }
    }
    // Cancelled like an outer deadline would, with `finish` in flight.
    drop(terminal);
    if let Some(hold) = hold.as_ref() {
        // The cancelled finish left its arm behind; clearing it must not need the dropped future.
        hold.release();
    }
    assert!(
        lease.is_retired(),
        "a cancelled terminal quarantines the lease"
    );

    let returning = Instant::now();
    drop(lease);
    let waited = returning.elapsed();
    assert!(
        waited < Duration::from_secs(2),
        "the lease return waited on the worker instead of closing the connection: {waited:?}"
    );
    assert_refused_after_return(&handle);
    if let Some(reader) = reader {
        release_read_lock(reader);
    }
    LocalExecutor::run(store.close());

    let mut reopened = futures_executor::block_on(SqliteConnection::connect_with(
        &SqliteConnectOptions::new().filename(&path),
    ))
    .expect("reopen the file");
    let count: i64 = futures_executor::block_on(
        sqlx::query_scalar("SELECT COUNT(*) FROM guard_inflight").fetch_one(&mut reopened),
    )
    .expect("count the rows");
    futures_executor::block_on(reopened.close()).expect("close the reopened connection");
    if rollback {
        // The dispatched rollback discards the staged row; a close that wins the race rolls the
        // abandoned transaction back instead. The row is gone either way.
        assert_eq!(
            count, 0,
            "the aborted transaction's row is gone with the close"
        );
    } else {
        // The commit was already dispatched, so it lands once the reader releases. Quarantine
        // guarantees that no later acquisition is served, never that the statement's outcome is
        // undone — that is the commit uncertainty the caller has to answer.
        assert_eq!(count, 1, "the dispatched commit landed before the close");
    }
}

#[test]
fn a_cancelled_guard_commit_across_its_await_quarantines_the_connection() {
    assert_a_pending_terminal_quarantines(false);
}

#[test]
fn a_cancelled_guard_rollback_across_its_await_quarantines_the_connection() {
    assert_a_pending_terminal_quarantines(true);
}

/// A `BEGIN` cancelled on the legacy entry leaves the state unproven. The guard entry must refuse
/// before issuing anything: a second `BEGIN` would be answered inside the transaction the first one
/// may still open, and its own answer would erase the only record of that.
#[test]
fn a_guard_begin_refuses_a_cancelled_legacy_begin_instead_of_erasing_it() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();

    let blocker = hold_write_fence(&path);
    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 10000").execute(&mut *lease))
        .expect("the busy BEGIN waits the whole fence");

    let (_counter, waker) = counting_waker();
    let mut begin = Box::pin(lease.begin_transaction("BEGIN IMMEDIATE"));
    assert!(
        poll_once(&mut begin, &waker).is_pending(),
        "the fence holds the BEGIN on the worker, its answer unread"
    );
    wait_until(|| handle.begin_suspensions() >= 1);
    // Cancelled like an outer deadline would: the answer is never read.
    drop(begin);

    let refused =
        futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"))
            .map(|_guard| ());
    assert!(
        matches!(refused, Err(sqlx::Error::Protocol(_))),
        "the guard refuses the unproven state instead of issuing a BEGIN inside it"
    );
    assert!(
        lease.is_retired(),
        "the unproven state is quarantined, never cleared by a second entry"
    );
    let again = futures_executor::block_on(lease.begin_transaction("BEGIN IMMEDIATE"));
    assert!(
        matches!(again, Err(sqlx::Error::Protocol(_))),
        "the legacy entry still sees the unproven state after the guard's refusal"
    );
    assert_eq!(
        handle.begin_suspensions(),
        1,
        "no second BEGIN was issued on the unproven state"
    );

    drop(lease);
    assert_refused_after_return(&handle);
    release_write_fence(blocker);
    LocalExecutor::run(store.close());
}

/// A legacy transaction whose terminal is still owed blocks the guard entry: a new `BEGIN` would be
/// answered inside it, so the lease is quarantined instead.
#[test]
fn a_guard_begin_on_an_owed_legacy_transaction_is_refused() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(lease.begin_transaction("BEGIN IMMEDIATE"))
        .expect("the legacy transaction opens and is owed its terminal");

    let refused =
        futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"))
            .map(|_guard| ());
    assert!(
        matches!(refused, Err(sqlx::Error::Protocol(_))),
        "the guard refuses to open a transaction the lease already owes"
    );
    assert!(
        lease.is_retired(),
        "the owed transaction quarantines the lease instead of nesting"
    );

    drop(lease);
    assert_refused_after_return(&handle);
    LocalExecutor::run(store.close());
}

/// The reverse order: a lease the guard entry quarantined refuses every other begin entry before a
/// statement, so the dropped transaction's state can never be reused.
#[test]
fn a_lease_quarantined_through_the_guard_refuses_every_begin_entry() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let store = open(&temp.path().join("mindcore.db"));
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_cross (v INTEGER NOT NULL)");

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    {
        let mut guard =
            futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE"))
                .expect("the guard opens");
        futures_executor::block_on(
            sqlx::query("INSERT INTO guard_cross (v) VALUES (7)").execute(&mut **guard),
        )
        .expect("stage the row");
        // Ends without a terminal, as an early refusal or a cancelled caller does.
    }
    assert!(
        lease.is_retired(),
        "the dropped guard quarantines the lease"
    );

    let legacy = futures_executor::block_on(lease.begin_transaction("BEGIN IMMEDIATE"));
    assert!(
        matches!(legacy, Err(sqlx::Error::Protocol(_))),
        "the legacy begin refuses a quarantined lease"
    );
    let raw = futures_executor::block_on(lease.transaction()).map(|_| ());
    assert!(
        matches!(raw, Err(sqlx::Error::Protocol(_))),
        "the raw transaction entry refuses a quarantined lease"
    );
    let fenced = lease.fenced_until(Instant::now() + Duration::from_secs(1), |_| (), |_| true);
    assert!(
        matches!(fenced, Err(StoreError::Sqlx(sqlx::Error::Protocol(_)))),
        "the fence refuses a quarantined lease before any statement: {fenced:?}"
    );

    drop(lease);
    assert_refused_after_return(&handle);
    LocalExecutor::run(store.close());
}

/// Fills the handle's bounded SQLx command queue behind a worker that waits on SQLite's write lock.
///
/// Every statement future here is cancelled after its first poll, and a command already sent stays
/// queued. Past the queue's 50 slots no further send completes, so a synchronous SQLx rollback send
/// from the dropping thread would park it until the worker is released.
fn fill_command_queue(connection: &mut SqliteConnection) {
    let (_counter, waker) = counting_waker();
    {
        let mut blocked = Box::pin(
            sqlx::query("INSERT INTO guard_saturated (v) VALUES (7)").execute(&mut *connection),
        );
        assert!(
            poll_once(&mut blocked, &waker).is_pending(),
            "the independent writer holds the write on the worker"
        );
    }
    // 64 cancelled statements fill the 50-slot queue; later polls stay pending on the send.
    for _ in 0..64 {
        let mut queued = Box::pin(
            sqlx::query("INSERT INTO guard_saturated (v) VALUES (8)").execute(&mut *connection),
        );
        assert!(
            poll_once(&mut queued, &waker).is_pending(),
            "the blocked worker cannot answer while the queue fills"
        );
    }
}

/// A guard dropped while the command queue is full quarantines without a synchronous rollback send:
/// the drop runs no statement and no worker answer is awaited.
#[test]
fn a_guard_dropped_behind_a_saturated_command_queue_does_not_block() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_saturated (v INTEGER NOT NULL)");

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 5000").execute(&mut *lease))
        .expect("the blocked write waits five seconds");
    let mut guard =
        futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN DEFERRED"))
            .expect("the deferred guard opens without the write lock");
    let blocker = hold_write_fence(&path);
    fill_command_queue(&mut guard);

    let dropped = Instant::now();
    drop(guard);
    let elapsed = dropped.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "the guard drop parked on a full command queue: {elapsed:?}"
    );
    assert!(
        lease.is_retired(),
        "the dropped guard quarantines the lease behind the saturated queue"
    );

    drop(lease);
    assert_refused_after_return(&handle);
    release_write_fence(blocker);
    LocalExecutor::run(store.close());
}

/// A terminal cancelled while the command queue is full drops the guard instead of sending into it:
/// no SQLx terminal and no SQLx rollback runs on the dropping thread.
#[test]
fn a_terminal_cancelled_behind_a_saturated_command_queue_does_not_block() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open(&path);
    let handle = store.connection();
    execute(&handle, "CREATE TABLE guard_saturated (v INTEGER NOT NULL)");

    let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
    futures_executor::block_on(sqlx::query("PRAGMA busy_timeout = 5000").execute(&mut *lease))
        .expect("the blocked write waits five seconds");
    let mut guard =
        futures_executor::block_on(TransactionGuard::begin(&mut lease, "BEGIN DEFERRED"))
            .expect("the deferred guard opens without the write lock");
    let blocker = hold_write_fence(&path);
    fill_command_queue(&mut guard);

    let (_counter, waker) = counting_waker();
    let mut terminal = Box::pin(guard.commit());
    assert!(
        poll_once(&mut terminal, &waker).is_pending(),
        "the terminal cannot even be sent into the full queue"
    );
    let dropped = Instant::now();
    drop(terminal);
    let elapsed = dropped.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "the cancelled terminal parked on a full command queue: {elapsed:?}"
    );
    assert!(
        lease.is_retired(),
        "the cancelled terminal quarantines the lease behind the saturated queue"
    );

    drop(lease);
    assert_refused_after_return(&handle);
    release_write_fence(blocker);
    LocalExecutor::run(store.close());
}
