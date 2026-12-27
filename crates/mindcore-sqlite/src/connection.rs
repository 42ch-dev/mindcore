//! One owned SQLite connection per store handle.
//!
//! The connection rests in the handle's shared state while idle. A statement or transaction runs
//! on a [`ConnectionLease`]: the connection moves out of the state into the lease and returns when
//! the lease drops. Acquisition is FIFO and deadline-bound through a standard-library mutex and
//! registered wakers, so a contended acquisition returns `Pending` rather than parking the polling
//! thread: the same thread stays free to poll the lease holder, and the acquisition future stays
//! cancellable. No caller needs a Tokio context or timer. A worker thread owns the close — it takes
//! the connection out of the state, closes it, and only then marks the handle exited — and wakes
//! waiters whose deadline elapsed, so a caller parked without a wake still observes its timeout.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use mindcore_spi::Cancelled;
use sqlx::sqlite::SqliteConnection;
use sqlx::{Connection as _, Sqlite, Transaction};

use crate::executor::LocalExecutor;
use crate::open_lock::OwnerGuard;
#[cfg(test)]
use crate::open_lock::OwnerToken;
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
    /// The write fence itself never opened before the caller's deadline: SQLite answered the
    /// contention its busy handler gave up on. Ordinary writer contention, not a storage failure.
    #[error("the store connection fence deadline elapsed before the transaction opened")]
    FenceTimeout,
    #[error("the store connection is closed")]
    ConnectionClosed,
    #[error("the store connection acquisition timeout must be nonzero")]
    InvalidAcquireTimeout,
    /// Another independent open in this process already owns this database file.
    #[error("the store {} is already open in this process", .0.display())]
    AlreadyOpen(PathBuf),
    /// A write operation was attempted on a read-only store handle.
    #[error("the store connection is read-only")]
    ReadOnly,
    /// A read-only open met a database file that is missing, empty, or uninitialized.
    #[error("the store {} is not initialized", .0.display())]
    NotInitialized(PathBuf),
    /// A read-only open met a database whose schema still has pending embedded migrations.
    #[error("the store requires migrations: applied {applied:?}, embedded {embedded:?}")]
    MigrationRequired {
        applied: Vec<i64>,
        embedded: Vec<i64>,
    },
    /// Another process (or independent writer handle) already holds the companion writer lock.
    #[error("the store writer lock for {} is held by another process", .0.display())]
    WriterLocked(PathBuf),
    /// The database file has more than one hard link (`nlink() > 1`).
    #[error("the store {} has multiple hard links and is refused", .0.display())]
    HardLinkRefused(PathBuf),
}

/// The effective access mode a [`MindStore`](crate::MindStore) or [`ConnectionHandle`] serves under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessMode {
    /// Writes are permitted; this handle owns the companion writer lock and process claim.
    ReadWrite,
    /// SQLite atomic writes are permitted via WAL + `BEGIN IMMEDIATE` + `busy_timeout`, but this
    /// handle does not own the companion writer lock (bare-Git and multi-step `ingest` writes must
    /// refuse with `READ_ONLY_SECONDARY`).
    SharedSqlite,
    /// Reads only (`PRAGMA query_only = ON`); writes fail with [`StoreError::ReadOnly`].
    ReadOnly,
}

/// A cloneable handle to one SQLite connection owned by this store.
///
/// Every clone names the same connection and the same worker: closing one closes all of them.
/// Dropping the last clone notifies the worker without destroying the shared state or parked
/// connection on the caller thread; the worker retains its own `Arc<ConnectionInner>` and runs
/// close -> release owner/writer lock -> ack exit before exiting.
#[derive(Clone)]
pub struct ConnectionHandle {
    handle: Arc<HandleToken>,
}

/// Tracks live external [`ConnectionHandle`] clones separately from the worker's own
/// `Arc<ConnectionInner>` so last-handle drop never tears down the connection on the caller thread.
struct HandleToken {
    inner: Arc<ConnectionInner>,
}

impl Drop for HandleToken {
    fn drop(&mut self) {
        let wakers = {
            let mut state = self.inner.lock();
            state.handles_alive = false;
            state.closed = true;
            // Signal the worker without marking `exited`: dropping the sender wakes `recv()` with
            // `Disconnected` even if a close send had failed, and `ExitGuard` runs full teardown
            // (await any outstanding lease -> close connection -> release owner/lock -> ack exit).
            state.commands.take();
            state.take_wakers()
        };
        self.inner.teardown_cv.notify_all();
        wake(wakers);
    }
}

/// Which terminal statement a fence actually observed, as opposed to the decision it was handed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FenceTerminal {
    /// `COMMIT` answered successfully.
    Committed,
    /// `ROLLBACK` answered successfully: the work did not stand.
    RolledBack,
}

/// The sole way to reach the handle's connection.
///
/// While the lease lives, the connection is its own: no other acquisition can be served. Dropping
/// the connection back to the worker happens in [`Drop`], including while unwinding.
pub struct ConnectionLease {
    connection: Option<SqliteConnection>,
    inner: Arc<ConnectionInner>,
    /// The effective access mode captured when this lease started (updated atomically on promotion).
    access_mode: AccessMode,
    /// The transaction state the lease's return decides, borrowed apart from the connection so a
    /// [`TransactionGuard`] can own the transaction and this record at the same time.
    terminal: LeaseTerminalState,
    /// The connection's own busy policy while a deadline displaces it. A fence puts it back before
    /// its work runs; a fence the deadline stopped leaves it here, and the lease's return restores
    /// it before the connection can be served again.
    bounded_busy: Option<i64>,
    /// Counts terminal statements driven to their answer; test-only, so a regression can tell an
    /// observed terminal from SQLx's destructor-queued rollback.
    #[cfg(test)]
    observed_terminals: AtomicUsize,
    /// Test-only: panics right after a successful `BEGIN`, so the conservative begin-panic policy
    /// is covered without an injectable SQLx fault.
    #[cfg(test)]
    panic_after_begin: bool,
    /// Set by [`Self::refuse_next_policy_restore`], so a regression can prove a restore the
    /// database did not answer closes the handle instead of serving an unproven policy.
    restore_failure: bool,
}

/// The terminal state a lease's return decides, split out so a [`TransactionGuard`] can own the
/// transaction that borrows the connection and this record at the same time.
struct LeaseTerminalState {
    /// Set when the database did not prove this connection's terminal state: its return closes
    /// the handle instead of parking the connection for another acquisition.
    retired: bool,
    /// Set while a transaction [`ConnectionLease::begin_transaction`] opened is still owed its
    /// terminal. The lease's return is the last place that can be decided, so it drives the
    /// rollback itself.
    transaction_owed: bool,
    /// Set from the moment a `BEGIN` is issued until its answer arrives. An unobserved answer may
    /// still open a transaction on the worker, so the lease's return closes the handle instead of
    /// serving the connection or driving a statement that would wait on that worker; a later
    /// `begin_transaction` on that same lease quarantines it instead of issuing a statement.
    begin_unproven: bool,
}

impl LeaseTerminalState {
    /// Gives the connection back to nothing instead of driving the transaction it owes.
    ///
    /// Closing rolls back whatever the transaction left open, so deciding this needs no statement:
    /// nothing runs on the dropping thread and no later acquisition can start inside a transaction
    /// nobody ended. The owed flag is cleared with the retirement so the lease's own return does
    /// not drive a rollback the close already makes pointless.
    fn quarantine_owed_transaction(&mut self) {
        self.retired = true;
        self.transaction_owed = false;
    }
}

impl ConnectionLease {
    /// The effective access mode this lease currently runs under.
    pub fn access_mode(&self) -> AccessMode {
        self.access_mode
    }

    /// Returns [`StoreError::ReadOnly`] when this lease cannot perform SQLite writes
    /// ([`AccessMode::ReadOnly`]). Both [`AccessMode::ReadWrite`] and
    /// [`AccessMode::SharedSqlite`] are permitted.
    pub fn ensure_sqlite_writable(&self) -> Result<(), StoreError> {
        if self.access_mode == AccessMode::ReadOnly {
            return Err(StoreError::ReadOnly);
        }
        Ok(())
    }

    /// Returns [`StoreError::ReadOnly`] unless this lease holds exclusive write ownership
    /// ([`AccessMode::ReadWrite`]).
    pub fn ensure_exclusive_writer(&self) -> Result<(), StoreError> {
        if self.access_mode != AccessMode::ReadWrite {
            return Err(StoreError::ReadOnly);
        }
        Ok(())
    }

    /// Returns [`StoreError::ReadOnly`] unless this lease holds exclusive write ownership
    /// ([`AccessMode::ReadWrite`]).
    pub fn ensure_writable(&self) -> Result<(), StoreError> {
        self.ensure_exclusive_writer()
    }

    /// Replaces the parked read-only or shared-SQLite connection with a newly opened writable
    /// connection and installs the companion writer guard atomically across all clones of this
    /// handle.
    ///
    /// Returns `Err((new_connection, guard, StoreError::ConnectionClosed))` if the handle was
    /// closed before promotion committed, leaving ownership and teardown to the caller.
    pub(crate) fn promote_in_place(
        &mut self,
        new_connection: SqliteConnection,
        guard: OwnerGuard,
    ) -> Result<SqliteConnection, (SqliteConnection, OwnerGuard, StoreError)> {
        let previous_guard = {
            let mut state = self.inner.lock();
            if state.closed {
                return Err((new_connection, guard, StoreError::ConnectionClosed));
            }
            let previous_guard = state.owner_guard.replace(guard);
            state.access_mode = AccessMode::ReadWrite;
            previous_guard
        };
        drop(previous_guard);
        self.access_mode = AccessMode::ReadWrite;
        Ok(self
            .connection
            .replace(new_connection)
            .expect("a live lease holds its connection"))
    }

    /// Starts a transaction borrowing this lease.
    ///
    /// The transaction's lifetime is the lease's, so callers that took
    /// `&mut Transaction<'_, Sqlite>` keep their signatures unchanged. This is the raw path: SQLx
    /// builds the transaction itself, so this lease's unproven record does not cover its `BEGIN`
    /// and its terminal is never observed here. It refuses to start at all on a lease that cannot
    /// prove its transaction state, exactly like the other begin entries.
    pub async fn transaction(&mut self) -> Result<sqlx::Transaction<'_, Sqlite>, sqlx::Error> {
        self.refuse_unprovable_begin()?;
        self.drain_command_channel().await?;
        self.as_connection().begin().await
    }

    /// Drives one cheap statement to its answer, so the worker has consumed every command queued
    /// before it.
    ///
    /// SQLx queues commands on a bounded channel and parks the sending thread while it is full.
    /// With the lease exclusive, an observed statement leaves that channel empty, so the single
    /// command SQLx itself sends while building a transaction cannot block; a cancellation here
    /// owns no transaction, so its drop queues nothing either.
    async fn drain_command_channel(&mut self) -> Result<(), sqlx::Error> {
        let connection = self
            .connection
            .as_mut()
            .expect("a live lease holds its connection");
        sqlx::query("SELECT 1")
            .execute(connection)
            .await
            .map(|_| ())
    }

    /// Refuses to issue a `BEGIN` from a lease whose transaction state it cannot prove.
    ///
    /// A retired lease is already quarantined; an earlier `BEGIN` whose answer was cancelled may
    /// still open a transaction on the worker; and a transaction this lease opened and never ended
    /// still owes its terminal. In the last two cases a new `BEGIN` would be answered inside that
    /// state and its own answer would erase the only record of it, so this quarantines the lease
    /// instead. Nothing is issued and no state is cleared on the refusal path; the caller has to
    /// acquire the handle again, which the closed handle refuses.
    fn refuse_unprovable_begin(&mut self) -> Result<(), sqlx::Error> {
        if self.terminal.retired {
            return Err(sqlx::Error::Protocol(
                "the lease is quarantined, so no transaction can be opened on it".into(),
            ));
        }
        if self.terminal.begin_unproven {
            self.terminal.retired = true;
            return Err(sqlx::Error::Protocol(
                "the lease's earlier BEGIN was cancelled before its answer, so its transaction \
                 state is unknown; the lease is quarantined"
                    .into(),
            ));
        }
        if self.terminal.transaction_owed {
            self.terminal.retired = true;
            return Err(sqlx::Error::Protocol(
                "the lease's earlier transaction still owes its terminal, so a new BEGIN would \
                 run inside it; the lease is quarantined"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Quarantines this connection: returning the lease closes the handle instead of parking the
    /// connection, so no later acquisition runs on a state the database did not prove.
    ///
    /// This is the failure boundary of [`Self::fenced_until`] and of any caller that could not
    /// observe a terminal statement. It never undoes work that already stands; it only prevents
    /// reuse. The caller must not run further statements on a retired lease.
    #[doc(hidden)]
    pub fn retire(&mut self) {
        self.terminal.retired = true;
    }

    /// Whether this lease is already quarantined, before it is dropped.
    ///
    /// Set as soon as a terminal statement fails or panics, or a panic interrupts `BEGIN`. A
    /// caller that catches the panic can therefore tell that further statements are forbidden and
    /// that cleanup runs on a connection the handle will close; a failed `BEGIN` alone answers
    /// `false` and leaves the lease usable.
    #[doc(hidden)]
    pub fn is_retired(&self) -> bool {
        self.terminal.retired
    }

    /// Test-only: makes the next [`Self::fenced_until`] panic right after a successful `BEGIN`.
    #[cfg(test)]
    fn inject_begin_panic(&mut self) {
        self.panic_after_begin = true;
    }

    /// Test seam: makes the next drop-time busy-policy restore answer a failure.
    ///
    /// Putting the configured policy back is a statement like any other, and no ordinary state
    /// makes it fail, so a regression can only cover that path by refusing it.
    #[doc(hidden)]
    pub fn refuse_next_policy_restore(&mut self) {
        self.restore_failure = true;
    }

    /// Runs one `BEGIN IMMEDIATE` fence on this lease, bounded by `deadline`, and observes its
    /// terminal statement.
    ///
    /// `work` runs on the calling thread with the whole lease held and the write fence open, so
    /// another lease of this handle cannot interleave with the work. `commit` decides the terminal
    /// statement from the value `work` returned. The terminal statement is driven to completion by
    /// [`LocalExecutor::run`] on this thread while SQLx executes it on the connection's own worker,
    /// and its answer is observed: a `Transaction` that is merely dropped only queues a rollback,
    /// which is not evidence that the connection is clean.
    ///
    /// Waiting for the write lock is SQLite's own busy policy, so the deadline is handed to it:
    /// `busy_timeout` becomes what is left of the deadline for the `BEGIN` and is restored to its
    /// configured value before `work` runs. A fence that cannot open in time answers
    /// [`StoreError::FenceTimeout`]; a fence that opens only after the deadline is rolled back,
    /// observed, and answered the same way, so late work never runs on it.
    ///
    /// A panic in `work` or `commit` rolls the transaction back and observes that rollback before
    /// the panic is resumed. A panic while driving `BEGIN` leaves the transaction state unproven,
    /// so it retires the lease and resumes the panic as well. A failed or panicked commit or
    /// rollback retires this lease: SQLite did not prove the terminal state, so the connection is
    /// closed rather than reused.
    ///
    /// A failed `BEGIN` leaves no open transaction and does not retire the lease. Must not run on a
    /// thread already inside [`LocalExecutor::run`].
    ///
    /// Refuses before any statement, with [`StoreError::Sqlx`] carrying
    /// [`sqlx::Error::Protocol`], when the lease cannot prove its transaction state; see
    /// [`Self::refuse_unprovable_begin`].
    #[doc(hidden)]
    pub fn fenced_until<T>(
        &mut self,
        deadline: Instant,
        work: impl FnOnce(&mut Transaction<'_, Sqlite>) -> T,
        commit: impl FnOnce(&T) -> bool,
    ) -> Result<T, StoreError> {
        self.fenced_until_observed(deadline, work, commit)
            .map(|(value, _terminal)| value)
    }

    /// [`Self::fenced_until`] with the terminal statement it actually observed.
    ///
    /// The `commit` closure only decides; the answer a worker acts on is which statement the
    /// database proved. A worker that owns post-commit work must key it on [`FenceTerminal::Committed`],
    /// so a rollback it decided — or a rollback the deadline forced — is never read as a commit.
    #[doc(hidden)]
    pub fn fenced_until_observed<T>(
        &mut self,
        deadline: Instant,
        work: impl FnOnce(&mut Transaction<'_, Sqlite>) -> T,
        commit: impl FnOnce(&T) -> bool,
    ) -> Result<(T, FenceTerminal), StoreError> {
        self.ensure_sqlite_writable()?;
        self.refuse_unprovable_begin()?;
        // SQLx sends one command to build the transaction below, and its destructor sends another on
        // a failure; an observed statement leaves the exclusive lease's command channel empty, so
        // neither send can park this thread behind a full queue.
        LocalExecutor::run(self.drain_command_channel())?;
        // `BEGIN IMMEDIATE` takes the writer lock before `work` reads anything it protects, so a
        // second connection or process cannot commit a conflicting write inside the fence.
        #[cfg(test)]
        let injected_begin_panic = self.panic_after_begin;
        // If driving `BEGIN` unwinds, the probe retires the lease on the way out: the transaction
        // state was never established, so closing is the only provable terminal state.
        let mut begin_probe = BeginProbe {
            retired: &mut self.terminal.retired,
            proven: false,
        };
        // A previous fence that could not open left the deadline's policy installed and recorded
        // the connection's own one here: that is the value to restore, never the temporary one the
        // PRAGMA now answers.
        let recorded = self.bounded_busy;
        let connection = self
            .connection
            .as_mut()
            .expect("a live lease holds its connection");
        let configured = match recorded {
            Some(configured) => configured,
            None => LocalExecutor::run(
                sqlx::query_scalar::<_, i64>("PRAGMA busy_timeout").fetch_one(&mut *connection),
            )?,
        };
        let bounded = i64::try_from(
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis(),
        )
        .unwrap_or(i64::MAX)
        .max(1);
        // The only dynamic value is an integer this call derived from its own deadline, never a
        // caller's text: a pragma value cannot be bound, so the statement is asserted safe.
        LocalExecutor::run(
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "PRAGMA busy_timeout = {bounded}"
            )))
            .execute(&mut *connection),
        )?;
        // From here the connection is on the deadline's policy: the lease's return is the last
        // place it can be put back, so it is recorded before the fence opens.
        self.bounded_busy = Some(configured);
        // Test seam: the fence's `BEGIN` is the publication's own begin, so the handle's gate
        // reaches it exactly as it reaches `TransactionGuard::begin`. The hold is read before the
        // lease's connection is borrowed for the statement.
        #[cfg(any(test, feature = "test-gates"))]
        let gate = BeginGate {
            hold: self.inner.armed_begin_hold(),
            inner: Arc::clone(&self.inner),
        };
        #[cfg(any(test, feature = "test-gates"))]
        let begin = {
            let mut begin = std::pin::pin!(connection.begin_with("BEGIN IMMEDIATE"));
            let first = LocalExecutor::run(first_suspended_poll(
                begin.as_mut(),
                &gate.inner.begin_suspensions,
            ));
            if let Some(hold) = gate.hold {
                hold.reach();
                LocalExecutor::run(hold.held());
            }
            match first {
                Some(answer) => answer,
                None => LocalExecutor::run(begin),
            }
        };
        #[cfg(not(any(test, feature = "test-gates")))]
        let begin = LocalExecutor::run(connection.begin_with("BEGIN IMMEDIATE"));
        #[cfg(test)]
        if injected_begin_panic {
            panic!("the test injected a panic while driving BEGIN");
        }
        begin_probe.proven = true;
        // A failed `BEGIN` leaves no open transaction and does not retire the lease. The connection
        // it owns keeps the deadline's policy until the lease returns, so that fence's own cleanup
        // fails fast too; `bounded_busy` is what puts the configured policy back before reuse.
        let mut transaction = match begin {
            Ok(transaction) => transaction,
            Err(error) => return Err(fence_refusal(error)),
        };
        // The configured policy goes back before any work runs: only the `BEGIN` above was bounded
        // by the deadline, and the connection's own policy governs everything after it.
        let restored = LocalExecutor::run(
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "PRAGMA busy_timeout = {configured}"
            )))
            .execute(&mut *transaction),
        );
        if let Err(error) = restored {
            // The connection's own policy is no longer provable: close it rather than reuse it,
            // with the transaction rolled back first so its state is decided here.
            let _ = LocalExecutor::run(transaction.rollback());
            begin_probe.quarantine();
            return Err(StoreError::Sqlx(error));
        }
        self.bounded_busy = None;
        if Instant::now() >= deadline {
            // The busy handler answered at the edge of the deadline and the fence opened anyway.
            // Nothing protected runs on a fence that arrived late; the rollback is observed first.
            return match LocalExecutor::run(transaction.rollback()) {
                Ok(()) => Err(StoreError::FenceTimeout),
                Err(error) => {
                    begin_probe.quarantine();
                    Err(StoreError::Sqlx(error))
                }
            };
        }
        #[cfg(test)]
        let observed = &self.observed_terminals;
        let decision = catch_unwind(AssertUnwindSafe(|| {
            let value = work(&mut transaction);
            let commit = commit(&value);
            (value, commit)
        }));
        let (value, commit) = match decision {
            Ok(decision) => decision,
            Err(panic) => {
                // SQLx's `Transaction::drop` would queue this rollback without answering here, so
                // the unwind observes it first and retires the connection when it cannot.
                // Test-only: the count rises only when the rollback future answers; a destructor
                // queuing the rollback (the drop-only mutant) leaves it at zero.
                let rolled_back = catch_unwind(AssertUnwindSafe(|| {
                    let answer = LocalExecutor::run(transaction.rollback());
                    #[cfg(test)]
                    observed.fetch_add(1, Ordering::SeqCst);
                    answer
                }));
                if !matches!(rolled_back, Ok(Ok(()))) {
                    begin_probe.quarantine();
                }
                resume_unwind(panic);
            }
        };
        let (terminal, observed_terminal) = if commit {
            (
                catch_unwind(AssertUnwindSafe(|| {
                    let answer = LocalExecutor::run(transaction.commit());
                    #[cfg(test)]
                    observed.fetch_add(1, Ordering::SeqCst);
                    answer
                })),
                FenceTerminal::Committed,
            )
        } else {
            (
                catch_unwind(AssertUnwindSafe(|| {
                    let answer = LocalExecutor::run(transaction.rollback());
                    #[cfg(test)]
                    observed.fetch_add(1, Ordering::SeqCst);
                    answer
                })),
                FenceTerminal::RolledBack,
            )
        };
        match terminal {
            Ok(Ok(())) => Ok((value, observed_terminal)),
            Ok(Err(error)) => {
                // A failed commit or rollback can leave an open transaction, and closing is the
                // only terminal state that is provable without another statement on this handle.
                begin_probe.quarantine();
                Err(StoreError::Sqlx(error))
            }
            Err(panic) => {
                begin_probe.quarantine();
                resume_unwind(panic);
            }
        }
    }

    /// Opens one transaction on this lease and records that its terminal is still owed.
    ///
    /// The transaction is the lease's own: the caller runs its statements on the connection the
    /// lease already derefs to, ends it with [`Self::commit_transaction`] or
    /// [`Self::rollback_transaction`], and never hands the connection back from inside it. An exit
    /// that ends neither — an early refusal, a failed statement, a cancelled or panicking future —
    /// leaves the rollback to the lease's own return, which drives it before the connection can be
    /// served again.
    ///
    /// Only the statement's answer proves whether it opened a transaction. Until that answer
    /// arrives the lease records the begin as unproven: a caller cancelled or panicking in that
    /// interval returns a connection the worker may still open a transaction on, so [`Drop`]
    /// closes the handle instead of serving or waiting on it.
    ///
    /// An unproven begin outlives its cancelled caller: a later call on the same lease cannot know
    /// what the first statement left behind, so it quarantines the lease and answers
    /// [`sqlx::Error::Protocol`] without touching the connection. Only the connection closing ends
    /// that state. A transaction this lease opened and never ended refuses the same way: a new
    /// `BEGIN` would be answered inside it.
    ///
    /// A `BEGIN` the database answered with a refusal left no transaction open, so the lease stays
    /// unretired and usable, exactly as [`Self::fenced_until`]'s failed begin does.
    #[doc(hidden)]
    pub async fn begin_transaction(&mut self, mode: &'static str) -> Result<(), sqlx::Error> {
        if self.access_mode == AccessMode::ReadOnly && is_write_begin(mode) {
            return Err(sqlx::Error::Configuration(Box::new(StoreError::ReadOnly)));
        }
        self.refuse_unprovable_begin()?;
        self.terminal.begin_unproven = true;
        let connection = self
            .connection
            .as_mut()
            .expect("a live lease holds its connection");
        let suspensions = &self.inner.begin_suspensions;
        let begun = observe_first_suspension(
            sqlx::query(sqlx::AssertSqlSafe(mode)).execute(connection),
            suspensions,
        )
        .await;
        // The answer is in hand, so the state is proven from here on: either the transaction is
        // owed or the database refused it and nothing is open.
        self.terminal.begin_unproven = false;
        match begun {
            Ok(_) => {
                self.terminal.transaction_owed = true;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Commits the transaction [`Self::begin_transaction`] opened, observing the answer.
    ///
    /// A commit the database did not answer can leave the transaction open, so the lease retires
    /// and the handle closes instead of serving a state nothing proved.
    #[doc(hidden)]
    pub async fn commit_transaction(&mut self) -> Result<(), sqlx::Error> {
        self.terminal_transaction("COMMIT").await
    }

    /// Rolls [`Self::begin_transaction`]'s transaction back, observing the answer.
    #[doc(hidden)]
    pub async fn rollback_transaction(&mut self) -> Result<(), sqlx::Error> {
        self.terminal_transaction("ROLLBACK").await
    }

    /// Drives the transaction's terminal statement to its answer.
    async fn terminal_transaction(&mut self, statement: &'static str) -> Result<(), sqlx::Error> {
        let answer = sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(self.as_connection())
            .await
            .map(|_| ());
        match answer {
            Ok(()) => {
                self.terminal.transaction_owed = false;
                Ok(())
            }
            Err(error) => {
                // The transaction may still be open and this handle has no way to prove otherwise:
                // closing is the only terminal state left to it.
                self.terminal.retired = true;
                Err(error)
            }
        }
    }

    fn as_connection(&mut self) -> &mut SqliteConnection {
        self.connection
            .as_mut()
            .expect("a live lease holds its connection")
    }
}

/// One transaction on a lease, ended by an explicit observed terminal.
///
/// [`Self::begin`] drives the lease's cancellable `BEGIN` protocol: a refused begin leaves the
/// lease usable, and a cancelled or panicking one is quarantined by the lease's own return.
/// Statements run on the transaction the guard owns ([`Deref`]): a helper that takes
/// `&mut Transaction<'_, Sqlite>` receives the guard by deref coercion (`&mut guard`), and a
/// statement runs as `&mut **guard`.
///
/// Only [`Self::commit`] and [`Self::rollback`] observe the terminal: SQLx's
/// `Transaction::commit`/`rollback` take the transaction by value, and a value cannot be moved out
/// of the mutable borrow this guard exposes. That prevents consuming *this* transaction elsewhere;
/// it does not make the underlying connection statement-only. Textual `COMMIT`/`ROLLBACK`, or a
/// second [`sqlx::Connection::begin`] through the deref chain, stay reachable and are unsupported
/// caller uses no guard can see; ending the transaction textually and then committing fails the
/// terminal, which quarantines this connection conservatively.
///
/// A guard dropped without an observed terminal closes the connection through the lease instead of
/// parking it, and the lease then runs no statement at all: neither the transaction nor a deferred
/// busy policy is worth SQL on a connection that is closing. A terminal that was already dispatched
/// may still run on the worker before the close, so quarantine guarantees that no later acquisition
/// is served, never that the statement's outcome is undone.
///
/// The guard drives SQLx's own terminal after emptying the connection's command channel, so the
/// terminal and any rollback SQLx queues when it fails cannot meet a full queue. Only a guard that
/// ends without a terminal suppresses SQLx's destructor, and it does so on a connection that is
/// closing.
#[doc(hidden)]
pub struct TransactionGuard<'a> {
    transaction: Option<Transaction<'a, Sqlite>>,
    /// The lease's transaction record, borrowed apart from the connection the transaction owns.
    terminal: &'a mut LeaseTerminalState,
    /// The handle's counters, so the terminal's suspension is observable to the regressions.
    inner: &'a Arc<ConnectionInner>,
    /// True once a terminal statement answered success; only then does the guard owe nothing.
    ended: bool,
}

impl<'a> TransactionGuard<'a> {
    /// Opens one transaction on `lease` and waits for the database's answer.
    pub async fn begin(
        lease: &'a mut ConnectionLease,
        mode: &'static str,
    ) -> Result<Self, sqlx::Error> {
        if lease.access_mode == AccessMode::ReadOnly && is_write_begin(mode) {
            return Err(sqlx::Error::Configuration(Box::new(StoreError::ReadOnly)));
        }
        // Every begin entry refuses the same unprovable states before issuing anything, so a
        // cancelled `BEGIN` or an owed transaction from another entry cannot be erased here.
        lease.refuse_unprovable_begin()?;
        // An observed statement leaves the exclusive lease's command channel empty, so the one
        // command SQLx sends to build the transaction below cannot park this thread behind a full
        // queue; a cancellation here owns no transaction, so its drop queues nothing either.
        lease.drain_command_channel().await?;
        let ConnectionLease {
            connection,
            terminal,
            inner,
            ..
        } = lease;
        let connection = connection
            .as_mut()
            .expect("a live lease holds its connection");
        // Recorded before the statement is polled, so a cancellation or panic before its answer
        // closes the connection instead of guessing whether a transaction opened.
        terminal.begin_unproven = true;
        #[cfg(any(test, feature = "test-gates"))]
        let begun = {
            let hold = inner.armed_begin_hold();
            let mut begin = std::pin::pin!(connection.begin_with(sqlx::AssertSqlSafe(mode)));
            let first = first_suspended_poll(begin.as_mut(), &inner.begin_suspensions).await;
            if let Some(hold) = hold {
                hold.reach();
                hold.held().await;
            }
            match first {
                Some(answer) => answer,
                None => begin.await,
            }
        };
        #[cfg(not(any(test, feature = "test-gates")))]
        let begun = observe_first_suspension(
            connection.begin_with(sqlx::AssertSqlSafe(mode)),
            &inner.begin_suspensions,
        )
        .await;
        terminal.begin_unproven = false;
        let transaction = begun?;
        terminal.transaction_owed = true;
        inner.transactions.fetch_add(1, Ordering::SeqCst);
        Ok(Self {
            transaction: Some(transaction),
            terminal,
            inner,
            ended: false,
        })
    }

    /// Commits and consumes the guard, observing SQLx's terminal answer.
    ///
    /// A refusal or a cancellation quarantines the lease: the connection closes instead of serving
    /// a transaction nobody ended.
    pub async fn commit(self) -> Result<(), sqlx::Error> {
        self.finish(true).await
    }

    /// Rolls the transaction back and consumes the guard, observing the answer.
    pub async fn rollback(self) -> Result<(), sqlx::Error> {
        self.finish(false).await
    }

    /// Drives SQLx's own terminal and ends the guard.
    ///
    /// One cheap statement runs first: the worker answers it only after consuming every command
    /// queued before it, and this lease is exclusive, so SQLx's bounded command channel is empty
    /// when the terminal sends. Neither the terminal's own command nor the rollback SQLx queues
    /// when the terminal fails can therefore park this thread behind a full queue. The quarantine
    /// is marked before the terminal, so no exit from it can leave the connection looking reusable;
    /// an observed success clears it again, and SQLx clears its own transaction depth on the way.
    async fn finish(mut self, commit: bool) -> Result<(), sqlx::Error> {
        let transaction = self
            .transaction
            .as_mut()
            .expect("a live guard holds its transaction");
        if let Err(error) = sqlx::query("SELECT 1").execute(&mut **transaction).await {
            // Nothing could be proven about the terminal, so the connection closes instead.
            self.terminal.quarantine_owed_transaction();
            self.ended = true;
            self.forget_transaction();
            return Err(error);
        }
        // Marked before the terminal, so an error or a cancellation inside SQLx cannot leave this
        // connection looking reusable.
        self.terminal.quarantine_owed_transaction();
        let transaction = self
            .transaction
            .take()
            .expect("a live guard holds its transaction");
        // The wrapper only records the statement's first suspension, so a regression can cancel it
        // while it is in flight instead of racing a fast worker.
        #[cfg(not(any(test, feature = "test-gates")))]
        let answer = if commit {
            observe_first_suspension(transaction.commit(), &self.inner.terminal_suspensions).await
        } else {
            observe_first_suspension(transaction.rollback(), &self.inner.terminal_suspensions).await
        };
        // Test seam: the same recording, plus a pause past the dispatched terminal's first
        // suspension, so a caller cancelled at the hold abandons a statement SQLx already sent.
        #[cfg(any(test, feature = "test-gates"))]
        let answer = if commit {
            gated_terminal(transaction.commit(), self.inner).await
        } else {
            gated_terminal(transaction.rollback(), self.inner).await
        };
        if answer.is_ok() {
            // The observed terminal ended the transaction and cleared SQLx's depth, so the lease is
            // serving again.
            self.terminal.retired = false;
            self.ended = true;
        }
        answer
    }

    /// Takes the transaction out of the guard and suppresses SQLx's destructor.
    ///
    /// This runs only where the lease is closing: an unended guard, a cancelled begin, or a drain
    /// that could not be answered. The forgotten value owns a borrow and one flag, no allocation;
    /// the worker holds no reference to it, and the rollback SQLx would queue from its destructor is
    /// redundant because closing rolls the native transaction back and the worker's depth record
    /// dies with the connection.
    fn forget_transaction(&mut self) {
        if let Some(transaction) = self.transaction.take() {
            std::mem::forget(transaction);
        }
    }
}

impl<'a> Deref for TransactionGuard<'a> {
    type Target = Transaction<'a, Sqlite>;

    fn deref(&self) -> &Self::Target {
        self.transaction
            .as_ref()
            .expect("a live guard holds its transaction")
    }
}

impl<'a> DerefMut for TransactionGuard<'a> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.transaction
            .as_mut()
            .expect("a live guard holds its transaction")
    }
}

impl Drop for TransactionGuard<'_> {
    fn drop(&mut self) {
        // The quarantine is decided before anything else, so no later step can contradict it, and
        // no statement or SQLx send runs from a thread that only returns the lease.
        if !self.ended {
            self.terminal.quarantine_owed_transaction();
        }
        self.forget_transaction();
    }
}

/// Drives one `BEGIN` future, recording its first suspension on the handle's counter.
///
/// The send may itself be pending on SQLx's bounded command channel, so this marks the stage the
/// statement reached, not a delivered command: a cancellation before the answer therefore leaves
/// the lease's begin unproven instead of guessing.
async fn observe_first_suspension<F: Future>(future: F, suspensions: &AtomicUsize) -> F::Output {
    let mut recorded = false;
    let mut statement = std::pin::pin!(future);
    std::future::poll_fn(move |context: &mut Context<'_>| {
        let poll = statement.as_mut().poll(context);
        if !recorded && poll.is_pending() {
            recorded = true;
            suspensions.fetch_add(1, Ordering::SeqCst);
        }
        poll
    })
    .await
}

/// Polls one statement future once, counting a first suspension exactly as
/// [`observe_first_suspension`] does, and reports an answer the first poll already had.
///
/// The future is polled in the caller's task, so it stays registered with that task's waker
/// between this poll and whoever awaits it next; the caller owns it across the gap.
#[cfg(any(test, feature = "test-gates"))]
async fn first_suspended_poll<F: Future>(
    mut statement: Pin<&mut F>,
    suspensions: &AtomicUsize,
) -> Option<F::Output> {
    std::future::poll_fn(move |context: &mut Context<'_>| {
        Poll::Ready(match statement.as_mut().poll(context) {
            Poll::Pending => {
                suspensions.fetch_add(1, Ordering::SeqCst);
                None
            }
            Poll::Ready(answer) => Some(answer),
        })
    })
    .await
}

/// Drives one real terminal future and pauses it past its dispatch, while a test holds it.
///
/// The pause sits past the terminal's first poll, so the statement was dispatched when the caller is
/// cancelled: that is the window the regressions drive. A terminal that takes no SQLite lock — a
/// rollback — can be answered inside that poll, and the hold then withholds an answer the worker
/// already sent instead of one still owed; the recorded first suspension tells the two apart, so a
/// test that must cancel an owed answer polls without an arm. Without an arm it only records the
/// first suspension, exactly as [`observe_first_suspension`] does.
#[cfg(any(test, feature = "test-gates"))]
async fn gated_terminal<F: Future>(terminal: F, inner: &Arc<ConnectionInner>) -> F::Output {
    let mut terminal = std::pin::pin!(terminal);
    let first = first_suspended_poll(terminal.as_mut(), &inner.terminal_suspensions).await;
    if let Some(hold) = inner.armed_finish_hold() {
        hold.reach();
        hold.held().await;
    }
    match first {
        Some(answer) => answer,
        None => terminal.await,
    }
}

/// The armed hold and the handle it belongs to, read before a statement borrows the connection.
#[cfg(any(test, feature = "test-gates"))]
struct BeginGate {
    hold: Option<BeginHold>,
    inner: Arc<ConnectionInner>,
}

/// One held `BEGIN`, armed by [`ConnectionHandle::hold_next_begin`] and read under the state lock.
#[cfg(any(test, feature = "test-gates"))]
#[derive(Debug, Default)]
struct HeldBegin {
    /// The begin future was polled; its answer is now withheld.
    reached: bool,
    /// The test released the hold.
    released: bool,
}

/// Test seam: the handle's next `BEGIN`, paused after its first poll until released.
///
/// A regression that proves cancelling a caller mid-`BEGIN` quarantines the connection needs a
/// pause it controls, not a timer it races; only a test build can arm this. The gate lives past the
/// statement's first poll and before its answer, so a cancelled caller leaves the lease's begin
/// unproven exactly as a real deadline would.
#[cfg(any(test, feature = "test-gates"))]
#[doc(hidden)]
pub struct BeginHold {
    inner: Arc<ConnectionInner>,
}

#[cfg(any(test, feature = "test-gates"))]
impl BeginHold {
    /// Waits until the held `BEGIN` was polled; its answer is withheld until [`Self::release`].
    #[doc(hidden)]
    pub async fn entered(&self) {
        let mut registration = Registration {
            inner: Arc::clone(&self.inner),
            id: None,
        };
        std::future::poll_fn(|context: &mut Context<'_>| {
            let mut state = registration.inner.lock();
            let waiting = state.begin_hold.as_ref().is_some_and(|hold| !hold.reached);
            if !waiting {
                return Poll::Ready(());
            }
            ConnectionInner::register(&mut state, &mut registration.id, context.waker());
            Poll::Pending
        })
        .await;
    }

    /// Releases the held `BEGIN`, so it can answer, and clears the arm so no later begin is held.
    #[doc(hidden)]
    pub fn release(&self) {
        let wakers = {
            let mut state = self.inner.lock();
            state.begin_hold = None;
            state.take_wakers()
        };
        wake(wakers);
    }

    /// Records the begin's first poll and wakes [`Self::entered`].
    fn reach(&self) {
        let wakers = {
            let mut state = self.inner.lock();
            if let Some(hold) = state.begin_hold.as_mut() {
                hold.reached = true;
            }
            state.take_wakers()
        };
        wake(wakers);
    }

    /// Waits for [`Self::release`], then clears the arm so no later begin is held.
    async fn held(&self) {
        let mut registration = Registration {
            inner: Arc::clone(&self.inner),
            id: None,
        };
        std::future::poll_fn(|context: &mut Context<'_>| {
            let mut state = registration.inner.lock();
            let released = state.begin_hold.as_ref().is_none_or(|hold| hold.released);
            if !released {
                ConnectionInner::register(&mut state, &mut registration.id, context.waker());
                return Poll::Pending;
            }
            Poll::Ready(())
        })
        .await;
    }
}

/// The armed terminal hold, read where `finish` would dispatch the terminal.
#[cfg(any(test, feature = "test-gates"))]
struct FinishGate {
    inner: Arc<ConnectionInner>,
}

#[cfg(any(test, feature = "test-gates"))]
impl FinishGate {
    /// Signals the pause, called once the real terminal was polled: the statement is dispatched.
    fn reach(&self) {
        let entered = self
            .inner
            .lock()
            .finish_hold
            .as_ref()
            .map(|arm| arm.entered.clone());
        if let Some(entered) = entered {
            let _ = entered.send(());
        }
    }

    /// Waits for the test's release, so the paused terminal keeps its answer withheld.
    ///
    /// The wait polls the arm's release channel: the test's release completes it, and so does a
    /// dropped hold, so a test that goes away never strands `finish` on its terminal.
    async fn held(&self) {
        let mut registration = Registration {
            inner: Arc::clone(&self.inner),
            id: None,
        };
        std::future::poll_fn(|context: &mut Context<'_>| {
            let mut state = registration.inner.lock();
            let released = match state.finish_hold.as_ref() {
                None => true,
                Some(arm) => match arm.release.try_recv() {
                    Ok(()) | Err(mpsc::TryRecvError::Disconnected) => true,
                    Err(mpsc::TryRecvError::Empty) => false,
                },
            };
            if released {
                state.finish_hold = None;
                return Poll::Ready(());
            }
            ConnectionInner::register(&mut state, &mut registration.id, context.waker());
            Poll::Pending
        })
        .await;
    }
}

/// One armed terminal hold: the test's entry signal and the release it drives.
#[cfg(any(test, feature = "test-gates"))]
struct HeldFinish {
    /// Signals the test that the real terminal was dispatched, so its answer is withheld.
    entered: mpsc::Sender<()>,
    /// The test's release; its sender dropping also lets the terminal run.
    release: mpsc::Receiver<()>,
}

/// Test seam: the handle's next terminal, paused after it was dispatched.
///
/// A regression that proves cancelling a caller *after* `finish` began quarantines the connection
/// needs a pause it controls: the hold sits past the guard's quarantine decision and past the real
/// terminal's first poll, so a cancelled caller abandons a statement SQLx already sent. Only a test
/// build can arm it.
#[cfg(any(test, feature = "test-gates"))]
#[doc(hidden)]
pub struct FinishHold {
    inner: Arc<ConnectionInner>,
    entered: mpsc::Receiver<()>,
    release: mpsc::Sender<()>,
}

#[cfg(any(test, feature = "test-gates"))]
impl FinishHold {
    /// Whether the held terminal reached its pause.
    #[doc(hidden)]
    pub fn entered(&self) -> bool {
        self.entered.try_recv().is_ok()
    }

    /// Lets the held terminal run, and clears the arm so no later terminal is held.
    #[doc(hidden)]
    pub fn release(&self) {
        let _ = self.release.send(());
        let wakers = {
            let mut state = self.inner.lock();
            state.finish_hold = None;
            state.take_wakers()
        };
        wake(wakers);
    }
}

/// Whether a `BEGIN` statement requests a write lock up front (`IMMEDIATE` or `EXCLUSIVE`).
fn is_write_begin(mode: &str) -> bool {
    let trimmed = mode.trim().trim_end_matches(';').trim_end();
    let mut parts = trimmed.split_ascii_whitespace();
    let Some(first) = parts.next() else {
        return false;
    };
    if !first.eq_ignore_ascii_case("BEGIN") {
        return false;
    }
    let Some(second) = parts.next() else {
        return false;
    };
    if !second.eq_ignore_ascii_case("IMMEDIATE") && !second.eq_ignore_ascii_case("EXCLUSIVE") {
        return false;
    }
    match parts.next() {
        None => true,
        Some(third) => {
            (third.eq_ignore_ascii_case("TRANSACTION") || third.eq_ignore_ascii_case("WORK"))
                && parts.next().is_none()
        }
    }
}

/// The typed answer for a `BEGIN` the database never opened.
///
/// SQLite reports the writer contention its busy handler gave up on as `SQLITE_BUSY` (5) or
/// `SQLITE_LOCKED` (6). That is the fence's deadline talking, so the caller can answer contention
/// instead of a storage failure.
fn fence_refusal(error: sqlx::Error) -> StoreError {
    match &error {
        sqlx::Error::Database(database)
            if matches!(database.code().as_deref(), Some("5" | "6")) =>
        {
            StoreError::FenceTimeout
        }
        _ => StoreError::Sqlx(error),
    }
}

/// Holds the lease's retirement flag for the whole fence: it retires the lease when a panic
/// interrupts `BEGIN` (the transaction state was never established), and it is the only handle on
/// the flag while the transaction borrows the connection.
struct BeginProbe<'a> {
    retired: &'a mut bool,
    proven: bool,
}

impl BeginProbe<'_> {
    /// Closes the connection instead of reusing a state the database did not prove.
    fn quarantine(&mut self) {
        *self.retired = true;
    }
}

impl Drop for BeginProbe<'_> {
    fn drop(&mut self) {
        if !self.proven {
            *self.retired = true;
        }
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
        let Some(mut connection) = self.connection.take() else {
            return;
        };
        // A retired, unproven, or already-closing connection is closed on the worker, never served
        // again: nothing it could still owe is worth a statement on this thread, because closing
        // decides both the transaction and the policy. A worker still running a late `BEGIN` needs
        // no answer from here either — it rolls that transaction back as it closes.
        let closing = self.inner.lock().closed;
        if closing || self.terminal.retired || std::mem::take(&mut self.terminal.begin_unproven) {
            self.terminal.quarantine_owed_transaction();
        } else {
            // A transaction its caller opened and never ended is this function's: an early refusal,
            // a failed statement or a cancelled future leaves it owed, and only a driven rollback
            // makes the connection provable again. When even that does not answer, the handle
            // closes. The transaction holds the write lock, so this rollback waits for no writer.
            if self.terminal.transaction_owed {
                self.terminal.transaction_owed = false;
                if LocalExecutor::run(sqlx::query("ROLLBACK").execute(&mut connection)).is_err() {
                    self.terminal.retired = true;
                }
            }
            // A fence the deadline stopped leaves the connection on the deadline's own policy: the
            // configured one goes back before it can be served again.
            if let Some(configured) = self.bounded_busy.take() {
                let refused = std::mem::take(&mut self.restore_failure);
                let restored: Result<(), ()> = if refused {
                    Err(())
                } else {
                    self.inner.policy_restores.fetch_add(1, Ordering::SeqCst);
                    LocalExecutor::run(
                        sqlx::query(sqlx::AssertSqlSafe(format!(
                            "PRAGMA busy_timeout = {configured}"
                        )))
                        .execute(&mut connection),
                    )
                    .map(|_| ())
                    .map_err(|_| ())
                };
                if restored.is_err() {
                    // The connection's own policy is not provable either: it must not be served
                    // again.
                    self.terminal.retired = true;
                }
            }
        }
        let (notify_teardown, wakers) = {
            let mut state = self.inner.lock();
            // A retired connection is never served again: the handle closes instead of parking a
            // connection whose transaction state the database did not prove.
            if self.terminal.retired {
                state.closed = true;
            }
            state.parked = Some(connection);
            state.lease_out = false;
            // A close whose future was cancelled still ends the worker once this lease returns.
            let disconnected = ConnectionInner::request_close(&mut state);
            (state.closed || disconnected, state.take_wakers())
        };
        if notify_teardown {
            self.inner.teardown_cv.notify_all();
        }
        wake(wakers);
    }
}

impl ConnectionHandle {
    /// Five-second handle-acquisition deadline, matching SQLite's busy timeout.
    pub const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

    fn inner(&self) -> &Arc<ConnectionInner> {
        &self.handle.inner
    }

    /// Takes the connection under the handle's current deadline.
    pub async fn acquire(&self) -> Result<ConnectionLease, StoreError> {
        self.acquire_with_timeout(self.acquire_timeout()).await
    }

    /// Takes the connection under `timeout` for this call only.
    ///
    /// The returned future never parks the polling thread: while another lease holds the
    /// connection it stays `Pending` and is woken when that lease returns, so a single-threaded
    /// executor keeps the holder progressing. A zero deadline is invalid; the handle's own
    /// deadline is not changed.
    pub async fn acquire_with_timeout(
        &self,
        timeout: Duration,
    ) -> Result<ConnectionLease, StoreError> {
        if timeout.is_zero() {
            return Err(StoreError::InvalidAcquireTimeout);
        }
        Acquire {
            inner: Arc::clone(self.inner()),
            deadline: Instant::now() + timeout,
            ticket: None,
            registration: None,
        }
        .await
    }

    /// Changes the deadline later acquisitions start with; waiters keep the one they began with.
    pub fn set_acquire_timeout(&self, timeout: Duration) -> Result<(), StoreError> {
        let mut state = self.inner().lock();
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
        self.inner().lock().acquire_timeout
    }

    /// The effective access mode this handle currently serves under.
    pub fn access_mode(&self) -> AccessMode {
        self.inner().lock().access_mode
    }

    /// Returns [`StoreError::ReadOnly`] when this handle cannot perform SQLite writes
    /// ([`AccessMode::ReadOnly`]). Both [`AccessMode::ReadWrite`] and
    /// [`AccessMode::SharedSqlite`] are permitted.
    pub fn ensure_sqlite_writable(&self) -> Result<(), StoreError> {
        if self.access_mode() == AccessMode::ReadOnly {
            return Err(StoreError::ReadOnly);
        }
        Ok(())
    }

    /// Returns [`StoreError::ReadOnly`] unless this handle holds exclusive write ownership
    /// ([`AccessMode::ReadWrite`]).
    pub fn ensure_exclusive_writer(&self) -> Result<(), StoreError> {
        if self.access_mode() != AccessMode::ReadWrite {
            return Err(StoreError::ReadOnly);
        }
        Ok(())
    }

    /// Returns [`StoreError::ReadOnly`] unless this handle holds exclusive write ownership
    /// ([`AccessMode::ReadWrite`]).
    pub fn ensure_writable(&self) -> Result<(), StoreError> {
        self.ensure_exclusive_writer()
    }

    /// Whether close was requested on this handle or any of its clones.
    pub fn is_closed(&self) -> bool {
        self.inner().lock().closed
    }

    /// Closes the connection and resolves after the worker acknowledged the exit.
    ///
    /// Idempotent and clone-safe: the first caller marks the handle closed, waits for every
    /// outstanding lease to return and has the worker close the connection; later callers wait for
    /// that same acknowledgement. A waiter woken by the close answers
    /// [`StoreError::ConnectionClosed`].
    pub async fn close(&self) -> Result<(), StoreError> {
        self.inner().close().await
    }

    /// Runs one synchronous job on this handle's only connection.
    ///
    /// The deadline-bound lease is taken inside the job, so a job that was never accepted owns no
    /// connection, and a failed acquisition is reported instead of the job running on a second
    /// connection. The job runs on this thread; the lease returns only after it returns or
    /// unwinds, so `close` waits for the whole job and a caller drop can only raise the mark.
    ///
    /// `cancelled` is the enclosing submission's mark: this seam is synchronous, so nothing here
    /// raises it. Must not run on a thread already inside [`LocalExecutor::run`], nor from a job
    /// that already holds this handle's lease.
    #[doc(hidden)]
    pub fn run_blocking<R: Send + 'static>(
        &self,
        cancelled: Cancelled,
        job: impl FnOnce(Cancelled) -> R + Send + 'static,
    ) -> Result<R, StoreError> {
        let lease = LocalExecutor::run(self.acquire())?;
        let value = job(cancelled);
        drop(lease);
        Ok(value)
    }

    /// Adopts an already initialized connection onto a worker of its own.
    ///
    /// An unregistered adoption: the connection carries no process ownership claim, so this is the
    /// seam for test and in-memory handles.
    #[cfg(test)]
    pub(crate) fn adopt(
        connection: SqliteConnection,
        acquire_timeout: Duration,
    ) -> Result<Self, StoreError> {
        Self::adopt_mode(connection, acquire_timeout, AccessMode::ReadWrite, None)
    }

    /// [`Self::adopt`] carrying a claim the worker releases only when it exits.
    #[cfg(test)]
    pub(crate) fn adopt_owned(
        connection: SqliteConnection,
        acquire_timeout: Duration,
        owner: OwnerToken,
    ) -> Result<Self, StoreError> {
        Self::adopt_mode(
            connection,
            acquire_timeout,
            AccessMode::ReadWrite,
            Some(OwnerGuard::new(owner, None)),
        )
    }

    /// Adopts a connection with an explicit [`AccessMode`] and optional [`OwnerGuard`].
    pub(crate) fn adopt_mode(
        connection: SqliteConnection,
        acquire_timeout: Duration,
        access_mode: AccessMode,
        owner_guard: Option<OwnerGuard>,
    ) -> Result<Self, StoreError> {
        if acquire_timeout.is_zero() {
            // Nothing will serve this connection: close it on this thread, never in a destructor.
            let _ = futures_executor::block_on(connection.close());
            return Err(StoreError::InvalidAcquireTimeout);
        }
        let (commands, receiver) = mpsc::channel();
        let inner = Arc::new(ConnectionInner {
            teardown_cv: Condvar::new(),
            begin_suspensions: AtomicUsize::new(0),
            policy_restores: AtomicUsize::new(0),
            terminal_suspensions: AtomicUsize::new(0),
            transactions: AtomicUsize::new(0),
            state: Mutex::new(State {
                commands: Some(commands),
                acquire_timeout,
                access_mode,
                next_ticket: 0,
                queue: VecDeque::new(),
                parked: Some(connection),
                lease_out: false,
                owner_guard,
                registrations: HashMap::new(),
                next_registration: 0,
                #[cfg(any(test, feature = "test-gates"))]
                begin_hold: None,
                #[cfg(any(test, feature = "test-gates"))]
                finish_hold: None,
                #[cfg(test)]
                teardown_probe: None,
                #[cfg(test)]
                fail_next_wake_send: false,
                #[cfg(test)]
                fail_next_close_send: false,
                #[cfg(test)]
                panic_in_close: false,
                handles_alive: true,
                closed: false,
                close_sent: false,
                exited: false,
            }),
        });
        // The caller holds its own reference, so a worker that never starts cannot leave the
        // connection open or the claim taken.
        #[cfg(test)]
        if REFUSE_WORKER_START.with(|flag| flag.replace(false)) {
            let refused = StoreError::Sqlx(sqlx::Error::Configuration(
                "the store connection worker could not be started".into(),
            ));
            return Err(close_unserved(&inner, refused));
        }
        let unwind = next_unwind();
        let worker_inner = Arc::clone(&inner);
        std::thread::Builder::new()
            .name("mindcore-sqlite-connection".to_string())
            .spawn(move || run_worker(receiver, worker_inner, unwind))
            .map_err(|error| {
                // The connection was never served: it closes on this thread, and only then is the
                // claim released.
                let refused = StoreError::Sqlx(sqlx::Error::Configuration(
                    format!("the store connection worker could not be started: {error}").into(),
                ));
                close_unserved(&inner, refused)
            })?;
        Ok(Self {
            handle: Arc::new(HandleToken { inner }),
        })
    }

    /// The number of waiters queued for the connection, for the deterministic in-crate tests.
    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.inner().lock().queue.len()
    }

    /// How many `BEGIN` statement futures on this handle reached their first suspension.
    ///
    /// Test seam. It counts a suspension, not a delivery: SQLx's bounded command channel can make
    /// the send itself pending, so the worker may not hold the statement yet. A regression whose
    /// earlier statements drained that channel sees its first suspension as the handoff.
    #[doc(hidden)]
    pub fn begin_suspensions(&self) -> usize {
        self.inner().begin_suspensions.load(Ordering::SeqCst)
    }

    /// Test seam: pauses this handle's next `BEGIN` after its first poll until the returned hold
    /// is released. Only [`TransactionGuard::begin`] reads it; every other begin entry is untouched.
    #[cfg(any(test, feature = "test-gates"))]
    #[doc(hidden)]
    pub fn hold_next_begin(&self) -> BeginHold {
        self.inner().lock().begin_hold = Some(HeldBegin::default());
        BeginHold {
            inner: Arc::clone(self.inner()),
        }
    }

    /// Test seam: pauses this handle's next terminal after it was dispatched, past the quarantine
    /// decision. Only a test build can arm it.
    #[cfg(any(test, feature = "test-gates"))]
    #[doc(hidden)]
    pub fn hold_next_finish(&self) -> FinishHold {
        let (entered, entered_events) = mpsc::channel();
        let (release, released) = mpsc::channel();
        self.inner().lock().finish_hold = Some(HeldFinish {
            entered,
            release: released,
        });
        FinishHold {
            inner: Arc::clone(self.inner()),
            entered: entered_events,
            release,
        }
    }

    /// How many transactions this handle's leases opened.
    ///
    /// Test seam: one read that resolves a whole citation set opens one, whatever the item count,
    /// so a regression can tell a batched read from one round trip per item.
    #[doc(hidden)]
    pub fn transactions(&self) -> usize {
        self.inner().transactions.load(Ordering::SeqCst)
    }

    /// How many drop-time busy-policy restores this handle's leases drove.
    ///
    /// Test seam. A lease that returns retired, or with an unproven `BEGIN`, closes without running
    /// any statement, so this stays at zero for that path.
    #[doc(hidden)]
    pub fn policy_restores(&self) -> usize {
        self.inner().policy_restores.load(Ordering::SeqCst)
    }

    /// How many terminal statement futures on this handle reached their first suspension.
    ///
    /// Test seam. A terminal that has suspended is in flight: its command was sent and its answer
    /// is still owed, which is the cancellation window the regressions drive.
    #[doc(hidden)]
    pub fn terminal_suspensions(&self) -> usize {
        self.inner().terminal_suspensions.load(Ordering::SeqCst)
    }

    /// Test-only: attaches an instance-scoped teardown observer invoked outside the state mutex.
    #[cfg(test)]
    pub(crate) fn set_teardown_probe(&self, probe: Arc<dyn Fn(&'static str) + Send + Sync>) {
        self.inner().lock().teardown_probe = Some(probe);
    }

    /// Test-only: forces the next `Command::Wake` send on this instance to fail.
    #[cfg(test)]
    pub(crate) fn fail_next_wake_send(&self) {
        self.inner().lock().fail_next_wake_send = true;
    }

    /// Test-only: forces the next `Command::Close` send on this instance to fail.
    #[cfg(test)]
    pub(crate) fn fail_next_close_send(&self) {
        self.inner().lock().fail_next_close_send = true;
    }

    /// Test-only: forces the next `ExitGuard::drop` connection close to panic inside Phase 3.
    #[cfg(test)]
    pub(crate) fn panic_in_close(&self) {
        self.inner().lock().panic_in_close = true;
    }

    /// Test-only: sends a panic trigger directly to this instance's worker thread.
    #[cfg(test)]
    pub(crate) fn trigger_worker_panic(&self) {
        let mut state = self.inner().lock();
        let _ = ConnectionInner::send_command(&mut state, Command::PanicForTest);
    }

    /// Test-only: returns whether this instance's worker has acknowledged exit.
    #[cfg(test)]
    pub(crate) fn is_exited(&self) -> bool {
        self.inner().lock().exited
    }
}

/// The shared control block: one connection, one queue, one worker.
struct ConnectionInner {
    state: Mutex<State>,
    /// Notified when an outstanding lease returns or teardown starts while a worker waits in
    /// [`ExitGuard::drop`].
    teardown_cv: Condvar,
    /// How many `BEGIN` statement futures on this handle reached their first suspension. A
    /// suspension is not by itself a handoff: a send on SQLx's bounded command channel can be
    /// pending too, so this counts the stage the lease reached, never a delivery the worker
    /// acknowledged. Read by the regressions through [`ConnectionHandle::begin_suspensions`].
    begin_suspensions: AtomicUsize,
    /// How many drop-time busy-policy restores were driven. Test seam: a lease that returns retired
    /// runs no statement before closing, so such a restore would show up here.
    policy_restores: AtomicUsize,
    /// How many terminal statement futures reached their first suspension. Test seam, so a
    /// cancellation case can prove it cancelled the terminal while it was in flight.
    terminal_suspensions: AtomicUsize,
    /// How many transactions this handle's leases opened. Test seam: one read that resolves a
    /// whole citation set opens one, whatever the item count, so a regression can tell a batched
    /// read from one round trip per item.
    transactions: AtomicUsize,
}

/// What one worker command asks for.
enum Command {
    /// Wake the queued waiters so an elapsed deadline is observed without a lease return.
    Wake,
    /// Close the connection and end the worker.
    Close,
    /// Test-only: panics on this worker instance to exercise `ExitGuard` unwind teardown.
    #[cfg(test)]
    PanicForTest,
}

/// One queued acquisition, in arrival order.
struct Queued {
    ticket: u64,
    deadline: Instant,
}

struct State {
    commands: Option<mpsc::Sender<Command>>,
    acquire_timeout: Duration,
    access_mode: AccessMode,
    next_ticket: u64,
    /// Waiters in arrival order; only the front one may take the connection.
    queue: VecDeque<Queued>,
    /// The connection is free and parked here; taken while a lease holds it or the close ends.
    /// Declared before `owner_guard` so SQLite closes before the owner claim and writer lock drop.
    parked: Option<SqliteConnection>,
    /// True while a [`ConnectionLease`] currently owns the connection.
    lease_out: bool,
    /// Process owner claim and, for `ReadWrite` handles, companion writer lock.
    owner_guard: Option<OwnerGuard>,
    /// Wakers of the futures pending on this state, one per future, drained when it changes.
    registrations: HashMap<u64, Waker>,
    /// The next key handed to a pending future, so its re-polls replace one registration.
    next_registration: u64,
    /// Test seam: the next `BEGIN` this handle was asked to hold after its first poll.
    #[cfg(any(test, feature = "test-gates"))]
    begin_hold: Option<HeldBegin>,
    /// Test seam: the arm that pauses the next terminal once it first suspends.
    #[cfg(any(test, feature = "test-gates"))]
    finish_hold: Option<HeldFinish>,
    /// Test-only per-instance teardown observer.
    #[cfg(test)]
    teardown_probe: Option<Arc<dyn Fn(&'static str) + Send + Sync>>,
    /// Test-only per-instance fault injection for `Command::Wake` send failure.
    #[cfg(test)]
    fail_next_wake_send: bool,
    /// Test-only per-instance fault injection for `Command::Close` send failure.
    #[cfg(test)]
    fail_next_close_send: bool,
    /// Test-only per-instance fault injection for a panic during `ExitGuard::drop` Phase 3.
    #[cfg(test)]
    panic_in_close: bool,
    /// False once the last external [`ConnectionHandle`] clone has dropped.
    handles_alive: bool,
    closed: bool,
    close_sent: bool,
    exited: bool,
}

impl State {
    /// Takes the pending futures' wakers, so they are woken outside the lock.
    fn take_wakers(&mut self) -> impl Iterator<Item = Waker> {
        std::mem::take(&mut self.registrations).into_values()
    }
}

impl ConnectionInner {
    /// Test seam: the hold armed for this handle's next `BEGIN`, if any.
    #[cfg(any(test, feature = "test-gates"))]
    fn armed_begin_hold(self: &Arc<Self>) -> Option<BeginHold> {
        self.lock().begin_hold.as_ref()?;
        Some(BeginHold {
            inner: Arc::clone(self),
        })
    }

    /// Test seam: the hold armed for this handle's next terminal, if any. Read after that
    /// terminal's first poll, so the pause withholds its answer rather than its dispatch.
    #[cfg(any(test, feature = "test-gates"))]
    fn armed_finish_hold(self: &Arc<Self>) -> Option<FinishGate> {
        self.lock().finish_hold.as_ref()?;
        Some(FinishGate {
            inner: Arc::clone(self),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The mutex protects queue state only, never SQLite data: a panic elsewhere must not
        // strand the connection, so a poisoned lock is recovered instead of propagated.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Marks the handle closed and waits, without parking the polling thread, for the worker's
    /// exit acknowledgement.
    ///
    /// The request is recorded in the state before the first `Pending`, so it outlives this
    /// future: the worker awaits any outstanding lease, closes the connection, releases the owner
    /// claim and writer lock, and only then marks exited. Any close caller may trigger it, and
    /// later callers wait for that same acknowledgement.
    async fn close(self: &Arc<Self>) -> Result<(), StoreError> {
        let disconnected = {
            let mut state = self.lock();
            state.closed = true;
            Self::request_close(&mut state)
        };
        if disconnected {
            self.teardown_cv.notify_all();
        }
        self.wake_all();
        let mut registration = Registration {
            inner: Arc::clone(self),
            id: None,
        };
        std::future::poll_fn(move |context: &mut Context<'_>| {
            let mut state = registration.inner.lock();
            if state.exited {
                return Poll::Ready(Ok(()));
            }
            let disconnected = Self::request_close(&mut state);
            if disconnected {
                drop(state);
                registration.inner.teardown_cv.notify_all();
                let mut state = registration.inner.lock();
                if state.exited {
                    return Poll::Ready(Ok(()));
                }
                Self::register(&mut state, &mut registration.id, context.waker());
                return Poll::Pending;
            }
            Self::register(&mut state, &mut registration.id, context.waker());
            Poll::Pending
        })
        .await
    }

    /// Sends a command to the worker, honoring per-instance test fault injection.
    fn send_command(state: &mut State, command: Command) -> bool {
        #[cfg(test)]
        match command {
            Command::Wake if state.fail_next_wake_send => {
                state.fail_next_wake_send = false;
                return false;
            }
            Command::Close if state.fail_next_close_send => {
                state.fail_next_close_send = false;
                return false;
            }
            _ => {}
        }
        match state.commands.as_ref() {
            Some(sender) => sender.send(command).is_ok(),
            None => false,
        }
    }

    /// Sends the one close command once close was requested.
    ///
    /// Returns `true` when sending failed and the channel sender was dropped to disconnect the
    /// worker so it wakes and performs worker-owned teardown. Never marks `exited = true` on the
    /// caller thread: only the worker marks exit after closing SQLite and releasing ownership.
    fn request_close(state: &mut State) -> bool {
        if !state.closed || state.close_sent {
            return false;
        }
        state.close_sent = true;
        if !Self::send_command(state, Command::Close) {
            state.commands.take();
            return true;
        }
        false
    }

    /// Records a teardown milestone on the per-instance observer (invoked outside the lock).
    #[cfg(test)]
    fn record_teardown_event(&self, event: &'static str) {
        let probe = self.lock().teardown_probe.clone();
        if let Some(probe) = probe {
            probe(event);
        }
    }

    /// Keeps at most one waker per pending future: a re-poll replaces the one that future
    /// registered before, so an executor that re-polls an idle future never grows this list.
    fn register(state: &mut State, registration: &mut Option<u64>, waker: &Waker) {
        let id = match *registration {
            Some(id) => id,
            None => {
                let id = state.next_registration;
                state.next_registration += 1;
                *registration = Some(id);
                id
            }
        };
        state.registrations.insert(id, waker.clone());
    }

    /// Removes the future's registration, so a completed or cancelled waiter is never woken.
    fn deregister(state: &mut State, registration: &mut Option<u64>) {
        if let Some(id) = registration.take() {
            state.registrations.remove(&id);
        }
    }

    fn wake_all(&self) {
        let wakers = {
            let mut state = self.lock();
            state.take_wakers()
        };
        wake(wakers);
    }

    fn mark_exited(&self) {
        let wakers = {
            let mut state = self.lock();
            state.exited = true;
            state.take_wakers()
        };
        wake(wakers);
    }

    /// Drops the waiters whose deadline elapsed and wakes the rest, so an acquisition parked on
    /// an executor that only re-polls on a wake still answers `AcquireTimeout`.
    fn expire_waiters(&self) {
        let now = Instant::now();
        let wakers = {
            let mut state = self.lock();
            state.queue.retain(|queued| queued.deadline > now);
            state.take_wakers()
        };
        wake(wakers);
    }

    /// Removes one waiter that gave up, so the queue never stalls behind it.
    fn leave(state: &mut State, ticket: u64) {
        if let Some(position) = state
            .queue
            .iter()
            .position(|queued| queued.ticket == ticket)
        {
            state.queue.remove(position);
        }
    }
}

/// One queued acquisition: it enqueues on the first poll and re-checks the state on every wake.
struct Acquire {
    inner: Arc<ConnectionInner>,
    deadline: Instant,
    ticket: Option<u64>,
    registration: Option<u64>,
}

impl Future for Acquire {
    type Output = Result<ConnectionLease, StoreError>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut state = this.inner.lock();
        if this.ticket.is_none() {
            if state.closed {
                return Poll::Ready(Err(StoreError::ConnectionClosed));
            }
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.queue.push_back(Queued {
                ticket,
                deadline: this.deadline,
            });
            this.ticket = Some(ticket);
            // The worker sleeps until the earliest queued deadline; tell it the queue moved.
            // If sending Wake fails, disconnect the channel so the worker runs full teardown
            // (await lease -> close -> release owner/lock -> ack exit) instead of stranding.
            if !ConnectionInner::send_command(&mut state, Command::Wake) {
                state.closed = true;
                state.commands.take();
                ConnectionInner::leave(&mut state, ticket);
                this.ticket = None;
                ConnectionInner::deregister(&mut state, &mut this.registration);
                let wakers = state.take_wakers();
                drop(state);
                this.inner.teardown_cv.notify_all();
                wake(wakers);
                return Poll::Ready(Err(StoreError::ConnectionClosed));
            }
        }
        let ticket = this.ticket.expect("a queued acquisition holds a ticket");
        let refusal = if state.closed {
            Some(StoreError::ConnectionClosed)
        } else if Instant::now() >= this.deadline {
            // The deadline is checked before granting: a lease checked in after the deadline
            // must not be handed to a waiter that had already given up.
            Some(StoreError::AcquireTimeout)
        } else if state
            .queue
            .front()
            .is_some_and(|queued| queued.ticket == ticket)
        {
            match state.parked.take() {
                Some(connection) => {
                    let access_mode = state.access_mode;
                    state.lease_out = true;
                    state.queue.pop_front();
                    this.ticket = None;
                    ConnectionInner::deregister(&mut state, &mut this.registration);
                    return Poll::Ready(Ok(ConnectionLease {
                        connection: Some(connection),
                        inner: Arc::clone(&this.inner),
                        access_mode,
                        terminal: LeaseTerminalState {
                            retired: false,
                            transaction_owed: false,
                            begin_unproven: false,
                        },
                        bounded_busy: None,
                        #[cfg(test)]
                        observed_terminals: AtomicUsize::new(0),
                        #[cfg(test)]
                        panic_after_begin: false,
                        restore_failure: false,
                    }));
                }
                None => None,
            }
        } else {
            None
        };
        if let Some(refusal) = refusal {
            ConnectionInner::leave(&mut state, ticket);
            this.ticket = None;
            ConnectionInner::deregister(&mut state, &mut this.registration);
            let wakers = state.take_wakers();
            drop(state);
            wake(wakers);
            return Poll::Ready(Err(refusal));
        }
        ConnectionInner::register(&mut state, &mut this.registration, context.waker());
        Poll::Pending
    }
}

impl Drop for Acquire {
    /// A dropped acquisition leaves the queue and its registration, so a cancelled caller neither
    /// stalls the next waiter nor leaves a waker behind.
    fn drop(&mut self) {
        let Some(ticket) = self.ticket.take() else {
            return;
        };
        let wakers = {
            let mut state = self.inner.lock();
            ConnectionInner::leave(&mut state, ticket);
            ConnectionInner::deregister(&mut state, &mut self.registration);
            state.take_wakers()
        };
        wake(wakers);
    }
}

/// One pending future's registration, removed when the future is dropped, so a cancelled waiter
/// leaves neither a stale waker nor an entry behind.
struct Registration {
    inner: Arc<ConnectionInner>,
    id: Option<u64>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        if self.id.is_none() {
            return;
        }
        let mut state = self.inner.lock();
        ConnectionInner::deregister(&mut state, &mut self.id);
    }
}

/// Wakes each future outside the state lock: a waker may run executor or harness code.
fn wake(wakers: impl IntoIterator<Item = Waker>) {
    for waker in wakers {
        waker.wake();
    }
}

/// A connection no worker was started for: close it on the calling thread, then release the claim.
fn close_unserved(inner: &Arc<ConnectionInner>, error: StoreError) -> StoreError {
    let parked = inner.lock().parked.take();
    if let Some(connection) = parked {
        let _ = futures_executor::block_on(connection.close());
    }
    let guard = inner.lock().owner_guard.take();
    drop(guard);
    inner.mark_exited();
    error
}

/// Runs the handle's worker: wakes deadline waiters and owns teardown on every exit path.
///
/// The worker holds a strong [`Arc<ConnectionInner>`] so last-handle drop never destroys the
/// control block or parked connection on the caller thread. On close, last-handle disconnect, wake
/// or send failure, or panic unwind, [`ExitGuard`] waits for any outstanding lease to return,
/// closes the SQLite connection, releases the owner claim and companion writer lock, and only then
/// marks the handle exited.
fn run_worker(
    commands: mpsc::Receiver<Command>,
    inner: Arc<ConnectionInner>,
    unwind: UnwindWorker,
) {
    let exit = ExitGuard {
        inner: Arc::clone(&inner),
    };
    #[cfg(test)]
    if unwind.0 {
        panic!("test: the connection worker unwinds");
    }
    #[cfg(not(test))]
    let _ = unwind;
    loop {
        let limit = {
            let state = inner.lock();
            if state.closed || !state.handles_alive {
                break;
            }
            state
                .queue
                .iter()
                .map(|queued| queued.deadline)
                .min()
                .map(|deadline| deadline.saturating_duration_since(Instant::now()))
        };
        let command = match limit {
            Some(limit) => match commands.recv_timeout(limit) {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => {
                    inner.expire_waiters();
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match commands.recv() {
                Ok(command) => command,
                Err(_) => break,
            },
        };
        match command {
            Command::Wake => {}
            Command::Close => break,
            #[cfg(test)]
            Command::PanicForTest => panic!("test: runtime worker panic"),
        }
    }
    drop(exit);
}

/// Settles the worker on every exit — close, last-handle drop, send/wake failure, or unwind:
/// 1. Marks closed, disconnects the command channel, and wakes queued waiters.
/// 2. Waits until any outstanding lease returns its connection.
/// 3. Explicitly closes the SQLite connection on the worker thread.
/// 4. Drops the owner guard (unlocking the OS companion writer lock before releasing the
///    in-process owner claim).
/// 5. Marks the handle exited and notifies all close waiters.
struct ExitGuard {
    inner: Arc<ConnectionInner>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let wakers = {
            let mut state = self.inner.lock();
            state.closed = true;
            state.commands.take();
            state.take_wakers()
        };
        wake(wakers);

        let connection = {
            let mut state = self.inner.lock();
            while state.lease_out {
                state = self
                    .inner
                    .teardown_cv
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            state.parked.take()
        };

        if let Some(connection) = connection {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                #[cfg(test)]
                let panic_in_close = self.inner.lock().panic_in_close;
                #[cfg(test)]
                if panic_in_close {
                    drop(connection);
                    panic!("test: injected panic during connection close");
                }
                let _ = futures_executor::block_on(connection.close());
            }));
            #[cfg(test)]
            self.inner.record_teardown_event("connection-closed");
        }

        let guard = {
            let mut state = self.inner.lock();
            state.owner_guard.take()
        };
        drop(guard);
        #[cfg(test)]
        self.inner.record_teardown_event("owner-released");

        #[cfg(test)]
        self.inner.record_teardown_event("exit-acked");
        self.inner.mark_exited();
    }
}

#[cfg(test)]
thread_local! {
    /// Test seam: the next adoption on this thread answers as a worker that could not start.
    static REFUSE_WORKER_START: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Test seam: the next worker started from this thread unwinds before serving.
    static PANIC_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What a worker is told about unwinding before it serves: a seam value, empty in production.
#[cfg(test)]
#[derive(Clone, Copy)]
struct UnwindWorker(bool);

/// What a worker is told about unwinding before it serves: a seam value, empty in production.
#[cfg(not(test))]
#[derive(Clone, Copy)]
struct UnwindWorker;

/// Takes this thread's unwind seam, so no other thread's adoption can consume it.
fn next_unwind() -> UnwindWorker {
    #[cfg(test)]
    {
        UnwindWorker(PANIC_WORKER.with(|flag| flag.replace(false)))
    }
    #[cfg(not(test))]
    {
        UnwindWorker
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_spi::{off_caller_owned, HostServices};
    use sqlx::sqlite::SqliteConnectOptions;
    use std::future::Future;
    use std::sync::mpsc::channel;

    /// A handle over a private in-memory database, with no store around it.
    fn bare_handle(acquire_timeout: Duration) -> ConnectionHandle {
        bare_handle_with_mode(acquire_timeout, AccessMode::ReadWrite)
    }

    /// A handle over a private in-memory database, serving under `mode`.
    fn bare_handle_with_mode(acquire_timeout: Duration, mode: AccessMode) -> ConnectionHandle {
        let options = SqliteConnectOptions::new().in_memory(true);
        let connection = futures_executor::block_on(SqliteConnection::connect_with(&options))
            .expect("open an in-memory connection");
        ConnectionHandle::adopt_mode(connection, acquire_timeout, mode, None)
            .expect("adopt the connection")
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

    /// Cancelling the only pending close must not strand the worker or the connection: the lease
    /// return alone sends the close command, and the worker releases the connection.
    #[test]
    fn a_cancelled_close_ends_the_worker_when_the_lease_returns() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        let held = futures_executor::block_on(handle.acquire()).expect("the outstanding lease");

        let mut close = Box::pin(handle.close());
        assert!(
            close
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending(),
            "close waits for the lease"
        );
        // Cancelled like an outer deadline would: no future is left to poll it again.
        drop(close);
        assert!(
            !handle.inner().lock().exited,
            "the worker is still waiting for the lease"
        );

        drop(held);
        wait_until(|| {
            let state = handle.inner().lock();
            state.exited && state.parked.is_none()
        });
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

        // A refused deadline leaves the handle open and serving.
        drop(
            futures_executor::block_on(handle.acquire()).expect("the handle still serves a lease"),
        );

        // The deadline the handle carries is the one a plain acquisition waits with.
        handle
            .set_acquire_timeout(Duration::from_millis(25))
            .expect("a nonzero deadline");
        let held = futures_executor::block_on(handle.acquire()).expect("the held lease");
        let started = Instant::now();
        assert!(matches!(
            futures_executor::block_on(handle.acquire()),
            Err(StoreError::AcquireTimeout)
        ));
        assert!(
            started.elapsed() >= Duration::from_millis(25),
            "the handle's own deadline bounds the wait"
        );
        drop(held);
        futures_executor::block_on(handle.close()).expect("close the handle");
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

    /// The panic path answers its rollback before the unwind resumes. A destructor that only
    /// queues the rollback leaves `observed_terminals` at zero, which this regression fails on.
    #[test]
    fn a_panicking_fenced_work_observes_its_rollback() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
        futures_executor::block_on(
            sqlx::query("CREATE TABLE work_probe (v INTEGER NOT NULL)").execute(&mut *lease),
        )
        .expect("create the table");

        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let _ = lease.fenced_until(
                Instant::now() + Duration::from_secs(5),
                |transaction| {
                    futures_executor::block_on(
                        sqlx::query("INSERT INTO work_probe (v) VALUES (7)")
                            .execute(&mut **transaction),
                    )
                    .expect("stage the row");
                    panic!("the work is refused");
                },
                |_| true,
            );
        }));
        assert!(outcome.is_err(), "the work panic resumes to the caller");
        assert_eq!(
            lease.observed_terminals.load(Ordering::SeqCst),
            1,
            "the rollback future answered before the unwind resumed"
        );
        assert!(!lease.is_retired(), "an observed rollback does not retire");
        let count: i64 = futures_executor::block_on(
            sqlx::query_scalar("SELECT COUNT(*) FROM work_probe").fetch_one(&mut *lease),
        )
        .expect("the same lease still answers");
        assert_eq!(count, 0, "the observed rollback discarded the staged row");
        drop(lease);
        assert!(
            !handle.is_closed(),
            "an observed rollback leaves the handle serving"
        );
    }

    /// A panic in the decision closure takes the same observed rollback before the unwind resumes.
    #[test]
    fn a_panicking_fenced_decision_observes_its_rollback() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
        futures_executor::block_on(
            sqlx::query("CREATE TABLE decision_probe (v INTEGER NOT NULL)").execute(&mut *lease),
        )
        .expect("create the table");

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
        assert_eq!(
            lease.observed_terminals.load(Ordering::SeqCst),
            1,
            "the rollback future answered before the unwind resumed"
        );
        assert!(!lease.is_retired(), "an observed rollback does not retire");
        let count: i64 = futures_executor::block_on(
            sqlx::query_scalar("SELECT COUNT(*) FROM decision_probe").fetch_one(&mut *lease),
        )
        .expect("the same lease still answers");
        assert_eq!(count, 0, "the observed rollback discarded the staged row");
        drop(lease);
        assert!(
            !handle.is_closed(),
            "an observed rollback leaves the handle serving"
        );
    }

    /// A panic while driving `BEGIN` leaves the transaction state unproven, so the lease is
    /// retired before the panic resumes; the owner can see the quarantine while still holding it.
    #[test]
    fn a_panicking_begin_retires_the_lease_before_the_unwind() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
        lease.inject_begin_panic();

        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let _ = lease.fenced_until(Instant::now() + Duration::from_secs(5), |_| (), |_| true);
        }));
        assert!(outcome.is_err(), "the begin panic resumes to the caller");
        assert!(
            lease.is_retired(),
            "an unproven BEGIN is quarantined before the unwind resumes"
        );
        drop(lease);
        assert!(handle.is_closed(), "the retired lease closes the handle");
        futures_executor::block_on(handle.close()).expect("close resolves after the retire");
    }

    /// An inline composition — a synchronous fence called from a future the driver is already
    /// polling — drives its own work itself instead of starting a second driver, and the fence
    /// still opens, works and commits.
    #[test]
    fn a_fenced_work_inside_the_driver_does_not_nest_the_driver() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        LocalExecutor::run(async {
            let mut lease = handle.acquire().await.expect("the lease");
            futures_executor::block_on(
                sqlx::query("CREATE TABLE nested_probe (v INTEGER NOT NULL)").execute(&mut *lease),
            )
            .expect("create the table");
            let outcome = lease.fenced_until(
                Instant::now() + Duration::from_secs(5),
                |transaction| {
                    futures_executor::block_on(
                        sqlx::query("INSERT INTO nested_probe (v) VALUES (7)")
                            .execute(&mut **transaction),
                    )
                    .expect("stage the row");
                },
                |_| true,
            );
            assert!(
                outcome.is_ok(),
                "the inline fence opens, works and commits: {outcome:?}"
            );
        });

        assert_eq!(
            crate::executor::max_driver_depth(),
            1,
            "the fence drove its own work under the one driver, never a second"
        );
        assert!(
            !handle.is_closed(),
            "the composed fence leaves the handle serving"
        );
        let count: i64 = futures_executor::block_on(async {
            let mut lease = handle.acquire().await.expect("the lease");
            sqlx::query_scalar("SELECT COUNT(*) FROM nested_probe")
                .fetch_one(&mut *lease)
                .await
                .expect("count the committed row")
        });
        assert_eq!(count, 1, "the inline fence committed its work");
        futures_executor::block_on(handle.close()).expect("close the handle");
    }

    /// The Q01 inline single-threaded host runs an accepted job on the calling thread inside the
    /// submission future; a synchronous fence in that job drives itself instead of a second driver,
    /// and its terminal still commits.
    #[test]
    fn an_inline_host_job_composes_a_fence_without_nesting_the_driver() {
        let handle = bare_handle(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT);
        {
            let mut lease = futures_executor::block_on(handle.acquire()).expect("the lease");
            futures_executor::block_on(
                sqlx::query("CREATE TABLE inline_probe (v INTEGER NOT NULL)").execute(&mut *lease),
            )
            .expect("create the table");
        }

        let probe = handle.clone();
        futures_executor::block_on(off_caller_owned(
            &HostServices::single_threaded(),
            move |cancelled| {
                assert!(
                    !cancelled.is_cancelled(),
                    "an accepted job starts uncancelled"
                );
                LocalExecutor::run(async {
                    let mut lease = probe.acquire().await.expect("the lease");
                    let outcome = lease.fenced_until(
                        Instant::now() + Duration::from_secs(5),
                        |transaction| {
                            // The inline host drives the job inside its own block_on, so the work
                            // uses this crate's driver (which nests in place) rather than a second
                            // futures executor entry, which refuses to nest.
                            LocalExecutor::run(
                                sqlx::query("INSERT INTO inline_probe (v) VALUES (7)")
                                    .execute(&mut **transaction),
                            )
                            .expect("stage the row");
                        },
                        |_| true,
                    );
                    assert!(
                        outcome.is_ok(),
                        "the inline fence opens, works and commits: {outcome:?}"
                    );
                });
            },
        ))
        .expect("the inline host finishes the job");

        assert_eq!(
            crate::executor::max_driver_depth(),
            1,
            "the inline composition drove its work under the one driver, never a second"
        );
        assert!(
            !handle.is_closed(),
            "the composed fence leaves the handle serving"
        );
        let count: i64 = futures_executor::block_on(async {
            let mut lease = handle.acquire().await.expect("the lease");
            sqlx::query_scalar("SELECT COUNT(*) FROM inline_probe")
                .fetch_one(&mut *lease)
                .await
                .expect("count the committed row")
        });
        assert_eq!(count, 1, "the inline job's fence committed its work");
        futures_executor::block_on(handle.close()).expect("close the handle");
    }

    /// A worker that never starts leaves neither a served connection nor a taken claim: the
    /// adoption closes the connection on this thread and only then releases the key.
    #[test]
    fn a_refused_worker_start_closes_the_connection_and_releases_the_claim() {
        let temp = tempfile::tempdir().expect("private temporary root");
        let path = temp.path().join("mindcore.db");
        let owner = OwnerToken::claim(&path).expect("claim the key");
        let connection = futures_executor::block_on(SqliteConnection::connect_with(
            &crate::store::base_options(&path),
        ))
        .expect("open a file connection");

        REFUSE_WORKER_START.with(|flag| flag.set(true));
        let refused = ConnectionHandle::adopt_owned(
            connection,
            ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
            owner,
        )
        .err()
        .expect("the refused start answers an error");
        assert!(
            matches!(refused, StoreError::Sqlx(sqlx::Error::Configuration(_))),
            "a start that never happened is a storage failure, got {refused:?}"
        );

        let reclaimed = OwnerToken::claim(&path).expect("the refused start released the key");
        assert!(
            matches!(OwnerToken::claim(&path), Err(StoreError::AlreadyOpen(_))),
            "the released key is exclusive again"
        );
        drop(reclaimed);
    }

    /// An unwinding worker settles its exit guard: the parked connection is closed, the claim is
    /// released, and only then is the handle marked exited.
    #[test]
    fn an_unwinding_worker_releases_the_claim_before_the_exit() {
        let temp = tempfile::tempdir().expect("private temporary root");
        let path = temp.path().join("mindcore.db");
        let owner = OwnerToken::claim(&path).expect("claim the key");
        let connection = futures_executor::block_on(SqliteConnection::connect_with(
            &crate::store::base_options(&path),
        ))
        .expect("open a file connection");

        PANIC_WORKER.with(|flag| flag.set(true));
        let handle = ConnectionHandle::adopt_owned(
            connection,
            ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
            owner,
        )
        .expect("the handle is created before the worker unwinds");

        let deadline = Instant::now() + Duration::from_secs(2);
        let reclaimed = loop {
            match OwnerToken::claim(&path) {
                Ok(reclaimed) => break reclaimed,
                Err(_) => {
                    assert!(
                        Instant::now() < deadline,
                        "the unwinding worker kept the claim"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        };
        drop(reclaimed);
        futures_executor::block_on(handle.close()).expect("the exited handle closes");
    }

    #[test]
    fn is_write_begin_normalizes_whitespace_case_semicolon_and_suffix() {
        for write_begin in [
            "BEGIN IMMEDIATE",
            "begin immediate",
            "  begin \t immediate  ; ",
            "BEGIN IMMEDIATE;",
            "BEGIN IMMEDIATE TRANSACTION",
            "BEGIN IMMEDIATE TRANSACTION;",
            "BEGIN IMMEDIATE WORK",
            "BEGIN EXCLUSIVE",
            "begin exclusive work ;",
            "BEGIN EXCLUSIVE TRANSACTION;",
        ] {
            assert!(
                is_write_begin(write_begin),
                "expected write begin: {write_begin:?}"
            );
        }
        for non_write in [
            "",
            "BEGIN",
            "BEGIN;",
            "BEGIN TRANSACTION",
            "BEGIN WORK",
            "BEGIN DEFERRED",
            "BEGIN DEFERRED TRANSACTION;",
            "BEGIN IMMEDIATE EXTRA",
            "SELECT 1",
        ] {
            assert!(
                !is_write_begin(non_write),
                "expected non-write begin: {non_write:?}"
            );
        }
    }

    /// `ensure_writable` matches `Mind::ensure_writable`: only exclusive `ReadWrite` passes,
    /// while pure-SQLite `ensure_sqlite_writable` also admits `SharedSqlite`.
    #[test]
    fn write_gates_follow_the_access_mode_matrix() {
        for (mode, require_exclusive, allow_sqlite) in [
            (AccessMode::ReadWrite, true, true),
            (AccessMode::SharedSqlite, false, true),
            (AccessMode::ReadOnly, false, false),
        ] {
            let handle = bare_handle_with_mode(ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT, mode);
            assert_eq!(handle.access_mode(), mode);
            assert_eq!(
                handle.ensure_exclusive_writer().is_ok(),
                require_exclusive,
                "{mode:?}"
            );
            assert_eq!(
                handle.ensure_writable().is_ok(),
                require_exclusive,
                "{mode:?}"
            );
            assert_eq!(
                handle.ensure_sqlite_writable().is_ok(),
                allow_sqlite,
                "{mode:?}"
            );
            if !require_exclusive {
                assert!(matches!(
                    handle.ensure_writable(),
                    Err(StoreError::ReadOnly)
                ));
            }
            if !allow_sqlite {
                assert!(matches!(
                    handle.ensure_sqlite_writable(),
                    Err(StoreError::ReadOnly)
                ));
            }

            let lease = futures_executor::block_on(handle.acquire()).expect("the lease");
            assert_eq!(lease.access_mode(), mode);
            assert_eq!(
                lease.ensure_exclusive_writer().is_ok(),
                require_exclusive,
                "{mode:?}"
            );
            assert_eq!(
                lease.ensure_writable().is_ok(),
                require_exclusive,
                "{mode:?}"
            );
            assert_eq!(
                lease.ensure_sqlite_writable().is_ok(),
                allow_sqlite,
                "{mode:?}"
            );
            if !require_exclusive {
                assert!(matches!(lease.ensure_writable(), Err(StoreError::ReadOnly)));
            }
            if !allow_sqlite {
                assert!(matches!(
                    lease.ensure_sqlite_writable(),
                    Err(StoreError::ReadOnly)
                ));
            }
            drop(lease);
            futures_executor::block_on(handle.close()).expect("close the handle");
        }
    }

    #[test]
    fn promote_in_place_refuses_a_closed_handle_and_keeps_access_mode_readonly() {
        let temp = tempfile::tempdir().expect("private temporary root");
        let ro_path = temp.path().join("ro.db");
        let rw_path = temp.path().join("rw.db");
        let ro_owner = OwnerToken::claim_canonical_with_mode(&ro_path, AccessMode::ReadOnly)
            .expect("claim read-only owner");
        let ro_conn = futures_executor::block_on(SqliteConnection::connect_with(
            &crate::store::base_options(&ro_path),
        ))
        .expect("open ro connection");
        let handle = ConnectionHandle::adopt_mode(
            ro_conn,
            ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
            AccessMode::ReadOnly,
            Some(OwnerGuard::new(ro_owner, None)),
        )
        .expect("adopt ro handle");

        let mut lease = futures_executor::block_on(handle.acquire()).expect("acquire lease");
        // Mark the handle closed while the lease is still held (simulating close racing promotion).
        let mut close_fut = Box::pin(handle.close());
        assert!(close_fut
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending());

        let rw_owner = OwnerToken::claim_canonical(&rw_path).expect("claim rw owner");
        let rw_conn = futures_executor::block_on(SqliteConnection::connect_with(
            &crate::store::base_options(&rw_path),
        ))
        .expect("open candidate rw connection");
        let err = lease
            .promote_in_place(rw_conn, OwnerGuard::new(rw_owner, None))
            .expect_err("promote_in_place must refuse closed handle");
        let (candidate, guard, store_err) = err;
        assert!(matches!(store_err, StoreError::ConnectionClosed));
        assert_eq!(lease.access_mode(), AccessMode::ReadOnly);
        assert_eq!(handle.access_mode(), AccessMode::ReadOnly);

        futures_executor::block_on(candidate.close()).expect("close candidate");
        drop(guard);
        drop(lease);
        futures_executor::block_on(close_fut).expect("close finishes");
    }
}
