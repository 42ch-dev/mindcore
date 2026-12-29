//! The storage contract `docs/storage-compatibility.md` states, proven against `MindStore::open`:
//! a database the embedded set produced reopens, and a database whose `_sqlx_migrations` row set
//! does not match the embedded set is refused by name rather than served.

use std::path::Path;

use mindcore_sqlite::{ConnectionLease, MindStore, SchemaRefusal, SchemaRefusalKind, StoreError};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, SqliteConnection};

/// A test-owned connection on the same file without the migrator, so a test can inspect or
/// doctor the applied rows.
async fn raw_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .connect()
        .await
        .expect("open a raw connection on the store file")
}

/// Holds the store's one connection for one fixture statement.
async fn hold(store: &MindStore) -> ConnectionLease {
    store
        .connection()
        .acquire()
        .await
        .expect("the store's connection")
}

/// `open` refuses a schema it cannot serve with a named, typed refusal.
fn refusal(error: StoreError) -> SchemaRefusal {
    match error {
        StoreError::Schema(refusal) => refusal,
        other => panic!("expected a schema refusal, got {other:?}"),
    }
}

/// Every version the embedded set carries, in application order. The base-upgrade tests assert the
/// whole applied set, so appending a migration updates them without a literal list that drifts.
fn embedded_versions(embedded: &sqlx::migrate::Migrator) -> Vec<i64> {
    let mut versions: Vec<i64> = embedded
        .migrations
        .iter()
        .map(|migration| migration.version)
        .collect();
    versions.sort_unstable();
    versions
}

/// The seeded rows, as (table, columns present in the oldest published set, primary-key order).
/// The same query runs before and after the migration, so a column added later is compared only
/// through the values that were already there.
const PRESERVED_TABLES: [(&str, &[&str], &str); 7] = [
    (
        "memory_spaces",
        &[
            "space_id",
            "display_name",
            "authority_host_id",
            "authority_generation",
            "status",
            "revision",
            "created_at",
        ],
        "space_id",
    ),
    (
        "memory_subjects",
        &[
            "space_id",
            "subject_id",
            "kind_ns",
            "kind_id",
            "status",
            "fenced_contexts_json",
            "revision",
            "created_at",
        ],
        "space_id, subject_id",
    ),
    (
        "memory_grants",
        &[
            "grant_id",
            "space_id",
            "subject_id",
            "principal_id",
            "capabilities_json",
            "context_ids_json",
            "shared_access",
            "expires_at",
            "revoked_at",
            "revision",
            "created_at",
        ],
        "grant_id",
    ),
    (
        "memory_records",
        &[
            "record_id",
            "space_id",
            "subject_id",
            "kind",
            "content_json",
            "scope_visibility",
            "scope_context_id",
            "provenance_json",
            "import_ref_json",
            "occurred_at",
            "tombstone_json",
            "revision",
            "created_at",
            "updated_at",
        ],
        "record_id",
    ),
    (
        "memory_receipts",
        &[
            "receipt_id",
            "space_id",
            "requester_principal_id",
            "op",
            "idempotency_key",
            "payload_digest",
            "status",
            "result_json",
            "error_json",
            "created_at",
            "completed_at",
            "owner_id",
            "lease_expires_at",
        ],
        "receipt_id",
    ),
    (
        "knowledge_entries",
        &[
            "collection",
            "entry_id",
            "revision",
            "history_floor_revision",
            "payload",
            "cognition_head_seq",
            "superseded_by",
            "created_at",
            "updated_at",
        ],
        "collection, entry_id",
    ),
    (
        "knowledge_entry_revisions",
        &[
            "collection",
            "entry_id",
            "revision",
            "payload",
            "cognition_head_seq",
            "recorded_at",
        ],
        "collection, entry_id, revision",
    ),
];

/// The rows above plus the prune-dedup history, as canonical JSON so one comparison covers every
/// column without a per-table tuple that has to be edited when a migration appends one.
async fn preserved_rows(connection: &mut SqliteConnection) -> Vec<String> {
    let mut snapshot = Vec::new();
    for (table, columns, order) in PRESERVED_TABLES {
        snapshot.push(rows_json(connection, table, columns, order).await);
    }
    snapshot.push(
        rows_json(
            connection,
            "history_dedup",
            &[
                "namespace",
                "key",
                "principal",
                "payload_digest",
                "outcome_json",
            ],
            "namespace, key",
        )
        .await,
    );
    snapshot
}

async fn rows_json(
    connection: &mut SqliteConnection,
    table: &str,
    columns: &[&str],
    order: &str,
) -> String {
    let columns = columns.join(", ");
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT json_group_array(json_array({columns})) \
         FROM (SELECT * FROM {table} ORDER BY {order})"
    )))
    .fetch_one(&mut *connection)
    .await
    .unwrap_or_else(|error| panic!("read {table}: {error}"))
}

/// One row in each preserved plane, written into the oldest published set.
const SEED_ROWS: [&str; 8] = [
    "INSERT INTO memory_spaces \
     (space_id, display_name, authority_host_id, authority_generation, status, revision, created_at) \
     VALUES ('spc_wren', 'Wren', 'host-1', 1, 'active', 1, '2026-11-20T09:20:01.123Z')",
    "INSERT INTO memory_subjects \
     (space_id, subject_id, status, revision, created_at) \
     VALUES ('spc_wren', 'wren', 'active', 1, '2026-11-20T09:20:02.123Z')",
    "INSERT INTO memory_grants \
     (grant_id, space_id, subject_id, principal_id, capabilities_json, revision, created_at) \
     VALUES ('grant_wren', 'spc_wren', 'wren', 'caller_wren', '[\"memory.recall\"]', 1, \
             '2026-11-20T09:20:03.123Z')",
    "INSERT INTO memory_records \
     (record_id, space_id, subject_id, kind, content_json, scope_visibility, provenance_json, \
      revision, created_at, updated_at) \
     VALUES ('rec_wren', 'spc_wren', 'wren', 'note', \
             '{\"text\":\"the ferry leaves at first light\"}', 'shared', '{}', 1, \
             '2026-11-20T09:20:04.123Z', '2026-11-20T09:20:04.123Z')",
    "INSERT INTO memory_receipts \
     (receipt_id, space_id, requester_principal_id, op, idempotency_key, payload_digest, status, \
      result_json, created_at, completed_at) \
     VALUES ('rcpt_wren', 'spc_wren', 'caller_wren', 'memory.records.capture', 'idem_wren', \
             'digest_wren', 'committed', '{\"ok\":true}', '2026-11-20T09:20:05.123Z', \
             '2026-11-20T09:20:05.123Z')",
    "INSERT INTO knowledge_entries \
     (collection, entry_id, revision, payload, created_at, updated_at) \
     VALUES ('mind:spc_wren', 'entry_wren', 2, '{\"title\":\"Wren\"}', \
             '2026-11-20T09:20:06.123Z', '2026-11-20T09:20:07.123Z')",
    "INSERT INTO knowledge_entry_revisions \
     (collection, entry_id, revision, payload, cognition_head_seq, recorded_at) \
     VALUES ('mind:spc_wren', 'entry_wren', 1, '{\"title\":\"Wren, draft\"}', NULL, \
             '2026-11-20T09:20:06.123Z')",
    "INSERT INTO history_dedup (namespace, key, principal, payload_digest, outcome_json) \
     VALUES ('mind:spc_wren', 'retry_wren', 'caller_wren', 'digest_wren', '{\"ok\":true}')",
];

#[tokio::test]
async fn embedded_set_reopens() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    MindStore::open(&path)
        .await
        .expect("first open")
        .close()
        .await;
    MindStore::open(&path)
        .await
        .expect("a database the embedded set produced reopens")
        .close()
        .await;
}

#[tokio::test]
async fn applied_migration_with_a_changed_checksum_is_refused() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    MindStore::open(&path)
        .await
        .expect("open store")
        .close()
        .await;

    let mut connection = raw_connection(&path).await;
    sqlx::query("UPDATE _sqlx_migrations SET checksum = X'00' WHERE version = 1")
        .execute(&mut connection)
        .await
        .expect("diverge the recorded checksum");
    connection.close().await.expect("close the raw connection");

    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("an edited migration is refused"),
    );
    assert_eq!(refused.kind, SchemaRefusalKind::DivergentSchema);
    assert_eq!(refused.version, Some(1));
}

#[tokio::test]
async fn applied_set_missing_a_recorded_version_is_refused() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    MindStore::open(&path)
        .await
        .expect("open store")
        .close()
        .await;

    let mut connection = raw_connection(&path).await;
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 1")
        .execute(&mut connection)
        .await
        .expect("drop the applied record");
    connection.close().await.expect("close the raw connection");

    let refused = refusal(
        MindStore::open(&path)
            .await
            .err()
            .expect("an applied set that lost a version is refused"),
    );
    // The remaining applied rows are all embedded, so the set is a divergent prefix: version 1 is
    // the first missing one.
    assert_eq!(refused.kind, SchemaRefusalKind::DivergentSchema);
    assert_eq!(refused.version, Some(1));
}

#[tokio::test]
async fn a_database_written_by_the_published_set_reopens_through_the_appended_file() {
    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_sqlite::minds::CreateMind;

    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    let published = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|m| m.version == 1)
                .cloned()
                .collect(),
        ),
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    published
        .run(&mut connection)
        .await
        .expect("write a 0.1.0 database");
    sqlx::query(
        "INSERT INTO memory_spaces \
         (space_id, display_name, authority_host_id, authority_generation, status, revision, \
          created_at) \
         VALUES ('spc_legacy', 'Legacy', 'host-1', 1, 'active', 1, '2026-11-20T09:20:01.123Z')",
    )
    .execute(&mut connection)
    .await
    .expect("write the legacy space");
    connection.close().await.expect("close the raw connection");

    let store = MindStore::open(&path)
        .await
        .expect("a 0.1.0 database reopens");
    let legacy: (Option<String>, String, i64, String, i64, String) = sqlx::query_as(
        "SELECT display_name, authority_host_id, authority_generation, status, revision, \
         created_at FROM memory_spaces WHERE space_id = 'spc_legacy'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("read the legacy space");
    assert_eq!(
        legacy,
        (
            Some("Legacy".to_string()),
            "host-1".to_string(),
            1,
            "active".to_string(),
            1,
            "2026-11-20T09:20:01.123Z".to_string()
        ),
        "the legacy row is unchanged"
    );
    let registry = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM minds")
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("count the registry");
    assert_eq!(registry, 0, "a pre-registry space is not registered");
    let listed = store.list_minds(&CallerId::new("caller_wren")).await;
    match listed {
        spoke_operations::SpokeResult::Ok(listed) => assert!(
            listed.is_empty(),
            "the legacy space is not listed as a Mind"
        ),
        spoke_operations::SpokeResult::Reject(reject) => {
            panic!("list on a reopened database: {reject:?}")
        }
    }

    let created = store
        .create_mind(&CreateMind {
            mind_id: Some(MindId::new("wren")),
            display_name: None,
            owner: CallerId::new("caller_wren"),
        })
        .await;
    let mind = match created {
        spoke_operations::SpokeResult::Ok(mind) => mind,
        spoke_operations::SpokeResult::Reject(reject) => {
            panic!("create on a reopened database: {reject:?}")
        }
    };
    let seen = store
        .get_mind(&CallerId::new("caller_wren"), &MindId::new("wren"))
        .await;
    match seen {
        spoke_operations::SpokeResult::Ok(seen) => assert_eq!(mind, seen),
        spoke_operations::SpokeResult::Reject(reject) => {
            panic!("get on a reopened database: {reject:?}")
        }
    }
    store.close().await;
    MindStore::open(&path)
        .await
        .expect("the reopened database reopens again")
        .close()
        .await;
}

/// The SHA-384 SQLx stores for each migration that shipped **before** `0008`, as the bytes stood
/// when they were published.
///
/// This is the pin: a test that rebuilt the "old" set from today's files would record today's
/// checksums and reopen against exactly the same ones, so editing an already-applied migration
/// could never fail it. Comparing the live files against these constants is what makes that edit
/// loud.
const PUBLISHED_CHECKSUMS: [(i64, &str); 7] = [
    (
        1,
        "997c56db510c01fccbe6dc4a615a52016cad89be6e3a510858b360d66fcf2cd0d2cba22bf9905c8ef9b9cf64c3377428",
    ),
    (
        2,
        "5f0ec910dda28a08dbb98b16e001d6fc37f0f2377bc0772b1d8d12f3f2352684d2963b622a79d6ac1cc69e962595609d",
    ),
    (
        3,
        "231d529c4601c550698188095df71d3a13ec1f36803bdaeac4b388c601797c13bb1879b33d5d0233d59d2d81801616b2",
    ),
    (
        4,
        "78c434f0bea11fd13d1884590adbf959e07aff080a5754d8dd17185f9af3bb8dd8e7c7383cd83af4a6fe0fed63332f10",
    ),
    (
        5,
        "a4a64cc3421799308fe40edc486755a2b04705b77818ebe21f6a27c26b67108aad15656ae8b91b76b1fe7f249ffb9820",
    ),
    (
        6,
        "1e94c2ac36016ce9fdac378b47855d5992b5b1dd5819171f3a998dc85e0d244472145df6e6a846d54a4df92b4a8bee86",
    ),
    (
        7,
        "ff8cfd14595abf6177a367d87f50b2d46728dcb4c2eeaa6fdd6663a805c61c5cb80cdc0e78f995e577a2b62e148ba317",
    ),
];

/// Every migration up to `0007` still hashes to what was published.
///
/// Mutation: edit any of `0001`–`0007` (append a table, fix a typo) and this fails, naming the
/// version — the edit an authority that already applied it cannot survive.
#[test]
fn the_published_migrations_are_byte_identical() {
    assert_published_bytes(&sqlx::migrate!("./migrations"));
}

/// The pinned comparison, callable from any test that builds a database from published bytes.
///
/// The upgrade test constructs its "old" set from the embedded migrations, so it must call this
/// first: otherwise an edit to `0001`–`0007` would silently define a new "old" database and the
/// test could pass while a real authority fails to open.
fn assert_published_bytes(embedded: &sqlx::migrate::Migrator) {
    for (version, published) in PUBLISHED_CHECKSUMS {
        let live = embedded
            .migrations
            .iter()
            .find(|migration| migration.version == version)
            .unwrap_or_else(|| panic!("migration {version} is in the embedded set"));
        let hex = live.checksum.iter().fold(String::new(), |mut out, byte| {
            use std::fmt::Write;
            write!(out, "{byte:02x}").expect("a hex digit writes");
            out
        });
        assert_eq!(
            hex, published,
            "migration {version}'s bytes changed after it was published; an authority that \
             applied it cannot open. Add a new migration instead."
        );
    }
}

/// An authority that already applied `0006` opens and takes `0007` and `0008`.
///
/// SQLx records a migration's checksum and refuses the whole set when an applied file's bytes
/// changed, so a table appended to an already-published `0006` would make this database
/// unopenable — the failure this test exists to catch.
///
/// Mutation: append the pending table to `0006` again, and either the pinned checksum above fails
/// or the `MindStore::open` below refuses with a `DivergentSchema` refusal.
#[tokio::test]
async fn a_database_that_applied_0006_takes_0007_and_0008() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    // The set as it stood before this iteration: everything through `0006`, nothing after. Check
    // the pin here, not only in its own test — Rust does not order tests, and an edited `0006`
    // would otherwise define a new "old" database that reopens cleanly.
    let embedded = sqlx::migrate!("./migrations");
    assert_published_bytes(&embedded);
    let expected = embedded_versions(&embedded);
    let published = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version <= 6)
                .cloned()
                .collect(),
        ),
        ignore_missing: true,
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    published
        .run(&mut connection)
        .await
        .expect("write a 0006 database");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut connection)
            .await
            .expect("read the applied versions");
    assert_eq!(applied, vec![1, 2, 3, 4, 5, 6], "0007 is not applied yet");
    connection.close().await.expect("close the raw connection");

    let store = MindStore::open(&path)
        .await
        .expect("a 0006 database opens and takes 0007 and 0008");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the applied versions after the open");
    // The ingest journal appended migrations 22–24 after the 0006 base. A reopened store applies
    // the whole embedded set, so assert against the embedded versions instead of a literal list
    // that has to be edited every time a migration is appended (this one drifted from 21 to 24).
    assert_eq!(
        applied, expected,
        "everything appended after the base applied"
    );
    // The table 0007 adds exists and starts empty.
    let pending: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projection_refresh_pending")
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("the pending table exists");
    assert_eq!(pending, 0, "a fresh obligation table is empty");
    store.close().await;
}

/// An authority that already applied `0007` opens and takes `0008`.
///
/// `0008` adds the storage-owned revocation marker, rebuilds the partial live index on the wider
/// predicate, creates the one-row `knowledge_rev` counter with its triggers, creates the
/// source-first `Supersedes` index, and adds the carrier lookup index on `minds`. The pin above
/// makes editing `0007` loud; this test proves the upgrade path an authority that shipped with
/// `0007` actually takes.
#[tokio::test]
async fn a_database_that_applied_0007_takes_0008() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    assert_published_bytes(&embedded);
    let expected = embedded_versions(&embedded);
    let published = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version <= 7)
                .cloned()
                .collect(),
        ),
        ignore_missing: true,
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    published
        .run(&mut connection)
        .await
        .expect("write a 0007 database");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut connection)
            .await
            .expect("read the applied versions");
    assert_eq!(
        applied,
        vec![1, 2, 3, 4, 5, 6, 7],
        "0008 is not applied yet"
    );
    // A populated authority: 0008 must preserve these rows and start its counter from them.
    for (entry_id, revision) in [("ke_old_a", 1), ("ke_old_b", 2)] {
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES ('shared', ?, ?, ?, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(entry_id)
        .bind(revision)
        .bind(
            serde_json::json!({
                "schema_version": 1,
                "entry_id": entry_id,
                "entry_type": "note",
                "canonical_name": format!("{entry_id} name"),
                "status": "confirmed",
                "revision": revision,
                "body": { "summary": "a row written before 0008" },
                "extensions": {},
            })
            .to_string(),
        )
        .execute(&mut connection)
        .await
        .expect("seed a pre-0008 row");
    }
    connection.close().await.expect("close the raw connection");

    let store = MindStore::open(&path)
        .await
        .expect("a 0007 database opens and takes 0008");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the applied versions after the open");
    // Same rule as the 0006 base: the 0007 store applies the whole embedded set, including the
    // ingest migrations 22–24 appended later, so compare with the embedded versions.
    assert_eq!(
        applied, expected,
        "everything appended after the base applied"
    );

    let revoked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('knowledge_entries') WHERE name = 'revoked_at'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("the entry table is readable");
    assert_eq!(revoked, 1, "0008 adds revoked_at");

    let live_index: Option<String> = sqlx::query_scalar(
        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_knowledge_entries_live'",
    )
    .fetch_optional(&mut *hold(&store).await)
    .await
    .expect("the live index is readable");
    let live_index = live_index.expect("the live index exists");
    assert!(
        live_index.contains("revoked_at IS NULL"),
        "the partial live index is rebuilt on the wider predicate: {live_index}"
    );

    let preserved: Vec<(String, i64)> = sqlx::query_as(
        "SELECT entry_id, revision FROM knowledge_entries WHERE collection = 'shared' ORDER BY entry_id",
    )
    .fetch_all(&mut *hold(&store).await)
    .await
    .expect("the pre-0008 rows are readable");
    assert_eq!(
        preserved,
        vec![("ke_old_a".to_string(), 1), ("ke_old_b".to_string(), 2)],
        "0008 preserves the rows the authority already held"
    );

    let counter: i64 = sqlx::query_scalar("SELECT rev FROM knowledge_rev WHERE id = 1")
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("the store-level counter exists");
    assert_eq!(
        counter, 2,
        "the counter is initialized from the rows the authority already held"
    );

    let supersedes: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'supersedes_index'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("the source-first index exists");
    assert_eq!(supersedes, 1, "0008 adds the Supersedes index");

    let carrier_index: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_minds_carrier'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("the carrier lookup index exists");
    assert_eq!(carrier_index, 1, "0008 indexes the carrier guard lookup");
    store.close().await;
}

/// F-009: a projection that was already current before `0014` carries no metadata in its index
/// rows, and catch-up would answer `Current` for it. The migration marks the cursor not ready, so
/// the next catch-up reindexes the head from its pinned bytes instead of serving the defaults.
#[tokio::test]
async fn a_projection_current_before_0014_is_marked_for_reindex() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let embedded = sqlx::migrate!("./migrations");
    assert_published_bytes(&embedded);
    let published = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version <= 12)
                .cloned()
                .collect(),
        ),
        ignore_missing: true,
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    published
        .run(&mut connection)
        .await
        .expect("write a 0013 database");
    let commit = "a".repeat(40);
    let digest = "b".repeat(32);
    sqlx::query(
        "INSERT INTO documents \
         (collection, entry_id, path, version, commit_sha, compiler, section_count, span_digest) \
         VALUES ('mind:wren', 'spec.tagged', 'docs/spec.tagged.md', 1, ?1, \
                 'canonical-knowledge/2', 1, ?2)",
    )
    .bind(&commit)
    .bind(&digest)
    .execute(&mut connection)
    .await
    .expect("the document row");
    sqlx::query(
        "INSERT INTO document_index (collection, entry_id, title, summary, tokens) \
         VALUES ('mind:wren', 'spec.tagged', 'spec.tagged', 'the tagged revision', '{}')",
    )
    .execute(&mut connection)
    .await
    .expect("the pre-0014 index row");
    sqlx::query(
        "INSERT INTO projection_cursors \
         (collection, entry_id, projected_version, projected_commit, compiler_version, \
          index_ready, rebuild_seq) \
         VALUES ('mind:wren', 'spec.tagged', 1, ?1, 'canonical-knowledge/2', 1, 1)",
    )
    .bind(&commit)
    .execute(&mut connection)
    .await
    .expect("the ready cursor");
    connection.close().await.expect("close the raw connection");

    let store = MindStore::open(&path)
        .await
        .expect("a 0013 database opens and takes 0014");
    let ready: i64 = sqlx::query_scalar(
        "SELECT index_ready FROM projection_cursors \
         WHERE collection = 'mind:wren' AND entry_id = 'spec.tagged'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("the cursor row");
    assert_eq!(
        ready, 0,
        "0014 marks a pre-existing projection for reindex, so its defaults are never served"
    );
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM document_index \
         WHERE collection = 'mind:wren' AND entry_id = 'spec.tagged'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("the index row");
    assert!(
        kind.is_none(),
        "the old row keeps its values until the reindex rewrites it"
    );
    store.close().await;
}

/// A database at the oldest published set keeps its Memory, Knowledge, grants, receipts and
/// history rows across every appended migration, row for row.
///
/// The "old" set is built from the live `0001_init.sql` after the published-bytes pin runs, so an
/// edit to that file fails here instead of defining a new "old" database that reopens cleanly.
#[tokio::test]
async fn an_older_store_keeps_every_row_while_it_migrates_forward() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    assert_published_bytes(&embedded);
    let expected = embedded_versions(&embedded);
    let oldest = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version == 1)
                .cloned()
                .collect(),
        ),
        ignore_missing: true,
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    oldest
        .run(&mut connection)
        .await
        .expect("write a 0.1.0 database");
    for statement in SEED_ROWS {
        sqlx::query(statement)
            .execute(&mut connection)
            .await
            .expect("seed a row the migration must keep");
    }
    let before = preserved_rows(&mut connection).await;
    connection.close().await.expect("close the raw connection");

    let store = MindStore::open(&path)
        .await
        .expect("a 0.1.0 database migrates forward");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the applied set");
    assert_eq!(applied, expected, "every appended file applied");
    assert_eq!(
        preserved_rows(&mut *hold(&store).await).await,
        before,
        "Memory, Knowledge, grants, receipts and history rows are unchanged"
    );
    let revoked: Option<String> = sqlx::query_scalar(
        "SELECT revoked_at FROM knowledge_entries \
         WHERE collection = 'mind:spc_wren' AND entry_id = 'entry_wren'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("read the appended column");
    assert_eq!(
        revoked, None,
        "a column appended after the row still defaults for it"
    );
    store.close().await;
}

/// A journal written before `0026` keeps its run and chunk rows, gains the two nullable access
/// columns without a value, and finds the new batch table empty.
///
/// Mutation: make an access column `NOT NULL` or give it a default, and the row seeded before the
/// migration either blocks the open or is rewritten; drop the batch table from `0026` and its
/// count fails.
#[tokio::test]
async fn a_database_journaled_before_perspective_checkpoints_keeps_its_rows() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    assert_published_bytes(&embedded);
    let expected = embedded_versions(&embedded);
    let previous = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version <= 25)
                .cloned()
                .collect(),
        ),
        ignore_missing: true,
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    previous
        .run(&mut connection)
        .await
        .expect("write a 0025 database");
    sqlx::query(
        "INSERT INTO ingest_runs \
         (space_id, requester, run_id, manifest_json, manifest_digest, state, report_json, \
          created_at, updated_at) \
         VALUES ('spc_wren', 'p_wren', 'run_old', '{\"request_id\":\"b.old\"}', ?, 'declared', \
                 NULL, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .bind("a".repeat(64))
    .execute(&mut connection)
    .await
    .expect("seed a journaled run");
    sqlx::query(
        "INSERT INTO ingest_chunks \
         (space_id, requester, run_id, ordinal, document_id, document_version, chunk_id, \
          byte_start, byte_end, digest, state, extractor_output_json, extractor_digest, \
          reviewer_output_json, reviewer_digest, reason, created_at, updated_at) \
         VALUES ('spc_wren', 'p_wren', 'run_old', 0, 'spec.old', 2, 'chunk_old', 0, 10, ?, \
                 'committed', '{\"claims\":[]}', ?, NULL, NULL, NULL, \
                 '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .bind("b".repeat(64))
    .bind("c".repeat(64))
    .execute(&mut connection)
    .await
    .expect("seed a journaled chunk");
    // The columns `0026` left alone, so the comparison covers the old row and not the added ones.
    let old_columns = [
        "space_id",
        "requester",
        "run_id",
        "ordinal",
        "document_id",
        "document_version",
        "chunk_id",
        "byte_start",
        "byte_end",
        "digest",
        "state",
        "extractor_output_json",
        "extractor_digest",
        "reviewer_output_json",
        "reviewer_digest",
        "reason",
        "created_at",
        "updated_at",
    ];
    let chunk_before = rows_json(&mut connection, "ingest_chunks", &old_columns, "ordinal").await;
    connection.close().await.expect("close the raw connection");

    let store = MindStore::open(&path)
        .await
        .expect("a 0025 database takes the appended checkpoint migration");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the applied set");
    assert_eq!(applied, expected, "every appended file applied");
    assert_eq!(
        rows_json(
            &mut *hold(&store).await,
            "ingest_chunks",
            &old_columns,
            "ordinal"
        )
        .await,
        chunk_before,
        "the journaled chunk is unchanged"
    );
    let access: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT access_json, access_digest FROM ingest_chunks WHERE run_id = 'run_old'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("read the appended access columns");
    assert_eq!(
        access,
        (None, None),
        "an older chunk carries no access decision"
    );
    let batches: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ingest_batches")
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("the batch table exists");
    assert_eq!(batches, 0, "a fresh batch table is empty");
    store.close().await;
}

/// A migration that fails after earlier statements in the same file already ran leaves none of
/// them behind: the file rolls back, no handle is served, and a reopen fails the same way.
///
/// The failure is injected into the database, never into a published file: `0008` alters
/// `knowledge_entries`, rebuilds the live index, then creates `knowledge_rev`. The fixture creates
/// that last table first, so the file fails at its fourth statement after the first three wrote.
#[tokio::test]
async fn a_failing_appended_migration_leaves_no_half_upgraded_store() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    assert_published_bytes(&embedded);
    let versions = embedded_versions(&embedded);
    let older = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version <= 7)
                .cloned()
                .collect(),
        ),
        ignore_missing: true,
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    older
        .run(&mut connection)
        .await
        .expect("write a 0007 database");
    // The rows a failed upgrade must not lose: one in each Memory plane, the Knowledge entry and
    // its revision, and the prune-dedup history. The snapshot below compares them value by value.
    for statement in SEED_ROWS {
        sqlx::query(statement)
            .execute(&mut connection)
            .await
            .expect("seed user data the failing migration must keep");
    }
    let before = preserved_rows(&mut connection).await;
    sqlx::query("CREATE TABLE knowledge_rev (marker TEXT NOT NULL)")
        .execute(&mut connection)
        .await
        .expect("pre-create the table 0008 creates last");
    sqlx::query("INSERT INTO knowledge_rev (marker) VALUES ('injected')")
        .execute(&mut connection)
        .await
        .expect("mark the injected table");
    connection.close().await.expect("close the raw connection");

    let error = MindStore::open(&path)
        .await
        .err()
        .expect("the appended migration fails");
    assert!(
        matches!(error, StoreError::Sqlx(_)),
        "a failed migration is a storage failure, not a schema refusal: {error:?}"
    );

    let mut connection = raw_connection(&path).await;
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut connection)
            .await
            .expect("read the applied set after the failure");
    assert_eq!(
        applied,
        versions[..7].to_vec(),
        "the failed file is not recorded as applied"
    );
    let revoked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pragma_table_info('knowledge_entries') WHERE name = 'revoked_at'",
    )
    .fetch_one(&mut connection)
    .await
    .expect("read the preserved table's columns");
    assert_eq!(
        revoked, 0,
        "the ALTER that ran before the failure rolled back"
    );
    let live_index: String = sqlx::query_scalar(
        "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = 'idx_knowledge_entries_live'",
    )
    .fetch_one(&mut connection)
    .await
    .expect("read the live index");
    assert!(
        !live_index.contains("revoked_at"),
        "the index rebuild that ran before the failure rolled back: {live_index}"
    );
    let marker: String = sqlx::query_scalar("SELECT marker FROM knowledge_rev")
        .fetch_one(&mut connection)
        .await
        .expect("the injected table is still the fixture's");
    let after_failure = preserved_rows(&mut connection).await;
    connection.close().await.expect("close the raw connection");
    assert_eq!(marker, "injected", "the failing migration wrote nothing");
    assert_eq!(
        after_failure, before,
        "every seeded Memory and Knowledge row survives the failed migration unchanged"
    );

    assert!(
        MindStore::open(&path).await.is_err(),
        "a store with a failing pending file is never served half-upgraded"
    );

    // Removing the injection lets the same file take the rest: the failed attempt left no
    // partial state behind, only the records it did not touch.
    let mut connection = raw_connection(&path).await;
    sqlx::query("DROP TABLE knowledge_rev")
        .execute(&mut connection)
        .await
        .expect("remove the injected table");
    connection.close().await.expect("close the raw connection");
    let store = MindStore::open(&path)
        .await
        .expect("the rolled-back file takes the remaining migrations");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the applied set after the retry");
    assert_eq!(
        applied, versions,
        "the retry applies the whole embedded set"
    );
    assert_eq!(
        preserved_rows(&mut *hold(&store).await).await,
        before,
        "the retry keeps every seeded row value-for-value"
    );
    store.close().await;
}

/// Rows written before `0027` keep their exact columns and gain `extensions_json = '{}'`, while
/// the appended `CHECK` constraint rejects malformed JSON and non-object JSON values on both
/// `memory_candidates` and `memory_records`.
#[tokio::test]
async fn a_database_before_memory_extensions_defaults_and_enforces_object_check() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    assert_published_bytes(&embedded);
    let expected = embedded_versions(&embedded);
    let previous = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version <= 26)
                .cloned()
                .collect(),
        ),
        ignore_missing: true,
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    previous
        .run(&mut connection)
        .await
        .expect("write a 0026 database");

    sqlx::query(
        "INSERT INTO memory_candidates \
         (candidate_id, space_id, subject_id, capture_visibility, capture_context_id, kind, \
          content_json, provenance_json, classification_json, status, consumed_by_json, \
          content_digest, occurred_at, expires_at, revision, created_at) \
         VALUES ('cnd_old', 'spc_wren', 'wren', 'shared', NULL, 'note', \
                 '{\"text\":\"legacy\"}', '{}', '{}', 'pending', NULL, NULL, NULL, NULL, 1, \
                 '2026-12-01T00:00:00Z')",
    )
    .execute(&mut connection)
    .await
    .expect("seed a legacy candidate");
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_old', 'spc_wren', 'wren', 'note', '{\"text\":\"legacy\"}', 'shared', NULL, \
                 '{}', NULL, NULL, NULL, 1, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .execute(&mut connection)
    .await
    .expect("seed a legacy record");
    connection.close().await.expect("close the raw connection");

    let store = MindStore::open(&path)
        .await
        .expect("a 0026 database takes migration 0027");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the applied set");
    assert_eq!(applied, expected, "every appended file applied");

    let cand_ext: String = sqlx::query_scalar(
        "SELECT extensions_json FROM memory_candidates WHERE candidate_id = 'cnd_old'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("read legacy candidate extensions_json");
    assert_eq!(cand_ext, "{}");

    let rec_ext: String = sqlx::query_scalar(
        "SELECT extensions_json FROM memory_records WHERE record_id = 'rec_old'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("read legacy record extensions_json");
    assert_eq!(rec_ext, "{}");

    for bad in ["{bad", "[]", "\"text\"", "42", "null", "true"] {
        let cand_err = sqlx::query(
            "UPDATE memory_candidates SET extensions_json = ? WHERE candidate_id = 'cnd_old'",
        )
        .bind(bad)
        .execute(&mut *hold(&store).await)
        .await;
        assert!(
            cand_err.is_err(),
            "memory_candidates must reject non-object/invalid extensions_json: {bad}"
        );
        let rec_err = sqlx::query(
            "UPDATE memory_records SET extensions_json = ? WHERE record_id = 'rec_old'",
        )
        .bind(bad)
        .execute(&mut *hold(&store).await)
        .await;
        assert!(
            rec_err.is_err(),
            "memory_records must reject non-object/invalid extensions_json: {bad}"
        );
    }

    store.close().await;
}

/// A store written before `0028` reopens, keeps its authoritative rows, drops the old
/// identity-less derived vector cache, and gains the identity-partitioned `vectors` shape and
/// `knowledge_vectors` table.
///
/// Mutation: drop the `vectors` rebuild from `0028` and the old columns remain; omit
/// `knowledge_vectors` and its usability check fails; remove a preserved row and the snapshot
/// check fails.
#[tokio::test]
async fn a_database_before_knowledge_vectors_takes_0028() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");

    let embedded = sqlx::migrate!("./migrations");
    assert_published_bytes(&embedded);
    let expected = embedded_versions(&embedded);
    let previous = sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| migration.version <= 27)
                .cloned()
                .collect(),
        ),
        ignore_missing: true,
        ..embedded
    };
    let mut connection = raw_connection(&path).await;
    previous
        .run(&mut connection)
        .await
        .expect("write a 0027 database");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES ('mind:spc_wren', 'entry_v28', 3, '{\"title\":\"Kept\"}', \
                 '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .execute(&mut connection)
    .await
    .expect("seed a knowledge entry");
    sqlx::query(
        "INSERT INTO vectors \
         (collection, entry_id, section_id, provider, model, model_version, dimensions, embedding) \
         VALUES ('mind:spc_wren', 'doc_v28', 's1', 'p', 'm', '1', 1, x'0000803f')",
    )
    .execute(&mut connection)
    .await
    .expect("seed an old derived vector row");
    connection.close().await.expect("close the raw connection");

    let store = MindStore::open(&path)
        .await
        .expect("a 0027 database takes migration 0028");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the applied set");
    assert_eq!(applied, expected, "every appended file applied");

    let kept: (String, i64, String) = sqlx::query_as(
        "SELECT payload, revision, updated_at FROM knowledge_entries \
         WHERE collection = 'mind:spc_wren' AND entry_id = 'entry_v28'",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("the knowledge entry survives 0028");
    assert_eq!(
        kept,
        (
            "{\"title\":\"Kept\"}".to_string(),
            3,
            "2026-12-01T00:00:00Z".to_string()
        )
    );

    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('vectors') ORDER BY cid")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the rebuilt vectors columns");
    assert_eq!(
        columns,
        vec![
            "collection",
            "entry_id",
            "section_id",
            "section_fingerprint",
            "identity_hash",
            "provider",
            "model",
            "model_version",
            "dimensions",
            "embedding",
        ],
        "vectors carries the section fingerprint and identity partition columns"
    );
    let dropped: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vectors")
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("count the rebuilt vector cache");
    assert_eq!(dropped, 0, "the derived cache rows are dropped on rebuild");

    let hash = "a".repeat(64);
    sqlx::query(
        "INSERT INTO vectors \
         (collection, entry_id, section_id, section_fingerprint, identity_hash, provider, model, \
          model_version, dimensions, embedding) \
         VALUES ('mind:spc_wren', 'doc_v28', 's1', 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', ?, \
                 'p', 'm', '1', 1, x'0000803f')",
    )
    .bind(&hash)
    .execute(&mut *hold(&store).await)
    .await
    .expect("the rebuilt vectors table accepts identity-partitioned rows");
    sqlx::query(
        "INSERT INTO knowledge_vectors \
         (collection, entry_id, identity_hash, revision, provider_id, model_id, model_version, \
          dim, embedding) \
         VALUES ('mind:spc_wren', 'entry_v28', ?, 3, 'p', 'm', '1', 1, x'0000803f')",
    )
    .bind(&hash)
    .execute(&mut *hold(&store).await)
    .await
    .expect("the knowledge_vectors table is usable after upgrade");
    let stored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_vectors WHERE collection = 'mind:spc_wren' \
         AND entry_id = 'entry_v28' AND revision = 3",
    )
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("read the knowledge vector row");
    assert_eq!(stored, 1);
    store.close().await;
}
