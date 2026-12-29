//! Migration 0005 and the projection statement layer over it: the seven derived tables, the
//! cursor fence, the replacement of one document's set, and the rebuild's drop by name.
//!
//! The drop cases build the durable state they judge — a database holding only some of the named
//! tables, and an authoritative row beneath a rebuild — instead of injecting a fault
//! (`projection-engine.md` §6).

use sqlx::{AssertSqlSafe, Row};
use tempfile::TempDir;

use mindcore_sqlite::projection::{
    drop_derived, read_cursor, read_document, replace_document, Cursor, CursorFence,
    DocumentIndexRow, DocumentRow, ProjectionRows, SectionIndexRow, SectionRow, VectorRow,
    DERIVED_SET,
};
use mindcore_sqlite::{ConnectionHandle, ConnectionLease, MindStore};
use spoke_operations::SpokeResult;

const DIGEST: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const COMMIT_1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const COMPILER: &str = "canonical-knowledge/2";

/// Holds a handle's connection for one fixture statement.
async fn hold(connection: &ConnectionHandle) -> ConnectionLease {
    connection.acquire().await.expect("the store's connection")
}

async fn store(temp: &TempDir, name: &str) -> MindStore {
    MindStore::open(&temp.path().join(name))
        .await
        .expect("a migrated store")
}

async fn columns_of(connection: &ConnectionHandle, table: &str) -> Vec<String> {
    let mut lease = hold(connection).await;
    let rows = sqlx::query("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
        .bind(table)
        .fetch_all(&mut *lease)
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
            section_id: format!("s{version}"),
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
            kind: None,
            tags: Vec::new(),
            byte_size: 0,
        }),
        section_index: vec![SectionIndexRow {
            section_id: format!("s{version}"),
            text: "the intro".to_string(),
            tokens: r#"{"intro":[0],"the":[1]}"#.to_string(),
        }],
        vectors: vec![VectorRow {
            section_id: format!("s{version}"),
            section_fingerprint: "44444444444444444444444444444444".to_string(),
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
    let connection = store(&temp, "shape").await.connection();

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
            vec![
                "collection",
                "entry_id",
                "title",
                "summary",
                "tokens",
                "kind",
                "tags",
                "byte_size",
            ],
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
                "section_fingerprint",
                "identity_hash",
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
                "rebuild_seq",
            ],
        ),
        ("projection_meta", vec!["key", "value", "updated_at"]),
    ];
    for (table, columns) in expected {
        assert_eq!(
            columns_of(&connection, table).await,
            columns,
            "{table} columns in declared order"
        );
    }

    // The fence index spec §7 requires, and the primary-key prefix every section-level table
    // already serves as `(collection, entry_id)`.
    let indexed: Vec<String> = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'projection_cursors'",
    )
    .fetch_all(&mut *hold(&connection).await)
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
    let fence_columns: Vec<String> = sqlx::query(
        "SELECT name FROM pragma_index_info('idx_projection_cursors_fence') ORDER BY seqno",
    )
    .fetch_all(&mut *hold(&connection).await)
    .await
    .expect("read the fence index's columns")
    .iter()
    .map(|row| row.get::<String, _>(0))
    .collect();
    assert_eq!(
        fence_columns,
        vec![
            "projected_version".to_string(),
            "projected_commit".to_string()
        ],
        "the index covers the fence's version and commit, in that order"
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
    let connection = store(&temp, "fence").await.connection();

    let first = projection(1, COMMIT_1);
    assert!(
        expect_ok(
            replace_document(&connection, None, &first).await,
            "first apply"
        ),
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
            replace_document(&connection, Some(&predecessor), &second).await,
            "second apply"
        ),
        "the fence holds against the exact predecessor triple"
    );

    // The same predecessor is now stale: the cursor reads version 2, so the update matches nothing.
    let third = projection(3, COMMIT_1);
    assert!(
        !expect_ok(
            replace_document(&connection, Some(&predecessor), &third).await,
            "lost fence"
        ),
        "a second call against the same predecessor reports no change"
    );

    let stored = expect_ok(read_document(&connection, "c1", "spec.a").await, "read")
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

    // Every member of the triple is compared: a fence that differed only in its commit, or only in
    // its compiler, must lose too. Each carries a version the cursor already reads and a document
    // the step would otherwise overwrite, so only the compared member can refuse it.
    let cases = [
        (
            "a same-version different-commit predecessor",
            CursorFence {
                version: 2,
                commit: COMMIT_1.to_string(),
                compiler: COMPILER.to_string(),
            },
        ),
        (
            "a same-version same-commit different-compiler predecessor",
            CursorFence {
                version: 2,
                commit: COMMIT_2.to_string(),
                compiler: "canonical-knowledge/1".to_string(),
            },
        ),
    ];
    for (label, stale) in cases {
        let mut overwrite = projection(9, COMMIT_1);
        overwrite.sections[0].section_id = "overwrote".to_string();
        assert!(
            !expect_ok(
                replace_document(&connection, Some(&stale), &overwrite).await,
                label
            ),
            "{label} must not hold the fence"
        );
        let unchanged = expect_ok(read_document(&connection, "c1", "spec.a").await, "read")
            .expect("the document is still projected");
        assert_eq!(
            unchanged.document.version, 2,
            "{label}: no document row moved"
        );
        assert_eq!(
            unchanged
                .sections
                .iter()
                .map(|section| section.section_id.as_str())
                .collect::<Vec<_>>(),
            vec!["s2"],
            "{label}: no section row moved"
        );
        assert_eq!(
            unchanged.cursor.expect("a cursor").compiler,
            COMPILER,
            "{label}: the cursor did not move"
        );
    }
}

/// The rebuild path: a predecessor naming another compiler is a rebuild, so the stamp moves in the
/// same commit as the rows (`projection-engine.md` §3.2). The stamp is a rebuild marker — an ordinary
/// step leaves it alone.
#[tokio::test]
async fn a_rebuild_stamps_the_compiler_and_an_ordinary_step_leaves_it_alone() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "stamp").await.connection();

    async fn stamp(connection: &ConnectionHandle) -> Option<String> {
        sqlx::query_scalar("SELECT value FROM projection_meta WHERE key = 'compiler'")
            .fetch_optional(&mut *hold(connection).await)
            .await
            .expect("the stamp read")
    }

    // A cursor written by the previous compiler: the state §3.2 detects.
    let mut seeded = projection(1, COMMIT_1);
    seeded.document.compiler = "canonical-knowledge/1".to_string();
    expect_ok(replace_document(&connection, None, &seeded).await, "seed");
    assert_eq!(
        stamp(&connection).await,
        None,
        "an ordinary step stamps nothing"
    );

    // v1 at the same commit, produced by another compiler: the rebuild case.
    let older = CursorFence {
        version: 1,
        commit: COMMIT_1.to_string(),
        compiler: "canonical-knowledge/1".to_string(),
    };
    let mut rebuilt = projection(1, COMMIT_1);
    rebuilt.sections[0].title = "Rebuilt".to_string();
    assert!(
        expect_ok(
            replace_document(&connection, Some(&older), &rebuilt).await,
            "rebuild"
        ),
        "the rebuild's fence holds against the cursor it replaces"
    );
    assert_eq!(
        stamp(&connection).await.as_deref(),
        Some(COMPILER),
        "the rebuild committed the active compiler to `projection_meta`"
    );
    let stored = expect_ok(read_document(&connection, "c1", "spec.a").await, "read")
        .expect("the document is projected");
    assert_eq!(stored.document.compiler, COMPILER, "the rows moved too");

    // The step that follows the rebuild writes no stamp: the marker is the rebuild's, and a step
    // re-stamping would make a rebuild indistinguishable from an apply.
    let after_rebuild = CursorFence {
        version: 1,
        commit: COMMIT_1.to_string(),
        compiler: COMPILER.to_string(),
    };
    expect_ok(
        replace_document(&connection, Some(&after_rebuild), &projection(2, COMMIT_2)).await,
        "step",
    );
    assert_eq!(
        stamp(&connection).await.as_deref(),
        Some(COMPILER),
        "an ordinary step does not move the stamp"
    );
}

/// A rebuild whose fence was lost commits neither the rows nor the stamp: `projection_meta` never
/// names a rebuild that rolled back.
#[tokio::test]
async fn a_rebuild_under_a_lost_fence_writes_no_stamp() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "stamp-lost").await.connection();

    expect_ok(
        replace_document(&connection, None, &projection(1, COMMIT_1)).await,
        "apply",
    );
    let before = expect_ok(read_document(&connection, "c1", "spec.a").await, "before")
        .expect("the document is projected");

    let stale = CursorFence {
        version: 2,
        commit: COMMIT_2.to_string(),
        compiler: "canonical-knowledge/1".to_string(),
    };
    assert!(
        !expect_ok(
            replace_document(&connection, Some(&stale), &projection(2, COMMIT_2)).await,
            "lost fence"
        ),
        "a predecessor that is not the cursor loses the fence"
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT value FROM projection_meta WHERE key = 'compiler'")
            .fetch_optional(&mut *hold(&connection).await)
            .await
            .expect("the stamp read"),
        None,
        "the lost rebuild stamped nothing"
    );
    assert_eq!(
        Some(before),
        expect_ok(read_document(&connection, "c1", "spec.a").await, "after"),
        "a lost rebuild writes nothing"
    );
}

#[tokio::test]
async fn replace_document_replaces_rather_than_accumulates() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "replace").await.connection();
    let first = projection(1, COMMIT_1);
    expect_ok(
        replace_document(&connection, None, &first).await,
        "first apply",
    );

    let mut second = projection(2, COMMIT_2);
    second.document_index = None;
    second.vectors.clear();
    let predecessor = CursorFence {
        version: 1,
        commit: COMMIT_1.to_string(),
        compiler: COMPILER.to_string(),
    };
    expect_ok(
        replace_document(&connection, Some(&predecessor), &second).await,
        "second apply",
    );

    let stored = expect_ok(read_document(&connection, "c1", "spec.a").await, "read")
        .expect("the document is projected");
    assert_eq!(
        stored
            .sections
            .iter()
            .map(|section| section.section_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s2"],
        "the dropped section left no row behind"
    );
    assert!(
        stored.document_index.is_none(),
        "the absent index was cleared"
    );
    assert!(stored.vectors.is_empty(), "the cleared vector left no row");
    assert_eq!(
        stored
            .section_index
            .iter()
            .map(|index| index.section_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s2"],
        "the first version's section index was replaced, not accumulated"
    );
    assert!(
        !stored.cursor.expect("a cursor").index_ready,
        "a step with no document index did not write the index rows"
    );
}

#[tokio::test]
async fn dropping_the_derived_set_leaves_authoritative_rows_untouched() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "drop").await.connection();

    // An authoritative row of each shape a rebuild must never reach: a claim, a write intent and
    // an entry's own record.
    for statement in [
        "INSERT INTO knowledge_claims (collection, entry_id, state, created_at, updated_at) \
         VALUES ('c1', 'spec.a', 'published', 'now', 'now')",
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
         updated_at) VALUES ('c1', 'spec.a', 1, '{}', 'now', 'now')",
    ] {
        sqlx::query(statement)
            .execute(&mut *hold(&connection).await)
            .await
            .expect("seed an authoritative row");
    }
    sqlx::query(
        "INSERT INTO write_intents (collection, principal_id, request_id, session_id, \
         request_digest, tool, compiler, targets, dependencies, state, lease_expires_at, \
         created_at, updated_at) \
         VALUES ('c1', 'p1', 'r1', 's1', ?1, 'knowledge-port', ?2, ?3, '[]', 'staging', 'now', \
         'now', 'now')",
    )
    .bind(DIGEST)
    .bind(COMPILER)
    .bind(r#"[{"collection":"c1","entry_id":"spec.a"}]"#)
    .execute(&mut *hold(&connection).await)
    .await
    .expect("seed a write intent");

    expect_ok(
        replace_document(&connection, None, &projection(1, COMMIT_1)).await,
        "project",
    );

    let dropped = expect_ok(drop_derived(&connection).await, "drop");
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
    .fetch_one(&mut *hold(&connection).await)
    .await
    .expect("count the authoritative rows");
    assert_eq!(survivors, 3, "the rebuild left every authoritative row");

    assert!(
        expect_ok(read_document(&connection, "c1", "spec.a").await, "read").is_none(),
        "the derived rows are gone"
    );
    for table in DERIVED_SET {
        let rows: i64 =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM \"{table}\"")))
                .fetch_one(&mut *hold(&connection).await)
                .await
                .expect("count a derived table");
        assert_eq!(rows, 0, "{table} still holds rows after the rebuild drop");
    }
}

#[tokio::test]
async fn dropping_a_set_the_database_only_partly_holds_succeeds() {
    // A database holding two of the named tables and nothing else: the shape a tenant that has
    // `0005` but not a later migration presents (compass D17). A handle can only be opened through
    // `MindStore`, and that migrates every name, so the missing ones are removed from the migrated
    // file — the same catalog state the older tenant presents.
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp, "partial").await;
    let connection = store.connection();
    {
        let mut lease = hold(&connection).await;
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *lease)
            .await
            .expect("disable the foreign keys");
        for table in DERIVED_SET
            .iter()
            .filter(|table| !matches!(**table, "documents" | "sections"))
        {
            sqlx::query(AssertSqlSafe(format!("DROP TABLE IF EXISTS {table}")))
                .execute(&mut *lease)
                .await
                .expect("thin the derived set");
        }
        for statement in [
            "INSERT INTO documents \
             (collection, entry_id, path, version, commit_sha, compiler, section_count, span_digest) \
             VALUES ('c1', 'spec.a', 'spec/a.md', 1, \
                     'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'c', 0, \
                     '22222222222222222222222222222222')",
            "CREATE TABLE authoritative (id INTEGER PRIMARY KEY)",
            "INSERT INTO authoritative VALUES (1)",
        ] {
            sqlx::query(statement)
                .execute(&mut *lease)
                .await
                .expect("build the partial database");
        }
    }

    let dropped = expect_ok(drop_derived(&connection).await, "drop a partial set");
    assert_eq!(
        dropped,
        vec!["documents".to_string(), "sections".to_string()],
        "only the names this database holds are dropped"
    );
    for table in ["documents", "sections"] {
        let rows: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(&mut *hold(&connection).await)
            .await
            .expect("count a present table");
        assert_eq!(rows, 0, "{table} was named and held, so it must be empty");
    }
    let authoritative: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM authoritative")
        .fetch_one(&mut *hold(&connection).await)
        .await
        .expect("count the authoritative rows");
    assert_eq!(authoritative, 1, "an unknown table is never touched");
}

#[tokio::test]
async fn a_cursor_without_document_rows_still_reads_back() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "cursor-only").await.connection();

    // The state a rebuild starts from: the derived rows are gone, the cursor a later step will
    // fence against is not.
    sqlx::query(
        "INSERT INTO projection_cursors \
         (collection, entry_id, projected_version, projected_commit, compiler_version, index_ready) \
         VALUES ('c1', 'spec.a', 4, ?1, ?2, 1)",
    )
    .bind(COMMIT_1)
    .bind(COMPILER)
    .execute(&mut *hold(&connection).await)
    .await
    .expect("seed a cursor with no document row");

    assert_eq!(
        expect_ok(
            read_cursor(&connection, "c1", "spec.a").await,
            "read the cursor"
        ),
        Some(Cursor {
            version: 4,
            commit: COMMIT_1.to_string(),
            compiler: COMPILER.to_string(),
            index_ready: true,
        }),
        "a cursor is read by its own key, not through the document row"
    );
    assert_eq!(
        expect_ok(
            read_cursor(&connection, "c1", "spec.absent").await,
            "absent"
        ),
        None,
        "a document with no cursor answers none"
    );
}

#[tokio::test]
async fn an_interrupted_drop_leaves_every_derived_row() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "drop-fault").await.connection();

    expect_ok(
        replace_document(&connection, None, &projection(1, COMMIT_1)).await,
        "project",
    );
    // A later table's delete refuses, the way an interruption after the first delete would stop the
    // pass with `documents` already cleared if the drop were not one transaction.
    sqlx::query(
        "CREATE TRIGGER refuse_sections_delete BEFORE DELETE ON sections \
         BEGIN SELECT RAISE(ABORT, 'injected drop failure'); END",
    )
    .execute(&mut *hold(&connection).await)
    .await
    .expect("install the refusing trigger");

    match drop_derived(&connection).await {
        SpokeResult::Reject(reject) => {
            assert!(reject.message.contains("sections"), "{}", reject.message);
        }
        SpokeResult::Ok(dropped) => panic!("the drop must refuse, it dropped {dropped:?}"),
    }

    // `documents` was deleted before the refusal, yet the rollback restored it: a document never
    // outlives its sections.
    let stored = expect_ok(read_document(&connection, "c1", "spec.a").await, "read")
        .expect("the derived rows survive the refused drop");
    assert_eq!(stored.document.version, 1);
    assert_eq!(
        stored
            .sections
            .iter()
            .map(|section| section.section_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s1"]
    );
}

#[tokio::test]
async fn a_complete_set_reports_an_index_ready_cursor() {
    let temp = TempDir::new().expect("temporary root");
    let connection = store(&temp, "ready").await.connection();

    let complete = projection(1, COMMIT_1);
    assert_eq!(
        complete.sections.len(),
        complete.section_index.len(),
        "the fixture covers every section it writes"
    );
    expect_ok(
        replace_document(&connection, None, &complete).await,
        "apply",
    );
    assert!(
        expect_ok(read_cursor(&connection, "c1", "spec.a").await, "cursor")
            .expect("a cursor")
            .index_ready,
        "a complete set is index-ready"
    );

    // A document with no sections still has a document-level index, so it is ready.
    let mut empty = projection(2, COMMIT_2);
    empty.sections.clear();
    empty.section_index.clear();
    empty.vectors.clear();
    let predecessor = CursorFence {
        version: 1,
        commit: COMMIT_1.to_string(),
        compiler: COMPILER.to_string(),
    };
    expect_ok(
        replace_document(&connection, Some(&predecessor), &empty).await,
        "apply an empty document",
    );
    assert!(
        expect_ok(read_cursor(&connection, "c1", "spec.a").await, "cursor")
            .expect("a cursor")
            .index_ready,
        "no sections and a document index is index-ready"
    );
}
