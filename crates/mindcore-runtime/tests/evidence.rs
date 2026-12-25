//! Evidence follows the anchors, not the history (`derived-views-and-review.md` §3.2).
//!
//! Every case holds the document history fixed and moves only an anchor row, because that is the
//! claim: evidence is recomputed from the owner rows on each call, so adding, removing or
//! re-anchoring an anchor changes the finding set while the document stays where it is. Each
//! negative case names the mutation that breaks it.

use std::sync::Arc;

use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::spoke::entry::evidence::{
    evidence_for, inbound_index, rebuild, FindingKind, Retained,
};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_spi::knowledge::{
    AttemptCredential, DocumentRef, DocumentStore, DocumentVersion, LineageBinding, LineageKind,
    LineageRecord, StageRequest,
};
use mindcore_sqlite::derived_views::{
    read_decisions, read_review_items, replace_evidence, write_decision, Decision, DecisionStatus,
    Evidence,
};
use mindcore_sqlite::projection::drop_derived;
use mindcore_sqlite::ConnectionHandle;
use mindcore_sqlite::TenantAuthorities;
use serde_json::{json, Value};
use spoke_operations::SpokeResult;
use tempfile::TempDir;

const COLLECTION: &str = "mind_wren";
const DOC: &str = "spec.source";

struct Fixture {
    _temp: TempDir,
    connection: ConnectionHandle,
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
        connection: db.connection.clone(),
        store,
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

/// Every row of the decision table in its stored form: every column, `decided_at` included.
///
/// The proof is at the row level, not the decoded level: a rebuild that rewrites a row a later read
/// happens not to decode — or that only re-stamps the timestamp of an untouched decision — must fail
/// here, and a comparison of decoded values would not see it.
async fn decision_rows(
    connection: &ConnectionHandle,
) -> Vec<(
    String,
    String,
    String,
    String,
    String,
    String,
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
)> {
    sqlx::query_as(
        "SELECT collection, owner_kind, owner_identity, document_collection, document_entry_id, \
                section_id, document_version, finding_kind, status, reviewer, decided_at, note \
         FROM finding_review_decisions \
         ORDER BY document_collection, document_entry_id, section_id, finding_kind, owner_kind, \
                  owner_identity, document_version",
    )
    .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the decision rows in their stored form")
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

/// One anchor object naming `entry_id`, at `version`, anchored to `section` (`None` = the whole
/// document).
fn anchor_of(entry_id: &str, version: u64, section: Option<&str>) -> Value {
    let mut anchor = json!({
        "collection": COLLECTION,
        "entry_id": entry_id,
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

async fn insert_entry(connection: &ConnectionHandle, entry_id: &str, payload: &str) {
    sqlx::query(
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
         updated_at) VALUES (?, ?, 1, ?, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
    )
    .bind(COLLECTION)
    .bind(entry_id)
    .bind(payload)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the owner row");
}

async fn insert_record(connection: &ConnectionHandle, host: &str, record_id: &str, payload: &str) {
    sqlx::query(
        "INSERT INTO cognition_records (collection, entry_id, append_seq, record_id, payload) \
         VALUES (?, ?, 1, ?, ?)",
    )
    .bind(COLLECTION)
    .bind(host)
    .bind(record_id)
    .bind(payload)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the record row");
}

/// The whole payload is rewritten, so an anchor change is a change to the owner's own row.
async fn write_anchor(connection: &ConnectionHandle, entry_id: &str, payload: &str) {
    sqlx::query("UPDATE knowledge_entries SET payload = ? WHERE collection = ? AND entry_id = ?")
        .bind(payload)
        .bind(COLLECTION)
        .bind(entry_id)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the anchor rewrite");
}

async fn evidence(fixture: &Fixture) -> Vec<Evidence> {
    expect_ok(
        evidence_for(&fixture.connection, &fixture.store, &document(), &[]).await,
        "the evidence computation",
    )
    .rows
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
    finding: FindingKind,
) -> (String, String, String, String) {
    (
        kind.to_string(),
        entry.to_string(),
        section.to_string(),
        finding.as_str().to_string(),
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
        &fixture.connection,
        "ke_first",
        &entry_payload("ke_first", &anchor(1, Some("alpha")), false),
    )
    .await;

    let before = evidence(&fixture).await;
    assert_eq!(
        shape(&before),
        vec![expected(
            "fact",
            "ke_first",
            "alpha",
            FindingKind::SectionModified
        )],
        "the edited section drifts for its one anchored owner"
    );
    assert_eq!(
        before[0].key.document_version, version as i64,
        "the key names the head version, which is what a new version re-opens"
    );
    assert_eq!(before[0].evidence["anchor_version"], json!(1));

    insert_entry(
        &fixture.connection,
        "ke_second",
        &entry_payload("ke_second", &anchor(1, Some("alpha")), false),
    )
    .await;
    let after = evidence(&fixture).await;
    assert_eq!(
        shape(&after),
        vec![
            expected("fact", "ke_first", "alpha", FindingKind::SectionModified),
            expected("fact", "ke_second", "alpha", FindingKind::SectionModified),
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
        replace_evidence(&fixture.connection, COLLECTION, DOC, &after).await,
        "the rows are the shape the statement layer takes",
    );
    let items = expect_ok(
        read_review_items(&fixture.connection, COLLECTION, DOC).await,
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
        &fixture.connection,
        "ke_kept",
        &entry_payload("ke_kept", &anchor(1, Some("alpha")), false),
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_removed",
        &entry_payload("ke_removed", &anchor(1, Some("alpha")), false),
    )
    .await;
    assert_eq!(evidence(&fixture).await.len(), 2, "both owners drift");

    write_anchor(
        &fixture.connection,
        "ke_removed",
        &entry_payload("ke_removed", &anchor(1, Some("beta")), false),
    )
    .await;
    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![
            expected("fact", "ke_kept", "alpha", FindingKind::SectionModified),
            expected("fact", "ke_removed", "beta", FindingKind::SectionModified),
        ],
        "the row moved with its anchor to its current target"
    );

    // The removal proper: no anchor at all on the second row.
    write_anchor(
        &fixture.connection,
        "ke_removed",
        &unanchored_payload("ke_removed"),
    )
    .await;
    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![expected(
            "fact",
            "ke_kept",
            "alpha",
            FindingKind::SectionModified
        )],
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
        &fixture.connection,
        "ke_moving",
        &entry_payload("ke_moving", &anchor(1, Some("alpha")), false),
    )
    .await;
    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![expected(
            "fact",
            "ke_moving",
            "alpha",
            FindingKind::SectionModified
        )]
    );

    write_anchor(
        &fixture.connection,
        "ke_moving",
        &entry_payload("ke_moving", &anchor(1, Some("beta")), false),
    )
    .await;
    let after = evidence(&fixture).await;
    assert_eq!(
        shape(&after),
        vec![expected(
            "fact",
            "ke_moving",
            "beta",
            FindingKind::SectionModified
        )],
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
        &fixture.connection,
        "ke_kept",
        &entry_payload("ke_kept", &anchor(1, Some("alpha")), false),
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_carrier",
        &unanchored_payload("ke_carrier"),
    )
    .await;
    insert_record(
        &fixture.connection,
        "ke_carrier",
        "rec_belief",
        &record_payload("rec_belief", "ke_carrier", &anchor(1, Some("alpha"))),
    )
    .await;
    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![
            expected(
                "cognition_record",
                "ke_carrier",
                "alpha",
                FindingKind::SectionModified
            ),
            expected("fact", "ke_kept", "alpha", FindingKind::SectionModified),
        ],
        "a live carrier's record drifts like any other owner"
    );

    // A retired fact: the same owner table, retired through its own marker.
    insert_entry(
        &fixture.connection,
        "ke_retired_fact",
        &entry_payload("ke_retired_fact", &anchor(1, Some("beta")), false),
    )
    .await;
    assert_eq!(evidence(&fixture).await.len(), 3, "both sections drift");

    // The successor the retirement marker must name: the tenant connection enforces its foreign key.
    insert_entry(
        &fixture.connection,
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
        .execute(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the retirement marker");
    }

    assert_eq!(
        shape(&evidence(&fixture).await),
        vec![expected(
            "fact",
            "ke_kept",
            "alpha",
            FindingKind::SectionModified
        )],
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
        &fixture.connection,
        "ke_reader",
        &entry_payload("ke_reader", &anchor(1, Some("alpha")), false),
    )
    .await;
    let cites_v1 = evidence(&fixture).await;
    assert_eq!(
        shape(&cites_v1),
        vec![expected(
            "fact",
            "ke_reader",
            "alpha",
            FindingKind::SectionModified
        )],
        "the owner read v1's body, and the head's differs"
    );
    assert_eq!(cites_v1[0].evidence["anchor_version"], json!(1));

    // The anchor alone moves to the head version. No commit, no publish, no recompile of a new
    // document: only this row's payload changes.
    write_anchor(
        &fixture.connection,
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

/// Publishes the next version of a named document, so a case can build a move's target.
async fn publish_document(fixture: &Fixture, document: &DocumentRef, body: &[u8]) {
    let attempt = fixture.store.begin_attempt().await.expect("a live attempt");
    let head = fixture
        .store
        .head(document)
        .await
        .expect("the head")
        .map(|head| head.version);
    let candidate = fixture
        .store
        .stage(StageRequest {
            document,
            path: &format!("docs/{}", document.entry_id),
            bytes: body,
            expected_base: head,
            attempt: &attempt,
        })
        .await
        .expect("the staged candidate");
    fixture
        .store
        .publish(&attempt, &candidate)
        .await
        .expect("the published version");
}

fn other(entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: COLLECTION.to_string(),
        entry_id: entry_id.to_string(),
    }
}

fn rename(from: &str, to: &str) -> LineageBinding {
    LineageBinding {
        document: document(),
        from_section: from.to_string(),
        to_section: to.to_string(),
        kind: LineageKind::Rename,
        target: None,
    }
}

fn delete(from: &str) -> LineageBinding {
    LineageBinding {
        document: document(),
        from_section: from.to_string(),
        to_section: String::new(),
        kind: LineageKind::Delete,
        target: None,
    }
}

fn movement(kind: LineageKind, from: &str, target: &DocumentRef, to: &str) -> LineageBinding {
    LineageBinding {
        document: document(),
        from_section: from.to_string(),
        to_section: to.to_string(),
        kind,
        target: Some(target.clone()),
    }
}

/// A declaration whose operation settled, built through the store's own path.
///
/// The record is written, then a batch under the same operation id decides and settles — a dummy
/// document is its target, so the source document's history is untouched. That is the only shape a
/// declaration can take: an unsettled record declares nothing.
async fn settled(
    fixture: &Fixture,
    operation_id: &str,
    bindings: Vec<LineageBinding>,
) -> LineageRecord {
    let record = LineageRecord {
        operation_id: operation_id.to_string(),
        bindings,
    };
    fixture
        .store
        .write_lineage(&record)
        .await
        .expect("the lineage record");
    let attempt = fixture.store.begin_attempt().await.expect("a live attempt");
    let target = other("spec.elsewhere");
    let candidate = fixture
        .store
        .stage(StageRequest {
            document: &target,
            path: "docs/spec.elsewhere",
            bytes: b"---\ncanonical_path: docs/spec.elsewhere\nsummary: Elsewhere\n---\n\n\
                     # Elsewhere\n\n## Body {#body kind=note}\n\nelsewhere\n",
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("the staged target");
    fixture
        .store
        .publish_batch(
            operation_id,
            &attempt,
            std::slice::from_ref(&candidate),
            Some(&record),
            false,
        )
        .await
        .expect("the deciding batch");
    expect_ok(settled_operations(fixture), "the settlement");
    record
}

/// Settles every decided batch this store holds, the way the daemon's pass does.
fn settled_operations(fixture: &Fixture) -> SpokeResult<Vec<String>> {
    match fixture.store.settle_pending() {
        Ok(operations) => SpokeResult::Ok(operations.into_iter().map(|op| op.key()).collect()),
        Err(error) => panic!("the settlement pass: {error}"),
    }
}

/// The computation over records the fixture wrote under a bare operation id, with the ref the store
/// enumerates for each: the shape every caller of the computation holds, because there is no other.
async fn rows_with(fixture: &Fixture, lineage: &[LineageRecord]) -> Vec<Evidence> {
    let mut retained = Vec::with_capacity(lineage.len());
    for record in lineage {
        let operation = mindcore_runtime::knowledge::store::OperationId::bare(&record.operation_id)
            .expect("the fixture's bare operation id");
        retained.push(
            Retained::new(
                fixture
                    .store
                    .lineage_ref(&operation)
                    .expect("the record's ref"),
                record.clone(),
            )
            .expect("the record's ref matches its operation spelling"),
        );
    }
    rows_with_retained(fixture, &retained).await
}

/// The same, with each record's ref name supplied — the shape a ref enumeration produces.
async fn rows_with_retained(fixture: &Fixture, lineage: &[Retained]) -> Vec<Evidence> {
    expect_ok(
        evidence_for(&fixture.connection, &fixture.store, &document(), lineage).await,
        "the evidence computation",
    )
    .rows
}

fn successors(row: &Evidence) -> Vec<String> {
    row.evidence["successors"]
        .as_array()
        .expect("the row lists its successors")
        .iter()
        .map(|successor| {
            format!(
                "{}/{}",
                successor["entry_id"].as_str().unwrap_or_default(),
                successor["section"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

/// A rename is `section_deleted` with its successor and is repairable only on an equal fingerprint.
///
/// Mutation: classify a rename as `section_split` (or drop the fingerprint comparison so every
/// rename is repairable) and one of the two assertions below fails.
#[tokio::test]
async fn a_rename_is_a_deletion_with_its_successor() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Gamma {#gamma kind=note}\n\nalpha body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_renamed",
        &entry_payload("ke_renamed", &anchor(1, Some("alpha")), false),
    )
    .await;

    let declared = settled(&fixture, "op-rename", vec![rename("alpha", "gamma")]).await;
    let rows = rows_with(&fixture, &[declared]).await;
    assert_eq!(
        shape(&rows),
        vec![expected(
            "fact",
            "ke_renamed",
            "alpha",
            FindingKind::SectionDeleted
        )]
    );
    assert_eq!(successors(&rows[0]), vec!["spec.source/gamma"]);
    assert_eq!(
        rows[0].evidence["auto_repairable"],
        json!(true),
        "the successor carries the body the owner cited"
    );
    assert_eq!(rows[0].evidence["intentional"], json!(false));
}

/// A rename whose successor carries a different body is named but not `auto_repairable`: the owner
/// read text that section no longer holds, so a reviewer must decide.
///
/// Mutation: return `auto_repairable: true` for every rename and the `false` below becomes `true`; the
/// equal-fingerprint case alone cannot see that, so both cases are here.
#[tokio::test]
async fn a_rename_with_a_changed_body_is_not_auto_repairable() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Gamma {#gamma kind=note}\n\nrewritten body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_edited",
        &entry_payload("ke_edited", &anchor(1, Some("alpha")), false),
    )
    .await;

    let declared = settled(&fixture, "op-rename-edit", vec![rename("alpha", "gamma")]).await;
    let rows = rows_with(&fixture, &[declared]).await;
    assert_eq!(
        shape(&rows),
        vec![expected(
            "fact",
            "ke_edited",
            "alpha",
            FindingKind::SectionDeleted
        )]
    );
    assert_eq!(
        successors(&rows[0]),
        vec!["spec.source/gamma"],
        "the successor is still named"
    );
    assert_eq!(
        rows[0].evidence["auto_repairable"],
        json!(false),
        "a body the owner never read is not a repair"
    );
    assert_eq!(rows[0].evidence["intentional"], json!(false));
}

/// A declared delete is intentional and names no successor; an undeclared removal is neither.
///
/// Mutation: return `intentional: false` for a declared delete and the first case fails; classify the
/// declaration as a split and the kind fails too.
#[tokio::test]
async fn a_declared_delete_is_intentional_and_an_undeclared_removal_is_not() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nbeta body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_deleted",
        &entry_payload("ke_deleted", &anchor(1, Some("alpha")), false),
    )
    .await;

    let undeclared = rows_with(&fixture, &[]).await;
    assert_eq!(
        shape(&undeclared),
        vec![expected(
            "fact",
            "ke_deleted",
            "alpha",
            FindingKind::SectionDeleted
        )]
    );
    assert_eq!(undeclared[0].evidence["intentional"], json!(false));
    assert_eq!(successors(&undeclared[0]), Vec::<String>::new());

    let declared = settled(&fixture, "op-delete", vec![delete("alpha")]).await;
    let declared = rows_with(&fixture, &[declared]).await;
    assert_eq!(
        shape(&declared),
        vec![expected(
            "fact",
            "ke_deleted",
            "alpha",
            FindingKind::SectionDeleted
        )],
        "a declared delete is a deletion, never a split"
    );
    assert_eq!(
        declared[0].evidence["intentional"],
        json!(true),
        "the declaration is what makes it intentional"
    );
    assert_eq!(declared[0].evidence["auto_repairable"], json!(false));
    assert_eq!(successors(&declared[0]), Vec::<String>::new());
}

/// A split is `section_split` with every published successor in one row.
///
/// Mutation: classify a split as `section_deleted` and the kind fails; emit one row per successor and
/// the single-row assertion fails.
#[tokio::test]
async fn a_split_is_one_section_split_row_with_every_successor() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("shared body", "other body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## One {#one kind=note}\n\nshared body\n\n\
          ## Two {#two kind=note}\n\nshared body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_split",
        &entry_payload("ke_split", &anchor(1, Some("alpha")), false),
    )
    .await;

    let declared = settled(
        &fixture,
        "op-split",
        vec![
            movement(LineageKind::Split, "alpha", &document(), "one"),
            movement(LineageKind::Split, "alpha", &document(), "two"),
        ],
    )
    .await;
    let rows = rows_with(&fixture, &[declared]).await;
    assert_eq!(
        shape(&rows),
        vec![expected(
            "fact",
            "ke_split",
            "alpha",
            FindingKind::SectionSplit
        )],
        "one row for the whole declaration"
    );
    assert_eq!(
        successors(&rows[0]),
        vec!["spec.source/one", "spec.source/two"]
    );
    assert!(
        rows[0].evidence.get("auto_repairable").is_none(),
        "a split has no single repair target, so it carries no such member"
    );
}

/// A move resolves against the **target** document's published head, and a target that publishes
/// late yields the unpublished-target evidence instead of a source section of the same name.
///
/// The source keeps a section with the very id the move names (`beta`), carrying the body the owner
/// cited: a reader that looked in the source would call this successor published and repairable and
/// name a section the section never became.
///
/// Mutation: resolve `to_section` against the source's own compilation and the late phase names
/// `spec.source/beta` as a published, repairable successor.
#[tokio::test]
async fn a_move_resolves_against_its_target_document() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("shared body", "shared body")).await;
    // The head keeps `beta` and drops `alpha`; both carried the same body.
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_moved",
        &entry_payload("ke_moved", &anchor(1, Some("alpha")), false),
    )
    .await;
    let target = other("spec.target");
    let moved = settled(
        &fixture,
        "op-move",
        vec![movement(LineageKind::Move, "alpha", &target, "beta")],
    )
    .await;

    // The target has no head yet: the successor is declared and unpublished.
    let late = rows_with(&fixture, std::slice::from_ref(&moved)).await;
    assert_eq!(
        shape(&late),
        vec![
            expected(
                "fact",
                "ke_moved",
                "alpha",
                FindingKind::LineageTargetUnpublished
            ),
            expected("fact", "ke_moved", "alpha", FindingKind::SectionDeleted),
        ]
    );
    let deletion = late
        .iter()
        .find(|row| row.key.finding_kind == FindingKind::SectionDeleted.as_str())
        .expect("the deletion");
    assert_eq!(
        successors(deletion),
        Vec::<String>::new(),
        "the source's own `beta` is not this successor, so nothing is published"
    );
    let unpublished = late
        .iter()
        .find(|row| row.key.finding_kind == FindingKind::LineageTargetUnpublished.as_str())
        .expect("the unpublished row");
    assert_eq!(
        unpublished.evidence["targets"][0]["entry_id"],
        json!("spec.target")
    );

    // The target publishes the section, so the same declaration now names it.
    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    let published = rows_with(&fixture, &[moved]).await;
    assert_eq!(
        shape(&published),
        vec![expected(
            "fact",
            "ke_moved",
            "alpha",
            FindingKind::SectionDeleted
        )]
    );
    assert_eq!(
        successors(&published[0]),
        vec!["spec.target/beta"],
        "the successor is the target document's section, not the source's"
    );
    assert_eq!(
        published[0].evidence["auto_repairable"],
        json!(true),
        "the target carries the body the owner cited"
    );
}

/// Two unpublished targets are one `lineage_target_unpublished` row whose evidence lists both.
///
/// This case proves the **aggregation**: the row count and the membership. The collision it prevents
/// is proved separately by `a_duplicated_key_is_refused_by_the_replace`, which feeds the statement
/// layer a duplicated key on purpose — the two together are the claim, and neither alone is.
///
/// Mutation: emit one row per unpublished target and this case sees three rows, two of them sharing a
/// key.
#[tokio::test]
async fn two_unpublished_targets_are_one_row_and_replace_cleanly() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("shared body", "other body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Kept {#kept kind=note}\n\nkept body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_split",
        &entry_payload("ke_split", &anchor(1, Some("alpha")), false),
    )
    .await;

    let declared = settled(
        &fixture,
        "op-late-split",
        vec![
            movement(LineageKind::Split, "alpha", &other("spec.north"), "one"),
            movement(LineageKind::Split, "alpha", &other("spec.south"), "two"),
        ],
    )
    .await;
    let rows = rows_with(&fixture, &[declared]).await;
    assert_eq!(
        shape(&rows),
        vec![
            expected(
                "fact",
                "ke_split",
                "alpha",
                FindingKind::LineageTargetUnpublished
            ),
            expected("fact", "ke_split", "alpha", FindingKind::SectionSplit),
        ],
        "one row for the split and one for both missing targets"
    );
    let unpublished = rows
        .iter()
        .find(|row| row.key.finding_kind == FindingKind::LineageTargetUnpublished.as_str())
        .expect("the unpublished row");
    assert_eq!(
        unpublished.evidence["targets"].as_array().map(Vec::len),
        Some(2),
        "both missing targets are members of the one row"
    );

    expect_ok(
        replace_evidence(&fixture.connection, COLLECTION, DOC, &rows).await,
        "one row per key, so the replace holds",
    );
    let items = expect_ok(
        read_review_items(&fixture.connection, COLLECTION, DOC).await,
        "the stored items",
    );
    assert_eq!(items.len(), rows.len());
}

/// The statement layer itself refuses a duplicated key, which is what the one-row-per-finding rule
/// exists to prevent: two rows of one kind for one section collide on the join key.
///
/// Mutation: emit one row per unpublished target and the computation reaches exactly this refusal, so
/// the aggregation is the fix and this case is its evidence.
#[tokio::test]
async fn a_duplicated_key_is_refused_by_the_replace() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(&fixture, &bytes("alpha body, revised", "beta body")).await;
    insert_entry(
        &fixture.connection,
        "ke_dupe",
        &entry_payload("ke_dupe", &anchor(1, Some("alpha")), false),
    )
    .await;

    let rows = rows_with(&fixture, &[]).await;
    assert_eq!(rows.len(), 1, "the computation emits one row here");
    let duplicated = vec![rows[0].clone(), rows[0].clone()];
    match replace_evidence(&fixture.connection, COLLECTION, DOC, &duplicated).await {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::InternalError,
            "a second row with the same key violates the primary key"
        ),
        SpokeResult::Ok(()) => panic!("a duplicated key must not be written"),
    }
    let items = expect_ok(
        read_review_items(&fixture.connection, COLLECTION, DOC).await,
        "the stored items",
    );
    assert!(
        items.is_empty(),
        "the refused replace wrote nothing, so the document has no evidence at all"
    );
}

/// A binding whose shape contradicts its kind refuses the computation: it is a desync of the record,
/// never a cue to guess.
///
/// Mutation: accept a `Move` whose `target` is absent by falling back to the source document and the
/// case returns findings instead of a refusal.
#[tokio::test]
async fn a_binding_that_contradicts_its_kind_is_refused() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nbeta body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_owner",
        &entry_payload("ke_owner", &anchor(1, Some("alpha")), false),
    )
    .await;
    // The writer refuses this shape, so a desync can only arrive as a record whose content disagrees
    // with what was stored for its operation — another build's record, or a corrupted read. The
    // operation must be settled for the filter below to admit it, which is the point: a settled
    // operation whose bindings contradict their kind is refused, never guessed at.
    let legal = settled(&fixture, "op-settled", vec![rename("alpha", "beta")]).await;
    let desync = LineageRecord {
        operation_id: legal.operation_id.clone(),
        bindings: vec![LineageBinding {
            document: document(),
            from_section: "alpha".to_string(),
            to_section: "beta".to_string(),
            kind: LineageKind::Move,
            target: None,
        }],
    };
    let desync = Retained::new(
        fixture
            .store
            .lineage_ref(
                &mindcore_runtime::knowledge::store::OperationId::bare(&desync.operation_id)
                    .expect("a bare operation id"),
            )
            .expect("the record's ref"),
        desync,
    )
    .expect("a bare record's ref");
    match evidence_for(&fixture.connection, &fixture.store, &document(), &[desync]).await {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::InternalError
        ),
        SpokeResult::Ok(computed) => panic!("a shapeless move must refuse, got {computed:?}"),
    }
}

/// A record whose operation never settled declares nothing, and the same record declares once its
/// operation settles — that is the whole difference between an intention and a publication.
///
/// Mutation: drop the `settled_outcome` filter and the first phase's removal turns `intentional`.
#[tokio::test]
async fn an_unsettled_records_declaration_counts_for_nothing() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nbeta body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_owner",
        &entry_payload("ke_owner", &anchor(1, Some("alpha")), false),
    )
    .await;

    // Retained for an operation this store never decided: the record exists, the declaration does
    // not.
    let intention = LineageRecord {
        operation_id: "op-discarded".to_string(),
        bindings: vec![delete("alpha")],
    };
    fixture
        .store
        .write_lineage(&intention)
        .await
        .expect("the retained record");
    let undeclared = rows_with(&fixture, std::slice::from_ref(&intention)).await;
    assert_eq!(
        shape(&undeclared),
        vec![expected(
            "fact",
            "ke_owner",
            "alpha",
            FindingKind::SectionDeleted
        )],
        "an undecided operation's delete is not a declaration"
    );
    assert_eq!(
        undeclared[0].evidence["intentional"],
        json!(false),
        "a discarded write cannot make a later removal intentional"
    );

    // The same record, now the one its operation published with: it declares.
    let attempt = fixture.store.begin_attempt().await.expect("a live attempt");
    let target = other("spec.elsewhere");
    let candidate = fixture
        .store
        .stage(StageRequest {
            document: &target,
            path: "docs/spec.elsewhere",
            bytes: b"---\ncanonical_path: docs/spec.elsewhere\nsummary: Elsewhere\n---\n\n\
                     # Elsewhere\n\n## Body {#body kind=note}\n\nelsewhere\n",
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("the staged target");
    fixture
        .store
        .publish_batch(
            "op-discarded",
            &attempt,
            std::slice::from_ref(&candidate),
            Some(&intention),
            false,
        )
        .await
        .expect("the deciding batch");
    expect_ok(settled_operations(&fixture), "the settlement");

    let declared = rows_with(&fixture, &[intention]).await;
    assert_eq!(
        declared[0].evidence["intentional"],
        json!(true),
        "the settled operation's record is the declaration"
    );
}

/// An anchor citing a version the document never had is unclassifiable, not "no drift": the call
/// produces no finding for it and reports it (compass D25), so the caller's existing rows are left
/// alone and the anchor is named rather than silently dropped.
///
/// Mutation: cache the missing version as an empty shape and the case answers an empty finding set
/// with nothing reported, which would erase the owner's rows on the next replace.
#[tokio::test]
async fn an_anchor_citing_a_missing_version_is_reported_not_produced() {
    let fixture = fixture().await;
    let version = drifted(&fixture).await;
    insert_entry(
        &fixture.connection,
        "ke_future",
        &entry_payload("ke_future", &anchor(version + 7, Some("alpha")), false),
    )
    .await;
    match evidence_for(&fixture.connection, &fixture.store, &document(), &[]).await {
        SpokeResult::Ok(computed) => {
            assert!(
                computed.rows.is_empty(),
                "an unclassifiable anchor produces no finding, got {:?}",
                computed.rows
            );
            assert_eq!(
                computed.unclassifiable.len(),
                1,
                "the anchor citing a version the document never had is reported"
            );
            assert_eq!(
                computed.unclassifiable[0].version,
                version + 7,
                "the report names the cited version"
            );
        }
        SpokeResult::Reject(reject) => {
            panic!("a missing version is reported, not refused, got {reject:?}")
        }
    }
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
        &fixture.connection,
        "ke_fact",
        &entry_payload("ke_fact", &anchor(1, Some("alpha")), false),
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_copy",
        &entry_payload("ke_copy", &anchor(1, Some("alpha")), true),
    )
    .await;
    let rows = evidence(&fixture).await;
    assert_eq!(
        shape(&rows),
        vec![
            expected(
                "adopted_copy",
                "ke_copy",
                "alpha",
                FindingKind::SectionModified
            ),
            expected("fact", "ke_fact", "alpha", FindingKind::SectionModified),
        ]
    );
    expect_ok(
        replace_evidence(&fixture.connection, COLLECTION, DOC, &rows).await,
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
        &fixture.connection,
        "ke_whole",
        &entry_payload("ke_whole", &anchor(1, None), false),
    )
    .await;
    let rows = evidence(&fixture).await;
    assert_eq!(
        shape(&rows),
        vec![expected(
            "fact",
            "ke_whole",
            "",
            FindingKind::DocumentModified
        )]
    );
    assert_eq!(rows[0].key.document_version, version as i64);
    assert_eq!(
        rows[0].compiler_version,
        mindcore_runtime::knowledge::VERSION,
        "evidence is stamped with the compiler that produced it"
    );
}

/// A **qualified** operation's record declares after its batch settles and not before, which the bare
/// path cannot show: the record's `operation_id` string is the qualified spelling, so rebuilding a bare
/// id from it names a different operation and the declaration would be dropped silently.
///
/// Mutation: build the filter's id with `OperationId::bare` from the record string and the phase after
/// settlement still reads `intentional: false`.
#[tokio::test]
async fn a_qualified_operations_record_declares_only_after_it_settles() {
    use mindcore_runtime::knowledge::store::operation_id;

    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nbeta body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_qualified",
        &entry_payload("ke_qualified", &anchor(1, Some("alpha")), false),
    )
    .await;

    let operation = operation_id("peer.acme", "request-7").expect("a qualified operation id");
    let reference = fixture
        .store
        .lineage_ref(&operation)
        .expect("the qualified lineage ref");
    assert_eq!(
        reference.matches('/').count(),
        "refs/mindcore/lineage/".matches('/').count() + 1,
        "the ref carries two operation segments, so the bare spelling is not recoverable from it"
    );
    let record = LineageRecord {
        operation_id: operation.key(),
        bindings: vec![delete("alpha")],
    };
    fixture
        .store
        .write_lineage(&record)
        .await
        .expect("the retained record");
    let retained = Retained::new(reference.clone(), record.clone())
        .expect("the qualified ref and spelling agree");

    let before = rows_with_retained(&fixture, std::slice::from_ref(&retained)).await;
    assert_eq!(
        before[0].evidence["intentional"],
        json!(false),
        "an undecided qualified operation declares nothing"
    );

    let attempt = fixture.store.begin_attempt().await.expect("a live attempt");
    let target = other("spec.elsewhere");
    let candidate = fixture
        .store
        .stage(StageRequest {
            document: &target,
            path: "docs/spec.elsewhere",
            bytes: b"---\ncanonical_path: docs/spec.elsewhere\nsummary: Elsewhere\n---\n\n\
                     # Elsewhere\n\n## Body {#body kind=note}\n\nelsewhere\n",
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("the staged target");
    fixture
        .store
        .publish_batch_typed(
            &operation,
            &attempt,
            std::slice::from_ref(&candidate),
            Some(&record),
            false,
        )
        .await
        .expect("the typed batch");
    expect_ok(settled_operations(&fixture), "the settlement");
    assert!(
        fixture
            .store
            .settled_for_ref(&reference)
            .expect("the settlement read"),
        "the qualified ref is settled"
    );

    let after = rows_with_retained(&fixture, &[retained]).await;
    assert_eq!(
        after[0].evidence["intentional"],
        json!(true),
        "the settled qualified operation's record is the declaration"
    );
}

/// Every kind the computation emits is accepted by a consumer that switches on the kind, and each one
/// reaches a stored review item — `document_modified` included, which §3.2 defines outside the drift
/// ADR's table.
///
/// The switch is exhaustive over the enum and carries no wildcard: a new variant is a compile error
/// here, which is the whole point of the enum over a list of strings.
#[tokio::test]
async fn every_emitted_kind_is_accepted_by_a_consumer() {
    /// A consumer's own routing, exhaustive by construction.
    fn route(kind: FindingKind) -> &'static str {
        match kind {
            FindingKind::SectionModified => "modified",
            FindingKind::DocumentModified => "document",
            FindingKind::SectionDeleted => "deleted",
            FindingKind::SectionSplit => "split",
            FindingKind::LineageTargetUnpublished => "unpublished",
        }
    }

    // Each kind is producible and storable, so the table is not a list of names without producers.
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nbeta body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_whole",
        &entry_payload("ke_whole", &anchor(1, None), false),
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_gone",
        &entry_payload("ke_gone", &anchor(1, Some("alpha")), false),
    )
    .await;
    let declared = settled(&fixture, "op-kinds", vec![delete("alpha")]).await;
    let rows = rows_with(&fixture, &[declared]).await;
    let produced: Vec<&str> = rows
        .iter()
        .map(|row| row.key.finding_kind.as_str())
        .collect();
    assert!(
        produced.contains(&FindingKind::DocumentModified.as_str()),
        "the document-level anchor produces document_modified"
    );
    assert!(produced.contains(&FindingKind::SectionDeleted.as_str()));
    assert_eq!(route(FindingKind::DocumentModified), "document");
    for kind in &produced {
        let parsed = FindingKind::parse(kind)
            .unwrap_or_else(|| panic!("{kind} is emitted but FindingKind has no spelling for it"));
        assert!(!route(parsed).is_empty(), "{kind} is routed");
    }
    expect_ok(
        replace_evidence(&fixture.connection, COLLECTION, DOC, &rows).await,
        "a document-level finding stores under the empty section id",
    );
    let stored = expect_ok(
        read_review_items(&fixture.connection, COLLECTION, DOC).await,
        "the stored items",
    );
    assert!(
        stored.iter().any(|item| item.evidence.key.finding_kind
            == FindingKind::DocumentModified.as_str()
            && item.evidence.key.section_id.is_empty()),
        "the document-level row round-trips with its empty section id"
    );
}

/// The anchor survives the real serialisation path: written through the port's `put`, read back
/// through `knowledge_entry_from_wire`, and classified from the stored payload by the computation.
///
/// This is the shared contract Task 4 and Task 6 will read, so the shape is proven by the codec and
/// the statement layer rather than by a hand-written fixture.
///
/// Mutation: read the anchor from a member the codec drops (for example the anchor's `section` from a
/// top-level key instead of `extensions.mindcore`) and the round-trip below finds nothing to
/// classify.
#[tokio::test]
async fn an_anchor_written_through_the_port_round_trips_and_classifies() {
    use std::collections::HashMap;
    use std::num::NonZeroU64;

    use mindcore_base::ir::wire::{knowledge_entry_from_wire, knowledge_entry_to_wire};
    use mindcore_base::knowledge::KnowledgeScope;
    use mindcore_sqlite::ScopedKnowledgeStore;
    use spoke_operations::KnowledgeEntryPort;
    use spoke_schemas::knowledge_entry::{
        ExtensionKey, KnowledgeEntryBody, KnowledgeEntryCanonicalName,
    };
    use spoke_schemas::KnowledgeEntry;

    let fixture = fixture().await;
    let version = drifted(&fixture).await;
    let connection = fixture.connection.clone();
    let port = ScopedKnowledgeStore::new(connection.clone(), KnowledgeScope::new(COLLECTION));

    let anchor_extension = json!({
        "mindcore": {"document_anchor": anchor(1, Some("alpha"))},
    });
    let mut entry = KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: Some("an anchored fact".to_string()),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: KnowledgeEntryCanonicalName::try_from("ke_wire name".to_string())
            .expect("non-empty canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: "ke_wire".to_string(),
        entry_type: "claim".to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: None,
        schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": "docs/spec.source",
                "extensions": anchor_extension,
            }))
            .expect("the anchor shape parses"),
        ),
        status: "confirmed".to_string(),
        updated_at: None,
    };
    entry.extensions.insert(
        ExtensionKey::try_from("mindcore").expect("a valid namespace"),
        serde_json::from_value(json!({"probe": true})).expect("an extension object"),
    );
    let written = expect_ok(
        port.put_knowledge_entry(entry, None).await,
        "the anchored entry",
    );

    // The codec the served read uses must reproduce the anchor unchanged...
    let (wire_version, ir) =
        knowledge_entry_from_wire(serde_json::to_value(&written).expect("the entry serialises"))
            .expect("the stored entry is a wire entry");
    let round_tripped = knowledge_entry_to_wire(wire_version, ir);
    assert_eq!(
        round_tripped["source_anchor"]["extensions"]["mindcore"]["document_anchor"],
        anchor(1, Some("alpha")),
        "the anchor survives the wire round trip"
    );

    // ...and the computation classifies the owner from the stored payload alone.
    let stored = match sqlx::query_scalar::<_, String>(
        "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind("ke_wire")
    .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    {
        Ok(payload) => payload,
        Err(error) => panic!("the stored payload: {error}"),
    };
    assert!(
        stored.contains("document_anchor"),
        "the anchor is kept in the row, not only in the response"
    );
    let rows = rows_with(&fixture, &[]).await;
    assert_eq!(
        shape(&rows),
        vec![expected(
            "fact",
            "ke_wire",
            "alpha",
            FindingKind::SectionModified
        )],
        "the round-tripped anchor classifies exactly as the fixture's did"
    );
    assert_eq!(rows[0].key.document_version, version as i64);
}

/// Dismiss and accept two findings, drop the whole derived set, rebuild: both decisions survive with
/// no reopened item and no duplicate review row.
///
/// Mutation: let [`rebuild`] clear `finding_review_decisions` (or name it in the drop list) and both
/// items come back with no decision; let it append rather than replace and the item count doubles.
#[tokio::test]
async fn a_rebuild_keeps_every_decision_joined_and_duplicates_nothing() {
    let fixture = fixture().await;
    let version = drifted(&fixture).await;
    for owner in ["ke_dismissed", "ke_accepted"] {
        insert_entry(
            &fixture.connection,
            owner,
            &entry_payload(owner, &anchor(1, Some("alpha")), false),
        )
        .await;
    }
    let rows = evidence(&fixture).await;
    assert_eq!(rows.len(), 2, "both owners drift on the edited section");

    expect_ok(
        replace_evidence(&fixture.connection, COLLECTION, DOC, &rows).await,
        "the evidence",
    );
    let mut rows = rows;
    rows.sort_by_key(|row| row.key.owner_identity.to_string());
    for (row, status) in rows
        .iter()
        .zip([DecisionStatus::Dismissed, DecisionStatus::Accepted])
    {
        expect_ok(
            write_decision(
                &fixture.connection,
                &Decision {
                    key: row.key.clone(),
                    status,
                    reviewer: "caller_wren".to_string(),
                    decided_at: "2026-12-01T10:00:00.000Z".to_string(),
                    note: Some(format!("reviewed {}", row.key.owner_identity)),
                },
            )
            .await,
            "the decision",
        );
    }
    let decided = expect_ok(
        read_decisions(&fixture.connection, COLLECTION, DOC).await,
        "the decisions before the rebuild",
    );
    assert_eq!(decided.len(), 2);
    let rows_before = decision_rows(&fixture.connection).await;
    assert_eq!(rows_before.len(), 2);

    expect_ok(
        drop_derived(&fixture.connection).await,
        "drop the derived set",
    );
    let rebuilt = expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &[]).await,
        "the rebuild",
    );

    assert_eq!(rebuilt.items.len(), 2, "no duplicate review item");
    let statuses: Vec<DecisionStatus> = rebuilt
        .items
        .iter()
        .map(|item| {
            item.decision
                .as_ref()
                .expect("a surviving decision joins the recomputed evidence")
                .status
        })
        .collect();
    assert!(
        statuses.contains(&DecisionStatus::Dismissed)
            && statuses.contains(&DecisionStatus::Accepted),
        "both decisions are joined with the status a reviewer left: {statuses:?}"
    );
    for item in &rebuilt.items {
        assert_eq!(
            item.evidence.key.document_version, version as i64,
            "the recompute produced the same head key"
        );
    }
    assert!(rebuilt.orphaned.is_empty(), "nothing was orphaned");
    assert_eq!(
        decision_rows(&fixture.connection).await,
        rows_before,
        "every decision row is byte-identical, timestamp included"
    );
    assert_eq!(
        expect_ok(
            read_decisions(&fixture.connection, COLLECTION, DOC).await,
            "the decisions after the rebuild"
        ),
        decided,
        "every decision row is unchanged, not reopened"
    );
}

/// A decision on a key the recompute no longer produces stays in its table and is reported orphaned:
/// once because the owner went away, once because the document version advanced.
///
/// Mutation: delete orphaned decisions in [`rebuild`] (or carry them forward onto the new key) and
/// the retained-row assertion or the "no decision on the new item" assertion fails.
#[tokio::test]
async fn a_decision_without_evidence_is_retained_and_reported_orphaned() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(&fixture, &bytes("alpha body, revised", "beta body")).await;
    for owner in ["ke_version", "ke_owner"] {
        insert_entry(
            &fixture.connection,
            owner,
            &entry_payload(owner, &anchor(1, Some("alpha")), false),
        )
        .await;
    }
    let rows = evidence(&fixture).await;
    expect_ok(
        replace_evidence(&fixture.connection, COLLECTION, DOC, &rows).await,
        "the evidence",
    );
    for row in &rows {
        expect_ok(
            write_decision(
                &fixture.connection,
                &Decision {
                    key: row.key.clone(),
                    status: DecisionStatus::Dismissed,
                    reviewer: "caller_wren".to_string(),
                    decided_at: "2026-12-01T10:00:00.000Z".to_string(),
                    note: None,
                },
            )
            .await,
            "the v2 decision",
        );
    }
    let decided = expect_ok(
        read_decisions(&fixture.connection, COLLECTION, DOC).await,
        "the decisions before the rebuild",
    );
    assert_eq!(decided.len(), 2);
    let rows_before = decision_rows(&fixture.connection).await;

    // One owner's anchor goes away, and the document moves to a new version: neither decision's key
    // is produced by any later recompute.
    write_anchor(
        &fixture.connection,
        "ke_owner",
        &unanchored_payload("ke_owner"),
    )
    .await;
    publish(&fixture, &bytes("alpha body, revised again", "beta body")).await;

    let rebuilt = expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &[]).await,
        "the rebuild",
    );
    assert_eq!(
        rebuilt.items.len(),
        1,
        "one finding survives at the new version"
    );
    assert_eq!(
        rebuilt.items[0].evidence.key.document_version, 3,
        "the key names the new version"
    );
    assert!(
        rebuilt.items[0].decision.is_none(),
        "a decision is not carried forward to a new version's key"
    );
    assert_eq!(
        rebuilt.orphaned.len(),
        2,
        "both old decisions are reported orphaned"
    );
    assert!(
        rebuilt
            .orphaned
            .iter()
            .all(|decision| decision.key.document_version == 2),
        "every orphan still names the v2 key it was decided on"
    );
    assert_eq!(
        expect_ok(
            read_decisions(&fixture.connection, COLLECTION, DOC).await,
            "the retained decisions"
        ),
        decided,
        "an orphan is retained, never deleted"
    );
    assert_eq!(
        decision_rows(&fixture.connection).await,
        rows_before,
        "the retained orphan is byte-identical, timestamp included"
    );
}

/// A rebuild that runs twice changes no decision row: the join is read-only, so the second pass is
/// the same answer.
///
/// Mutation: rebuild the decision rows from the joined items (re-stamping `decided_at`) and the
/// row snapshot after the first pass differs from the one before it.
#[tokio::test]
async fn a_second_rebuild_changes_no_decision_row() {
    let fixture = fixture().await;
    drifted(&fixture).await;
    insert_entry(
        &fixture.connection,
        "ke_stable",
        &entry_payload("ke_stable", &anchor(1, Some("alpha")), false),
    )
    .await;
    let rows = evidence(&fixture).await;
    expect_ok(
        replace_evidence(&fixture.connection, COLLECTION, DOC, &rows).await,
        "the evidence",
    );
    expect_ok(
        write_decision(
            &fixture.connection,
            &Decision {
                key: rows[0].key.clone(),
                status: DecisionStatus::Acknowledged,
                reviewer: "caller_wren".to_string(),
                decided_at: "2026-12-01T10:00:00.000Z".to_string(),
                note: Some("kept".to_string()),
            },
        )
        .await,
        "the decision",
    );

    let before_first = decision_rows(&fixture.connection).await;
    let first = expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &[]).await,
        "the first rebuild",
    );
    assert_eq!(first.items.len(), 1);
    assert_eq!(
        first.items[0]
            .decision
            .as_ref()
            .map(|decision| decision.status),
        Some(DecisionStatus::Acknowledged)
    );
    let after_first = decision_rows(&fixture.connection).await;
    assert_eq!(
        after_first, before_first,
        "the first run wrote no decision row, timestamp included"
    );

    let second = expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &[]).await,
        "the second rebuild",
    );
    assert_eq!(second.items.len(), first.items.len(), "no duplicate item");
    assert_eq!(second.orphaned, first.orphaned);
    assert_eq!(
        decision_rows(&fixture.connection).await,
        before_first,
        "the second run wrote nothing"
    );
}

// ── The inbound index and the successor refresh (§5) ──────────────────────────────────────────

use mindcore_runtime::spoke::entry::evidence::{read_findings, refresh, retained, ProjectedShape};
use mindcore_sqlite::derived_views::read_inbound;

/// The shapes a document's **projection** holds: each version's `sections` fingerprints plus its
/// `documents.span_digest`, composed once per published version.
///
/// `record` is the projection's own compile — the one a refresh must not repeat — and `shape_of` is
/// the read a refresh receives in its place. A version the fixture never composed is refused, as a
/// projection with no row for it would be.
#[derive(Default)]
struct Projection {
    shapes: std::collections::BTreeMap<(String, String, u64), ProjectedShape>,
}

impl Projection {
    async fn record(&mut self, fixture: &Fixture, document: &DocumentRef, version: u64) {
        let bytes = fixture
            .store
            .blob(&DocumentVersion {
                document: document.clone(),
                version,
            })
            .await
            .expect("the published version the projection compiles");
        let compiled = mindcore_runtime::knowledge::compiler::compile(&bytes);
        self.shapes.insert(
            (
                document.collection.clone(),
                document.entry_id.clone(),
                version,
            ),
            ProjectedShape {
                digest: compiled.digest,
                fingerprints: compiled
                    .sections
                    .into_iter()
                    .map(|section| (section.id, section.fingerprint))
                    .collect(),
            },
        );
    }

    fn shape_of(&self, document: &DocumentRef, version: u64) -> SpokeResult<ProjectedShape> {
        match self.shapes.get(&(
            document.collection.clone(),
            document.entry_id.clone(),
            version,
        )) {
            Some(shape) => SpokeResult::Ok(shape.clone()),
            None => SpokeResult::Reject(spoke_operations::SpokeReject {
                code: spoke_operations::SpokeRejectCode::InternalError,
                message: format!(
                    "{}:{}@{version} has no projected row",
                    document.collection, document.entry_id
                ),
                details: None,
            }),
        }
    }
}

/// A refresh's `shape_of`: one projection read per document and version.
fn shape_of(
    projection: &Projection,
) -> impl Fn(&DocumentRef, u64) -> std::future::Ready<SpokeResult<ProjectedShape>> + '_ {
    move |document, version| std::future::ready(projection.shape_of(document, version))
}

/// The whole document's own evidence rows in their stored key form.
#[allow(clippy::type_complexity)]
async fn key_rows(
    connection: &ConnectionHandle,
    document: &DocumentRef,
) -> Vec<(String, String, String, String, String, String, String, i64)> {
    sqlx::query_as(
        "SELECT collection, owner_kind, owner_identity, document_collection, document_entry_id, \
                section_id, finding_kind, document_version FROM finding_evidence \
         WHERE document_collection = ? AND document_entry_id = ? \
         ORDER BY collection, owner_kind, owner_identity, section_id, finding_kind, document_version",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the stored keys")
}

/// One stored finding as `(kind, its whole detail object)`, so a case asserts the exact field set
/// rather than searching for one member.
async fn details(connection: &ConnectionHandle, document: &DocumentRef) -> Vec<(String, Value)> {
    let rows = expect_ok(
        read_review_items(connection, &document.collection, &document.entry_id).await,
        "the stored items",
    );
    rows.into_iter()
        .map(|item| (item.evidence.key.finding_kind, item.evidence.evidence))
        .collect()
}

/// A committed version's bytes, so "the source was not rewritten" is checked against the store.
async fn version_blob(fixture: &Fixture, document: &DocumentRef, version: u64) -> Vec<u8> {
    fixture
        .store
        .blob(&DocumentVersion {
            document: document.clone(),
            version,
        })
        .await
        .expect("the published version")
}

/// A source document's head commit, so "no new version was published" is checked too.
fn head_commit(fixture: &Fixture, document: &DocumentRef) -> (String, u64) {
    let head = fixture
        .store
        .head_attribution(document)
        .expect("the head")
        .expect("a live head");
    (head.commit, head.head.version)
}

/// The source every case moves a section out of: `alpha` anchored at v1, gone from the head at v2.
///
/// Returns the target document the section was declared into.
async fn moved_out(fixture: &Fixture) -> DocumentRef {
    publish(fixture, &bytes("shared body", "beta body")).await;
    publish(
        fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nbeta body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_moved",
        &entry_payload("ke_moved", &anchor(1, Some("alpha")), false),
    )
    .await;
    let target = other("spec.target");
    settled(
        fixture,
        "op-move",
        vec![movement(LineageKind::Move, "alpha", &target, "beta")],
    )
    .await;
    target
}

/// A move whose target publishes **late**: the source's findings are recomputed from the source's
/// projected shape when the target's projection advances, and the source is never compiled.
///
/// The blob tally is the proof for the source's own document: it is reset immediately before the
/// refresh, so a refresh that recompiled the source — the way `rebuild` does — would count one.
/// The target is a different document, so its own read is not a source compile and is counted
/// separately.
///
/// Mutation: call `rebuild` in `refresh` (or let `Shapes` compile the source's head) and
/// `blob_reads_for(source)` is no longer zero; ignore the advanced list and the successor never
/// resolves.
#[tokio::test]
async fn a_late_target_publication_refreshes_the_source_without_compiling_it() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;

    expect_ok(
        rebuild(
            &fixture.connection,
            &fixture.store,
            &document(),
            &expect_ok(retained(&fixture.store).await, "the retained records"),
        )
        .await,
        "the source's projection",
    );
    let unpublished = details(&fixture.connection, &document()).await;
    assert!(
        unpublished
            .iter()
            .any(|(kind, _)| kind == FindingKind::LineageTargetUnpublished.as_str()),
        "the target cannot show the successor yet: {unpublished:?}"
    );

    let source_keys = key_rows(&fixture.connection, &document()).await;
    let source_bytes = version_blob(&fixture, &document(), 2).await;
    let source_head = head_commit(&fixture, &document());

    // The target publishes; its advance is the refresh's trigger.
    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;
    fixture.store.reset_blob_reads();
    let refreshed = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(target.clone(), 1)],
            shape_of(&projection),
        )
        .await,
        "the refresh after the target published",
    );
    let source_compiles = fixture.store.blob_reads_for(&document());
    assert_eq!(refreshed.len(), 1, "the source is the one refreshed");

    // The successor is published, and the row is a **recomputed** one: the whole field set of a
    // `section_deleted` finding, with no `targets` left over from its unpublished companion.
    let published = details(&fixture.connection, &document()).await;
    assert_eq!(
        published.len(),
        1,
        "one row after the refresh: {published:?}"
    );
    assert_eq!(published[0].0, FindingKind::SectionDeleted.as_str());
    assert_eq!(
        published[0].1,
        json!({
            "anchor_version": 1,
            "successors": [{"collection": COLLECTION, "entry_id": "spec.target", "section": "beta"}],
            "intentional": false,
            "auto_repairable": true,
        }),
        "the published deletion carries its successor and no unpublished member"
    );

    // The source document's own history is untouched: no compile of it, no new version.
    assert_eq!(
        version_blob(&fixture, &document(), 2).await,
        source_bytes,
        "the source's committed bytes are unchanged"
    );
    assert_eq!(
        head_commit(&fixture, &document()),
        source_head,
        "no new source version was published"
    );
    let after = key_rows(&fixture.connection, &document()).await;
    let survivor = after
        .iter()
        .find(|row| row.6 == "section_deleted")
        .expect("the deletion survives the refresh");
    assert!(
        source_keys.contains(survivor),
        "the deletion keeps its exact key across the refresh: {survivor:?}"
    );
    let dropped: Vec<_> = source_keys
        .iter()
        .filter(|row| !after.contains(row))
        .collect();
    assert_eq!(dropped.len(), 1, "exactly one finding is gone: {dropped:?}");
    assert_eq!(
        dropped[0].6,
        FindingKind::LineageTargetUnpublished.as_str(),
        "the target published, so that finding is the one that clears"
    );
    assert_eq!(
        dropped[0].7, 2,
        "the cleared finding named the source's own version, never the target's"
    );
    assert_eq!(
        source_compiles, 0,
        "the refresh compiled no source: a recompile of it would be one blob read"
    );
}

/// A **split** names the source as one of its own targets: the successor published inside the
/// source is resolved from the source's projected head, so the refresh still compiles nothing.
///
/// The other document's advance is what triggers the refresh, which is the case that would compile
/// the source if the same-document target were resolved through the store.
///
/// Mutation: resolve the source target through `Shapes::at` instead of the projection and
/// `blob_reads_for(source)` is non-zero.
#[tokio::test]
async fn a_split_with_a_same_document_target_compiles_no_source() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("shared body", "beta body")).await;
    // The head keeps the split's same-document successor and drops its source section.
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## One {#one kind=note}\n\nshared body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_split",
        &entry_payload("ke_split", &anchor(1, Some("alpha")), false),
    )
    .await;
    let south = other("spec.south");
    settled(
        &fixture,
        "op-self-split",
        vec![
            movement(LineageKind::Split, "alpha", &document(), "one"),
            movement(LineageKind::Split, "alpha", &south, "two"),
        ],
    )
    .await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    expect_ok(
        rebuild(
            &fixture.connection,
            &fixture.store,
            &document(),
            &expect_ok(retained(&fixture.store).await, "the retained records"),
        )
        .await,
        "the source's projection",
    );

    // The **other** document advances: `south` publishes its successor.
    publish_document(
        &fixture,
        &south,
        b"---\ncanonical_path: docs/spec.south\nsummary: South\n---\n\n\
          # South\n\n## Two {#two kind=note}\n\nbeta body\n",
    )
    .await;
    projection.record(&fixture, &south, 1).await;
    fixture.store.reset_blob_reads();
    let refreshed = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(south.clone(), 1)],
            shape_of(&projection),
        )
        .await,
        "the refresh after the other document published",
    );
    assert_eq!(refreshed.len(), 1, "the split's source is refreshed");
    // The same-document successor is resolved from the projection, so the source is not compiled.
    // The tally is read *after* the classification that resolves both successors, which is the only
    // place the source's shape could be read from the store — `refresh` alone would never ask.
    assert_eq!(
        fixture.store.blob_reads_for(&document()),
        0,
        "the same-document successor was served from the projection"
    );

    // Both halves of the split are published now: one row, both successors, no companion.
    let rows = details(&fixture.connection, &document()).await;
    assert_eq!(rows.len(), 1, "one row: {rows:?}");
    assert_eq!(rows[0].0, FindingKind::SectionSplit.as_str());
    let mut entries: Vec<&str> = rows[0].1["successors"]
        .as_array()
        .expect("the successor list")
        .iter()
        .map(|successor| successor["entry_id"].as_str().expect("an entry id"))
        .collect();
    entries.sort_unstable();
    assert_eq!(entries, vec![DOC, "spec.south"]);

    // The same claim through the full recompute: a rebuild is allowed to compile its own document,
    // so the tally is not the proof here — `evidence_for` classifies the same-document successor
    // against the head it just compiled, which is also this document. The proof is the refresh
    // above, whose only shapes are the projection's.
}

/// Every successor of a split is carried, whichever one publishes: the row lists all published
/// targets and the unpublished companion lists only the rest.
///
/// Mutation: declare one successor per section (a `find` instead of a group) and the second
/// published target is dropped and the first wrongly listed as unpublished.
#[tokio::test]
async fn a_split_keeps_every_successor_across_two_advances() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("shared body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Kept {#kept kind=note}\n\nkept body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_split",
        &entry_payload("ke_split", &anchor(1, Some("alpha")), false),
    )
    .await;
    let north = other("spec.north");
    let south = other("spec.south");
    settled(
        &fixture,
        "op-two-way-split",
        vec![
            movement(LineageKind::Split, "alpha", &north, "one"),
            movement(LineageKind::Split, "alpha", &south, "two"),
        ],
    )
    .await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    expect_ok(
        rebuild(
            &fixture.connection,
            &fixture.store,
            &document(),
            &expect_ok(retained(&fixture.store).await, "the retained records"),
        )
        .await,
        "the source's projection",
    );

    // North publishes first: one published successor, south still missing.
    publish_document(
        &fixture,
        &north,
        b"---\ncanonical_path: docs/spec.north\nsummary: North\n---\n\n\
          # North\n\n## One {#one kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &north, 1).await;
    expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(north.clone(), 1)],
            shape_of(&projection),
        )
        .await,
        "the refresh after north published",
    );
    let after_north = details(&fixture.connection, &document()).await;
    let split_row = &after_north
        .iter()
        .find(|(kind, _)| kind == FindingKind::SectionSplit.as_str())
        .expect("the split row")
        .1;
    assert_eq!(
        split_row["successors"].as_array().map(Vec::len),
        Some(1),
        "north is published: {split_row:?}"
    );
    assert_eq!(split_row["successors"][0]["entry_id"], "spec.north");
    let unpublished = &after_north
        .iter()
        .find(|(kind, _)| kind == FindingKind::LineageTargetUnpublished.as_str())
        .expect("the unpublished row")
        .1;
    assert_eq!(
        unpublished["targets"].as_array().map(Vec::len),
        Some(1),
        "only south is missing: {unpublished:?}"
    );
    assert_eq!(unpublished["targets"][0]["entry_id"], "spec.south");

    // South publishes too: both successors are listed and the companion is gone.
    publish_document(
        &fixture,
        &south,
        b"---\ncanonical_path: docs/spec.south\nsummary: South\n---\n\n\
          # South\n\n## Two {#two kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &south, 1).await;
    expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(south, 1)],
            shape_of(&projection),
        )
        .await,
        "the refresh after south published",
    );
    let after_south = details(&fixture.connection, &document()).await;
    assert_eq!(
        after_south.len(),
        1,
        "both successors published, so only the split row is left: {after_south:?}"
    );
    assert_eq!(after_south[0].0, FindingKind::SectionSplit.as_str());
    let mut entries: Vec<&str> = after_south[0].1["successors"]
        .as_array()
        .expect("the successor list")
        .iter()
        .map(|successor| successor["entry_id"].as_str().expect("an entry id"))
        .collect();
    entries.sort_unstable();
    assert_eq!(entries, vec!["spec.north", "spec.south"]);
    assert_eq!(
        after_south[0].1,
        json!({
            "anchor_version": 1,
            "successors": [
                {"collection": COLLECTION, "entry_id": "spec.north", "section": "one"},
                {"collection": COLLECTION, "entry_id": "spec.south", "section": "two"},
            ],
        }),
        "a split carries its whole successor set and no repair flag"
    );
}

/// A section that **came back with changed content** is `section_modified`, and a later target
/// advance must not rewrite it into a deletion or orphan its decision.
///
/// Mutation: refresh any section that once had a declared target, whatever its current finding, and
/// this row turns `section_deleted` and the decision is orphaned.
#[tokio::test]
async fn a_present_section_keeps_its_modified_finding_across_a_target_advance() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("shared body", "beta body")).await;
    // `alpha` is back in the head with a different body: the owner that cited v1 sees drift.
    publish(&fixture, &bytes("shared body, revised", "beta body")).await;
    insert_entry(
        &fixture.connection,
        "ke_kept",
        &entry_payload("ke_kept", &anchor(1, Some("alpha")), false),
    )
    .await;
    let target = other("spec.target");
    // The declaration still names `alpha`, but the head carries it, so no deletion is produced.
    settled(
        &fixture,
        "op-stale-move",
        vec![movement(LineageKind::Move, "alpha", &target, "beta")],
    )
    .await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    let first = expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's projection",
    );
    assert_eq!(first.items.len(), 1);
    assert_eq!(
        first.items[0].evidence.key.finding_kind,
        FindingKind::SectionModified.as_str()
    );
    expect_ok(
        write_decision(
            &fixture.connection,
            &Decision {
                key: first.items[0].evidence.key.clone(),
                status: DecisionStatus::Dismissed,
                reviewer: "caller_wren".to_string(),
                decided_at: "2026-12-01T10:00:00.000Z".to_string(),
                note: Some("kept".to_string()),
            },
        )
        .await,
        "the decision",
    );

    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;
    let refreshed = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(target, 1)],
            shape_of(&projection),
        )
        .await,
        "the refresh",
    );

    assert_eq!(refreshed.len(), 1);
    assert_eq!(
        refreshed[0].items.len(),
        1,
        "the modified finding is the only one: {:?}",
        refreshed[0].items
    );
    assert_eq!(
        refreshed[0].items[0].evidence.key.finding_kind,
        FindingKind::SectionModified.as_str(),
        "a section the head carries is not a deletion"
    );
    assert_eq!(
        refreshed[0].items[0].decision.as_ref().map(|d| d.status),
        Some(DecisionStatus::Dismissed),
        "its decision still joins"
    );
    assert!(refreshed[0].orphaned.is_empty());
}

/// A source finding read **ensures** each bound target before it recomputes, and the read's own
/// classification reads the target's head from the store — so the ensure must publish the target for
/// the successor to resolve.
///
/// The callback is the whole difference: before it runs, the target has no head (`Shapes::head`
/// answers `None`); after it, the target has a head carrying the successor. Recomputing first
/// therefore produces the unpublished finding, which is exactly the assertion below.
///
/// Mutation: run the recompute before the `ensure` loop and the deletion lists no successor.
#[tokio::test]
async fn a_source_read_ensures_each_bound_target_before_it_recomputes() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's first projection",
    );
    // The target has published nothing: a recompute before `ensure` would see no successor.
    assert!(
        fixture
            .store
            .head(&target)
            .await
            .expect("the target head")
            .is_none(),
        "the target must not be published yet"
    );

    let body: &[u8] = b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
                        # Target\n\n## Beta {#beta kind=note}\n\nshared body\n";
    let ensured_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let read = expect_ok(
        read_findings(
            &fixture.connection,
            &fixture.store,
            &document(),
            {
                let store = Arc::clone(&fixture.store);
                let ensured_calls = Arc::clone(&ensured_calls);
                move |ensured| {
                    let ensured = ensured.clone();
                    let ensured_calls = Arc::clone(&ensured_calls);
                    let store = Arc::clone(&store);
                    async move {
                        ensured_calls
                            .lock()
                            .expect("the tally")
                            .push(ensured.clone());
                        // The seam's work: publish the target, which is what the recompute reads.
                        let attempt = store.begin_attempt().await.expect("an attempt");
                        let candidate = store
                            .stage(StageRequest {
                                document: &ensured,
                                path: &format!("docs/{}", ensured.entry_id),
                                bytes: body,
                                expected_base: None,
                                attempt: &attempt,
                            })
                            .await
                            .expect("the staged target");
                        store
                            .publish(&attempt, &candidate)
                            .await
                            .expect("the published target");
                        SpokeResult::Ok(())
                    }
                }
            },
            shape_of(&projection),
        )
        .await,
        "the source finding read",
    );
    assert_eq!(
        *ensured_calls.lock().expect("the tally"),
        vec![target.clone()],
        "the read ensured the bound target before recomputing"
    );
    assert_eq!(read.items.len(), 1, "one row: {:?}", read.items);
    assert_eq!(
        read.items[0].evidence.evidence["successors"][0]["entry_id"],
        json!("spec.target"),
        "the ensure ran first, so the recompute saw the published successor"
    );
}

/// An ensure that refuses is answered **after** the recompute, never instead of it: the target it
/// advanced is committed, so the source's findings are the patch that advance owes, and only then
/// is the refusal returned.
///
/// Mutation: return the ensure's refusal before `refresh_source`, and the source's stored rows
/// still read `lineage_target_unpublished` after the target published.
#[tokio::test]
async fn an_ensure_refusal_still_recomputes_the_source_before_it_is_answered() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's first projection",
    );

    let body: &[u8] = b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
                        # Target\n\n## Beta {#beta kind=note}\n\nshared body\n";
    let refused = read_findings(
        &fixture.connection,
        &fixture.store,
        &document(),
        {
            let store = Arc::clone(&fixture.store);
            move |ensured| {
                let ensured = ensured.clone();
                let store = Arc::clone(&store);
                async move {
                    // The seam's advance, then the seam's refusal: a target that is now at its
                    // head, and a walk that could not finish.
                    let attempt = store.begin_attempt().await.expect("an attempt");
                    let candidate = store
                        .stage(StageRequest {
                            document: &ensured,
                            path: &format!("docs/{}", ensured.entry_id),
                            bytes: body,
                            expected_base: None,
                            attempt: &attempt,
                        })
                        .await
                        .expect("the staged target");
                    store
                        .publish(&attempt, &candidate)
                        .await
                        .expect("the published target");
                    spoke_operations::spoke_reject(
                        spoke_operations::SpokeRejectCode::InternalError,
                        "the walk refused after the advance",
                        None,
                    )
                }
            }
        },
        shape_of(&projection),
    )
    .await;

    match refused {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.message, "the walk refused after the advance")
        }
        SpokeResult::Ok(_) => panic!("the ensure's refusal must be answered"),
    }
    assert_eq!(
        fixture
            .store
            .head(&target)
            .await
            .expect("the target head")
            .map(|head| head.version),
        Some(1),
        "the advance the refusal followed is committed"
    );
    let stored = details(&fixture.connection, &document()).await;
    assert!(
        stored
            .iter()
            .all(|(kind, _)| kind != "lineage_target_unpublished"),
        "the recompute ran before the refusal: {stored:?}"
    );
    assert!(
        stored.iter().any(|(kind, detail)| {
            kind == "section_deleted" && detail["successors"][0]["entry_id"] == json!("spec.target")
        }),
        "the published successor is in the recomputed finding: {stored:?}"
    );
}

/// A compiler-only rebuild advances no version, so it is not in the advanced list and the refresh
/// **writes no index row**.
///
/// A rewrite of identical rows cannot be told from no write by comparing contents, so the write is
/// observed: an `AFTER DELETE` trigger on `lineage_inbound` appends a marker, and the refresh's index
/// pass is a `DELETE FROM lineage_inbound`. The trigger records whether the pass ran, whatever the
/// rows ended up holding.
///
/// **The evidence half is not observed here, and cannot be.** With an empty `advanced` list no source
/// document is discovered (the affected set comes from the index, whose targets are the only movers),
/// so the evidence recompute never runs on this path. The claim is therefore about the index alone;
/// `a_late_target_publication_refreshes_the_source_without_compiling_it` is the case that reaches an
/// evidence delete, and there the rows genuinely change.
///
/// Mutation: drop the empty-list return and the index trigger fires.
#[tokio::test]
async fn a_compiler_only_rebuild_writes_no_index_row() {
    let fixture = fixture().await;
    moved_out(&fixture).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's projection",
    );
    // One real advance derives the index, so a later pass has a row to clear.
    expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(document(), 2)],
            shape_of(&Projection::default()),
        )
        .await,
        "the first refresh derives the index",
    );
    let index_before = expect_ok(
        read_inbound(&fixture.connection, COLLECTION, "spec.target").await,
        "the index before the rebuild",
    );
    assert_eq!(
        index_before.len(),
        1,
        "the target's binding is in the index"
    );

    // The write observation: any index pass now fires this trigger.
    for statement in [
        "CREATE TABLE index_writes (n INTEGER NOT NULL)",
        "CREATE TRIGGER index_pass AFTER DELETE ON lineage_inbound \
         BEGIN INSERT INTO index_writes (n) VALUES (1); END",
    ] {
        sqlx::query(statement)
            .execute(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the write observation");
    }
    fixture.store.reset_blob_reads();

    let empty = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[],
            shape_of(&Projection::default()),
        )
        .await,
        "a refresh with no advanced version",
    );
    assert!(empty.is_empty(), "a rebuild refreshes nothing");
    let writes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM index_writes")
        .fetch_one(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the write counter");
    assert_eq!(writes, 0, "a compiler-only rebuild ran no index pass");
    assert_eq!(
        expect_ok(
            read_inbound(&fixture.connection, COLLECTION, "spec.target").await,
            "the index after the rebuild"
        ),
        index_before,
        "the target's inbound row still reads back"
    );
    assert_eq!(
        fixture.store.blob_reads_for(&document()),
        0,
        "a rebuild that advances nothing compiles no source"
    );
}

/// Two anchors citing **the same old version** both classify, from the rows that recorded it.
///
/// The by-id path is the one that recomputes a source from the cited shapes: the projection holds
/// only the head, so v1 has to arrive from the two rows — merged per version, or the second one's
/// single section would replace the first's.
///
/// Mutation: keep only the last section per version (the old single-section cache) and the anchor
/// whose section was replaced finds no `seen`, so its finding disappears from the replace and a live
/// decision becomes an orphan.
#[tokio::test]
async fn two_anchors_citing_one_old_version_both_classify() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        &bytes("alpha body, revised", "beta body, revised"),
    )
    .await;
    for (entry, section) in [("ke_alpha", "alpha"), ("ke_beta", "beta")] {
        insert_entry(
            &fixture.connection,
            entry,
            &entry_payload(entry, &anchor(1, Some(section)), false),
        )
        .await;
    }
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    let first = expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's projection",
    );
    assert_eq!(
        first.items.len(),
        2,
        "both sections drifted: {:?}",
        first.items
    );
    for item in &first.items {
        expect_ok(
            write_decision(
                &fixture.connection,
                &Decision {
                    key: item.evidence.key.clone(),
                    status: DecisionStatus::Dismissed,
                    reviewer: "caller_wren".to_string(),
                    decided_at: "2026-12-01T10:00:00.000Z".to_string(),
                    note: None,
                },
            )
            .await,
            "the decision",
        );
    }

    let stored: Vec<(String, Option<i64>, Option<String>)> = sqlx::query_as(
        "SELECT section_id, cited_version, cited_fingerprint FROM finding_evidence \
         ORDER BY section_id",
    )
    .fetch_all(
        &mut *fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the cited columns");
    assert_eq!(stored.len(), 2, "both rows: {stored:?}");
    assert!(
        stored.iter().all(|(_, version, _)| *version == Some(1)),
        "both cite v1: {stored:?}"
    );
    // The tally starts at the read: the rebuild above compiled its own document, as the projection
    // is allowed to.
    fixture.store.reset_blob_reads();
    let read = expect_ok(
        read_findings(
            &fixture.connection,
            &fixture.store,
            &document(),
            |_| async { SpokeResult::Ok(()) },
            shape_of(&projection),
        )
        .await,
        "the source read",
    );
    assert_eq!(
        read.items.len(),
        2,
        "both findings survive the recompute: {:?}",
        read.items
    );
    assert!(
        read.items.iter().all(|item| item.decision.is_some()),
        "both decisions still join"
    );
    assert!(read.orphaned.is_empty());
    assert!(read.unclassifiable.is_empty());
    assert_eq!(
        fixture.store.blob_reads_for(&document()),
        0,
        "both cited sections came from the stored rows"
    );
}

/// A refresh whose cited shape the projection does not hold **reports** the anchor instead of
/// compiling the source version.
///
/// The shape table carries no row for the anchor, which is the never-classified state: an anchor
/// whose shape is then unknown must not produce a finding, must not cost a source read, and must
/// be named in the report.
///
/// Mutation: fall back to `Shapes::at` and the blob tally is non-zero — the defect §5.2 names.
#[tokio::test]
async fn an_anchor_with_no_recorded_cited_shape_is_reported_not_compiled() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's projection",
    );
    // The never-classified shape: no row for this document's anchors.
    sqlx::query("DELETE FROM anchor_cited_shapes WHERE collection = ? AND entry_id = ?")
        .bind(COLLECTION)
        .bind(DOC)
        .execute(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("an anchor without a recorded shape");

    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;
    fixture.store.reset_blob_reads();
    let refreshed = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(target, 1)],
            shape_of(&projection),
        )
        .await,
        "the refresh",
    );
    assert_eq!(
        fixture.store.blob_reads_for(&document()),
        0,
        "the unknown cited shape was reported, not compiled"
    );
    assert_eq!(refreshed.len(), 1);
    assert_eq!(
        refreshed[0].unclassifiable.len(),
        1,
        "the anchor is named: {:?}",
        refreshed[0].unclassifiable
    );
    assert_eq!(refreshed[0].unclassifiable[0].section_id, "alpha");
    assert_eq!(refreshed[0].unclassifiable[0].version, 1);
    assert!(
        refreshed[0].items.is_empty(),
        "no finding is produced from a shape nobody recorded: {:?}",
        refreshed[0].items
    );
}

/// One ref component, spelled the way the store's encoder spells it: literal bytes `a-z`, `0-9`,
/// `-` and `_` pass through, every other byte becomes `%XX` with uppercase hex.
///
/// Duplicated here rather than exported from the store: it is what a *test* needs to spell a bare
/// ref by hand, and a production module should not carry a test-shaped helper.
fn encoded(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => out.push(byte as char),
            byte => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The constructor is the one check: a ref must name the operation the record spells.
///
/// The shape comes from the parsed ref, so a legal bare id containing `/` — even one whose last
/// segment is 32 lowercase hex digits — is accepted, while a qualified ref paired with another
/// qualified record is refused even though both look legal.
///
/// Mutation: compare segment counts or spellings instead of the operation identity and the
/// cross-paired case below is admitted, letting a declaration settle against the wrong operation.
#[test]
fn the_constructor_accepts_only_a_ref_that_names_its_operation() {
    use mindcore_runtime::knowledge::store::{operation_id, OperationId};
    use mindcore_spi::knowledge::LineageRecord;

    let record = |operation_id: &str| LineageRecord {
        operation_id: operation_id.to_string(),
        bindings: Vec::new(),
    };
    let qualified = operation_id("peer.acme", "request-7").expect("a qualified id");
    let other = operation_id("peer.acme", "request-8").expect("a second qualified id");
    let bare = OperationId::bare("op-bare").expect("a bare id");
    // A legacy bare id whose last segment is 32 lowercase hex digits, and one containing `/`.
    let digestish =
        OperationId::bare("legacy/0123456789abcdef0123456789abcdef").expect("a bare id");
    let slashed = OperationId::bare("p/h").expect("a bare id");

    // Each legitimate ref, built by the store's own constructor for its operation.
    let refs = [
        (
            mindcore_runtime::knowledge::store::operation_id("peer.acme", "request-7").unwrap(),
            "qualified",
        ),
        (
            mindcore_runtime::knowledge::store::operation_id("peer.acme", "request-8").unwrap(),
            "other",
        ),
        (bare, "bare"),
        (digestish, "digest-shaped bare"),
        (slashed, "slashed bare"),
    ];
    let _ = qualified;
    for (operation, label) in refs {
        let name = (match &operation {
            OperationId::Bare(id) => format!("refs/mindcore/lineage/{}", encoded(id)),
            OperationId::Qualified {
                principal,
                request_digest,
            } => format!("refs/mindcore/lineage/{principal}/{request_digest}"),
        })
        .to_string();
        let parsed = mindcore_runtime::knowledge::store::operation_of(&name, "lineage")
            .unwrap_or_else(|| panic!("the {label} ref {name} must parse"));
        let built = Retained::new(name.clone(), record(&parsed.key()))
            .unwrap_or_else(|error| panic!("the {label} ref names its own record: {error}"));
        assert_eq!(built.reference(), name, "{label}");
    }

    // The same-shape-but-wrong-operation case: two legal qualified refs and records.
    let name = format!("refs/mindcore/lineage/{}", other.key());
    let error = Retained::new(name, record(&qualified.key()))
        .expect_err("a cross-paired qualified record is refused");
    assert!(
        error.to_string().contains(&qualified.key()),
        "the refusal names the record's operation: {error}"
    );

    // A shape mismatch: a bare ref with a qualified record, and a non-lineage name.
    assert!(
        Retained::new(
            "refs/mindcore/lineage/op-bare".to_string(),
            record(&qualified.key())
        )
        .is_err(),
        "a bare ref cannot name a qualified operation"
    );
    assert!(
        Retained::new("refs/mindcore/batch/op".to_string(), record("op")).is_err(),
        "a batch ref is not a lineage ref"
    );
}

/// After every staging and batch ref is removed and a garbage collection runs, the same successor
/// still resolves from the retained record and its enumerated ref (§5.3).
///
/// This is the only case that performs the ref surgery: `git update-ref -d` over every staging and
/// batch ref, then `git gc --prune=now`.
///
/// Mutation: discover records by a `Lineage-Op` trailer, or read the record by a bare id rebuilt from
/// its string, and the enumerated ref is gone or names an unsettled operation: the successor never
/// resolves.
#[tokio::test]
async fn the_successor_resolves_after_ref_removal_and_garbage_collection() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    expect_ok(
        rebuild(
            &fixture.connection,
            &fixture.store,
            &document(),
            &expect_ok(retained(&fixture.store).await, "the retained records"),
        )
        .await,
        "the source's projection",
    );
    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;

    // Ref surgery outside the store. The lineage and settlement records are the durable copies and
    // must outlive this. The tenant layout is `<root>/tenants/<tenant>/knowledge.git`.
    let repository = fixture._temp.path().join("root/tenants/acme/knowledge.git");
    let removed = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&repository)
        .arg("for-each-ref")
        .arg("--format=%(refname)")
        .args(["refs/mindcore/staging/", "refs/mindcore/batch/"])
        .output()
        .expect("list the staging and batch refs");
    assert!(removed.status.success(), "git for-each-ref: {removed:?}");
    for name in String::from_utf8_lossy(&removed.stdout).lines() {
        let deleted = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&repository)
            .arg("update-ref")
            .arg("-d")
            .arg(name)
            .output()
            .expect("delete the ref");
        assert!(deleted.status.success(), "git update-ref -d {name}");
    }
    let pruned = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(&repository)
        .args(["gc", "--prune=now", "--quiet"])
        .output()
        .expect("garbage collect");
    assert!(pruned.status.success(), "git gc: {pruned:?}");

    // The index is still derived from the retained records, and the enumerated ref is the shape.
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    assert_eq!(records.len(), 1, "the record survived the surgery");
    let reference = records[0].reference();
    assert!(
        reference.starts_with("refs/mindcore/lineage/"),
        "the ref comes from the enumeration: {reference}"
    );
    assert!(
        fixture
            .store
            .settled_for_ref(reference)
            .expect("the settlement read"),
        "the enumerated ref still names a settled operation"
    );

    let refreshed = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(target, 1)],
            shape_of(&projection),
        )
        .await,
        "the refresh after the surgery",
    );
    assert_eq!(
        refreshed[0].items.len(),
        1,
        "the successor still resolves from the retained record"
    );
    assert_eq!(
        refreshed[0].items[0].evidence.evidence["successors"][0]["entry_id"],
        json!("spec.target")
    );
}

/// A version holding only **part** of the sections an anchor set needs: the anchor whose section is
/// absent is reported, not silently findingless.
///
/// The stored rows for v1 are trimmed to `alpha`'s fingerprint only, so `beta`'s anchor has a
/// version that exists and no shape for itself. `classify` would return nothing, dropping it from
/// both `items` and `unclassifiable`; the per-anchor check is what puts it in the report.
///
/// Mutation: test only that the version exists and `beta`'s anchor vanishes from both lists.
#[tokio::test]
async fn an_anchor_whose_section_the_version_lacks_is_reported() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(
        &fixture,
        &bytes("alpha body, revised", "beta body, revised"),
    )
    .await;
    for (entry, section) in [("ke_alpha", "alpha"), ("ke_beta", "beta")] {
        insert_entry(
            &fixture.connection,
            entry,
            &entry_payload(entry, &anchor(1, Some(section)), false),
        )
        .await;
    }
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's projection",
    );
    // The shape beta cites was never recorded: a missing finding row no longer takes a stored
    // shape with it, so the absence is staged on the shape table itself.
    sqlx::query("DELETE FROM anchor_cited_shapes WHERE section_id = 'beta'")
        .execute(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("drop the cited shape");

    // The rebuild above compiled its own document, as the projection may; the tally starts here.
    fixture.store.reset_blob_reads();
    let read = expect_ok(
        read_findings(
            &fixture.connection,
            &fixture.store,
            &document(),
            |_| async { SpokeResult::Ok(()) },
            shape_of(&projection),
        )
        .await,
        "the source read",
    );
    assert_eq!(
        read.items.len(),
        1,
        "only alpha classifies: {:?}",
        read.items
    );
    assert_eq!(read.items[0].evidence.key.section_id, "alpha");
    assert_eq!(
        read.unclassifiable.len(),
        1,
        "beta is reported: {:?}",
        read.unclassifiable
    );
    assert_eq!(read.unclassifiable[0].section_id, "beta");
    assert_eq!(read.unclassifiable[0].version, 1);
    assert_eq!(fixture.store.blob_reads_for(&document()), 0);
}

/// A **whole-document** anchor citing a version whose rows stored only section fingerprints: the
/// digest is absent, so the anchor is reported rather than compared against an empty string.
///
/// Mutation: treat the empty digest as the cited one and the head's digest differs, fabricating a
/// `document_modified` for a document the owner never read.
#[tokio::test]
async fn a_whole_document_anchor_without_a_cited_digest_is_reported() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(&fixture, &bytes("alpha body, revised", "beta body")).await;
    insert_entry(
        &fixture.connection,
        "ke_whole",
        &entry_payload("ke_whole", &anchor(1, None), false),
    )
    .await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's projection",
    );
    // The shape the whole-document anchor cites is a section-level one: its digest goes, its
    // fingerprint stays.
    sqlx::query(
        "INSERT INTO anchor_cited_shapes \
         (collection, entry_id, section_id, cited_version, fingerprint, digest) \
         VALUES (?, ?, '', 1, ?, NULL) \
         ON CONFLICT (collection, entry_id, section_id, cited_version) \
         DO UPDATE SET fingerprint = excluded.fingerprint, digest = excluded.digest",
    )
    .bind(COLLECTION)
    .bind(DOC)
    .bind("0".repeat(32))
    .execute(
        &mut *fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("a section-level shape for a whole-document anchor");

    fixture.store.reset_blob_reads();
    let read = expect_ok(
        read_findings(
            &fixture.connection,
            &fixture.store,
            &document(),
            |_| async { SpokeResult::Ok(()) },
            shape_of(&projection),
        )
        .await,
        "the source read",
    );
    assert!(
        read.items.is_empty(),
        "no document_modified is fabricated: {:?}",
        read.items
    );
    assert_eq!(read.unclassifiable.len(), 1, "{:?}", read.unclassifiable);
    assert_eq!(read.unclassifiable[0].section_id, "");
    assert_eq!(read.unclassifiable[0].version, 1);
    assert_eq!(fixture.store.blob_reads_for(&document()), 0);
}

/// The reverse transition: a successor that **disappears** turns the published deletion back into an
/// unpublished one, with the companion's exact field set and no `auto_repairable` left claiming a
/// repair the row cannot justify.
///
/// Mutation: clone whichever companion row is present instead of constructing the new state, and the
/// surviving row keeps `successors` while claiming to be unpublished.
#[tokio::test]
async fn a_disappearing_target_restores_the_unpublished_field_set() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;
    expect_ok(
        rebuild(
            &fixture.connection,
            &fixture.store,
            &document(),
            &expect_ok(retained(&fixture.store).await, "the retained records"),
        )
        .await,
        "the source's projection",
    );
    assert_eq!(
        details(&fixture.connection, &document()).await.len(),
        1,
        "the target is published, so one row"
    );

    // The target's new head no longer carries `beta`: the successor is unpublished again.
    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Other {#other kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 2).await;
    expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(target, 2)],
            shape_of(&projection),
        )
        .await,
        "the refresh after the target dropped the section",
    );

    let rows = details(&fixture.connection, &document()).await;
    assert_eq!(rows.len(), 2, "the deletion and its companion: {rows:?}");
    let deletion = rows
        .iter()
        .find(|(kind, _)| kind == FindingKind::SectionDeleted.as_str())
        .expect("the deletion row");
    assert_eq!(
        deletion.1,
        json!({
            "anchor_version": 1,
            "successors": [],
            "intentional": false,
            "auto_repairable": false,
        }),
        "an unpublished deletion lists no successor and claims no repair"
    );
    let unpublished = rows
        .iter()
        .find(|(kind, _)| kind == FindingKind::LineageTargetUnpublished.as_str())
        .expect("the unpublished row");
    assert_eq!(
        unpublished.1,
        json!({
            "anchor_version": 1,
            "targets": [{"collection": COLLECTION, "entry_id": "spec.target", "section": "beta"}],
        }),
        "the companion carries exactly the missing target, and no successor member"
    );
}

/// Three sources bound to one target, and the **first** of them cannot classify: the other two
/// still refresh, because the obligation is one row per target and a source that reports a gap
/// leaves its row for the next access rather than stopping the pass.
///
/// Mutation: stop the source loop at the first source that reports a gap, and the two sources
/// after it keep the unpublished successor their calibration wrote — nothing else will retrigger
/// them, because the target's cursor reads `Current` by then.
#[tokio::test]
async fn a_refresh_whose_first_source_refuses_still_refreshes_the_others() {
    let fixture = fixture().await;
    // The source and the move that empties its `alpha`.
    publish(&fixture, &bytes("shared body", "beta body")).await;
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Beta {#beta kind=note}\n\nbeta body\n",
    )
    .await;
    insert_entry(
        &fixture.connection,
        "ke_moved",
        &entry_payload("ke_moved", &anchor(1, Some("alpha")), false),
    )
    .await;
    let target = other("spec.target");
    // Two more sources bound to the same target by the same settled record. `spec.aaa` sorts
    // before this document and `spec.zzz` after, so the refusing source is refreshed first and one
    // of the others is refreshed only if the pass goes on. Each has two versions — `alpha` is
    // published and then dropped — so an anchor citing v1's `alpha` is a real deletion.
    let mut bindings = vec![movement(LineageKind::Move, "alpha", &target, "beta")];
    for entry_id in ["spec.aaa", "spec.zzz"] {
        let source = other(entry_id);
        for (summary, body) in [
            ("first", format!("# {entry_id}\n\n## Alpha {{#alpha kind=note}}\n\n{entry_id} alpha\n\n## Beta {{#beta kind=note}}\n\n{entry_id} body\n")),
            ("second", format!("# {entry_id}\n\n## Beta {{#beta kind=note}}\n\n{entry_id} body\n")),
        ] {
            publish_document(
                &fixture,
                &source,
                format!(
                    "---\ncanonical_path: docs/{entry_id}\nsummary: {entry_id} {summary}\n---\n\n{body}"
                )
                .as_bytes(),
            )
            .await;
        }
        // `spec.aaa`'s anchor names a section its version never carried — a version whose shape
        // the projection holds — so the gap is an invalid reference that must not stop the pass.
        // `spec.zzz`'s cites v1's `alpha`, which v2 dropped: a real deletion.
        let (version, section) = if entry_id == "spec.aaa" {
            (2, "neverseen")
        } else {
            (1, "alpha")
        };
        insert_entry(
            &fixture.connection,
            &format!("ke_{entry_id}"),
            &entry_payload(
                &format!("ke_{entry_id}"),
                &anchor_of(entry_id, version, Some(section)),
                false,
            ),
        )
        .await;
        bindings.push(LineageBinding {
            document: source,
            from_section: "alpha".to_string(),
            to_section: "beta".to_string(),
            kind: LineageKind::Move,
            target: Some(target.clone()),
        });
    }
    settled(&fixture, "op-move-three", bindings).await;

    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    for entry_id in ["spec.aaa", "spec.zzz"] {
        projection.record(&fixture, &other(entry_id), 1).await;
        projection.record(&fixture, &other(entry_id), 2).await;
    }
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    for entry_id in ["spec.source", "spec.aaa", "spec.zzz"] {
        let source = other(entry_id);
        expect_ok(
            rebuild(&fixture.connection, &fixture.store, &source, &records).await,
            &format!("project {entry_id}"),
        );
    }

    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;
    // The target's own walk is what commits its advance, and with it the refresh obligation. The
    // refresh below is called with **no** caller-supplied advance at all: the row is the only
    // thing that can tell it what it owes.
    expect_ok(
        mindcore_runtime::spoke::entry::catchup::catch_up(
            &fixture.connection,
            fixture.store.as_ref(),
            fixture.store.services(),
            &target,
        )
        .await,
        "the target's walk",
    );

    let rebuilt = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[],
            shape_of(&projection),
        )
        .await,
        "the refresh whose first source cannot classify",
    );
    assert_eq!(rebuilt.len(), 3, "all three bound sources were refreshed");
    let reported: Vec<_> = rebuilt
        .iter()
        .flat_map(|source| source.unclassifiable.iter())
        .collect();
    assert_eq!(reported.len(), 1, "only the first source reports a gap");
    assert_eq!(
        reported[0].owner_identity,
        json!([COLLECTION, "ke_spec.aaa"]),
        "the gap names the first source's own anchor"
    );
    assert_eq!(
        reported[0].gap,
        mindcore_runtime::spoke::entry::evidence::Gap::InvalidReference,
        "the first source's citation never existed, and the report says so"
    );

    // The sources after the refused one refreshed: their successors resolved.
    for entry_id in ["spec.source", "spec.zzz"] {
        let stored = details(&fixture.connection, &other(entry_id)).await;
        assert!(
            stored.iter().any(|(kind, detail)| kind == "section_deleted"
                && detail["successors"][0]["entry_id"] == json!("spec.target")),
            "{entry_id} refreshed before the pass ended: {stored:?}"
        );
    }
    // And the obligation is still owed: the gap leaves the target's row in place.
    assert_eq!(
        expect_ok(
            mindcore_sqlite::projection::read_pending_refreshes(&fixture.connection).await,
            "the pending rows",
        ),
        vec![(COLLECTION.to_owned(), target.entry_id.clone(), 1)],
        "a refresh that left a gap does not discharge the obligation"
    );

    // The invalid reference is not repaired by a rebuild — that is the whole point of calling it
    // invalid — so the row stays owed and the next refresh reports it again rather than quietly
    // discharging an obligation nobody can satisfy.
    expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[],
            shape_of(&projection),
        )
        .await,
        "a second refresh over the same invalid reference",
    );
    assert_eq!(
        expect_ok(
            mindcore_sqlite::projection::read_pending_refreshes(&fixture.connection).await,
            "the pending rows before the repair",
        ),
        vec![(COLLECTION.to_owned(), target.entry_id.clone(), 1)],
        "an unsatisfiable citation leaves its obligation owed"
    );

    // The named repair: re-anchor the owner on a section its version does carry.
    sqlx::query(
        "UPDATE knowledge_entries SET payload = json_set(payload, \
         '$.source_anchor.extensions.mindcore.document_anchor.section', 'beta') \
         WHERE collection = ? AND entry_id = 'ke_spec.aaa'",
    )
    .bind(COLLECTION)
    .execute(
        &mut *fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the re-anchored owner");
    expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[],
            shape_of(&projection),
        )
        .await,
        "the refresh after the re-anchor",
    );
    assert!(
        expect_ok(
            mindcore_sqlite::projection::read_pending_refreshes(&fixture.connection).await,
            "the pending rows after the repair",
        )
        .is_empty(),
        "the re-anchored owner classifies, so the retry discharges the obligation"
    );
}

/// A section missing from a **partial** cited shape is merely unknown, not absent: the shape was
/// assembled from the sections some anchor already cited, so a newly referenced section that the
/// version does carry has no entry there. Reporting it as an invalid reference would tell the
/// operator to re-anchor an anchor that is perfectly correct.
///
/// Only a shape this pass compiled proves a section absent — the head the caller projected, or a
/// version the view compiled itself.
///
/// Mutation: treat any shape in hand as complete (`carries` on the merged map), and the second
/// anchor below is reported as an invalid reference.
#[tokio::test]
async fn a_section_missing_from_a_partial_shape_is_recoverable_not_invalid() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    // `alpha` is anchored at v1 and classified, so only `alpha`'s fingerprint is stored for v1.
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's projection",
    );
    // A second anchor cites v1's `beta`, which v1 does carry and no row has cited yet.
    insert_entry(
        &fixture.connection,
        "ke_beta",
        &entry_payload("ke_beta", &anchor(1, Some("beta")), false),
    )
    .await;

    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;
    expect_ok(
        mindcore_runtime::spoke::entry::catchup::catch_up(
            &fixture.connection,
            fixture.store.as_ref(),
            fixture.store.services(),
            &target,
        )
        .await,
        "the target's walk",
    );

    // The refresh's shape for v1 is the cited-shape rows: partial, with `alpha` and no `beta`.
    let rebuilt = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[],
            shape_of(&projection),
        )
        .await,
        "the refresh",
    );
    let reported: Vec<_> = rebuilt
        .iter()
        .flat_map(|source| source.unclassifiable.iter())
        .collect();
    assert_eq!(
        reported.len(),
        1,
        "the uncited section is reported: {reported:?}"
    );
    assert_eq!(
        reported[0].owner_identity,
        json!([COLLECTION, "ke_beta"]),
        "the new anchor is the one reported"
    );
    assert_eq!(
        reported[0].gap,
        mindcore_runtime::spoke::entry::evidence::Gap::Recoverable,
        "a partial shape cannot prove a section absent"
    );

    // The repair the gap names: the source's own recompute compiles v1 and supplies the section.
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "recompute the source",
    );
    let after = expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[],
            shape_of(&projection),
        )
        .await,
        "the refresh after the recompute",
    );
    assert!(
        after.iter().all(|source| source.unclassifiable.is_empty()),
        "the recompiled shape classified the anchor: {:?}",
        after
            .iter()
            .flat_map(|source| source.unclassifiable.iter())
            .collect::<Vec<_>>()
    );
}

/// A clear is conditional on the version it observed, so an obligation a later advance recorded
/// while an earlier pass was still working survives that pass.
///
/// The window is real: `refresh` reads the pending rows, refreshes the sources (which can take a
/// while), and only then clears. An advance that lands inside it rewrites the row's version, and a
/// delete by target alone would discard work no refresh has done.
///
/// Mutation: clear by `(collection, entry_id)` alone, and the newer obligation disappears.
#[tokio::test]
async fn a_clear_does_not_erase_an_obligation_a_newer_advance_recorded() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the source's projection",
    );
    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;
    // The target's walk to v1 records the obligation the pass below observes.
    expect_ok(
        mindcore_runtime::spoke::entry::catchup::catch_up(
            &fixture.connection,
            fixture.store.as_ref(),
            fixture.store.services(),
            &target,
        )
        .await,
        "the target's first advance",
    );

    // The pass observes `(target, v1)`.
    let observed = expect_ok(
        mindcore_sqlite::projection::read_pending_refreshes(&fixture.connection).await,
        "the pending rows",
    );
    assert_eq!(
        observed,
        vec![(COLLECTION.to_owned(), target.entry_id.clone(), 1)],
        "the pass observed v1's obligation"
    );
    // A newer advance lands before the clear: the same target, a later version.
    let second = b"---\ncanonical_path: docs/spec.target\nsummary: Target again\n---\n\n\
                   # Target\n\n## Beta {#beta kind=note}\n\nshared body, revised\n";
    publish_document(&fixture, &target, second).await;
    expect_ok(
        mindcore_runtime::spoke::entry::catchup::catch_up(
            &fixture.connection,
            fixture.store.as_ref(),
            fixture.store.services(),
            &target,
        )
        .await,
        "the newer advance",
    );
    let owed = expect_ok(
        mindcore_sqlite::projection::read_pending_refreshes(&fixture.connection).await,
        "the pending rows after the newer advance",
    );
    assert_eq!(
        owed,
        vec![(COLLECTION.to_owned(), target.entry_id.clone(), 2)],
        "the newer advance's obligation is the one standing"
    );

    // The earlier pass clears what it observed; the newer obligation is not what it observed.
    expect_ok(
        mindcore_sqlite::projection::clear_refreshes(&fixture.connection, &observed).await,
        "the earlier pass's clear",
    );
    assert_eq!(
        expect_ok(
            mindcore_sqlite::projection::read_pending_refreshes(&fixture.connection).await,
            "the pending rows after the clear",
        ),
        owed,
        "an obligation recorded later survives the earlier pass's clear"
    );
}

/// The evidence half's trigger **is** reachable, by the path that actually reaches a source: a
/// target's advance names the source, and the recompute deletes and rewrites its rows.
///
/// This is the negative the compiler-only case cannot supply. The trigger fires here, so the claim
/// "a refresh rewrites this source's evidence" is observed rather than inferred from row contents.
#[tokio::test]
async fn a_target_advance_deletes_and_rewrites_the_sources_evidence() {
    let fixture = fixture().await;
    let target = moved_out(&fixture).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    expect_ok(
        rebuild(
            &fixture.connection,
            &fixture.store,
            &document(),
            &expect_ok(retained(&fixture.store).await, "the retained records"),
        )
        .await,
        "the source's projection",
    );

    for statement in [
        "CREATE TABLE evidence_writes (n INTEGER NOT NULL)",
        "CREATE TRIGGER evidence_pass AFTER DELETE ON finding_evidence \
         BEGIN INSERT INTO evidence_writes (n) VALUES (1); END",
    ] {
        sqlx::query(statement)
            .execute(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the write observation");
    }

    publish_document(
        &fixture,
        &target,
        b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
          # Target\n\n## Beta {#beta kind=note}\n\nshared body\n",
    )
    .await;
    projection.record(&fixture, &target, 1).await;
    // The tally starts at the refresh: the rebuild above compiled its own document.
    fixture.store.reset_blob_reads();
    expect_ok(
        refresh(
            &fixture.connection,
            &fixture.store,
            &[(target, 1)],
            shape_of(&projection),
        )
        .await,
        "the refresh",
    );

    let writes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM evidence_writes")
        .fetch_one(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the write counter");
    assert!(
        writes > 0,
        "the refresh rewrote the source's evidence, and the trigger saw the delete"
    );
    assert_eq!(
        fixture.store.blob_reads_for(&document()),
        0,
        "the rewrite cost no source compile"
    );
}

/// A **full rebuild** applies the same admission as a refresh: an anchor citing a section its cited
/// version never carried is reported unclassifiable, and no finding is written for it.
///
/// This is the path a refresh cannot exercise — `evidence_for` compiles every cited version, so only
/// the *piece* can be missing here, never the version. Without the admission, `classify` returns
/// nothing, the rebuild replaces evidence, and the anchor's finding is silently swallowed while a
/// decision on it reads as orphaned.
///
/// Mutation: hand every anchor to `classify` and the report is empty while the row disappears.
#[tokio::test]
async fn a_full_rebuild_reports_an_anchor_whose_version_lacks_its_section() {
    let fixture = fixture().await;
    // v1 carries only `alpha`; `beta` is introduced at v2.
    publish(
        &fixture,
        b"---\ncanonical_path: docs/spec.source\nsummary: Evidence fixture\n---\n\n\
          # Evidence Fixture\n\n## Alpha {#alpha kind=note}\n\nalpha body\n",
    )
    .await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    // The owner cites v1 and anchors to `beta`, which v1 never had.
    insert_entry(
        &fixture.connection,
        "ke_beta",
        &entry_payload("ke_beta", &anchor(1, Some("beta")), false),
    )
    .await;

    let rebuilt = expect_ok(
        rebuild(
            &fixture.connection,
            &fixture.store,
            &document(),
            &expect_ok(retained(&fixture.store).await, "the retained records"),
        )
        .await,
        "the full rebuild",
    );
    assert!(
        rebuilt.items.is_empty(),
        "no finding is produced for an anchor whose shape is missing: {:?}",
        rebuilt.items
    );
    assert_eq!(
        rebuilt.unclassifiable.len(),
        1,
        "the anchor is reported: {:?}",
        rebuilt.unclassifiable
    );
    assert_eq!(rebuilt.unclassifiable[0].section_id, "beta");
    assert_eq!(rebuilt.unclassifiable[0].version, 1);
    assert_eq!(
        rebuilt.unclassifiable[0].owner_identity,
        json!([COLLECTION, "ke_beta"])
    );
    let stored = expect_ok(
        read_review_items(&fixture.connection, COLLECTION, DOC).await,
        "the stored rows",
    );
    assert!(
        stored.is_empty(),
        "the replace wrote nothing for the anchor: {stored:?}"
    );
}

/// The review's counter-example, now idempotent: an anchor cites v1, v2 changes the section and
/// yields a finding, v3 restores v1's content. The recompute that finds no drift deletes the
/// finding — and a shape that lived only on that row would die with it, leaving the second
/// recompute unable to classify the anchor it had just classified.
///
/// The shapes live in `anchor_cited_shapes`, written by every classification whether or not a
/// finding survives, so the second recompute is the same computation as the first: no drift, no
/// finding, nothing reported.
///
/// Mutation: recover the cited shapes from the finding rows again, and the second refresh
/// reports the anchor unclassifiable.
#[tokio::test]
async fn a_restored_head_keeps_the_shape_classifiable_across_recomputes() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("shared body", "beta body")).await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");
    insert_entry(
        &fixture.connection,
        "ke_a",
        &entry_payload("ke_a", &anchor(1, Some("alpha")), false),
    )
    .await;
    // The first computation classifies the anchor at its v1 shape: no drift, no finding — and
    // the shape is stored anyway.
    let first = expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the first computation",
    );
    assert!(first.items.is_empty(), "no drift at the cited head yet");
    assert!(
        first.unclassifiable.is_empty(),
        "{:?}",
        first.unclassifiable
    );
    // The first computation compiled its own document, as the projection may; the tally starts
    // here.
    fixture.store.reset_blob_reads();

    // v2 drifts: the recompute — the one a served read runs — produces the finding, classified
    // against the stored v1 shape.
    publish(&fixture, &bytes("changed body", "beta body")).await;
    let mut projection = Projection::default();
    projection.record(&fixture, &document(), 2).await;
    let drifted = expect_ok(
        read_findings(
            &fixture.connection,
            &fixture.store,
            &document(),
            |_| async { SpokeResult::Ok(()) },
            shape_of(&projection),
        )
        .await,
        "the recompute at v2",
    );
    assert_eq!(drifted.items.len(), 1, "the v2 drift is a finding");

    // v3 restores v1's content: the recompute deletes the finding — and the shape it classified
    // against is still there for the next pass. The publish itself reads the base blob, so the
    // compile tally starts at the recompute.
    publish(&fixture, &bytes("shared body", "beta body")).await;
    projection.record(&fixture, &document(), 3).await;
    fixture.store.reset_blob_reads();
    let restored = expect_ok(
        read_findings(
            &fixture.connection,
            &fixture.store,
            &document(),
            |_| async { SpokeResult::Ok(()) },
            shape_of(&projection),
        )
        .await,
        "the recompute at v3",
    );
    assert!(
        restored.items.is_empty(),
        "v3 matches the cited v1: no finding survives"
    );

    // The second recompute over the same head: the same answer, from the same stored shape.
    let again = expect_ok(
        read_findings(
            &fixture.connection,
            &fixture.store,
            &document(),
            |_| async { SpokeResult::Ok(()) },
            shape_of(&projection),
        )
        .await,
        "the recompute over the restored head",
    );
    assert!(again.items.is_empty(), "{:?}", again.items);
    assert!(
        again.unclassifiable.is_empty(),
        "the shape survived the deleted finding: {:?}",
        again.unclassifiable
    );
    assert_eq!(
        fixture.store.blob_reads_for(&document()),
        0,
        "neither recompute compiled the source"
    );
}

/// A cited version the chain does not carry is that anchor's classification gap, reported on the
/// computation — the rebuild goes on and still classifies the anchors it can (D25), so the daemon
/// can name the anchor instead of failing with a generic storage error.
///
/// Mutation: treat the missing version as a storage failure and the whole rebuild refuses.
#[tokio::test]
async fn a_cited_version_off_the_chain_is_reported_and_the_rebuild_goes_on() {
    let fixture = fixture().await;
    publish(&fixture, &bytes("alpha body", "beta body")).await;
    publish(&fixture, &bytes("alpha body, revised", "beta body")).await;
    insert_entry(
        &fixture.connection,
        "ke_ok",
        &entry_payload("ke_ok", &anchor(1, Some("alpha")), false),
    )
    .await;
    // Cites v9: no version 9 exists in the chain.
    insert_entry(
        &fixture.connection,
        "ke_lost",
        &entry_payload("ke_lost", &anchor(9, Some("alpha")), false),
    )
    .await;
    let records = expect_ok(retained(&fixture.store).await, "the retained records");

    let computed = expect_ok(
        rebuild(&fixture.connection, &fixture.store, &document(), &records).await,
        "the rebuild",
    );

    // `ke_ok` classifies — alpha drifted at v2 — while `ke_lost` names its off-chain version.
    assert_eq!(computed.items.len(), 1, "{:?}", computed.items);
    assert_eq!(
        computed.items[0].evidence.key.owner_identity,
        serde_json::json!(["mind_wren", "ke_ok"]),
        "the classifiable anchor produced its finding"
    );
    assert_eq!(
        computed.unclassifiable.len(),
        1,
        "{:?}",
        computed.unclassifiable
    );
    assert_eq!(
        computed.unclassifiable[0].owner_identity,
        serde_json::json!(["mind_wren", "ke_lost"]),
        "the off-chain anchor is named"
    );
    assert_eq!(computed.unclassifiable[0].version, 9);
}

/// The production refresh derives the source-first `Supersedes` row from a settled same-document
/// binding: `target: None` names the source document itself, so the suppression row survives the
/// constructor's fallback instead of disappearing from the index — and the declaration is a real
/// publication that writes the successor version, not a settled record manufactured beside it.
///
/// Mutation: drop the `None` fallback in `supersedes_of` (or stop calling it) and this row is
/// absent while the manually-built replacement test below would stay green.
#[tokio::test]
async fn a_settled_same_document_supersede_reaches_the_source_first_index() {
    let fixture = fixture().await;
    let operation = "op-same-document";
    // One publication of the source document carries both the overturned section and the
    // successor, so the resolved successor is a section of the version being written.
    let attempt: AttemptCredential = fixture.store.begin_attempt().await.expect("a live attempt");
    let staged = fixture
        .store
        .stage(StageRequest {
            document: &document(),
            path: "docs/spec.source",
            bytes: &bytes("alpha v1", "beta v1"),
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("the staged successor version");
    let record = LineageRecord {
        operation_id: operation.to_string(),
        bindings: vec![LineageBinding {
            document: document(),
            from_section: "alpha".to_string(),
            to_section: "beta".to_string(),
            kind: LineageKind::Supersedes,
            target: None,
        }],
    };
    let outcome = fixture
        .store
        .publish_batch(
            operation,
            &attempt,
            std::slice::from_ref(&staged),
            Some(&record),
            false,
        )
        .await
        .expect("the deciding batch");
    assert!(outcome.is_committed(), "the successor version published");
    expect_ok(settled_operations(&fixture), "the settlement");

    let reference = fixture
        .store
        .lineage_ref(
            &mindcore_runtime::knowledge::store::OperationId::bare(operation).expect("a bare id"),
        )
        .expect("the record's ref");
    let retained = Retained::new(reference, record).expect("the ref and spelling agree");

    expect_ok(
        inbound_index(
            &fixture.connection,
            &fixture.store,
            std::slice::from_ref(&retained),
        )
        .await,
        "the production index refresh",
    );

    let successor: (String, String, String) = sqlx::query_as(
        "SELECT target_collection, target_entry_id, target_section_id FROM supersedes_index \
         WHERE source_collection = ? AND source_entry_id = ? AND source_section_id = ?",
    )
    .bind(COLLECTION)
    .bind(DOC)
    .bind("alpha")
    .fetch_one(
        &mut *fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the source-keyed successor row");
    assert_eq!(
        successor,
        (COLLECTION.to_string(), DOC.to_string(), "beta".to_string()),
        "a target: None binding names its own document as the successor"
    );
}
