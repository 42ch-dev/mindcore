//! `MindStore::open` classifies an existing database before it migrates: a known older set takes
//! the appended files, and every state this build cannot serve is refused by name without a byte of
//! the file being rewritten.

use std::path::Path;

use mindcore_sqlite::{MindStore, SchemaRefusal, SchemaRefusalKind, StoreError};
use spoke_operations::SpokeRejectCode;
use sqlx::SqlitePool;

/// A pool on the same file without the migrator, so a test can build or doctor the database.
///
/// It never sets a journal mode, so a fixture it creates is a real non-WAL (rollback journal)
/// database — the input a refusal must leave untouched.
async fn raw_pool(path: &Path) -> SqlitePool {
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .expect("open a raw pool on the store file")
}

/// The journal mode the file persists, read without setting one.
async fn journal_mode(path: &Path) -> String {
    let pool = raw_pool(path).await;
    let mode = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .expect("read the journal mode");
    pool.close().await;
    mode
}

/// Every version the embedded set carries, in application order.
fn embedded_versions() -> Vec<i64> {
    let mut versions: Vec<i64> = sqlx::migrate!("./migrations")
        .migrations
        .iter()
        .map(|migration| migration.version)
        .collect();
    versions.sort_unstable();
    versions
}

fn refusal(error: StoreError) -> SchemaRefusal {
    match error {
        StoreError::Schema(refusal) => refusal,
        StoreError::Sqlx(error) => panic!("expected a schema refusal, got {error:?}"),
    }
}

fn file_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("read the store file")
}

async fn applied_versions(store: &MindStore) -> Vec<i64> {
    sqlx::query_scalar::<_, i64>("SELECT version FROM _sqlx_migrations ORDER BY version")
        .fetch_all(&store.pool())
        .await
        .expect("read the applied set")
}

/// A version this build does not embed is a newer schema, and the refusal names it without writing.
#[tokio::test]
async fn an_unknown_newer_version_is_refused_without_touching_the_file() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    // A real non-WAL database: the migration set is written by a rollback-journal connection, so
    // the refusal has a header to preserve.
    const NEWER: i64 = 9_999;
    let pool = raw_pool(&path).await;
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("write the embedded set without WAL");
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (?1, 'written by a newer build', TRUE, X'00', -1)",
    )
    .bind(NEWER)
    .execute(&pool)
    .await
    .expect("record the newer migration");
    pool.close().await;
    assert_eq!(
        journal_mode(&path).await,
        "delete",
        "the fixture is a real non-WAL database"
    );

    let before = file_bytes(&path);
    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("a newer schema is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::NewerSchema);
    assert_eq!(refused.kind.as_str(), "schema_newer");
    assert_eq!(refused.version, Some(NEWER));
    assert_eq!(refused.embedded, embedded_versions());
    assert!(
        refused.applied.contains(&NEWER),
        "the applied set names the newer version"
    );
    assert_eq!(
        file_bytes(&path),
        before,
        "a refusal leaves the file byte-identical"
    );
    assert_eq!(
        refusal(MindStore::open(&path).await.err().expect("still refused")).kind,
        SchemaRefusalKind::NewerSchema,
        "the refusal is stable, not a half-migrated state"
    );

    let applied = refused.applied.clone();
    let reject = refused.into_spoke_reject();
    assert_eq!(reject.code, SpokeRejectCode::InvalidStatus);
    assert_eq!(
        reject.message,
        "the database schema is not compatible with this build"
    );
    let details = reject.details.expect("a schema refusal carries details");
    assert_eq!(
        details.get("kind").and_then(|value| value.as_str()),
        Some("schema_newer")
    );
    assert_eq!(
        details.get("version").and_then(|value| value.as_i64()),
        Some(NEWER)
    );
    assert_eq!(
        details
            .get("applied")
            .and_then(|value| value.as_array())
            .map(Vec::len),
        Some(applied.len())
    );
}

/// A failed migration leaves the store unusable, so it refuses as dirty rather than resuming.
#[tokio::test]
async fn an_unfinished_migration_is_refused_as_dirty() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    MindStore::open(&path)
        .await
        .expect("open store")
        .close()
        .await;

    let versions = embedded_versions();
    let interrupted = *versions.last().expect("the embedded set is not empty");
    let pool = raw_pool(&path).await;
    sqlx::query("UPDATE _sqlx_migrations SET success = FALSE WHERE version = ?1")
        .bind(interrupted)
        .execute(&pool)
        .await
        .expect("mark the last migration unfinished");
    pool.close().await;
    assert_eq!(
        journal_mode(&path).await,
        "wal",
        "a store this build wrote is WAL"
    );

    let before = file_bytes(&path);
    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("a dirty migration is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::DirtySchema);
    assert_eq!(refused.kind.as_str(), "schema_dirty");
    assert_eq!(refused.version, Some(interrupted));
    assert_eq!(refused.applied, versions);
    assert_eq!(
        file_bytes(&path),
        before,
        "a refusal leaves the file byte-identical"
    );
}

/// User tables with no migration table are a schema this build did not write; the migration table
/// is not created over it.
#[tokio::test]
async fn a_nonempty_file_without_a_migration_table_is_refused_before_one_is_created() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let pool = raw_pool(&path).await;
    sqlx::query("CREATE TABLE foreign_things (thing_id INTEGER PRIMARY KEY)")
        .execute(&pool)
        .await
        .expect("write a foreign table");
    pool.close().await;
    assert_eq!(
        journal_mode(&path).await,
        "delete",
        "the fixture is a real non-WAL database"
    );

    let before = file_bytes(&path);
    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("an unrecognized schema is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::UnrecognizedSchema);
    assert_eq!(refused.kind.as_str(), "schema_unrecognized");
    assert_eq!(refused.version, None);
    assert!(refused.applied.is_empty());
    assert_eq!(refused.embedded, embedded_versions());
    assert_eq!(
        file_bytes(&path),
        before,
        "no table is created and no byte is written"
    );

    let pool = raw_pool(&path).await;
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
            .fetch_all(&pool)
            .await
            .expect("list the tables");
    pool.close().await;
    assert_eq!(
        tables,
        vec!["foreign_things".to_owned()],
        "the migration table was not created"
    );
}

/// An older database this build knows migrates forward; the appended files are the pending work.
#[tokio::test]
async fn a_known_older_set_takes_the_remaining_migrations() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    let versions = embedded_versions();
    let pending = *versions.last().expect("the embedded set is not empty");
    let older = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version < pending)
                .cloned()
                .collect(),
        ),
        ..embedded
    };
    let pool = raw_pool(&path).await;
    older.run(&pool).await.expect("write an older database");
    pool.close().await;

    let store = MindStore::open(&path)
        .await
        .expect("a known older set migrates forward");
    assert_eq!(
        applied_versions(&store).await,
        versions,
        "the pending file was applied"
    );
    store.close().await;
    assert_eq!(
        journal_mode(&path).await,
        "wal",
        "a served file is moved to WAL after classification"
    );
}

/// A missing or empty file is a new store, not an unrecognized schema.
#[tokio::test]
async fn new_and_empty_files_open() {
    let temp = tempfile::tempdir().expect("private temporary root");

    let empty = temp.path().join("empty.db");
    std::fs::write(&empty, b"").expect("create an empty file");
    let store = MindStore::open(&empty)
        .await
        .expect("an empty file is a new store");
    assert_eq!(applied_versions(&store).await, embedded_versions());
    store.close().await;
    assert_eq!(
        journal_mode(&empty).await,
        "wal",
        "a new store is left in WAL"
    );

    let absent = temp.path().join("absent.db");
    MindStore::open(&absent)
        .await
        .expect("a missing file is created and migrated")
        .close()
        .await;
}
