//! Claims read routing at the serving boundary: `tenant-authority.md` §4, AC6 and AC7.
//!
//! Every case drives the real `MindKnowledgePort` over a real tenant authority and a real bare
//! repository, because the clause is about the get path, not about the decision table — the
//! table itself is unit-tested in `entry::routing`. The three clauses are:
//!
//! - a head published before its claim update is served, and the claim repairs to `published`;
//! - no release happens while a head exists (a `reserved` id with a head is not freed);
//! - a `reserved` id with no head reads absent and refuses a second create as retryable.

use sqlx::Connection as _;
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use serde_json::{json, Value};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::knowledge::store::{Attribution, GitDocumentStore};
use mindcore_runtime::spoke::entry::intent::{self, Admission};
use mindcore_runtime::spoke::entry::sweep::{self, Release};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::MindKnowledgePort;
use mindcore_spi::knowledge::{
    DocumentRef, DocumentStore, LineageBinding, LineageKind, LineageRecord, StageRequest,
};
use mindcore_sqlite::derived_views::read_review_items;
use mindcore_sqlite::entry::{
    publish_claim, read_claim, read_intent, AdmittedTarget, ClaimState, ClaimTarget, IntentState,
    NewIntent, ReceiptState, TargetOperation, CLAIM_RESERVED,
};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{
    bind_caller, ConnectionHandle, MindStore, RoutedKnowledgeStore, TenantAuthorities,
};
use spoke_operations::{ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::{KnowledgeEntry, Scope};

const MIND: &str = "spc_wren";
const OWNER: &str = "p_wren";
const WRITER: &str = "p_writer";
/// A live caller whose grant carries no knowledge capability.
const STRANGER: &str = "p_stranger";
const TENANT: &str = "acme";
const SESSION: &str = "1733020800000000000-1";
const REQUEST: &str = "req-routing-1";
const LEASE: &str = "2030-01-01T00:00:00.000000000Z";
const ENTRY: &str = "spec.policy";

/// The stored bytes of a valid canonical document whose `canonical_path` ends in `spec.policy`.
const BYTES: &str = "---\ncanonical_path: docs/spec.policy\nsummary: Retention policy\n---\n\n\
# Retention\n\n## rule {#rule kind=policy}\n\nKeep thirty days.\n";

/// A second version's bytes, so the head commit's card differs from its ancestor's.
const SECOND_BYTES: &str =
    "---\ncanonical_path: docs/spec.policy\nsummary: Amended retention\n---\n\n\
# Retention\n\n## rule {#rule kind=policy}\n\nKeep thirty days.\n";

/// The move's target document id: the source's `alpha` is declared into its `beta`.
const TARGET: &str = "spec.target";

/// The target's bytes, carrying the successor section the move names.
const TARGET_BYTES: &[u8] = b"---\ncanonical_path: docs/spec.target\nsummary: Target\n---\n\n\
# Target\n\n## Beta {#beta kind=note}\n\nshared body\n";

/// The source's v1 bytes: the anchored `alpha` and an unchanged `rule`.
const SOURCE_V1: &[u8] = b"---\ncanonical_path: docs/spec.policy\nsummary: Retention policy\n---\n\n\
# Retention\n\n## Alpha {#alpha kind=note}\n\nshared body\n\n## rule {#rule kind=policy}\n\nKeep thirty days.\n";

/// The source's v2 bytes: `alpha` is gone, so its finding is the one a target advance changes.
const SOURCE_V2: &[u8] =
    b"---\ncanonical_path: docs/spec.policy\nsummary: Amended retention\n---\n\n\
# Retention\n\n## rule {#rule kind=policy}\n\nKeep thirty days.\n";

struct Harness {
    dir: TempDir,
    authorities: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
    connection: ConnectionHandle,
    port: MindKnowledgePort,
}

impl Harness {
    /// The tenant, its Mind and the writer's grants — and **no repository**.
    ///
    /// The repository is opened only by a case that publishes, so a case can prove the read path
    /// leaves an absent one absent (`AC6`'s reserved-with-no-head clause).
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary directory");
        let authorities = Arc::new(
            match TenantAuthorities::open(dir.path().join("authority")).await {
                SpokeResult::Ok(tenants) => tenants,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let db = match authorities.for_tenant(TENANT).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("tenant {TENANT}: {reject:?}"),
        };
        let mind_store =
            MindStore::from_tenant(&db, mindcore_runtime::HostServices::single_threaded());
        let connection = mind_store.connection();
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        let created = mindcore_sqlite::minds::create(
            &mut tx,
            &CreateMind {
                mind_id: Some(MindId::new(MIND)),
                display_name: None,
                owner: CallerId::new(OWNER),
            },
        )
        .await;
        match created {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("seed the mind: {reject:?}"),
        }
        tx.commit().await.expect("commit mind");
        drop(lease);
        seed_grant(&connection, WRITER, &["knowledge_read", "knowledge_write"]).await;
        seed_grant(&connection, STRANGER, &["memory_recall"]).await;
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let port = MindKnowledgePort::new(
            Arc::clone(&authorities),
            Arc::clone(&repos),
            routed.clone(),
            routed,
        );
        Self {
            dir,
            authorities,
            repos,
            connection,
            port,
        }
    }

    /// Where this tenant's repository would be, whether or not it exists.
    fn repository(&self) -> std::path::PathBuf {
        self.dir.path().join("authority/tenants/acme/knowledge.git")
    }

    /// The tenant's document store, opened on first use.
    async fn store(&self) -> Arc<GitDocumentStore> {
        expect_ok(self.repos.for_tenant(TENANT).await, "the tenant's store")
    }

    fn collection(&self) -> String {
        knowledge_collection_of(&MindId::new(MIND))
    }

    /// Admit one create of [`ENTRY`] and leave the intent `staging` with one `reserved` claim.
    async fn reserve(&self, principal: &str, request: &str) {
        let targets = [AdmittedTarget {
            collection: &self.collection(),
            entry_id: ENTRY,
            operation: TargetOperation::Create,
        }];
        let digest = "0".repeat(64);
        let admitted = intent::admit(
            &self.connection,
            &NewIntent {
                collection: &self.collection(),
                principal_id: principal,
                request_id: request,
                session_id: SESSION,
                request_digest: &digest,
                tool: "knowledge-port",
                compiler: "canonical-knowledge/2",
                targets: &targets,
                dependencies: &[],
                lease_expires_at: LEASE,
            },
        )
        .await;
        assert!(
            matches!(admitted, SpokeResult::Ok(Admission::Fresh)),
            "the reservation: {admitted:?}"
        );
    }

    /// Publish [`ENTRY`] straight through the seam: the head moves, no claim is touched.
    ///
    /// This is the crash window §4 repairs — a compare-and-swap that landed while its I2 never
    /// ran — so it is built by the primitive itself, not by the gate that would also write it.
    async fn publish_head(&self) {
        self.publish_head_attributed(WRITER, REQUEST).await;
    }

    /// Publish [`ENTRY`] with an attribution naming exactly `principal` and `request`.
    ///
    /// The attribution is the repair's proof, so a case that wants an external head names another
    /// request here and gets a head this tenant's reservation did not publish.
    async fn publish_head_attributed(&self, principal: &str, request: &str) {
        let document = DocumentRef {
            collection: self.collection(),
            entry_id: ENTRY.to_string(),
        };
        let store = self.store().await;
        let attempt = store.begin_attempt().await.expect("the attempt");
        let candidate = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/spec.policy",
                    bytes: BYTES.as_bytes(),
                    expected_base: None,
                    attempt: &attempt,
                },
                &Attribution {
                    principal: principal.to_string(),
                    session: SESSION.to_string(),
                    request_id: request.to_string(),
                    digest: "0".repeat(64),
                    tool: "knowledge-port".to_string(),
                    compiler: "canonical-knowledge/2".to_string(),
                    dependencies: Vec::new(),
                },
            )
            .await
            .expect("the stage");
        store
            .publish(&attempt, &candidate)
            .await
            .expect("the publish");
    }

    /// Publish [`ENTRY`] again as an update, so the head is a later version whose bytes differ
    /// from every earlier commit's — the property that binds the served bytes to the attested
    /// commit rather than to any commit in the chain.
    async fn publish_update(&self, principal: &str, request: &str, bytes: &str) {
        let document = DocumentRef {
            collection: self.collection(),
            entry_id: ENTRY.to_string(),
        };
        let store = self.store().await;
        let attempt = store.begin_attempt().await.expect("the attempt");
        let base = store
            .head(&document)
            .await
            .expect("the head")
            .map(|head| head.version);
        let candidate = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/spec.policy",
                    bytes: bytes.as_bytes(),
                    expected_base: base,
                    attempt: &attempt,
                },
                &Attribution {
                    principal: principal.to_string(),
                    session: SESSION.to_string(),
                    request_id: request.to_string(),
                    digest: "0".repeat(64),
                    tool: "knowledge-port".to_string(),
                    compiler: "canonical-knowledge/2".to_string(),
                    dependencies: Vec::new(),
                },
            )
            .await
            .expect("the stage");
        store
            .publish(&attempt, &candidate)
            .await
            .expect("the publish");
    }

    async fn claim(&self) -> Option<mindcore_sqlite::entry::Claim> {
        expect_ok(
            read_claim(&self.connection, &self.collection(), ENTRY).await,
            "the claim",
        )
    }

    /// One by-id read of [`ENTRY`] as `WRITER`, through the served face.
    async fn read(&self) -> SpokeResult<KnowledgeEntry> {
        self.read_as(WRITER).await
    }

    async fn read_as(&self, principal: &str) -> SpokeResult<KnowledgeEntry> {
        self.read_in(bound_scope(principal)).await
    }

    /// One by-id read through a scope of the caller's choosing.
    async fn read_in(&self, scope: Scope) -> SpokeResult<KnowledgeEntry> {
        self.port.get_scoped_knowledge_entry(&scope, ENTRY).await
    }

    /// One by-id read by a caller whose grant does not carry `knowledge_read`.
    async fn read_without_the_capability(&self) -> SpokeReject {
        expect_refused(
            self.read_as(STRANGER).await,
            "the read without the capability",
        )
    }

    async fn observed_intent(&self) -> mindcore_sqlite::entry::WriteIntent {
        expect_ok(
            read_intent(&self.connection, WRITER, REQUEST).await,
            "the intent",
        )
        .expect("the intent the caller observes")
    }

    /// A second create of [`ENTRY`] by the writer, which is the refused retry AC6 names.
    async fn second_create(&self, request: &str) -> SpokeReject {
        let targets = [AdmittedTarget {
            collection: &self.collection(),
            entry_id: ENTRY,
            operation: TargetOperation::Create,
        }];
        let digest = "1".repeat(64);
        let admitted = intent::admit(
            &self.connection,
            &NewIntent {
                collection: &self.collection(),
                principal_id: WRITER,
                request_id: request,
                session_id: SESSION,
                request_digest: &digest,
                tool: "knowledge-port",
                compiler: "canonical-knowledge/2",
                targets: &targets,
                dependencies: &[],
                lease_expires_at: LEASE,
            },
        )
        .await;
        expect_refused(admitted, "the second create")
    }

    /// Publishes the next version of a named document with these bytes, straight through the
    /// store: the claim the reads repair was already reserved by [`Harness::reserve`] when the
    /// document is the read one.
    async fn publish_named(&self, entry_id: &str, bytes: &[u8]) {
        let store = self.store().await;
        let document = DocumentRef {
            collection: self.collection(),
            entry_id: entry_id.to_string(),
        };
        let attempt = store.begin_attempt().await.expect("the attempt");
        let base = store
            .head(&document)
            .await
            .expect("the head")
            .map(|head| head.version);
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: &format!("docs/{entry_id}"),
                bytes,
                expected_base: base,
                attempt: &attempt,
            })
            .await
            .expect("the staged document");
        store
            .publish(&attempt, &candidate)
            .await
            .expect("the published document");
    }

    /// Reserves and publishes the move's target through the seam, so a by-id read of it takes the
    /// served face's file branch: a claim in state `reserved` with a head existing is that read.
    async fn reserve_and_publish_target(&self) {
        let targets = [AdmittedTarget {
            collection: &self.collection(),
            entry_id: TARGET,
            operation: TargetOperation::Create,
        }];
        let digest = "2".repeat(64);
        let admitted = intent::admit(
            &self.connection,
            &NewIntent {
                collection: &self.collection(),
                principal_id: WRITER,
                request_id: "req-routing-target",
                session_id: SESSION,
                request_digest: &digest,
                tool: "knowledge-port",
                compiler: "canonical-knowledge/2",
                targets: &targets,
                dependencies: &[],
                lease_expires_at: LEASE,
            },
        )
        .await;
        assert!(
            matches!(admitted, SpokeResult::Ok(Admission::Fresh)),
            "the target's reservation: {admitted:?}"
        );
        let store = self.store().await;
        let target = DocumentRef {
            collection: self.collection(),
            entry_id: TARGET.to_string(),
        };
        let attempt = store.begin_attempt().await.expect("the attempt");
        let candidate = store
            .stage(StageRequest {
                document: &target,
                path: "docs/spec.target",
                bytes: TARGET_BYTES,
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("the staged target");
        store
            .publish(&attempt, &candidate)
            .await
            .expect("the published target");
    }

    /// Writes the settled move record — the named source's `alpha` into `target_entry`'s `beta` —
    /// the way the store's own path settles a declaration: record, deciding batch, settlement
    /// pass. A binding may name the source as its own target.
    async fn settle_move_from(&self, source_entry: &str, target_entry: &str, operation_id: &str) {
        let store = self.store().await;
        let record = LineageRecord {
            operation_id: operation_id.to_string(),
            bindings: vec![LineageBinding {
                document: DocumentRef {
                    collection: self.collection(),
                    entry_id: source_entry.to_string(),
                },
                from_section: "alpha".to_string(),
                to_section: "beta".to_string(),
                kind: LineageKind::Move,
                target: Some(DocumentRef {
                    collection: self.collection(),
                    entry_id: target_entry.to_string(),
                }),
            }],
        };
        store
            .write_lineage(&record)
            .await
            .expect("the lineage record");
        let attempt = store.begin_attempt().await.expect("the attempt");
        let elsewhere = DocumentRef {
            collection: self.collection(),
            entry_id: "spec.elsewhere".to_string(),
        };
        // The batch target advances rather than re-creates: a second settled record for another
        // source reuses the same batch document at its next version.
        let base = store
            .head(&elsewhere)
            .await
            .expect("the head")
            .map(|head| head.version);
        let candidate = store
            .stage(StageRequest {
                document: &elsewhere,
                path: "docs/spec.elsewhere",
                bytes: b"---\ncanonical_path: docs/spec.elsewhere\nsummary: Elsewhere\n---\n\n\
                          # Elsewhere\n\n## Body {#body kind=note}\n\nelsewhere\n",
                expected_base: base,
                attempt: &attempt,
            })
            .await
            .expect("the staged batch target");
        store
            .publish_batch(
                operation_id,
                &attempt,
                std::slice::from_ref(&candidate),
                Some(&record),
                false,
            )
            .await
            .expect("the deciding batch");
        store.settle_pending().expect("the settlement pass");
    }

    /// Inserts one fact owner anchored to a named document's `alpha` at `version`, the row the
    /// finding read classifies from.
    async fn insert_anchor(&self, owner_id: &str, anchored: &str, version: u64) {
        let anchor = json!({
            "collection": self.collection(),
            "entry_id": anchored,
            "version": version,
            "section": "alpha",
        });
        let payload = json!({
            "body": {"summary": "an anchored owner"},
            "canonical_name": format!("{owner_id} name"),
            "entry_id": owner_id,
            "entry_type": "claim",
            "extensions": {},
            "modules": {},
            "schema_version": 1,
            "source_anchor": {
                "schema_version": 1,
                "source_id": &format!("docs/{anchored}"),
                "extensions": {"mindcore": {"document_anchor": anchor}},
            },
            "status": "confirmed",
        });
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
             updated_at) VALUES (?, ?, 1, ?, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
        )
        .bind(self.collection())
        .bind(owner_id)
        .bind(payload.to_string())
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the owner row");
    }

    /// One by-id read of the move's target through the served face.
    async fn read_target(&self) -> SpokeResult<KnowledgeEntry> {
        self.port
            .get_scoped_knowledge_entry(&bound_scope(WRITER), TARGET)
            .await
    }
}

/// The source's whole stored projection, compared whole so "the refresh rewrote nothing here" is
/// a value equality over every column of its document and section rows.
async fn source_projection(
    connection: &ConnectionHandle,
    collection: &str,
) -> mindcore_sqlite::projection::StoredProjection {
    expect_ok(
        mindcore_sqlite::projection::read_document(connection, collection, ENTRY).await,
        "the projection read",
    )
    .expect("the source is projected")
}

/// Whether a successor into [`TARGET`] has been resolved into the source's stored findings.
fn names_the_successor(items: &[(String, Value)]) -> bool {
    items.iter().any(|(kind, detail)| {
        kind == "section_deleted" && detail["successors"][0]["entry_id"] == json!(TARGET)
    })
}

fn source_document(collection: &str, entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: collection.to_string(),
        entry_id: entry_id.to_string(),
    }
}

/// The stored findings of one document, as `(kind, detail)` pairs.
async fn stored_findings(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> Vec<(String, Value)> {
    let items = expect_ok(
        read_review_items(connection, collection, entry_id).await,
        "the stored findings",
    );
    items
        .into_iter()
        .map(|item| (item.evidence.key.finding_kind, item.evidence.evidence))
        .collect()
}

async fn seed_grant(connection: &ConnectionHandle, principal: &str, capabilities: &[&str]) {
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(format!("grt_{principal}"))
    .bind(MIND)
    .bind(principal)
    .bind(serde_json::to_string(capabilities).expect("capabilities"))
    .bind("2026-11-26T09:00:00.000Z")
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("seed grant");
}

fn bound_scope(principal: &str) -> Scope {
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches the schema");
    bind_caller(&mut scope, principal, TENANT, SESSION);
    scope
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: unexpectedly rejected with {reject:?}"),
    }
}

fn expect_refused<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
    }
}

fn reason(reject: &SpokeReject) -> Option<&str> {
    reject.details.as_ref()?.get("reason")?.as_str()
}

/// AC7: a head that exists while its claim still reads `reserved` is served by the by-id read,
/// and the read repairs the claim to `published`.
///
/// The head is a second version, so the bytes the read serves are distinguishable from every
/// other commit in the chain: a read that paired one commit's bytes with another's attribution
/// cannot pass it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_head_published_before_its_claim_update_is_served_and_the_claim_repairs() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Reserved),
        "the reservation is the state this case repairs"
    );
    harness.publish_head().await;
    harness.publish_update(WRITER, REQUEST, SECOND_BYTES).await;
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Reserved),
        "a publish that never reached I2 leaves the claim behind the head"
    );

    let entry = expect_ok(harness.read().await, "the by-id read");
    assert_eq!(entry.entry_id, ENTRY);
    assert_eq!(entry.entry_type, "spec");
    assert_eq!(
        entry.revision,
        Some(2),
        "the served entry names the document version the head holds"
    );
    assert_eq!(
        entry.body.summary.as_deref(),
        Some("Amended retention"),
        "the bytes are the head commit's own, not an ancestor's"
    );

    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the read repaired the claim"
    );
    assert_eq!(
        harness.claim().await.and_then(|claim| claim.principal_id),
        None,
        "a published claim belongs to the document, not to the request that repaired it"
    );
}

/// AC7's second clause, proved at the release rule: a target with a head is never freed.
///
/// The release runs the sweeper's own code, and the intent is expired, so every condition that
/// would free the reservation holds except the one under test. The release path is I3-free
/// whenever the head is provable: the pass settles the row instead of freeing it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_release_happens_while_a_head_exists() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    harness.publish_update(WRITER, REQUEST, SECOND_BYTES).await;

    let observed = expect_ok(
        read_intent(&harness.connection, WRITER, REQUEST).await,
        "the intent",
    )
    .expect("the intent the release is driven from");
    assert_eq!(observed.state, IntentState::Staging);

    let store = harness.store().await;
    let release = expect_ok(
        sweep::release(&harness.connection, &store, &observed).await,
        "the release",
    );
    assert_eq!(
        release,
        Release::Settled,
        "with a provable head the pass settles the row itself and I3 never runs"
    );
    let claim = harness.claim().await.expect("the claim survives");
    assert_eq!(
        claim.state,
        ClaimState::Published,
        "a head forces the repair, and a repaired claim is never deleted"
    );
    let settled = expect_ok(
        read_intent(&harness.connection, WRITER, REQUEST).await,
        "the intent after the release",
    )
    .expect("the intent row the release settled");
    assert_eq!(
        settled.state,
        IntentState::Settled,
        "the row leaves the expiry queue by settling, not by being freed"
    );
    assert_eq!(
        settled.receipt,
        Some(ReceiptState::Committed),
        "the settled row carries the committed receipt"
    );
    assert_eq!(
        expect_ok(harness.read().await, "the read after the release").revision,
        Some(2),
        "the document is still served"
    );
}

/// AC6: a `reserved` id with no head reads absent through the get path, and a second create is
/// refused as a retryable conflict — not as an existing entry, which would be a permanent answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reserved_id_with_no_head_reads_absent_and_refuses_a_second_create_as_retryable() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;

    let refused = expect_refused(harness.read().await, "the read of a live reservation");
    assert_eq!(
        refused.code,
        SpokeRejectCode::KnowledgeEntryNotFound,
        "a reservation routes no read to any store, so the id reads absent"
    );

    let second = harness.second_create("req-routing-2").await;
    assert_eq!(second.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(reason(&second), Some(CLAIM_RESERVED));
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Reserved),
        "the loser's attempt rewrote nothing"
    );
}

/// §4's first row at the serving boundary: a `legacy_occupied` id is served from SQLite, even
/// though the same id would route to the file store if its claim said `published`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_occupied_claim_routes_the_read_to_sqlite() {
    let harness = Harness::open().await;
    let collection = harness.collection();
    sqlx::query(
        "INSERT INTO knowledge_claims \
         (collection, entry_id, state, principal_id, request_id, created_at, updated_at) \
         VALUES (?, ?, 'legacy_occupied', NULL, NULL, ?, ?)",
    )
    .bind(&collection)
    .bind(ENTRY)
    .bind("2026-11-26T09:00:00.000Z")
    .bind("2026-11-26T09:00:00.000Z")
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed the legacy claim");
    let mut entry = entry_of(ENTRY);
    entry.revision = Some(1);
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES (?, ?, 1, ?, ?, ?)",
    )
    .bind(&collection)
    .bind(ENTRY)
    .bind(serde_json::to_string(&entry).expect("payload"))
    .bind("2026-11-26T09:00:00.000Z")
    .bind("2026-11-26T09:00:00.000Z")
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed the legacy row");

    let served = expect_ok(harness.read().await, "the legacy read");
    assert_eq!(
        served.body.summary.as_deref(),
        Some("legacy entry"),
        "the SQLite row is what the read answered"
    );
    assert_eq!(served.revision, Some(1), "the row's integer revision");
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::LegacyOccupied),
        "a legacy read never repairs its claim"
    );
}

fn entry_of(entry_id: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: Some("legacy entry".to_string()),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: KnowledgeEntryCanonicalName::try_from(format!("{entry_id} name"))
            .expect("non-empty canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_string(),
        entry_type: "spec".to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: None,
        schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
        source_anchor: None,
        status: "confirmed".to_string(),
        updated_at: None,
    }
}

/// P2-1: a head is evidence of *where* to read, not of who published it.
///
/// An external head on a reserved id is served — routing is not ownership — and the claim is left
/// alone, so the sweeper still owes that reservation its `NeedsDecision` instead of releasing a
/// document whose publisher it cannot name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_external_head_is_served_but_its_claim_stays_reserved_and_the_sweeper_still_refuses() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness
        .publish_head_attributed("p_another_writer", "req-external")
        .await;

    let served = expect_ok(harness.read().await, "the read of the external head");
    assert_eq!(
        served.revision,
        Some(1),
        "the head is served: routing answers where the document lives, not who wrote it"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Reserved),
        "a head another request published is no evidence for this reservation"
    );

    let observed = harness.observed_intent().await;
    let store = harness.store().await;
    let release = expect_ok(
        sweep::release(&harness.connection, &store, &observed).await,
        "the release",
    );
    assert_eq!(
        release,
        Release::NeedsDecision,
        "the sweeper still refuses the row the read declined to explain"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Reserved),
        "the refused release left the reservation in place"
    );
}

/// P2-2: a read of an id no head names must not create or recover a repository.
///
/// The reservation exists before its attempt and its repository do, so the absent repository is
/// the ordinary state of this case — and the answer must be absent, not a store open's refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_headless_read_answers_absent_without_creating_the_repository() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    assert!(
        !harness.repository().exists(),
        "the fixture starts with no repository, which is the state under test"
    );

    let refused = expect_refused(harness.read().await, "the headless read");
    assert_eq!(refused.code, SpokeRejectCode::KnowledgeEntryNotFound);
    assert!(
        !harness.repository().exists(),
        "a read no head names must not initialize or recover the repository"
    );
}

/// P2-3: the claim is read first, but its failure must not answer a caller without the grant.
///
/// An unauthorized caller gets the one fixed refusal whether the claim query succeeds or fails, so
/// the error cannot tell it whether a row exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_query_failure_is_answered_as_the_fixed_refusal_not_as_storage() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    // The claim table is gone, so the claim read fails for every caller from here on.
    sqlx::query("DROP TABLE knowledge_claims")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("drop the claim table");

    let refused = harness.read_without_the_capability().await;
    assert_eq!(
        refused.code,
        SpokeRejectCode::NotAuthorized,
        "the claim's failure must not reach a caller without the capability"
    );
    assert_eq!(
        refused.details, None,
        "the refusal is the fixed one, carrying no driver text and no existence hint"
    );
}

/// P2-3: a leaf that exists but cannot be read is a storage refusal, not absence.
///
/// A `published` claim whose repository leaf was replaced by a plain file names a document no view
/// can open; answering that as absent would hide the document behind a routing decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unopenable_repository_refuses_instead_of_answering_absent() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    let repository = harness.repository();
    std::fs::remove_dir_all(&repository).expect("remove the repository");
    std::fs::write(&repository, b"a plain file, not a bare repository")
        .expect("replace the repository leaf");

    let refused = expect_refused(harness.read().await, "the read of a broken repository leaf");
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a real probe failure surfaces; only a missing leaf may answer absent"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the broken leaf hides is untouched"
    );
}

/// P2-3's other half: the probe's own failure is not absence either.
///
/// A repository leaf that is a symlink pointing at itself cannot be resolved at all; a read that
/// treated that as "no repository" would answer absent for a document the claim says exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unresolvable_repository_leaf_refuses_instead_of_answering_absent() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    let repository = harness.repository();
    std::fs::remove_dir_all(&repository).expect("remove the repository");
    std::os::unix::fs::symlink(&repository, &repository).expect("create the link loop");

    let refused = expect_refused(harness.read().await, "the read of an unresolvable leaf");
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a link loop is storage, not absence"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the unresolvable leaf hides is untouched"
    );
}

/// P1: the repository a read opens must be the tenant's own leaf, not wherever a swapped link
/// points.
///
/// A second tenant holds a document under the same key with a different card; acme's claim says
/// `published` and acme's caller is granted, but acme's repository leaf is a link to the other
/// tenant's store. The read must refuse on the boundary, and must not answer with the foreign
/// bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repository_leaf_swapped_for_another_tenants_store_refuses_instead_of_serving() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    // The neighbour tenant holds a document under the same entry id, so a boundary violation would
    // be visible as a successful read of the foreign bytes.
    let foreign = expect_ok(
        harness.repos.for_tenant("globex").await,
        "the neighbour tenant's store",
    );
    // The same document key acme's claim and grant resolve: the boundary, not the key, is what
    // must refuse.
    let foreign_document = DocumentRef {
        collection: harness.collection(),
        entry_id: ENTRY.to_string(),
    };
    let attempt = foreign.begin_attempt().await.expect("the attempt");
    let candidate = foreign
        .stage_attributed(
            StageRequest {
                document: &foreign_document,
                path: "docs/spec.policy",
                bytes: b"---\ncanonical_path: docs/spec.policy\nsummary: Globex secret\n---\n\n\
# Globex\n",
                expected_base: None,
                attempt: &attempt,
            },
            &Attribution {
                principal: "p_globex".to_string(),
                session: SESSION.to_string(),
                request_id: REQUEST.to_string(),
                digest: "0".repeat(64),
                tool: "knowledge-port".to_string(),
                compiler: "canonical-knowledge/2".to_string(),
                dependencies: Vec::new(),
            },
        )
        .await
        .expect("the stage");
    foreign
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");

    // Swap acme's leaf for a link to globex's repository, after the cache resolved the original.
    let acme_leaf = harness.repository();
    std::fs::remove_dir_all(&acme_leaf).expect("remove acme's repository");
    std::os::unix::fs::symlink(
        harness
            .dir
            .path()
            .join("authority/tenants/globex/knowledge.git"),
        &acme_leaf,
    )
    .expect("swap the leaf for the link");

    let refused = expect_refused(harness.read().await, "the read across the boundary");
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a foreign repository is storage, and it is never this tenant's answer"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the boundary refusal leaves acme's claim untouched"
    );
}

/// P1: a leaf that exists but points nowhere is a tampered configuration, not an absent id.
///
/// The claim says `published`, so the id is file-owned; a link whose target does not exist hides
/// that document behind a configuration fault, and the read must refuse it as storage rather than
/// answer the not-found that a genuinely absent id would give.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leaf_swapped_for_a_dangling_link_refuses_instead_of_answering_absent() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    let repository = harness.repository();
    std::fs::remove_dir_all(&repository).expect("remove the repository");
    std::os::unix::fs::symlink(
        harness.dir.path().join("authority/tenants/nowhere"),
        &repository,
    )
    .expect("swap the leaf for the dangling link");

    let refused = expect_refused(harness.read().await, "the read of a dangling leaf");
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a dangling link is storage, and must not read as an absent id"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the dangling leaf hides is untouched"
    );
}

/// A gitfile is a plain file naming a repository, and gix opens what it names — so the resolved
/// leaf must be a directory, whatever the file points at. Both shapes are refused as storage:
/// a file that names another tenant's real repository, and one that names no repository at all.
/// Neither may answer with the foreign bytes, nor as an absent id the claim says is published.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gitfile_at_the_leaf_refuses_whatever_it_points_at() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    let repository = harness.repository();
    std::fs::remove_dir_all(&repository).expect("remove acme's repository");

    // Shape one: the gitfile names globex's real repository, holding the same key.
    let globex = expect_ok(harness.repos.for_tenant("globex").await, "globex's store");
    let foreign_document = DocumentRef {
        collection: harness.collection(),
        entry_id: ENTRY.to_string(),
    };
    let attempt = globex.begin_attempt().await.expect("the attempt");
    let candidate = globex
        .stage_attributed(
            StageRequest {
                document: &foreign_document,
                path: "docs/spec.policy",
                bytes: b"---\ncanonical_path: docs/spec.policy\nsummary: Globex secret\n---\n\n\
# Globex\n",
                expected_base: None,
                attempt: &attempt,
            },
            &Attribution {
                principal: "p_globex".to_string(),
                session: SESSION.to_string(),
                request_id: REQUEST.to_string(),
                digest: "0".repeat(64),
                tool: "knowledge-port".to_string(),
                compiler: "canonical-knowledge/2".to_string(),
                dependencies: Vec::new(),
            },
        )
        .await
        .expect("the stage");
    globex
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");
    let globex_repository = harness
        .dir
        .path()
        .join("authority/tenants/globex/knowledge.git");
    std::fs::write(
        &repository,
        format!("gitdir: {}\n", globex_repository.display()),
    )
    .expect("write the gitfile");

    let refused = expect_refused(harness.read().await, "the read through a gitfile");
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a gitfile's target never passed the tenant containment, so it is storage"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the gitfile hides is untouched"
    );

    // Shape two: the gitfile names a path that holds no repository.
    std::fs::write(&repository, "gitdir: /definitely/not/a/repository\n")
        .expect("write the empty gitfile");
    let refused = expect_refused(harness.read().await, "the read through an empty gitfile");
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a gitfile naming nothing is the same refusal, not an absent id"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the gitfile hides is untouched"
    );
}

/// A directory leaf holding a `.git` gitfile makes gix's open follow the file to whatever
/// repository it names — unless the open treats the path as it is. acme's leaf names globex's
/// bare repository while holding a document under acme's own key; the read must refuse instead of
/// serving the foreign bytes under acme's claim and grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_directory_leaf_hiding_a_gitfile_refuses_instead_of_serving_the_named_store() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    let globex = expect_ok(harness.repos.for_tenant("globex").await, "globex's store");
    let foreign_document = DocumentRef {
        collection: harness.collection(),
        entry_id: ENTRY.to_string(),
    };
    let attempt = globex.begin_attempt().await.expect("the attempt");
    let candidate = globex
        .stage_attributed(
            StageRequest {
                document: &foreign_document,
                path: "docs/spec.policy",
                bytes: b"---\ncanonical_path: docs/spec.policy\nsummary: Globex secret\n---\n\n\
# Globex\n",
                expected_base: None,
                attempt: &attempt,
            },
            &Attribution {
                principal: "p_globex".to_string(),
                session: SESSION.to_string(),
                request_id: REQUEST.to_string(),
                digest: "0".repeat(64),
                tool: "knowledge-port".to_string(),
                compiler: "canonical-knowledge/2".to_string(),
                dependencies: Vec::new(),
            },
        )
        .await
        .expect("the stage");
    globex
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");

    // acme's leaf becomes a directory whose `.git` names globex's bare repository.
    let repository = harness.repository();
    std::fs::remove_dir_all(&repository).expect("remove acme's repository");
    std::fs::create_dir(&repository).expect("create the leaf directory");
    let globex_repository = harness
        .dir
        .path()
        .join("authority/tenants/globex/knowledge.git");
    std::fs::write(
        repository.join(".git"),
        format!("gitdir: {}\n", globex_repository.display()),
    )
    .expect("hide the gitfile in the leaf directory");

    let refused = expect_refused(
        harness.read().await,
        "the read through a leaf hiding a gitfile",
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "the repository the gitfile names never passed acme's containment, so it is storage"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the hidden gitfile hides is untouched"
    );
}

/// A `commondir` file redirects gix to another repository's refs, objects and config — and the
/// redirected repository has no working tree, so no earlier refusal catches it. The leaf here is
/// a valid bare skeleton whose commondir names globex's repository, which holds a document under
/// acme's own key; the read must refuse instead of serving the foreign bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_leaf_whose_commondir_redirects_to_another_tenant_refuses_instead_of_serving() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    let globex = expect_ok(harness.repos.for_tenant("globex").await, "globex's store");
    let foreign_document = DocumentRef {
        collection: harness.collection(),
        entry_id: ENTRY.to_string(),
    };
    let attempt = globex.begin_attempt().await.expect("the attempt");
    let candidate = globex
        .stage_attributed(
            StageRequest {
                document: &foreign_document,
                path: "docs/spec.policy",
                bytes: b"---\ncanonical_path: docs/spec.policy\nsummary: Globex secret\n---\n\n\
# Globex\n",
                expected_base: None,
                attempt: &attempt,
            },
            &Attribution {
                principal: "p_globex".to_string(),
                session: SESSION.to_string(),
                request_id: REQUEST.to_string(),
                digest: "0".repeat(64),
                tool: "knowledge-port".to_string(),
                compiler: "canonical-knowledge/2".to_string(),
                dependencies: Vec::new(),
            },
        )
        .await
        .expect("the stage");
    globex
        .publish(&attempt, &candidate)
        .await
        .expect("the publish");

    // acme's leaf becomes a valid bare skeleton whose `commondir` names globex.
    let repository = harness.repository();
    std::fs::remove_dir_all(&repository).expect("remove acme's repository");
    std::fs::create_dir_all(repository.join("objects")).expect("skeleton objects");
    std::fs::create_dir_all(repository.join("refs/heads")).expect("skeleton refs");
    std::fs::write(repository.join("HEAD"), "ref: refs/heads/main\n").expect("skeleton HEAD");
    std::fs::write(repository.join("config"), "[core]\n\tbare = true\n").expect("skeleton config");
    let globex_repository = harness
        .dir
        .path()
        .join("authority/tenants/globex/knowledge.git");
    std::fs::write(
        repository.join("commondir"),
        format!("{}\n", globex_repository.display()),
    )
    .expect("redirect the common directory");

    let refused = expect_refused(
        harness.read().await,
        "the read through a commondir redirect",
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a redirected common directory is storage, and never this tenant's answer"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the redirect hides is untouched"
    );
}

/// An `objects/info/alternates` file lets a local ref name a commit that is only present in a
/// foreign object store: no hash collision, no refs change. acme's leaf keeps its own refs but its
/// objects live in globex's store; the read must refuse as storage rather than return the foreign
/// content.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_alternates_link_to_another_tenants_objects_refuses_instead_of_serving() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    // Move the published objects into globex's object store, so acme's head commit is only
    // reachable through the alternates link this case plants.
    let objects = harness.repository().join("objects");
    let _globex = expect_ok(harness.repos.for_tenant("globex").await, "globex's store");
    let globex_objects = harness
        .dir
        .path()
        .join("authority/tenants/globex/knowledge.git/objects");
    copy_dir(&objects, &globex_objects).expect("copy the objects across");
    std::fs::remove_dir_all(&objects).expect("remove acme's own objects");
    std::fs::create_dir_all(objects.join("info")).expect("recreate the objects dir");
    std::fs::write(
        objects.join("info/alternates"),
        format!("{}\n", globex_objects.display()),
    )
    .expect("write the alternates link");

    let refused = expect_refused(harness.read().await, "the read through an alternates link");
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "an alternate object store is storage, never this tenant's answer"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the alternates link hides is untouched"
    );
}

/// Copy a directory tree recursively, for fixtures that move storage between tenants.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            // Both stores write the same deterministic sentinel objects, and gix
            // writes them read-only: an existing read-only target is removed, not
            // overwritten.
            if target.exists() {
                std::fs::remove_file(&target)?;
            }
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// A dangling `objects/info/alternates` symlink is the shape that separates presence from
/// reachability: gix itself would ignore the link it cannot read, but the boundary refuses
/// anything present at the path, so an entry an actor plants — reachable or not — cannot widen
/// what a read resolves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dangling_alternates_symlink_refuses_instead_of_serving() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store",
    );
    let alternates = harness
        .repository()
        .join("objects")
        .join("info")
        .join("alternates");
    std::os::unix::fs::symlink(
        harness.dir.path().join("authority/tenants/nowhere"),
        &alternates,
    )
    .expect("plant the dangling alternates link");

    let refused = expect_refused(
        harness.read().await,
        "the read with a dangling alternates link",
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a link present at the path refuses even though gix could not read it"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the claim the link hides is untouched"
    );
}
/// QC1-02: a claim routes the read to the file store, and the request's effective scope still
/// filters what that read returns — the predicate the SQLite branch already applies to its row.
///
/// The two reads differ only by `entry_types`, and they run while the head already exists under a
/// still-`reserved` claim, so the case also pins that a refused read mutated nothing: a scope
/// excluding the document's type must not repair the claim it refused to serve.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_document_is_filtered_by_the_effective_scope_before_it_is_returned_or_repaired() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Reserved),
        "the head landed before the claim update, so the reads below judge a live reservation"
    );

    // A scope that excludes this document's type answers the same not-found a filtered row gets,
    // and the claim it refused to serve is left exactly as it was.
    let excluding = scope_with_entry_types(&["character"]);
    let refused = expect_refused(
        harness.read_in(excluding).await,
        "the excluding scope's read",
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::KnowledgeEntryNotFound,
        "the document's type is outside the scope, so the answer is the row's not-found"
    );
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Reserved),
        "the refused read repaired nothing: a filtering read is not a publication witness"
    );
    // The projection is the read discipline's mutation, so it is the other half of "mutated
    // nothing": a refused read must not have projected the document it declined to serve.
    let after_refusal = expect_ok(
        mindcore_sqlite::projection::read_cursor(&harness.connection, &harness.collection(), ENTRY)
            .await,
        "the cursor after the refused read",
    );
    assert!(
        after_refusal.is_none(),
        "a read that refused to serve left no projection behind"
    );

    // The same document under a scope that names its type is served, and repairs the claim.
    let admitting = scope_with_entry_types(&["spec"]);
    let served = expect_ok(
        harness.read_in(admitting).await,
        "the admitting scope's read",
    );
    assert_eq!(served.entry_id, ENTRY);
    assert_eq!(
        harness.claim().await.map(|claim| claim.state),
        Some(ClaimState::Published),
        "the served read repaired the claim"
    );
    let after_serving = expect_ok(
        mindcore_sqlite::projection::read_cursor(&harness.connection, &harness.collection(), ENTRY)
            .await,
        "the cursor after the served read",
    );
    assert!(
        after_serving.is_some(),
        "the served read projected the document"
    );
}

/// The bound scope with an explicit `entry_types` filter.
fn scope_with_entry_types(entry_types: &[&str]) -> Scope {
    let mut scope = bound_scope(WRITER);
    scope.entry_types = Some(entry_types.iter().map(|value| value.to_string()).collect());
    scope
}

/// One canonical version whose card and section text both name `marker`, so a projection of the
/// wrong version is visible in its summary and in its indexed section text.
fn revision(marker: &str) -> String {
    format!(
        "---\ncanonical_path: docs/spec.policy\nsummary: the {marker} revision\n---\n\n\
         # Retention\n\n## rule {{#rule kind=policy}}\n\nkeep {marker} days.\n"
    )
}

/// One document's stored projection, read at one snapshot — what the read discipline wrote.
async fn projected_rows(
    connection: &ConnectionHandle,
    collection: &str,
) -> mindcore_sqlite::projection::StoredProjection {
    expect_ok(
        mindcore_sqlite::projection::read_document(connection, collection, ENTRY).await,
        "the projection",
    )
    .expect("the document is projected")
}

/// §5.1: a served by-id read leaves the document's cursor at the head it served — the store's
/// bytes are the answer, and the projection is brought to the same commit so it agrees with them.
///
/// The mutation this case catches is the read that answers without calling the seam: the cursor is
/// then absent (nothing was ever projected) and the assertions below fail on that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_by_id_read_projects_the_document_to_the_head_it_served() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    harness
        .publish_update(WRITER, REQUEST, &revision("amended"))
        .await;

    let served = expect_ok(harness.read().await, "the by-id read");
    assert_eq!(
        served.revision,
        Some(2),
        "the answer still comes from the head's own bytes"
    );

    let collection = harness.collection();
    let projected = projected_rows(&harness.connection, &collection).await;
    let cursor = projected.cursor.as_ref().expect("the read projected");
    assert_eq!(
        cursor.version, 2,
        "the cursor names the version the read served"
    );
    assert!(
        cursor.index_ready,
        "the projection is complete, not a content-only step"
    );
    assert_eq!(
        projected.document.version, 2,
        "the projected document row names the head's version"
    );
    assert_eq!(
        projected
            .document_index
            .as_ref()
            .map(|index| index.summary.as_str()),
        Some("the amended revision"),
        "the projection carries the head's card, not an ancestor's"
    );
}

/// §5.2: a collection read refuses a lagging document with `projection_lag` and writes nothing;
/// explicit recovery projects it before the next collection read.
///
/// The document is projected at v1 by the by-id read, then moves to v2 with no projection row.
/// The served face's collection read is a pure freshness check: it rejects the stale projection
/// without repairing it, and explicit recovery leaves the whole projection at v2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_collection_read_catches_a_lagging_document_up_before_ranking() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(harness.read().await, "project v1");

    let collection = harness.collection();
    let before = projected_rows(&harness.connection, &collection).await;
    assert_eq!(
        before.cursor.as_ref().map(|cursor| cursor.version),
        Some(1),
        "the lagging document starts at v1"
    );

    harness
        .publish_update(WRITER, REQUEST, &revision("amended"))
        .await;
    let refused = expect_refused(
        harness
            .port
            .list_scoped_knowledge_entries(&bound_scope(WRITER))
            .await,
        "the collection read of a lagging document",
    );
    assert_eq!(refused.code, SpokeRejectCode::InternalError);
    assert_eq!(reason(&refused), Some("projection_lag"));
    assert_eq!(
        projected_rows(&harness.connection, &collection)
            .await
            .cursor
            .as_ref()
            .map(|cursor| cursor.version),
        Some(1),
        "the refused collection read writes nothing"
    );

    let store = harness.store().await;
    expect_ok(
        mindcore_runtime::spoke::entry::rebuild::rebuild(&harness.connection, store.as_ref()).await,
        "the explicit recovery",
    );
    expect_ok(
        harness
            .port
            .list_scoped_knowledge_entries(&bound_scope(WRITER))
            .await,
        "the collection read after recovery",
    );

    let projected = projected_rows(&harness.connection, &collection).await;
    assert_eq!(
        projected.cursor.as_ref().map(|cursor| cursor.version),
        Some(2),
        "explicit recovery projected the head"
    );
    let indexed = projected
        .section_index
        .iter()
        .map(|index| index.text.as_str())
        .collect::<Vec<_>>();
    assert!(
        indexed
            .iter()
            .any(|text| text.contains("keep amended days.")),
        "no indexed section is an older version's under the current identity: {indexed:?}"
    );
    assert_eq!(
        projected
            .document_index
            .as_ref()
            .map(|index| index.summary.as_str()),
        Some("the amended revision"),
        "the document-level index is the head's too"
    );
}

/// §2.2/§3.4, through the served face: the by-id read keeps its repair discipline, while the
/// collection read refuses an unready cursor with `projection_lag` until explicit recovery.
///
/// The durable state is the one a step with an incomplete index row set leaves; the mutation this
/// case catches is the classification that reads the version and commit but not `index_ready`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unready_document_is_repaired_before_it_is_served_or_ranked() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(harness.read().await, "project v1");
    let collection = harness.collection();

    // The by-id read keeps its own read discipline: it repairs the unready index before serving.
    unready(&harness.connection, &collection).await;
    assert!(
        !projected_rows(&harness.connection, &collection)
            .await
            .cursor
            .expect("a cursor")
            .index_ready,
        "served: the state under test is an unready cursor"
    );
    expect_ok(
        harness.read().await,
        "the by-id read of an unready document",
    );
    let projected = projected_rows(&harness.connection, &collection).await;
    assert!(
        projected.cursor.expect("a cursor").index_ready,
        "served: the access repaired the index rows"
    );
    assert!(
        projected.document_index.is_some(),
        "served: the document index was rewritten"
    );
    assert_eq!(
        projected.section_index.len(),
        projected.sections.len(),
        "served: every stored section is indexed"
    );

    // The collection read is a pure freshness check: it refuses the unready cursor without
    // repairing it; explicit recovery rewrites the index rows and the next collection read serves.
    unready(&harness.connection, &collection).await;
    assert!(
        !projected_rows(&harness.connection, &collection)
            .await
            .cursor
            .expect("a cursor")
            .index_ready,
        "ranked: the state under test is an unready cursor"
    );
    let refused = expect_refused(
        harness
            .port
            .list_scoped_knowledge_entries(&bound_scope(WRITER))
            .await,
        "the collection read of an unready document",
    );
    assert_eq!(refused.code, SpokeRejectCode::InternalError);
    assert_eq!(reason(&refused), Some("projection_lag"));
    assert!(
        !projected_rows(&harness.connection, &collection)
            .await
            .cursor
            .expect("a cursor")
            .index_ready,
        "ranked: the refused read did not repair the index rows"
    );
    let store = harness.store().await;
    expect_ok(
        mindcore_runtime::spoke::entry::rebuild::rebuild(&harness.connection, store.as_ref()).await,
        "the explicit recovery",
    );
    expect_ok(
        harness
            .port
            .list_scoped_knowledge_entries(&bound_scope(WRITER))
            .await,
        "the collection read after recovery",
    );
    let projected = projected_rows(&harness.connection, &collection).await;
    assert!(
        projected.cursor.expect("a cursor").index_ready,
        "ranked: recovery repaired the index rows"
    );
    assert!(
        projected.document_index.is_some(),
        "ranked: the document index was rewritten"
    );
    assert_eq!(
        projected.section_index.len(),
        projected.sections.len(),
        "ranked: every stored section is indexed"
    );
}

/// The durable state a step with an incomplete index row set leaves: the cursor names the head's
/// version and commit, and neither index table holds a row.
async fn unready(connection: &ConnectionHandle, collection: &str) {
    for statement in [
        "UPDATE projection_cursors SET index_ready = 0 WHERE collection = ? AND entry_id = ?",
        "DELETE FROM document_index WHERE collection = ? AND entry_id = ?",
        "DELETE FROM section_index WHERE collection = ? AND entry_id = ?",
    ] {
        sqlx::query(statement)
            .bind(collection)
            .bind(ENTRY)
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("the unready state");
    }
}

/// §5.1's boundary, on the route the read discipline is most likely to break: a `published` claim
/// with no head is answered absent, and the read names no repository — so no leaf is created or
/// recovered for a document that does not exist.
///
/// The mutation this catches is a read that projects before it resolves the route: it would open
/// the store (and initialize the leaf) for an id with no head at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_published_claim_with_no_head_answers_absent_without_initialising_a_repository() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    expect_ok(
        publish_claim(
            &harness.connection,
            WRITER,
            REQUEST,
            &ClaimTarget {
                collection: &harness.collection(),
                entry_id: ENTRY,
            },
        )
        .await,
        "publish the claim, so the id routes to the file store with no head at all",
    );
    assert!(
        !harness.repository().exists(),
        "the fixture has no repository, which is the state this case preserves"
    );

    let refused = expect_refused(harness.read().await, "the headless published read");
    assert_eq!(
        refused.code,
        SpokeRejectCode::KnowledgeEntryNotFound,
        "no head is no document, and it is answered as absent"
    );
    assert!(
        !harness.repository().exists(),
        "a `published` claim with no head never initialises a repository"
    );
}

/// §2.2 through the served face: a cursor naming work the head's chain does not contain refuses the
/// by-id read, and the refusal names the document and both commits.
///
/// The by-id read's bytes are authoritative for the body, not for the projection: a desync does not
/// heal on retry, so answering the body would serve a document the projection disagrees with
/// forever. The mutation this catches is the read that discards the seam's `Desync`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_desynced_document_refuses_the_by_id_read() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(harness.read().await, "project v1");
    let collection = harness.collection();
    let head = projected_rows(&harness.connection, &collection)
        .await
        .document
        .commit;
    let foreign = "f".repeat(40);
    sqlx::query(
        "UPDATE projection_cursors SET projected_commit = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(&foreign)
    .bind(&collection)
    .bind(ENTRY)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the cursor surgery §2.2 refuses");

    let refused = expect_refused(harness.read().await, "the desynced by-id read");
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a desynced projection is a refusal, not a body served beside it"
    );
    assert!(
        refused.message.contains(&foreign) && refused.message.contains(&head),
        "the refusal names both commits: {}",
        refused.message
    );
    assert_eq!(
        reason(&refused),
        Some("projection_desync"),
        "the marker distinguishes corruption from a torn page"
    );
    assert_eq!(
        expected_commit(&harness.connection, &collection).await,
        foreign,
        "a refusal rewrites nothing: the explicit rebuild in §5.3 is the repair"
    );
}

/// §5.2's other half: `catch_up_collection` carries a `Desync` inside its successful answer, so the
/// collection read has to read it — a document off its head chain must not leave the read
/// succeeding with its stale rows rankable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_desynced_document_refuses_the_collection_read() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;
    expect_ok(harness.read().await, "project v1");
    let collection = harness.collection();
    let foreign = "f".repeat(40);
    sqlx::query(
        "UPDATE projection_cursors SET projected_commit = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(&foreign)
    .bind(&collection)
    .bind(ENTRY)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the cursor surgery §2.2 refuses");

    let refused = expect_refused(
        harness
            .port
            .list_scoped_knowledge_entries(&bound_scope(WRITER))
            .await,
        "the desynced collection read",
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::InternalError,
        "a desync inside the collection outcome is not a vacuous success"
    );
    assert_eq!(reason(&refused), Some("projection_desync"));
}

/// The cursor's commit as the projection holds it, for the "nothing was rewritten" assertion.
async fn expected_commit(connection: &ConnectionHandle, collection: &str) -> String {
    expect_ok(
        mindcore_sqlite::projection::read_cursor(connection, collection, ENTRY).await,
        "the cursor",
    )
    .expect("the cursor the refusal left in place")
    .commit
}

/// QC1-R2-01 on this end: a port built over one authority root and another root's document-store
/// cache refuses rather than projecting one tenant's chain into the other's database.
///
/// The sibling `SplitKnowledgePort` proof does not cover this wiring: the port owns the pair here,
/// and both read paths must refuse — the by-id read before it answers, the collection read before
/// it ranks. The other root's repository holds a head for the same key, so a guard that let the
/// projection through would write the foreign chain into the *selected* tenant's database (the
/// connection a projection always uses) and that is what the two cursor assertions below rule out. No
/// cursor means no rows: the §2.1 fence runs first, and rows are never written under a lost fence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repository_cache_over_another_root_refuses_both_read_paths() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;

    let foreign_dir = TempDir::new().expect("the other root's parent");
    let foreign = Arc::new(
        match TenantAuthorities::open(foreign_dir.path().join("authority")).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("the other root: {reject:?}"),
        },
    );
    // The other root's own database, read after the reads: the guard refuses before it projects
    // anywhere, so this is the half of the claim the selected tenant's cursor cannot show.
    let foreign_pool = match foreign.for_tenant(TENANT).await {
        SpokeResult::Ok(db) => db.connection.clone(),
        SpokeResult::Reject(reject) => panic!("the other root's tenant: {reject:?}"),
    };
    // The other root's repository holds a head for the same key, so a port that projected through
    // it would be visible here rather than merely opening an empty repository and writing nothing.
    let foreign_repos = Arc::new(TenantRepos::new(Arc::clone(&foreign)));
    let foreign_store = expect_ok(
        foreign_repos.for_tenant(TENANT).await,
        "the other root's store",
    );
    let document = DocumentRef {
        collection: harness.collection(),
        entry_id: ENTRY.to_string(),
    };
    let attempt = foreign_store.begin_attempt().await.expect("an attempt");
    let candidate = foreign_store
        .stage(StageRequest {
            document: &document,
            path: "docs/spec.policy",
            bytes: revision("foreign").as_bytes(),
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("the foreign stage");
    foreign_store
        .publish(&attempt, &candidate)
        .await
        .expect("the foreign head");

    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&harness.authorities)));
    let mismatched = MindKnowledgePort::new(
        Arc::clone(&harness.authorities),
        foreign_repos,
        routed.clone(),
        routed,
    );

    let collection = harness.collection();
    let by_id = expect_refused(
        mismatched
            .get_scoped_knowledge_entry(&bound_scope(WRITER), ENTRY)
            .await,
        "the mismatched by-id read",
    );
    assert_eq!(by_id.code, SpokeRejectCode::InternalError);
    assert!(
        by_id.message.contains("another authority root"),
        "the refusal names the composition fault: {}",
        by_id.message
    );
    let listed = expect_refused(
        mismatched
            .list_scoped_knowledge_entries(&bound_scope(WRITER))
            .await,
        "the mismatched collection read",
    );
    assert_eq!(listed.code, SpokeRejectCode::InternalError);
    assert!(
        listed.message.contains("another authority root"),
        "the collection read refuses the same composition: {}",
        listed.message
    );

    // A cross-root projection writes the foreign chain into this tenant's connection, so this is the
    // assertion the guard exists for; the cache's own root is checked beside it so the claim
    // covers both databases rather than only the one the reads selected.
    for (root, connection) in [
        ("the selected tenant", &harness.connection),
        ("the cache's root", &foreign_pool),
    ] {
        let cursor = expect_ok(
            mindcore_sqlite::projection::read_cursor(connection, &collection, ENTRY).await,
            "the cursor",
        );
        assert!(cursor.is_none(), "neither read path projected into {root}");
    }
}

// ── §5.2 wiring: the served by-id read hangs the derived refresh off the walk and ensures the ──
// ── bound targets through the core catch-up before it recomputes                            ──

/// The target's by-id read walks its projection forward (§5.1), and that advance is the derived
/// refresh's trigger (compass D16, §5.2): the source finding is patched from the target's chain
/// while the source's own projection — every section row included — stays byte-identical.
///
/// Mutation: remove the refresh hung off `Applied` in `projected`, and the source finding stays
/// the unpublished one the first read wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_catch_up_refreshes_the_source_finding_and_keeps_its_rows() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    // The anchored `alpha` is gone from the head, so the finding's classification needs the
    // target's chain: exactly the input a target advance changes.
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness
        .settle_move_from(ENTRY, TARGET, "op-wiring-move")
        .await;
    harness.insert_anchor("ke_moved", ENTRY, 1).await;
    let collection = harness.collection();

    expect_ok(harness.read().await, "the first read projects the source");
    let unpublished = stored_findings(&harness.connection, &collection, ENTRY).await;
    assert!(
        !names_the_successor(&unpublished),
        "the successor is unpublished before the target moves: {unpublished:?}"
    );
    let source_before = source_projection(&harness.connection, &collection).await;

    harness.reserve_and_publish_target().await;
    expect_ok(
        harness.read_target().await,
        "the target's read is the walk that refreshes the source",
    );

    let refreshed = stored_findings(&harness.connection, &collection, ENTRY).await;
    assert!(
        names_the_successor(&refreshed),
        "the refresh resolved the successor from the target's chain: {refreshed:?}"
    );
    assert_eq!(
        source_projection(&harness.connection, &collection).await,
        source_before,
        "the refresh never rewrote the source's projection"
    );
}

/// The by-id read of a source runs the core catch-up for every bound target before it recomputes
/// (§5.2): the ensure is what projects the published-but-unprojected target, and the recompute
/// that follows resolves the successor from the projection the ensure wrote.
///
/// Mutation: remove the `findings` call in the by-id read, and the target is never ensured — its
/// projection row stays absent and the successor never resolves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_by_id_read_ensures_each_bound_target_before_it_recomputes() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    // The target is published but projected by nobody: only the ensure can catch it up.
    harness
        .settle_move_from(ENTRY, TARGET, "op-wiring-move")
        .await;
    harness.reserve_and_publish_target().await;
    harness.insert_anchor("ke_moved", ENTRY, 1).await;
    let collection = harness.collection();

    let target_before = expect_ok(
        mindcore_sqlite::projection::read_document(&harness.connection, &collection, TARGET).await,
        "the target's projection read",
    );
    assert!(
        target_before.is_none(),
        "nothing has projected the target yet"
    );

    expect_ok(harness.read().await, "the by-id read of the source");

    let target_after = expect_ok(
        mindcore_sqlite::projection::read_document(&harness.connection, &collection, TARGET).await,
        "the target's projection read",
    )
    .expect("the read ensured the bound target");
    assert_eq!(
        target_after.document.version, 1,
        "the ensure ran the walk, so the target is projected at its head"
    );
    let items = stored_findings(&harness.connection, &collection, ENTRY).await;
    assert!(
        names_the_successor(&items),
        "the ensure ran before the recompute, so the successor resolved: {items:?}"
    );
}

/// A rebuild-at-cursor is the walk's precondition, not a step (§3.2): it advances no version, so
/// the refresh does not run behind its read — no source finding is rewritten, no row moves.
///
/// The first read applies the target for real, and the refresh genuinely runs (it is what writes
/// the successor into the source finding), so removing the refresh fails this case on the first
/// assertion already. The rebuild is then staged by rewinding the target's cursor to another
/// compiler at the head version, and a per-row trigger records any later rewrite of the source's
/// stored findings — the only visible difference a misplaced refresh could leave.
///
/// Mutation: hang the refresh on every walk outcome instead of `Applied`'s advance, and the
/// rebuild path rewrites the source finding and the trigger names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rebuild_at_cursor_triggers_no_refresh() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness
        .settle_move_from(ENTRY, TARGET, "op-wiring-move")
        .await;
    harness.insert_anchor("ke_moved", ENTRY, 1).await;
    // Seeded before the target exists: the stored successors are empty until a refresh runs.
    let collection = harness.collection();

    expect_ok(harness.read().await, "the source's first projection");
    // The target publishes after the source's last recompute, so only the walk's refresh —
    // triggered by the target's own advance — can resolve the successor into the stored finding.
    harness.reserve_and_publish_target().await;
    expect_ok(
        harness.read_target().await,
        "the target applies and the refresh runs",
    );
    let refreshed = stored_findings(&harness.connection, &collection, ENTRY).await;
    assert!(
        names_the_successor(&refreshed),
        "the apply's refresh wrote the successor: {refreshed:?}"
    );
    let source_before = source_projection(&harness.connection, &collection).await;

    // The target's advance is discharged by the refresh that resolved it. An obligation left
    // behind here would be a genuine debt and the read below would rightly drain it, so state it.
    assert!(
        expect_ok(
            mindcore_sqlite::projection::read_pending_refreshes(&harness.connection).await,
            "the pending rows after the apply",
        )
        .is_empty(),
        "the apply's refresh discharged the target's obligation"
    );
    // But a failed pass's row is exactly what a later read should drain, so prove the shape of the
    // rule here too: drain it before staging the rebuild, and the rebuild read has nothing owed.
    // (The stale-row case — a row nobody discharged — is what this case's trigger would then see.)

    // Any later rewrite of the source's stored findings is recorded, row by row.
    sqlx::query("CREATE TABLE finding_deletes (entry_id TEXT NOT NULL)")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the deletion log");
    sqlx::query(
        "CREATE TRIGGER finding_delete_log AFTER DELETE ON finding_evidence \
         BEGIN INSERT INTO finding_deletes (entry_id) VALUES (OLD.document_entry_id); END",
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the deletion trigger");

    // The rebuild's staging: the target's cursor names another compiler at the head version.
    sqlx::query(
        "UPDATE projection_cursors SET compiler_version = 'canonical-knowledge/1' \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind(TARGET)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the cursor rewind");

    expect_ok(harness.read_target().await, "the rebuild-at-cursor read");

    let deletions: Vec<String> =
        sqlx::query_scalar("SELECT entry_id FROM finding_deletes ORDER BY entry_id")
            .fetch_all(
                &mut *harness
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the deletion log");
    assert!(
        !deletions.iter().any(|entry| entry == ENTRY),
        "a rebuild-at-cursor refreshed the source's findings: {deletions:?}"
    );
    assert_eq!(
        source_projection(&harness.connection, &collection).await,
        source_before,
        "the source's projection is untouched by the rebuild of another document"
    );
}

// ── The five integration-review fixes, as served-face behavior ─────────────────────────────────

/// A bound target whose cursor is off its chain is a desync, not a success: the ensure answers
/// the same `projection_desync` the read's own walk answers, and the source read refuses instead
/// of recomputing against a target whose projection disagrees with its head.
///
/// Mutation: map every `Ok(_)` of the ensure to success and the read answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ensured_target_that_is_desynced_refuses_the_source_read() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness
        .settle_move_from(ENTRY, TARGET, "op-wiring-move")
        .await;
    harness.insert_anchor("ke_moved", ENTRY, 1).await;
    // The source is projected first, so the target's read is the only walk this case stages.
    expect_ok(harness.read().await, "project the source");
    harness.reserve_and_publish_target().await;
    expect_ok(harness.read_target().await, "project the target");
    let collection = harness.collection();

    // The desync: the target's cursor names a commit its head chain does not carry.
    sqlx::query(
        "UPDATE projection_cursors SET projected_commit = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind("0".repeat(40))
    .bind(&collection)
    .bind(TARGET)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the cursor corruption");

    let refused = expect_refused(harness.read().await, "the source read");
    assert_eq!(reason(&refused), Some("projection_desync"));
}

/// The ensure that advances a shared target is the first path's trigger too: the versions it
/// applied are collected and one refresh runs over them before the recompute, so every other
/// source bound to that target is patched without anyone reading it first.
///
/// The other source here has published nothing since its seed, so nothing else could refresh it:
/// only the ensure's own advance can.
///
/// Mutation: drop the `advanced` collection, or the refresh over it, and the other source's
/// finding stays the unpublished one its seed wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ensure_that_advances_a_shared_target_refreshes_the_other_source() {
    let harness = Harness::open().await;
    let collection = harness.collection();
    let other = "spec.other";
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness.settle_move_from(ENTRY, TARGET, "op-wiring-a").await;
    harness.insert_anchor("ke_a", ENTRY, 1).await;
    harness.publish_named(other, SOURCE_V1).await;
    harness.publish_named(other, SOURCE_V2).await;
    harness.settle_move_from(other, TARGET, "op-wiring-b").await;
    harness.insert_anchor("ke_b", other, 1).await;
    harness.reserve_and_publish_target().await;
    // Both sources are projected and calibrated by their own first walk — `spec.other` has no
    // claim, so its calibration is the same rebuild a served read would run. Their cited shapes
    // are in place before the target publishes, so the only refresh this read can owe the other
    // source is the one the ensure's own advance triggers.
    {
        let store = harness.store().await;
        let records = expect_ok(
            mindcore_runtime::spoke::entry::evidence::retained(store.as_ref()).await,
            "the retained records",
        );
        for document in [ENTRY, other] {
            expect_ok(
                mindcore_runtime::spoke::entry::catchup::catch_up(
                    &harness.connection,
                    store.as_ref(),
                    store.services(),
                    &source_document(&collection, document),
                )
                .await,
                &format!("project {document}"),
            );
            expect_ok(
                mindcore_runtime::spoke::entry::evidence::rebuild(
                    &harness.connection,
                    store.as_ref(),
                    &source_document(&collection, document),
                    &records,
                )
                .await,
                &format!("calibrate {document}"),
            );
        }
    }

    expect_ok(harness.read().await, "the read of the first source");

    // The other source was not the read one; only the ensure's refresh could have patched it.
    let other_findings = stored_findings(&harness.connection, &collection, other).await;
    assert!(
        names_the_successor(&other_findings),
        "the shared target's advance refreshed the other source: {other_findings:?}"
    );

    // The failure case: a second shared target publishes while an anchor the rebuild cannot
    // classify (its cited version is off the chain) is on the source. The ensure commits the
    // advance, the rebuild refuses — and the union refresh still runs **before** the refusal,
    // so the other source learns the new target without anyone reading it.
    harness.publish_named("spec.target2", TARGET_BYTES).await;
    harness
        .settle_move_from(ENTRY, "spec.target2", "op-wiring-a2")
        .await;
    harness
        .settle_move_from(other, "spec.target2", "op-wiring-b2")
        .await;
    harness.insert_anchor("ke_ghost", ENTRY, 999).await;

    let ghost = expect_refused(harness.read().await, "the read with the ghost anchor");
    assert_eq!(reason(&ghost), Some("evidence_unclassifiable"));

    let other_after = stored_findings(&harness.connection, &collection, other).await;
    assert!(
        other_after.iter().any(|(kind, detail)| {
            kind == "section_deleted"
                && detail["successors"].as_array().is_some_and(|successors| {
                    successors
                        .iter()
                        .any(|successor| successor["entry_id"] == json!("spec.target2"))
                })
        }),
        "the ensured advance refreshed the other source before the refusal: {other_after:?}"
    );
}

/// A refresh that cannot classify — the affected source has no projection at the version its
/// head names — refuses the read that caused it, and the chain back to an answer is real: the
/// source's own read projects it and recomputes, and the next target read answers.
///
/// Mutation: swallow the refresh's refusal in `projected` and the first read answers instead of
/// refusing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_that_cannot_classify_refuses_and_a_source_read_repairs() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness
        .settle_move_from(ENTRY, TARGET, "op-wiring-move")
        .await;
    harness.insert_anchor("ke_moved", ENTRY, 1).await;
    // The target publishes while the source has no projection at all: the refresh's shape read
    // cannot classify, because the projection does not hold the version the head names.
    harness.reserve_and_publish_target().await;

    let refused = expect_refused(harness.read_target().await, "the target read");
    assert_eq!(refused.code, SpokeRejectCode::InternalError);
    assert!(
        refused.message.contains("no projected rows"),
        "the refusal names the missing shape: {}",
        refused.message
    );

    // The source's own read projects it and recomputes its findings from the target's chain.
    expect_ok(harness.read().await, "the source read repairs the shape");
    // The next target read answers: the advance is `Current`, and the findings are current too.
    expect_ok(harness.read_target().await, "the target read again");

    let collection = harness.collection();
    let repaired = stored_findings(&harness.connection, &collection, ENTRY).await;
    assert!(
        names_the_successor(&repaired),
        "the source read recomputed the successor: {repaired:?}"
    );
}

/// The served source read runs the full rebuild: an anchor that never produced a finding — no
/// stored cited shape, no calibration pass — still classifies, its finding is written, and the
/// shape it used is stored for the refreshes that follow.
///
/// Mutation: serve the recompute as a patch from the stored rows instead, and the anchor has no
/// shape to classify against — the read refuses with `evidence_unclassifiable`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_read_classifies_an_anchor_that_was_never_calibrated() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness
        .settle_move_from(ENTRY, TARGET, "op-wiring-move")
        .await;
    harness.insert_anchor("ke_moved", ENTRY, 1).await;
    // No calibration: nothing has classified this anchor, and no cited shape is stored.
    harness.reserve_and_publish_target().await;

    expect_ok(harness.read().await, "the first source read");

    // The anchor classified on the rebuild path — the projection compiled the cited version —
    // and the successor resolved against the target's chain.
    let collection = harness.collection();
    let findings = stored_findings(&harness.connection, &collection, ENTRY).await;
    assert!(
        names_the_successor(&findings),
        "the never-calibrated anchor classified: {findings:?}"
    );
}

/// A binding that names the source as its own target is no deadlock: the walk no longer
/// refreshes inline, so the source's rebuild classifies first — storing the cited shapes — and
/// the union refresh that follows reads them. The first read answers.
///
/// Mutation: hang the refresh back off `projected`, before any rebuild, and the first read
/// refuses with `evidence_unclassifiable`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_self_referential_binding_survives_the_first_source_read() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    // The source binds `alpha` into its own `beta`: walking the source advances the source.
    harness
        .settle_move_from(ENTRY, ENTRY, "op-wiring-self")
        .await;
    harness.insert_anchor("ke_moved", ENTRY, 1).await;

    expect_ok(harness.read().await, "the first source read");

    let collection = harness.collection();
    let findings = stored_findings(&harness.connection, &collection, ENTRY).await;
    assert!(
        !findings.is_empty(),
        "the rebuild classified the anchored source: {findings:?}"
    );
}

/// An ensure that refuses **after** another target advanced still owes that advance's refresh: the
/// advance is committed, so every source bound to it is patched before the read refuses. Without
/// that, the retry finds the target `Current` and the other source stays on the predecessor's
/// finding forever.
///
/// Mutation: answer the ensure's refusal by discarding the advances collected so far, and the other
/// source keeps the unpublished successor its calibration wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ensure_refusal_after_an_advance_still_refreshes_the_other_source() {
    let harness = Harness::open().await;
    let collection = harness.collection();
    let other = "spec.other";
    let second = "spec.target2";
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    // Two targets, and the source binding both: `spec.target` sorts first, so its ensure advances
    // before the second one's refuses.
    harness
        .settle_move_from(ENTRY, TARGET, "op-partial-a")
        .await;
    harness
        .settle_move_from(ENTRY, second, "op-partial-b")
        .await;
    harness.insert_anchor("ke_a", ENTRY, 1).await;
    harness.publish_named(other, SOURCE_V1).await;
    harness.publish_named(other, SOURCE_V2).await;
    harness
        .settle_move_from(other, TARGET, "op-partial-c")
        .await;
    harness.insert_anchor("ke_b", other, 1).await;
    // Neither target is published yet, so both sources' calibration finds the successor
    // unpublished — the state only a target advance can change.
    {
        let store = harness.store().await;
        let records = expect_ok(
            mindcore_runtime::spoke::entry::evidence::retained(store.as_ref()).await,
            "the retained records",
        );
        for document in [ENTRY, other] {
            let source = source_document(&collection, document);
            expect_ok(
                mindcore_runtime::spoke::entry::catchup::catch_up(
                    &harness.connection,
                    store.as_ref(),
                    store.services(),
                    &source,
                )
                .await,
                &format!("project {document}"),
            );
            expect_ok(
                mindcore_runtime::spoke::entry::evidence::rebuild(
                    &harness.connection,
                    store.as_ref(),
                    &source,
                    &records,
                )
                .await,
                &format!("calibrate {document}"),
            );
        }
    }
    // The first target publishes: its ensure advances, and that advance is the refresh `other`
    // needs. The second is projected first (so a cursor exists to corrupt) and then desynced.
    harness.reserve_and_publish_target().await;
    harness.publish_named(second, TARGET_BYTES).await;
    {
        let store = harness.store().await;
        expect_ok(
            mindcore_runtime::spoke::entry::catchup::catch_up(
                &harness.connection,
                store.as_ref(),
                store.services(),
                &source_document(&collection, second),
            )
            .await,
            "project the second target",
        );
    }
    sqlx::query(
        "UPDATE projection_cursors SET projected_commit = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind("0".repeat(40))
    .bind(&collection)
    .bind(second)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the cursor corruption");

    let refused = expect_refused(
        harness.read().await,
        "the read with a desynced second target",
    );
    assert_eq!(reason(&refused), Some("projection_desync"));

    let patched = stored_findings(&harness.connection, &collection, other).await;
    assert!(
        names_the_successor(&patched),
        "the first target's advance refreshed the other source: {patched:?}"
    );
    assert!(
        !patched
            .iter()
            .any(|(kind, _)| kind == "lineage_target_unpublished"),
        "the successor is published now: {patched:?}"
    );
}

/// An ensure-index failure after the source's own walk advanced still leaves the advance's
/// obligation behind. The walk commits the cursor and the pending row in one transaction; the
/// caller's index read then fails, and the in-memory tally it never reached is irrelevant — the
/// row is what a later access finds.
///
/// Mutation: keep the obligation in the caller's `Vec` only, and this read loses the source's
/// advance for good: the cursor reads `Current`, and nothing ever refreshes the sources bound to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ensure_index_failure_after_a_walk_advance_leaves_the_obligation() {
    let harness = Harness::open().await;
    let collection = harness.collection();
    let other = "spec.other";
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness.settle_move_from(ENTRY, TARGET, "op-index-a").await;
    harness.insert_anchor("ke_a", ENTRY, 1).await;
    harness.publish_named(other, SOURCE_V1).await;
    harness.publish_named(other, SOURCE_V2).await;
    harness.settle_move_from(other, TARGET, "op-index-b").await;
    harness.insert_anchor("ke_b", other, 1).await;
    {
        let store = harness.store().await;
        let records = expect_ok(
            mindcore_runtime::spoke::entry::evidence::retained(store.as_ref()).await,
            "the retained records",
        );
        for document in [ENTRY, other] {
            let source = source_document(&collection, document);
            expect_ok(
                mindcore_runtime::spoke::entry::catchup::catch_up(
                    &harness.connection,
                    store.as_ref(),
                    store.services(),
                    &source,
                )
                .await,
                &format!("project {document}"),
            );
            expect_ok(
                mindcore_runtime::spoke::entry::evidence::rebuild(
                    &harness.connection,
                    store.as_ref(),
                    &source,
                    &records,
                )
                .await,
                &format!("calibrate {document}"),
            );
        }
    }
    harness.reserve_and_publish_target().await;
    // The source's own walk has nothing left to advance, so give it a new version to apply, and
    // make the index read the served read performs fail.
    sqlx::query(
        "CREATE TRIGGER refuse_index BEFORE INSERT ON lineage_inbound \
         BEGIN SELECT RAISE(ABORT, 'the index write is refused'); END",
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the failing index write");
    harness.publish_named(ENTRY, SOURCE_V2).await;

    expect_refused(harness.read().await, "the read whose index write fails");

    let owed = expect_ok(
        mindcore_sqlite::projection::read_pending_refreshes(&harness.connection).await,
        "the pending rows",
    );
    assert!(
        owed.contains(&(collection.clone(), ENTRY.to_owned(), 3)),
        "the walk's advance is still owed after the caller's index read failed: {owed:?}"
    );

    // The repair: the index writes again, the next read refreshes, and the row is discharged.
    sqlx::query("DROP TRIGGER refuse_index")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the index writes again");
    expect_ok(harness.read().await, "the read after the repair");
    assert!(
        expect_ok(
            mindcore_sqlite::projection::read_pending_refreshes(&harness.connection).await,
            "the pending rows after the repair",
        )
        .is_empty(),
        "the successful pass discharged the obligation"
    );
}

/// A failed pass leaves the obligation, and the **next read that advances nothing** still drains
/// it. This is the sequence the durable table exists for: the failed read committed the target's
/// advance, so the retry's walk answers `Current` — an in-memory tally would have nothing to
/// refresh, and the sources bound to that target would stay stale forever.
///
/// Mutation: return early on an empty `advanced` in `findings` or `refresh_union`, and the retry
/// reports success with the other source still on its unpublished successor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_that_advances_nothing_still_drains_the_obligation() {
    let harness = Harness::open().await;
    let collection = harness.collection();
    let other = "spec.other";
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness.settle_move_from(ENTRY, TARGET, "op-drain-a").await;
    harness.insert_anchor("ke_a", ENTRY, 1).await;
    harness.publish_named(other, SOURCE_V1).await;
    harness.publish_named(other, SOURCE_V2).await;
    harness.settle_move_from(other, TARGET, "op-drain-b").await;
    harness.insert_anchor("ke_b", other, 1).await;
    {
        let store = harness.store().await;
        let records = expect_ok(
            mindcore_runtime::spoke::entry::evidence::retained(store.as_ref()).await,
            "the retained records",
        );
        for document in [ENTRY, other] {
            let source = source_document(&collection, document);
            expect_ok(
                mindcore_runtime::spoke::entry::catchup::catch_up(
                    &harness.connection,
                    store.as_ref(),
                    store.services(),
                    &source,
                )
                .await,
                &format!("project {document}"),
            );
            expect_ok(
                mindcore_runtime::spoke::entry::evidence::rebuild(
                    &harness.connection,
                    store.as_ref(),
                    &source,
                    &records,
                )
                .await,
                &format!("calibrate {document}"),
            );
        }
    }
    harness.reserve_and_publish_target().await;

    // The failing pass: the source read refuses because its own rebuild reports an anchor it
    // cannot classify, while the target's walk has already committed the advance.
    harness.insert_anchor("ke_ghost", ENTRY, 999).await;
    let first = expect_refused(harness.read().await, "the read that fails");
    assert_eq!(reason(&first), Some("evidence_unclassifiable"));
    let owed = expect_ok(
        mindcore_sqlite::projection::read_pending_refreshes(&harness.connection).await,
        "the pending rows after the failure",
    );
    assert!(
        owed.contains(&(collection.clone(), TARGET.to_owned(), 1)),
        "the failed pass left the target's obligation: {owed:?}"
    );

    // The repair the refusal names for the recoverable shape; the invalid anchor is dropped, so
    // the next read can finish.
    sqlx::query("DELETE FROM knowledge_entries WHERE entry_id = 'ke_ghost'")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("drop the invalid anchor");

    // The retry: its walk finds every head `Current`, so it advances nothing at all.
    expect_ok(harness.read().await, "the retry");

    let drained = stored_findings(&harness.connection, &collection, other).await;
    assert!(
        names_the_successor(&drained),
        "the retry drained the obligation the failed pass left: {drained:?}"
    );
    assert!(
        !drained
            .iter()
            .any(|(kind, _)| kind == "lineage_target_unpublished"),
        "the successor is published now: {drained:?}"
    );
    assert!(
        expect_ok(
            mindcore_sqlite::projection::read_pending_refreshes(&harness.connection).await,
            "the pending rows after the retry",
        )
        .is_empty(),
        "the successful retry discharged the obligation"
    );
}

/// The collection path drains a leftover obligation with **no new advance at all**.
///
/// `list_scoped_knowledge_entries` reaches `ensured`, whose walk adopts and reindexes rather than
/// advancing: after a failed pass the collection is already at its heads, so `advanced` is empty
/// on every document and only the pending table remembers the debt. An early return on an empty
/// advance in `ensured` would leave the other source stale with nothing left to retrigger it.
///
/// Mutation: restore `if advanced.is_empty() { return Ok(()) }` in `ensured`, and the other
/// source keeps its unpublished successor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_collection_read_with_no_new_advance_drains_the_obligation() {
    let harness = Harness::open().await;
    let collection = harness.collection();
    let other = "spec.other";
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness
        .settle_move_from(ENTRY, TARGET, "op-collection-a")
        .await;
    harness.insert_anchor("ke_a", ENTRY, 1).await;
    harness.publish_named(other, SOURCE_V1).await;
    harness.publish_named(other, SOURCE_V2).await;
    harness
        .settle_move_from(other, TARGET, "op-collection-b")
        .await;
    harness.insert_anchor("ke_b", other, 1).await;
    {
        let store = harness.store().await;
        let records = expect_ok(
            mindcore_runtime::spoke::entry::evidence::retained(store.as_ref()).await,
            "the retained records",
        );
        for document in [ENTRY, other] {
            let source = source_document(&collection, document);
            expect_ok(
                mindcore_runtime::spoke::entry::catchup::catch_up(
                    &harness.connection,
                    store.as_ref(),
                    store.services(),
                    &source,
                )
                .await,
                &format!("project {document}"),
            );
            expect_ok(
                mindcore_runtime::spoke::entry::evidence::rebuild(
                    &harness.connection,
                    store.as_ref(),
                    &source,
                    &records,
                )
                .await,
                &format!("calibrate {document}"),
            );
        }
        // Every head the collection walk will enumerate is projected, so the collection read below
        // advances nothing at all — which is the whole point of the case.
        expect_ok(
            mindcore_runtime::spoke::entry::catchup::catch_up_collection(
                &harness.connection,
                store.as_ref(),
                &collection,
            )
            .await,
            "project the collection",
        );
    }
    harness.reserve_and_publish_target().await;

    // A failing pass, so a row is left owed: the source read refuses on its ghost anchor.
    harness.insert_anchor("ke_ghost", ENTRY, 999).await;
    let refused = expect_refused(harness.read().await, "the read that fails");
    assert_eq!(reason(&refused), Some("evidence_unclassifiable"));
    let owed = expect_ok(
        mindcore_sqlite::projection::read_pending_refreshes(&harness.connection).await,
        "the pending rows after the failure",
    );
    assert!(
        owed.contains(&(collection.clone(), TARGET.to_owned(), 1)),
        "the failed pass left the target's obligation: {owed:?}"
    );
    // The failing anchor goes away, so the collection read can finish.
    sqlx::query("DELETE FROM knowledge_entries WHERE entry_id = 'ke_ghost'")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("drop the invalid anchor");

    // The collection read is a pure freshness check: the owed refresh row refuses it with
    // `projection_refresh_pending` and survives the refusal.
    let refused = expect_refused(
        harness
            .port
            .list_scoped_knowledge_entries(&bound_scope(WRITER))
            .await,
        "the collection read with an owed refresh",
    );
    assert_eq!(refused.code, SpokeRejectCode::InternalError);
    assert_eq!(reason(&refused), Some("projection_refresh_pending"));
    let still_owed = expect_ok(
        mindcore_sqlite::projection::read_pending_refreshes(&harness.connection).await,
        "the pending rows after the refused collection read",
    );
    assert!(
        still_owed.contains(&(collection.clone(), TARGET.to_owned(), 1)),
        "the refused read leaves the obligation: {still_owed:?}"
    );

    // Explicit refresh discharges the obligation and recomputes the target's findings.
    let connection = harness.connection.clone();
    let store = harness.store().await;
    expect_ok(
        mindcore_runtime::spoke::entry::evidence::refresh(
            &connection,
            store.as_ref(),
            &[],
            |document, version| {
                let connection = connection.clone();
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
        .await,
        "the explicit refresh",
    );
    let drained = stored_findings(&harness.connection, &collection, other).await;
    assert!(
        names_the_successor(&drained),
        "the explicit refresh drained the obligation: {drained:?}"
    );
    assert!(
        expect_ok(
            mindcore_sqlite::projection::read_pending_refreshes(&harness.connection).await,
            "the pending rows after the explicit refresh",
        )
        .is_empty(),
        "the explicit refresh discharged the obligation"
    );
    expect_ok(
        harness
            .port
            .list_scoped_knowledge_entries(&bound_scope(WRITER))
            .await,
        "the collection read after the explicit refresh",
    );
}

/// The other gap kind reaches the served refusal too, with the repair that applies: an anchor
/// citing a section the **partial** cited shape has no entry for is recoverable — the projection
/// compiled only the sections some anchor already cited — so the message offers the read that
/// supplies it and does not tell the operator to re-anchor a correct citation.
///
/// Mutation: classify every shape in hand as complete, and this refusal says `invalid_reference`
/// and promises no repair.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recoverable_gap_names_the_read_that_supplies_it() {
    let harness = Harness::open().await;
    let collection = harness.collection();
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness
        .settle_move_from(ENTRY, TARGET, "op-recoverable-a")
        .await;
    // `ke_moved` cites v1's `alpha`: it classifies on the source's first read, so the cited shape
    // for v1 holds `alpha` and nothing else — a partial shape by construction.
    harness.insert_anchor("ke_moved", ENTRY, 1).await;
    expect_ok(harness.read().await, "the source's first projection");
    // `ke_rule` cites the same v1 with `rule`, which v1 does carry and no anchor has cited yet.
    sqlx::query(
        "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
         updated_at) SELECT collection, 'ke_rule', revision, \
         json_set(payload, '$.source_anchor.extensions.mindcore.document_anchor.section', 'rule'), \
         created_at, updated_at FROM knowledge_entries WHERE entry_id = 'ke_moved'",
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the second anchor");
    // The target publishes: its advance triggers the refresh, which reads v1's partial shape.
    harness.reserve_and_publish_target().await;

    let refused = expect_refused(harness.read_target().await, "the target read");
    assert_eq!(reason(&refused), Some("evidence_unclassifiable"));
    let named = refused
        .details
        .as_ref()
        .and_then(|details| details.get("unclassifiable"))
        .and_then(|value| value.as_array())
        .expect("the anchors are named")
        .clone();
    assert_eq!(named.len(), 1, "{named:?}");
    assert_eq!(named[0]["gap"], json!("recoverable"), "{named:?}");
    assert!(
        refused
            .message
            .contains("a source read or a rebuild restores"),
        "the refusal names the repair that applies: {}",
        refused.message
    );
    assert!(
        !refused.message.contains("re-anchor"),
        "and does not call a correct citation invalid: {}",
        refused.message
    );
    let _ = collection;
}

/// The refusal for an anchor whose citation never existed does **not** promise a repair that
/// cannot work. `ke_ghost` names a section the cited version does not carry, so no source read and
/// no rebuild can classify it: the refusal names the anchor, says the reference must be corrected,
/// and its `gap` says `invalid_reference` — the distinction an operator acts on.
///
/// Mutation: report every gap with the recoverable repair, and this case's message promises a
/// rebuild for an anchor a rebuild cannot fix.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_reference_names_itself_and_does_not_promise_a_repair() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness.insert_anchor("ke_ghost", ENTRY, 1).await;
    // Cite a section v1 does not carry: the version exists, the section never did.
    sqlx::query(
        "UPDATE knowledge_entries SET payload = json_set(payload, \
         '$.source_anchor.extensions.mindcore.document_anchor.section', 'neverseen') \
         WHERE collection = ? AND entry_id = 'ke_ghost'",
    )
    .bind(harness.collection())
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the unclassifiable anchor");

    let refused = expect_refused(harness.read().await, "the read with a ghost section");
    assert_eq!(reason(&refused), Some("evidence_unclassifiable"));
    let named = refused
        .details
        .as_ref()
        .and_then(|details| details.get("unclassifiable"))
        .and_then(|value| value.as_array())
        .expect("the anchors are named")
        .clone();
    assert_eq!(named.len(), 1, "{named:?}");
    assert_eq!(named[0]["gap"], json!("invalid_reference"), "{named:?}");
    assert!(
        refused.message.contains("re-anchor"),
        "the refusal names the repair that applies: {}",
        refused.message
    );
    assert!(
        !refused.message.contains("a rebuild restores"),
        "and does not promise the one that cannot: {}",
        refused.message
    );
}

/// A refresh that refuses on a path that already committed an advance is **reported**, not
/// swallowed: its refusal names the state an operator repairs, and the rebuild's own refusal
/// replays on the next read. Here the source's rebuild refuses (an anchor citing v999) while the
/// union refresh refuses too (a source bound to the advanced target has no projection): the read
/// must answer the refresh's cause, not the one that heals by itself.
///
/// The recovery path is the one the refusal names: recompute that unprojected source, and the next
/// read reports only the anchor gap its own document carries.
///
/// Mutation: `let _ =` the refresh on the rebuild-refusal branches, and the read answers
/// `evidence_unclassifiable` while the other source's projection is still missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refresh_that_fails_after_an_advance_is_reported() {
    let harness = Harness::open().await;
    let collection = harness.collection();
    let other = "spec.other";
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_named(ENTRY, SOURCE_V1).await;
    harness.publish_named(ENTRY, SOURCE_V2).await;
    harness
        .settle_move_from(ENTRY, TARGET, "op-failing-a")
        .await;
    harness.insert_anchor("ke_moved", ENTRY, 1).await;
    // The anchor no rebuild can classify: the source's own pass refuses.
    harness.insert_anchor("ke_ghost", ENTRY, 999).await;
    // A second source bound to the same target, never projected: the refresh cannot classify it.
    harness.publish_named(other, SOURCE_V1).await;
    harness.publish_named(other, SOURCE_V2).await;
    harness
        .settle_move_from(other, TARGET, "op-failing-b")
        .await;
    harness.insert_anchor("ke_b", other, 1).await;
    harness.reserve_and_publish_target().await;

    let refused = expect_refused(harness.read().await, "the read with both failures");
    assert_ne!(
        reason(&refused),
        Some("evidence_unclassifiable"),
        "the refresh's own failure is not masked by the rebuild's: {refused:?}"
    );
    assert!(
        refused.message.contains("no projected rows"),
        "the refusal names the unprojected source: {refused:?}"
    );

    // The recovery the refusal names: project and recompute that source.
    {
        let store = harness.store().await;
        let records = expect_ok(
            mindcore_runtime::spoke::entry::evidence::retained(store.as_ref()).await,
            "the retained records",
        );
        let source = source_document(&collection, other);
        expect_ok(
            mindcore_runtime::spoke::entry::catchup::catch_up(
                &harness.connection,
                store.as_ref(),
                store.services(),
                &source,
            )
            .await,
            "project the other source",
        );
        expect_ok(
            mindcore_runtime::spoke::entry::evidence::rebuild(
                &harness.connection,
                store.as_ref(),
                &source,
                &records,
            )
            .await,
            "recompute the other source",
        );
    }
    let again = expect_refused(harness.read().await, "the read after the repair");
    assert_eq!(
        reason(&again),
        Some("evidence_unclassifiable"),
        "only the document's own anchor gap is left: {again:?}"
    );
}
