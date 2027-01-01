//! The rebuild path and the four crash windows: each window is built as the durable state it
//! leaves, never by injecting a fault (`projection-engine.md` §6, the `receipt.rs` convention).
//!
//! | Window | Durable state this file builds | Repair asserted here |
//! |---|---|---|
//! | head moved, projection not run | head v2, cursor v1 | the next access catches up |
//! | crash inside the projection transaction | a step written and rolled back | the next access retries |
//! | first head published, no cursor row | head, no cursor | the next enumeration adopts |
//! | external ref surgery | cursor commit unrelated to head | `Desync`, then the explicit rebuild |
//!
//! The negatives are the point of the file: the desync window asserts the refusal wrote nothing,
//! every rebuild asserts the authoritative tables are byte-identical, and the desync window's
//! repair is the only repair that is not automatic.

use std::collections::BTreeMap;
use std::sync::Arc;

use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::spoke::entry::catchup::{catch_up, catch_up_collection, CatchUpOutcome};
use mindcore_runtime::spoke::entry::rebuild;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::MindKnowledgePort;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
use mindcore_sqlite::derived_views::{read_review_items, write_decision, Decision, DecisionStatus};
use mindcore_sqlite::projection::{self, StoredProjection};
use mindcore_sqlite::{ConnectionHandle, TenantAuthorities, TenantDb};
use spoke_operations::{SpokeRejectCode, SpokeResult};
use sqlx::{AssertSqlSafe, Connection};
use tempfile::TempDir;

const TENANT: &str = "acme";
const COLLECTION: &str = "mind_wren";
const SECOND_COLLECTION: &str = "mind_other";
const DIGEST: &str = "0000000000000000000000000000000000000000000000000000000000000000";

struct Tenant {
    _temp: TempDir,
    authorities: Arc<TenantAuthorities>,
    db: Arc<TenantDb>,
    store: Arc<GitDocumentStore>,
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn document(collection: &str, entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    }
}

async fn tenant() -> Tenant {
    let temp = TempDir::new().expect("temporary root");
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(temp.path().join("root")).await,
        "the authority root",
    ));
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "the tenant database");
    let store = expect_ok(repos.for_tenant(TENANT).await, "the tenant store");
    Tenant {
        _temp: temp,
        authorities,
        db,
        store,
    }
}

/// One canonical document's bytes whose `marker`-th revision carries distinct section and index
/// inputs, so a row from the wrong version is visible in a value and not only in a count.
fn bytes(entry_id: &str, marker: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: docs/{entry_id}.md\nsummary: the {marker} revision\n---\n\n\
         # {entry_id}\n\n## rule {{#rule kind=policy}}\n\nkeep {marker} days.\n"
    )
    .into_bytes()
}

/// Publish versions `first..=last` of `document`, each one marker further along.
async fn publish(store: &GitDocumentStore, document: &DocumentRef, first: u64, last: u64) {
    let attempt = store.begin_attempt().await.expect("an attempt");
    for version in first..=last {
        let staged = store
            .stage(StageRequest {
                document,
                path: &format!("docs/{}.md", document.entry_id),
                bytes: &bytes(&document.entry_id, &version.to_string()),
                expected_base: if version == 1 {
                    None
                } else {
                    Some(version - 1)
                },
                attempt: &attempt,
            })
            .await
            .expect("a staged candidate");
        store.publish(&attempt, &staged).await.expect("a head");
    }
}

async fn stored(connection: &ConnectionHandle, document: &DocumentRef) -> Option<StoredProjection> {
    expect_ok(
        projection::read_document(connection, &document.collection, &document.entry_id).await,
        "the projection read",
    )
}

async fn cursor(
    connection: &ConnectionHandle,
    document: &DocumentRef,
) -> Option<projection::Cursor> {
    expect_ok(
        projection::read_cursor(connection, &document.collection, &document.entry_id).await,
        "the cursor read",
    )
}

/// One table's rows, each rendered as the storage class of every column and the exact bytes it
/// holds, so "byte-identical" compares the values SQLite has and not a re-typed reading.
async fn rows_of(connection: &ConnectionHandle, table: &str) -> Option<Vec<String>> {
    let present: Option<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1")
            .bind(table)
            .fetch_optional(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("the table listing");
    present?;
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
            .bind(table)
            .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("the table's columns");
    let encoded = columns
        .iter()
        .map(|column| {
            format!(
                "typeof(\"{column}\") || ':' || hex(CAST(\"{column}\" AS BLOB)) || '/' || \
                 hex(CAST(\"{column}\" AS TEXT))"
            )
        })
        .collect::<Vec<_>>()
        .join(" || '|' || ");
    let mut rows: Vec<String> =
        sqlx::query_scalar(AssertSqlSafe(format!("SELECT {encoded} FROM \"{table}\"")))
            .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("the table's rows");
    rows.sort();
    Some(rows)
}

/// Every authoritative table this database holds, byte for byte.
///
/// `finding_review_decisions` belongs to the derived-views plan's migration (`0006`): the name is
/// asked for and answered only when that migration has run (compass D17), so this proof is the
/// same on a tenant that has `0005` alone.
async fn authoritative(connection: &ConnectionHandle) -> BTreeMap<String, Vec<String>> {
    let mut snapshot = BTreeMap::new();
    for table in [
        "finding_review_decisions",
        "write_intents",
        "memory_receipts",
        "knowledge_claims",
    ] {
        if let Some(rows) = rows_of(connection, table).await {
            snapshot.insert(table.to_owned(), rows);
        }
    }
    snapshot
}

/// Seed one authoritative row of each shape a rebuild must never reach.
///
/// `finding_review_decisions` is the derived-views plan's authoritative table (`0006`), written
/// here in the migration's own shape, so the proof is the same on every tenant: the decision
/// survives a rebuild with its row in it rather than skipping the claim.
async fn seed_authoritative(connection: &ConnectionHandle) {
    sqlx::query(
        "INSERT INTO finding_review_decisions \
         (collection, owner_kind, owner_identity, document_collection, document_entry_id, \
          section_id, finding_kind, document_version, status, reviewer, decided_at) \
         VALUES ('mind_wren', 'document', '[\"mind_wren\",\"spec.a\"]', 'mind_wren', 'spec.a', \
                 '', 'section_deleted', 1, 'accepted', 'peer.acme', 'now')",
    )
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("a review decision");
    for statement in [
        "INSERT INTO knowledge_claims (collection, entry_id, state, created_at, updated_at) \
         VALUES ('mind_wren', 'spec.a', 'published', 'now', 'now')",
        "INSERT INTO memory_receipts (receipt_id, space_id, requester_principal_id, op, \
         idempotency_key, payload_digest, status, created_at) \
         VALUES ('receipt-1', 'space-1', 'peer.acme', 'knowledge.entry.put', 'key-1', 'd', \
         'pending', 'now')",
    ] {
        sqlx::query(statement)
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("an authoritative row");
    }
    sqlx::query(
        "INSERT INTO write_intents (collection, principal_id, request_id, session_id, \
         request_digest, tool, compiler, targets, dependencies, state, lease_expires_at, \
         created_at, updated_at) \
         VALUES ('mind_wren', 'p1', 'r1', 's1', ?1, 'knowledge-port', 'canonical-knowledge/2', \
         '[{\"collection\":\"mind_wren\",\"entry_id\":\"spec.a\"}]', '[]', 'staging', 'later', \
         'now', 'now')",
    )
    .bind(DIGEST)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("a write intent");
}

/// Log every write to the derived and authoritative tables while `run` is awaited, and refuse a
/// log entry: an equality of before and after snapshots cannot tell a write of equal values from
/// no write at all, which is the only evidence "writes nothing" accepts.
async fn with_writes_refused<T>(
    connection: &ConnectionHandle,
    run: impl std::future::Future<Output = T>,
) -> T {
    sqlx::query("CREATE TABLE write_log (what TEXT NOT NULL)")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the write log");
    let watched = [
        projection::DERIVED_SET.to_vec(),
        [
            "finding_review_decisions",
            "write_intents",
            "memory_receipts",
            "knowledge_claims",
        ]
        .to_vec(),
    ]
    .concat();
    for table in &watched {
        for (name, event) in [
            (format!("{table}_write_log_delete"), "BEFORE DELETE ON"),
            (format!("{table}_write_log_insert"), "BEFORE INSERT ON"),
            (format!("{table}_write_log_update"), "BEFORE UPDATE ON"),
        ] {
            sqlx::query(AssertSqlSafe(format!(
                "CREATE TRIGGER {name} {event} \"{table}\" \
                 BEGIN INSERT INTO write_log (what) VALUES ('{table}'); END;"
            )))
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("a write watcher");
        }
    }

    let answer = run.await;

    let writes: Vec<String> = sqlx::query_scalar("SELECT what FROM write_log ORDER BY rowid")
        .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the write log read");
    for table in &watched {
        for suffix in ["delete", "insert", "update"] {
            sqlx::query(AssertSqlSafe(format!(
                "DROP TRIGGER \"{table}_write_log_{suffix}\""
            )))
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("the write watcher removed");
        }
    }
    sqlx::query("DROP TABLE write_log")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the write log removed");
    assert!(
        writes.is_empty(),
        "a write reached the tables this window refuses to touch: {writes:?}"
    );
    answer
}

/// Window 1: the head moved and the projection did not run. The durable state is a head at v2
/// with a cursor at v1, and the next access catches it up — no manual step.
#[tokio::test]
async fn a_head_that_moved_is_caught_up_by_the_next_access() {
    let tenant = tenant().await;
    let connection = tenant.db.connection.clone();
    let document = document(COLLECTION, "spec.a");
    publish(&tenant.store, &document, 1, 1).await;
    expect_ok(
        catch_up(
            &connection,
            tenant.store.as_ref(),
            tenant.store.services(),
            &document,
        )
        .await,
        "project v1",
    );
    publish(&tenant.store, &document, 2, 2).await;
    let head = tenant
        .store
        .head(&document)
        .await
        .expect("the head read")
        .expect("a head");
    assert_eq!(
        cursor(&connection, &document)
            .await
            .map(|cursor| cursor.version),
        Some(1),
        "the durable state: the head moved and the projection did not"
    );

    let outcome = expect_ok(
        catch_up(
            &connection,
            tenant.store.as_ref(),
            tenant.store.services(),
            &document,
        )
        .await,
        "the next access",
    );
    assert_eq!(
        outcome,
        CatchUpOutcome::Applied {
            advanced: vec![(document.clone(), 2)],
        },
        "the next access catches up exactly the lag"
    );
    let caught_up = stored(&connection, &document).await.expect("projected");
    assert_eq!(caught_up.document.version, head.version);
    assert_eq!(
        cursor(&connection, &document)
            .await
            .map(|cursor| cursor.version),
        Some(head.version),
        "the cursor names the head the access caught up to"
    );

    // And the explicit path reproduces the same rows from the same chain. A rebuild that drops
    // the set and does not replay answers `None` here.
    let rebuilt = expect_ok(
        rebuild::rebuild(&connection, tenant.store.as_ref()).await,
        "the rebuild",
    );
    assert_eq!(rebuilt.dropped.len(), projection::DERIVED_SET.len());
    assert_eq!(
        stored(&connection, &document).await,
        Some(caught_up),
        "a rebuild replays every head, so it answers the rows the walk wrote"
    );
}

/// Window 2: a crash inside the projection transaction. The durable state is a rollback — the
/// step's row and cursor writes undone — built by performing those writes and rolling back, so
/// it is the state a crash leaves and not a fault the production path must learn to answer.
///
/// A repair that wrote during this window would move the cursor past a head whose rows it does
/// not hold; the assertion that the cursor is unchanged is what refuses it.
#[tokio::test]
async fn a_rolled_back_projection_transaction_leaves_the_cursor_and_is_retried() {
    let tenant = tenant().await;
    let connection = tenant.db.connection.clone();
    let document = document(COLLECTION, "spec.a");
    publish(&tenant.store, &document, 1, 1).await;
    expect_ok(
        catch_up(
            &connection,
            tenant.store.as_ref(),
            tenant.store.services(),
            &document,
        )
        .await,
        "project v1",
    );
    let before = stored(&connection, &document).await.expect("projected");

    publish(&tenant.store, &document, 2, 2).await;
    let mut conn = connection.acquire().await.expect("a connection");
    let mut tx = conn.begin_with("BEGIN IMMEDIATE").await.expect("a step");
    sqlx::query(
        "UPDATE projection_cursors SET projected_version = 2, \
         projected_commit = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' \
         WHERE collection = ?1 AND entry_id = ?2",
    )
    .bind(COLLECTION)
    .bind("spec.a")
    .execute(&mut *tx)
    .await
    .expect("the step's cursor write");
    sqlx::query("DELETE FROM sections WHERE collection = ?1 AND entry_id = ?2")
        .bind(COLLECTION)
        .bind("spec.a")
        .execute(&mut *tx)
        .await
        .expect("the step's row write");
    tx.rollback()
        .await
        .expect("the crash: the step never committed");
    drop(conn);

    assert_eq!(
        stored(&connection, &document).await,
        Some(before),
        "the rollback left every derived row as the crashed step found it"
    );
    assert_eq!(
        cursor(&connection, &document)
            .await
            .map(|cursor| cursor.version),
        Some(1),
        "the cursor never moved"
    );

    let outcome = expect_ok(
        catch_up(
            &connection,
            tenant.store.as_ref(),
            tenant.store.services(),
            &document,
        )
        .await,
        "the retry",
    );
    assert_eq!(
        outcome,
        CatchUpOutcome::Applied {
            advanced: vec![(document.clone(), 2)],
        },
        "the next access retries the step the crash rolled back"
    );
    assert_eq!(
        cursor(&connection, &document)
            .await
            .map(|cursor| cursor.version),
        Some(2)
    );
}

/// Window 3: a first head published with no cursor row. The durable state is a head and nothing
/// else, and the next enumeration adopts it — from the document's root, which the step list
/// proves: a head-only replay would advance one version, the two-version chain two.
#[tokio::test]
async fn a_first_head_with_no_cursor_is_adopted_by_the_next_enumeration() {
    let tenant = tenant().await;
    let connection = tenant.db.connection.clone();
    let document = document(COLLECTION, "spec.a");
    publish(&tenant.store, &document, 1, 2).await;
    assert!(
        cursor(&connection, &document).await.is_none(),
        "the fixture published a head with no projection row"
    );

    let outcome = expect_ok(
        catch_up_collection(&connection, tenant.store.as_ref(), COLLECTION).await,
        "the enumeration",
    );
    assert_eq!(outcome.enumerated, 1, "one head, one ref read");
    assert_eq!(
        outcome.documents,
        vec![(
            document.clone(),
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 1), (document.clone(), 2)],
            },
        )],
        "a cursorless head is replayed from its root"
    );
    assert!(
        cursor(&connection, &document)
            .await
            .is_some_and(|cursor| cursor.version == 2 && cursor.index_ready),
        "the adoption left a ready cursor at the head"
    );
}

/// Window 4: external ref surgery. The cursor names a commit the head's chain does not carry, so
/// the next access refuses the document and writes nothing; repair is the explicit rebuild.
///
/// Two mutations this refuses. A repair that writes during the window changes the derived rows or
/// the authoritative snapshot. A rebuild that drops an authoritative table instead of only the
/// named derived set changes that same snapshot, so §5.3's exclusion is observed here rather than
/// inferred from the constant.
#[tokio::test]
async fn a_desync_refuses_and_an_explicit_rebuild_repairs_it() {
    let tenant = tenant().await;
    let connection = tenant.db.connection.clone();
    let document = document(COLLECTION, "spec.a");
    publish(&tenant.store, &document, 1, 1).await;
    expect_ok(
        catch_up(
            &connection,
            tenant.store.as_ref(),
            tenant.store.services(),
            &document,
        )
        .await,
        "project v1",
    );
    seed_authoritative(&connection).await;

    // Ref surgery: the cursor keeps the head's version and names a commit no chain carries.
    let foreign = "f".repeat(40);
    sqlx::query(
        "UPDATE projection_cursors SET projected_commit = ?1 WHERE collection = ?2 AND entry_id = ?3",
    )
    .bind(&foreign)
    .bind(COLLECTION)
    .bind("spec.a")
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the cursor rewritten");
    let derived_before = stored(&connection, &document).await.expect("projected");
    let authoritative_before = authoritative(&connection).await;
    assert!(
        authoritative_before.contains_key("write_intents"),
        "the authoritative snapshot is populated, so its equality below is evidence"
    );

    let outcome = with_writes_refused(&connection, async {
        expect_ok(
            catch_up(
                &connection,
                tenant.store.as_ref(),
                tenant.store.services(),
                &document,
            )
            .await,
            "the refusal",
        )
    })
    .await;
    let head_commit = derived_before.document.commit.clone();
    assert_eq!(
        outcome,
        CatchUpOutcome::Desync {
            cursor_commit: foreign.clone(),
            head_commit: Some(head_commit.clone()),
        },
        "the refusal names the document's two commits"
    );
    assert_eq!(
        stored(&connection, &document).await,
        Some(derived_before),
        "a desync refusal writes no derived row"
    );
    assert_eq!(
        cursor(&connection, &document)
            .await
            .map(|cursor| cursor.commit),
        Some(foreign.clone()),
        "a desync refusal never rewrites the cursor"
    );
    assert_eq!(
        authoritative(&connection).await,
        authoritative_before,
        "a desync refusal writes no authoritative row"
    );

    let rebuilt = expect_ok(
        rebuild::rebuild(&connection, tenant.store.as_ref()).await,
        "the rebuild",
    );
    assert_eq!(
        rebuilt.dropped,
        projection::DERIVED_SET.to_vec(),
        "every present derived name is dropped, and only those"
    );
    assert_eq!(
        cursor(&connection, &document)
            .await
            .map(|cursor| cursor.commit),
        Some(head_commit),
        "the rebuild's replay adopted the head, so the surgery left no cursor behind"
    );
    assert_eq!(
        authoritative(&connection).await,
        authoritative_before,
        "the rebuild left every authoritative table byte-identical"
    );
}

/// A rebuild reproduces identical section and index inputs per document at the same compiler
/// version, across a sampled set spanning two collections and a multi-version chain.
///
/// A replay that started at the head, or that left the index rows at an older version, answers a
/// different set here: the fixture's revisions differ in their section text and token positions.
#[tokio::test]
async fn a_rebuild_reproduces_the_section_and_index_inputs_of_a_sampled_set() {
    let tenant = tenant().await;
    let connection = tenant.db.connection.clone();
    let sampled = [
        document(COLLECTION, "spec.a"),
        document(COLLECTION, "spec.b"),
        document(SECOND_COLLECTION, "spec.c"),
    ];
    for document in &sampled {
        publish(&tenant.store, document, 1, 1).await;
    }
    publish(&tenant.store, &sampled[1], 2, 3).await;

    let outcome = expect_ok(
        catch_up_collection(&connection, tenant.store.as_ref(), COLLECTION).await,
        "project the first collection",
    );
    assert_eq!(outcome.enumerated, 2);
    let outcome = expect_ok(
        catch_up_collection(&connection, tenant.store.as_ref(), SECOND_COLLECTION).await,
        "project the second collection",
    );
    assert_eq!(outcome.enumerated, 1);
    let mut before = Vec::new();
    for document in &sampled {
        before.push(stored(&connection, document).await.expect("projected"));
    }
    assert!(
        before[1].document.version == 3 && before[2].document.version == 1,
        "the sample covers a three-version chain and a single-version document"
    );

    let rebuilt = expect_ok(
        rebuild::rebuild(&connection, tenant.store.as_ref()).await,
        "the rebuild",
    );
    assert_eq!(
        rebuilt
            .collections
            .iter()
            .map(|collection| (collection.enumerated, collection.documents.len()))
            .collect::<Vec<_>>(),
        vec![(1, 1), (2, 2)],
        "the replay enumerates both collections, in collection order"
    );
    // The replay starts at each document's root: the three-version chain advances all three
    // versions, which a head-only replay would answer as one.
    // `collections` is in collection order, so the alphabetical `mind_other` comes first.
    assert_eq!(
        rebuilt.collections[0].documents,
        vec![(
            sampled[2].clone(),
            CatchUpOutcome::Applied {
                advanced: vec![(sampled[2].clone(), 1)],
            },
        )],
        "every head is adopted from its own root"
    );
    assert_eq!(
        rebuilt.collections[1].documents,
        vec![
            (
                sampled[0].clone(),
                CatchUpOutcome::Applied {
                    advanced: vec![(sampled[0].clone(), 1)],
                },
            ),
            (
                sampled[1].clone(),
                CatchUpOutcome::Applied {
                    advanced: vec![
                        (sampled[1].clone(), 1),
                        (sampled[1].clone(), 2),
                        (sampled[1].clone(), 3),
                    ],
                },
            ),
        ],
        "the three-version chain advances all three versions, which a head-only replay would answer as one"
    );

    for (document, expected) in sampled.iter().zip(before) {
        assert_eq!(
            stored(&connection, document).await,
            Some(expected),
            "the rebuild reproduced {}/{}'s section and index inputs",
            document.collection,
            document.entry_id
        );
    }
}

/// Dropping the derived set leaves the authoritative tables byte-identical, on a database that
/// names the derived-views plan's table only when `0006` has run.
#[tokio::test]
async fn a_rebuild_leaves_every_authoritative_table_byte_identical() {
    let tenant = tenant().await;
    let connection = tenant.db.connection.clone();
    let document = document(COLLECTION, "spec.a");
    publish(&tenant.store, &document, 1, 2).await;
    expect_ok(
        catch_up(
            &connection,
            tenant.store.as_ref(),
            tenant.store.services(),
            &document,
        )
        .await,
        "project",
    );
    seed_authoritative(&connection).await;
    let before = authoritative(&connection).await;
    assert!(
        before.len() >= 3,
        "the fixture seeded every authoritative shape this schema holds: {before:?}"
    );

    let dropped = expect_ok(projection::drop_derived(&connection).await, "the drop");
    assert_eq!(
        dropped,
        projection::DERIVED_SET.to_vec(),
        "the drop named exactly the derived tables this database holds"
    );
    assert_eq!(
        authoritative(&connection).await,
        before,
        "the drop left every authoritative row byte-identical"
    );
    assert!(
        stored(&connection, &document).await.is_none(),
        "the derived rows are gone, so the equality above is the drop's own result"
    );
}

/// The rebuild's own operator path exists, and its outcome names every collection it replayed:
/// this is the shape the daemon's subcommand reads.
#[tokio::test]
async fn the_rebuild_outcome_names_every_collection_it_replayed() {
    let tenant = tenant().await;
    let connection = tenant.db.connection.clone();
    for document in [
        document(COLLECTION, "spec.a"),
        document(SECOND_COLLECTION, "spec.b"),
    ] {
        publish(&tenant.store, &document, 1, 1).await;
    }
    let outcome = expect_ok(
        rebuild::rebuild(&connection, tenant.store.as_ref()).await,
        "the rebuild",
    );
    assert_eq!(outcome.dropped, projection::DERIVED_SET.to_vec());
    assert_eq!(
        outcome
            .collections
            .iter()
            .map(|collection| (collection.enumerated, collection.documents.len()))
            .collect::<Vec<_>>(),
        vec![(1, 1), (1, 1)],
        "both collections, one head each"
    );
    assert!(
        tenant.authorities.tenant_names().is_ok(),
        "the tenant set stays readable across the rebuild"
    );
}

// ── The derived half of the rebuild: the findings come back and the decision still joins ──────

/// One fact owner anchored to the document's `rule` at `version`, as the evidence computation
/// reads it.
async fn insert_anchor(connection: &ConnectionHandle, entry_id: &str, version: u64) {
    let payload = serde_json::json!({
        "body": {"summary": "an anchored owner"},
        "canonical_name": "ke_a name",
        "entry_id": "ke_a",
        "entry_type": "claim",
        "extensions": {},
        "modules": {},
        "schema_version": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": &format!("docs/{entry_id}.md"),
            "extensions": {"mindcore": {"document_anchor": {
                "collection": COLLECTION,
                "entry_id": entry_id,
                "version": version,
                "section": "rule",
            }}},
        },
        "status": "confirmed",
    });
    sqlx::query(
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
         updated_at) VALUES (?, 'ke_a', 1, ?, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .bind(COLLECTION)
    .bind(payload.to_string())
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the owner row");
}

/// A whole-authority rebuild restores the derived half too: the drop empties `finding_evidence`
/// — the `cited_*` shapes with it — the replay restores the projection, and the evidence pass
/// recomputes the findings from the owners' own rows, so the review decision a human left joins
/// the recomputed key again, byte-identical.
///
/// Mutation: remove the evidence pass from `rebuild` and the findings stay empty after it.
#[tokio::test]
async fn a_full_rebuild_restores_the_findings_and_the_decision_still_joins() {
    let t = tenant().await;
    let doc = document(COLLECTION, "spec.a");
    // v2 rewrites `rule`'s body, so the seed's finding is the modified section at the v1 key.
    publish(&t.store, &doc, 1, 2).await;
    insert_anchor(&t.db.connection, "spec.a", 1).await;
    let records = expect_ok(
        mindcore_runtime::spoke::entry::evidence::retained(&t.store).await,
        "the retained records",
    );
    let seeded = expect_ok(
        mindcore_runtime::spoke::entry::evidence::rebuild(
            &t.db.connection,
            &t.store,
            &doc,
            &records,
        )
        .await,
        "the findings' first computation",
    );
    assert_eq!(
        seeded.items.len(),
        1,
        "the seed classified the anchored rule: {:?}",
        seeded.items
    );
    expect_ok(
        write_decision(
            &t.db.connection,
            &Decision {
                key: seeded.items[0].evidence.key.clone(),
                status: DecisionStatus::Accepted,
                reviewer: "peer.acme".to_string(),
                decided_at: "2026-12-01T10:00:00.000Z".to_string(),
                note: None,
            },
        )
        .await,
        "the review decision",
    );
    let decisions_before = rows_of(&t.db.connection, "finding_review_decisions")
        .await
        .expect("the decision table");

    expect_ok(
        rebuild::rebuild(&t.db.connection, &t.store).await,
        "the rebuild",
    );

    // The findings are back, on the same key, and the decision joins them as it was.
    let items = expect_ok(
        read_review_items(&t.db.connection, COLLECTION, "spec.a").await,
        "the rebuilt findings",
    );
    assert_eq!(items.len(), 1, "the seed's key recomputed: {items:?}");
    assert_eq!(
        items[0].evidence.key, seeded.items[0].evidence.key,
        "the recompute produced the same key"
    );
    assert_eq!(
        items[0].decision.as_ref().map(|decision| decision.status),
        Some(DecisionStatus::Accepted),
        "the decision joined the recomputed key"
    );
    let decisions_after = rows_of(&t.db.connection, "finding_review_decisions")
        .await
        .expect("the decision table");
    assert_eq!(
        decisions_after, decisions_before,
        "the decision is byte-identical across the rebuild"
    );
}

/// A rebuild whose evidence pass cannot classify an anchor **reports** the anchor on the outcome
/// (D25): the owner, the section it cites and the version — the names an operator works from.
///
/// The anchor here cites a section the document's compiled v1 does not carry, so the classification
/// has no fingerprint to admit it and the rebuild answers with the anchor named.
///
/// Mutation: drop the collection of `unclassifiable` in the evidence pass and the outcome's list
/// is empty while an anchor went unclassified.
#[tokio::test]
async fn a_rebuild_reports_the_anchors_it_cannot_classify() {
    let t = tenant().await;
    let doc = document(COLLECTION, "spec.a");
    publish(&t.store, &doc, 1, 1).await;
    // An owner anchored to a section the cited version does not carry: no shape can admit it.
    let payload = serde_json::json!({
        "body": {"summary": "an anchored owner"},
        "canonical_name": "ke_ghost name",
        "entry_id": "ke_ghost",
        "entry_type": "claim",
        "extensions": {},
        "modules": {},
        "schema_version": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": "docs/spec.a.md",
            "extensions": {"mindcore": {"document_anchor": {
                "collection": COLLECTION,
                "entry_id": "spec.a",
                "version": 1,
                "section": "ghost",
            }}},
        },
        "status": "confirmed",
    });
    sqlx::query(
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
         updated_at) VALUES (?, 'ke_ghost', 1, ?, '2026-12-01T00:00:00Z', \
         '2026-12-01T00:00:00Z')",
    )
    .bind(COLLECTION)
    .bind(payload.to_string())
    .execute(
        &mut *t
            .db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the owner row");

    let outcome = expect_ok(
        rebuild::rebuild(&t.db.connection, &t.store).await,
        "the rebuild",
    );

    assert_eq!(
        outcome.unclassifiable.len(),
        1,
        "{:?}",
        outcome.unclassifiable
    );
    assert_eq!(outcome.unclassifiable[0].section_id, "ghost");
    assert_eq!(outcome.unclassifiable[0].version, 1);
    assert_eq!(
        outcome.unclassifiable[0].owner_identity,
        serde_json::json!([COLLECTION, "ke_ghost"]),
        "the owner is named"
    );
}

/// A pending row names a **target**; a refresh uses it to recompute that target's bound
/// **sources**. So a target's debt is discharged when every source bound to it classified, never
/// by the target's own pass being clean — the two differ exactly when the source is what carries
/// the unclassifiable anchor.
///
/// Here `spec.target` classifies cleanly while `spec.source`, which declares a move into it,
/// carries an anchor no version can admit. The target's row must survive: clearing it would leave
/// that source's gap with nothing to retrigger it, because the next read finds the target
/// `Current`.
///
/// Driven through the real entry point, `rebuild::rebuild`, because the bug was a discharge list
/// built from the wrong set of documents.
///
/// Mutation: discharge by the replayed document's own classification, and the target's row is gone
/// after the rebuild.
#[tokio::test]
async fn a_rebuild_keeps_a_targets_obligation_while_a_bound_source_has_a_gap() {
    let t = tenant().await;
    let target = document(COLLECTION, "spec.target");
    let source = document(COLLECTION, "spec.source");
    publish(&t.store, &target, 1, 1).await;
    publish(&t.store, &source, 1, 1).await;
    // The source declares a move of its `alpha` into the target's `beta`.
    settled_move(&t, &source, &target).await;
    // A clean source bound to the same target, so the case cannot pass by "no source at all".
    let clean = document(COLLECTION, "spec.clean");
    publish(&t.store, &clean, 1, 1).await;
    settled_move(&t, &clean, &target).await;
    // `spec.source`'s owner anchors to a section no version carries: its pass reports a gap, the
    // target's own pass does not.
    let payload = serde_json::json!({
        "body": {"summary": "an anchored owner"},
        "canonical_name": "ke_ghost name",
        "entry_id": "ke_ghost",
        "entry_type": "claim",
        "extensions": {},
        "modules": {},
        "schema_version": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": "docs/spec.source.md",
            "extensions": {"mindcore": {"document_anchor": {
                "collection": COLLECTION,
                "entry_id": "spec.source",
                "version": 1,
                "section": "ghost",
            }}},
        },
        "status": "confirmed",
    });
    sqlx::query(
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
         updated_at) VALUES (?, 'ke_ghost', 1, ?, '2026-12-01T00:00:00Z', \
         '2026-12-01T00:00:00Z')",
    )
    .bind(COLLECTION)
    .bind(payload.to_string())
    .execute(
        &mut *t
            .db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the owner row");

    let outcome = expect_ok(
        rebuild::rebuild(&t.db.connection, &t.store).await,
        "the rebuild",
    );
    assert_eq!(
        outcome.unclassifiable.len(),
        1,
        "the rebuild reported the source's gap: {:?}",
        outcome.unclassifiable
    );
    assert_eq!(
        outcome.unclassifiable[0].owner_identity,
        serde_json::json!([COLLECTION, "ke_ghost"]),
        "the gap is the source's anchor"
    );

    let pending = expect_ok(
        projection::read_pending_refreshes(&t.db.connection).await,
        "the pending rows after the rebuild",
    );
    assert!(
        pending
            .iter()
            .any(|(collection, entry_id, _)| collection == COLLECTION && entry_id == "spec.target"),
        "the target whose bound source has a gap keeps its obligation: {pending:?}"
    );
    assert!(
        !pending
            .iter()
            .any(|(collection, entry_id, _)| collection == COLLECTION && entry_id == "spec.clean"),
        "the clean source's own advance was discharged: {pending:?}"
    );

    // And the retry the row exists for: a later read of the target drains it, and the source's
    // gap is reported again rather than silently dropped.
    let retry = catch_up(
        &t.db.connection,
        t.store.as_ref(),
        t.store.services(),
        &target,
    )
    .await;
    expect_ok(retry, "the retry's walk");
    let refreshed = mindcore_runtime::spoke::entry::evidence::refresh(
        &t.db.connection,
        t.store.as_ref(),
        &[],
        |document, version| {
            let connection = t.db.connection.clone();
            let document = document.clone();
            async move {
                mindcore_runtime::spoke::entry::evidence::projected_shape(
                    &connection,
                    &document,
                    version,
                )
                .await
            }
        },
    )
    .await;
    let rebuilt = expect_ok(refreshed, "the retry's refresh");
    assert!(
        rebuilt
            .iter()
            .flat_map(|source| source.unclassifiable.iter())
            .any(|anchor| anchor.owner_identity == serde_json::json!([COLLECTION, "ke_ghost"])),
        "the retry reports the source's gap again"
    );
    assert!(
        expect_ok(
            projection::read_pending_refreshes(&t.db.connection).await,
            "the pending rows after the retry",
        )
        .iter()
        .any(|(collection, entry_id, _)| collection == COLLECTION && entry_id == "spec.target"),
        "a gap leaves the target's row owed, exactly as before the rebuild"
    );
}

/// One settled move of `source`'s `alpha` into `target`'s `beta`, the way the store's own path
/// settles a declaration: record, deciding batch, settlement pass.
async fn settled_move(t: &Tenant, source: &DocumentRef, target: &DocumentRef) {
    use mindcore_spi::knowledge::{LineageBinding, LineageKind, LineageRecord};

    // One operation id per source: the record's ref is keyed by it, so a second source needs its
    // own.
    let operation = format!("op-rebuild-{}", source.entry_id);
    let record = LineageRecord {
        operation_id: operation.clone(),
        bindings: vec![LineageBinding {
            document: source.clone(),
            from_section: "alpha".to_string(),
            to_section: "beta".to_string(),
            kind: LineageKind::Move,
            target: Some(target.clone()),
        }],
    };
    t.store
        .write_lineage(&record)
        .await
        .expect("the lineage record");
    let attempt = t.store.begin_attempt().await.expect("an attempt");
    // A batch needs a target to advance; advance one per operation so a second settlement is not
    // a second create.
    let elsewhere = document(COLLECTION, &format!("elsewhere-{}", source.entry_id));
    let base = t
        .store
        .head(&elsewhere)
        .await
        .expect("the head")
        .map(|head| head.version);
    let staged = t
        .store
        .stage(StageRequest {
            document: &elsewhere,
            path: &format!("docs/{}.md", elsewhere.entry_id),
            bytes: &bytes(&elsewhere.entry_id, "1"),
            expected_base: base,
            attempt: &attempt,
        })
        .await
        .expect("the staged batch target");
    t.store
        .publish_batch(
            &operation,
            &attempt,
            std::slice::from_ref(&staged),
            Some(&record),
            false,
        )
        .await
        .expect("the deciding batch");
    t.store.settle_pending().expect("the settlement pass");
}

/// An orphan cursor row names a document whose head is gone. A writable collection read must
/// refuse it as `projection_desync`, matching the read-only check, and write nothing.
#[tokio::test]
async fn an_orphan_cursor_refuses_with_projection_desync_without_writes() {
    let tenant = tenant().await;
    let connection = tenant.db.connection.clone();
    let orphan_commit = "e".repeat(40);
    sqlx::query(
        "INSERT INTO projection_cursors (collection, entry_id, projected_version, \
         projected_commit, compiler_version, index_ready) VALUES (?1, ?2, 1, ?3, ?4, 1)",
    )
    .bind(COLLECTION)
    .bind("spec.orphan")
    .bind(&orphan_commit)
    .bind(mindcore_runtime::knowledge::VERSION)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the orphan cursor row");

    let result = with_writes_refused(&connection, async {
        MindKnowledgePort::ensure_collection(&connection, tenant.store.as_ref(), COLLECTION).await
    })
    .await;
    match result {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::InternalError,
                "wrong reject code: {reject:?}"
            );
            assert_eq!(
                reject
                    .details
                    .as_ref()
                    .and_then(|details| details.get("reason"))
                    .and_then(|value| value.as_str()),
                Some("projection_desync"),
                "wrong details.reason: {reject:?}"
            );
        }
        SpokeResult::Ok(_) => panic!("an orphan cursor must refuse the collection read"),
    }
}
