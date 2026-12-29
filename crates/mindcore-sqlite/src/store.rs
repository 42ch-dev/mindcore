//! One local database file, one owned connection, one embedded migrator.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use mindcore_spi::HostServices;
use sqlx::migrate::{Migrate, MigrateError, Migrator};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};

use crate::connection::{AccessMode, ConnectionHandle, StoreError};
use crate::open_lock::{
    canonical_database_path, check_database_leaf, OpenLock, OwnerGuard, OwnerToken, WriterLock,
};
use crate::schema::{classify, SchemaRefusal, SchemaRefusalKind};
use crate::tenants::{TenantDb, AUTHORITY_DB};

pub(crate) static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// SQLx's migration table; preflight inspects it before the migrator does.
const MIGRATION_TABLE: &str = "_sqlx_migrations";

/// How a caller requests to open a [`MindStore`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenMode {
    /// Require exclusive write ownership via the companion writer lock.
    #[default]
    ReadWrite,
    /// Open strictly read-only (`PRAGMA query_only = ON`) without acquiring the writer lock or
    /// modifying disk state.
    ReadOnly,
    /// Acquire the writer lock if uncontended; otherwise fall back to
    /// [`AccessMode::SharedSqlite`] after a read-only schema preflight.
    Auto,
}

/// The connection settings every authority database opens with, apart from its journal mode.
///
/// One connection serializes that database's writes, which is the property the dual-store
/// boundary relies on to keep documents out of SQLite's single write connection. A tenant
/// authority (`crate::tenants`) and a single-file store therefore open with the same policy.
pub(crate) fn base_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5))
}

/// The connection settings for a read-only open: never creates files and enforces
/// `PRAGMA query_only = ON` so SQLite rejects any write while still cooperating with live WAL `-shm`.
///
/// Intentionally avoids `SQLITE_OPEN_READONLY` because macOS SQLite readers on a live WAL database
/// need write access to map/coordinate `-shm` without failing with `SQLITE_BUSY` or
/// `SQLITE_READONLY_DBMOVED`; `PRAGMA query_only = ON` is the authoritative write barrier here.
fn read_only_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5))
        .pragma("query_only", "ON")
}

pub struct MindStore {
    /// The one connection this store owns, handed to one lease at a time.
    connection: ConnectionHandle,
    /// The canonical database path, resolved once at open so promotion reuses the exact identity.
    path: PathBuf,
    /// The host's execution seams, inherited by every handle opened here.
    services: HostServices,
    /// The read-projection seam every port of this store shares.
    pub(crate) seam: Arc<SnapshotSeam>,
}

/// The seam a unit test uses to hold one snapshot read between its two statements and commit a
/// write in that window, mirroring the append that must not be paired with an older payload.
///
/// One seam belongs to one store and travels with its ports, so a hydration running on another
/// store in the same test binary can never consume it. Production builds carry the empty type:
/// nothing can be installed and `interleave` returns at once.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct SnapshotSeam {
    slot: std::sync::Mutex<
        Option<(
            tokio::sync::mpsc::UnboundedSender<&'static str>,
            tokio::sync::mpsc::UnboundedReceiver<&'static str>,
        )>,
    >,
}

#[cfg(test)]
impl SnapshotSeam {
    /// Install the test's channels: the next read on a port of this store suspends at the seam.
    pub(crate) fn install(
        &self,
        to_test: tokio::sync::mpsc::UnboundedSender<&'static str>,
        from_test: tokio::sync::mpsc::UnboundedReceiver<&'static str>,
    ) {
        *self.slot.lock().expect("snapshot seam lock") = Some((to_test, from_test));
    }

    pub(crate) async fn interleave(&self) {
        let installed = self.slot.lock().expect("snapshot seam lock").take();
        let (to_test, mut from_test) = match installed {
            Some(pair) => pair,
            None => return,
        };
        if to_test.send("at_records_seam").is_err() {
            return;
        }
        let _ = from_test.recv().await;
    }
}

#[cfg(not(test))]
#[derive(Default)]
pub(crate) struct SnapshotSeam {}

#[cfg(not(test))]
impl SnapshotSeam {
    pub(crate) async fn interleave(&self) {}
}

/// Every version the embedded set carries, ascending.
fn embedded_versions() -> Vec<i64> {
    MIGRATOR.iter().map(|migration| migration.version).collect()
}

/// Classifies the database on the connection the migrator will use, before anything is applied.
///
/// Both catalog facts come from one statement, so one snapshot answers whether the migration table
/// exists and whether user tables do: a fresh file another cooperating opener initialized between
/// two reads cannot be mistaken for a foreign one. A new or empty file gets its migration table
/// here and continues; a file that carries user tables but no migration table is a schema this
/// build did not write, so it is refused before SQLx would create the table over it. The same
/// refusal covers an existing table with no applied row beside user tables: an empty migration
/// table is not evidence of a new file, and `0001` would rerun over those tables.
pub(crate) async fn preflight(connection: &mut SqliteConnection) -> Result<(), StoreError> {
    let (has_migration_table, has_user_tables): (i64, i64) = sqlx::query_as(
        "SELECT \
             EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1), \
             EXISTS(SELECT 1 FROM sqlite_master \
                    WHERE type = 'table' AND substr(name, 1, 7) <> 'sqlite_' AND name <> ?1)",
    )
    .bind(MIGRATION_TABLE)
    .fetch_one(&mut *connection)
    .await?;

    if has_migration_table == 0 {
        if has_user_tables != 0 {
            return Err(SchemaRefusal {
                kind: SchemaRefusalKind::UnrecognizedSchema,
                applied: Vec::new(),
                embedded: embedded_versions(),
                version: None,
            }
            .into());
        }
        connection
            .ensure_migrations_table(MIGRATION_TABLE)
            .await
            .map_err(migration_sqlx)?;
    }

    if let Some(version) = connection
        .dirty_version(MIGRATION_TABLE)
        .await
        .map_err(migration_sqlx)?
    {
        let applied = connection
            .list_applied_migrations(MIGRATION_TABLE)
            .await
            .map_err(migration_sqlx)?
            .into_iter()
            .map(|migration| migration.version)
            .collect();
        return Err(SchemaRefusal {
            kind: SchemaRefusalKind::DirtySchema,
            applied,
            embedded: embedded_versions(),
            version: Some(version),
        }
        .into());
    }

    let applied = connection
        .list_applied_migrations(MIGRATION_TABLE)
        .await
        .map_err(migration_sqlx)?;
    // An existing migration table with no applied row is not a fresh store when the file already
    // carries user tables: the migrator would rerun 0001 over them and partially write the file.
    // The empty table is not evidence of a new database; refuse it like a missing one.
    if applied.is_empty() && has_user_tables != 0 {
        return Err(SchemaRefusal {
            kind: SchemaRefusalKind::UnrecognizedSchema,
            applied: Vec::new(),
            embedded: embedded_versions(),
            version: None,
        }
        .into());
    }
    classify(&applied, MIGRATOR.migrations.as_ref())?;
    Ok(())
}

/// Read-only schema classification: never creates the migration table, never runs migrations, and
/// never switches journal mode.
async fn preflight_read_only(
    canonical: &Path,
    connection: &mut SqliteConnection,
) -> Result<(), StoreError> {
    let embedded = embedded_versions();
    let (has_migration_table, has_user_tables): (i64, i64) = sqlx::query_as(
        "SELECT \
             EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1), \
             EXISTS(SELECT 1 FROM sqlite_master \
                    WHERE type = 'table' AND substr(name, 1, 7) <> 'sqlite_' AND name <> ?1)",
    )
    .bind(MIGRATION_TABLE)
    .fetch_one(&mut *connection)
    .await?;

    if has_migration_table == 0 {
        if has_user_tables != 0 {
            return Err(SchemaRefusal {
                kind: SchemaRefusalKind::UnrecognizedSchema,
                applied: Vec::new(),
                embedded,
                version: None,
            }
            .into());
        }
        return Err(StoreError::NotInitialized(canonical.to_path_buf()));
    }

    if let Some(version) = connection
        .dirty_version(MIGRATION_TABLE)
        .await
        .map_err(migration_sqlx)?
    {
        let applied = connection
            .list_applied_migrations(MIGRATION_TABLE)
            .await
            .map_err(migration_sqlx)?
            .into_iter()
            .map(|migration| migration.version)
            .collect();
        return Err(SchemaRefusal {
            kind: SchemaRefusalKind::DirtySchema,
            applied,
            embedded,
            version: Some(version),
        }
        .into());
    }

    let applied = connection
        .list_applied_migrations(MIGRATION_TABLE)
        .await
        .map_err(migration_sqlx)?;
    if applied.is_empty() && has_user_tables != 0 {
        return Err(SchemaRefusal {
            kind: SchemaRefusalKind::UnrecognizedSchema,
            applied: Vec::new(),
            embedded,
            version: None,
        }
        .into());
    }
    classify(&applied, MIGRATOR.migrations.as_ref())?;
    if applied.len() < embedded.len() {
        let applied_versions = applied
            .into_iter()
            .map(|migration| migration.version)
            .collect();
        return Err(StoreError::MigrationRequired {
            applied: applied_versions,
            embedded,
        });
    }
    Ok(())
}

/// A failed migration-table read or creation is a storage failure, not a schema refusal.
fn migration_sqlx(error: MigrateError) -> StoreError {
    StoreError::Sqlx(sqlx::Error::Migrate(Box::new(error)))
}

/// Maps a migrator failure to the stable taxonomy, taking the applied set from the connection's
/// state at the failure rather than from the classification that preceded it.
///
/// A cooperating opener cannot commit a version this one missed — the store root's open lock
/// serializes them — but a non-cooperating writer still can, and the SQLx error names that version
/// without carrying the set it read. The refusal is therefore rebuilt from a fresh read on the
/// same connection; when that read describes no refusal, the SQLx error is preserved rather than
/// inventing versions for it.
pub(crate) async fn migration_failure(
    connection: &mut SqliteConnection,
    error: MigrateError,
) -> StoreError {
    let classification = matches!(
        &error,
        MigrateError::VersionMissing(_)
            | MigrateError::VersionNotPresent(_)
            | MigrateError::VersionTooNew(_, _)
            | MigrateError::VersionMismatch(_)
            | MigrateError::VersionTooOld(_, _)
            | MigrateError::Dirty(_)
    );
    if classification {
        if let Some(refusal) = authoritative_refusal(connection).await {
            return refusal.into();
        }
    }
    migration_sqlx(error)
}

/// The refusal the connection's own migration table now describes, if it describes one.
async fn authoritative_refusal(connection: &mut SqliteConnection) -> Option<SchemaRefusal> {
    let dirty = connection.dirty_version(MIGRATION_TABLE).await.ok()?;
    let applied = connection
        .list_applied_migrations(MIGRATION_TABLE)
        .await
        .ok()?;
    if let Some(version) = dirty {
        return Some(SchemaRefusal {
            kind: SchemaRefusalKind::DirtySchema,
            applied: applied.iter().map(|migration| migration.version).collect(),
            embedded: embedded_versions(),
            version: Some(version),
        });
    }
    classify(&applied, MIGRATOR.migrations.as_ref()).err()
}

/// The journal mode every authority database ends up in, applied once the file is known to be
/// served: switching to WAL rewrites the file header, and a refusal must not touch the bytes.
///
/// The mode SQLite answers is the mode the store now serves under, so anything but `wal` is a
/// storage failure: this build does not silently serve a rollback-journal database whose file
/// cannot enter WAL.
pub(crate) async fn enable_wal(conn: &mut SqliteConnection) -> Result<(), StoreError> {
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(&mut *conn)
        .await?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::Sqlx(sqlx::Error::Configuration(
            format!("SQLite kept journal mode {mode:?} on a store this build serves").into(),
        )));
    }
    Ok(())
}

/// The fixed failure a startup worker answers when it panics or cannot be started.
const WORKER_FAILURE: &str = "the store initialization worker failed";

pub(crate) fn worker_failure() -> StoreError {
    StoreError::Sqlx(sqlx::Error::Configuration(WORKER_FAILURE.into()))
}

/// The worker's side of the caller's answer: one published value and the ownership ack it waits for.
///
/// Publication alone does not transfer ownership: the caller may be dropped before it ever takes
/// the value. Ownership therefore stays with the worker until the caller acknowledges it — after
/// the cache publication (tenant) or the handle's construction (direct). Until then the worker
/// keeps its connection handle and the store root's lock, and a caller that goes away without
/// acknowledging is answered by closing the connection before the claim drops and the lock is
/// released.
pub(crate) struct Answer<T, E> {
    ready: Arc<Ready<T, E>>,
}

/// The published slot, shared by the worker and the caller's future.
struct Ready<T, E> {
    slot: Mutex<ReadySlot<T, E>>,
    ack: Arc<AckShared>,
}

enum ReadySlot<T, E> {
    /// The caller is waiting for its worker; its waker lives here.
    Waiting(Option<Waker>),
    /// The served value, published with the acknowledgement it is delivered under.
    Served(T, Arc<AckShared>),
    /// The worker failed; the error is the answer.
    Failed(E),
    /// The caller went away before the worker answered.
    Gone,
}

impl<T, E> Ready<T, E> {
    fn lock(&self) -> MutexGuard<'_, ReadySlot<T, E>> {
        // The slot protects publication state, not SQLite data: a panic elsewhere must not strand
        // the worker, so a poisoned lock is recovered instead of propagated.
        self.slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One queued delivery whose ownership ack is still outstanding.
pub(crate) struct Handover {
    ack: Arc<AckShared>,
    queued: bool,
}

impl Handover {
    /// Whether the caller's answer slot accepted the value.
    pub(crate) fn queued(&self) -> bool {
        self.queued
    }

    /// Waits for the caller to confirm it owns the value; `false` when it went away first.
    pub(crate) fn wait(self) -> bool {
        self.ack.wait()
    }
}

impl<T, E> Answer<T, E> {
    /// Publishes the served value; ownership stays with the worker until [`Handover::wait`] answers.
    pub(crate) fn handover(&self, value: T) -> Handover {
        let ack = Arc::clone(&self.ready.ack);
        let mut slot = self.ready.lock();
        let waker = match &mut *slot {
            ReadySlot::Waiting(waker) => waker.take(),
            _ => {
                return Handover { ack, queued: false };
            }
        };
        *slot = ReadySlot::Served(value, Arc::clone(&ack));
        drop(slot);
        if let Some(waker) = waker {
            waker.wake();
        }
        Handover { ack, queued: true }
    }

    /// Answers a failure; a caller that already took a value, or is gone, needs nothing.
    fn fail(&self, error: E) {
        let mut slot = self.ready.lock();
        let waker = match &mut *slot {
            ReadySlot::Waiting(waker) => waker.take(),
            _ => return,
        };
        *slot = ReadySlot::Failed(error);
        drop(slot);
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// An answer whose caller is already gone, for the cancellation tests.
    #[cfg(test)]
    pub(crate) fn unclaimed() -> Self {
        let ack = AckShared::new();
        ack.abandon();
        Self {
            ready: Arc::new(Ready {
                slot: Mutex::new(ReadySlot::Gone),
                ack,
            }),
        }
    }
}

/// The caller's side: the served value and the acknowledgement the worker is waiting for.
pub(crate) struct Served<T> {
    value: T,
    ack: Ack,
}

impl<T> Served<T> {
    /// Splits the value from its acknowledgement, so the caller can publish first and ack second.
    pub(crate) fn into_parts(self) -> (T, Ack) {
        (self.value, self.ack)
    }
}

/// Whether the worker still owns the value or the caller has taken it.
enum AckState {
    Waiting,
    Acknowledged,
    Abandoned,
}

/// The worker is waiting on this: acknowledging transfers ownership, dropping it says nobody came.
struct AckShared {
    state: Mutex<AckState>,
    done: Condvar,
}

impl AckShared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(AckState::Waiting),
            done: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, AckState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn acknowledge(&self) {
        let mut state = self.lock();
        if matches!(*state, AckState::Waiting) {
            *state = AckState::Acknowledged;
        }
        drop(state);
        self.done.notify_all();
    }

    fn abandon(&self) {
        let mut state = self.lock();
        if matches!(*state, AckState::Waiting) {
            *state = AckState::Abandoned;
        }
        drop(state);
        self.done.notify_all();
    }

    fn wait(&self) -> bool {
        let mut state = self.lock();
        loop {
            match *state {
                AckState::Waiting => {
                    state = self
                        .done
                        .wait(state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                AckState::Acknowledged => return true,
                AckState::Abandoned => return false,
            }
        }
    }
}

/// The caller owns the served value; the worker may release the store root.
pub(crate) struct Ack(Arc<AckShared>);

impl Ack {
    pub(crate) fn acknowledge(self) {
        self.0.acknowledge();
    }
}

impl Drop for Ack {
    fn drop(&mut self) {
        // A caller that never acknowledged owns nothing: the worker settles the delivery itself.
        self.0.abandon();
    }
}

/// Runs one open to completion on a startup worker of its own and answers its result here.
///
/// The worker owns the whole window — the store root's lock, a tenant's leaf and claim,
/// classification, WAL, the migrator and the served connection — so no async entry ever blocks on
/// any of them. That is what keeps a single-threaded executor alive: a second open waiting for the
/// same lock off the executor cannot stop the lock holder from being polled to release it. Dropping
/// the caller's future does not cancel the worker: `work` hands the value over through [`Answer`]
/// and waits for the caller's [`Ack`], so the value is not dropped implicitly when the caller is
/// gone. A handover the caller never takes is settled by the worker before it releases the lock. A
/// panic is answered as `failed()`, never as its payload.
pub(crate) async fn startup_worker<T, E>(
    work: impl FnOnce(&Answer<T, E>) -> Result<(), E> + Send + 'static,
    failed: fn() -> E,
) -> Result<Served<T>, E>
where
    T: Send + 'static,
    E: Send + 'static,
{
    let ready = Arc::new(Ready {
        slot: Mutex::new(ReadySlot::Waiting(None)),
        ack: AckShared::new(),
    });
    let answer = Answer {
        ready: Arc::clone(&ready),
    };
    let started = std::thread::Builder::new()
        .name("mindcore-open".to_string())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&answer)));
            match outcome {
                // The worker answered through `answer` itself.
                Ok(Ok(())) => {}
                Ok(Err(error)) => answer.fail(error),
                Err(_) => answer.fail(failed()),
            }
        });
    if started.is_err() {
        // The worker never ran, so nothing was opened, claimed or locked.
        return Err(failed());
    }
    StartupWorker { ready }.await
}

/// The caller's await point for one startup worker's answer.
struct StartupWorker<T, E> {
    ready: Arc<Ready<T, E>>,
}

impl<T, E> Future for StartupWorker<T, E> {
    type Output = Result<Served<T>, E>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.ready.lock();
        if let ReadySlot::Waiting(waker) = &mut *slot {
            *waker = Some(context.waker().clone());
            return Poll::Pending;
        }
        match std::mem::replace(&mut *slot, ReadySlot::Gone) {
            ReadySlot::Served(value, ack) => Poll::Ready(Ok(Served {
                value,
                ack: Ack(ack),
            })),
            ReadySlot::Failed(error) => Poll::Ready(Err(error)),
            _ => unreachable!("the open future was polled after it completed"),
        }
    }
}

impl<T, E> Drop for StartupWorker<T, E> {
    fn drop(&mut self) {
        let mut slot = self.ready.lock();
        match &*slot {
            // The caller went away before the answer; or the worker published a value the caller
            // never took. Both are cancellations, so the worker must settle the delivery itself.
            ReadySlot::Waiting(_) | ReadySlot::Served(..) => {}
            // Taken by this future, or the worker failed: nothing is left to settle.
            ReadySlot::Failed(_) | ReadySlot::Gone => return,
        }
        let unpicked = std::mem::replace(&mut *slot, ReadySlot::Gone);
        drop(slot);
        drop(unpicked);
        self.ready.ack.abandon();
    }
}

fn io_failure(error: std::io::Error) -> StoreError {
    StoreError::Sqlx(sqlx::Error::Io(error))
}

/// Opens `canonical` in `ReadWrite` mode: claims the process-local owner key first (preserving
/// `AlreadyOpen` for in-process duplicates and hard links), checks the database leaf, acquires the
/// non-blocking companion `.<db-file-name>.writer.lock`, then serializes initialization under
/// `.mindcore-open.lock` and re-verifies the leaf before opening SQLite.
async fn initialize_read_write(
    canonical: &Path,
) -> Result<
    (
        SqliteConnection,
        Option<OpenLock>,
        Option<OwnerGuard>,
        AccessMode,
    ),
    StoreError,
> {
    let owner = OwnerToken::claim_canonical(canonical)?;
    check_database_leaf(canonical)?;
    let writer_lock = WriterLock::try_acquire(canonical)?;
    finish_read_write(canonical, owner, writer_lock).await
}

/// Completes a `ReadWrite` open once the owner claim and companion writer lock are held,
/// re-checking the database leaf after acquiring `.mindcore-open.lock`.
async fn finish_read_write(
    canonical: &Path,
    owner: OwnerToken,
    writer_lock: WriterLock,
) -> Result<
    (
        SqliteConnection,
        Option<OpenLock>,
        Option<OwnerGuard>,
        AccessMode,
    ),
    StoreError,
> {
    let open_lock = OpenLock::acquire_from_canonical(canonical).map_err(io_failure)?;
    check_database_leaf(canonical)?;
    // Re-check under the root lock before SQLite initialization: a concurrent first open under a
    // case alias/hard link may have created the inode after this claim was taken.
    owner.ensure_identity_free(canonical)?;
    let (connection, open_lock) = initialize_locked(canonical, open_lock).await?;
    let owner = owner.with_identity(canonical)?;
    let guard = OwnerGuard::new(owner, Some(writer_lock));
    Ok((
        connection,
        Some(open_lock),
        Some(guard),
        AccessMode::ReadWrite,
    ))
}

/// Verifies `canonical` exists as a non-empty regular file without following symlinks or hard links.
fn ensure_existing_nonempty_leaf(canonical: &Path) -> Result<(), StoreError> {
    check_database_leaf(canonical)?;
    match std::fs::symlink_metadata(canonical) {
        Ok(metadata) if metadata.len() == 0 => {
            Err(StoreError::NotInitialized(canonical.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(StoreError::NotInitialized(canonical.to_path_buf()))
        }
        Err(error) => Err(io_failure(error)),
    }
}

/// Maps `SQLITE_CANTOPEN` (code `"14"`) to [`StoreError::NotInitialized`] when the database file
/// disappeared between the existence check and SQLite's open.
fn map_missing_database_error(canonical: &Path, error: sqlx::Error) -> StoreError {
    if matches!(&error, sqlx::Error::Database(db) if db.code().as_deref() == Some("14"))
        && !canonical.exists()
    {
        return StoreError::NotInitialized(canonical.to_path_buf());
    }
    StoreError::Sqlx(error)
}

/// Opens an existing database for in-place writer promotion: uses `create_if_missing(false)` so
/// an externally deleted file returns [`StoreError::NotInitialized`] instead of being recreated.
pub(crate) async fn initialize_for_promotion(
    canonical: &Path,
) -> Result<(SqliteConnection, OpenLock, OwnerGuard), StoreError> {
    let owner = OwnerToken::claim_canonical(canonical)?;
    check_database_leaf(canonical)?;
    let writer_lock = WriterLock::try_acquire(canonical)?;
    let open_lock = OpenLock::acquire_from_canonical(canonical).map_err(io_failure)?;
    ensure_existing_nonempty_leaf(canonical)?;
    owner.ensure_identity_free(canonical)?;
    let options = base_options(canonical).create_if_missing(false);
    let (connection, open_lock) = initialize_locked_with(canonical, open_lock, options)
        .await
        .map_err(|error| match error {
            StoreError::Sqlx(sqlx_error) => map_missing_database_error(canonical, sqlx_error),
            other => other,
        })?;
    let guard = OwnerGuard::new(owner.with_identity(canonical)?, Some(writer_lock));
    Ok((connection, open_lock, guard))
}

/// Opens `canonical` strictly read-only without creating files, taking `.<db-file-name>.writer.lock`,
/// running migrations, or changing journal mode.
pub(crate) async fn initialize_read_only(
    canonical: &Path,
) -> Result<(SqliteConnection, Option<OpenLock>, OwnerGuard), StoreError> {
    check_database_leaf(canonical)?;
    let owner = OwnerToken::claim_canonical_with_mode(canonical, AccessMode::ReadOnly)?;
    let open_lock = OpenLock::acquire_shared_if_exists(canonical).map_err(io_failure)?;
    ensure_existing_nonempty_leaf(canonical)?;
    let mut connection = SqliteConnection::connect_with(&read_only_options(canonical))
        .await
        .map_err(|error| map_missing_database_error(canonical, error))?;
    if let Err(error) = configure_no_checkpoint_on_close(&mut connection).await {
        let _ = connection.close().await;
        return Err(error);
    }
    if let Err(error) = preflight_read_only(canonical, &mut connection).await {
        let _ = connection.close().await;
        return Err(error);
    }
    let guard = OwnerGuard::new(owner.with_identity(canonical)?, None);
    Ok((connection, open_lock, guard))
}

/// Verifies the open store already uses WAL journaling without modifying the database header.
async fn assert_wal_journal_mode(conn: &mut SqliteConnection) -> Result<(), StoreError> {
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&mut *conn)
        .await?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(StoreError::Sqlx(sqlx::Error::Configuration(
            format!("shared SQLite requires WAL journal mode, found {mode:?}").into(),
        )));
    }
    Ok(())
}

/// Opens `canonical` in [`AccessMode::SharedSqlite`] mode: validates the existing schema and
/// asserts `PRAGMA journal_mode == 'wal'` under `PRAGMA query_only = ON` without creating files,
/// taking `.<db-file-name>.writer.lock`, running migrations, or changing journal mode, then
/// switches `PRAGMA query_only = OFF` so atomic SQLite writes serialize through
/// `BEGIN IMMEDIATE` + WAL + `busy_timeout(5s)`.
pub(crate) async fn initialize_shared_sqlite(
    canonical: &Path,
) -> Result<(SqliteConnection, Option<OpenLock>, OwnerGuard), StoreError> {
    check_database_leaf(canonical)?;
    let owner = OwnerToken::claim_canonical_with_mode(canonical, AccessMode::SharedSqlite)?;
    let open_lock = OpenLock::acquire_shared_if_exists(canonical).map_err(io_failure)?;
    ensure_existing_nonempty_leaf(canonical)?;
    let mut connection = SqliteConnection::connect_with(&read_only_options(canonical))
        .await
        .map_err(|error| map_missing_database_error(canonical, error))?;
    if let Err(error) = configure_no_checkpoint_on_close(&mut connection).await {
        let _ = connection.close().await;
        return Err(error);
    }
    if let Err(error) = preflight_read_only(canonical, &mut connection).await {
        let _ = connection.close().await;
        return Err(error);
    }
    if let Err(error) = assert_wal_journal_mode(&mut connection).await {
        let _ = connection.close().await;
        return Err(error);
    }
    if let Err(error) = sqlx::query("PRAGMA query_only = OFF")
        .execute(&mut connection)
        .await
    {
        let _ = connection.close().await;
        return Err(StoreError::Sqlx(error));
    }
    let guard = OwnerGuard::new(owner.with_identity(canonical)?, None);
    Ok((connection, open_lock, guard))
}

/// Opens `canonical` in `Auto` mode using the same `OwnerToken -> WriterLock -> OpenLock` order as
/// `ReadWrite`, falling back to [`AccessMode::SharedSqlite`] when another writer (in-process or
/// cross-process) holds ownership so concurrent `ReadWrite` + `Auto` opens never double-fail.
pub(crate) async fn initialize_auto(
    canonical: &Path,
) -> Result<
    (
        SqliteConnection,
        Option<OpenLock>,
        Option<OwnerGuard>,
        AccessMode,
    ),
    StoreError,
> {
    let owner = match OwnerToken::claim_canonical(canonical) {
        Ok(owner) => owner,
        Err(StoreError::AlreadyOpen(_)) => {
            let (connection, open_lock, guard) = initialize_shared_sqlite(canonical).await?;
            return Ok((connection, open_lock, Some(guard), AccessMode::SharedSqlite));
        }
        Err(other) => return Err(other),
    };
    check_database_leaf(canonical)?;
    match WriterLock::try_acquire(canonical) {
        Ok(writer_lock) => finish_read_write(canonical, owner, writer_lock).await,
        Err(StoreError::WriterLocked(_)) => {
            drop(owner);
            let (connection, open_lock, guard) = initialize_shared_sqlite(canonical).await?;
            Ok((connection, open_lock, Some(guard), AccessMode::SharedSqlite))
        }
        Err(other) => Err(other),
    }
}

/// Opens `canonical` according to `mode`.
async fn initialize_with_mode(
    canonical: &Path,
    mode: OpenMode,
) -> Result<
    (
        SqliteConnection,
        Option<OpenLock>,
        Option<OwnerGuard>,
        AccessMode,
    ),
    StoreError,
> {
    match mode {
        OpenMode::ReadWrite => initialize_read_write(canonical).await,
        OpenMode::ReadOnly => {
            let (connection, open_lock, guard) = initialize_read_only(canonical).await?;
            Ok((connection, open_lock, Some(guard), AccessMode::ReadOnly))
        }
        OpenMode::Auto => initialize_auto(canonical).await,
    }
}

/// Promotes an existing [`AccessMode::ReadOnly`] or [`AccessMode::SharedSqlite`]
/// [`ConnectionHandle`] to [`AccessMode::ReadWrite`] in place using the same
/// `OwnerToken -> WriterLock -> OpenLock` ordering as a fresh open.
pub(crate) async fn try_promote_connection(
    connection: &ConnectionHandle,
    canonical: &Path,
) -> Result<AccessMode, StoreError> {
    if connection.access_mode() == AccessMode::ReadWrite {
        return Ok(AccessMode::ReadWrite);
    }
    let mut lease = connection.acquire().await?;
    if lease.access_mode() == AccessMode::ReadWrite {
        return Ok(AccessMode::ReadWrite);
    }
    let worker_path = canonical.to_path_buf();
    let served = startup_worker(
        move |answer| {
            let (connection, open_lock, writer_guard) =
                futures_executor::block_on(initialize_for_promotion(&worker_path))?;
            let slot = Arc::new(Mutex::new(Some((connection, writer_guard))));
            let handover = answer.handover(Arc::clone(&slot));
            if !(handover.queued() && handover.wait()) {
                let unpicked = slot
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                if let Some((candidate, guard)) = unpicked {
                    let _ = futures_executor::block_on(candidate.close());
                    drop(guard);
                }
            }
            drop(open_lock);
            Ok(())
        },
        worker_failure,
    )
    .await?;
    let (slot, ack) = served.into_parts();
    let promoted = slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some((new_connection, writer_guard)) = promoted {
        match lease.promote_in_place(new_connection, writer_guard) {
            Ok(old_connection) => {
                ack.acknowledge();
                let _ = old_connection.close().await;
                return Ok(AccessMode::ReadWrite);
            }
            Err((candidate, guard, error)) => {
                let _ = candidate.close().await;
                drop(guard);
                ack.acknowledge();
                return Err(error);
            }
        }
    }
    ack.acknowledge();
    Err(worker_failure())
}

/// [`initialize`] for a caller that already holds the root's lock, so it can serialize the steps
/// that precede the connection — for a tenant, creating and claiming the authority leaf.
///
/// The initialized connection comes back with the lock, and it is the one that serves the store: no
/// second connection is opened for the accepted file.
pub(crate) async fn initialize_locked(
    path: &Path,
    lock: OpenLock,
) -> Result<(SqliteConnection, OpenLock), StoreError> {
    initialize_locked_with(path, lock, base_options(path)).await
}

async fn initialize_locked_with(
    _path: &Path,
    lock: OpenLock,
    options: SqliteConnectOptions,
) -> Result<(SqliteConnection, OpenLock), StoreError> {
    let mut connection = initialization_connection_with(&options).await?;
    if let Err(error) = run_initialization(&mut connection).await {
        // The refusal is the answer; teardown of an unusable connection must not replace it.
        let _ = connection.close().await;
        return Err(error);
    }
    Ok((connection, lock))
}

/// The one connection the initialization window uses: the authority options plus no checkpointing
/// on close, applied before the first statement.
#[cfg(test)]
async fn initialization_connection(path: &Path) -> Result<SqliteConnection, StoreError> {
    initialization_connection_with(&base_options(path)).await
}

async fn initialization_connection_with(
    options: &SqliteConnectOptions,
) -> Result<SqliteConnection, StoreError> {
    let mut connection = SqliteConnection::connect_with(options).await?;
    if let Err(error) = configure_no_checkpoint_on_close(&mut connection).await {
        let _ = connection.close().await;
        return Err(error);
    }
    Ok(connection)
}

/// Turns off SQLite's checkpoint-on-close for this connection.
///
/// A store refused while committed frames are pending in its `-wal` must keep those bytes. The last
/// read-write connection's close is otherwise allowed to fold the frames into the main database and
/// remove the sidecars, rewriting the very file the refusal promised not to touch, even though no
/// WAL pragma ran. The setting is per connection and the accepted store keeps serving on this same
/// connection, so it stays in force for the store's life.
async fn configure_no_checkpoint_on_close(
    connection: &mut SqliteConnection,
) -> Result<(), StoreError> {
    let mut locked = connection.lock_handle().await?;
    let raw = locked.as_raw_handle();
    let mut previous: std::ffi::c_int = 0;
    // SAFETY: `raw` is borrowed from `locked`, no pointer escapes the guard, and SQLx's worker
    // thread is excluded from the handle while the guard is held.
    let code = unsafe {
        libsqlite3_sys::sqlite3_db_config(
            raw.as_ptr(),
            libsqlite3_sys::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            1,
            &mut previous,
        )
    };
    #[cfg(test)]
    note_initialization_handle(raw.as_ptr() as usize);
    if code != libsqlite3_sys::SQLITE_OK {
        // The database was never classified, so this is a storage failure, not a schema refusal.
        return Err(StoreError::Sqlx(sqlx::Error::Configuration(
            format!("SQLite refused SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE with code {code}").into(),
        )));
    }
    drop(locked);
    Ok(())
}

/// Classifies, enables WAL when accepted, and migrates — all on the one connection handed in.
async fn run_initialization(connection: &mut SqliteConnection) -> Result<(), StoreError> {
    preflight(connection).await?;
    enable_wal(connection).await?;
    run_migrator(connection).await
}

/// Runs the embedded migrator on the initialization connection and maps its failure from the
/// connection's own state.
async fn run_migrator(connection: &mut SqliteConnection) -> Result<(), StoreError> {
    #[cfg(test)]
    note_migration_connection(connection).await;
    match MIGRATOR.run_direct(None, &mut *connection, false).await {
        Ok(()) => Ok(()),
        Err(error) => Err(migration_failure(connection, error).await),
    }
}

#[cfg(test)]
thread_local! {
    /// The raw handle the no-checkpoint configuration ran on, for the migrator to compare against.
    static CLASSIFIED_HANDLE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
static IDENTITY_VIOLATION: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
static CHECKED_WINDOWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
fn note_initialization_handle(handle: usize) {
    CLASSIFIED_HANDLE.with(|slot| slot.set(Some(handle)));
}

/// Compares the handle the migrator runs on with the one classified, for the same-connection test.
#[cfg(test)]
async fn note_migration_connection(connection: &mut SqliteConnection) {
    use std::sync::atomic::Ordering;

    let classified = CLASSIFIED_HANDLE.with(std::cell::Cell::get);
    if let Ok(mut locked) = connection.lock_handle().await {
        let running = locked.as_raw_handle().as_ptr() as usize;
        if classified.is_some_and(|handle| handle != running) {
            IDENTITY_VIOLATION.store(true, Ordering::SeqCst);
        }
        CHECKED_WINDOWS.fetch_add(1, Ordering::SeqCst);
    }
}

impl MindStore {
    /// Creates the database file when absent and applies any pending embedded migration.
    ///
    /// Lock contention may enter SQLite's busy handler for up to five seconds, but SQLite can
    /// still return `SQLITE_BUSY` sooner — the handler is not consulted for every case, such as a
    /// write whose WAL read snapshot another connection's commit already invalidated. The
    /// timeout is a cap, not a wait guarantee.
    ///
    /// The embedded migration set is append-only from the first published release: a published
    /// file is immutable and a schema change appends a new one, so a database recorded at any
    /// published set reopens here and the appended files are the only pending work. The release
    /// checks lock this set by content, so editing a published file fails the release rather than
    /// silently diverging from it.
    ///
    /// Before anything is applied, `open` classifies `_sqlx_migrations` against the embedded set on
    /// the one connection that will migrate the file, inside the store root's cross-process open
    /// lock. An applied set that is the known prefix of the embedded one is served — the remaining
    /// files are pending forward work. A database this build cannot serve is refused with a named
    /// [`SchemaRefusal`]: an applied version it does not embed
    /// ([`SchemaRefusalKind::NewerSchema`]), a changed historical checksum or a gap in the applied
    /// prefix ([`SchemaRefusalKind::DivergentSchema`]), an unfinished migration
    /// ([`SchemaRefusalKind::DirtySchema`]), or user tables with no migration table
    /// ([`SchemaRefusalKind::UnrecognizedSchema`]). A refusal rewrites neither the main database nor
    /// a pending `-wal` (the `-shm` is rebuildable and may change): the connection opens without a
    /// journal mode, WAL — a permanent header change — is applied only after the file is classified
    /// as one this build serves, and the refusal connection closes with checkpoint-on-close turned
    /// off. There is no upgrade, downgrade, recreate or data-movement path.
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        Self::open_with_services(path, HostServices::single_threaded()).await
    }

    /// [`Self::open`] with an explicit acquisition deadline for the handle.
    pub async fn open_with_acquire_timeout(
        path: &Path,
        acquire_timeout: Duration,
    ) -> Result<Self, StoreError> {
        Self::open_with_options(path, HostServices::single_threaded(), acquire_timeout).await
    }

    /// [`Self::open`] with the host's timer and blocking services.
    pub async fn open_with_services(
        path: &Path,
        services: HostServices,
    ) -> Result<Self, StoreError> {
        Self::open_with_options(path, services, ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT).await
    }

    /// [`Self::open`] with explicit services and acquisition deadline, defaulting to
    /// [`OpenMode::ReadWrite`].
    ///
    /// A zero deadline is refused before the file is created or modified.
    pub async fn open_with_options(
        path: &Path,
        services: HostServices,
        acquire_timeout: Duration,
    ) -> Result<Self, StoreError> {
        Self::open_with_options_and_mode(path, services, acquire_timeout, OpenMode::ReadWrite).await
    }

    /// Opens an existing, fully migrated database strictly read-only (`PRAGMA query_only = ON`).
    pub async fn open_read_only(path: &Path) -> Result<Self, StoreError> {
        Self::open_with_options_and_mode(
            path,
            HostServices::single_threaded(),
            ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
            OpenMode::ReadOnly,
        )
        .await
    }

    /// Opens a store with the requested [`OpenMode`].
    pub async fn open_with_mode(path: &Path, mode: OpenMode) -> Result<Self, StoreError> {
        Self::open_with_options_and_mode(
            path,
            HostServices::single_threaded(),
            ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
            mode,
        )
        .await
    }

    /// Opens a store with explicit host services and [`OpenMode`].
    pub async fn open_with_services_and_mode(
        path: &Path,
        services: HostServices,
        mode: OpenMode,
    ) -> Result<Self, StoreError> {
        Self::open_with_options_and_mode(
            path,
            services,
            ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
            mode,
        )
        .await
    }

    /// Opens a store with explicit services, acquisition deadline, and [`OpenMode`].
    ///
    /// A zero deadline is refused before any lock or database file is touched. The database path
    /// is canonicalized once and reused for the companion writer lock, the open lock, SQLite, and
    /// any subsequent [`Self::try_promote_writer`] call.
    pub async fn open_with_options_and_mode(
        path: &Path,
        services: HostServices,
        acquire_timeout: Duration,
        mode: OpenMode,
    ) -> Result<Self, StoreError> {
        if acquire_timeout.is_zero() {
            return Err(StoreError::InvalidAcquireTimeout);
        }
        let canonical = canonical_database_path(path)?;
        // The window runs on its own startup worker and this future only awaits the answer: no
        // `&mut SqliteConnection`, no lock wait and no SQLite work is part of it, so it stays `Send`
        // and an open that must wait for the store root's lock never blocks the executor.
        let worker_path = canonical.clone();
        let served = startup_worker(
            move |answer| {
                let (connection, open_lock, writer_guard, access_mode) =
                    futures_executor::block_on(initialize_with_mode(&worker_path, mode))?;
                // The same initialized connection serves the store; there is no second one.
                let handle = ConnectionHandle::adopt_mode(
                    connection,
                    acquire_timeout,
                    access_mode,
                    writer_guard,
                )?;
                let handover = answer.handover(handle.clone());
                if !(handover.queued() && handover.wait()) {
                    // The caller took nothing: close the connection it will never own and only
                    // then release the store root's lock.
                    futures_executor::block_on(handle.close())?;
                }
                drop(handle);
                drop(open_lock);
                Ok(())
            },
            worker_failure,
        )
        .await?;
        let (connection, ack) = served.into_parts();
        let store = Self {
            connection,
            path: canonical,
            services,
            seam: Arc::new(SnapshotSeam::default()),
        };
        // The store exists: its owner now holds the connection, so the worker may release the root.
        ack.acknowledge();
        Ok(store)
    }

    /// Reuses an already-opened [`TenantDb`]'s authority connection as a [`MindStore`].
    ///
    /// Both values share the same [`ConnectionHandle`], owner claim, writer lock, and atomic
    /// access mode — no second connection or lock is created.
    pub fn from_tenant(tenant: &TenantDb, services: HostServices) -> Self {
        Self {
            connection: tenant.connection.clone(),
            path: tenant.directory.join(AUTHORITY_DB),
            services,
            seam: Arc::new(SnapshotSeam::default()),
        }
    }

    /// The effective access mode this store currently serves under.
    pub fn access_mode(&self) -> AccessMode {
        self.connection.access_mode()
    }

    /// Returns [`StoreError::ReadOnly`] when this store cannot perform SQLite writes
    /// ([`AccessMode::ReadOnly`]). Both [`AccessMode::ReadWrite`] and
    /// [`AccessMode::SharedSqlite`] are permitted.
    pub fn ensure_sqlite_writable(&self) -> Result<(), StoreError> {
        self.connection.ensure_sqlite_writable()
    }

    /// Returns [`StoreError::ReadOnly`] unless this store holds exclusive write ownership
    /// ([`AccessMode::ReadWrite`]).
    pub fn ensure_exclusive_writer(&self) -> Result<(), StoreError> {
        self.connection.ensure_exclusive_writer()
    }

    /// Attempts to promote a [`AccessMode::ReadOnly`] or [`AccessMode::SharedSqlite`] store to
    /// [`AccessMode::ReadWrite`] in place.
    ///
    /// Returns `Ok(AccessMode::ReadWrite)` when already writable or when promotion succeeds.
    /// Returns `Err(StoreError::WriterLocked(_))` when another process holds `.<db-file-name>.writer.lock`,
    /// leaving this store usable in its prior mode. Any other failure likewise releases the
    /// candidate writer lock and leaves the existing connection intact.
    pub async fn try_promote_writer(&self) -> Result<AccessMode, StoreError> {
        try_promote_connection(&self.connection, &self.path).await
    }

    /// Compose the host's execution seams for every handle this store opens.
    ///
    /// A host with a timer and a worker of its own replaces the runtime-free
    /// single-threaded default here; the store never looks a service up.
    pub fn with_host_services(mut self, services: HostServices) -> Self {
        self.services = services;
        self
    }

    /// The execution seams a handle opened on this store inherits.
    pub fn host_services(&self) -> &HostServices {
        &self.services
    }

    /// Closes the store's connection and resolves after its worker acknowledged the exit.
    pub async fn close(self) {
        let _ = self.connection.close().await;
    }

    /// A clone of this store's connection handle, for adapters that bind over the same connection.
    pub fn connection(&self) -> ConnectionHandle {
        self.connection.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version this build does not embed, committed by a writer that never takes the open lock.
    const NEWER: i64 = 9_999;

    /// Classification, WAL setup and the migrator run on the one connection the window opened.
    #[tokio::test]
    async fn the_initialization_window_uses_one_physical_connection() {
        use std::sync::atomic::Ordering;

        let checked_before = CHECKED_WINDOWS.load(Ordering::SeqCst);
        let temp = tempfile::tempdir().expect("private temporary root");
        let path = temp.path().join("mindcore.db");
        MindStore::open(&path)
            .await
            .expect("open the store")
            .close()
            .await;

        assert!(
            CHECKED_WINDOWS.load(Ordering::SeqCst) > checked_before,
            "the window compared the classified connection with the migrator's"
        );
        assert!(
            !IDENTITY_VIOLATION.load(Ordering::SeqCst),
            "every window ran the migrator on the connection that classified the file"
        );
    }

    /// A database SQLite will not move to WAL is a storage failure, never a silently served rollback
    /// journal. An in-memory database answers `memory` to the WAL request, which is the deterministic
    /// shape of a store that cannot enter WAL.
    #[tokio::test]
    async fn a_store_that_cannot_enter_wal_is_a_storage_failure() {
        let options = SqliteConnectOptions::new().in_memory(true);
        let mut connection = SqliteConnection::connect_with(&options)
            .await
            .expect("open an in-memory database");
        let error = enable_wal(&mut connection)
            .await
            .expect_err("an in-memory database cannot enter WAL");
        connection.close().await.expect("close the connection");
        match error {
            StoreError::Sqlx(sqlx::Error::Configuration(message)) => assert!(
                message.to_string().contains("journal mode"),
                "the failure names the mode SQLite kept: {message}"
            ),
            other => panic!("expected a storage failure, got {other:?}"),
        }
    }

    /// A version committed after classification still reaches the refusal with its own set.
    #[tokio::test]
    async fn a_late_unknown_version_is_refused_with_the_committed_set() {
        let temp = tempfile::tempdir().expect("private temporary root");
        let path = temp.path().join("mindcore.db");
        MindStore::open(&path)
            .await
            .expect("create the store")
            .close()
            .await;

        let mut connection = initialization_connection(&path)
            .await
            .expect("open the initialization connection");
        preflight(&mut connection)
            .await
            .expect("the served set classifies");
        // A non-cooperating writer commits a version after that classification.
        let mut writer = SqliteConnection::connect_with(&base_options(&path))
            .await
            .expect("open the writer connection");
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
             VALUES (?1, 'written after classification', TRUE, X'00', -1)",
        )
        .bind(NEWER)
        .execute(&mut writer)
        .await
        .expect("commit the newer version");
        writer.close().await.expect("close the writer");

        let error = run_migrator(&mut connection)
            .await
            .expect_err("the migrator meets the newer version");
        connection
            .close()
            .await
            .expect("close the initialization connection");
        let refusal = match error {
            StoreError::Schema(refusal) => refusal,
            other => panic!("expected a schema refusal, got {other:?}"),
        };
        assert_eq!(refusal.kind, SchemaRefusalKind::NewerSchema);
        assert_eq!(refusal.version, Some(NEWER));
        assert!(
            refusal.applied.contains(&NEWER),
            "the applied set comes from the refused state, not from the earlier preflight"
        );
    }

    /// `initialize_shared_sqlite` refuses any database not already in WAL mode before clearing
    /// `PRAGMA query_only`, leaving the database file and its journal mode untouched.
    #[tokio::test]
    async fn shared_sqlite_refuses_non_wal_journal_mode_before_clearing_query_only() {
        let temp = tempfile::tempdir().expect("private temporary root");
        let path = temp.path().join("mindcore.db");
        MindStore::open(&path)
            .await
            .expect("create the store")
            .close()
            .await;
        let canonical = canonical_database_path(&path).expect("canonical path");

        // Switch the initialized store from WAL to DELETE journal mode.
        let mut conn = SqliteConnection::connect_with(&base_options(&canonical))
            .await
            .expect("open direct connection");
        let switched: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
            .fetch_one(&mut conn)
            .await
            .expect("switch journal mode");
        assert!(
            switched.eq_ignore_ascii_case("delete"),
            "expected delete journal mode, got {switched:?}"
        );
        conn.close().await.expect("close direct connection");

        // Direct `initialize_shared_sqlite` must refuse without changing journal mode.
        let error = match initialize_shared_sqlite(&canonical).await {
            Ok((connection, _lock, _guard)) => {
                let _ = connection.close().await;
                panic!("shared SQLite must refuse DELETE journal mode");
            }
            Err(error) => error,
        };
        match error {
            StoreError::Sqlx(sqlx::Error::Configuration(message)) => {
                let text = message.to_string();
                assert!(
                    text.contains("WAL") && text.to_ascii_lowercase().contains("delete"),
                    "unexpected error message: {text}"
                );
            }
            other => panic!("expected configuration error for non-WAL mode, got {other:?}"),
        }

        // `OpenMode::Auto` falling back to `SharedSqlite` when a writer lock is held must also refuse.
        let writer_lock = WriterLock::try_acquire(&canonical).expect("hold writer lock");
        let auto_err = match MindStore::open_with_mode(&path, OpenMode::Auto).await {
            Ok(store) => {
                store.close().await;
                panic!("OpenMode::Auto fallback to SharedSqlite must refuse DELETE journal mode");
            }
            Err(error) => error,
        };
        drop(writer_lock);
        assert!(
            matches!(auto_err, StoreError::Sqlx(sqlx::Error::Configuration(_))),
            "expected configuration error from Auto fallback, got {auto_err:?}"
        );

        // Verify the database journal mode was left untouched.
        let mut check = SqliteConnection::connect_with(&read_only_options(&canonical))
            .await
            .expect("open read-only check connection");
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&mut check)
            .await
            .expect("read journal mode");
        check.close().await.expect("close check connection");
        assert!(
            mode.eq_ignore_ascii_case("delete"),
            "shared SQLite refusal must not alter journal mode, found {mode:?}"
        );
    }

    /// `initialize_shared_sqlite` accepts a WAL database and clears `PRAGMA query_only`.
    #[tokio::test]
    async fn shared_sqlite_accepts_wal_journal_mode_and_enables_writes() {
        let temp = tempfile::tempdir().expect("private temporary root");
        let path = temp.path().join("mindcore.db");
        MindStore::open(&path)
            .await
            .expect("create the store")
            .close()
            .await;
        let canonical = canonical_database_path(&path).expect("canonical path");

        let (mut connection, _open_lock, _guard) = initialize_shared_sqlite(&canonical)
            .await
            .expect("shared SQLite must accept WAL database");
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&mut connection)
            .await
            .expect("read journal mode");
        let query_only: i64 = sqlx::query_scalar("PRAGMA query_only")
            .fetch_one(&mut connection)
            .await
            .expect("read query_only");
        connection.close().await.expect("close connection");
        assert!(mode.eq_ignore_ascii_case("wal"));
        assert_eq!(query_only, 0);
    }
}
