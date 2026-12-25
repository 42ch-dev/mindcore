//! The wire write split at the put boundary: `tenant-authority.md` §3, one fixture per row of the
//! §3.3 routing table plus the §3.1 address and §3.4 replay clauses.
//!
//! Every case drives the production `SplitKnowledgePort` over a real tenant authority, a real bare
//! repository and the real `RoutedKnowledgeStore` as the legacy side, because the clause is about
//! which path a write takes and what the durable state is afterwards — a decision table alone would
//! not prove that the legacy path is still reached or that a refusal mutates nothing.

use std::sync::Arc;

use mindcore_sqlite::ConnectionHandle;
use serde_json::{json, Value};
use sqlx::Connection as _;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::knowledge::store::{Attribution, GitDocumentStore};
use mindcore_spi::knowledge::{AttemptCredential, DocumentRef, DocumentStore, StageRequest};
use mindcore_runtime::spoke::entry::split::{
    request_digest, SplitKnowledgePort, DOCUMENT_IN_TRANSACTION, DOCUMENT_LABEL_INVALID,
    DOCUMENT_TYPE,
};
use mindcore_runtime::spoke::entry::{intent, TenantRepos};
use mindcore_runtime::spoke::{MindKnowledgePort, ScopedKnowledgeBoundary};
use mindcore_sqlite::entry::{
    read_claim, read_intent, AdmittedTarget, ClaimState, IntentState, NewIntent, TargetOperation,
    LEGACY_OCCUPIED,
};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{
    bind_caller, write_entry, MindStore, RoutedKnowledgeStore, TenantAuthorities,
    DOCUMENT_NAMESPACE_RESERVED,
};
use spoke_operations::{ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{KnowledgeEntry, Scope};

const MIND: &str = "spc_wren";
const OWNER: &str = "p_wren";
const WRITER: &str = "p_writer";
const TENANT: &str = "acme";
const SESSION: &str = "1733020800000000000-1";
const NOW: &str = "2026-11-30T09:00:00.000Z";
const LEASE: &str = "2030-01-01T00:00:00.000000000Z";
const PATH: &str = "docs/spec.policy";

/// A valid canonical document whose `canonical_path` ends in `spec.policy`.
const BYTES: &str = "---\ncanonical_path: docs/spec.policy\nsummary: Retention policy\n---\n\n\
# Retention\n\n## rule {#rule kind=policy}\n\nKeep thirty days.\n";

struct Fixture {
    _dir: TempDir,
    split: SplitKnowledgePort,
    connection: ConnectionHandle,
    repo_path: std::path::PathBuf,
    /// The process's one cache, handed to the split exactly as the runtime hands it to a session's
    /// face. The fixture's own pre-read opens the same handle, so a case can pin that a refused
    /// write never created a repository.
    repos: Arc<TenantRepos>,
}

impl Fixture {
    /// A read-side store view, opened on demand: `head` is only consulted after a write that was
    /// expected to open the repository, so a refusal fixture can pin that nothing was created.
    async fn store(&self) -> Arc<GitDocumentStore> {
        expect_ok(self.repos.for_tenant(TENANT).await, "the check store")
    }
}

impl Fixture {
    /// A tenant with one Mind, its owner's default grant and the production write split.
    async fn open(activated: bool) -> Self {
        let dir = TempDir::new().expect("temporary directory");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("authority")).await,
            "the authority root",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "the tenant");
        let mind_store = MindStore::open(&db.directory.join("authority.sqlite3"))
            .await
            .expect("open the tenant's authority");
        let connection = mind_store.connection();
        let mut lease = connection.acquire().await.expect("the tenant's connection");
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
            "seed the mind",
        );
        tx.commit().await.expect("commit the mind");
        drop(lease);
        seed_grant(&connection, WRITER, &["knowledge_read", "knowledge_write"]).await;
        if activated {
            expect_ok(
                mindcore_sqlite::entry::activate(&db.connection).await,
                "activate the tenant",
            );
        }
        let legacy: Arc<dyn ScopedKnowledgeBoundary> =
            Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        Self {
            _dir: dir,
            split: SplitKnowledgePort::new(Arc::clone(&authorities), legacy, Arc::clone(&repos)),
            connection,
            repo_path: db.repo_path.clone(),
            repos,
        }
    }

    fn collection(&self) -> String {
        knowledge_collection_of(&MindId::new(MIND))
    }

    /// The served face's own boundary over this fixture's production split.
    fn port(&self) -> MindKnowledgePort {
        let authorities = Arc::clone(self.repos.authorities());
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let split = SplitKnowledgePort::new(
            Arc::clone(&authorities),
            routed.clone(),
            Arc::clone(&self.repos),
        );
        MindKnowledgePort::new(
            authorities,
            Arc::clone(&self.repos),
            Arc::new(split),
            routed,
        )
    }

    /// One put as `principal`, through the production split.
    async fn put(
        &self,
        principal: &str,
        entry: KnowledgeEntry,
        base: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        self.split
            .put_scoped_knowledge_entry(&bound_scope(principal), entry, base)
            .await
    }

    /// A labelled document write carrying `host` as its intent bag.
    async fn document_write(
        &self,
        entry_id: &str,
        host: Value,
        base: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        let entry = entry(entry_id, DOCUMENT_TYPE, host, true);
        self.put(WRITER, entry, base).await
    }

    async fn head(&self, entry_id: &str) -> Option<mindcore_spi::knowledge::DocumentHead> {
        self.head_in(&self.collection(), entry_id).await
    }

    async fn head_in(
        &self,
        collection: &str,
        entry_id: &str,
    ) -> Option<mindcore_spi::knowledge::DocumentHead> {
        let document = DocumentRef {
            collection: collection.to_string(),
            entry_id: entry_id.to_string(),
        };
        self.store().await.head(&document).await.expect("the head")
    }

    /// The rows under `entry_id`: a published document's own metadata row is the one a publish
    /// leaves, and a refused write must add none.
    async fn rows(&self, entry_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(self.collection())
        .bind(entry_id)
        .fetch_one(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("count the rows")
    }

    /// The entry types of the rows under `entry_id`.
    async fn row_types(&self, entry_id: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT json_extract(payload, '$.entry_type') FROM knowledge_entries \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(self.collection())
        .bind(entry_id)
        .fetch_all(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the row types")
    }

    /// The number of loose refs under `namespace`, which is how a staging or attempt ref shows up.
    fn refs(&self, namespace: &str) -> usize {
        fn walk(directory: &std::path::Path, found: &mut usize) {
            let Ok(entries) = std::fs::read_dir(directory) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".lock"))
                {
                    *found += 1;
                }
            }
        }
        let mut found = 0;
        walk(
            &self.repo_path.join("refs/mindcore").join(namespace),
            &mut found,
        );
        found
    }

    async fn claim_state(&self, entry_id: &str) -> Option<ClaimState> {
        expect_ok(
            read_claim(&self.connection, &self.collection(), entry_id).await,
            "the claim",
        )
        .map(|claim| claim.state)
    }

    /// Register a second Mind in the same tenant, so the same request id can aim at two subjects.
    async fn seed_mind(&self, mind_id: &str) {
        let mut lease = self
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        expect_ok(
            mindcore_sqlite::minds::create(
                &mut tx,
                &CreateMind {
                    mind_id: Some(MindId::new(mind_id)),
                    display_name: None,
                    owner: CallerId::new(OWNER),
                },
            )
            .await,
            "seed the second Mind",
        );
        tx.commit().await.expect("commit the second Mind");
        drop(lease);
    }

    /// Seed one dynamic row through the legacy writer, so activation can occupy its id.
    async fn seed_row(&self, entry_id: &str, body: &str) {
        let mut lease = self
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        expect_ok(
            write_entry(
                &mut tx,
                &self.collection(),
                plain_entry(entry_id, body),
                None,
            )
            .await,
            "seed the row",
        );
        tx.commit().await.expect("commit the row");
        drop(lease);
    }

    async fn seed_claim(
        &self,
        entry_id: &str,
        state: &str,
        principal: Option<&str>,
        request: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO knowledge_claims (collection, entry_id, state, principal_id, request_id, \
             created_at, updated_at) VALUES (?, ?, ?, ?, ?, 'now', 'now')",
        )
        .bind(self.collection())
        .bind(entry_id)
        .bind(state)
        .bind(principal)
        .bind(request)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed the claim");
    }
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
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("seed the grant");
}

fn entry(entry_id: &str, entry_type: &str, host: Value, with_host: bool) -> KnowledgeEntry {
    let mut value = json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": entry_type,
        "canonical_name": format!("{entry_id} name"),
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": { "mindcore": {} },
        },
    });
    if with_host {
        value["extensions"] = json!({ "mindcore": host });
    }
    serde_json::from_value(value).expect("entry JSON matches the schema")
}

fn plain_entry(entry_id: &str, body: &str) -> KnowledgeEntry {
    let mut entry = entry(entry_id, "note", Value::Null, false);
    entry.body.summary = Some(body.to_string());
    entry
}

/// A document write's intent bag, with the bytes and the request id §3.1 requires.
fn intent_bag(request_id: &str, document: Option<&str>) -> Value {
    let mut bag = json!({ "request_id": request_id });
    if let Some(bytes) = document {
        bag["document"] = json!(bytes);
    }
    bag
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

fn receipt_state(entry: &KnowledgeEntry) -> Option<&str> {
    let namespace = entry.extensions.get(
        &spoke_schemas::knowledge_entry::ExtensionKey::try_from("mindcore").expect("valid key"),
    )?;
    namespace.get("write_receipt")?.get("state")?.as_str()
}

// ── §3.3 row 1: a labelled write before activation is refused ────────────────

#[tokio::test]
async fn a_labelled_write_before_activation_refuses_and_writes_nothing() {
    let fixture = Fixture::open(false).await;
    let refused = expect_refused(
        fixture
            .document_write("spec.policy", intent_bag("req-1", Some(BYTES)), None)
            .await,
        "a pre-activation document write",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refused), Some("ACTIVATION_REQUIRED"));
    assert!(fixture.head("spec.policy").await.is_none(), "no head");
    assert_eq!(fixture.refs("staging"), 0, "nothing staged");
    assert_eq!(fixture.rows("spec.policy").await, 0, "no row");
}

// ── §3.3 row 2: `legacy_occupied` refuses ────────────────────────────────────

#[tokio::test]
async fn a_legacy_occupied_id_refuses_the_document_write() {
    let fixture = Fixture::open(false).await;
    fixture
        .seed_row("spec.policy", "an existing dynamic row")
        .await;
    expect_ok(
        mindcore_sqlite::entry::activate(&fixture.connection).await,
        "activate over the seeded row",
    );
    assert_eq!(
        fixture.claim_state("spec.policy").await,
        Some(ClaimState::LegacyOccupied)
    );
    let refused = expect_refused(
        fixture
            .document_write("spec.policy", intent_bag("req-2", Some(BYTES)), None)
            .await,
        "a document write over a legacy row",
    );
    assert_eq!(refused.code, SpokeRejectCode::KnowledgeEntryAlreadyExists);
    assert_eq!(reason(&refused), Some(LEGACY_OCCUPIED));
    assert!(fixture.head("spec.policy").await.is_none(), "no head");
}

// ── §3.3 row 3: another request's reservation refuses as retryable ───────────

#[tokio::test]
async fn a_claim_another_request_reserved_refuses_as_retryable() {
    let fixture = Fixture::open(true).await;
    fixture
        .seed_claim(
            "spec.policy",
            "reserved",
            Some(WRITER),
            Some("other-request"),
        )
        .await;
    let refused = expect_refused(
        fixture
            .document_write("spec.policy", intent_bag("req-3", Some(BYTES)), None)
            .await,
        "a document create over another request's reservation",
    );
    assert_eq!(refused.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(reason(&refused), Some("CLAIM_RESERVED"));
    assert!(fixture.head("spec.policy").await.is_none(), "no head");
}

// ── §3.3 row 4: this request's own reservation is the replay branch ─────────

#[tokio::test]
async fn this_requests_own_reservation_answers_its_receipt() {
    let fixture = Fixture::open(true).await;
    let created = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-4", Some(BYTES)), None)
            .await,
        "the create",
    );
    assert_eq!(
        receipt_state(&created),
        Some("committed"),
        "a fresh create answers its receipt"
    );
    let staged = fixture.refs("staging");

    // The response is dropped; the caller replays the identical put under the same request id.
    let replayed = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-4", Some(BYTES)), None)
            .await,
        "the replay",
    );
    assert_eq!(
        receipt_state(&replayed),
        Some("committed"),
        "the replay answers committed from durable records"
    );
    assert_eq!(
        fixture.refs("staging"),
        staged,
        "the replay stages nothing (§3.4)"
    );
    let row = expect_ok(
        read_intent(&fixture.connection, WRITER, "req-4").await,
        "the intent",
    )
    .expect("the intent row exists");
    assert_eq!(row.state, IntentState::Settled, "the row settles once");
    assert_eq!(
        row.receipt,
        Some(mindcore_sqlite::entry::ReceiptState::Committed)
    );
}

// ── §3.3 row 5: a published claim is an update ──────────────────────────────

#[tokio::test]
async fn a_published_id_takes_the_gate_update_path() {
    let fixture = Fixture::open(true).await;
    let created = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-5a", Some(BYTES)), None)
            .await,
        "the create",
    );
    assert_eq!(created.revision, Some(1));
    assert_eq!(
        fixture.claim_state("spec.policy").await,
        Some(ClaimState::Published)
    );
    let update = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-5b", Some(BYTES)), Some(1))
            .await,
        "the update",
    );
    assert_eq!(update.revision, Some(2), "the update publishes version 2");
    assert_eq!(receipt_state(&update), Some("committed"));
}

// ── the port's document path: create and update still reach the gate ────────

/// A document put through `MindKnowledgePort` stays on the gate path — create and update alike — while
/// the guarded boundary refuses a document, because the gate cannot join a caller's transaction.
#[tokio::test]
async fn a_document_put_through_the_port_reaches_the_gate_and_the_guarded_put_refuses_it() {
    use mindcore_runtime::spoke::{NoGuard, ScopedKnowledgeTx};

    let fixture = Fixture::open(true).await;
    let port = fixture.port();
    let scope = bound_scope(WRITER);

    let created = expect_ok(
        port.put_scoped_knowledge_entry(
            &scope,
            entry(
                "spec.policy",
                DOCUMENT_TYPE,
                intent_bag("req-port-1", Some(BYTES)),
                true,
            ),
            None,
        )
        .await,
        "the create through the port",
    );
    assert_eq!(created.revision, Some(1));
    assert_eq!(
        fixture.head("spec.policy").await.map(|head| head.version),
        Some(1),
        "the gate published version 1"
    );

    let update = expect_ok(
        port.put_scoped_knowledge_entry(
            &scope,
            entry(
                "spec.policy",
                DOCUMENT_TYPE,
                intent_bag("req-port-2", Some(BYTES)),
                true,
            ),
            Some(1),
        )
        .await,
        "the update through the port",
    );
    assert_eq!(update.revision, Some(2), "the gate published version 2");

    let refused = expect_refused(
        port.put_scoped_knowledge_entry_guarded(
            &scope,
            entry(
                "spec.policy",
                DOCUMENT_TYPE,
                intent_bag("req-port-3", Some(BYTES)),
                true,
            ),
            Some(2),
            &mut NoGuard,
        )
        .await,
        "a guarded document put",
    );
    assert_eq!(
        reason(&refused),
        Some(DOCUMENT_IN_TRANSACTION),
        "{refused:?}"
    );
    assert_eq!(
        fixture.head("spec.policy").await.map(|head| head.version),
        Some(2),
        "the refusal published nothing"
    );

    // A row keeps the guarded boundary through the same port, with the gate untouched.
    let row = expect_ok(
        port.put_scoped_knowledge_entry(&scope, plain_entry("note.port", "a row"), None)
            .await,
        "a row through the port",
    );
    assert_eq!(row.revision, Some(1));
    assert_eq!(fixture.rows("note.port").await, 1);
}

// ── §3.3 row 6: an absent claim is a create ─────────────────────────────────

#[tokio::test]
async fn an_absent_claim_takes_the_gate_create_path() {
    let fixture = Fixture::open(true).await;
    let created = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-6", Some(BYTES)), None)
            .await,
        "the create",
    );
    assert_eq!(created.revision, Some(1));
    assert_eq!(
        fixture.head("spec.policy").await.map(|head| head.version),
        Some(1),
        "the head moved exactly once"
    );
    assert_eq!(
        fixture.row_types("spec.policy").await,
        vec!["spec".to_owned()],
        "the create writes the document's own metadata row and no dynamic row"
    );
}

// ── §3.3 row 7: an existing `spec.` row keeps the SQLite path ───────────────

#[tokio::test]
async fn an_unlabelled_write_of_a_seeded_spec_row_stays_on_the_legacy_path() {
    let fixture = Fixture::open(false).await;
    fixture.seed_row("spec.seeded", "v1").await;
    expect_ok(
        mindcore_sqlite::entry::activate(&fixture.connection).await,
        "activate",
    );
    assert_eq!(
        fixture.claim_state("spec.seeded").await,
        Some(ClaimState::LegacyOccupied)
    );

    let mut update = plain_entry("spec.seeded", "v2");
    update.revision = Some(1);
    let written = expect_ok(
        fixture.put(WRITER, update, Some(1)).await,
        "the dynamic update after activation",
    );
    assert_eq!(written.revision, Some(2), "the row's revision advanced");
    assert_eq!(
        fixture.rows("spec.seeded").await,
        1,
        "the row is still the SQLite row"
    );
    assert!(
        fixture.head("spec.seeded").await.is_none(),
        "no document was created"
    );
    assert_eq!(
        fixture.claim_state("spec.seeded").await,
        Some(ClaimState::LegacyOccupied),
        "the claim never leaves the legacy state"
    );
}

// ── §3.3 row 8: an unlabelled create under the prefix is refused ────────────

#[tokio::test]
async fn an_unlabelled_create_under_the_reserved_prefix_is_refused() {
    let fixture = Fixture::open(true).await;
    let refused = expect_refused(
        fixture
            .put(WRITER, plain_entry("spec.new", "a dynamic row"), None)
            .await,
        "an unlabelled create under the reserved prefix",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refused), Some(DOCUMENT_NAMESPACE_RESERVED));
    assert_eq!(fixture.rows("spec.new").await, 0, "no row was written");
    assert!(fixture.head("spec.new").await.is_none(), "no head");
}

/// An unlabelled create must not shadow a document: its claim is `published`, so the id is the
/// claim inventory's and no dynamic row may take it (§3.3, second clause note).
#[tokio::test]
async fn an_unlabelled_create_cannot_take_a_published_documents_id() {
    let fixture = Fixture::open(true).await;
    expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-13", Some(BYTES)), None)
            .await,
        "the document create",
    );
    assert_eq!(
        fixture.claim_state("spec.policy").await,
        Some(ClaimState::Published)
    );
    let refused = expect_refused(
        fixture
            .put(WRITER, plain_entry("spec.policy", "a shadowing row"), None)
            .await,
        "an unlabelled create over a published document",
    );
    assert_eq!(reason(&refused), Some(DOCUMENT_NAMESPACE_RESERVED));
    assert_eq!(
        fixture.row_types("spec.policy").await,
        vec!["spec".to_owned()],
        "the refused dynamic row did not land; only the document's own metadata row exists"
    );
    assert_eq!(
        fixture.head("spec.policy").await.map(|head| head.version),
        Some(1),
        "the document is untouched"
    );
}

// ── §3.3 row 9: an unlabelled write before activation is unchanged ──────────

#[tokio::test]
async fn an_unlabelled_write_before_activation_keeps_the_sqlite_path() {
    let fixture = Fixture::open(false).await;
    let written = expect_ok(
        fixture
            .put(WRITER, plain_entry("spec.early", "before activation"), None)
            .await,
        "a pre-activation dynamic create",
    );
    assert_eq!(written.revision, Some(1));
    assert_eq!(fixture.rows("spec.early").await, 1);
    assert_eq!(fixture.claim_state("spec.early").await, None, "unclaimed");
}

// ── §3.3 row 10: an unlabelled write of another id is unchanged ─────────────

#[tokio::test]
async fn an_unlabelled_write_of_another_id_keeps_the_sqlite_path() {
    let fixture = Fixture::open(true).await;
    let written = expect_ok(
        fixture
            .put(WRITER, plain_entry("ke_plain", "a note"), None)
            .await,
        "an ordinary dynamic create",
    );
    assert_eq!(written.revision, Some(1));
    assert_eq!(fixture.rows("ke_plain").await, 1);
}

// ── §3.2: the label and the prefix travel together ──────────────────────────

#[tokio::test]
async fn a_labelled_write_without_the_prefix_is_refused() {
    let fixture = Fixture::open(true).await;
    let refused = expect_refused(
        fixture
            .document_write("ke_half_labelled", intent_bag("req-7", Some(BYTES)), None)
            .await,
        "a labelled write without the reserved prefix",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refused), Some(DOCUMENT_LABEL_INVALID));
    assert_eq!(fixture.rows("ke_half_labelled").await, 0, "no row");
    assert!(fixture.head("ke_half_labelled").await.is_none(), "no head");
}

// ── §3.1: `document_ref` resolution ────────────────────────────────────────

#[tokio::test]
async fn a_document_ref_naming_another_entry_is_a_mismatch_and_mutates_nothing() {
    let fixture = Fixture::open(true).await;
    let refused = expect_refused(
        fixture
            .document_write(
                "spec.policy",
                json!({
                    "request_id": "req-8",
                    "document": BYTES,
                    "document_ref": {
                        "collection": fixture.collection(),
                        "entry_id": "spec.other",
                    },
                }),
                None,
            )
            .await,
        "a document ref for another entry",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refused), Some("DOCUMENT_REF_MISMATCH"));
    assert!(fixture.head("spec.policy").await.is_none(), "no head");
    assert_eq!(fixture.refs("staging"), 0, "nothing staged");
    assert_eq!(fixture.refs("attempts"), 0, "no attempt was minted");
}

#[tokio::test]
async fn a_document_ref_naming_a_foreign_collection_is_not_authorized() {
    let fixture = Fixture::open(true).await;
    let refused = expect_refused(
        fixture
            .document_write(
                "spec.policy",
                json!({
                    "request_id": "req-9",
                    "document": BYTES,
                    "document_ref": {
                        "collection": "mind_other",
                        "entry_id": "spec.policy",
                    },
                }),
                None,
            )
            .await,
        "a document ref into a collection this face holds no grant for",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
    assert!(fixture.head("spec.policy").await.is_none(), "no head");
}

#[tokio::test]
async fn a_matching_document_ref_addresses_its_own_collection() {
    let fixture = Fixture::open(true).await;
    let created = expect_ok(
        fixture
            .document_write(
                "spec.policy",
                json!({
                    "request_id": "req-10",
                    "document": BYTES,
                    "document_ref": {
                        "collection": fixture.collection(),
                        "entry_id": "spec.policy",
                    },
                }),
                None,
            )
            .await,
        "a document write naming its own registered collection",
    );
    assert_eq!(created.revision, Some(1));
    assert_eq!(
        fixture.claim_state("spec.policy").await,
        Some(ClaimState::Published)
    );
}

// ── §3.1: the tombstone is an absent `document` member ─────────────────────

#[tokio::test]
async fn an_absent_document_member_is_the_tombstone_that_deletes() {
    let fixture = Fixture::open(true).await;
    expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-11a", Some(BYTES)), None)
            .await,
        "the create",
    );
    let deleted = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-11b", None), Some(1))
            .await,
        "the delete",
    );
    assert_eq!(deleted.revision, Some(2), "the tombstone is version 2");
    let head = fixture.head("spec.policy").await.expect("the head");
    assert!(head.deleted, "the head is a tombstone");
    assert_eq!(head.version, 2);
    assert_eq!(
        fixture.claim_state("spec.policy").await,
        Some(ClaimState::Published),
        "a tombstoned document still owns its id"
    );
}

// ── §3.1: a missing request id is a named refusal ──────────────────────────

#[tokio::test]
async fn a_document_write_without_a_request_id_is_refused() {
    let fixture = Fixture::open(true).await;
    let refused = expect_refused(
        fixture
            .document_write("spec.policy", json!({ "document": BYTES }), None)
            .await,
        "a document write with no request id",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refused), Some("REQUEST_ID_REQUIRED"));
    assert!(fixture.head("spec.policy").await.is_none(), "no head");
}

// ── P2-1: a present empty `document` string is not the tombstone ────────────

#[tokio::test]
async fn an_empty_document_member_is_refused_not_treated_as_a_delete() {
    let fixture = Fixture::open(true).await;
    expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-14a", Some(BYTES)), None)
            .await,
        "the create",
    );
    let refused = expect_refused(
        fixture
            .document_write("spec.policy", intent_bag("req-14b", Some("")), Some(1))
            .await,
        "a delete submitted as an empty document string",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert!(
        refused.details.is_none(),
        "the refusal names no reason this iteration defines: {refused:?}"
    );
    assert_eq!(
        fixture.head("spec.policy").await.map(|head| head.version),
        Some(1),
        "the document was not tombstoned"
    );
    assert_eq!(
        fixture.claim_state("spec.policy").await,
        Some(ClaimState::Published)
    );
}

// ── P2-2: the activation refusal precedes the repository open ───────────────

#[tokio::test]
async fn a_cold_refusal_creates_no_repository() {
    let fixture = Fixture::open(false).await;
    let refused = expect_refused(
        fixture
            .document_write("spec.policy", intent_bag("req-15", Some(BYTES)), None)
            .await,
        "a pre-activation document write",
    );
    assert_eq!(reason(&refused), Some("ACTIVATION_REQUIRED"));
    assert!(
        !fixture.repo_path.exists(),
        "no repository was created for the refused write"
    );
}

// ── §3.3 row 4, live: a replayed put whose reservation still holds ─────────

/// Seed the intent and its reservation the way the gate's own I1 leaves them, then install a live
/// attempt (I1′), so the replayed put under test arrives while this request's claim is `reserved`.
async fn admit_live_reservation(
    fixture: &Fixture,
    request_id: &str,
    entry: &KnowledgeEntry,
) -> (AttemptCredential, i64) {
    let digest = expect_ok(
        request_digest(
            MIND,
            &fixture.collection(),
            entry.entry_id.as_str(),
            entry,
            None,
            None,
        ),
        "the replay digest",
    );
    let collection = fixture.collection();
    let targets = [AdmittedTarget {
        collection: &collection,
        entry_id: entry.entry_id.as_str(),
        operation: TargetOperation::Create,
    }];
    let admitted = expect_ok(
        intent::admit(
            &fixture.connection,
            &NewIntent {
                collection: &collection,
                principal_id: WRITER,
                request_id,
                session_id: SESSION,
                request_digest: &digest,
                tool: "knowledge-port",
                compiler: mindcore_runtime::knowledge::compiler::VERSION,
                targets: &targets,
                dependencies: &[],
                lease_expires_at: LEASE,
            },
        )
        .await,
        "the seeded reservation",
    );
    assert!(
        matches!(admitted, intent::Admission::Fresh),
        "the seeded intent is fresh"
    );
    let attempt = fixture
        .store()
        .await
        .begin_attempt()
        .await
        .expect("the attempt");
    let row = expect_ok(
        read_intent(&fixture.connection, WRITER, request_id).await,
        "the seeded intent row",
    )
    .expect("the seeded intent row exists");
    let advanced = expect_ok(
        intent::retry(&fixture.connection, &row, &attempt.0, LEASE, &targets).await,
        "the seeded attempt",
    );
    let sequence = advanced.expect("the attempt was installed");
    (attempt, sequence)
}

#[tokio::test]
async fn a_replay_of_a_live_reservation_answers_in_flight_without_staging() {
    let fixture = Fixture::open(true).await;
    let entry = entry(
        "spec.policy",
        DOCUMENT_TYPE,
        intent_bag("req-16", Some(BYTES)),
        true,
    );
    let (attempt, _sequence) = admit_live_reservation(&fixture, "req-16", &entry).await;
    let attempts = fixture.refs("attempts");
    let staged = fixture.refs("staging");

    let answered = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-16", Some(BYTES)), None)
            .await,
        "the replayed put",
    );
    assert_eq!(
        receipt_state(&answered),
        Some("in_flight"),
        "the receipt decides: a live attempt holds the reservation (§3.3 row 4)"
    );
    assert!(
        fixture.head("spec.policy").await.is_none(),
        "nothing published"
    );
    assert_eq!(fixture.refs("staging"), staged, "the replay staged nothing");
    assert_eq!(
        fixture.refs("attempts"),
        attempts,
        "the replay minted no attempt"
    );
    let _ = attempt;
}

// ── §3.3 row 4, crash window: publish landed, I2 never ran ─────────────────

#[tokio::test]
async fn a_crash_window_replay_answers_committed_and_repairs_the_claim() {
    let fixture = Fixture::open(true).await;
    let entry = entry(
        "spec.policy",
        DOCUMENT_TYPE,
        intent_bag("req-17", Some(BYTES)),
        true,
    );
    let (attempt, sequence) = admit_live_reservation(&fixture, "req-17", &entry).await;
    let attempts = fixture.refs("attempts");
    let staged = fixture.refs("staging");
    // The crash window: the candidate stages and the head moves, and I2 never runs, so the claim
    // is still this request's `reserved` when the replay arrives.
    let document = DocumentRef {
        collection: fixture.collection(),
        entry_id: "spec.policy".to_string(),
    };
    let digest = expect_ok(
        request_digest(
            MIND,
            &fixture.collection(),
            "spec.policy",
            &entry,
            None,
            None,
        ),
        "the replay digest",
    );
    let staged_candidate = fixture
        .store()
        .await
        .stage_attributed(
            StageRequest {
                document: &document,
                path: PATH,
                bytes: BYTES.as_bytes(),
                expected_base: None,
                attempt: &attempt,
            },
            &Attribution {
                principal: WRITER.to_string(),
                session: SESSION.to_string(),
                request_id: "req-17".to_string(),
                digest,
                tool: "knowledge-port".to_string(),
                compiler: mindcore_runtime::knowledge::compiler::VERSION.to_string(),
                dependencies: Vec::new(),
            },
        )
        .await
        .expect("the staged candidate");
    fixture
        .store()
        .await
        .publish(&attempt, &staged_candidate)
        .await
        .expect("the head move without I2");
    // Step 4b's witness, written before it can be needed; the replay's decider proves the commit
    // through it (write-entry-orchestration.md §2.2, row 5).
    expect_ok(
        mindcore_sqlite::entry::record_staged_commits(
            &fixture.connection,
            WRITER,
            "req-17",
            sequence,
            &[mindcore_sqlite::entry::StagedCommit {
                collection: fixture.collection(),
                entry_id: "spec.policy".to_string(),
                base: None,
                commit: staged_candidate.commit.0.clone(),
            }],
        )
        .await,
        "the publication witness",
    );
    assert_eq!(
        fixture.claim_state("spec.policy").await,
        Some(ClaimState::Reserved),
        "I2 is still pending"
    );

    let answered = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-17", Some(BYTES)), None)
            .await,
        "the replayed put",
    );
    assert_eq!(
        receipt_state(&answered),
        Some("committed"),
        "the receipt repairs from the staged candidate the head proves"
    );
    assert_eq!(
        fixture.claim_state("spec.policy").await,
        Some(ClaimState::Published),
        "the replay repaired the claim (I2)"
    );
    assert_eq!(
        fixture.refs("attempts"),
        attempts,
        "the replay minted no attempt"
    );
    assert_eq!(fixture.refs("staging"), staged, "the replay staged nothing");
}

// ── P1-2: the caller's fence belongs to the replay identity ─────────────────

#[tokio::test]
async fn the_same_request_id_over_a_different_base_conflicts() {
    let fixture = Fixture::open(true).await;
    expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-19", Some(BYTES)), None)
            .await,
        "the create at base none",
    );
    // The identical entry and request id, resubmitted over a different baseline: a changed
    // operation, which must conflict rather than answer the earlier receipt.
    let refused = expect_refused(
        fixture
            .document_write("spec.policy", intent_bag("req-19", Some(BYTES)), Some(1))
            .await,
        "the same request id over base one",
    );
    assert_eq!(refused.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(reason(&refused), Some("REQUEST_DIGEST_MISMATCH"));
    assert_eq!(
        fixture.head("spec.policy").await.map(|head| head.version),
        Some(1),
        "the conflicting write published nothing"
    );
    let row = expect_ok(
        read_intent(&fixture.connection, WRITER, "req-19").await,
        "the intent",
    )
    .expect("the intent row exists");
    assert_eq!(row.state, IntentState::Settled, "the original write stands");
}

// ── the intent key binds the Mind, so one id is two independent writes ─────

#[tokio::test]
async fn a_request_id_reused_across_minds_is_an_independent_write() {
    let fixture = Fixture::open(true).await;
    fixture.seed_mind("spc_second").await;
    let created = expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-18", Some(BYTES)), None)
            .await,
        "the create in the first Mind",
    );
    assert_eq!(receipt_state(&created), Some("committed"));

    // The same principal, request id, entry id and bytes, submitted to a second Mind of the same
    // tenant: only the scope differs, and the intent key binds it. It is a second operation, not a
    // replay of the first Mind's write.
    let mut scope: Scope = serde_json::from_value(json!({ "scope_id": "spc_second" }))
        .expect("scope JSON matches the schema");
    bind_caller(&mut scope, WRITER, TENANT, SESSION);
    let second = entry(
        "spec.policy",
        DOCUMENT_TYPE,
        intent_bag("req-18", Some(BYTES)),
        true,
    );
    let second = expect_ok(
        fixture
            .split
            .put_scoped_knowledge_entry(&scope, second, None)
            .await,
        "the same request id aimed at another Mind",
    );
    assert_eq!(receipt_state(&second), Some("committed"));
    let second_collection =
        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new("spc_second"));
    assert!(
        fixture
            .head_in(&second_collection, "spec.policy")
            .await
            .is_some(),
        "the second Mind holds its own document"
    );
    let second_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(&second_collection)
    .bind("spec.policy")
    .fetch_one(
        &mut *fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("count the second Mind's rows");
    assert_eq!(second_rows, 1, "the second Mind wrote its own row");
}

// ── the rule is total: every put is gate, legacy, or a named refusal ───────

#[tokio::test]
async fn every_put_is_gate_legacy_or_refused() {
    let fixture = Fixture::open(true).await;
    // Gate.
    expect_ok(
        fixture
            .document_write("spec.policy", intent_bag("req-12", Some(BYTES)), None)
            .await,
        "a gate write",
    );
    // Legacy.
    expect_ok(
        fixture
            .put(WRITER, plain_entry("ke_plain", "note"), None)
            .await,
        "a legacy write",
    );
    // Refused, with a reason naming the rule.
    let refused = expect_refused(
        fixture
            .put(WRITER, plain_entry("spec.blocked", "note"), None)
            .await,
        "a reserved-namespace create",
    );
    assert!(reason(&refused).is_some(), "the refusal names its reason");
    assert_eq!(fixture.rows("spec.blocked").await, 0);
    assert!(fixture.head("spec.blocked").await.is_none());
}

// ── the source display path: typed and inside the public bound ─────────────

/// The anchor's `path` member is display metadata: a non-string member or a value outside the
/// public relative-path bound is refused before the gate, and a valid relative path is declared.
#[tokio::test]
async fn a_source_anchor_path_must_be_a_typed_display_path() {
    let fixture = Fixture::open(true).await;
    let document = |request_id: &str, path: Value| {
        let value = json!({
            "schema_version": 1,
            "entry_id": "spec.policy",
            "entry_type": DOCUMENT_TYPE,
            "canonical_name": "spec.policy name",
            "status": "confirmed",
            "body": {},
            "extensions": { "mindcore": intent_bag(request_id, Some(BYTES)) },
            "source_anchor": {
                "schema_version": 1,
                "source_id": "docs/spec.policy",
                "extensions": { "mindcore": { "path": path } },
            },
        });
        serde_json::from_value(value).expect("entry JSON matches the schema")
    };

    for (index, path) in [json!(7), json!("/etc/passwd"), json!("../../x.md")]
        .into_iter()
        .enumerate()
    {
        let request_id = format!("req-path-{index}");
        let refused = expect_refused(
            fixture.put(WRITER, document(&request_id, path), None).await,
            "an invalid source anchor path",
        );
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
        assert!(fixture.head("spec.policy").await.is_none(), "no head");
        assert_eq!(fixture.rows("spec.policy").await, 0, "no row");
    }

    let nested = "资料/会议纪要.md";
    let created = expect_ok(
        fixture
            .put(WRITER, document("req-path-ok", json!(nested)), None)
            .await,
        "a relative display path",
    );
    assert_eq!(created.revision, Some(1));
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT json_extract(payload, '$.source_anchor.extensions.mindcore.path') \
         FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(fixture.collection())
    .bind("spec.policy")
    .fetch_one(
        &mut *fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the declared path");
    assert_eq!(stored.as_deref(), Some(nested));
}
