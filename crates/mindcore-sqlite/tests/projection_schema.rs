//! Migration 0005 and the projection statement layer over it: the seven derived tables, the
//! cursor fence, the replacement of one document's set, and the rebuild's drop by name.
//!
//! The drop cases build the durable state they judge — a database holding only some of the named
//! tables, and an authoritative row beneath a rebuild — instead of injecting a fault
//! (`projection-engine.md` §6).

use sqlx::{Row, SqlitePool};
use tempfile::TempDir;

use mindcore_sqlite::projection::{
    drop_derived, read_document, replace_document, CursorFence, DocumentIndexRow, DocumentRow,
    ProjectionRows, SectionRow, VectorRow, DERIVED_SET,
};
use mindcore_sqlite::MindStore;
use spoke_operations::SpokeResult;

const DIGEST: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const COMMIT_1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const COMPILER: &str = "canonical-knowledge/2";

async fn store(temp: &TempDir, name: &str) -> MindStore {
    MindStore::open(&temp.path().join(name))
        .await
        .expect("a migrated store")
}

async fn columns_of(pool: &SqlitePool, table: &str) -> Vec<String> {
    let rows = sqlx::query("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
        .bind(table)
        .fetch_all(pool)
        .await
        .expect("read the table's columns");
    rows.iter().map(|row| row.get::<String, _>(0)).collect()
}

fn projection(version: u64, commit: &str) -> ProjectionRows {
    ProjectionRows {
        document: DocumentRow {
            collection: "c1".to_string(),
            entry_id: "spec.a".to_string(),
            path: "spec/a.md".to_string(),
            version,
            commit: commit.to_string(),
            compiler: COMPILER.to_string(),
            span_digest: "22222222222222222222222222222222".to_string(),
        },
        sections: vec![SectionRow {
            section_id: "intro".to_string(),
            kind: "definition".to_string(),
            byte_start: 10,
            byte_end: 40,
            title: "Intro".to_string(),
            span_digest: "33333333333333333333333333333333".to_string(),
            fingerprint: "44444444444444444444444444444444".to_string(),
        }],
        document_index: Some(DocumentIndexRow {
            title: "Spec A".to_string(),
            summary: "the a document".to_string(),
            tokens: r#"{"a":[0],"spec":[1]}"#.to_string(),
        }),
        section_index: vec![],
        vectors: vec![VectorRow {
            section_id: "intro".to_string(),
            provider: "p".to_string(),
            model: "m".to_string(),
            model_version: "1".to_string(),
            dimensions: 2,
            embedding: 1.5f32
                .to_le_bytes()
                .iter()
                .chain(2.5f32.to_le_bytes().iter())
                .copied()
                .collect(),
        }],
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: rejected with {reject:?}"),
    }
}

#[tokio::test]
async fn the_seven_derived_tables_carry_the_declared_columns() {
    let temp = TempDir::new().expect("temporary root");
    let pool = store(&temp, "shape").await.pool();

    let expected = [
        (
            "documents",
            vec![
                "collection",
                "entry_id",
                "path",
                "version",
                "commit_sha",
                "compiler",
                "section_count",
                "span_digest",
            ],
        ),
        (
            "sections",
            vec![
                "collection",
                "entry_id",
                "section_id",
                "kind",
                "byte_start",
                "byte_end",
                "title",
                "span_digest",
                "fingerprint",
            ],
        ),
        (
            "document_index",
            vec!["collection", "entry_id", "title", "summary", "tokens"],
        ),
        (
            "section_index",
            vec!["collection", "entry_id", "section_id", "text", "tokens"],
        ),
        (
            "vectors",
            vec![
                "collection",
                "entry_id",
                "section_id",
                "provider",
                "model",
                "model_version",
                "dimensions",
                "embedding",
            ],
        ),
        (
            "projection_cursors",
            vec![
                "collection",
                "entry_id",
                "projected_version",
                "projected_commit",
                "compiler_version",
                "index_ready",
            ],
        ),
        ("projection_meta", vec!["key", "value", "updated_at"]),
    ];
    for (table, columns) in expected {
        assert_eq!(
            columns_of(&pool, table).await,
            columns,
            "{table} columns in declared order"
        );
    }

    // The fence index spec §7 requires, and the primary-key prefix every section-level table
    // already serves as `(collection, entry_id)`.
    let indexed: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'projection_cursors'",
    )
    .fetch_all(&pool)
    .await
    .expect("read the cursor indexes")
    .iter()
    .map(|row| row.get::<String, _>(0))
    .collect();
    assert!(
        indexed
            .iter()
            .any(|name| name == "idx_projection_cursors_fence"),
        "the fence index exists: {indexed:?}"
    );
}

#[tokio::test]
async fn the_derived_set_names_the_seven_core_tables_and_no_authority() {
    for table in [
        "documents",
        "sections",
        "document_index",
        "section_index",
        "vectors",
        "projection_cursors",
        "projection_meta",
    ] {
        assert!(DERIVED_SET.contains(&table), "{table} is in DERIVED_SET");
    }
    for authority in [
        "finding_review_decisions",
        "write_intents",
        "knowledge_claims",
        "knowledge_entries",
        "cognition_records",
    ] {
        assert!(
            !DERIVED_SET.contains(&authority),
            "{authority} must never be droppable by a rebuild"
        );
    }
}

#[tokio::test]
async fn the_fence_holds_once_and_the_second_call_writes_nothing() {
    let temp = TempDir::new().expect("temporary root");
    let pool = store(&temp, "fence").await.pool();

    let first = projection(1, COMMIT_1);
    assert!(
        expect_ok(replace_document(&pool, None, &first).await, "first apply"),
        "the first projection of a document admits its cursor"
    );

    let predecessor = CursorFence {
        version: 1,
        commit: COMMIT_1.to_string(),
        compiler: COMPILER.to_string(),
    };
    let second = projection(2, COMMIT_2);
    assert!(
        expect_ok(
            replace_document(&pool, Some(&predecessor), &second).await,
            "second apply"
        ),
        "the fence holds against the exact predecessor triple"
    );

    // The same predecessor is now stale: the cursor reads version 2, so the update matches nothing.
    let third = projection(3, COMMIT_1);
    assert!(
        !expect_ok(
            replace_document(&pool, Some(&predecessor), &third).await,
            "lost fence"
        ),
        "a second call against the same predecessor reports no change"
    );

    let stored = expect_ok(read_document(&pool, "c1", "spec.a").await, "read")
        .expect("the document is projected");
    assert_eq!(stored.document.version, 2, "the lost fence wrote no row");
    assert_eq!(stored.document.commit, COMMIT_2);
    assert_eq!(
        stored.cursor.expect("a cursor").fence(),
        CursorFence {
            version: 2,
            commit: COMMIT_2.to_string(),
            compiler: COMPILER.to_string(),
        },
        "the lost fence left the cursor on the winner's triple"
    );
}

#[tokio::test]
async fn replace_document_replaces_rather_than_accumulates() {
    let temp = TempDir::new().expect("temporary root");
    let pool = store(&temp, "replace").await.pool();

    let first = projection(1, COMMIT_1);
    expect_ok(replace_document(&pool, None, &first).await, "first apply");

    let mut second = projection(2, COMMIT_2);
    second.sections[0].section_id = "body".to_string();
    second.document_index = None;
    second.vectors.clear();
    let predecessor = CursorFence {
        version: 1,
        commit: COMMIT_1.to_string(),
        compiler: COMPILER.to_string(),
    };
    expect_ok(
        replace_document(&pool, Some(&predecessor), &second).await,
        "second apply",
    );

    let stored = expect_ok(read_document(&pool, "c1", "spec.a").await, "read")
        .expect("the document is projected");
    assert_eq!(
        stored
            .sections
            .iter()
            .map(|section| section.section_id.as_str())
            .collect::<Vec<_>>(),
        vec!["body"],
        "the dropped section left no row behind"
    );
    assert!(
        stored.document_index.is_none(),
        "the absent index was cleared"
    );
    assert!(stored.vectors.is_empty(), "the cleared vector left no row");
    assert!(stored.cursor.expect("a cursor").index_ready);
}

#[tokio::test]
async fn dropping_the_derived_set_leaves_authoritative_rows_untouched() {
    let temp = TempDir::new().expect("temporary root");
    let pool = store(&temp, "drop").await.pool();

    // An authoritative row of each shape a rebuild must never reach: a claim, a write intent and
    // an entry's own record.
    for statement in [
        "INSERT INTO knowledge_claims (collection, entry_id, state, created_at, updated_at) \
         VALUES ('c1', 'spec.a', 'published', 'now', 'now')",
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
         updated_at) VALUES ('c1', 'spec.a', 1, '{}', 'now', 'now')",
    ] {
        sqlx::query(statement)
            .execute(&pool)
            .await
            .expect("seed an authoritative row");
    }
    sqlx::query(
        "INSERT INTO write_intents (principal_id, request_id, session_id, request_digest, tool, \
         compiler, targets, dependencies, state, lease_expires_at, created_at, updated_at) \
         VALUES ('p1', 'r1', 's1', ?1, 'knowledge-port', ?2, ?3, '[]', 'staging', 'now', 'now', \
         'now')",
    )
    .bind(DIGEST)
    .bind(COMPILER)
    .bind(r#"[{"collection":"c1","entry_id":"spec.a"}]"#)
    .execute(&pool)
    .await
    .expect("seed a write intent");

    expect_ok(
        replace_document(&pool, None, &projection(1, COMMIT_1)).await,
        "project",
    );

    let dropped = expect_ok(drop_derived(&pool).await, "drop");
    assert_eq!(
        dropped.len(),
        DERIVED_SET.len(),
        "every present name dropped"
    );

    let survivors: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM knowledge_claims) + \
                (SELECT COUNT(*) FROM write_intents) + \
                (SELECT COUNT(*) FROM knowledge_entries)",
    )
    .fetch_one(&pool)
    .await
    .expect("count the authoritative rows");
    assert_eq!(survivors, 3, "the rebuild left every authoritative row");

    assert!(
        expect_ok(read_document(&pool, "c1", "spec.a").await, "read").is_none(),
        "the derived rows are gone"
    );
}

#[tokio::test]
async fn dropping_a_set_the_database_only_partly_holds_succeeds() {
    // A database holding two of the named tables and nothing else: the shape a tenant that has
    // `0005` but not a later migration presents (compass D17).
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("an in-memory database");
    for statement in [
        "CREATE TABLE documents (collection TEXT, entry_id TEXT)",
        "CREATE TABLE sections (collection TEXT, entry_id TEXT)",
        "CREATE TABLE authoritative (id INTEGER PRIMARY KEY)",
        "INSERT INTO documents VALUES ('c1', 'spec.a')",
        "INSERT INTO authoritative VALUES (1)",
    ] {
        sqlx::query(statement)
            .execute(&pool)
            .await
            .expect("build the partial database");
    }

    let dropped = expect_ok(drop_derived(&pool).await, "drop a partial set");
    assert_eq!(
        dropped,
        vec!["documents".to_string(), "sections".to_string()],
        "only the names this database holds are dropped"
    );
    let authoritative: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM authoritative")
        .fetch_one(&pool)
        .await
        .expect("count the authoritative rows");
    assert_eq!(authoritative, 1, "an unknown table is never touched");
}
