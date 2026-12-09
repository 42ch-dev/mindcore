//! The owned-connection callers' boundaries, driven through the production faces.
//!
//! A fresh re-anchor writes its owner through the boundary while the tenant's one connection is
//! the only one there is, and a document write that cannot acquire that connection answers the
//! storage refusal it is — never an authorization refusal.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_spoke::entry::gate::{GateRequest, Target};
use mindcore_spoke::entry::split::{SplitKnowledgePort, DOCUMENT_TYPE};
use mindcore_spoke::entry::TenantRepos;
use mindcore_spoke::{
    AnchorTarget, MindKnowledgePort, MindReviewDecisions, ScopedKnowledgeBoundary,
};
use mindcore_sqlite::derived_views::DecisionStatus;
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{
    bind_caller, write_entry, ConnectionHandle, RoutedKnowledgeStore, TenantAuthorities,
};
use spoke_operations::{ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{KnowledgeEntry, Principal, Scope};

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const OWNER: &str = "p_reviewer";
const SESSION: &str = "1733020800000000000-1";
const TOOL: &str = "knowledge-port";
const LEASE: &str = "2030-01-01T00:00:00.000000000Z";
const ENTRY: &str = "spec.source";

/// One request identity no other write in this run holds.
fn request_identity() -> (String, String) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let ordinal = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    (format!("req-{ordinal}"), format!("{ordinal:064x}"))
}

/// The bare composition: the fixture's gate settlements run on the test's own polling.
fn services() -> &'static mindcore_spi::HostServices {
    static SERVICES: std::sync::LazyLock<mindcore_spi::HostServices> =
        std::sync::LazyLock::new(mindcore_spi::HostServices::single_threaded);
    &SERVICES
}

fn bytes(alpha: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: docs/{ENTRY}\nsummary: Caller fixture\n---\n\n\
         # Caller Fixture\n\n## Alpha {{#alpha kind=note}}\n\n{alpha}\n"
    )
    .into_bytes()
}

fn anchor(version: u64) -> Value {
    json!({
        "collection": knowledge_collection_of(&MindId::new(MIND)),
        "entry_id": ENTRY,
        "version": version,
        "section": "alpha",
    })
}

fn principal() -> Principal {
    serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("principal JSON matches the schema")
}

fn scope() -> Scope {
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches");
    bind_caller(&mut scope, OWNER, TENANT, SESSION);
    scope
}

/// A labelled document write with the request id the gate's intent needs.
fn document_write(request_id: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": "spec.policy",
        "entry_type": DOCUMENT_TYPE,
        "canonical_name": "spec.policy name",
        "status": "confirmed",
        "body": {},
        "extensions": { "mindcore": { "request_id": request_id } },
    }))
    .expect("entry JSON matches the schema")
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: rejected with {reject:?}"),
    }
}

fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(value) => panic!("{context}: answered {value:?}"),
    }
}

struct Harness {
    _dir: TempDir,
    authorities: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
    connection: ConnectionHandle,
    collection: String,
}

impl Harness {
    /// A tenant with one Mind, activated, and the document published at v2 over v1 — the drift a
    /// re-anchor repairs.
    async fn open() -> Self {
        let dir = TempDir::new().expect("a temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("root")).await,
            "the authority root",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "the tenant");
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        // The tenant's own connection: one per tenant, the one every port of this authority uses.
        let connection = db.connection.clone();
        let mut lease = connection.acquire().await.expect("a connection");
        let mut tx = lease.transaction().await.expect("begin");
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
            "the Mind",
        );
        tx.commit().await.expect("commit the Mind");
        drop(lease);
        expect_ok(
            mindcore_spoke::entry::activation::activate(&connection).await,
            "the activation",
        );
        let harness = Self {
            _dir: dir,
            authorities,
            repos,
            connection,
            collection: knowledge_collection_of(&MindId::new(MIND)),
        };
        harness.publish(None, "alpha body").await;
        harness.publish(Some(1), "alpha body, revised").await;
        harness
    }

    fn review(&self) -> MindReviewDecisions {
        MindReviewDecisions::new(Arc::clone(&self.authorities), Arc::clone(&self.repos))
    }

    fn port(&self) -> MindKnowledgePort {
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.authorities)));
        MindKnowledgePort::new(
            Arc::clone(&self.authorities),
            Arc::clone(&self.repos),
            routed.clone(),
            routed,
        )
    }

    fn split(&self) -> SplitKnowledgePort {
        let legacy: Arc<dyn ScopedKnowledgeBoundary> =
            Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.authorities)));
        SplitKnowledgePort::new(
            Arc::clone(&self.authorities),
            legacy,
            Arc::clone(&self.repos),
        )
    }

    fn document(&self) -> mindcore_spi::knowledge::DocumentRef {
        mindcore_spi::knowledge::DocumentRef {
            collection: self.collection.clone(),
            entry_id: ENTRY.to_owned(),
        }
    }

    /// One write through the production gate.
    async fn publish(&self, base: Option<u64>, alpha: &str) {
        let store = expect_ok(self.repos.for_tenant(TENANT).await, "the tenant's store");
        let (request_id, request_digest) = request_identity();
        let request = GateRequest {
            principal_id: OWNER,
            session_id: SESSION,
            request_id: &request_id,
            request_digest: &request_digest,
            tool: TOOL,
            targets: vec![Target {
                collection: self.collection.clone(),
                entry_id: ENTRY.to_owned(),
                base,
                bytes: bytes(alpha),
            }],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(
            mindcore_spoke::entry::gate::write(&self.connection, &store, &request, services())
                .await,
            "the document's publish",
        );
    }

    /// The owner row an anchor drift is found on.
    async fn seed_owner(&self, anchor: Value) {
        let entry: KnowledgeEntry = serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": "ke_fact",
            "entry_type": "claim",
            "canonical_name": "ke_fact name",
            "status": "confirmed",
            "body": { "summary": "an anchored owner" },
            "extensions": {},
            "source_anchor": {
                "schema_version": 1,
                "source_id": format!("docs/{ENTRY}"),
                "extensions": { "mindcore": { "document_anchor": anchor } },
            },
        }))
        .expect("the owner entry parses");
        let mut lease = self.connection.acquire().await.expect("a connection");
        let mut tx = lease.transaction().await.expect("begin");
        expect_ok(
            write_entry(&mut tx, &self.collection, entry, None).await,
            "the owner row",
        );
        tx.commit().await.expect("commit the owner row");
    }

    async fn grant(&self) {
        let mut lease = self.connection.acquire().await.expect("a connection");
        sqlx::query(
            "INSERT INTO memory_grants \
                 (grant_id, space_id, subject_id, principal_id, capabilities_json, \
                  context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
                 VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(format!("grt_{MIND}_{OWNER}"))
        .bind(MIND)
        .bind(OWNER)
        .bind(r#"["knowledge_write","knowledge_read"]"#)
        .bind("2026-12-04T09:00:00.000Z")
        .execute(&mut *lease)
        .await
        .expect("seed the grant");
    }

    /// The owner's stored anchor and revision.
    async fn owner_row(&self) -> (Value, i64) {
        let mut lease = self.connection.acquire().await.expect("a connection");
        let (payload, revision): (String, i64) = sqlx::query_as(
            "SELECT payload, revision FROM knowledge_entries \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
        )
        .bind(&self.collection)
        .fetch_one(&mut *lease)
        .await
        .expect("the owner row");
        (
            serde_json::from_str(&payload).expect("the stored payload is JSON"),
            revision,
        )
    }
}

/// The probe's lease is the tenant's only connection, so it must be back in the handle before the
/// boundary's own transaction asks for it: a fresh re-anchor writes the owner and records its
/// decision rather than exhausting the acquisition deadline against itself.
#[tokio::test]
async fn a_fresh_reanchor_writes_the_owner_on_the_tenants_one_connection() {
    let harness = Harness::open().await;
    harness.seed_owner(anchor(1)).await;
    harness.grant().await;
    // The production deadline is five seconds; a short one keeps this regression red in
    // milliseconds, and no other writer competes for the connection here.
    harness
        .connection
        .set_acquire_timeout(Duration::from_millis(500))
        .expect("a deadline");

    let caller = principal();
    let scope = scope();
    let document = harness.document();
    let findings = expect_ok(
        harness.review().findings(&caller, &scope, &document).await,
        "the findings",
    );
    assert_eq!(findings.items.len(), 1, "the drifted anchor is the finding");
    let key = findings.items[0].evidence.key.clone();
    let target = AnchorTarget {
        version: 2,
        section: Some("alpha".to_owned()),
    };

    let reanchored = expect_ok(
        harness
            .review()
            .reanchor(&harness.port(), &caller, &scope, &document, &key, &target)
            .await,
        "the fresh re-anchor",
    );
    assert_eq!(reanchored.revision, 2, "the boundary's write settled at v2");
    assert_eq!(reanchored.decision.status, DecisionStatus::Reanchored);

    let (owner, revision) = harness.owner_row().await;
    assert_eq!(revision, 2, "the owner row carries the boundary's revision");
    assert_eq!(
        owner["source_anchor"]["extensions"]["mindcore"]["document_anchor"]["version"],
        json!(2),
        "the owner carries the target the re-anchor named"
    );
}

/// A handle this caller cannot acquire — closed, or held past the deadline — is a storage
/// refusal. Only an absent registration is an authorization answer.
#[tokio::test]
async fn a_document_write_whose_connection_is_closed_is_a_storage_refusal() {
    let harness = Harness::open().await;
    let split = harness.split();
    harness
        .connection
        .close()
        .await
        .expect("close the tenant's handle");

    let mut request_scope = scope();
    bind_caller(&mut request_scope, OWNER, TENANT, SESSION);
    let reject = expect_reject(
        split
            .put_scoped_knowledge_entry(&request_scope, document_write("req-closed"), None)
            .await,
        "a write on a closed handle",
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::InternalError,
        "a closed connection is not an authorization fault: {reject:?}"
    );
}

/// The same refusal under contention: the connection is held by another caller past the deadline.
#[tokio::test]
async fn a_document_write_under_a_held_lease_is_a_storage_refusal() {
    let harness = Harness::open().await;
    let split = harness.split();
    harness
        .connection
        .set_acquire_timeout(Duration::from_millis(250))
        .expect("a deadline");
    let _held = harness
        .connection
        .acquire()
        .await
        .expect("the competing lease");

    let reject = expect_reject(
        split
            .put_scoped_knowledge_entry(&scope(), document_write("req-held"), None)
            .await,
        "a write whose connection another caller holds",
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::InternalError,
        "contention is not an authorization fault: {reject:?}"
    );
}

/// An admission refusal ends the transaction it read on: the tenant's one connection is served
/// again rather than closed with a terminal nothing observed.
#[tokio::test]
async fn a_refused_admission_returns_the_tenants_connection_instead_of_closing_it() {
    let harness = Harness::open().await;

    let refused = mindcore_spoke::admitted_mind(&harness.connection, OWNER, "spc_absent").await;
    assert!(
        refused.is_err(),
        "an unknown Mind answers the admission refusal"
    );

    let mut lease = harness
        .connection
        .acquire()
        .await
        .expect("the connection returns after a refused admission");
    sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(&mut *lease)
        .await
        .expect("the returned connection serves");
}

/// A covered operation's own begin, cancelled while it waits for the write lock, leaves the lease
/// unproven: the connection closes instead of being parked with a transaction nobody saw open.
#[cfg(feature = "serving")]
#[tokio::test]
async fn a_cancelled_begin_closes_the_connection_instead_of_parking_it() {
    use mindcore_sqlite::{MindStore, StoreError, TransactionGuard};
    use spoke_connect::remote::RemoteMemoryService;

    let harness = Harness::open().await;
    let database = match harness.authorities.for_tenant(TENANT).await {
        SpokeResult::Ok(db) => db.directory.join("authority.sqlite3"),
        SpokeResult::Reject(reject) => panic!("tenant {TENANT}: {reject:?}"),
    };
    let second = MindStore::open(&database)
        .await
        .expect("a second connection");
    let mut blocker = second
        .connection()
        .acquire()
        .await
        .expect("the blocker's lease");
    let fence = TransactionGuard::begin(&mut blocker, "BEGIN IMMEDIATE")
        .await
        .expect("the competing write lock");
    // The victim's wait is the test's to end, not SQLite's: a busy timeout longer than this case
    // keeps the blocked `BEGIN` unanswered until the caller below is cancelled, so the suspension
    // counter never has to win a race against an expiring wait.
    {
        let mut lease = harness
            .connection
            .acquire()
            .await
            .expect("the victim's connection");
        sqlx::query("PRAGMA busy_timeout = 60000")
            .execute(&mut *lease)
            .await
            .expect("a wait this case alone ends");
    }

    let before = harness.connection.begin_suspensions();
    let service = Arc::new(mindcore_spoke::TransferService::new(
        harness.connection.clone(),
        Arc::new(|_: &str| SpokeResult::Ok(principal())),
    ));
    let running = tokio::spawn(async move {
        service
            .invoke("peer", "memory.exports.create", json!({}))
            .await
    });

    // The counter says the begin reached the worker; the held fence and the longer wait say it is
    // still unanswered now.
    for _ in 0..200 {
        if harness.connection.begin_suspensions() > before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        harness.connection.begin_suspensions() > before,
        "the operation's begin reached the worker"
    );
    assert!(
        !running.is_finished(),
        "the begin is still waiting on the held write lock"
    );

    // Cancelled like a caller whose deadline expired: the begin's answer is never read.
    running.abort();
    let cancelled = running
        .await
        .expect_err("the cancelled caller never answers");
    assert!(
        cancelled.is_cancelled(),
        "the caller was cancelled while its begin waited: {cancelled:?}"
    );
    drop(fence);
    drop(blocker);

    assert!(
        matches!(
            harness.connection.acquire().await,
            Err(StoreError::ConnectionClosed)
        ),
        "the unproven begin closes the connection instead of parking it"
    );
}

/// An operation the service does not serve is refused on an ended transaction: the guard's rollback
/// is observed, so the next operation is served on the same connection.
#[cfg(feature = "serving")]
#[tokio::test]
async fn an_unsupported_memory_op_returns_the_connection_instead_of_closing_it() {
    use spoke_connect::remote::RemoteMemoryService;

    let harness = Harness::open().await;
    let service = mindcore_spoke::TransferService::new(
        harness.connection.clone(),
        Arc::new(|_: &str| SpokeResult::Ok(principal())),
    );

    let reject = expect_reject(
        service.invoke("peer", "memory.absent", json!({})).await,
        "an operation the service does not serve",
    );
    assert_eq!(reject.code, SpokeRejectCode::CapabilityPortMissing);

    let mut lease = harness
        .connection
        .acquire()
        .await
        .expect("the connection returns after an unsupported operation");
    sqlx::query_scalar::<_, i64>("SELECT 1")
        .fetch_one(&mut *lease)
        .await
        .expect("the returned connection serves");
}
