//! One owned SQLite connection per store handle.
//!
//! The connection lives on the handle's worker thread while idle. A statement or transaction runs
//! on a [`ConnectionLease`]: the connection moves out of the worker into the lease and returns when
//! the lease drops. Acquisition is FIFO and deadline-bound through a standard-library mutex and
//! condition variable, so no caller needs a Tokio context, and close ends the worker only after
//! every outstanding lease has returned.

use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection as _, Sqlite};

use crate::schema::SchemaRefusal;

/// Everything opening a store can fail with.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Schema(#[from] SchemaRefusal),
    #[error("the store connection acquisition deadline elapsed")]
    AcquireTimeout,
    #[error("the store connection is closed")]
    ConnectionClosed,
    #[error("the store connection acquisition timeout must be nonzero")]
    InvalidAcquireTimeout,
}

/// A cloneable handle to one SQLite connection owned by this store.
///
/// Every clone names the same connection and the same worker: closing one closes all of them.
#[derive(Clone)]
pub struct ConnectionHandle {
    inner: Arc<ConnectionInner>,
}

/// The sole way to reach the handle's connection.
///
/// While the lease lives, the connection is its own: no other acquisition can be served. Dropping
/// the connection back to the worker happens in [`Drop`], including while unwinding.
pub struct ConnectionLease {
    connection: Option<SqliteConnection>,
    inner: Arc<ConnectionInner>,
}

impl ConnectionLease {
    /// Starts a transaction borrowing this lease.
    ///
    /// The transaction's lifetime is the lease's, so callers that took
    /// `&mut Transaction<'_, Sqlite>` keep their signatures unchanged.
    pub async fn transaction(&mut self) -> Result<sqlx::Transaction<'_, Sqlite>, sqlx::Error> {
        self.as_connection().begin().await
    }

    fn as_connection(&mut self) -> &mut SqliteConnection {
        self.connection
            .as_mut()
            .expect("a live lease holds its connection")
    }
}

impl Deref for ConnectionLease {
    type Target = SqliteConnection;

    fn deref(&self) -> &Self::Target {
        self.connection
            .as_ref()
            .expect("a live lease holds its connection")
    }
}

impl DerefMut for ConnectionLease {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.connection
            .as_mut()
            .expect("a live lease holds its connection")
    }
}

impl Drop for ConnectionLease {
    fn drop(&mut self) {
        let Some(connection) = self.connection.take() else {
            return;
        };
        let mut state = self.inner.lock();
        let parked = state.commands.send(Command::Checkin(connection)).is_ok();
        state.idle = parked;
        state.leased = false;
        if !parked {
            // The worker is gone; the connection was closed on this thread instead.
            state.closed = true;
        }
        drop(state);
        self.inner.available.notify_all();
    }
}

impl ConnectionHandle {
    /// Five-second handle-acquisition deadline, matching SQLite's busy timeout.
    pub const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

    /// Takes the connection under the handle's current deadline.
    pub async fn acquire(&self) -> Result<ConnectionLease, StoreError> {
        self.acquire_with_timeout(self.acquire_timeout()).await
    }

    /// Takes the connection under `timeout` for this call only.
    ///
    /// A zero deadline is invalid; the handle's own deadline is not changed.
    pub async fn acquire_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<ConnectionLease, StoreError> {
        if timeout.is_zero() {
            return Err(StoreError::InvalidAcquireTimeout);
        }
        self.inner.checkout(timeout)
    }

    /// Changes the deadline later acquisitions start with; waiters keep the one they began with.
    pub fn set_acquire_timeout(&self, timeout: Duration) -> Result<(), StoreError> {
        let mut state = self.inner.lock();
        if state.closed {
            return Err(StoreError::ConnectionClosed);
        }
        if timeout.is_zero() {
            return Err(StoreError::InvalidAcquireTimeout);
        }
        state.acquire_timeout = timeout;
        Ok(())
    }

    /// The deadline new acquisitions start with.
    pub fn acquire_timeout(&self) -> Duration {
        self.inner.lock().acquire_timeout
    }

    /// Whether close was requested on this handle or any of its clones.
    pub fn is_closed(&self) -> bool {
        self.inner.lock().closed
    }

    /// Closes the connection and resolves after the worker acknowledged the exit.
    ///
    /// Idempotent and clone-safe: the first caller marks the handle closed, waits for every
    /// outstanding lease to return and has the worker close the connection; later callers wait for
    /// that same acknowledgement. A waiter woken by the close answers
    /// [`StoreError::ConnectionClosed`].
    pub async fn close(&self) -> Result<(), StoreError> {
        self.inner.close()
    }

    /// Adopts an already initialized connection onto a worker of its own.
    pub(crate) fn adopt(
        connection: SqliteConnection,
        acquire_timeout: Duration,
    ) -> Result<Self, StoreError> {
        if acquire_timeout.is_zero() {
            return Err(StoreError::InvalidAcquireTimeout);
        }
        let (commands, receiver) = mpsc::channel();
        let inner = Arc::new(ConnectionInner {
            state: Mutex::new(State {
                commands,
                acquire_timeout,
                next_ticket: 0,
                queue: VecDeque::new(),
                idle: true,
                leased: false,
                closed: false,
                close_sent: false,
                exited: false,
            }),
            available: Condvar::new(),
        });
        let weak = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("mindcore-sqlite-connection".to_string())
            .spawn(move || run_worker(connection, receiver, weak))
            .map_err(|error| {
                // The connection was never served; it closes on this thread with its own worker.
                StoreError::Sqlx(sqlx::Error::Configuration(
                    format!("the store connection worker could not be started: {error}").into(),
                ))
            })?;
        Ok(Self { inner })
    }

    /// The number of waiters queued for the connection, for the deterministic in-crate tests.
    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.inner.lock().queue.len()
    }
}

/// The shared control block: one connection, one queue, one worker.
struct ConnectionInner {
    state: Mutex<State>,
    /// Signalled when a lease returns, a waiter leaves, or the handle closes or exits.
    available: Condvar,
}

/// What one worker command asks for.
enum Command {
    /// Hand the parked connection to the waiting acquirer.
    Checkout(mpsc::Sender<SqliteConnection>),
    /// Park a returned connection on the worker again.
    Checkin(SqliteConnection),
    /// Close the connection and end the worker.
    Close,
}

struct State {
    commands: mpsc::Sender<Command>,
    acquire_timeout: Duration,
    next_ticket: u64,
    /// Waiters in arrival order; only the front one may take the connection.
    queue: VecDeque<u64>,
    /// The connection is parked on the worker and free.
    idle: bool,
    leased: bool,
    closed: bool,
    close_sent: bool,
    exited: bool,
}

impl ConnectionInner {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The mutex protects queue state only, never SQLite data: a panic elsewhere must not
        // strand the connection, so a poisoned lock is recovered instead of propagated.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn checkout(self: &Arc<Self>, timeout: Duration) -> Result<ConnectionLease, StoreError> {
        let deadline = Instant::now() + timeout;
        let mut state = self.lock();
        if state.closed {
            return Err(StoreError::ConnectionClosed);
        }
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.queue.push_back(ticket);
        loop {
            if state.closed {
                Self::leave(&mut state, ticket);
                drop(state);
                self.available.notify_all();
                return Err(StoreError::ConnectionClosed);
            }
            if state.queue.front() == Some(&ticket) && state.idle {
                state.queue.pop_front();
                state.idle = false;
                state.leased = true;
                let (reply, handed) = mpsc::channel();
                let sent = state.commands.send(Command::Checkout(reply)).is_ok();
                drop(state);
                if !sent {
                    return Err(self.worker_gone());
                }
                let connection = handed.recv().map_err(|_| self.worker_gone())?;
                return Ok(ConnectionLease {
                    connection: Some(connection),
                    inner: Arc::clone(self),
                });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                Self::leave(&mut state, ticket);
                drop(state);
                self.available.notify_all();
                return Err(StoreError::AcquireTimeout);
            }
            state = self
                .available
                .wait_timeout(state, left)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    fn close(&self) -> Result<(), StoreError> {
        let closer = {
            let mut state = self.lock();
            let first = !state.closed;
            state.closed = true;
            first
        };
        if closer {
            self.available.notify_all();
        }
        let mut state = self.lock();
        loop {
            if state.exited {
                return Ok(());
            }
            if closer && !state.leased && !state.close_sent {
                state.close_sent = true;
                if state.commands.send(Command::Close).is_err() {
                    // The worker is gone, so there is nothing left to acknowledge.
                    state.exited = true;
                    return Ok(());
                }
            }
            state = self
                .available
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn mark_exited(&self) {
        let mut state = self.lock();
        state.exited = true;
        state.idle = false;
        drop(state);
        self.available.notify_all();
    }

    /// Removes one waiter that gave up, so the queue never stalls behind it.
    fn leave(state: &mut State, ticket: u64) {
        if let Some(position) = state.queue.iter().position(|queued| *queued == ticket) {
            state.queue.remove(position);
        }
    }

    fn worker_gone(&self) -> StoreError {
        let mut state = self.lock();
        state.closed = true;
        state.leased = false;
        state.idle = false;
        drop(state);
        self.available.notify_all();
        StoreError::ConnectionClosed
    }
}

/// Runs the handle's worker: parks the connection, hands it out, and closes it on request.
///
/// The worker also exits when the last handle — a lease keeps one alive — is dropped, so a handle
/// dropped without close still releases its connection on this thread.
fn run_worker(
    connection: SqliteConnection,
    commands: mpsc::Receiver<Command>,
    inner: std::sync::Weak<ConnectionInner>,
) {
    let _exit = ExitGuard(inner);
    let mut parked = Some(connection);
    while let Ok(command) = commands.recv() {
        match command {
            Command::Checkout(reply) => match parked.take() {
                Some(connection) => {
                    if reply.send(connection).is_err() {
                        // The acquirer is gone; a dropped connection closes itself.
                        break;
                    }
                }
                None => break,
            },
            Command::Checkin(connection) => parked = Some(connection),
            Command::Close => break,
        }
    }
    if let Some(connection) = parked {
        let _ = futures_executor::block_on(connection.close());
    }
}

/// Marks the handle exited even when the worker unwinds, so close never waits forever.
struct ExitGuard(std::sync::Weak<ConnectionInner>);

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.0.upgrade() {
            inner.mark_exited();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqliteConnectOptions;
    use std::future::Future;
    use std::sync::mpsc::channel;

    /// A handle over a private in-memory database, with no store around it.
    fn bare_handle(acquire_timeout: Duration) -> ConnectionHandle {
        let options = SqliteConnectOptions::new().in_memory(true);
        let connection = futures_executor::block_on(SqliteConnection::connect_with(&options))
            .expect("open an in-memory connection");
        ConnectionHandle::adopt(connection, acquire_timeout).expect("adopt the connection")
    }

    /// Polls `ready` until it holds, so a queue observation never races the thread that fills it.
    fn wait_until(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "the expected state never arrived"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn acquisitions_are_served_in_arrival_order() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        let held = futures_executor::block_on(handle.acquire()).expect("the first lease");
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut threads = Vec::new();
        let mut go = Vec::new();
        for index in 0..3 {
            let (go_tx, go_rx) = channel::<()>();
            let handle = handle.clone();
            let order = Arc::clone(&order);
            threads.push(std::thread::spawn(move || {
                go_rx.recv().expect("the start token");
                let lease = futures_executor::block_on(handle.acquire()).expect("a queued lease");
                order.lock().expect("order lock").push(index);
                drop(lease);
            }));
            go.push(go_tx);
        }

        // Each waiter reaches the queue before the next one starts, so arrival order is fixed.
        for (index, go_tx) in go.iter().enumerate() {
            wait_until(|| handle.waiting() == index);
            go_tx.send(()).expect("wake the next waiter");
        }
        wait_until(|| handle.waiting() == 3);
        drop(held);

        for thread in threads {
            thread.join().expect("the waiter");
        }
        assert_eq!(
            *order.lock().expect("order lock"),
            vec![0, 1, 2],
            "waiters are served in arrival order"
        );
    }

    #[test]
    fn a_waiter_that_times_out_is_skipped_by_the_next_one() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        let held = futures_executor::block_on(handle.acquire()).expect("the first lease");

        let short = {
            let handle = handle.clone();
            std::thread::spawn(move || {
                futures_executor::block_on(handle.acquire_with_timeout(Duration::from_millis(25)))
                    .map(|_| ())
            })
        };
        wait_until(|| handle.waiting() == 1);

        let (go_tx, go_rx) = channel();
        let long = {
            let handle = handle.clone();
            std::thread::spawn(move || {
                go_rx.recv().expect("the start token");
                futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
                    .map(|_| ())
            })
        };
        go_tx.send(()).expect("start the second waiter");
        wait_until(|| handle.waiting() == 2);

        let expired = short.join().expect("the short waiter");
        assert!(
            matches!(expired, Err(StoreError::AcquireTimeout)),
            "the short deadline reports an acquisition timeout"
        );
        wait_until(|| handle.waiting() == 1);
        drop(held);
        assert!(
            long.join().expect("the long waiter").is_ok(),
            "the waiter behind the expired one is served"
        );
    }

    #[test]
    fn a_close_wakes_waiters_with_the_closed_error() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        let held = futures_executor::block_on(handle.acquire()).expect("the first lease");
        let (go_tx, go_rx) = channel();
        let waiter = {
            let handle = handle.clone();
            std::thread::spawn(move || {
                go_rx.recv().expect("the start token");
                futures_executor::block_on(handle.acquire_with_timeout(Duration::from_secs(2)))
                    .map(|_| ())
            })
        };
        go_tx.send(()).expect("start the waiter");
        wait_until(|| handle.waiting() == 1);

        let closer = {
            let handle = handle.clone();
            std::thread::spawn(move || futures_executor::block_on(handle.close()))
        };
        wait_until(|| handle.is_closed());
        assert!(
            matches!(
                waiter.join().expect("the waiter"),
                Err(StoreError::ConnectionClosed)
            ),
            "a waiter woken by close answers the closed error"
        );
        drop(held);
        closer.join().expect("the closer").expect("close succeeds");
        assert!(handle.is_closed());
        assert!(
            matches!(
                futures_executor::block_on(handle.acquire()),
                Err(StoreError::ConnectionClosed)
            ),
            "a closed handle refuses new acquisitions"
        );
    }

    #[test]
    fn a_lease_is_send_and_carries_a_send_transaction() {
        fn assert_send<T: Send>(_: &T) {}
        fn assert_send_future<F: Future + Send>(future: F) -> F {
            future
        }

        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        let lease = futures_executor::block_on(handle.acquire()).expect("the lease");
        assert_send(&lease);
        drop(lease);

        // The borrowed transaction future must stay `Send`, which is what the existing
        // `&mut Transaction<'_, Sqlite>` signatures depend on.
        let handle = handle.clone();
        let future = assert_send_future(async move {
            let mut lease = handle.acquire().await.expect("a lease");
            let transaction = lease.transaction().await.expect("a transaction");
            transaction.rollback().await
        });
        futures_executor::block_on(future).expect("the transaction rolls back");
    }

    #[test]
    fn a_zero_deadline_is_refused_without_closing_the_handle() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        assert!(matches!(
            futures_executor::block_on(handle.acquire_with_timeout(Duration::ZERO)),
            Err(StoreError::InvalidAcquireTimeout)
        ));
        assert!(matches!(
            handle.set_acquire_timeout(Duration::ZERO),
            Err(StoreError::InvalidAcquireTimeout)
        ));
        assert_eq!(
            handle.acquire_timeout(),
            ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT
        );
        handle
            .set_acquire_timeout(Duration::from_millis(250))
            .expect("a nonzero deadline");
        assert_eq!(handle.acquire_timeout(), Duration::from_millis(250));
    }

    #[test]
    fn a_lease_reads_and_writes_through_deref() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        futures_executor::block_on(async {
            let mut lease = handle.acquire().await.expect("the lease");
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
        futures_executor::block_on(handle.close()).expect("close the handle");
    }
}
