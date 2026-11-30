//! Claims read routing at the serving boundary: `tenant-authority.md` §4, AC6 and AC7.
//!
//! Every case drives the real `MindKnowledgePort` over a real tenant authority and a real bare
//! repository, because the clause is about the get path, not about the decision table — the
//! table itself is unit-tested in `entry::routing`. The three clauses are:
//!
//! - a head published before its claim update is served, and the claim repairs to `published`;
//! - no release happens while a head exists (a `reserved` id with a head is not freed);
//! - a `reserved` id with no head reads absent and refuses a second create as retryable.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_knowledge::store::{Attribution, GitDocumentStore};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
use mindcore_spoke::entry::intent::{self, Admission};
use mindcore_spoke::entry::sweep::{self, Release};
use mindcore_spoke::entry::TenantRepos;
use mindcore_spoke::MindKnowledgePort;
use mindcore_sqlite::entry::{
    read_claim, read_intent, AdmittedTarget, ClaimState, IntentState, NewIntent, TargetOperation,
    CLAIM_RESERVED,
};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{bind_caller, MindStore, RoutedKnowledgeStore, TenantAuthorities};
use spoke_operations::{ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::{KnowledgeEntry, Scope};

const MIND: &str = "spc_wren";
const OWNER: &str = "p_wren";
const WRITER: &str = "p_writer";
const TENANT: &str = "acme";
const SESSION: &str = "1733020800000000000-1";
const REQUEST: &str = "req-routing-1";
const LEASE: &str = "2030-01-01T00:00:00.000000000Z";
const ENTRY: &str = "spec.policy";

/// The stored bytes of a valid canonical document whose `canonical_path` ends in `spec.policy`.
const BYTES: &str = "---\ncanonical_path: docs/spec.policy\nsummary: Retention policy\n---\n\n\
# Retention\n\n## rule {#rule kind=policy}\n\nKeep thirty days.\n";

struct Harness {
    _dir: TempDir,
    store: Arc<GitDocumentStore>,
    pool: SqlitePool,
    port: MindKnowledgePort,
}

use sqlx::SqlitePool;

impl Harness {
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary directory");
        let authorities = Arc::new(
            match TenantAuthorities::open(dir.path().join("authority")).await {
                SpokeResult::Ok(tenants) => tenants,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let db = match authorities.for_tenant(TENANT).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("tenant {TENANT}: {reject:?}"),
        };
        let store = match repos.for_tenant(TENANT).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("store: {reject:?}"),
        };
        let database = db.directory.join("authority.sqlite3");
        let mind_store = MindStore::open(&database).await.expect("open store");
        let mut tx = mind_store.pool().begin().await.expect("begin");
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
        seed_grant(
            &mind_store.pool(),
            WRITER,
            &["knowledge_read", "knowledge_write"],
        )
        .await;
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let port = MindKnowledgePort::new(Arc::clone(&authorities), routed);
        Self {
            _dir: dir,
            store,
            pool: mind_store.pool().clone(),
            port,
        }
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
            &self.pool,
            &NewIntent {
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
        let document = DocumentRef {
            collection: self.collection(),
            entry_id: ENTRY.to_string(),
        };
        let attempt = self.store.begin_attempt().await.expect("the attempt");
        let candidate = self
            .store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/spec.policy",
                    bytes: BYTES.as_bytes(),
                    expected_base: None,
                    attempt: &attempt,
                },
                &Attribution {
                    principal: WRITER.to_string(),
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
        self.store
            .publish(&attempt, &candidate)
            .await
            .expect("the publish");
    }

    async fn claim(&self) -> Option<mindcore_sqlite::entry::Claim> {
        expect_ok(
            read_claim(&self.pool, &self.collection(), ENTRY).await,
            "the claim",
        )
    }

    /// One by-id read of [`ENTRY`] as `WRITER`, through the served face.
    async fn read(&self) -> SpokeResult<KnowledgeEntry> {
        self.port
            .get_scoped_knowledge_entry(&bound_scope(WRITER), ENTRY)
            .await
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
            &self.pool,
            &NewIntent {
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
}

async fn seed_grant(pool: &SqlitePool, principal: &str, capabilities: &[&str]) {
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
    .execute(pool)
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
        Some(1),
        "the served entry names the document version the head holds"
    );
    assert_eq!(
        entry.body.summary.as_deref(),
        Some("Retention policy"),
        "the served entry carries the compiled card"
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
/// would free the reservation holds except the one under test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_release_happens_while_a_head_exists() {
    let harness = Harness::open().await;
    harness.reserve(WRITER, REQUEST).await;
    harness.publish_head().await;

    let observed = expect_ok(
        read_intent(&harness.pool, WRITER, REQUEST).await,
        "the intent",
    )
    .expect("the intent the release is driven from");
    assert_eq!(observed.state, IntentState::Staging);

    let release = expect_ok(
        sweep::release(&harness.pool, &harness.store, &observed).await,
        "the release",
    );
    assert_eq!(
        release,
        Release::Released,
        "the release itself runs; only the claim must survive it"
    );
    let claim = harness.claim().await.expect("the claim survives");
    assert_eq!(
        claim.state,
        ClaimState::Published,
        "a head forces the repair, and a repaired claim is never deleted"
    );
    assert_eq!(
        expect_ok(harness.read().await, "the read after the release").revision,
        Some(1),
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
    .execute(&harness.pool)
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
    .execute(&harness.pool)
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
