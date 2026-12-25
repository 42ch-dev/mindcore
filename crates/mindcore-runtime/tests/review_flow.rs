//! The drift review flow: explicit, attributed decisions and an explicit re-anchor over the
//! ordinary write boundary (`knowledge-derived-views.md` §4, drift review OD-6).
//!
//! The fixture drives the production face over a real tenant authority database and a real bare
//! document repository: a document whose section drifted, one or more anchored owners written
//! through the ordinary Fact boundary, and every review call going through
//! [`MindReviewDecisions`] — the same entry an in-process caller uses.

use std::sync::Arc;

use mindcore_sqlite::ConnectionHandle;
use serde_json::{json, Value};
use sqlx::Connection as _;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::{AnchorTarget, MindKnowledgePort, MindReviewDecisions, Reanchored};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
use mindcore_sqlite::derived_views::{read_decisions, Decision, DecisionStatus, FindingKey};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{MindStore, RoutedKnowledgeStore, TenantAuthorities};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::{KnowledgeEntry, Principal, Scope};

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const OWNER: &str = "p_wren";
const REVIEWER: &str = "p_reviewer";
const READER: &str = "p_reader";
const NOW: &str = "2026-12-04T09:00:00.000Z";

/// The bare composition: the fixture's gate settlements run on the test's own polling.
fn bare_services() -> &'static mindcore_spi::HostServices {
    static SERVICES: std::sync::LazyLock<mindcore_spi::HostServices> =
        std::sync::LazyLock::new(mindcore_spi::HostServices::single_threaded);
    &SERVICES
}

/// A canonical document with two anchored sections; `alpha`'s and `beta`'s bodies are the edits.
fn bytes(alpha: &str, beta: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: docs/spec.source\nsummary: Review fixture\n---\n\n\
         # Review Fixture\n\n\
         ## Alpha {{#alpha kind=note}}\n\n{alpha}\n\n\
         ## Beta {{#beta kind=note}}\n\n{beta}\n"
    )
    .into_bytes()
}

struct Harness {
    _dir: TempDir,
    authorities: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
    connection: ConnectionHandle,
    store: Arc<GitDocumentStore>,
    collection: String,
}

impl Harness {
    /// One tenant, one registered Mind and its collection, and the drifted document: v1 carries
    /// both sections untouched, v2 revises `alpha`.
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("root")).await,
            "the authority root",
        ));
        let authority = expect_ok(authorities.for_tenant(TENANT).await, "the tenant");
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = expect_ok(repos.for_tenant(TENANT).await, "the tenant's repository");
        let database = authority.directory.join("authority.sqlite3");
        let mind_store = MindStore::open(&database).await.expect("a migrated store");
        let mut lease = mind_store
            .connection()
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        expect_ok(
            mindcore_sqlite::minds::create(
                &mut tx,
                &CreateMind {
                    mind_id: Some(MindId::new(MIND)),
                    display_name: None,
                    owner: CallerId::new(OWNER),
                },
            )
            .await,
            "the Mind registry row",
        );
        tx.commit().await.expect("commit the Mind");
        drop(lease);
        let connection = mind_store.connection();
        let collection = knowledge_collection_of(&MindId::new(MIND));
        let harness = Self {
            _dir: dir,
            authorities,
            repos,
            connection,
            store,
            collection,
        };
        // The production order: activate the empty tenant, publish v1 and v2 through the gate, and let
        // the publish seat the disclosure record review admission reads.
        expect_ok(
            mindcore_runtime::spoke::entry::activation::activate(&harness.connection).await,
            "the tenant's activation",
        );
        harness
            .gate_publish("req-v1", None, bytes("alpha body", "beta body"))
            .await;
        harness
            .gate_publish("req-v2", Some(1), bytes("alpha body, revised", "beta body"))
            .await;
        harness
    }

    /// One document write through the production gate, the same entry the served writes use.
    async fn gate_publish(&self, request_id: &str, base: Option<u64>, body: Vec<u8>) -> u64 {
        let hex: String = request_id
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let digest: String = format!("{hex:0<64}").chars().take(64).collect();
        let request = mindcore_runtime::spoke::entry::gate::GateRequest {
            principal_id: OWNER,
            session_id: "1733020800000000000-1",
            request_id,
            request_digest: &digest,
            tool: "knowledge-port",
            targets: vec![mindcore_runtime::spoke::entry::gate::Target {
                collection: self.collection.clone(),
                entry_id: "spec.source".to_owned(),
                base,
                bytes: body,
            }],
            dependencies: None,
            lease_expires_at: "2030-01-01T00:00:00.000000000Z",
        };
        let receipt = expect_ok(
            mindcore_runtime::spoke::entry::gate::write(
                &self.connection,
                &self.store,
                &request,
                bare_services(),
            )
            .await,
            "the gate publish",
        );
        match receipt {
            mindcore_runtime::spoke::entry::receipt::Receipt::Committed(outcomes) => {
                outcomes[0].version.expect("a published version")
            }
            other => panic!("the gate publish did not commit: {other:?}"),
        }
    }

    /// The served review face over this harness's authority and document-store caches.
    fn review(&self) -> MindReviewDecisions {
        MindReviewDecisions::new(Arc::clone(&self.authorities), Arc::clone(&self.repos))
    }

    /// The configured boundary the re-anchor writes through.
    fn port(&self) -> MindKnowledgePort {
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.authorities)));
        MindKnowledgePort::new(
            Arc::clone(&self.authorities),
            Arc::clone(&self.repos),
            routed.clone(),
            routed,
        )
    }

    /// Publishes one document's next head in an explicit collection.
    async fn publish_in(&self, collection: &str, entry_id: &str, body: &[u8]) -> u64 {
        let document = DocumentRef {
            collection: collection.to_owned(),
            entry_id: entry_id.to_owned(),
        };
        let attempt = self.store.begin_attempt().await.expect("an attempt");
        let head = self
            .store
            .head(&document)
            .await
            .expect("the head")
            .map(|head| head.version);
        let staged = self
            .store
            .stage(StageRequest {
                document: &document,
                path: &format!("docs/{entry_id}.md"),
                bytes: body,
                expected_base: head,
                attempt: &attempt,
            })
            .await
            .expect("a staged document");
        self.store
            .publish(&attempt, &staged)
            .await
            .expect("a published head")
            .version
    }

    fn document(&self) -> DocumentRef {
        DocumentRef {
            collection: self.collection.clone(),
            entry_id: "spec.source".to_owned(),
        }
    }

    /// One anchored Fact, written through the ordinary row boundary the way a producer writes it.
    async fn seed_owner(&self, entry_id: &str, anchor: &Value) {
        self.seed_owner_in(&self.collection.clone(), entry_id, anchor)
            .await;
    }

    /// One anchored Fact in an explicit collection: the owner another Mind's write names.
    async fn seed_owner_in(&self, collection: &str, entry_id: &str, anchor: &Value) {
        let entry = KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody {
                summary: Some("an anchored owner".to_owned()),
                ..KnowledgeEntryBody::default()
            },
            canonical_name: KnowledgeEntryCanonicalName::try_from(format!("{entry_id} name"))
                .expect("a canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_owned(),
            entry_type: "claim".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: None,
            schema_version: std::num::NonZeroU64::new(1).expect("a non-zero schema"),
            source_anchor: Some(
                serde_json::from_value(json!({
                    "schema_version": 1,
                    "source_id": "docs/spec.source",
                    "extensions": {"mindcore": {"document_anchor": anchor}},
                }))
                .expect("the anchor shape parses"),
            ),
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        let mut lease = self
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin the owner row");
        expect_ok(
            mindcore_sqlite::write_entry(&mut tx, collection, entry, None).await,
            "the owner row",
        );
        tx.commit().await.expect("commit the owner row");
    }

    /// One Cognition record anchored to the document, under its own carrier row.
    async fn seed_record(&self, host: &str, record_id: &str, anchor: &Value) {
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(&self.collection)
        .bind(host)
        .bind(
            json!({
                "body": {"summary": "an unanchored carrier"},
                "canonical_name": format!("{host} name"),
                "entry_id": host,
                "entry_type": "claim",
                "extensions": {},
                "modules": {},
                "schema_version": 1,
                "status": "confirmed",
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the carrier row");
        sqlx::query(
            "INSERT INTO cognition_records (collection, entry_id, append_seq, record_id, payload) \
             VALUES (?, ?, 1, ?, ?)",
        )
        .bind(&self.collection)
        .bind(host)
        .bind(record_id)
        .bind(
            json!({
                "kind": "belief",
                "record_id": record_id,
                "holder": {"kind": "knowledge_entry", "id": host, "namespace": "mindcore"},
                "extensions": {"mindcore": {"document_anchor": anchor}},
            })
            .to_string(),
        )
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the record row");
    }

    /// Discloses one document to its owner alone, as a viewpoint-private record does.
    async fn hide_document(&self, collection: &str, entry_id: &str, owner: &str) {
        sqlx::query(
            "UPDATE knowledge_entries \
             SET payload = json_set(payload, '$.disclosure', 'owner-private', '$.owner', ?) \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(owner)
        .bind(collection)
        .bind(entry_id)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the disclosure rewrite");
    }

    /// Rewrites an owner's stored payload directly: the anchor moving by some path that is not the
    /// review flow.
    async fn write_anchor_direct(&self, entry_id: &str, anchor: &Value) {
        let mut payload = self.owner_row(entry_id).await.0;
        payload["source_anchor"]["extensions"]["mindcore"]["document_anchor"] = anchor.clone();
        sqlx::query(
            "UPDATE knowledge_entries SET payload = ? WHERE collection = ? AND entry_id = ?",
        )
        .bind(payload.to_string())
        .bind(&self.collection)
        .bind(entry_id)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the anchor rewrite");
    }

    /// The row count of one review table.
    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(
                &mut *self
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the row count")
    }

    async fn grant(&self, principal: &str, capabilities: &[&str]) {
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(format!("grt_{MIND}_{principal}"))
        .bind(MIND)
        .bind(principal)
        .bind(serde_json::to_string(capabilities).expect("capabilities"))
        .bind(NOW)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed the grant");
    }

    /// The stored payload and revision of one owner row.
    async fn owner_row(&self, entry_id: &str) -> (Value, i64) {
        self.owner_row_in(&self.collection.clone(), entry_id).await
    }

    /// The stored payload and revision of one owner row in an explicit collection.
    async fn owner_row_in(&self, collection: &str, entry_id: &str) -> (Value, i64) {
        let (payload, revision): (String, i64) = sqlx::query_as(
            "SELECT payload, revision FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(collection)
        .bind(entry_id)
        .fetch_one(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the owner row");
        (
            serde_json::from_str(&payload).expect("the stored payload is JSON"),
            revision,
        )
    }

    /// Every decision row in its stored form, one JSON array per row: a rebuild that rewrites a
    /// column must fail a comparison, and a decoded value would not see it.
    async fn decision_rows(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT json_array(collection, owner_kind, owner_identity, document_collection, \
                    document_entry_id, section_id, document_version, finding_kind, status, \
                    reviewer, decided_at, note) \
             FROM finding_review_decisions \
             ORDER BY document_entry_id, section_id, finding_kind, owner_kind, owner_identity",
        )
        .fetch_all(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the decision rows")
    }
}

fn anchor(version: u64, section: Option<&str>) -> Value {
    let mut anchor = json!({
        "collection": knowledge_collection_of(&MindId::new(MIND)),
        "entry_id": "spec.source",
        "version": version,
    });
    if let Some(section) = section {
        anchor["section"] = json!(section);
    }
    anchor
}

/// An anchor naming `collection`'s `spec.source`, at `version`, on `alpha`.
fn anchor_of(collection: &str, version: u64) -> Value {
    json!({
        "collection": collection,
        "entry_id": "spec.source",
        "version": version,
        "section": "alpha",
    })
}

/// One hand-built finding key: the shape a caller can name without reading the listing.
fn key_of(
    owner_collection: &str,
    owner_entry: &str,
    document: &DocumentRef,
    section: &str,
) -> FindingKey {
    let owner = mindcore_sqlite::derived_views::Owner::Fact {
        collection: owner_collection,
        entry_id: owner_entry,
    };
    FindingKey::new(
        &owner,
        &document.collection,
        &document.entry_id,
        section,
        "section_modified",
        2,
    )
}

fn principal_of(principal_id: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": principal_id,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("principal JSON matches the schema")
}

/// The scope a review write runs under: the caller's binding is what the boundary write is
/// attributed to.
fn bound_scope(principal_id: &str) -> Scope {
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches the schema");
    mindcore_sqlite::bind_caller(&mut scope, principal_id, TENANT, "1733328000000000000-1");
    scope
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn expect_refused<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
        SpokeResult::Reject(reject) => reject,
    }
}

fn reason_of(reject: &SpokeReject) -> &str {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// The one finding of the drifted document, as the review read returns it.
async fn only_finding(harness: &Harness) -> FindingKey {
    let findings = expect_ok(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "the findings",
    );
    assert_eq!(
        findings.items.len(),
        1,
        "the drifted alpha anchor is the one finding"
    );
    findings.items[0].evidence.key.clone()
}

/// The review read names the finding, a dismissal is attributed to the admitted caller, and the
/// decision comes back joined.
#[tokio::test]
async fn a_dismissal_is_attributed_and_joined_to_its_finding() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    let key = only_finding(&harness).await;
    assert_eq!(key.section_id, "alpha");
    assert_eq!(key.finding_kind, "section_modified");
    assert_eq!(key.document_version, 2, "the key names the source's head");
    assert_eq!(key.owner_kind, "fact");

    let decision = expect_ok(
        harness
            .review()
            .decide(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &key,
                DecisionStatus::Dismissed,
                Some("the wording change is editorial"),
            )
            .await,
        "the dismissal",
    );
    assert_eq!(decision.status, DecisionStatus::Dismissed);
    assert_eq!(
        decision.reviewer, REVIEWER,
        "the reviewer is the admitted caller, never a caller-supplied string"
    );
    assert!(
        !decision.decided_at.is_empty(),
        "the decision is timestamped"
    );

    let findings = expect_ok(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "the joined findings",
    );
    assert_eq!(findings.items.len(), 1);
    let joined = findings.items[0]
        .decision
        .as_ref()
        .expect("the item carries its decision");
    assert_eq!(joined.status, DecisionStatus::Dismissed);
    assert_eq!(
        joined.note.as_deref(),
        Some("the wording change is editorial")
    );
    assert!(findings.orphaned.is_empty());
}

/// A caller without a write grant may read the findings and decides nothing.
#[tokio::test]
async fn a_read_only_caller_cannot_decide() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness.grant(READER, &["knowledge_read"]).await;
    harness.grant(REVIEWER, &["knowledge_read"]).await;
    let key = only_finding(&harness).await;

    let refused = expect_refused(
        harness
            .review()
            .decide(
                &principal_of(READER),
                &bound_scope(READER),
                &harness.document(),
                &key,
                DecisionStatus::Accepted,
                None,
            )
            .await,
        "a decision without the write grant",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized, "{refused:?}");
    assert_eq!(refused.message, "knowledge scope not authorized");
    assert!(harness.decision_rows().await.is_empty());
}

/// A decision about a key the document's evidence does not carry is refused, and the status that
/// only a re-anchor may write is refused on the plain decision path.
#[tokio::test]
async fn a_decision_naming_no_finding_and_a_borrowed_reanchor_are_refused() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    let key = only_finding(&harness).await;

    let mut absent = key.clone();
    absent.section_id = "nope".to_owned();
    let refused = expect_refused(
        harness
            .review()
            .decide(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &absent,
                DecisionStatus::Accepted,
                None,
            )
            .await,
        "a decision about no finding",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(reason_of(&refused), "FINDING_NOT_FOUND");

    let refused = expect_refused(
        harness
            .review()
            .decide(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &key,
                DecisionStatus::Reanchored,
                None,
            )
            .await,
        "the borrowed re-anchor status",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), "REANCHOR_NOT_A_DECISION");
    assert!(harness.decision_rows().await.is_empty());
}

/// A re-anchor writes the owner through the ordinary boundary and records the decision: the anchor
/// moves to the head, the revision advances once, the receipt names both, and a replay writes
/// nothing new.
#[tokio::test]
async fn a_reanchor_writes_the_owner_through_the_boundary_and_records_the_decision() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    let key = only_finding(&harness).await;
    let (before, revision) = harness.owner_row("ke_fact").await;
    assert_eq!(revision, 1);

    let target = AnchorTarget {
        version: 2,
        section: Some("alpha".to_owned()),
    };
    let reanchored: Reanchored = expect_ok(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &key,
                &target,
            )
            .await,
        "the re-anchor",
    );
    assert_eq!(reanchored.owner.collection, harness.collection);
    assert_eq!(reanchored.owner.entry_id, "ke_fact");
    assert_eq!(reanchored.revision, 2, "the boundary's write settled at v2");
    assert_eq!(reanchored.decision.status, DecisionStatus::Reanchored);
    assert_eq!(reanchored.decision.reviewer, REVIEWER);

    let (after, revision) = harness.owner_row("ke_fact").await;
    assert_eq!(revision, 2);
    let moved = &after["source_anchor"]["extensions"]["mindcore"]["document_anchor"];
    assert_eq!(moved["collection"], json!(harness.collection));
    assert_eq!(moved["entry_id"], json!("spec.source"));
    assert_eq!(moved["version"], json!(2), "the anchor names the head");
    assert_eq!(moved["section"], json!("alpha"));
    assert!(
        moved["generation"]
            .as_str()
            .is_some_and(|generation| !generation.is_empty()),
        "the anchor carries the operation's own write marker: {moved}"
    );
    assert_eq!(
        after["body"], before["body"],
        "the re-anchor rewrites no content"
    );

    // The finding is gone — the owner now names the head — and the decision is retained on its own
    // key, reported orphaned rather than deleted (§4.3).
    let findings = expect_ok(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "the findings after the re-anchor",
    );
    assert!(
        findings.items.is_empty(),
        "no finding survives an anchor that names the head"
    );
    assert_eq!(findings.orphaned.len(), 1);
    assert_eq!(
        findings.orphaned[0].status,
        DecisionStatus::Reanchored,
        "the decision names the repair a human chose"
    );
    assert_eq!(findings.orphaned[0].key, key);

    // A replay of the same re-anchor writes nothing: the owner already names the target.
    let replay = expect_ok(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &key,
                &target,
            )
            .await,
        "the replayed re-anchor",
    );
    assert_eq!(replay.revision, 2, "the replay settles no second write");
    assert_eq!(harness.owner_row("ke_fact").await.1, 2);
}

/// A re-anchor names the head, not a pinned version, and writes no owner whose anchor the ordinary
/// boundary cannot rewrite.
#[tokio::test]
async fn a_reanchor_refuses_a_stale_target_and_a_record_owner() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .seed_record("ke_holder", "rec_belief", &anchor(1, Some("alpha")))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;

    let findings = expect_ok(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "the findings",
    );
    assert_eq!(
        findings.items.len(),
        2,
        "the Fact and the record both drift"
    );
    let fact_key = findings
        .items
        .iter()
        .find(|item| item.evidence.key.owner_kind == "fact")
        .expect("the Fact's finding")
        .evidence
        .key
        .clone();
    let record_key = findings
        .items
        .iter()
        .find(|item| item.evidence.key.owner_kind == "cognition_record")
        .expect("the record's finding")
        .evidence
        .key
        .clone();

    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &fact_key,
                &AnchorTarget {
                    version: 1,
                    section: Some("beta".to_owned()),
                },
            )
            .await,
        "a re-anchor to a pinned version",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), "TARGET_NOT_HEAD");
    assert_eq!(
        harness.owner_row("ke_fact").await.1,
        1,
        "nothing was written"
    );

    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &record_key,
                &AnchorTarget {
                    version: 2,
                    section: Some("alpha".to_owned()),
                },
            )
            .await,
        "a record-owner re-anchor",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), "OWNER_NOT_REANCHORABLE");
    assert!(
        harness.decision_rows().await.is_empty(),
        "a refused re-anchor records no decision"
    );

    // The owner's write is attributed to the scope's caller: a scope bound to another principal
    // would attribute it there, so it is refused before the write.
    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(READER),
                &harness.document(),
                &fact_key,
                &AnchorTarget {
                    version: 2,
                    section: Some("alpha".to_owned()),
                },
            )
            .await,
        "a re-anchor whose scope names another caller",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), "CALLER_MISMATCH");
    assert_eq!(harness.owner_row("ke_fact").await.1, 1);
}

/// Nothing re-anchors automatically: a full projection rebuild leaves every decision row and every
/// owner row byte-identical, and the finding comes back rather than being resolved.
#[tokio::test]
async fn a_rebuild_decides_nothing_and_moves_no_anchor() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    let key = only_finding(&harness).await;
    expect_ok(
        harness
            .review()
            .decide(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &key,
                DecisionStatus::Acknowledged,
                None,
            )
            .await,
        "the acknowledgement",
    );
    let decisions = harness.decision_rows().await;
    let owner = harness.owner_row("ke_fact").await;

    expect_ok(
        mindcore_runtime::spoke::entry::rebuild::rebuild(
            &harness.connection,
            harness.store.as_ref(),
        )
        .await,
        "the full projection rebuild",
    );

    assert_eq!(
        harness.decision_rows().await,
        decisions,
        "the rebuild touches no decision"
    );
    assert_eq!(
        harness.owner_row("ke_fact").await,
        owner,
        "the rebuild moves no anchor and bumps no revision"
    );
    let findings = expect_ok(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "the findings after the rebuild",
    );
    assert_eq!(
        findings.items.len(),
        1,
        "the drift is still there to review, not resolved by the rebuild"
    );
    assert_eq!(
        findings.items[0]
            .decision
            .as_ref()
            .map(|decision| decision.status),
        Some(DecisionStatus::Acknowledged),
        "the decision is still joined to its key"
    );
}

/// A re-anchored decision is authoritative: it survives a rebuild that drops the derived set, and
/// it is reported orphaned rather than reattached to a key the recompute invents.
#[tokio::test]
async fn a_reanchored_decision_survives_a_full_rebuild() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    let key = only_finding(&harness).await;
    expect_ok(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &key,
                &AnchorTarget {
                    version: 2,
                    section: Some("alpha".to_owned()),
                },
            )
            .await,
        "the re-anchor",
    );
    let decisions = expect_ok(
        read_decisions(&harness.connection, &harness.collection, "spec.source").await,
        "the decisions before the rebuild",
    );
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].status, DecisionStatus::Reanchored);

    expect_ok(
        mindcore_runtime::spoke::entry::rebuild::rebuild(
            &harness.connection,
            harness.store.as_ref(),
        )
        .await,
        "the full projection rebuild",
    );

    let after: Vec<Decision> = expect_ok(
        read_decisions(&harness.connection, &harness.collection, "spec.source").await,
        "the decisions after the rebuild",
    );
    assert_eq!(after, decisions, "the rebuild does not reopen or lose it");
    let findings = expect_ok(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "the findings after the rebuild",
    );
    assert!(findings.items.is_empty());
    assert_eq!(
        findings
            .orphaned
            .iter()
            .map(|d| d.key.clone())
            .collect::<Vec<_>>(),
        vec![key],
        "the decision stays on the key it was decided on"
    );
}

/// A document outside the Mind's admitted read set has no review state: the listing, a decision and a
/// re-anchor all answer the one absence.
#[tokio::test]
async fn a_document_outside_the_read_set_has_no_review_state() {
    let harness = Harness::open().await;
    let elsewhere = "shared:elsewhere";
    harness
        .publish_in(elsewhere, "spec.source", &bytes("alpha body", "beta body"))
        .await;
    // The refusal under test is the read set's, which precedes any admission: the foreign document
    // needs no disclosure record of its own.
    harness
        .seed_owner_in(elsewhere, "ke_other", &anchor_of(elsewhere, 1))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    let document = DocumentRef {
        collection: elsewhere.to_owned(),
        entry_id: "spec.source".to_owned(),
    };
    let key = key_of(elsewhere, "ke_other", &document, "alpha");
    let target = AnchorTarget {
        version: 2,
        section: Some("alpha".to_owned()),
    };

    let refused = expect_refused(
        harness
            .review()
            .findings(&principal_of(REVIEWER), &bound_scope(REVIEWER), &document)
            .await,
        "the listing of a document outside the read set",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert!(refused.details.is_none(), "the absence carries no details");

    let refused = expect_refused(
        harness
            .review()
            .decide(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &document,
                &key,
                DecisionStatus::Dismissed,
                None,
            )
            .await,
        "a decision about a document outside the read set",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert!(refused.details.is_none());

    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &document,
                &key,
                &target,
            )
            .await,
        "a re-anchor of a document outside the read set",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert!(refused.details.is_none());
    assert!(harness.decision_rows().await.is_empty());
    assert_eq!(harness.count("finding_reanchor_operations").await, 0);
}

/// A foreign owner is not this Mind's review state: filtered out of the listing, refused by a
/// decision, and refused by a re-anchor because its row is outside the writable collection.
#[tokio::test]
async fn a_foreign_owner_is_not_review_state() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .seed_owner_in(
            "shared:elsewhere",
            "ke_other",
            &anchor_of("shared:elsewhere", 1),
        )
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;

    let findings = expect_ok(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "the filtered findings",
    );
    assert_eq!(
        findings.items.len(),
        1,
        "only the Mind's own owner is listed"
    );
    assert_eq!(
        findings.items[0].evidence.key.collection,
        harness.collection
    );

    let foreign = key_of("shared:elsewhere", "ke_other", &harness.document(), "alpha");
    let refused = expect_refused(
        harness
            .review()
            .decide(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &foreign,
                DecisionStatus::Dismissed,
                None,
            )
            .await,
        "a decision about a foreign owner",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(reason_of(&refused), "FINDING_NOT_FOUND");

    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &foreign,
                &AnchorTarget {
                    version: 2,
                    section: Some("alpha".to_owned()),
                },
            )
            .await,
        "a re-anchor of a foreign owner",
    );
    assert_eq!(reason_of(&refused), "OWNER_NOT_IN_SCOPE", "{refused:?}");
    assert_eq!(
        harness.owner_row_in("shared:elsewhere", "ke_other").await.1,
        1,
        "the foreign owner is not written"
    );
    assert!(harness.decision_rows().await.is_empty());
}

/// A hidden owner row is not listed and cannot be decided: the listing and the decision apply the
/// owner's own disclosure, exactly as the re-anchor does before it writes.
#[tokio::test]
async fn a_hidden_owner_is_not_listed_or_decided() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .seed_owner("ke_hidden", &anchor(1, Some("alpha")))
        .await;
    harness
        .hide_document(&harness.collection, "ke_hidden", "p_other")
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;

    let findings = expect_ok(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "the filtered findings",
    );
    assert_eq!(
        findings.items.len(),
        1,
        "the hidden owner is not listed: {:?}",
        findings
            .items
            .iter()
            .map(|item| item.evidence.key.owner_identity.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        findings.items[0].evidence.key.owner_identity,
        json!([harness.collection, "ke_fact"])
    );

    let hidden = key_of(
        &harness.collection,
        "ke_hidden",
        &harness.document(),
        "alpha",
    );
    let refused = expect_refused(
        harness
            .review()
            .decide(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &hidden,
                DecisionStatus::Dismissed,
                None,
            )
            .await,
        "a decision on a hidden owner",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(reason_of(&refused), "FINDING_NOT_FOUND");
    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &hidden,
                &AnchorTarget {
                    version: 2,
                    section: Some("alpha".to_owned()),
                },
            )
            .await,
        "a re-anchor of a hidden owner",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert!(harness.decision_rows().await.is_empty());
}

/// A document disclosed to another viewpoint is hidden from this caller's review state.
#[tokio::test]
async fn a_hidden_document_has_no_review_state() {
    let harness = Harness::open().await;
    harness
        .hide_document(&harness.collection, "spec.source", "p_other")
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    let refused = expect_refused(
        harness
            .review()
            .findings(
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
            )
            .await,
        "a document disclosed to another viewpoint",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert!(refused.details.is_none());
}

/// A re-anchor is answered from its own recorded operation: a key nobody re-anchored is refused even
/// when the owner's anchor already names the target.
#[tokio::test]
async fn a_reanchor_refuses_a_forged_key_and_an_unrelated_anchor_move() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    let key = only_finding(&harness).await;

    // A key with no evidence at all: refused, and no operation is opened for it.
    let mut forged = key.clone();
    forged.section_id = "beta".to_owned();
    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &forged,
                &AnchorTarget {
                    version: 2,
                    section: Some("beta".to_owned()),
                },
            )
            .await,
        "a forged key",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
    assert_eq!(harness.count("finding_reanchor_operations").await, 0);

    // The anchor moved by another path to the very target the caller names: with no operation behind
    // it, `reanchored` would claim a write nobody made.
    harness
        .write_anchor_direct("ke_fact", &anchor(2, Some("alpha")))
        .await;
    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &key,
                &AnchorTarget {
                    version: 2,
                    section: Some("alpha".to_owned()),
                },
            )
            .await,
        "an anchor moved by another path",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), "ALREADY_AT_TARGET");
    assert!(harness.decision_rows().await.is_empty());
    assert_eq!(harness.count("finding_reanchor_operations").await, 0);
}

/// A principal that did not run the re-anchor cannot replay it, even holding both grants.
#[tokio::test]
async fn another_reviewer_cannot_replay_a_reanchor() {
    let harness = Harness::open().await;
    harness
        .seed_owner("ke_fact", &anchor(1, Some("alpha")))
        .await;
    harness
        .grant(REVIEWER, &["knowledge_write", "knowledge_read"])
        .await;
    harness
        .grant(READER, &["knowledge_write", "knowledge_read"])
        .await;
    let key = only_finding(&harness).await;
    let target = AnchorTarget {
        version: 2,
        section: Some("alpha".to_owned()),
    };
    expect_ok(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(REVIEWER),
                &bound_scope(REVIEWER),
                &harness.document(),
                &key,
                &target,
            )
            .await,
        "the first re-anchor",
    );

    let refused = expect_refused(
        harness
            .review()
            .reanchor(
                &harness.port(),
                &principal_of(READER),
                &bound_scope(READER),
                &harness.document(),
                &key,
                &target,
            )
            .await,
        "another reviewer's replay",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert_eq!(reason_of(&refused), "REANCHOR_OWNED_ELSEWHERE");
}
