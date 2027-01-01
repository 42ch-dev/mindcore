//! Track 1A CP-1: internal keyset knowledge enumeration past the served bound (AC-1) and
//! multi-identity vector cleanup on supersede/revoke (AC-2).

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::time::Duration;

use mindcore_spi::EmbeddingIdentity;
use mindcore_sqlite::vectors::{delete_knowledge_entry_vectors, upsert_knowledge_vector};
use mindcore_sqlite::{
    list_entries_in, list_entries_page_internal, revoke_entry_in, supersede_entry_in, write_entry,
    InternalKnowledgePage, MindStore, SERVED_KNOWLEDGE_LIST_LIMIT,
};
use serde_json::{json, Value};
use spoke_operations::{SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::KnowledgeEntry;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, SqliteConnection};
use tempfile::TempDir;

async fn open_connection(dir: &TempDir, label: &str) -> SqliteConnection {
    let path = dir.path().join(format!("{label}.db"));
    let store = MindStore::open(&path).await.expect("open store");
    store.close().await;
    SqliteConnectOptions::new()
        .filename(&path)
        .busy_timeout(Duration::from_secs(5))
        .connect()
        .await
        .expect("open the test's connection")
}

fn entry_with(entry_id: &str, summary: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: Some(summary.to_string()),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: KnowledgeEntryCanonicalName::try_from(format!("{entry_id} name"))
            .expect("non-empty canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_string(),
        entry_type: "location".to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: None,
        schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": {"mindcore": {}},
            }))
            .expect("a valid Fact source anchor"),
        ),
        status: "confirmed".to_string(),
        updated_at: None,
    }
}

fn identity(model: &str, dim: usize) -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: "p".to_string(),
        model_id: model.to_string(),
        model_version: "1".to_string(),
        dim,
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: unexpectedly rejected with {reject:?}"),
    }
}

/// Pages through the internal keyset reader until `next_cursor` is `None`, returning the
/// enumerated entry ids in visit order and the number of pages read.
async fn page_all(
    connection: &mut SqliteConnection,
    collection: &str,
    limit: usize,
) -> (Vec<String>, usize) {
    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin page transaction");
    let mut cursor: Option<String> = None;
    let mut ids = Vec::new();
    let mut pages = 0;
    loop {
        let page = expect_ok(
            list_entries_page_internal(&mut tx, collection, cursor.as_deref(), limit).await,
            "paginate live entries",
        );
        let InternalKnowledgePage {
            entries,
            next_cursor,
        } = page;
        let returned = entries.len();
        ids.extend(entries.into_iter().map(|entry| entry.entry_id));
        pages += 1;
        match next_cursor {
            Some(next) => {
                let last = ids
                    .last()
                    .expect("a next cursor follows at least one returned entry");
                assert!(
                    returned > 0 && next == *last,
                    "the next cursor names the last returned entry ({next:?} vs {last:?})"
                );
                cursor = Some(next);
            }
            None => break,
        }
    }
    tx.commit().await.expect("commit page transaction");
    (ids, pages)
}

async fn vector_count(connection: &mut SqliteConnection, collection: &str, entry_id: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM knowledge_vectors WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(connection)
    .await
    .expect("count knowledge vectors")
}

/// The internal keyset reader enumerates 513 live non-spec entries (with a `spec` metadata
/// row present) without `COLLECTION_OVER_CAPACITY`, refuses out-of-range limits, while the
/// served list keeps its 512-row refusal.
#[tokio::test]
async fn internal_keyset_reader_enumerates_past_the_served_bound() {
    let dir = TempDir::new().expect("temp dir");
    let mut connection = open_connection(&dir, "cp1_over_bound").await;
    let collection = "wren";
    let live = SERVED_KNOWLEDGE_LIST_LIMIT + 1;

    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin seed");
    for index in 0..live {
        expect_ok(
            write_entry(
                &mut tx,
                collection,
                entry_with(&format!("ke_{index:04}"), "seeded"),
                None,
            )
            .await,
            "seed a live entry",
        );
    }
    let mut spec = entry_with("ke_spec", "document metadata");
    spec.entry_type = "spec".to_string();
    spec.source_anchor = None;
    expect_ok(
        write_entry(&mut tx, collection, spec, None).await,
        "seed a spec metadata row",
    );
    tx.commit().await.expect("commit seed");

    let (ids, pages) = page_all(&mut connection, collection, 200).await;
    let expected: Vec<String> = (0..live).map(|index| format!("ke_{index:04}")).collect();
    assert_eq!(
        ids, expected,
        "every live non-spec entry is enumerated once in ascending entry_id order"
    );
    assert_eq!(pages, 3, "513 entries at page size 200 span three pages");

    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin limits");
    for limit in [0, SERVED_KNOWLEDGE_LIST_LIMIT + 1] {
        let reject = match list_entries_page_internal(&mut tx, collection, None, limit).await {
            SpokeResult::Ok(page) => panic!(
                "limit {limit} must be refused, not served with {} entries",
                page.entries.len()
            ),
            SpokeResult::Reject(reject) => reject,
        };
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "limit {limit}");
    }
    match list_entries_in(&mut tx, collection).await {
        SpokeResult::Ok(entries) => panic!(
            "a live set one row past the served bound must refuse the list, not serve {} entries",
            entries.len()
        ),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
            let details = reject
                .details
                .as_ref()
                .expect("the over-bound refusal carries its class");
            assert_eq!(
                details.get("reason").and_then(Value::as_str),
                Some("COLLECTION_OVER_CAPACITY"),
                "the served list keeps its over-capacity refusal: {reject:?}"
            );
            assert_eq!(
                details.get("limit"),
                Some(&Value::from(SERVED_KNOWLEDGE_LIST_LIMIT)),
                "the refusal names the bound it crossed: {reject:?}"
            );
        }
    }
    tx.rollback().await.expect("rollback read transaction");
}

/// At 511 and 512 live entries both the internal keyset reader and the served list enumerate
/// the whole collection.
#[tokio::test]
async fn internal_and_served_lists_cover_exact_bound_sizes() {
    let dir = TempDir::new().expect("temp dir");
    let mut connection = open_connection(&dir, "cp1_exact_bounds").await;

    for live in [SERVED_KNOWLEDGE_LIST_LIMIT - 1, SERVED_KNOWLEDGE_LIST_LIMIT] {
        let collection = format!("c{live}");
        let mut tx = connection
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin seed");
        for index in 0..live {
            expect_ok(
                write_entry(
                    &mut tx,
                    &collection,
                    entry_with(&format!("ke_{index:04}"), "seeded"),
                    None,
                )
                .await,
                "seed a live entry",
            );
        }
        tx.commit().await.expect("commit seed");

        let expected: Vec<String> = (0..live).map(|index| format!("ke_{index:04}")).collect();
        let (ids, _) = page_all(&mut connection, &collection, 200).await;
        assert_eq!(
            ids, expected,
            "{live} live entries enumerate fully through the internal reader"
        );

        let mut tx = connection.begin().await.expect("begin read");
        let served = expect_ok(
            list_entries_in(&mut tx, &collection).await,
            "served list at the bound",
        );
        let served_ids: Vec<String> = served.into_iter().map(|entry| entry.entry_id).collect();
        assert_eq!(
            served_ids, expected,
            "{live} live entries are served at the bound"
        );
        tx.commit().await.expect("commit read");
    }
}

/// Supersede and revoke clear `knowledge_vectors` for the retired entry across every
/// embedding identity in the same transaction, leaving other entries, other collections and
/// the canonical `knowledge_entries` rows intact.
#[tokio::test]
async fn supersede_and_revoke_clear_vectors_across_identities() {
    let dir = TempDir::new().expect("temp dir");
    let mut connection = open_connection(&dir, "cp1_vectors").await;

    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin seed");
    for entry_id in ["ke_source", "ke_target", "ke_other"] {
        expect_ok(
            write_entry(&mut tx, "wren", entry_with(entry_id, entry_id), None).await,
            "seed the wren collection",
        );
    }
    expect_ok(
        write_entry(
            &mut tx,
            "studio",
            entry_with("ke_source", "elsewhere"),
            None,
        )
        .await,
        "seed the studio collection",
    );

    let active = identity("m", 2);
    let other = identity("other", 2);
    let seeded = [
        ("wren", "ke_source", [1.0f32, 0.0f32]),
        ("wren", "ke_target", [0.0f32, 1.0f32]),
        ("wren", "ke_other", [0.5f32, 0.5f32]),
        ("studio", "ke_source", [1.0f32, 1.0f32]),
    ];
    for (collection, entry_id, vector) in seeded {
        for identity in [&active, &other] {
            expect_ok(
                upsert_knowledge_vector(&mut *tx, collection, entry_id, 1, identity, &vector).await,
                "seed a knowledge vector",
            );
        }
    }
    assert_eq!(vector_count(&mut tx, "wren", "ke_source").await, 2);
    assert_eq!(vector_count(&mut tx, "wren", "ke_target").await, 2);
    assert_eq!(vector_count(&mut tx, "wren", "ke_other").await, 2);
    assert_eq!(vector_count(&mut tx, "studio", "ke_source").await, 2);

    let superseded = expect_ok(
        supersede_entry_in(&mut tx, "wren", "ke_source", 1, "ke_target").await,
        "supersede ke_source",
    );
    assert_eq!(superseded, 2, "supersede advances the source revision");
    assert_eq!(
        vector_count(&mut tx, "wren", "ke_source").await,
        0,
        "supersede clears every identity's vectors for the retired entry"
    );
    assert_eq!(vector_count(&mut tx, "wren", "ke_target").await, 2);
    assert_eq!(vector_count(&mut tx, "wren", "ke_other").await, 2);
    assert_eq!(vector_count(&mut tx, "studio", "ke_source").await, 2);
    let marker: Option<String> = sqlx::query_scalar(
        "SELECT superseded_by FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id = 'ke_source'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("read the superseded marker");
    assert_eq!(marker.as_deref(), Some("ke_target"));
    let canonical: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id = 'ke_source'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("count the canonical entry row");
    assert_eq!(canonical, 1, "the canonical history row survives supersede");

    let revoked = expect_ok(
        revoke_entry_in(&mut tx, "wren", "ke_other", None).await,
        "revoke ke_other",
    );
    assert_eq!(revoked, 2, "revoke advances the entry revision");
    assert_eq!(
        vector_count(&mut tx, "wren", "ke_other").await,
        0,
        "revoke clears every identity's vectors for the withdrawn entry"
    );
    assert_eq!(vector_count(&mut tx, "wren", "ke_target").await, 2);
    assert_eq!(vector_count(&mut tx, "studio", "ke_source").await, 2);
    let revoked_at: Option<String> = sqlx::query_scalar(
        "SELECT revoked_at FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id = 'ke_other'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("read the revoked marker");
    assert!(revoked_at.is_some(), "revoked_at is stored on the row");

    let deleted = expect_ok(
        delete_knowledge_entry_vectors(&mut *tx, "wren", "ke_target").await,
        "delete ke_target vectors directly",
    );
    assert_eq!(
        deleted, 2,
        "the helper removes both identities for the entry"
    );
    assert_eq!(vector_count(&mut tx, "wren", "ke_target").await, 0);
    assert_eq!(
        vector_count(&mut tx, "studio", "ke_source").await,
        2,
        "the same entry id in another collection keeps its vectors"
    );
    tx.commit().await.expect("commit the vector lifecycle");
}

/// Supersede and revoke delete vectors and update the canonical row inside the caller's
/// single transaction: rolling the transaction back restores both the vectors and the
/// `superseded_by` / `revoked_at` markers.
#[tokio::test]
async fn supersede_and_revoke_delete_vectors_inside_the_caller_transaction() {
    let dir = TempDir::new().expect("temp dir");
    let mut connection = open_connection(&dir, "cp1_tx_rollback").await;

    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin seed");
    for entry_id in ["ke_source", "ke_target", "ke_other"] {
        expect_ok(
            write_entry(&mut tx, "wren", entry_with(entry_id, entry_id), None).await,
            "seed the wren collection",
        );
    }
    let active = identity("m", 2);
    let other = identity("other", 2);
    let seeded = [
        ("ke_source", [1.0f32, 0.0f32]),
        ("ke_target", [0.0f32, 1.0f32]),
        ("ke_other", [0.5f32, 0.5f32]),
    ];
    for (entry_id, vector) in seeded {
        for identity in [&active, &other] {
            expect_ok(
                upsert_knowledge_vector(&mut *tx, "wren", entry_id, 1, identity, &vector).await,
                "seed a knowledge vector",
            );
        }
    }
    tx.commit().await.expect("commit seed");
    for entry_id in ["ke_source", "ke_target", "ke_other"] {
        assert_eq!(vector_count(&mut connection, "wren", entry_id).await, 2);
    }

    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin supersede");
    let superseded = expect_ok(
        supersede_entry_in(&mut tx, "wren", "ke_source", 1, "ke_target").await,
        "supersede ke_source",
    );
    assert_eq!(superseded, 2);
    assert_eq!(
        vector_count(&mut tx, "wren", "ke_source").await,
        0,
        "supersede clears vectors inside the uncommitted transaction"
    );
    let marker: Option<String> = sqlx::query_scalar(
        "SELECT superseded_by FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id = 'ke_source'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("read the superseded marker");
    assert_eq!(
        marker.as_deref(),
        Some("ke_target"),
        "supersede writes the canonical marker inside the uncommitted transaction"
    );
    tx.rollback()
        .await
        .expect("rollback the supersede transaction");
    assert_eq!(
        vector_count(&mut connection, "wren", "ke_source").await,
        2,
        "rollback restores the vectors supersede deleted"
    );
    let marker: Option<String> = sqlx::query_scalar(
        "SELECT superseded_by FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id = 'ke_source'",
    )
    .fetch_one(&mut connection)
    .await
    .expect("read the rolled-back superseded marker");
    assert_eq!(marker, None, "rollback restores superseded_by to NULL");

    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin revoke");
    let revoked = expect_ok(
        revoke_entry_in(&mut tx, "wren", "ke_other", None).await,
        "revoke ke_other",
    );
    assert_eq!(revoked, 2);
    assert_eq!(
        vector_count(&mut tx, "wren", "ke_other").await,
        0,
        "revoke clears vectors inside the uncommitted transaction"
    );
    let revoked_at: Option<String> = sqlx::query_scalar(
        "SELECT revoked_at FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id = 'ke_other'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("read the revoked marker");
    assert!(
        revoked_at.is_some(),
        "revoke stamps revoked_at inside the uncommitted transaction"
    );
    tx.rollback()
        .await
        .expect("rollback the revoke transaction");
    assert_eq!(
        vector_count(&mut connection, "wren", "ke_other").await,
        2,
        "rollback restores the vectors revoke deleted"
    );
    let revoked_at: Option<String> = sqlx::query_scalar(
        "SELECT revoked_at FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id = 'ke_other'",
    )
    .fetch_one(&mut connection)
    .await
    .expect("read the rolled-back revoked marker");
    assert_eq!(revoked_at, None, "rollback restores revoked_at to NULL");
}
