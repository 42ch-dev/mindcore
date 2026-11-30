//! The wire write split at the put boundary: `tenant-authority.md` §3, one fixture per row of the
//! §3.3 routing table plus the §3.1 address and §3.4 replay clauses.
//!
//! Every case drives the production `SplitKnowledgePort` over a real tenant authority, a real bare
//! repository and the real `RoutedKnowledgeStore` as the legacy side, because the clause is about
//! which path a write takes and what the durable state is afterwards — a decision table alone would
//! not prove that the legacy path is still reached or that a refusal mutates nothing.

use std::sync::Arc;

use serde_json::{json, Value};
use sqlx::SqlitePool;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore};
use mindcore_spoke::entry::split::{SplitKnowledgePort, DOCUMENT_LABEL_INVALID, DOCUMENT_TYPE};
use mindcore_spoke::entry::TenantRepos;
use mindcore_sqlite::entry::{read_claim, read_intent, ClaimState, IntentState, LEGACY_OCCUPIED};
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

/// A valid canonical document whose `canonical_path` ends in `spec.policy`.
const BYTES: &str = "---\ncanonical_path: docs/spec.policy\nsummary: Retention policy\n---\n\n\
# Retention\n\n## rule {#rule kind=policy}\n\nKeep thirty days.\n";

struct Fixture {
    _dir: TempDir,
    split: SplitKnowledgePort,
    pool: SqlitePool,
    store: Arc<GitDocumentStore>,
    repo_path: std::path::PathBuf,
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
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let store = expect_ok(repos.for_tenant(TENANT).await, "the tenant's store");
        let mind_store = MindStore::open(&db.directory.join("authority.sqlite3"))
            .await
            .expect("open the tenant's authority");
        let mut tx = mind_store.pool().begin().await.expect("begin");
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
        seed_grant(
            &mind_store.pool(),
            WRITER,
            &["knowledge_read", "knowledge_write"],
        )
        .await;
        if activated {
            expect_ok(
                mindcore_sqlite::entry::activate(&db.pool).await,
                "activate the tenant",
            );
        }
        let legacy: Arc<dyn ScopedKnowledgePort + Send + Sync> =
            Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        Self {
            _dir: dir,
            split: SplitKnowledgePort::new(authorities, legacy),
            pool: mind_store.pool().clone(),
            store,
            repo_path: db.repo_path.clone(),
        }
    }

    fn collection(&self) -> String {
        knowledge_collection_of(&MindId::new(MIND))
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
        let document = DocumentRef {
            collection: self.collection(),
            entry_id: entry_id.to_string(),
        };
        self.store.head(&document).await.expect("the head")
    }

    /// The number of dynamic rows under `entry_id` — a refusal must leave this at zero.
    async fn rows(&self, entry_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(self.collection())
        .bind(entry_id)
        .fetch_one(&self.pool)
        .await
        .expect("count the rows")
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
            read_claim(&self.pool, &self.collection(), entry_id).await,
            "the claim",
        )
        .map(|claim| claim.state)
    }

    /// Seed one dynamic row through the legacy writer, so activation can occupy its id.
    async fn seed_row(&self, entry_id: &str, body: &str) {
        let mut tx = self.pool.begin().await.expect("begin");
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
        .execute(&self.pool)
        .await
        .expect("seed the claim");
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
    .bind(NOW)
    .execute(pool)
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
        mindcore_sqlite::entry::activate(&fixture.pool).await,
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
        read_intent(&fixture.pool, WRITER, "req-4").await,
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
        fixture.rows("spec.policy").await,
        0,
        "a document is not a row"
    );
}

// ── §3.3 row 7: an existing `spec.` row keeps the SQLite path ───────────────

#[tokio::test]
async fn an_unlabelled_write_of_a_seeded_spec_row_stays_on_the_legacy_path() {
    let fixture = Fixture::open(false).await;
    fixture.seed_row("spec.seeded", "v1").await;
    expect_ok(
        mindcore_sqlite::entry::activate(&fixture.pool).await,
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
    assert_eq!(fixture.rows("spec.policy").await, 0, "no row shadowed it");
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
