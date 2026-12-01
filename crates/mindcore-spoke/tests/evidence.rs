//! Evidence follows the anchors, not the history (`derived-views-and-review.md` §3.2).
//!
//! Every case holds the document history fixed and moves only an anchor row, because that is the
//! claim: evidence is recomputed from the owner rows on each call, so adding, removing or
//! re-anchoring an anchor changes the finding set while the document stays where it is. Each
//! negative case names the mutation that breaks it.

use std::sync::Arc;

use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{AttemptCredential, DocumentRef, DocumentStore, StageRequest};
use mindcore_spoke::entry::evidence::{
    evidence_for, DOCUMENT_MODIFIED, LINEAGE_TARGET_UNPUBLISHED, SECTION_DELETED, SECTION_MODIFIED,
};
use mindcore_spoke::entry::TenantRepos;
use mindcore_sqlite::derived_views::{read_review_items, replace_evidence, Evidence};
use mindcore_sqlite::TenantAuthorities;
use serde_json::{json, Value};
use spoke_operations::SpokeResult;
use sqlx::SqlitePool;
use tempfile::TempDir;

const COLLECTION: &str = "mind_wren";
const DOC: &str = "spec.source";

struct Fixture {
    _temp: TempDir,
    pool: SqlitePool,
    store: Arc<GitDocumentStore>,
}

async fn fixture() -> Fixture {
    let temp = TempDir::new().expect("a private temporary root");
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(temp.path().join("root")).await,
        "the authority root",
    ));
    let db = expect_ok(authorities.for_tenant("acme").await, "acme");
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let store = expect_ok(repos.for_tenant("acme").await, "acme's store");
    Fixture {
        _temp: temp,
        pool: db.pool.clone(),
        store,
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn document() -> DocumentRef {
    DocumentRef {
        collection: COLLECTION.to_string(),
        entry_id: DOC.to_string(),
    }
}

/// A canonical document with two anchored sections; `alpha`'s and `beta`'s bodies are the edits.
fn bytes(alpha: &str, beta: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
         # Evidence Fixture\n\n\
         ## Alpha {{#alpha kind=note}}\n\n{alpha}\n\n\
         ## Beta {{#beta kind=note}}\n\n{beta}\n"
    )
    .into_bytes()
}

/// Publishes the next version of the document, so a caller controls each version's bytes.
async fn publish(fixture: &Fixture, bytes: &[u8]) -> u64 {
    let attempt: AttemptCredential = fixture.store.begin_attempt().await.expect("a live attempt");
    let head = fixture
        .store
        .head(&document())
        .await
        .expect("the head")
        .map(|head| head.version);
    let candidate = fixture
        .store
        .stage(StageRequest {
            document: &document(),
            path: "docs/spec.source",
            bytes,
            expected_base: head,
            attempt: &attempt,
        })
        .await
        .expect("the staged candidate");
    fixture
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the published version")
        .version
}

/// One anchor object naming this document, at `version`, anchored to `section` (`None` = the whole
/// document).
fn anchor(version: u64, section: Option<&str>) -> Value {
    let mut anchor = json!({
        "collection": COLLECTION,
        "entry_id": DOC,
        "version": version,
    });
    if let Some(section) = section {
        anchor["section"] = json!(section);
    }
    anchor
}

/// A `knowledge_entries` payload carrying `anchor` at the one place a `SourceAnchor` can hold it.
/// `adopted` adds the adoption anchor that makes the row an adopted copy rather than a fact.
fn entry_payload(entry_id: &str, anchor: &Value, adopted: bool) -> String {
    let mut payload = json!({
        "body": {"summary": "an anchored owner"},
        "canonical_name": format!("{entry_id} name"),
        "entry_id": entry_id,
        "entry_type": "claim",
        "extensions": {},
        "modules": {},
        "schema_version": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": "docs/spec.source",
            "extensions": {"mindcore": {"document_anchor": anchor}},
        },
        "status": "confirmed",
    });
    if adopted {
        payload["adoption_anchor"] = json!({
            "schema_version": 1,
            "source_scope_id": "spc_shared",
            "source_entry_id": "ke_shared",
            "source_revision": 1,
            "extensions": {},
        });
    }
    payload.to_string()
}

/// A `knowledge_entries` payload carrying no anchor at all: the carrier of a record, or an owner
/// whose anchor was removed.
fn unanchored_payload(entry_id: &str) -> String {
    json!({
        "body": {"summary": "an unanchored owner"},
        "canonical_name": format!("{entry_id} name"),
        "entry_id": entry_id,
        "entry_type": "claim",
        "extensions": {},
        "modules": {},
        "schema_version": 1,
        "status": "confirmed",
    })
    .to_string()
}

/// A `cognition_records` payload; a record has no `source_anchor`, so its anchor rides its own
/// extension bag.
fn record_payload(record_id: &str, host: &str, anchor: &Value) -> String {
    json!({
        "kind": "belief",
        "record_id": record_id,
        "holder": {"kind": "knowledge_entry", "id": host, "namespace": "mindcore"},
        "extensions": {"mindcore": {"document_anchor": anchor}},
    })
    .to_string()
}

async fn insert_entry(pool: &SqlitePool, entry_id: &str, payload: &str) {
    sqlx::query(
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
         updated_at) VALUES (?, ?, 1, ?, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .bind(COLLECTION)
    .bind(entry_id)
    .bind(payload)
    .execute(pool)
    .await
    .expect("the owner row");
}

async fn insert_record(pool: &SqlitePool, host: &str, record_id: &str, payload: &str) {
    sqlx::query(
        "INSERT INTO cognition_records (collection, entry_id, append_seq, record_id, payload) \
         VALUES (?, ?, 1, ?, ?)",
    )
    .bind(COLLECTION)
    .bind(host)
    .bind(record_id)
    .bind(payload)
    .execute(pool)
    .await
    .expect("the record row");
}

/// The whole payload is rewritten, so an anchor change is a change to the owner's own row.
async fn write_anchor(pool: &SqlitePool, entry_id: &str, payload: &str) {
    sqlx::query("UPDATE knowledge_entries SET payload = ? WHERE collection = ? AND entry_id = ?")
        .bind(payload)
        .bind(COLLECTION)
        .bind(entry_id)
        .execute(pool)
        .await
        .expect("the anchor rewrite");
}

async fn evidence(fixture: &Fixture) -> Vec<Evidence> {
    expect_ok(
        evidence_for(&fixture.pool, &fixture.store, &document(), &[]).await,
        "the evidence computation",
    )
}

/// `(owner kind, owner entry, section id, finding kind)` for each row, so a case reads as the set it
/// asserts rather than as a struct comparison.
fn shape(rows: &[Evidence]) -> Vec<(String, String, String, String)> {
    let mut shape: Vec<(String, String, String, String)> = rows
        .iter()
        .map(|row| {
            (
                row.key.owner_kind.clone(),
                row.key.owner_identity[1]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                row.key.section_id.clone(),
                row.key.finding_kind.clone(),
            )
        })
        .collect();
    shape.sort();
    shape
}

fn expected(
    kind: &str,
    entry: &str,
    section: &str,
    finding: &str,
) -> (String, String, String, String) {
    (
        kind.to_string(),
        entry.to_string(),
        section.to_string(),
        finding.to_string(),
    )
}

/// The history is one edited version throughout: v1 has both sections, v2 changes `alpha`'s body.
async fn drifted(fixture: &Fixture) -> u64 {
    let v1 = publish(fixture, &bytes("alpha body", "beta body")).await;
    assert_eq!(v1, 1);
    publish(fixture, &bytes("alpha body, revised", "beta body")).await
}

/// A new anchor on a fact yields exactly one new row and leaves every earlier key alone.
///
/// Mutation: read the anchor set from `finding_evidence` instead of the owners' rows — the second
/// computation then sees the first run's rows and never the new fact, so the two-row assertion
/// fails. (Run: 9 of 9 cases red.)
#[tokio::test]
async fn an_added_anchor_yields_one_new_row_and_leaves_the_other_keys_unchanged() {
    let fixture = fixture().await;
    let version = drifted(&fixture).await;
    insert_entry(
        &fixture.pool,
        "ke_first",
        &entry_payload("ke_first", &anchor(1, Some("alpha")), false),
    )
    .await;

    let before = evidence(&fixture).await;
    assert_eq!(
        shape(&before),
        vec![expected("fact", "ke_first", "alpha", SECTION_MODIFIED)],
        "the edited section drifts for its one anchored owner"
    );
    assert_eq!(
        before[0].key.document_version, version as i64,
        "the key names the head version, which is what a new version re-opens"
    );
    assert_eq!(before[0].evidence["anchor_version"], json!(1));

    insert_entry(
        &fixture.pool,
        "ke_second",
        &entry_payload("ke_second", &anchor(1, Some("alpha")), false),
    )
    .await;
    let after = evidence(&fixture).await;
    assert_eq!(
        shape(&after),
        vec![
            expected("fact", "ke_first", "alpha", SECTION_MODIFIED),
            expected("fact", "ke_second", "alpha", SECTION_MODIFIED),
        ],
        "the added anchor is the only difference in the finding set"
    );
    let reused: Vec<&Evidence> = after
        .iter()
        .filter(|row| row.key.owner_identity[1] == json!("ke_first"))
        .collect();
    assert_eq!(reused.len(), 1, "one row per owner, not per computation");
    assert_eq!(
        reused[0].key, before[0].key,
        "the unchanged owner keeps its key, so its review decision stays joined"
    );

    expect_ok(
        replace_evidence(&fixture.pool, COLLECTION, DOC, &after).await,
        "the rows are the shape the statement layer takes",
    );
    let items = expect_ok(
        read_review_items(&fixture.pool, COLLECTION, DOC).await,
        "the stored items",
    );
    assert_eq!(items.len(), 2, "both rows round-trip through the table");
}

/// Removing an anchor removes exactly its row.
///
/// Mutation: drop the `json_extract` anchor predicate and let an anchorless row decode as a
/// whole-document anchor, so the rewritten owner keeps producing a row. (Run: this case and the
/// tombstone case red.)
#[tokio::test]
async fn removing_the_anchor_removes_exactly_that_row() {
    let fixture = fixture().await;
    // Both sections are edited, so a re-anchor between them keeps a row and the removal is the only
    // thing that drops one.
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(&fixture, &bytes("alpha revised", "beta revised")).await;
    insert_entry(
        &fixture.pool,
        "ke_kept",
        &entry_payload("ke_kept", &anchor(1, Some("alpha")), false),
    )
    .await;
    insert_entry(
        &fixture.pool,
        "ke_removed",
        &entry_payload("ke_removed", &anchor(1, Some("alpha")), false),
    )
    .await;
    assert_eq!(evidence(&fixture).await.len(), 2, "both owners drift");

    write_anchor(
        &fixture.pool,
        "ke_removed",
        &entry_payload("ke_removed", &anchor(1, Some("beta")), false),
    )
    .await;
    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![
            expected("fact", "ke_kept", "alpha", SECTION_MODIFIED),
            expected("fact", "ke_removed", "beta", SECTION_MODIFIED),
        ],
        "the row moved with its anchor to its current target"
    );

    // The removal proper: no anchor at all on the second row.
    write_anchor(
        &fixture.pool,
        "ke_removed",
        &unanchored_payload("ke_removed"),
    )
    .await;
    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![expected("fact", "ke_kept", "alpha", SECTION_MODIFIED)],
        "the removed anchor leaves no row behind"
    );
}

/// Re-anchoring yields one row naming the new target and none naming the old one.
///
/// Mutation: read the anchor set from `finding_evidence` rather than the owner rows, so the row
/// stays on the section it named in the previous computation. (Run: this case red.)
#[tokio::test]
async fn re_anchoring_names_the_new_target_and_never_the_old() {
    let fixture = fixture().await;
    // One version where both sections drifted, so a re-anchor is a re-target, not a second edit.
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(&fixture, &bytes("alpha revised", "beta revised")).await;
    insert_entry(
        &fixture.pool,
        "ke_moving",
        &entry_payload("ke_moving", &anchor(1, Some("alpha")), false),
    )
    .await;
    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![expected("fact", "ke_moving", "alpha", SECTION_MODIFIED)]
    );

    write_anchor(
        &fixture.pool,
        "ke_moving",
        &entry_payload("ke_moving", &anchor(1, Some("beta")), false),
    )
    .await;
    let after = evidence(&fixture).await;
    assert_eq!(
        shape(&after),
        vec![expected("fact", "ke_moving", "beta", SECTION_MODIFIED)],
        "the row follows the anchor to its current target"
    );
    assert!(
        after.iter().all(|row| row.key.section_id != "alpha"),
        "no row names the section the owner no longer cites"
    );
}

/// A retired owner produces no evidence for its document.
///
/// Mutation: drop the `superseded_by IS NULL` predicate from either owner query, so the retired
/// carrier's record and the retired fact each come back. (Run: this case red, 8 green.)
#[tokio::test]
async fn a_tombstoned_record_produces_no_evidence() {
    let fixture = fixture().await;
    // Both sections are edited, so the retired fact's own row would be a finding if it survived.
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(&fixture, &bytes("alpha revised", "beta revised")).await;
    insert_entry(
        &fixture.pool,
        "ke_kept",
        &entry_payload("ke_kept", &anchor(1, Some("alpha")), false),
    )
    .await;
    insert_entry(
        &fixture.pool,
        "ke_carrier",
        &unanchored_payload("ke_carrier"),
    )
    .await;
    insert_record(
        &fixture.pool,
        "ke_carrier",
        "rec_belief",
        &record_payload("rec_belief", "ke_carrier", &anchor(1, Some("alpha"))),
    )
    .await;
    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![
            expected("cognition_record", "ke_carrier", "alpha", SECTION_MODIFIED),
            expected("fact", "ke_kept", "alpha", SECTION_MODIFIED),
        ],
        "a live carrier's record drifts like any other owner"
    );

    // A retired fact: the same owner table, retired through its own marker.
    insert_entry(
        &fixture.pool,
        "ke_retired_fact",
        &entry_payload("ke_retired_fact", &anchor(1, Some("beta")), false),
    )
    .await;
    assert_eq!(evidence(&fixture).await.len(), 3, "both sections drift");

    // The successor the retirement marker must name: the tenant pool enforces its foreign key.
    insert_entry(
        &fixture.pool,
        "ke_successor",
        &unanchored_payload("ke_successor"),
    )
    .await;
    for retired in ["ke_carrier", "ke_retired_fact"] {
        sqlx::query(
            "UPDATE knowledge_entries SET superseded_by = 'ke_successor' \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(COLLECTION)
        .bind(retired)
        .execute(&fixture.pool)
        .await
        .expect("the retirement marker");
    }

    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![expected("fact", "ke_kept", "alpha", SECTION_MODIFIED)],
        "neither the tombstoned carrier's record nor the retired fact yields evidence, \
         and their own rows are untouched"
    );
}

/// The computation reads the anchor from the owner's row: rewriting only that row changes the
/// finding set with the document history byte-identical.
///
/// Mutation: ignore the anchor's `version` member and compile the head version twice, so both
/// computations agree and the finding never clears. (Run: this case red, 8 green.)
#[tokio::test]
async fn mutating_the_anchor_row_changes_the_evidence_set_with_the_history_unchanged() {
    let fixture = fixture().await;
    let version = drifted(&fixture).await;
    insert_entry(
        &fixture.pool,
        "ke_reader",
        &entry_payload("ke_reader", &anchor(1, Some("alpha")), false),
    )
    .await;
    let cites_v1 = evidence(&fixture).await;
    assert_eq!(
        shape(&cites_v1),
        vec![expected("fact", "ke_reader", "alpha", SECTION_MODIFIED)],
        "the owner read v1's body, and the head's differs"
    );
    assert_eq!(cites_v1[0].evidence["anchor_version"], json!(1));

    // The anchor alone moves to the head version. No commit, no publish, no recompile of a new
    // document: only this row's payload changes.
    write_anchor(
        &fixture.pool,
        "ke_reader",
        &entry_payload("ke_reader", &anchor(version, Some("alpha")), false),
    )
    .await;
    let head = fixture
        .store
        .head(&document())
        .await
        .expect("the head")
        .expect("a live head");
    assert_eq!(head.version, version, "the history did not move");

    assert_eq!(
        evidence(&fixture).await,
        Vec::new(),
        "an owner that read the head version has no drift, so no finding is left"
    );
}

/// A section the head dropped yields one deletion carrying the declaration's successor, plus one
/// unpublished-target finding for the target the head cannot show.
///
/// Mutation: stop collecting the declared targets the head cannot show, so the missing `gamma`
/// produces no `lineage_target_unpublished` row. (Run: this case red, 8 green.)
#[tokio::test]
async fn a_deleted_section_reports_its_successor_and_an_unpublished_target() {
    use mindcore_spi::knowledge::{LineageBinding, LineageRecord};

    let fixture = fixture().await;
    // The two sections carry the same body, so the declared rename is an equal-fingerprint move.
    publish(&fixture, &bytes("shared body", "shared body")).await;
    // The head keeps `beta` and drops `alpha`.
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    insert_entry(
        &fixture.pool,
        "ke_deleted",
        &entry_payload("ke_deleted", &anchor(1, Some("alpha")), false),
    )
    .await;

    let declared = LineageRecord {
        operation_id: "op-move".to_string(),
        bindings: vec![
            LineageBinding {
                document: document(),
                from_section: "alpha".to_string(),
                to_section: "beta".to_string(),
            },
            LineageBinding {
                document: document(),
                from_section: "alpha".to_string(),
                to_section: "gamma".to_string(),
            },
        ],
    };
    let rows = expect_ok(
        evidence_for(&fixture.pool, &fixture.store, &document(), &[declared]).await,
        "the evidence computation",
    );
    let shape = shape(&rows);
    assert_eq!(
        shape,
        vec![
            expected("fact", "ke_deleted", "alpha", LINEAGE_TARGET_UNPUBLISHED),
            expected("fact", "ke_deleted", "alpha", SECTION_DELETED),
        ]
    );
    let deletion = rows
        .iter()
        .find(|row| row.key.finding_kind == SECTION_DELETED)
        .expect("the deletion");
    assert_eq!(
        deletion.evidence["successors"],
        json!(["beta"]),
        "only the published successor is named"
    );
    assert_eq!(
        deletion.evidence["auto_repairable"],
        json!(true),
        "the published successor carries the body the owner cited"
    );
}

/// A declared successor that carries a different body is named but not `auto_repairable`: the
/// owner read text this section no longer holds, so the reviewer must decide.
///
/// Mutation: set `auto_repairable` without comparing the successor's fingerprint with the anchored
/// body, so this case's `false` becomes `true`. (Run: this case red, 8 green.)
#[tokio::test]
async fn a_declared_successor_with_a_different_body_is_not_auto_repairable() {
    use mindcore_spi::knowledge::{LineageBinding, LineageRecord};

    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nrewritten body\n",
    )
    .await;
    insert_entry(
        &fixture.pool,
        "ke_moved",
        &entry_payload("ke_moved", &anchor(1, Some("alpha")), false),
    )
    .await;
    let declared = LineageRecord {
        operation_id: "op-edit-move".to_string(),
        bindings: vec![LineageBinding {
            document: document(),
            from_section: "alpha".to_string(),
            to_section: "beta".to_string(),
        }],
    };
    let rows = expect_ok(
        evidence_for(&fixture.pool, &fixture.store, &document(), &[declared]).await,
        "the evidence computation",
    );
    assert_eq!(
        shape(&rows),
        vec![expected("fact", "ke_moved", "alpha", SECTION_DELETED)],
        "every declared target the head shows resolves, so nothing is unpublished"
    );
    assert_eq!(
        rows[0].evidence["successors"],
        json!(["beta"]),
        "the successor is named even though it drifted"
    );
    assert_eq!(
        rows[0].evidence["auto_repairable"],
        json!(false),
        "the successor's body is not the body the owner cited"
    );
}

/// An adopted copy and a fact share a table and an identity shape and differ only in kind, so they
/// meet the join key as two distinct rows on one section.
///
/// Mutation: key every anchor as a `fact` instead of reading the row's `adoption_anchor`, so the two
/// owners collide on one key because they address the same section. (Run: this case red, 8 green.)
#[tokio::test]
async fn an_adopted_copy_and_a_fact_are_distinct_owners_of_one_section() {
    let fixture = fixture().await;
    drifted(&fixture).await;
    insert_entry(
        &fixture.pool,
        "ke_fact",
        &entry_payload("ke_fact", &anchor(1, Some("alpha")), false),
    )
    .await;
    insert_entry(
        &fixture.pool,
        "ke_copy",
        &entry_payload("ke_copy", &anchor(1, Some("alpha")), true),
    )
    .await;
    let rows = evidence(&fixture).await;
    assert_eq!(
        shape(&rows),
        vec![
            expected("adopted_copy", "ke_copy", "alpha", SECTION_MODIFIED),
            expected("fact", "ke_fact", "alpha", SECTION_MODIFIED),
        ]
    );
    expect_ok(
        replace_evidence(&fixture.pool, COLLECTION, DOC, &rows).await,
        "both owners are rows of their own",
    );
}

/// An anchor on the whole document drifts on the document digest and carries the empty section id
/// rather than a NULL: the key's `CHECK` admits no NULL member, and an empty string is what a
/// whole-document finding stores.
///
/// Mutation: read the anchor set from `finding_evidence` instead of the owner rows, so a
/// whole-document anchor's row loses the `document_modified` kind it was computed with. (Run: this
/// case red, with the other eight.)
#[tokio::test]
async fn a_whole_document_anchor_carries_the_empty_section_id() {
    let fixture = fixture().await;
    let version = drifted(&fixture).await;
    insert_entry(
        &fixture.pool,
        "ke_whole",
        &entry_payload("ke_whole", &anchor(1, None), false),
    )
    .await;
    let rows = evidence(&fixture).await;
    assert_eq!(
        shape(&rows),
        vec![expected("fact", "ke_whole", "", DOCUMENT_MODIFIED)]
    );
    assert_eq!(rows[0].key.document_version, version as i64);
    assert_eq!(
        rows[0].compiler_version,
        mindcore_knowledge::VERSION,
        "evidence is stamped with the compiler that produced it"
    );
}
