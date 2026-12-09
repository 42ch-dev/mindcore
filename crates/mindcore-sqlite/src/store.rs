//! One local database file, one pool, one embedded migrator.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use mindcore_spi::HostServices;
use sqlx::migrate::{Migrate, MigrateError, Migrator};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Connection, SqliteConnection, SqlitePool};

use crate::open_lock::OpenLock;
use crate::schema::{classify, SchemaRefusal, SchemaRefusalKind, StoreError};

pub(crate) static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// SQLx's migration table; preflight inspects it before the migrator does.
const MIGRATION_TABLE: &str = "_sqlx_migrations";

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

pub struct MindStore {
    pub(crate) pool: SqlitePool,
    /// The read-projection seam every port of this store shares.
    pub(crate) seam: Arc<SnapshotSeam>,
    /// The host's execution seams, inherited by every handle opened here.
    services: HostServices,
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

/// The worker's side of the caller's answer: a queued value plus the ownership ack it waits for.
///
/// A successful `oneshot::send` only queues the value; the caller may be dropped before it ever
/// takes it. Ownership therefore stays with the worker until the caller confirms it owns what it
/// received — after the cache publication (tenant) or the handle's construction (direct). Until
/// then the worker keeps its pool handle, the uncommitted claim and the store root's lock, and a
/// caller that goes away without acknowledging is answered by closing the pool and waiting for its
/// connections before the claim drops and the lock is released.
pub(crate) struct Answer<T, E> {
    ready: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Result<T, E>>>>,
    ack: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

/// One queued delivery whose ownership ack is still outstanding.
pub(crate) struct Handover {
    ack: Option<tokio::sync::oneshot::Receiver<()>>,
    queued: bool,
}

impl Handover {
    /// Whether the caller's answer channel accepted the value.
    pub(crate) fn queued(&self) -> bool {
        self.queued
    }

    /// Waits for the caller to confirm it owns the value; `false` when it went away first.
    pub(crate) fn wait(self) -> bool {
        match self.ack {
            Some(ack) => futures_executor::block_on(ack).is_ok(),
            None => false,
        }
    }
}

impl<T, E> Answer<T, E> {
    /// Queues the served value; ownership stays with the worker until [`Handover::wait`] answers.
    pub(crate) fn handover(&self, value: T) -> Handover {
        let ack = self.ack.lock().expect("ack lock").take();
        let sender = self.ready.lock().expect("answer lock").take();
        let queued = match sender {
            Some(sender) => matches!(sender.send(Ok(value)), Ok(())),
            None => false,
        };
        Handover { ack, queued }
    }

    /// Answers a failure; a caller that already took a value, or is gone, needs nothing.
    fn fail(&self, error: E) {
        let sender = self.ready.lock().expect("answer lock").take();
        if let Some(sender) = sender {
            let _ = sender.send(Err(error));
        }
    }

    /// An answer whose caller is already gone, for the cancellation tests.
    #[cfg(test)]
    pub(crate) fn unclaimed() -> Self {
        let (ready, ready_rx) = tokio::sync::oneshot::channel();
        drop(ready_rx);
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        drop(ack_tx);
        Self {
            ready: std::sync::Mutex::new(Some(ready)),
            ack: std::sync::Mutex::new(Some(ack_rx)),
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

/// The worker is waiting on this: sending it transfers ownership, dropping it says nobody came.
pub(crate) struct Ack(std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>);

impl Ack {
    /// The caller owns the served value; the worker may release the store root.
    pub(crate) fn acknowledge(self) {
        if let Some(sender) = self.0.lock().expect("ack lock").take() {
            let _ = sender.send(());
        }
    }
}

/// Runs one open to completion on a startup worker of its own and answers its result here.
///
/// The worker owns the whole window — the store root's lock, a tenant's leaf and claim,
/// classification, WAL, the migrator and the served pool — so no async entry ever blocks on any of
/// them. That is what keeps a single-threaded executor alive: a second open waiting for the same
/// lock off the executor cannot stop the lock holder from being polled to release it. Dropping the
/// caller's future does not cancel the worker: `work` hands the value over through [`Answer`] and
/// waits for the caller's [`Ack`], so the value is not dropped implicitly when the caller is gone.
/// A handover the caller never takes is settled by the worker before it releases the lock. A panic
/// is answered as `failed()`, never as its payload.
pub(crate) async fn startup_worker<T, E>(
    work: impl FnOnce(&Answer<T, E>) -> Result<(), E> + Send + 'static,
    failed: fn() -> E,
) -> Result<Served<T>, E>
where
    T: Send + 'static,
    E: Send + 'static,
{
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let answer = Answer {
        ready: std::sync::Mutex::new(Some(ready_tx)),
        ack: std::sync::Mutex::new(Some(ack_rx)),
    };
    // The served pool spawns a maintenance task while it is created, and the worker is a plain
    // thread: enter the caller's runtime context when it has one.
    let context = tokio::runtime::Handle::try_current().ok();
    let started = std::thread::Builder::new()
        .name("mindcore-open".to_string())
        .spawn(move || {
            let _context = context.as_ref().map(|handle| handle.enter());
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
    let value = ready_rx.await.unwrap_or_else(|_| Err(failed()))?;
    Ok(Served {
        value,
        ack: Ack(std::sync::Mutex::new(Some(ack_tx))),
    })
}

/// Opens the database at `path` for serving, serialized with every other cooperating opener.
///
/// The store root's open lock is taken before a connection exists and held until the returned pool
/// is delivered or closed. One read-write connection runs the whole window — classification, WAL
/// when the file is accepted, and the migrator — so the migrator runs on the connection that
/// classified the file. A refusal closes that connection with no-checkpoint-on-close still enabled
/// and releases the lock only afterwards: committed frames pending in a `-wal` stay there, and the
/// main database is not rewritten.
///
/// The answer carries the still-held lock, so the caller's worker releases it only after the pool it
/// established is delivered or closed and torn down.
pub(crate) async fn initialize(path: &Path) -> Result<(SqlitePool, OpenLock), StoreError> {
    let lock = OpenLock::acquire(path).map_err(|error| StoreError::Sqlx(sqlx::Error::Io(error)))?;
    initialize_locked(path, lock).await
}

/// [`initialize`] for a caller that already holds the root's lock, so it can serialize the steps
/// that precede the connection — for a tenant, creating and claiming the authority leaf.
///
/// The lock comes back with the pool: the caller releases it only after the pool is delivered or
/// closed and torn down.
pub(crate) async fn initialize_locked(
    path: &Path,
    lock: OpenLock,
) -> Result<(SqlitePool, OpenLock), StoreError> {
    let mut connection = initialization_connection(path).await?;
    if let Err(error) = run_initialization(&mut connection).await {
        // The refusal is the answer; teardown of an unusable connection must not replace it.
        let _ = connection.close().await;
        return Err(error);
    }
    connection.close().await?;
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(base_options(path))
        .await?;
    Ok((pool, lock))
}

/// The one connection the initialization window uses: the authority options plus no checkpointing
/// on close, applied before the first statement.
async fn initialization_connection(path: &Path) -> Result<SqliteConnection, StoreError> {
    let mut connection = SqliteConnection::connect_with(&base_options(path)).await?;
    configure_no_checkpoint_on_close(&mut connection).await?;
    Ok(connection)
}

/// Turns off SQLite's checkpoint-on-close for this connection.
///
/// A store refused while committed frames are pending in its `-wal` must keep those bytes. The last
/// read-write connection's close is otherwise allowed to fold the frames into the main database and
/// remove the sidecars, rewriting the very file the refusal promised not to touch, even though no
/// WAL pragma ran. The setting is per connection, so the pool that serves an accepted store is
/// established on a fresh connection afterwards and keeps SQLite's normal close.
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
        // The window runs on its own startup worker and this future only awaits the answer: no
        // `&mut SqliteConnection`, no lock wait and no SQLite work is part of it, so it stays `Send`
        // and an open that must wait for the store root's lock never blocks the executor.
        let owned = path.to_path_buf();
        let served = startup_worker(
            move |answer| {
                let (pool, lock) = futures_executor::block_on(initialize(&owned))?;
                let handover = answer.handover(pool.clone());
                if !(handover.queued() && handover.wait()) {
                    // The caller took nothing: close the pool it will never own, wait for its
                    // connections, and only then release the store root's lock.
                    futures_executor::block_on(pool.close());
                }
                drop(pool);
                drop(lock);
                Ok(())
            },
            worker_failure,
        )
        .await?;
        let (pool, ack) = served.into_parts();
        let store = Self {
            pool,
            seam: Arc::new(SnapshotSeam::default()),
            services: HostServices::single_threaded(),
        };
        // The store exists: its owner now holds the pool, so the worker may release the root.
        ack.acknowledge();
        Ok(store)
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
    pub fn services(&self) -> &HostServices {
        &self.services
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    /// A handle to this store's pool, for adapters that bind over the same connection.
    pub fn pool(&self) -> SqlitePool {
        self.pool.clone()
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
}
