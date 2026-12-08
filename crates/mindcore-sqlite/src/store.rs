//! One local database file, one pool, one embedded migrator.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use sqlx::migrate::{Migrate, MigrateError, Migrator};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{SqliteConnection, SqlitePool};

use crate::schema::{classify, SchemaRefusal, SchemaRefusalKind, StoreError};

pub(crate) static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// SQLx's migration table; preflight inspects it before the migrator does.
const MIGRATION_TABLE: &str = "_sqlx_migrations";

/// The connection settings every authority database opens with, apart from its journal mode.
///
/// One connection serializes that database's writes, which is the property the dual-store
/// boundary relies on to keep documents out of SQLite's single write connection. A tenant
/// authority (`crate::tenants`) and a single-file store therefore open with the same policy.
fn base_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5))
}

/// The same policy with WAL applied at connect, for the paths that open a leaf they created.
///
/// WAL is a permanent change to the file's header, so `MindStore::open` cannot use this: it
/// classifies the file first and applies WAL only once the file is known to be served.
pub(crate) fn authority_options(path: &Path) -> SqliteConnectOptions {
    base_options(path).journal_mode(SqliteJournalMode::Wal)
}

pub struct MindStore {
    pub(crate) pool: SqlitePool,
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
/// A new or empty file gets its migration table here and continues; a file that carries user tables
/// but no migration table is a schema this build did not write, so it is refused before SQLx would
/// create the table over it. The returned versions are what preflight observed, for the refusal
/// raised if a concurrent change still reaches SQLx.
async fn preflight(conn: &mut SqliteConnection) -> Result<Vec<i64>, StoreError> {
    let has_migration_table: bool = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
    )
    .bind(MIGRATION_TABLE)
    .fetch_one(&mut *conn)
    .await?
        > 0;
    let has_user_tables: bool = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master \
         WHERE type = 'table' AND substr(name, 1, 7) <> 'sqlite_' AND name <> ?1",
    )
    .bind(MIGRATION_TABLE)
    .fetch_one(&mut *conn)
    .await?
        > 0;

    if !has_migration_table {
        if has_user_tables {
            return Err(SchemaRefusal {
                kind: SchemaRefusalKind::UnrecognizedSchema,
                applied: Vec::new(),
                embedded: embedded_versions(),
                version: None,
            }
            .into());
        }
        conn.ensure_migrations_table(MIGRATION_TABLE)
            .await
            .map_err(|error| migration_error(error, &[]))?;
    }

    if let Some(version) = conn
        .dirty_version(MIGRATION_TABLE)
        .await
        .map_err(|error| migration_error(error, &[]))?
    {
        let applied = conn
            .list_applied_migrations(MIGRATION_TABLE)
            .await
            .map_err(|error| migration_error(error, &[]))?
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

    let applied = conn
        .list_applied_migrations(MIGRATION_TABLE)
        .await
        .map_err(|error| migration_error(error, &[]))?;
    classify(&applied, MIGRATOR.migrations.as_ref())?;
    Ok(applied
        .into_iter()
        .map(|migration| migration.version)
        .collect())
}

/// Maps a SQLx migration error to the stable taxonomy, so a concurrent change that slipped past
/// preflight still refuses by name instead of exposing a rendered SQLx message.
fn migration_error(error: MigrateError, applied: &[i64]) -> StoreError {
    let refusal = |kind, version| SchemaRefusal {
        kind,
        applied: applied.to_vec(),
        embedded: embedded_versions(),
        version,
    };
    match error {
        MigrateError::VersionMissing(version)
        | MigrateError::VersionNotPresent(version)
        | MigrateError::VersionTooNew(version, _) => {
            refusal(SchemaRefusalKind::NewerSchema, Some(version)).into()
        }
        MigrateError::VersionMismatch(version) | MigrateError::VersionTooOld(version, _) => {
            refusal(SchemaRefusalKind::DivergentSchema, Some(version)).into()
        }
        MigrateError::Dirty(version) => {
            refusal(SchemaRefusalKind::DirtySchema, Some(version)).into()
        }
        other => StoreError::Sqlx(sqlx::Error::Migrate(Box::new(other))),
    }
}

/// The journal mode every authority database ends up in, applied once the file is known to be
/// served: switching to WAL rewrites the file header, and a refusal must not touch the bytes.
async fn enable_wal(conn: &mut SqliteConnection) -> Result<(), StoreError> {
    sqlx::query("PRAGMA journal_mode = WAL")
        .execute(&mut *conn)
        .await?;
    Ok(())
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
    /// the connection the migrator uses. An applied set that is the known prefix of the embedded one
    /// is served — the remaining files are pending forward work. A database this build cannot serve
    /// is refused with a named [`SchemaRefusal`]: an applied version it does not embed
    /// ([`SchemaRefusalKind::NewerSchema`]), a changed historical checksum or a gap in the applied
    /// prefix ([`SchemaRefusalKind::DivergentSchema`]), an unfinished migration
    /// ([`SchemaRefusalKind::DirtySchema`]), or user tables with no migration table
    /// ([`SchemaRefusalKind::UnrecognizedSchema`]). A refusal touches no bytes: the connection is
    /// opened without a journal mode, and WAL — a permanent header change — is applied only after
    /// the file is classified as one this build serves. There is no upgrade, downgrade, recreate or
    /// data-movement path.
    pub async fn open(path: &Path) -> Result<Self, StoreError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(base_options(path))
            .await?;
        let mut conn = pool.acquire().await?;
        let applied = preflight(&mut conn).await?;
        enable_wal(&mut conn).await?;
        // The single-connection pool hands the same connection back; passing the borrow to the
        // migrator makes `open`'s future non-Send, which the addon's async exports reject.
        drop(conn);
        MIGRATOR
            .run(&pool)
            .await
            .map_err(|error| migration_error(error, &applied))?;
        Ok(Self {
            pool,
            seam: Arc::new(SnapshotSeam::default()),
        })
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    /// A handle to this store's pool, for adapters that bind over the same connection.
    pub fn pool(&self) -> SqlitePool {
        self.pool.clone()
    }
}
