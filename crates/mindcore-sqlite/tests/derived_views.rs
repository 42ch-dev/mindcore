//! Migration 0006 and the statement layer over it: the join key's totality, the two kinds of state,
//! and the inbound and cache-identity rows.
//!
//! The key proofs go through the statements, because a key the layer cannot store is not a key this
//! plan ships. The schema proofs insert raw rows where a `CHECK` is what refuses, so each case
//! asserts the kind of refusal rather than a coincidence.

use std::path::Path;

use serde_json::json;
use sqlx::{AssertSqlSafe, SqlitePool};
use tempfile::TempDir;

use mindcore_sqlite::derived_views::{
    begin_reanchor, claim_reanchor, clear_reanchor, finish_reanchor, read_cache_identity,
    read_decisions, read_inbound, read_inbound_by_source, read_reanchor, read_review_items,
    release_reanchor, replace_evidence, replace_inbound, replace_supersedes, write_cache_identity,
    write_cited_shapes, write_decision, CacheIdentity, Cited, CitedShape, Decision, DecisionStatus,
    Evidence, FindingKey, Inbound, Owner, ReanchorOperation, ReanchorState, Supersedes,
};
use mindcore_sqlite::projection::{drop_derived, record_refresh, DERIVED_SET};
use mindcore_sqlite::MindStore;
use spoke_operations::SpokeResult;

const COMPILER: &str = "canonical-knowledge/2";

/// One authority database with the embedded set applied, and its directory kept alive.
async fn store() -> (TempDir, SqlitePool) {
    let temp = tempfile::TempDir::new().expect("a private temporary root");
    let path = temp.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open the authority");
    (temp, store.pool())
}

/// A pool on the same file without the migrator, so a test can apply the files it names.
async fn raw_pool(path: &Path) -> SqlitePool {
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .expect("open a raw pool on the authority file")
}

/// The embedded migrator restricted to the versions `keep` accepts, so a test applies a subset the
/// way an authority that has not caught up to every file would have.
fn subset_migrator(keep: &dyn Fn(i64) -> bool, ignore_missing: bool) -> sqlx::migrate::Migrator {
    let embedded = sqlx::migrate!("./migrations");
    sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            embedded
                .migrations
                .iter()
                .filter(|migration| keep(migration.version))
                .cloned()
                .collect(),
        ),
        ignore_missing,
        locking: embedded.locking,
        no_tx: embedded.no_tx,
        table_name: embedded.table_name.clone(),
        create_schemas: embedded.create_schemas.clone(),
    }
}

/// One evidence row for `owner` with the key's remaining members fixed unless a case overrides them.
fn evidence(owner: &Owner<'_>, section_id: &str, kind: &str, version: i64) -> Evidence {
    Evidence {
        key: FindingKey::new(owner, "c1", "spec.source", section_id, kind, version),
        evidence: json!({"successors": [], "auto_repairable": false}),
        compiler_version: COMPILER.to_string(),
        cited: Cited {
            version: Some(version as u64),
            fingerprint: Some("0".repeat(32)),
            digest: None,
        },
    }
}

fn decision(key: FindingKey, status: DecisionStatus) -> Decision {
    Decision {
        key,
        status,
        reviewer: "caller_wren".to_string(),
        decided_at: "2026-12-01T10:00:00.000Z".to_string(),
        note: Some("reviewed".to_string()),
    }
}

/// The document owner and the section owner of one document meet the join key at its two section
/// shapes: the empty string for the whole document, the compiled id for a section.
#[tokio::test]
async fn the_key_is_total_for_a_document_level_and_a_section_level_finding() {
    let (_temp, pool) = store().await;
    let document = Owner::Document {
        collection: "c1",
        entry_id: "spec.source",
    };
    let document_level = evidence(&document, "", "section_deleted", 3);
    let fact = Owner::Fact {
        collection: "c1",
        entry_id: "spec.fact",
    };
    let section_level = evidence(&fact, "why", "section_modified", 3);
    assert_eq!(document_level.key.section_id, "", "no NULL sentinel");
    assert_eq!(section_level.key.section_id, "why");
    replace_evidence(&pool, "c1", "spec.source", &[document_level, section_level])
        .await
        .expect_result("both keys are total and distinct");

    let items = read_review_items(&pool, "c1", "spec.source")
        .await
        .expect_result("read the items");
    assert_eq!(items.len(), 2, "one row per finding, not one per document");
    let sections: Vec<&str> = items
        .iter()
        .map(|item| item.evidence.key.section_id.as_str())
        .collect();
    assert_eq!(sections, vec!["", "why"], "ordered by section id");
}

/// A NULL section id would be a second document-level key every time it is written, so the schema
/// refuses it: the empty string is the sentinel, not a nullable member.
#[tokio::test]
async fn a_null_section_id_is_refused_by_the_schema() {
    let (_temp, pool) = store().await;
    let written = sqlx::query(
        "INSERT INTO finding_evidence (\
             collection, owner_kind, owner_identity, document_collection, document_entry_id, \
             section_id, finding_kind, document_version, evidence, compiler_version\
         ) VALUES ('c1', 'document', '[\"c1\",\"spec.source\"]', 'c1', 'spec.source', NULL, \
                   'section_deleted', 3, '{}', 'canonical-knowledge/2')",
    )
    .execute(&pool)
    .await;
    let error = written.expect_err("a NULL section id is refused");
    assert!(
        error.to_string().contains("NOT NULL"),
        "the refusal is the column's NOT NULL, got {error}"
    );
}

/// A new document version is a new key, so a dismissed v3 item is not the v4 item and no decision is
/// carried forward by name.
#[tokio::test]
async fn a_distinct_version_yields_a_distinct_review_item() {
    let (_temp, pool) = store().await;
    let anchored = Owner::Fact {
        collection: "c1",
        entry_id: "spec.fact",
    };
    let at_three = evidence(&anchored, "why", "section_modified", 3);
    replace_evidence(&pool, "c1", "spec.source", std::slice::from_ref(&at_three))
        .await
        .expect_result("the v3 evidence");
    write_decision(
        &pool,
        &decision(at_three.key.clone(), DecisionStatus::Dismissed),
    )
    .await
    .expect_result("the v3 decision");

    let at_four = evidence(&anchored, "why", "section_modified", 4);
    assert_ne!(at_three.key, at_four.key, "the version is a key member");
    replace_evidence(&pool, "c1", "spec.source", &[at_three, at_four])
        .await
        .expect_result("both versions are rows of their own");

    let items = read_review_items(&pool, "c1", "spec.source")
        .await
        .expect_result("read the items");
    assert_eq!(items.len(), 2, "a distinct version is a distinct row");
    let decisions: Vec<Option<DecisionStatus>> = items
        .iter()
        .map(|item| item.decision.as_ref().map(|decision| decision.status))
        .collect();
    assert_eq!(
        decisions,
        vec![Some(DecisionStatus::Dismissed), None],
        "the decision stays on v3 and v4 opens as a new review item"
    );
}

/// A decision whose key no evidence row carries is the difference between the two reads, and it stays
/// in its table: the review listing does not show it and the decision read still returns it.
///
/// Mutation: make `read_review_items` drop a decision without evidence instead of leaving it out of the
/// join, and the retained-decision assertion fails.
#[tokio::test]
async fn a_decision_without_evidence_is_absent_from_the_items_and_retained() {
    let (_temp, pool) = store().await;
    let anchored = Owner::Fact {
        collection: "c1",
        entry_id: "spec.fact",
    };
    let joined = evidence(&anchored, "why", "section_modified", 3);
    replace_evidence(&pool, "c1", "spec.source", std::slice::from_ref(&joined))
        .await
        .expect_result("the evidence");
    write_decision(
        &pool,
        &decision(joined.key.clone(), DecisionStatus::Dismissed),
    )
    .await
    .expect_result("the joined decision");
    let stale = evidence(&anchored, "why", "section_modified", 4);
    write_decision(
        &pool,
        &decision(stale.key.clone(), DecisionStatus::Accepted),
    )
    .await
    .expect_result("the decision on a key no evidence row carries");

    let items = read_review_items(&pool, "c1", "spec.source")
        .await
        .expect_result("read the items");
    let decisions = read_decisions(&pool, "c1", "spec.source")
        .await
        .expect_result("read every decision");
    assert_eq!(items.len(), 1, "only the key with evidence is an item");
    assert_eq!(decisions.len(), 2, "the orphan is retained, never deleted");
    let unjoined: Vec<i64> = decisions
        .iter()
        .map(|decision| decision.key.document_version)
        .filter(|version| {
            !items
                .iter()
                .any(|item| item.evidence.key.document_version == *version)
        })
        .collect();
    assert_eq!(unjoined, vec![4], "exactly the stale key is orphaned");
}

/// Both reads are scoped to one document, so another document's decision is neither an item here nor
/// a decision here — an orphan report cannot reach across documents.
///
/// Mutation: drop either `document_entry_id` predicate and the other document's decision appears in
/// one of the two reads.
#[tokio::test]
async fn both_reads_stay_inside_one_document() {
    let (_temp, pool) = store().await;
    let anchored = Owner::Fact {
        collection: "c1",
        entry_id: "spec.fact",
    };
    let elsewhere = Evidence {
        key: FindingKey::new(&anchored, "c1", "spec.other", "why", "section_modified", 3),
        evidence: json!({"successors": [], "auto_repairable": false}),
        compiler_version: COMPILER.to_string(),
        cited: Cited::default(),
    };
    write_decision(
        &pool,
        &decision(elsewhere.key.clone(), DecisionStatus::Dismissed),
    )
    .await
    .expect_result("another document's decision");

    assert!(
        read_decisions(&pool, "c1", "spec.source")
            .await
            .expect_result("this document's decisions")
            .is_empty(),
        "the other document's decision is not read here"
    );
    assert!(
        read_review_items(&pool, "c1", "spec.source")
            .await
            .expect_result("this document's items")
            .is_empty(),
        "and it produces no item here"
    );
    assert_eq!(
        read_decisions(&pool, "c1", "spec.other")
            .await
            .expect_result("the other document's decisions")
            .len(),
        1,
        "it belongs to its own document"
    );
}

/// Every owner kind of the spec's §3.3 table has one fixed identity shape, and each shape joins.
#[tokio::test]
async fn the_key_joins_for_every_owner_kind() {
    let (_temp, pool) = store().await;
    let fact = Owner::Fact {
        collection: "c1",
        entry_id: "spec.fact",
    };
    let adopted = Owner::AdoptedCopy {
        collection: "c1",
        entry_id: "spec.adopted",
    };
    let record = Owner::CognitionRecord {
        collection: "c1",
        entry_id: "spec.carrier",
        record_id: "rec_1",
    };
    let document = Owner::Document {
        collection: "c1",
        entry_id: "spec.source",
    };
    // A `document` owner is a document-level finding by definition; every other kind is a section
    // anchor and carries the compiled id.
    let rows: Vec<Evidence> = [
        (&document, ""),
        (&fact, "why"),
        (&adopted, "why"),
        (&record, "why"),
    ]
    .into_iter()
    .map(|(owner, section_id)| evidence(owner, section_id, "section_modified", 3))
    .collect();
    replace_evidence(&pool, "c1", "spec.source", &rows)
        .await
        .expect_result("every owner kind stores its own key");
    for row in &rows {
        write_decision(&pool, &decision(row.key.clone(), DecisionStatus::Accepted))
            .await
            .expect_result("every owner kind joins a decision");
    }

    let items = read_review_items(&pool, "c1", "spec.source")
        .await
        .expect_result("read the items");
    assert_eq!(items.len(), 4, "one item per owner");
    for item in &items {
        assert!(
            item.decision.is_some(),
            "owner {} joined its decision",
            item.evidence.key.owner_kind
        );
    }
    let mut shapes: Vec<(String, usize)> = items
        .iter()
        .map(|item| {
            (
                item.evidence.key.owner_kind.clone(),
                item.evidence
                    .key
                    .owner_identity
                    .as_array()
                    .map_or(0, Vec::len),
            )
        })
        .collect();
    shapes.sort();
    assert_eq!(
        shapes,
        vec![
            ("adopted_copy".to_string(), 2),
            ("cognition_record".to_string(), 3),
            ("document".to_string(), 2),
            ("fact".to_string(), 2),
        ],
        "the three two-member kinds and the record's three-member identity all join"
    );
}

/// Every refusal D14 fixes is enforced by both tables: one identity shape per owner kind, and the
/// empty-string section sentinel for a document-level finding.
///
/// A `CHECK` is the only thing standing between two spellings of one key; dropping either one leaves
/// the join silently partial, so each shape is asserted against both tables.
#[tokio::test]
async fn both_key_tables_refuse_a_mismatched_owner_shape_and_a_document_section() {
    let (_temp, pool) = store().await;
    // (owner kind, owner identity, section id) for each case D14 forbids.
    let refusals: [(&str, &str, &str); 3] = [
        // A record's identity is three members; a two-member array cannot name one record.
        ("cognition_record", r#"["c1","spec.carrier"]"#, "why"),
        // A Fact's identity is two members; a third would be a record, not an entry.
        ("fact", r#"["c1","spec.fact","rec_1"]"#, "why"),
        // A document owner is a document-level finding, which carries no section.
        ("document", r#"["c1","spec.source"]"#, "why"),
    ];
    for (kind, identity, section) in refusals {
        for table in ["finding_evidence", "finding_review_decisions"] {
            let written = if table == "finding_evidence" {
                sqlx::query(
                    "INSERT INTO finding_evidence (\
                         collection, owner_kind, owner_identity, document_collection, \
                         document_entry_id, section_id, finding_kind, document_version, evidence, \
                         compiler_version\
                     ) VALUES ('c1', ?1, ?2, 'c1', 'spec.source', ?3, 'section_modified', 3, '{}', \
                               'canonical-knowledge/2')",
                )
                .bind(kind)
                .bind(identity)
                .bind(section)
                .execute(&pool)
                .await
            } else {
                sqlx::query(
                    "INSERT INTO finding_review_decisions (\
                         collection, owner_kind, owner_identity, document_collection, \
                         document_entry_id, section_id, finding_kind, document_version, status, \
                         reviewer, decided_at, note\
                     ) VALUES ('c1', ?1, ?2, 'c1', 'spec.source', ?3, 'section_modified', 3, \
                               'dismissed', 'caller_wren', '2026-12-01T10:00:00.000Z', NULL)",
                )
                .bind(kind)
                .bind(identity)
                .bind(section)
                .execute(&pool)
                .await
            };
            let error = written
                .err()
                .unwrap_or_else(|| panic!("{table} accepted a {kind} row it must refuse"));
            assert!(
                error.to_string().contains("CHECK constraint failed"),
                "{table} refused a {kind} row for another reason: {error}"
            );
        }
    }
}

/// Two document-level decisions on one document both need `section_id` to be a real value; the
/// empty-string sentinel keeps them apart instead of letting the key collapse them into one row.
#[tokio::test]
async fn two_document_level_decisions_on_one_document_never_collide() {
    let (_temp, pool) = store().await;
    let document = Owner::Document {
        collection: "c1",
        entry_id: "spec.source",
    };
    let deleted = evidence(&document, "", "section_deleted", 3);
    let unpublished = evidence(&document, "", "lineage_target_unpublished", 3);
    replace_evidence(
        &pool,
        "c1",
        "spec.source",
        &[deleted.clone(), unpublished.clone()],
    )
    .await
    .expect_result("two document-level findings");
    write_decision(
        &pool,
        &decision(deleted.key.clone(), DecisionStatus::Dismissed),
    )
    .await
    .expect_result("the first document-level decision");
    write_decision(
        &pool,
        &decision(unpublished.key.clone(), DecisionStatus::Accepted),
    )
    .await
    .expect_result("the second document-level decision");

    let decisions = read_decisions(&pool, "c1", "spec.source")
        .await
        .expect_result("read the decisions");
    assert_eq!(decisions.len(), 2, "the two decisions are two rows");
    assert_eq!(
        decisions
            .iter()
            .map(|decision| decision.key.finding_kind.as_str())
            .collect::<Vec<_>>(),
        vec!["lineage_target_unpublished", "section_deleted"]
    );
}

/// `0006` is a separate migration from the core plan's `0005`: it applies on an authority that has
/// run `0001`–`0004` only, and it names no projection row by foreign key.
///
/// `MindStore::open` is deliberately absent: it would run `0005` too once that file lands, so the
/// test could no longer tell whether `0006` applied on its own.
#[tokio::test]
async fn migration_0006_applies_to_a_database_at_0001_to_0004_only() {
    let temp = tempfile::TempDir::new().expect("a private temporary root");
    let path = temp.path().join("authority.sqlite3");
    let up_to_four = subset_migrator(&|version| version <= 4, false);
    let pool = raw_pool(&path).await;
    up_to_four.run(&pool).await.expect("apply 0001–0004");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("read the applied versions");
    assert_eq!(applied, vec![1, 2, 3, 4], "only 0001–0004 are applied");

    // The authority already records 0001–0004, which this subset does not carry: applying `0006`
    // alone is exactly what an older database does when only the appended file is new.
    let only_six = subset_migrator(&|version| version == 6, true);
    only_six
        .run(&pool)
        .await
        .expect("0006 applies on a 0001–0004 authority");

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN \
         ('finding_evidence', 'anchor_cited_shapes', 'finding_review_decisions', \
          'lineage_inbound', 'container_cache_keys') \
         ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    .expect("read the applied tables");
    assert_eq!(
        tables,
        vec![
            "anchor_cited_shapes".to_string(),
            "container_cache_keys".to_string(),
            "finding_evidence".to_string(),
            "finding_review_decisions".to_string(),
            "lineage_inbound".to_string(),
        ],
        "every table of 0006 applied, and 0005 was never run"
    );

    // D17: no column of `0006` refers to a projection row. A foreign key into `0005` would make
    // this migration depend on that file and stop the two halves landing independently.
    for table in &tables {
        let references: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT \"table\" FROM pragma_foreign_key_list('{table}')"
        )))
        .fetch_all(&pool)
        .await
        .expect("read the table's foreign keys");
        assert!(
            references.is_empty(),
            "{table} names a foreign key: {references:?}"
        );
    }
    pool.close().await;
}

/// The stored form of one decision row this upgrade test compares across the migration.
type DecisionRow = (String, String, String, i64, String, String, String, String);

/// `0015` widens the decision status set on a database that already holds decisions: every row is
/// carried forward byte-identical, `reanchored` becomes writable, and an unknown status still
/// refuses.
#[tokio::test]
async fn migration_0015_carries_decisions_forward_and_admits_the_reanchor_status() {
    let temp = tempfile::TempDir::new().expect("a private temporary root");
    let path = temp.path().join("authority.sqlite3");
    let pool = raw_pool(&path).await;
    subset_migrator(&|version| version <= 14, false)
        .run(&pool)
        .await
        .expect("apply 0001–0014");
    let insert = |section: &'static str, status: &'static str| {
        sqlx::query(
            "INSERT INTO finding_review_decisions (\
                 collection, owner_kind, owner_identity, document_collection, document_entry_id, \
                 section_id, finding_kind, document_version, status, reviewer, decided_at, note\
             ) VALUES ('mind_wren', 'fact', '[\"mind_wren\",\"ke_one\"]', 'mind_wren', 'spec.source', \
                       ?, 'section_modified', 2, ?, 'p_reviewer', '2026-12-04T09:00:00Z', \
                       'a note')",
        )
        .bind(section)
        .bind(status)
    };
    insert("alpha", "dismissed")
        .execute(&pool)
        .await
        .expect("a decision before the upgrade");
    let before: Vec<DecisionRow> = sqlx::query_as(
        "SELECT collection, owner_identity, status, document_version, finding_kind, section_id, \
                reviewer, decided_at \
         FROM finding_review_decisions",
    )
    .fetch_all(&pool)
    .await
    .expect("the decision before the upgrade");

    subset_migrator(&|version| version == 15, true)
        .run(&pool)
        .await
        .expect("0015 applies on a database at 0014");

    let after: Vec<DecisionRow> = sqlx::query_as(
        "SELECT collection, owner_identity, status, document_version, finding_kind, section_id, \
                reviewer, decided_at \
         FROM finding_review_decisions",
    )
    .fetch_all(&pool)
    .await
    .expect("the decision after the upgrade");
    assert_eq!(after, before, "the upgrade moves every decision verbatim");

    insert("beta", "reanchored")
        .execute(&pool)
        .await
        .expect("the widened status set admits a re-anchor");
    let refused = insert("gamma", "reopened").execute(&pool).await;
    assert!(
        refused.is_err(),
        "a status the review path never writes is still refused by the schema"
    );
    pool.close().await;
}

/// `0016` adds the re-anchor's own write record without disturbing the decisions already there, and
/// the derived-set drop never names it.
#[tokio::test]
async fn migration_0016_adds_the_operation_record_beside_the_decisions() {
    let temp = tempfile::TempDir::new().expect("a private temporary root");
    let path = temp.path().join("authority.sqlite3");
    let pool = raw_pool(&path).await;
    subset_migrator(&|version| version <= 15, false)
        .run(&pool)
        .await
        .expect("apply 0001–0015");
    sqlx::query(
        "INSERT INTO finding_review_decisions (             collection, owner_kind, owner_identity, document_collection, document_entry_id,              section_id, finding_kind, document_version, status, reviewer, decided_at, note         ) VALUES ('mind_wren', 'fact', '[\"mind_wren\",\"ke_one\"]', 'mind_wren', 'spec.source',                    'alpha', 'section_modified', 2, 'dismissed', 'p_reviewer',                    '2026-12-04T09:00:00Z', NULL)",
    )
    .execute(&pool)
    .await
    .expect("a decision before the upgrade");

    subset_migrator(&|version| version == 16, true)
        .run(&pool)
        .await
        .expect("0016 applies on a database at 0015");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM finding_review_decisions")
            .fetch_one(&pool)
            .await
            .expect("the decisions"),
        1,
        "the operation record lands beside the decisions, not over them"
    );
    sqlx::query(
        "INSERT INTO finding_reanchor_operations (             collection, owner_kind, owner_identity, document_collection, document_entry_id,              section_id, finding_kind, document_version, reviewer, owner_collection,              owner_entry_id, target_version, target_section, state, revision, started_at,              finished_at         ) VALUES ('mind_wren', 'fact', '[\"mind_wren\",\"ke_one\"]', 'mind_wren',                    'spec.source', 'alpha', 'section_modified', 2, 'p_reviewer', 'mind_wren',                    'ke_one', 2, 'alpha', 'pending', NULL, '2026-12-04T09:00:00Z', NULL)",
    )
    .execute(&pool)
    .await
    .expect("a pending operation is storable");
    let written = sqlx::query(
        "UPDATE finding_reanchor_operations SET state = 'written', revision = 2,                 finished_at = '2026-12-04T09:00:01Z' WHERE owner_entry_id = 'ke_one'",
    )
    .execute(&pool)
    .await;
    assert!(written.is_ok(), "a written operation names its revision");
    assert!(
        !DERIVED_SET.contains(&"finding_reanchor_operations"),
        "an authoritative operation record is not dropped by a rebuild"
    );
    pool.close().await;
}

/// One operation is claimed once, each claim carries its own fencing token, and a written operation is
/// never claimed, released or cleared.
#[tokio::test]
async fn a_reanchor_operation_is_claimed_once_and_a_written_one_is_never_cleared() {
    let (_temp, pool) = store().await;
    let key = FindingKey::new(
        &Owner::Fact {
            collection: "c1",
            entry_id: "ke_one",
        },
        "c1",
        "spec.source",
        "alpha",
        "section_modified",
        2,
    );
    let operation = ReanchorOperation {
        key: key.clone(),
        reviewer: "caller_wren".to_string(),
        owner_collection: "c1".to_string(),
        owner_entry_id: "ke_one".to_string(),
        target_version: 2,
        target_section: "alpha".to_string(),
        generation: "rgn_one".to_string(),
        state: ReanchorState::Pending,
        attempted_at: None,
        claim_token: None,
        revision: None,
        started_at: "2026-12-01T10:00:00.000000000Z".to_string(),
        finished_at: None,
    };
    assert!(
        begin_reanchor(&pool, &operation)
            .await
            .expect_result("the opening write"),
        "the key was open"
    );
    assert!(
        !begin_reanchor(&pool, &operation)
            .await
            .expect_result("the repeated opening write"),
        "a second caller never reopens the key"
    );

    // A cutoff after the attempt's own instant reads it as abandoned and takes it over.
    let future = "2100-01-01T00:00:00.000000000Z";
    let past = "2000-01-01T00:00:00.000000000Z";
    let first = claim_reanchor(&pool, &key, "caller_wren", future)
        .await
        .expect_result("the first claim")
        .expect("a pending operation is claimed");
    assert_eq!(
        claim_reanchor(&pool, &key, "caller_wren", past)
            .await
            .expect_result("a claim beside a live one"),
        None,
        "a live claim is not taken"
    );
    assert_eq!(
        claim_reanchor(&pool, &key, "someone_else", future)
            .await
            .expect_result("another reviewer's claim"),
        None,
        "a claim belongs to its reviewer"
    );
    let second = claim_reanchor(&pool, &key, "caller_wren", future)
        .await
        .expect_result("a claim over a lease-expired one")
        .expect("a lease-expired claim is taken over");
    assert_ne!(first, second, "each claim carries its own token");

    // The former holder's token no longer matches the operation's.
    release_reanchor(&pool, &key, &first)
        .await
        .expect_result("the former holder's release");
    let held = read_reanchor(&pool, &key)
        .await
        .expect_result("the operation after the former holder's release")
        .expect("the operation row");
    assert_eq!(held.state, ReanchorState::Writing);
    assert_eq!(held.claim_token.as_deref(), Some(second.as_str()));

    release_reanchor(&pool, &key, &second)
        .await
        .expect_result("the holder's release");
    let released = read_reanchor(&pool, &key)
        .await
        .expect_result("the released operation")
        .expect("the operation row");
    assert_eq!(released.state, ReanchorState::Pending);
    assert_eq!(released.attempted_at, None);
    assert_eq!(released.claim_token, None);

    let holder = claim_reanchor(&pool, &key, "caller_wren", future)
        .await
        .expect_result("the third claim")
        .expect("a released operation is claimable again");
    assert!(
        !finish_reanchor(
            &pool,
            &key,
            &first,
            3,
            &decision(key.clone(), DecisionStatus::Reanchored),
        )
        .await
        .expect_result("a former holder's finish"),
        "a former holder cannot finish the successor's operation"
    );
    assert!(
        finish_reanchor(
            &pool,
            &key,
            &holder,
            3,
            &decision(key.clone(), DecisionStatus::Reanchored),
        )
        .await
        .expect_result("the holder's finish"),
        "the holder finishes the operation"
    );
    let written = read_reanchor(&pool, &key)
        .await
        .expect_result("the written operation")
        .expect("the operation row");
    assert_eq!(written.state, ReanchorState::Written);
    assert_eq!(written.revision, Some(3));
    assert_eq!(written.claim_token, None);
    assert_eq!(
        claim_reanchor(&pool, &key, "caller_wren", future)
            .await
            .expect_result("a claim of a written operation"),
        None,
        "a written operation is never claimed again"
    );
    clear_reanchor(&pool, &key, &holder)
        .await
        .expect_result("a clear of a written operation");
    assert!(
        read_reanchor(&pool, &key)
            .await
            .expect_result("the operation after the clear")
            .is_some(),
        "a written operation is never removed"
    );
    pool.close().await;
}

/// `0018` reopens an interrupted claim and mints a usable, unique generation for every migrated row,
/// even though no anchor carries it: such a row cannot prove a write and is written once on retry.
#[tokio::test]
async fn migration_0018_mints_a_generation_for_every_migrated_row() {
    let temp = tempfile::TempDir::new().expect("a private temporary root");
    let path = temp.path().join("authority.sqlite3");
    let pool = raw_pool(&path).await;
    subset_migrator(&|version| version <= 17, false)
        .run(&pool)
        .await
        .expect("apply 0001–0017");
    for (section, state, attempted) in [
        ("alpha", "pending", "NULL"),
        ("beta", "writing", "'2026-12-04T09:00:00.000000000Z'"),
    ] {
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO finding_reanchor_operations (\
                 collection, owner_kind, owner_identity, document_collection, document_entry_id, \
                 section_id, finding_kind, document_version, reviewer, owner_collection, \
                 owner_entry_id, target_version, target_section, state, attempted_at, revision, \
                 started_at, finished_at\
             ) VALUES ('mind_wren', 'fact', '[\"mind_wren\",\"ke_{section}\"]', 'mind_wren', \
                       'spec.source', '{section}', 'section_modified', 2, 'p_reviewer', \
                       'mind_wren', 'ke_{section}', 2, '{section}', '{state}', {attempted}, NULL, \
                       '2026-12-04T09:00:00.000000000Z', NULL)"
        )))
        .execute(&pool)
        .await
        .expect("a row written before the fence");
    }

    subset_migrator(&|version| version == 18, true)
        .run(&pool)
        .await
        .expect("0018 applies on a database at 0017");

    let rows: Vec<(String, String, String)> = sqlx::query_as(AssertSqlSafe(
        "SELECT section_id, state, generation FROM finding_reanchor_operations \
         ORDER BY section_id"
            .to_string(),
    ))
    .fetch_all(&pool)
    .await
    .expect("the migrated rows");
    assert_eq!(rows.len(), 2);
    for (section, state, generation) in &rows {
        assert!(
            !generation.is_empty(),
            "{section}'s migrated row carries a generation"
        );
        assert!(generation.starts_with("rgn_"), "{generation}");
        assert_eq!(
            state, "pending",
            "an interrupted claim is reopened, not left wedged"
        );
    }
    assert_ne!(rows[0].2, rows[1].2, "each row gets its own generation");

    let key = FindingKey::new(
        &Owner::Fact {
            collection: "mind_wren",
            entry_id: "ke_alpha",
        },
        "mind_wren",
        "spec.source",
        "alpha",
        "section_modified",
        2,
    );
    let operation = read_reanchor(&pool, &key)
        .await
        .expect_result("the migrated operation")
        .expect("the operation row");
    assert!(!operation.generation.is_empty());
    let token = claim_reanchor(&pool, &key, "p_reviewer", "2100-01-01T00:00:00.000000000Z")
        .await
        .expect_result("the claim of a migrated operation")
        .expect("a reopened operation is claimable");
    assert!(finish_reanchor(
        &pool,
        &key,
        &token,
        2,
        &decision(key.clone(), DecisionStatus::Reanchored),
    )
    .await
    .expect_result("the finish of a migrated operation"));
    pool.close().await;
}

/// The rebuild's one drop list is `projection::DERIVED_SET`, and its contents are the contract:
/// the authoritative decision table is not in it, the drop clears every name the two migrations
/// hold — the projection's seven and the derived views' three — and a review decision survives
/// byte-identical and joins the recomputed key again.
#[tokio::test]
async fn the_derived_set_drop_never_names_a_decision_table() {
    // The name is asserted on the constant's contents: a comment cannot keep a rebuild from
    // dropping an authoritative table, and a name is the whole guard.
    assert!(
        !DERIVED_SET.contains(&"finding_review_decisions"),
        "the authoritative decision table is in the drop list: {DERIVED_SET:?}"
    );
    assert_eq!(
        DERIVED_SET.len(),
        13,
        "the projection's seven names, then the derived views' six: {DERIVED_SET:?}"
    );

    let (_temp, pool) = store().await;
    let anchored = Owner::Fact {
        collection: "c1",
        entry_id: "spec.fact",
    };
    let row = evidence(&anchored, "why", "section_modified", 3);
    replace_evidence(&pool, "c1", "spec.source", std::slice::from_ref(&row))
        .await
        .expect_result("the evidence");
    write_decision(&pool, &decision(row.key.clone(), DecisionStatus::Dismissed))
        .await
        .expect_result("the decision");
    write_cache_identity(
        &pool,
        &CacheIdentity {
            identity: "id-1".to_string(),
            path: "/spec".to_string(),
            visible_children: json!([{"collection": "c1", "entry_id": "spec.source", "version": 3}]),
            metadata: json!({"title": "Spec"}),
            authorization_fingerprint: "fp-1".to_string(),
            compiler_version: COMPILER.to_string(),
        },
    )
    .await
    .expect_result("the cache identity");
    replace_inbound(
        &pool,
        &[Inbound {
            target_collection: "c1".to_string(),
            target_entry_id: "spec.target".to_string(),
            target_section_id: "why".to_string(),
            binding_id: "op_1".to_string(),
            source_collection: "c1".to_string(),
            source_entry_id: "spec.source".to_string(),
        }],
    )
    .await
    .expect_result("the inbound binding");
    // One cited shape, the refresh's independent input: it is cleared by the same drop and by
    // nothing else.
    write_cited_shapes(
        &pool,
        "c1",
        "spec.source",
        &[CitedShape {
            cited_version: 3,
            section_id: "why".to_string(),
            fingerprint: Some("0".repeat(32)),
            digest: None,
        }],
    )
    .await
    .expect_result("the cited shape");
    // One core projection row, so the drop is proved to clear the core set's tables too.
    sqlx::query(
        "INSERT INTO documents (collection, entry_id, path, version, commit_sha, compiler, \
         section_count, span_digest) VALUES ('c1', 'spec.source', 'docs/spec.source', 3, \
         '0000000000000000000000000000000000000000', 'canonical-knowledge/2', 1, ?)",
    )
    .bind("0".repeat(32))
    .execute(&pool)
    .await
    .expect("the projected document row");

    let before: (String, String, String, i64, String, String, String, String) = sqlx::query_as(
        "SELECT collection, owner_kind, owner_identity, document_version, status, reviewer, \
                decided_at, note FROM finding_review_decisions",
    )
    .fetch_one(&pool)
    .await
    .expect("read the decision before the rebuild");

    // One pending refresh, so this table is proved cleared by the same drop: an obligation that
    // outlived a rebuild would retry a refresh whose target the rebuild already classified.
    record_refresh(
        &mut pool.acquire().await.expect("a connection"),
        ("c1", "spec.target"),
        3,
    )
    .await
    .expect_result("the pending refresh");

    let dropped = drop_derived(&pool)
        .await
        .expect_result("drop the derived set by name");
    assert_eq!(
        dropped.len(),
        13,
        "every derived table was dropped by the list"
    );
    // The tables outlive the drop: the migrator records both migrations as applied, so a table
    // removal would leave the authority without its derived set for good.
    for name in DERIVED_SET {
        let rows: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {name}")))
            .fetch_one(&pool)
            .await
            .expect("a table named by the drop list is still there");
        assert_eq!(rows, 0, "{name} was named, so it must be empty");
    }

    let after: (String, String, String, i64, String, String, String, String) = sqlx::query_as(
        "SELECT collection, owner_kind, owner_identity, document_version, status, reviewer, \
                decided_at, note FROM finding_review_decisions",
    )
    .fetch_one(&pool)
    .await
    .expect("the decision survived the drop");
    assert_eq!(before, after, "the decision is byte-identical");
    let decisions = read_decisions(&pool, "c1", "spec.source")
        .await
        .expect_result("the decision still reads");
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].status, DecisionStatus::Dismissed);

    // The recompute produces the same key, and the surviving decision joins it again.
    replace_evidence(&pool, "c1", "spec.source", &[row])
        .await
        .expect_result("replay the evidence");
    let items = read_review_items(&pool, "c1", "spec.source")
        .await
        .expect_result("read the joined item");
    assert_eq!(items.len(), 1, "no duplicate review item");
    assert_eq!(
        items[0].decision.as_ref().map(|decision| decision.status),
        Some(DecisionStatus::Dismissed),
        "no decision reopened by the rebuild"
    );
}

/// `0006` rides behind the projection's seven names: on a tenant that has run `0005` only, the
/// drop intersects the list with `sqlite_master` and answers just the core names (D17) — the
/// derived views' names are skipped rather than refused.
#[tokio::test]
async fn the_drop_without_0006_names_only_the_core_seven() {
    let temp = tempfile::TempDir::new().expect("a private temporary root");
    let path = temp.path().join("authority.sqlite3");
    let pool = raw_pool(&path).await;
    subset_migrator(&|version| version <= 5, false)
        .run(&pool)
        .await
        .expect("apply 0001–0005");
    sqlx::query(
        "INSERT INTO documents (collection, entry_id, path, version, commit_sha, compiler, \
         section_count, span_digest) VALUES ('c1', 'spec.source', 'docs/spec.source', 1, \
         '0000000000000000000000000000000000000000', 'canonical-knowledge/2', 1, ?)",
    )
    .bind("0".repeat(32))
    .execute(&pool)
    .await
    .expect("the projected document row");

    let dropped = drop_derived(&pool)
        .await
        .expect_result("drop the core derived set");
    assert_eq!(
        dropped,
        DERIVED_SET
            .iter()
            .take(7)
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>(),
        "only the core names, because only they exist here"
    );
    let documents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM documents")
        .fetch_one(&pool)
        .await
        .expect("read the documents count");
    assert_eq!(documents, 0, "the core set was emptied by the same drop");
    pool.close().await;
}

/// The cache identity is read back whole, and a different identity is a different row: a caller
/// whose binding composes another identity misses the cached one.
#[tokio::test]
async fn a_container_cache_identity_round_trips_and_is_not_shared_across_identities() {
    let (_temp, pool) = store().await;
    let high = CacheIdentity {
        identity: "fp-high".to_string(),
        path: "/spec".to_string(),
        visible_children: json!([{"collection": "c1", "entry_id": "spec.source", "version": 3}]),
        metadata: json!({"title": "Spec", "constraints": []}),
        authorization_fingerprint: "fp-high".to_string(),
        compiler_version: COMPILER.to_string(),
    };
    write_cache_identity(&pool, &high)
        .await
        .expect_result("write the high-privilege identity");
    assert_eq!(
        read_cache_identity(&pool, "fp-high")
            .await
            .expect_result("read it back"),
        Some(high)
    );
    assert_eq!(
        read_cache_identity(&pool, "fp-low")
            .await
            .expect_result("a lower-privilege read"),
        None,
        "another identity shares no cached view"
    );
}

/// The inbound index replaces the whole index and is read back per target and per source: a target
/// projection finds the sources to refresh, and a source read finds the targets to ensure.
#[tokio::test]
async fn the_inbound_index_replaces_it_and_reads_both_ways() {
    let (_temp, pool) = store().await;
    let binding = Inbound {
        target_collection: "c1".to_string(),
        target_entry_id: "spec.target".to_string(),
        target_section_id: "why".to_string(),
        binding_id: "op_1".to_string(),
        source_collection: "c1".to_string(),
        source_entry_id: "spec.source".to_string(),
    };
    replace_inbound(&pool, std::slice::from_ref(&binding))
        .await
        .expect_result("the binding");
    assert_eq!(
        read_inbound(&pool, "c1", "spec.target")
            .await
            .expect_result("read it back"),
        vec![binding.clone()]
    );
    assert_eq!(
        read_inbound_by_source(&pool, "c1", "spec.source")
            .await
            .expect_result("the source's targets"),
        vec![binding.clone()]
    );
    assert_eq!(
        read_inbound(&pool, "c1", "spec.other")
            .await
            .expect_result("a target with no binding"),
        Vec::new()
    );

    // The index is a function of the retained records, so a pass replaces it rather than merging.
    replace_inbound(&pool, &[])
        .await
        .expect_result("an empty index is a legal answer");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM lineage_inbound")
        .fetch_one(&pool)
        .await
        .expect("count the bindings");
    assert_eq!(rows, 0, "the replace clears the earlier index");
}

/// One `lineage_inbound` row carries no finding key: the key is what a refresh recomputes from the
/// record, the source's version and the owner's anchor, and a binding produces several findings of
/// several kinds, so no single stored key could name them.
///
/// Mutation: add a `finding_key` column back and this column list gains a member no writer of this
/// layer can fill from a record.
#[tokio::test]
async fn an_inbound_row_names_no_finding_key() {
    let (_temp, pool) = store().await;
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info('lineage_inbound')")
            .fetch_all(&pool)
            .await
            .expect("the inbound columns");
    assert_eq!(
        columns,
        vec![
            "target_collection",
            "target_entry_id",
            "target_section_id",
            "binding_id",
            "source_collection",
            "source_entry_id",
        ],
        "the index names the target, the binding and the source; the key is recomputed"
    );
}

/// `SpokeResult` carries no `Try`, so the tests unwrap it with a named context.
trait ExpectResult<T> {
    fn expect_result(self, context: &str) -> T;
}

impl<T: std::fmt::Debug> ExpectResult<T> for SpokeResult<T> {
    fn expect_result(self, context: &str) -> T {
        match self {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: rejected with {reject:?}"),
        }
    }
}

/// The source-first index keeps one row per settled `Supersedes` binding, keyed by the section it
/// overturns. A same-document binding names its own document as the successor, and a later replace
/// clears the rows of an earlier settled set rather than leaving a stale successor.
#[tokio::test]
async fn the_supersedes_index_keys_the_source_section_and_replaces_stale_rows() {
    let (_temp, pool) = store().await;
    let same_document = Supersedes {
        source_collection: "c1".to_string(),
        source_entry_id: "spec.source".to_string(),
        source_section_id: "alpha".to_string(),
        binding_id: "b1".to_string(),
        target_collection: "c1".to_string(),
        target_entry_id: "spec.source".to_string(),
        target_section_id: "beta".to_string(),
    };
    replace_supersedes(&pool, std::slice::from_ref(&same_document))
        .await
        .expect_result("the first replace");
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT target_collection, target_entry_id, target_section_id FROM supersedes_index \
         WHERE source_collection = ? AND source_entry_id = ? AND source_section_id = ?",
    )
    .bind("c1")
    .bind("spec.source")
    .bind("alpha")
    .fetch_all(&pool)
    .await
    .expect("read the source-first index");
    assert_eq!(
        rows,
        vec![(
            "c1".to_string(),
            "spec.source".to_string(),
            "beta".to_string()
        )],
        "a same-document binding reaches the index under its own document"
    );

    let later = Supersedes {
        source_collection: "c1".to_string(),
        source_entry_id: "spec.source".to_string(),
        source_section_id: "alpha".to_string(),
        binding_id: "b2".to_string(),
        target_collection: "c2".to_string(),
        target_entry_id: "spec.next".to_string(),
        target_section_id: "gamma".to_string(),
    };
    replace_supersedes(&pool, std::slice::from_ref(&later))
        .await
        .expect_result("the replacement");
    let target: Vec<(String, String)> =
        sqlx::query_as("SELECT target_entry_id, target_section_id FROM supersedes_index")
            .fetch_all(&pool)
            .await
            .expect("read the replaced index");
    assert_eq!(
        target,
        vec![("spec.next".to_string(), "gamma".to_string())],
        "the replace clears the earlier binding instead of leaving a stale successor"
    );
    pool.close().await;
}
