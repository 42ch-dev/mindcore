//! The adapter's protocol surface against a caller-held SQLite transaction:
//! wire→IR→wire round-trips, the exact reject boundary, and the staging split
//! between what the adapter commits and what only the caller may commit.

use serde_json::{json, Number, Value};
use sqlx::{Connection as _, Sqlite, Transaction};
use tempfile::TempDir;

use mindcore_base::ids::SpaceId;
use mindcore_base::ir::MemorySpaceRow;
use mindcore_runtime::spoke::{CreateAdmission, MemoryAdapter, MemoryStage};
use mindcore_sqlite::{ConnectionHandle, ConnectionLease, MindStore, SqliteMemoryRepository};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::Principal;

const SPACE: &str = "sp_1";
const SUBJECT: &str = "s_1";
const PRINCIPAL: &str = "p_1";
const STRANGER: &str = "p_2";
const NOW: &str = "2026-11-20T09:20:01.123Z";

struct Harness {
    _dir: TempDir,
    connection: ConnectionHandle,
}

impl Harness {
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary directory");
        let connection = MindStore::open(&dir.path().join("memory.db"))
            .await
            .expect("open store")
            .connection();
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        let space = MemorySpaceRow {
            space_id: SpaceId::new(SPACE),
            display_name: Some("space".to_string()),
            authority_host_id: "host_1".to_string(),
            authority_generation: 1,
            status: "active".to_string(),
            revision: Number::from(1),
            created_at: NOW.to_string(),
            pending_receipts: 0,
        };
        SqliteMemoryRepository
            .insert_space(&mut tx, &space)
            .await
            .expect("seed space");
        tx.commit().await.expect("commit space");
        drop(lease);
        sqlx::query!(
            "INSERT INTO memory_subjects \
             (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, \
              created_at) \
             VALUES (?, ?, NULL, NULL, 'active', '[]', 1, ?)",
            SPACE,
            SUBJECT,
            NOW,
        )
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("seed subject");
        Self {
            _dir: dir,
            connection,
        }
    }

    /// The tenant's one connection, leased for a fixture transaction.
    async fn lease(&self) -> ConnectionLease {
        self.connection
            .acquire()
            .await
            .expect("the tenant's connection")
    }

    async fn seed_grant(&self, principal: &str, capabilities: &[&str]) {
        self.seed_grant_with_expiry(principal, capabilities, None)
            .await;
    }

    async fn seed_grant_with_expiry(
        &self,
        principal: &str,
        capabilities: &[&str],
        expires_at: Option<&str>,
    ) {
        sqlx::query!(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, ?, NULL, 1, ?)",
            format!("grt_{principal}"),
            SPACE,
            principal,
            serde_json::to_string(capabilities).expect("capabilities"),
            expires_at,
            NOW,
        )
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed grant");
    }

    async fn count(&self, tx: &mut Transaction<'_, Sqlite>, table: &str) -> i64 {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
            .fetch_one(&mut **tx)
            .await
            .expect("count")
    }

    /// The persisted Mind, row by row: the space row, the registry row, the carrier entry the
    /// registry names, and the creator's default grant. Each row is projected whole, so a write to
    /// any column shows up — an in-place grant edit included — and `None` means the row is gone.
    async fn mind_rows(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        space: &str,
    ) -> (Option<String>, Option<String>, Option<String>, Vec<String>) {
        let space_row = sqlx::query_scalar(
            "SELECT json_object('space_id', space_id, 'display_name', display_name, \
             'authority_host_id', authority_host_id, 'authority_generation', \
             authority_generation, 'status', status, 'revision', revision, \
             'created_at', created_at) FROM memory_spaces WHERE space_id = ?",
        )
        .bind(space)
        .fetch_optional(&mut **tx)
        .await
        .expect("the space row");
        let registry = sqlx::query_scalar(
            "SELECT json_object('space_id', space_id, 'knowledge_collection', \
             knowledge_collection, 'carrier_entry_id', carrier_entry_id) \
             FROM minds WHERE space_id = ?",
        )
        .bind(space)
        .fetch_optional(&mut **tx)
        .await
        .expect("the registry row");
        let carrier = sqlx::query_scalar(
            "SELECT json_object('entry_id', entry_id, 'revision', revision, 'payload', payload, \
             'history_floor_revision', history_floor_revision, \
             'cognition_head_seq', cognition_head_seq, 'superseded_by', superseded_by, \
             'created_at', created_at, 'updated_at', updated_at) \
             FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(format!("mind:{space}"))
        .bind(mindcore_sqlite::minds::CARRIER_ENTRY_ID)
        .fetch_optional(&mut **tx)
        .await
        .expect("the carrier entry");
        let grants: Vec<String> = sqlx::query_scalar(
            "SELECT json_object('grant_id', grant_id, 'principal_id', principal_id, \
             'subject_id', subject_id, 'capabilities_json', capabilities_json, \
             'context_ids_json', context_ids_json, 'shared_access', shared_access, \
             'expires_at', expires_at, 'revoked_at', revoked_at, 'revision', revision, \
             'created_at', created_at) \
             FROM memory_grants WHERE space_id = ? ORDER BY grant_id",
        )
        .bind(space)
        .fetch_all(&mut **tx)
        .await
        .expect("the grant rows");
        (space_row, registry, carrier, grants)
    }

    /// Count after the caller's transaction ended, when the only connection is
    /// free again.
    async fn count_pool(&self, table: &str) -> i64 {
        let sql = format!("SELECT COUNT(*) FROM {table}");
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
            .fetch_one(
                &mut *self
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("count")
    }

    /// The durable publication targets one journaled intent still owes.
    async fn targets(&self, tx: &mut Transaction<'_, Sqlite>, receipt_id: &str) -> Vec<Value> {
        let raw: String = sqlx::query_scalar!(
            "SELECT targets_json FROM memory_journal WHERE receipt_id = ?",
            receipt_id,
        )
        .fetch_one(&mut **tx)
        .await
        .expect("intent");
        serde_json::from_str(&raw).expect("targets json")
    }

    /// Publication confirmation: every owed target's landed bytes equal the
    /// content the intent declared. The caller settles only when this holds.
    async fn confirm(&self, targets: &[Value]) -> bool {
        let root = self._dir.path();
        targets.iter().all(|target| {
            std::fs::read_to_string(root.join(target["path"].as_str().expect("target path")))
                .map(|landed| landed == target["content"].as_str().expect("content"))
                .unwrap_or(false)
        })
    }

    /// The caller's publication phase: write every owed file target under the
    /// scratch root, then confirm each landed byte-for-byte.
    async fn publish(&self, targets: &[Value]) -> bool {
        let root = self._dir.path();
        for target in targets {
            let path = root.join(target["path"].as_str().expect("target path"));
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("target directory");
            }
            std::fs::write(&path, target["content"].as_str().expect("content"))
                .expect("write target");
        }
        self.confirm(targets).await
    }

    /// One durable journal intent row, as the caller's commit leaves it behind.
    async fn seed_intent(&self, receipt_id: &str, space: &str, subject: &str, state: &str) {
        sqlx::query(
            "INSERT INTO memory_journal \
             (seq, receipt_id, space_id, subject_id, requester_principal_id, op, idempotency_key, \
              state, targets_json, result_json, created_at, updated_at) \
             VALUES ((SELECT COALESCE(MAX(seq), 0) + 1 FROM memory_journal), \
              ?, ?, ?, ?, 'memory.records.create', 'op-key', ?, '[]', NULL, ?, ?)",
        )
        .bind(receipt_id)
        .bind(space)
        .bind(subject)
        .bind(PRINCIPAL)
        .bind(state)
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
        .expect("seed intent");
    }

    /// One receipt row in any lifecycle state, for `memory.receipts.get` polling.
    async fn seed_receipt(&self, receipt_id: &str, requester: &str, status: &str) {
        let (result, error, completed) = match status {
            "committed" => (Some(json!({}).to_string()), None, Some(NOW)),
            "failed" => (
                None,
                Some(
                    json!({
                        "code": "INTERNAL_ERROR",
                        "message": "a recorded failure",
                        "details": {"retry_class": "terminal"},
                        "extensions": {},
                    })
                    .to_string(),
                ),
                Some(NOW),
            ),
            "pending" => (None, None, None),
            other => panic!("unexpected receipt status {other}"),
        };
        sqlx::query(
            "INSERT INTO memory_receipts \
             (receipt_id, space_id, requester_principal_id, op, idempotency_key, \
              payload_digest, status, result_json, error_json, created_at, completed_at) \
             VALUES (?, ?, ?, 'memory.records.create', ?, \
              'deadbeef0000000000000000000000000000000000000000000000000000cafe', \
              ?, ?, ?, ?, ?)",
        )
        .bind(receipt_id)
        .bind(SPACE)
        .bind(requester)
        .bind(format!("{receipt_id}-key"))
        .bind(status)
        .bind(result)
        .bind(error)
        .bind(NOW)
        .bind(completed)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed receipt");
    }
}

fn principal(id: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": id,
        "extensions": {},
    }))
    .expect("principal")
}

fn reject<T: std::fmt::Debug>(result: &SpokeResult<T>) -> &SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a reject, got {result:?}"),
    }
}

/// The Mind-admission refusal carries no details — no `retry_class`, no
/// target — so it is asserted by its own shape, never through `retry_class`.
fn assert_admission_refusal(reject: &SpokeReject, context: &str) {
    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized, "{context}");
    assert_eq!(
        reject.message, "the caller is not admitted to the named mind",
        "{context}: the fixed admission message"
    );
    assert!(
        reject.details.is_none(),
        "{context}: the admission refusal carries no details: {reject:?}"
    );
}

fn retry_class(reject: &SpokeReject) -> &str {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("retry_class"))
        .and_then(Value::as_str)
        .expect("every reject names its retry_class")
}

fn ready(result: SpokeResult<MemoryStage>) -> Value {
    match result {
        SpokeResult::Ok(MemoryStage::Ready(body)) => body,
        other => panic!("expected a ready stage, got {other:?}"),
    }
}

/// §7.1: `describe` derives its surface from the instance's own policy.
#[tokio::test]
async fn describe_derives_the_served_surface() {
    let harness = Harness::open().await;
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let request = json!({});

    let with_reflection = MemoryAdapter::new(true);
    let body = ready(
        with_reflection
            .describe(&mut tx, &principal(PRINCIPAL), request.clone())
            .await,
    );
    assert_eq!(body["memory_protocol_version"], 1);
    assert_eq!(
        body["capabilities"],
        json!([
            "spoke-memory",
            "spoke-memory-reflection",
            "spoke-memory-transfer"
        ])
    );
    assert_eq!(body["engine_policy_version"], "mindcore-local-memory-v1");
    assert_eq!(body["required_profile_kinds"], json!(["personality"]));
    assert_eq!(body["limits"]["max_page_size"], 100);

    let without_reflection = MemoryAdapter::new(false);
    let body = ready(
        without_reflection
            .describe(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    assert_eq!(
        body["capabilities"],
        json!(["spoke-memory", "spoke-memory-transfer"])
    );
}

/// §7.11: the capture commits its receipt in the caller's transaction, and the
/// stored candidate keeps the request's content subtree byte for byte.
#[tokio::test]
async fn capture_commits_a_receipt_and_preserves_the_content_subtree() {
    let harness = Harness::open().await;
    harness
        .seed_grant(
            PRINCIPAL,
            &["capture", "review", "records_read", "records_write"],
        )
        .await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": {
            "text": "a capture with enough words to be promoted by provider policy",
            "structured": { "k": [1, 2] }
        },
        "idempotency_key": "cap-1"
    });
    let body = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    assert_eq!(body["status"], "committed");
    assert_eq!(body["op"], "memory.capture");
    assert_eq!(body["result"]["classified"], 1);
    let candidate_id = body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    tx.commit().await.expect("commit");
    drop(lease_of_tx);

    let content: String = sqlx::query_scalar!(
        "SELECT content_json AS \"content_json!\" \
         FROM memory_candidates WHERE space_id = ? AND candidate_id = ?",
        SPACE,
        &candidate_id,
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("stored candidate");
    assert_eq!(
        serde_json::from_str::<Value>(&content).expect("content json"),
        json!({
            "text": "a capture with enough words to be promoted by provider policy",
            "structured": { "k": [1, 2] }
        })
    );
}

/// §7.17: a stored record reads back as the IR projection of its own wire body.
#[tokio::test]
async fn get_record_round_trips_wire_through_ir() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["records_read", "records_write"])
        .await;
    let stored = json!({
        "record_id": "rec_1",
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "an authored record", "structured": { "n": 7 } },
        "scope": { "visibility": "shared" },
        "provenance": {
            "source_context_ids": [],
            "anchors": [],
            "captured_by": "adapter",
            "captured_at": NOW
        },
        "created_at": NOW,
        "updated_at": NOW,
        "revision": 1,
        "extensions": {}
    });
    sqlx::query!(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_1', ?, ?, 'fact', ?, 'shared', NULL, ?, NULL, NULL, NULL, 1, ?, ?)",
        SPACE,
        SUBJECT,
        serde_json::to_string(&stored["content"]).expect("content"),
        serde_json::to_string(&stored["provenance"]).expect("provenance"),
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed record");

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let body = ready(
        adapter
            .get_record(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "record_id": "rec_1" }),
            )
            .await,
    );
    let record = &body["record"];
    assert_eq!(record["record_id"], "rec_1");
    assert_eq!(record["content"], stored["content"]);
    assert_eq!(record["scope"], stored["scope"]);
    assert_eq!(record["revision"], 1);
    mindcore_base::ir::wire::memory_record_from_wire(record.clone())
        .expect("the rebuilt body decodes to IR");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §6.5: no coverage is `NOT_AUTHORIZED`/terminal and leaves no effect at all.
#[tokio::test]
async fn unauthorized_capture_rejects_without_an_effect() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "a stranger capture attempt" },
        "idempotency_key": "cap-x"
    });
    let result = adapter
        .capture(&mut tx, &principal(STRANGER), request)
        .await;
    let reject = reject(&result);
    assert_admission_refusal(
        reject,
        "a principal with no grant in the space is not admitted",
    );
    assert_eq!(harness.count(&mut tx, "memory_candidates").await, 0);
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.0.4: a stale expected revision is `REVISION_CONFLICT`/terminal and writes
/// nothing, so the caller's rollback is always safe.
#[tokio::test]
async fn stale_space_revision_rejects_and_writes_nothing() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["admin"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let result = adapter
        .freeze_space(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "expected_revision": 9,
                "idempotency_key": "freeze-1"
            }),
        )
        .await;
    let reject = reject(&result);
    assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(retry_class(reject), "terminal");
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    let status: String =
        sqlx::query_scalar!("SELECT status FROM memory_spaces WHERE space_id = ?", SPACE)
            .fetch_one(&mut *tx)
            .await
            .expect("space");
    assert_eq!(status, "active");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.0.5: the same key with a different payload is `IDEMPOTENCY_CONFLICT`.
#[tokio::test]
async fn same_key_with_a_different_payload_rejects_as_idempotency_conflict() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let first = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "the first captured payload" },
        "idempotency_key": "cap-dup"
    });
    let mut second = first.clone();
    second["content"] = json!({ "text": "a different captured payload" });
    let _ = ready(adapter.capture(&mut tx, &principal(PRINCIPAL), first).await);
    let result = adapter
        .capture(&mut tx, &principal(PRINCIPAL), second)
        .await;
    let reject = reject(&result);
    assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(retry_class(reject), "terminal");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// O1/O2: a family this build does not serve refuses before touching storage,
/// and a served transfer selector still refuses an unkeyed request inside the
/// caller's transaction instead of staging a receipt.
#[tokio::test]
async fn withheld_families_refuse_before_storage() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["admin"]).await;
    let adapter = MemoryAdapter::new(false);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let state = adapter
        .get_reflection_state(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" } }),
        )
        .await;
    let refusal = reject(&state);
    assert_eq!(refusal.code, SpokeRejectCode::CapabilityPortMissing);
    assert_eq!(retry_class(refusal), "terminal");
    assert_eq!(
        refusal.details.as_ref().expect("details")["op"],
        "memory.reflections.state"
    );

    let export = adapter
        .create_export(&mut tx, &principal(PRINCIPAL), json!({ "space_id": SPACE }))
        .await;
    let refusal = reject(&export);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(retry_class(refusal), "terminal");
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §5.2: a journaled mutation stages the effect, the pending receipt and the
/// intent inside the caller's transaction — and the caller's rollback erases
/// all three, because the adapter never commits.
#[tokio::test]
async fn journaled_mutation_stages_and_the_caller_rollback_erases_it() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["records_write", "records_read"])
        .await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stage = adapter
        .create_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "kind": "fact",
                "scope": { "visibility": "shared" },
                "content": { "text": "an authored record body" },
                "idempotency_key": "record-1"
            }),
        )
        .await;
    let (space, receipt_id) = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { space, receipt_id }) => (space, receipt_id),
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    assert_eq!(space.as_str(), SPACE);

    assert_eq!(harness.count(&mut tx, "memory_records").await, 1);
    let receipt = sqlx::query!(
        "SELECT status, result_json FROM memory_receipts WHERE receipt_id = ?",
        &receipt_id,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("staged receipt");
    let (status, result_json) = (receipt.status, receipt.result_json);
    assert_eq!(status, "pending");
    assert!(result_json.is_none());

    let intent = sqlx::query!(
        "SELECT state, targets_json FROM memory_journal WHERE receipt_id = ?",
        &receipt_id,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("staged intent");
    let (state, targets_json) = (intent.state, intent.targets_json);
    assert_eq!(state, "pending");
    let targets: Value = serde_json::from_str(&targets_json).expect("targets");
    assert_eq!(targets.as_array().expect("targets array").len(), 1);
    let path = targets[0]["path"].as_str().expect("path");
    assert!(path.starts_with("records/"), "{path}");
    assert!(path.ends_with(".md"), "{path}");
    assert!(targets[0]["digest"].is_string());
    assert!(targets[0]["content"]
        .as_str()
        .expect("content")
        .contains("record_id:"));

    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
    assert_eq!(harness.count_pool("memory_records").await, 0);
    assert_eq!(harness.count_pool("memory_receipts").await, 0);
    assert_eq!(harness.count_pool("memory_journal").await, 0);
}

/// §7.11/F1: the adapter keeps the caller's original subtrees — member
/// presence, anchor extensions, offset timestamps and id order — instead of
/// the DTO's normalized re-serialization.
#[tokio::test]
async fn capture_preserves_original_member_presence() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let occurred_at = "2026-11-20T09:20:01.123456+02:00";
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "present-but-null structured stays present", "structured": null },
        "source_context_ids": ["ctx_b", "ctx_a", "ctx_a"],
        "anchors": [{
            "schema_version": 1,
            "source_id": "doc-1",
            "extensions": { "mindcore_round": { "kept": true } }
        }],
        "occurred_at": occurred_at,
        "idempotency_key": "cap-presence"
    });
    let body = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    let candidate_id = body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();

    let stored = sqlx::query!(
        "SELECT content_json AS \"content_json!\", provenance_json, occurred_at \
         FROM memory_candidates WHERE space_id = ? AND candidate_id = ?",
        SPACE,
        &candidate_id,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("stored candidate");
    let (content, provenance, stored_occurred_at) = (
        stored.content_json,
        stored.provenance_json,
        stored.occurred_at,
    );

    let content: Value = serde_json::from_str(&content).expect("content json");
    assert_eq!(content["text"], "present-but-null structured stays present");
    assert!(
        content.get("structured").is_some(),
        "a present null structured member must survive: {content}"
    );
    assert_eq!(content["structured"], Value::Null);

    let provenance: Value = serde_json::from_str(&provenance).expect("provenance json");
    assert_eq!(
        provenance["source_context_ids"],
        json!(["ctx_b", "ctx_a", "ctx_a"])
    );
    assert_eq!(
        provenance["anchors"],
        json!([
            {
                "schema_version": 1,
                "source_id": "doc-1",
                "extensions": { "mindcore_round": { "kept": true } }
            },
            {
                "schema_version": 1,
                "source_id": "test-source",
                "span": { "start": 0, "end": 1 },
                "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 1 } } }
            }
        ]),
        "the supplied anchor is kept first and the required capture anchor is appended"
    );
    assert_eq!(stored_occurred_at.as_deref(), Some(occurred_at));
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// The required capture anchor survives an explicit empty list: a capture is not allowed to claim
/// `anchors: []` and thereby publish an unanchored candidate.
#[tokio::test]
async fn capture_with_an_explicit_empty_anchor_list_keeps_the_required_anchor() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "an explicit empty anchor list" },
        "anchors": [],
        "idempotency_key": "cap-empty-anchors"
    });
    let body = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    let candidate_id = body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    let provenance: String = sqlx::query_scalar(
        "SELECT provenance_json FROM memory_candidates WHERE space_id = ? AND candidate_id = ?",
    )
    .bind(SPACE)
    .bind(&candidate_id)
    .fetch_one(&mut *tx)
    .await
    .expect("stored candidate");
    let provenance: Value = serde_json::from_str(&provenance).expect("provenance json");
    assert_eq!(
        provenance["anchors"],
        json!([{
            "schema_version": 1,
            "source_id": "test-source",
            "span": { "start": 0, "end": 1 },
            "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 1 } } }
        }]),
        "an explicit empty list still carries the validated capture anchor"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// A non-array anchor value is refused: it cannot carry the validated capture anchor and would
/// otherwise store a candidate no judgment may cite.
#[tokio::test]
async fn capture_with_a_non_array_anchor_list_is_refused_and_stores_nothing() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "a non-array anchor list" },
        "anchors": "not-an-array",
        "idempotency_key": "cap-non-array-anchors"
    });
    let result = adapter
        .capture(&mut tx, &principal(PRINCIPAL), request)
        .await;
    let refusal = reject(&result);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(harness.count(&mut tx, "memory_candidates").await, 0);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// The same neutral refusal covers `memory.records.create`, which shares the helper.
#[tokio::test]
async fn records_create_with_a_non_array_anchor_list_is_refused_and_stores_nothing() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["records_read", "records_write"])
        .await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "kind": "fact",
        "scope": { "visibility": "shared" },
        "content": { "text": "a non-array anchor list on a record" },
        "anchors": "not-an-array",
        "idempotency_key": "rec-non-array-anchors"
    });
    let result = adapter
        .create_record(&mut tx, &principal(PRINCIPAL), request)
        .await;
    let refusal = reject(&result);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// An anchor list that already carries the validated capture anchor is not duplicated.
#[tokio::test]
async fn capture_with_the_required_anchor_already_supplied_does_not_duplicate_it() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let required = json!({
        "schema_version": 1,
        "source_id": "test-source",
        "span": { "start": 0, "end": 1 },
        "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 1 } } }
    });
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "the required anchor already supplied" },
        "anchors": [required.clone()],
        "idempotency_key": "cap-required-supplied"
    });
    let body = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    let candidate_id = body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    let provenance: String = sqlx::query_scalar(
        "SELECT provenance_json FROM memory_candidates WHERE space_id = ? AND candidate_id = ?",
    )
    .bind(SPACE)
    .bind(&candidate_id)
    .fetch_one(&mut *tx)
    .await
    .expect("stored candidate");
    let provenance: Value = serde_json::from_str(&provenance).expect("provenance json");
    assert_eq!(
        provenance["anchors"],
        json!([required]),
        "the validated anchor is appended only when it is not already present"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.28/Y04: an expired-but-unrevoked grant is not current participation, so
/// neither an existing nor an absent receipt id is disclosed.
#[tokio::test]
async fn expired_grant_is_not_participation() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    harness
        .seed_grant_with_expiry(STRANGER, &["admin"], Some("2020-01-01T00:00:00.000Z"))
        .await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let body = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "an existing receipt to probe" },
                    "idempotency_key": "cap-y04"
                }),
            )
            .await,
    );
    let receipt_id = body["receipt_id"].as_str().expect("receipt id").to_string();

    let existing = adapter
        .get_receipt(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": SPACE, "receipt_id": receipt_id }),
        )
        .await;
    let unknown = adapter
        .get_receipt(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": SPACE, "receipt_id": "rct_absent" }),
        )
        .await;
    let existing = reject(&existing);
    let unknown = reject(&unknown);
    assert_admission_refusal(existing, "an expired grant is no admission");
    assert_eq!(existing.code, unknown.code);
    assert_eq!(existing.message, unknown.message);
    assert_eq!(existing.details, unknown.details);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.27/F3: an empty required profile document is not completeness.
#[tokio::test]
async fn empty_required_profile_is_incomplete() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["reflect", "records_read", "records_write"])
        .await;
    sqlx::query!(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_1', ?, ?, 'fact', '{\"text\":\"a live basis record\"}', 'shared', NULL, \
                 '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, NULL, 1, ?, ?)",
        SPACE,
        SUBJECT,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed record");
    sqlx::query!(
        "INSERT INTO memory_profiles \
         (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, \
          updated_at) VALUES (?, ?, 'personality', ?, 'adapter', 1, ?, ?)",
        SPACE,
        SUBJECT,
        r#"{"body":"   ","format":"markdown"}"#,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed empty profile");

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let state = ready(
        adapter
            .get_reflection_state(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": { "mode": "subject_all" } }),
            )
            .await,
    );
    assert_eq!(
        state["missing_required_profile_kinds"],
        json!(["personality"])
    );
    let digest = state["state_digest"].as_str().expect("digest").to_string();

    let refused = adapter
        .generate_reflection(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "expected_state_digest": digest,
                    "idempotency_key": "gen-empty" }),
        )
        .await;
    let refusal = reject(&refused);
    assert_eq!(refusal.code, SpokeRejectCode::ProfileIncomplete);
    assert_eq!(
        refusal.details.as_ref().expect("details")["missing"],
        json!(["personality"])
    );
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);

    sqlx::query!(
        "UPDATE memory_profiles SET document_json = ? \
         WHERE space_id = ? AND subject_id = ? AND profile_kind = 'personality'",
        r#"{"body":"a real personality","format":"markdown"}"#,
        SPACE,
        SUBJECT,
    )
    .execute(&mut *tx)
    .await
    .expect("author the profile");
    let staged = adapter
        .generate_reflection(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "expected_state_digest": digest,
                    "idempotency_key": "gen-authored" }),
        )
        .await;
    match staged {
        SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => {
            assert_eq!(work.subject_id, SUBJECT);
            assert_eq!(work.engine_policy_version, "mindcore-local-memory-v1");
            assert!(work.basis["state_digest"].is_string());
        }
        other => panic!("expected a reflection pending stage, got {other:?}"),
    }
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.24/F4: a supplied expectation for an absent profile is a revision
/// conflict before any write, so nothing is staged.
#[tokio::test]
async fn absent_profile_with_expected_revision_refuses() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["profile_write"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let result = adapter
        .update_profile(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "profile_kind": "personality",
                "document": { "body": "an authored personality", "format": "markdown" },
                "expected_revision": 5,
                "idempotency_key": "profile-cas"
            }),
        )
        .await;
    let refusal = reject(&result);
    assert_eq!(refusal.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(retry_class(refusal), "terminal");
    assert_eq!(harness.count(&mut tx, "memory_profiles").await, 0);
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    assert_eq!(harness.count(&mut tx, "memory_journal").await, 0);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.21/F5: a promotion into a fenced context is refused and stages nothing.
#[tokio::test]
async fn promotion_into_fenced_context_refuses() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["promote", "records_write"])
        .await;
    sqlx::query!(
        "UPDATE memory_subjects SET fenced_contexts_json = '[\"c1\"]' \
         WHERE space_id = ? AND subject_id = ?",
        SPACE,
        SUBJECT,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("fence context");
    sqlx::query!(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_1', ?, ?, 'fact', '{\"text\":\"a shared record\"}', 'shared', NULL, \
                 '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, NULL, 1, ?, ?)",
        SPACE,
        SUBJECT,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed record");

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let result = adapter
        .promote_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "record_id": "rec_1",
                "expected_revision": 1,
                "target_scope": { "visibility": "context", "context_id": "c1" },
                "idempotency_key": "promote-fenced"
            }),
        )
        .await;
    let refusal = reject(&result);
    assert_eq!(refusal.code, SpokeRejectCode::SubjectFenced);
    assert_eq!(retry_class(refusal), "terminal");
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    assert_eq!(harness.count(&mut tx, "memory_journal").await, 0);
    let stored = sqlx::query!(
        "SELECT scope_visibility, revision FROM memory_records WHERE record_id = 'rec_1'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("record");
    let (visibility, revision) = (stored.scope_visibility, stored.revision);
    assert_eq!((visibility.as_str(), revision), ("shared", 1));
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.0.5/F6: a committed replay passes the operation's pinned response type;
/// a tampered stored result is an internal error, never a wire success.
#[tokio::test]
async fn replayed_receipt_with_tampered_result_rejects() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "a capture whose receipt result will be tampered with" },
        "idempotency_key": "cap-tamper"
    });

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let _ = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request.clone())
            .await,
    );
    tx.commit().await.expect("commit");
    drop(lease_of_tx);

    sqlx::query!(
        "UPDATE memory_receipts SET result_json = ? WHERE idempotency_key = ?",
        r#"{"candidate_ids":"not-an-array","classified":1}"#,
        "cap-tamper",
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("tamper");

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let replay = adapter
        .capture(&mut tx, &principal(PRINCIPAL), request)
        .await;
    let refusal = reject(&replay);
    assert_eq!(refusal.code, SpokeRejectCode::InternalError);
    assert_eq!(retry_class(refusal), "terminal");
    assert_eq!(harness.count(&mut tx, "memory_candidates").await, 1);
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §6.5/F2-residual: expiry is an instant. A `+hh:mm` expiry whose text sorts
/// after `now` is still expired, and a `-hh:mm` expiry whose text sorts before
/// `now` is still live.
#[tokio::test]
async fn grant_expiry_is_compared_as_an_instant() {
    use chrono::{Duration, FixedOffset, SecondsFormat, Utc};

    fn offset_stamp(minutes_from_now: i64, offset_hours: i32) -> String {
        let at = Utc::now() + Duration::minutes(minutes_from_now);
        let offset = FixedOffset::east_opt(offset_hours * 3600).expect("fixed offset");
        at.with_timezone(&offset)
            .to_rfc3339_opts(SecondsFormat::Millis, false)
    }

    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let expired = offset_stamp(-120, 12);
    let live = offset_stamp(120, -12);
    harness
        .seed_grant_with_expiry(STRANGER, &["admin"], Some(expired.as_str()))
        .await;
    harness
        .seed_grant_with_expiry("p_offset", &["capture"], Some(live.as_str()))
        .await;

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let body = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a receipt under an instant-aware check" },
                    "idempotency_key": "cap-instant"
                }),
            )
            .await,
    );
    let receipt_id = body["receipt_id"].as_str().expect("receipt id").to_string();

    let expired_probe = adapter
        .get_receipt(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": SPACE, "receipt_id": receipt_id }),
        )
        .await;
    let refusal = reject(&expired_probe);
    assert_admission_refusal(refusal, "an expired grant is no admission");

    let own = ready(
        adapter
            .capture(
                &mut tx,
                &principal("p_offset"),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "an offset caller's own capture" },
                    "idempotency_key": "cap-offset"
                }),
            )
            .await,
    );
    let own_receipt = own["receipt_id"].as_str().expect("receipt id").to_string();
    let read = adapter
        .get_receipt(
            &mut tx,
            &principal("p_offset"),
            json!({ "space_id": SPACE, "receipt_id": own_receipt }),
        )
        .await;
    assert!(
        read.is_ok(),
        "a live offset grant must participate: {read:?}"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §6.1/F1-residual: the idempotency digest covers the original request, so two
/// inputs the DTO would normalize to one shape are different payloads.
#[tokio::test]
async fn digest_binds_the_original_request_not_the_normalized_dto() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let with_null = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "the same text either way", "structured": null },
        "idempotency_key": "cap-digest"
    });
    let without_null = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "the same text either way" },
        "idempotency_key": "cap-digest"
    });

    let first = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), with_null.clone())
            .await,
    );
    let first_receipt = first["receipt_id"]
        .as_str()
        .expect("receipt id")
        .to_string();

    let collision = adapter
        .capture(&mut tx, &principal(PRINCIPAL), without_null.clone())
        .await;
    let refusal = reject(&collision);
    assert_eq!(refusal.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(retry_class(refusal), "terminal");

    let replay = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), with_null)
            .await,
    );
    assert_eq!(
        replay["receipt_id"].as_str().expect("receipt id"),
        first_receipt
    );
    assert_eq!(harness.count(&mut tx, "memory_candidates").await, 1);
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §6.5/§7.6/§7.23: a revoked-but-unexpired grant is not live, so subject and
/// profile reads refuse instead of disclosing; a live grant still passes.
#[tokio::test]
async fn revoked_grant_denies_subject_and_profile_reads() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["records_read"]).await;
    harness.seed_grant("p_revoked", &["admin"]).await;
    sqlx::query!(
        "UPDATE memory_grants SET revoked_at = ? WHERE principal_id = 'p_revoked'",
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("revoke the grant");

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let subject = adapter
        .get_subject(
            &mut tx,
            &principal("p_revoked"),
            json!({ "space_id": SPACE, "subject_id": SUBJECT }),
        )
        .await;
    let refusal = reject(&subject);
    assert_admission_refusal(refusal, "a revoked grant is no admission");

    let profile = adapter
        .get_profile(
            &mut tx,
            &principal("p_revoked"),
            json!({ "space_id": SPACE, "subject_id": SUBJECT, "profile_kinds": ["personality"] }),
        )
        .await;
    let refusal = reject(&profile);
    assert_admission_refusal(refusal, "a revoked grant is no admission");

    let subject = ready(
        adapter
            .get_subject(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT }),
            )
            .await,
    );
    assert_eq!(subject["subject"]["subject_id"], SUBJECT);
    let profiles = ready(
        adapter
            .get_profile(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT, "profile_kinds": ["personality"] }),
            )
            .await,
    );
    assert_eq!(profiles["profiles"], json!([]));
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// The public surface compiles with the assignment's exact signature shape.
#[allow(dead_code)]
async fn every_named_operation(
    adapter: &MemoryAdapter,
    tx: &mut Transaction<'_, Sqlite>,
    principal: &Principal,
    request: Value,
) {
    let _: SpokeResult<MemoryStage> = adapter.describe(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.list_spaces(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.freeze_space(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.unfreeze_space(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.ensure_subject(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.get_subject(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.fence_subject(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.grant(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.list_grants(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.revoke_grant(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.capture(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter
        .list_candidates(tx, principal, request.clone())
        .await;
    let _: SpokeResult<MemoryStage> = adapter.get_candidate(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter
        .review_candidate(tx, principal, request.clone())
        .await;
    let _: SpokeResult<MemoryStage> = adapter
        .dismiss_candidate(tx, principal, request.clone())
        .await;
    let _: SpokeResult<MemoryStage> = adapter.create_record(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.get_record(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.list_records(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.update_record(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.promote_record(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.delete_record(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.recall(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.update_profile(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.get_profile(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.get_receipt(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter
        .get_reflection_state(tx, principal, request.clone())
        .await;
    let _: SpokeResult<MemoryStage> = adapter
        .generate_reflection(tx, principal, request.clone())
        .await;
    let _: SpokeResult<MemoryStage> = adapter
        .list_reflections(tx, principal, request.clone())
        .await;
    let _: SpokeResult<MemoryStage> = adapter.create_export(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.get_export(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter.stage_import(tx, principal, request.clone()).await;
    let _: SpokeResult<MemoryStage> = adapter
        .activate_import(tx, principal, request.clone())
        .await;
    let _: SpokeResult<MemoryStage> = adapter.discard_import(tx, principal, request).await;
}

/// §7.0.5: the identical request under one idempotency key replays the stored
/// receipt — one candidate, one receipt, no second effect.
#[tokio::test]
async fn identical_capture_key_replays_the_stored_receipt() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "one effect for one key" },
        "idempotency_key": "cap-replay"
    });

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let first = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request.clone())
            .await,
    );
    tx.commit().await.expect("commit");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let replay = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    assert_eq!(replay["receipt_id"], first["receipt_id"]);
    assert_eq!(replay["result"], first["result"]);
    assert_eq!(harness.count(&mut tx, "memory_candidates").await, 1);
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.0.4: a stale expected revision rejects before the write path and the
/// record keeps its stored revision — no second write under a wrong CAS.
#[tokio::test]
async fn stale_record_revision_rejects_without_a_second_write() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["records_read", "records_write"])
        .await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stage = adapter
        .create_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "kind": "fact",
                "scope": { "visibility": "shared" },
                "content": { "text": "the record a stale update must not touch" },
                "idempotency_key": "rec-cas"
            }),
        )
        .await;
    let receipt_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    tx.commit().await.expect("commit");
    drop(lease_of_tx);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let targets = harness.targets(&mut tx, &receipt_id).await;
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
    assert!(harness.publish(&targets).await, "publication must confirm");

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let body = adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &receipt_id)
        .await;
    let settled = match body {
        SpokeResult::Ok(body) => body,
        SpokeResult::Reject(reject) => panic!("settle rejected: {reject:?}"),
    };
    let record_id = settled["result"]["record_id"]
        .as_str()
        .expect("record id")
        .to_string();
    tx.commit().await.expect("commit settle");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let result = adapter
        .update_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "record_id": record_id,
                "expected_revision": 7,
                "idempotency_key": "rec-cas-stale",
                "content": { "text": "a stale overwrite" }
            }),
        )
        .await;
    let refusal = reject(&result);
    assert_eq!(refusal.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(retry_class(refusal), "terminal");
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    let revision: i64 = sqlx::query_scalar!(
        "SELECT revision FROM memory_records WHERE record_id = ?",
        &record_id,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("record");
    assert_eq!(revision, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.0.5/Y04: the full sequence — grant, effect, revoke A with B still live.
/// The requester polls the receipt through B while replay of the A effect
/// refuses `NOT_AUTHORIZED`, and a non-participant sees the same refusal for
/// known and unknown ids.
#[tokio::test]
async fn revoked_coverage_blocks_replay_but_not_poll() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["capture", "records_read"])
        .await;
    harness.seed_grant("p_admin", &["admin"]).await;
    let adapter = MemoryAdapter::new(true);
    let capture = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "an effect granted under grant A" },
        "idempotency_key": "cap-y04-seq"
    });

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let granted = ready(
        adapter
            .grant(
                &mut tx,
                &principal("p_admin"),
                json!({
                    "space_id": SPACE,
                    "principal_id": "p_grantee",
                    "capabilities": ["capture"],
                    "idempotency_key": "grt-a"
                }),
            )
            .await,
    );
    let grant_a = granted["result"]["grant_id"]
        .as_str()
        .expect("grant id")
        .to_string();
    tx.commit().await.expect("commit grant");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let body = ready(
        adapter
            .capture(&mut tx, &principal("p_grantee"), capture.clone())
            .await,
    );
    let receipt_id = body["receipt_id"].as_str().expect("receipt").to_string();
    tx.commit().await.expect("commit capture");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let _ = ready(
        adapter
            .revoke_grant(
                &mut tx,
                &principal("p_admin"),
                json!({
                    "space_id": SPACE,
                    "grant_id": grant_a,
                    "expected_revision": 1,
                    "idempotency_key": "grt-a-revoke"
                }),
            )
            .await,
    );
    let _ = ready(
        adapter
            .grant(
                &mut tx,
                &principal("p_admin"),
                json!({
                    "space_id": SPACE,
                    "principal_id": "p_grantee",
                    "capabilities": ["records_read"],
                    "idempotency_key": "grt-b"
                }),
            )
            .await,
    );
    tx.commit().await.expect("commit revoke+grant");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let poll = ready(
        adapter
            .get_receipt(
                &mut tx,
                &principal("p_grantee"),
                json!({ "space_id": SPACE, "receipt_id": receipt_id }),
            )
            .await,
    );
    assert_eq!(poll["receipt"]["status"], "committed");

    let replay = adapter
        .capture(&mut tx, &principal("p_grantee"), capture)
        .await;
    let refusal = reject(&replay);
    assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(retry_class(refusal), "terminal");

    let known = adapter
        .get_receipt(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": SPACE, "receipt_id": receipt_id }),
        )
        .await;
    let unknown = adapter
        .get_receipt(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": SPACE, "receipt_id": "rct_absent" }),
        )
        .await;
    let known = reject(&known);
    let unknown = reject(&unknown);
    assert_eq!(known.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(known.code, unknown.code);
    assert_eq!(known.message, unknown.message);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §5.2: the caller commits the staged intent, publishes, then a fresh
/// transaction settles intent and receipt together; a still-pending journal
/// receipt answers `OUTCOME_UNCERTAIN` on replay and `pending` on poll.
#[tokio::test]
async fn settle_journal_applies_intent_and_commits_receipt() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["records_write", "records_read"])
        .await;
    let adapter = MemoryAdapter::new(true);
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "kind": "fact",
        "scope": { "visibility": "shared" },
        "content": { "text": "a journaled record" },
        "idempotency_key": "rec-journal"
    });

    let mut lease_of_tx1 = harness.lease().await;
    let mut tx1 = lease_of_tx1
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stage = adapter
        .create_record(&mut tx1, &principal(PRINCIPAL), request.clone())
        .await;
    let receipt_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    let replay = adapter
        .create_record(&mut tx1, &principal(PRINCIPAL), request.clone())
        .await;
    let refusal = reject(&replay);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(retry_class(refusal), "uncertain");
    tx1.commit().await.expect("commit stage");
    drop(lease_of_tx1);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let replay = adapter
        .create_record(&mut tx, &principal(PRINCIPAL), request.clone())
        .await;
    let refusal = reject(&replay);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    let poll = adapter
        .get_receipt(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "receipt_id": receipt_id }),
        )
        .await;
    let refusal = reject(&poll);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(retry_class(refusal), "uncertain");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let targets = harness.targets(&mut tx, &receipt_id).await;
    assert!(!targets.is_empty(), "the staged intent owes file targets");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
    assert!(harness.publish(&targets).await, "publication must confirm");

    let mut lease_of_tx2 = harness.lease().await;
    let mut tx2 = lease_of_tx2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let settled = adapter
        .settle_journal(&mut tx2, &SpaceId::new(SPACE), &receipt_id)
        .await;
    let body = match settled {
        SpokeResult::Ok(body) => body,
        SpokeResult::Reject(reject) => panic!("settle rejected: {reject:?}"),
    };
    assert_eq!(body["status"], "committed");
    assert!(harness.targets(&mut tx2, &receipt_id).await.is_empty());
    tx2.commit().await.expect("commit settle");
    drop(lease_of_tx2);

    let applied = sqlx::query!(
        "SELECT state, targets_json FROM memory_journal WHERE receipt_id = ?",
        &receipt_id,
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("intent");
    let (state, targets) = (applied.state, applied.targets_json);
    assert_eq!(state, "applied");
    assert_eq!(
        serde_json::from_str::<Value>(&targets).expect("targets"),
        json!([])
    );

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let replay = ready(
        adapter
            .create_record(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    assert_eq!(replay["receipt_id"], receipt_id);
    assert_eq!(harness.count(&mut tx, "memory_records").await, 1);
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §5.2: settlement is atomic — an intent that already moved is uncertainty,
/// and a pending receipt with no journaled intent is refused; a non-journal
/// committed receipt settles as its own stored result.
#[tokio::test]
async fn settle_journal_reports_mismatch_as_uncertain() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["records_write", "records_read", "capture"])
        .await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stage = adapter
        .create_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "kind": "fact",
                "scope": { "visibility": "shared" },
                "content": { "text": "a journaled record" },
                "idempotency_key": "rec-journal-mis"
            }),
        )
        .await;
    let pending_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    let capture = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a non-journal receipt" },
                    "idempotency_key": "cap-nonjournal"
                }),
            )
            .await,
    );
    let committed_id = capture["receipt_id"].as_str().expect("receipt").to_string();
    sqlx::query!(
        "INSERT INTO memory_receipts \
         (receipt_id, space_id, requester_principal_id, op, idempotency_key, \
          payload_digest, status, created_at) \
         VALUES ('rct_orphan', ?, ?, 'memory.records.create', 'orphan-key', ?, 'pending', ?)",
        SPACE,
        PRINCIPAL,
        "a".repeat(64),
        NOW,
    )
    .execute(&mut *tx)
    .await
    .expect("seed orphan pending receipt");
    tx.commit().await.expect("commit");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let orphan = adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), "rct_orphan")
        .await;
    let refusal = reject(&orphan);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(retry_class(refusal), "terminal");

    let settled = adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &committed_id)
        .await;
    assert!(settled.is_ok(), "committed receipt settles: {settled:?}");

    sqlx::query!(
        "UPDATE memory_journal SET state = 'applied' WHERE receipt_id = ?",
        &pending_id,
    )
    .execute(&mut *tx)
    .await
    .expect("move intent");
    let moved = adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &pending_id)
        .await;
    let refusal = reject(&moved);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(retry_class(refusal), "uncertain");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    let pair = sqlx::query!(
        "SELECT j.state, r.status FROM memory_journal j \
         JOIN memory_receipts r ON r.receipt_id = j.receipt_id \
         WHERE j.receipt_id = ?",
        &pending_id,
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("pair");
    let (state, status) = (pair.state, pair.status);
    assert_eq!((state.as_str(), status.as_str()), ("pending", "pending"));
}

/// §7.27/F2: the caller composes the work outside the transaction, then a
/// fresh transaction inserts the envelope and commits the receipt for the
/// same owner; a tampered owner rolls both back.
#[tokio::test]
async fn complete_reflection_settles_only_for_the_same_owner() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["reflect", "records_read", "records_write"])
        .await;
    sqlx::query!(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_1', ?, ?, 'fact', '{\"text\":\"a live basis record\"}', 'shared', NULL, \
                 '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, NULL, 1, ?, ?)",
        SPACE,
        SUBJECT,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed record");
    sqlx::query!(
        "INSERT INTO memory_profiles \
         (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, \
          updated_at) VALUES (?, ?, 'personality', ?, 'adapter', 1, ?, ?)",
        SPACE,
        SUBJECT,
        r#"{"body":"a real personality","format":"markdown"}"#,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed profile");

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let state = ready(
        adapter
            .get_reflection_state(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": { "mode": "subject_all" } }),
            )
            .await,
    );
    let digest = state["state_digest"].as_str().expect("digest").to_string();
    let request = json!({ "space_id": SPACE, "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "expected_state_digest": digest,
        "idempotency_key": "gen-two-phase" });
    let staged = adapter
        .generate_reflection(&mut tx, &principal(PRINCIPAL), request.clone())
        .await;
    let work = match staged {
        SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => work,
        other => panic!("expected a reflection pending stage, got {other:?}"),
    };
    let parked = sqlx::query!(
        "SELECT status, owner_id FROM memory_receipts WHERE receipt_id = ?",
        &work.receipt_id,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("pending receipt");
    assert_eq!(parked.status, "pending");
    assert_eq!(parked.owner_id.as_deref(), Some(work.owner_id.as_str()));
    assert_eq!(harness.count(&mut tx, "memory_reflections").await, 0);
    tx.commit().await.expect("commit lease");
    drop(lease_of_tx);

    let effect = work.compose();
    let mut lease_of_tx2 = harness.lease().await;
    let mut tx2 = lease_of_tx2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let completed = adapter.complete_reflection(&mut tx2, effect).await;
    let body = match completed {
        SpokeResult::Ok(body) => body,
        SpokeResult::Reject(reject) => panic!("completion rejected: {reject:?}"),
    };
    assert_eq!(body["status"], "committed");
    let reflection_id = body["result"]["reflection_id"]
        .as_str()
        .expect("reflection id")
        .to_string();
    tx2.commit().await.expect("commit completion");
    drop(lease_of_tx2);

    let envelope = sqlx::query!(
        "SELECT cost_unit_kind AS \"cost_unit_kind!\", cost_units \
         FROM memory_reflections WHERE reflection_id = ?",
        &reflection_id,
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("envelope");
    assert_eq!(envelope.cost_unit_kind, "basis_record");
    assert_eq!(envelope.cost_units, Some(1.0));

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let replay = ready(
        adapter
            .generate_reflection(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    assert_eq!(
        replay["result"]["reflection_id"].as_str().expect("id"),
        reflection_id
    );
    assert_eq!(harness.count(&mut tx, "memory_reflections").await, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.27/F2: a completion whose owner no longer matches the lease settles
/// nothing — the envelope and the receipt rollback together — and a replay of
/// the same key still answers uncertainty.
#[tokio::test]
async fn cross_owner_reflection_completion_rolls_both_back() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["reflect", "records_read", "records_write"])
        .await;
    sqlx::query!(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_1', ?, ?, 'fact', '{\"text\":\"a live basis record\"}', 'shared', NULL, \
                 '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, NULL, 1, ?, ?)",
        SPACE,
        SUBJECT,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed record");
    sqlx::query!(
        "INSERT INTO memory_profiles \
         (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, \
          updated_at) VALUES (?, ?, 'personality', ?, 'adapter', 1, ?, ?)",
        SPACE,
        SUBJECT,
        r#"{"body":"a real personality","format":"markdown"}"#,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed profile");

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let state = ready(
        adapter
            .get_reflection_state(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": { "mode": "subject_all" } }),
            )
            .await,
    );
    let digest = state["state_digest"].as_str().expect("digest").to_string();
    let request = json!({ "space_id": SPACE, "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "expected_state_digest": digest,
        "idempotency_key": "gen-cross-owner" });
    let staged = adapter
        .generate_reflection(&mut tx, &principal(PRINCIPAL), request.clone())
        .await;
    let work = match staged {
        SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => work,
        other => panic!("expected a reflection pending stage, got {other:?}"),
    };
    tx.commit().await.expect("commit lease");
    drop(lease_of_tx);

    let mut effect = work.compose();
    let receipt_id = effect.receipt_id.clone();
    effect.owner_id = "own_other".to_string();
    let mut lease_of_tx2 = harness.lease().await;
    let mut tx2 = lease_of_tx2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let completed = adapter.complete_reflection(&mut tx2, effect).await;
    let refusal = reject(&completed);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(retry_class(refusal), "uncertain");
    tx2.rollback().await.expect("rollback");
    drop(lease_of_tx2);

    assert_eq!(harness.count_pool("memory_reflections").await, 0);
    let status: String = sqlx::query_scalar!(
        "SELECT status FROM memory_receipts WHERE receipt_id = ?",
        &receipt_id,
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("receipt");
    assert_eq!(status, "pending");

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let replay = adapter
        .generate_reflection(&mut tx, &principal(PRINCIPAL), request)
        .await;
    let refusal = reject(&replay);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.0.3 liveness: a generation that crashed after staging leaves a pending
/// receipt whose lease has lapsed. A retry under the same idempotency key does
/// not answer uncertain forever — it stages takeover work under a fresh owner
/// and the completion settles.
#[tokio::test]
async fn expired_lease_retry_takes_over_and_settles() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["reflect", "records_read", "records_write"])
        .await;
    sqlx::query!(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_1', ?, ?, 'fact', '{\"text\":\"a live basis record\"}', 'shared', NULL, \
                 '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, NULL, 1, ?, ?)",
        SPACE,
        SUBJECT,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed record");
    sqlx::query!(
        "INSERT INTO memory_profiles \
         (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, \
          updated_at) VALUES (?, ?, 'personality', ?, 'adapter', 1, ?, ?)",
        SPACE,
        SUBJECT,
        r#"{"body":"a real personality","format":"markdown"}"#,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed profile");

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let state = ready(
        adapter
            .get_reflection_state(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": { "mode": "subject_all" } }),
            )
            .await,
    );
    let digest = state["state_digest"].as_str().expect("digest").to_string();
    let request = json!({ "space_id": SPACE, "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "expected_state_digest": digest,
        "idempotency_key": "gen-takeover" });
    let staged = adapter
        .generate_reflection(&mut tx, &principal(PRINCIPAL), request.clone())
        .await;
    let work = match staged {
        SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => work,
        other => panic!("expected a reflection pending stage, got {other:?}"),
    };
    let receipt_id = work.receipt_id.clone();
    tx.commit().await.expect("commit lease");
    drop(lease_of_tx);

    sqlx::query!(
        "UPDATE memory_receipts SET lease_expires_at = '2020-01-01T00:00:00.000Z' \
         WHERE receipt_id = ?",
        &receipt_id,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("expire lease");

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let retried = adapter
        .generate_reflection(&mut tx, &principal(PRINCIPAL), request.clone())
        .await;
    let work2 = match retried {
        SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => work,
        other => panic!("expected takeover work, got {other:?}"),
    };
    assert_eq!(work2.receipt_id, receipt_id);
    assert_ne!(work2.owner_id, work.owner_id);
    tx.commit().await.expect("commit retry probe");
    drop(lease_of_tx);

    let mut lease_of_tx_a = harness.lease().await;
    let mut tx_a = lease_of_tx_a
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stale = adapter
        .complete_reflection(&mut tx_a, work.clone().compose())
        .await;
    let refusal = reject(&stale);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    tx_a.rollback().await.expect("rollback stale settle");
    drop(lease_of_tx_a);

    let mut lease_of_tx_c = harness.lease().await;
    let mut tx_c = lease_of_tx_c
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let third = adapter
        .generate_reflection(&mut tx_c, &principal(PRINCIPAL), request.clone())
        .await;
    let refusal = reject(&third);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    tx_c.rollback().await.expect("rollback third retry");
    drop(lease_of_tx_c);

    sqlx::query!(
        "UPDATE memory_receipts SET lease_expires_at = '2020-01-01T00:00:00.000Z' \
         WHERE receipt_id = ?",
        &receipt_id,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("expire takeover lease");
    let mut lease_of_tx_a2 = harness.lease().await;
    let mut tx_a2 = lease_of_tx_a2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stale = adapter
        .complete_reflection(&mut tx_a2, work.compose())
        .await;
    let refusal = reject(&stale);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    tx_a2
        .rollback()
        .await
        .expect("rollback expired-lease settle");
    drop(lease_of_tx_a2);
    assert_eq!(harness.count_pool("memory_reflections").await, 0);
    let status: String = sqlx::query_scalar!(
        "SELECT status FROM memory_receipts WHERE receipt_id = ?",
        &receipt_id,
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("receipt");
    assert_eq!(status, "pending");

    let mut lease_of_tx2 = harness.lease().await;
    let mut tx2 = lease_of_tx2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let completed = adapter.complete_reflection(&mut tx2, work2.compose()).await;
    let body = match completed {
        SpokeResult::Ok(body) => body,
        SpokeResult::Reject(reject) => panic!("completion rejected: {reject:?}"),
    };
    assert_eq!(body["status"], "committed");
    let reflection_id = body["result"]["reflection_id"]
        .as_str()
        .expect("reflection id")
        .to_string();
    tx2.commit().await.expect("commit completion");
    drop(lease_of_tx2);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let replay = ready(
        adapter
            .generate_reflection(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    assert_eq!(
        replay["result"]["reflection_id"].as_str().expect("id"),
        reflection_id
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §5.2: a storage failure mid-staging surfaces as a retryable internal
/// reject — never a receipt or success — and the caller's rollback erases
/// the partial write: the record was inserted, the intent insert failed,
/// so no record, receipt or intent survives.
#[tokio::test]
async fn staging_storage_failure_rolls_back_the_partial_write() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["records_write", "records_read"])
        .await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    sqlx::query!("DROP TABLE memory_journal")
        .execute(&mut *tx)
        .await
        .expect("drop journal");
    let result = adapter
        .create_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "kind": "fact",
                "scope": { "visibility": "shared" },
                "content": { "text": "a record whose intent staging fails" },
                "idempotency_key": "rec-fault"
            }),
        )
        .await;
    let refusal = reject(&result);
    assert_eq!(refusal.code, SpokeRejectCode::InternalError);
    assert_eq!(retry_class(refusal), "retryable");
    assert_eq!(harness.count(&mut tx, "memory_records").await, 1);
    tx.rollback().await.expect("rollback erases the stage");
    drop(lease_of_tx);

    assert_eq!(harness.count_pool("memory_records").await, 0);
    assert_eq!(harness.count_pool("memory_receipts").await, 0);
    assert_eq!(harness.count_pool("memory_journal").await, 0);
}

/// §5.2/F-001(b): a failed publication attempt leaves the intent pending with
/// its targets — the caller must not settle, the poll answers
/// `OUTCOME_UNCERTAIN`, and the settle retried after republish scrubs them.
#[tokio::test]
async fn partial_publish_recovery_keeps_intent_pending_until_republish() {
    let harness = Harness::open().await;
    harness
        .seed_grant(
            PRINCIPAL,
            &["capture", "review", "records_write", "records_read"],
        )
        .await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let body = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a capture whose publish attempt tears" },
                    "idempotency_key": "cap-partial"
                }),
            )
            .await,
    );
    let candidate_id = body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    tx.commit().await.expect("commit capture");
    drop(lease_of_tx);

    let mut lease_of_tx1 = harness.lease().await;
    let mut tx1 = lease_of_tx1
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stage = adapter
        .dismiss_candidate(
            &mut tx1,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "candidate_id": candidate_id,
                "expected_revision": 1,
                "idempotency_key": "rev-partial"
            }),
        )
        .await;
    let receipt_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    tx1.commit().await.expect("commit stage");
    drop(lease_of_tx1);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let targets = harness.targets(&mut tx, &receipt_id).await;
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
    assert!(!targets.is_empty(), "the staged intent owes file targets");
    assert!(harness.publish(&targets).await, "publication writes land");
    let torn = harness
        ._dir
        .path()
        .join(targets[0]["path"].as_str().expect("target path"));
    std::fs::write(&torn, "torn").expect("simulate torn write");
    assert!(
        !harness.confirm(&targets).await,
        "torn bytes fail confirmation"
    );

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    assert_eq!(
        harness.targets(&mut tx, &receipt_id).await.len(),
        targets.len()
    );
    let poll = adapter
        .get_receipt(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "receipt_id": receipt_id }),
        )
        .await;
    let refusal = reject(&poll);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(retry_class(refusal), "uncertain");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    assert!(harness.publish(&targets).await, "republish must confirm");
    let mut lease_of_tx2 = harness.lease().await;
    let mut tx2 = lease_of_tx2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let settled = adapter
        .settle_journal(&mut tx2, &SpaceId::new(SPACE), &receipt_id)
        .await;
    let body = match settled {
        SpokeResult::Ok(body) => body,
        SpokeResult::Reject(reject) => panic!("settle rejected: {reject:?}"),
    };
    assert_eq!(body["status"], "committed");
    assert!(harness.targets(&mut tx2, &receipt_id).await.is_empty());
    tx2.commit().await.expect("commit settle");
    drop(lease_of_tx2);
}

/// §5.2/F-002: a storage failure inside the settlement transaction — after
/// publication already committed — is an unsettled effect, reported as
/// `OUTCOME_UNCERTAIN`/`uncertain`, never the retryable pre-commit class.
#[tokio::test]
async fn settle_journal_storage_failure_reports_uncertain() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["records_write", "records_read"])
        .await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx1 = harness.lease().await;
    let mut tx1 = lease_of_tx1
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stage = adapter
        .create_record(
            &mut tx1,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "kind": "fact",
                "scope": { "visibility": "shared" },
                "content": { "text": "a journaled record" },
                "idempotency_key": "rec-fault-settle"
            }),
        )
        .await;
    let receipt_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    tx1.commit().await.expect("commit stage");
    drop(lease_of_tx1);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let targets = harness.targets(&mut tx, &receipt_id).await;
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
    assert!(harness.publish(&targets).await, "publication must confirm");

    let mut lease_of_tx2 = harness.lease().await;
    let mut tx2 = lease_of_tx2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    sqlx::query!("ALTER TABLE memory_journal RENAME TO memory_journal_broken")
        .execute(&mut *tx2)
        .await
        .expect("force storage failure");
    let settled = adapter
        .settle_journal(&mut tx2, &SpaceId::new(SPACE), &receipt_id)
        .await;
    let refusal = reject(&settled);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(retry_class(refusal), "uncertain");
    tx2.rollback()
        .await
        .expect("rollback erases nothing further");
    drop(lease_of_tx2);

    let state: String = sqlx::query_scalar!(
        "SELECT state FROM memory_journal WHERE receipt_id = ?",
        &receipt_id,
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("intent");
    assert_eq!(state, "pending");
}

/// §7.27/F-002: the same mapping holds for reflection completion — a storage
/// failure after out-of-transaction composition is an unsettled effect, not a
/// retryable pre-commit reject.
#[tokio::test]
async fn complete_reflection_storage_failure_reports_uncertain() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["reflect", "records_read", "records_write"])
        .await;
    sqlx::query!(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_1', ?, ?, 'fact', '{\"text\":\"a live basis record\"}', 'shared', NULL, \
                 '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, NULL, 1, ?, ?)",
        SPACE,
        SUBJECT,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed record");
    sqlx::query!(
        "INSERT INTO memory_profiles \
         (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, \
          updated_at) VALUES (?, ?, 'personality', ?, 'adapter', 1, ?, ?)",
        SPACE,
        SUBJECT,
        r#"{"body":"a real personality","format":"markdown"}"#,
        NOW,
        NOW,
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed profile");

    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let state = ready(
        adapter
            .get_reflection_state(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": { "mode": "subject_all" } }),
            )
            .await,
    );
    let digest = state["state_digest"].as_str().expect("digest").to_string();
    let staged = adapter
        .generate_reflection(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "expected_state_digest": digest,
                    "idempotency_key": "gen-fault" }),
        )
        .await;
    let work = match staged {
        SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => work,
        other => panic!("expected a reflection pending stage, got {other:?}"),
    };
    tx.commit().await.expect("commit lease");
    drop(lease_of_tx);

    let effect = work.compose();
    let receipt_id = effect.receipt_id.clone();
    let mut lease_of_tx2 = harness.lease().await;
    let mut tx2 = lease_of_tx2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    sqlx::query!("ALTER TABLE memory_reflections RENAME TO memory_reflections_broken")
        .execute(&mut *tx2)
        .await
        .expect("force storage failure");
    let completed = adapter.complete_reflection(&mut tx2, effect).await;
    let refusal = reject(&completed);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(retry_class(refusal), "uncertain");
    tx2.rollback().await.expect("rollback restores the table");
    drop(lease_of_tx2);

    let status: String = sqlx::query_scalar!(
        "SELECT status FROM memory_receipts WHERE receipt_id = ?",
        &receipt_id,
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("receipt");
    assert_eq!(status, "pending");
}

/// I-000045: canonical review decisions — the internally-tagged
/// `{"action": "promote"|"fragment"|"drop", …}` spellings — pass the DTO and
/// the internal parser end to end and journal their outcome, while every
/// non-canonical spelling rejects as INVALID_INPUT.
#[tokio::test]
async fn canonical_review_decisions_journal_and_legacy_shapes_reject() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["capture", "review", "records_write"])
        .await;
    let adapter = MemoryAdapter::new(true);

    async fn capture(harness: &Harness, key: &str) -> String {
        let adapter = MemoryAdapter::new(true);
        let mut lease_of_tx = harness.lease().await;
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        let body = ready(
            adapter
                .capture(
                    &mut tx,
                    &principal(PRINCIPAL),
                    json!({
                        "space_id": SPACE,
                        "subject_id": SUBJECT,
                        "capture_scope": { "visibility": "shared" },
                        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                        "content": { "text": "a canonical review candidate to consume" },
                        "idempotency_key": key
                    }),
                )
                .await,
        );
        tx.commit().await.expect("commit capture");
        drop(lease_of_tx);
        body["result"]["candidate_ids"][0]
            .as_str()
            .expect("candidate id")
            .to_string()
    }

    async fn review(
        harness: &Harness,
        adapter: &MemoryAdapter,
        candidate_id: &str,
        decision: Value,
        key: &str,
    ) -> SpokeResult<MemoryStage> {
        let mut lease_of_tx = harness.lease().await;
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        let result = adapter
            .review_candidate(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "candidate_id": candidate_id,
                    "decision": decision,
                    "expected_revision": 1,
                    "idempotency_key": key
                }),
            )
            .await;
        tx.commit().await.expect("commit");
        drop(lease_of_tx);
        result
    }

    async fn outcome(harness: &Harness, receipt_id: &str) -> Value {
        let result: Option<String> =
            sqlx::query_scalar("SELECT result_json FROM memory_journal WHERE receipt_id = ?")
                .bind(receipt_id)
                .fetch_one(
                    &mut *harness
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("journal intent");
        serde_json::from_str(&result.expect("result json")).expect("result json")
    }

    fn journaled(stage: SpokeResult<MemoryStage>) -> String {
        match stage {
            SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
            other => panic!("expected a journal-pending stage, got {other:?}"),
        }
    }

    let candidate_id = capture(&harness, "cap-canonical-promote").await;
    let stage = review(
        &harness,
        &adapter,
        &candidate_id,
        json!({"action": "promote"}),
        "rev-canonical-promote",
    )
    .await;
    let receipt_id = journaled(stage);
    let result = outcome(&harness, &receipt_id).await;
    assert_eq!(result["outcome"], "promoted");
    assert_eq!(result["record_ids"].as_array().expect("records").len(), 1);
    let candidate_id = capture(&harness, "cap-null-override").await;
    let stage = review(
        &harness,
        &adapter,
        &candidate_id,
        json!({"action": "promote", "content_override": null}),
        "rev-null-override",
    )
    .await;
    let receipt_id = journaled(stage);
    let result = outcome(&harness, &receipt_id).await;
    assert_eq!(result["outcome"], "promoted");
    let record_id = result["record_ids"][0].as_str().expect("record id");
    let content_json: String =
        sqlx::query_scalar("SELECT content_json FROM memory_records WHERE record_id = ?")
            .bind(record_id)
            .fetch_one(
                &mut *harness
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("stored record");
    assert_eq!(
        serde_json::from_str::<Value>(&content_json).expect("record content")["text"],
        "a canonical review candidate to consume"
    );

    let candidate_id = capture(&harness, "cap-canonical-fragment").await;
    let stage = review(
        &harness,
        &adapter,
        &candidate_id,
        json!({
            "action": "fragment",
            "fragments": [
                {"kind": "note", "content": {"text": "first fragment"}},
                {"kind": "note", "content": {"text": "second fragment"}}
            ]
        }),
        "rev-canonical-fragment",
    )
    .await;
    let receipt_id = journaled(stage);
    let result = outcome(&harness, &receipt_id).await;
    assert_eq!(result["outcome"], "fragmented");
    assert_eq!(result["record_ids"].as_array().expect("records").len(), 2);

    let candidate_id = capture(&harness, "cap-canonical-drop").await;
    let stage = review(
        &harness,
        &adapter,
        &candidate_id,
        json!({"action": "drop", "rationale": "not worth keeping"}),
        "rev-canonical-drop",
    )
    .await;
    let receipt_id = journaled(stage);
    let result = outcome(&harness, &receipt_id).await;
    assert_eq!(result["outcome"], "dropped");
    assert_eq!(result["record_ids"], json!([]));

    let candidate_id = capture(&harness, "cap-rejected-shapes").await;
    for (index, decision) in [
        json!("drop"),
        json!({"promote": {}}),
        json!({"action": "promote", "bogus": 1}),
        json!({"action": "promote", "content_override": 42}),
        json!({"action": "rewrite"}),
        json!({"action": "fragment", "fragments": []}),
    ]
    .into_iter()
    .enumerate()
    {
        let result = review(
            &harness,
            &adapter,
            &candidate_id,
            decision,
            &format!("rev-rejected-{index}"),
        )
        .await;
        let refusal = reject(&result);
        assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
        assert_eq!(retry_class(refusal), "terminal");
    }
    assert_eq!(harness.count_pool("memory_candidates").await, 5);
    let consumed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates WHERE status = 'consumed'")
            .fetch_one(
                &mut *harness
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("count consumed");
    assert_eq!(consumed, 4);
}

/// I-000046: canonical fence targets — `{"type": "subject"}` and
/// `{"type": "context", "context_id": "…"}` — fence and unfence exactly as
/// §7.7 prescribes, while every non-canonical target spelling rejects as
/// INVALID_INPUT.
#[tokio::test]
async fn canonical_fence_targets_transition_and_legacy_shapes_reject() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["admin"]).await;
    let adapter = MemoryAdapter::new(true);

    async fn fence(
        harness: &Harness,
        adapter: &MemoryAdapter,
        action: &str,
        target: Value,
        revision: u64,
        key: &str,
    ) -> SpokeResult<MemoryStage> {
        let mut lease_of_tx = harness.lease().await;
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        let result = adapter
            .fence_subject(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "action": action,
                    "target": target,
                    "expected_revision": revision,
                    "idempotency_key": key
                }),
            )
            .await;
        tx.commit().await.expect("commit");
        drop(lease_of_tx);
        result
    }

    let body = ready(
        fence(
            &harness,
            &adapter,
            "fence",
            json!({"type": "subject"}),
            1,
            "fnc-subject",
        )
        .await,
    );
    assert_eq!(body["result"]["status"], "fenced");
    assert_eq!(body["result"]["revision"], 2);

    let body = ready(
        fence(
            &harness,
            &adapter,
            "fence",
            json!({"type": "context", "context_id": "ctx_1"}),
            2,
            "fnc-ctx-1",
        )
        .await,
    );
    assert_eq!(body["result"]["fenced_contexts"], json!(["ctx_1"]));
    assert_eq!(body["result"]["revision"], 3);

    let body = ready(
        fence(
            &harness,
            &adapter,
            "unfence",
            json!({"type": "context", "context_id": "ctx_1"}),
            3,
            "fnc-ctx-1-out",
        )
        .await,
    );
    assert_eq!(body["result"]["fenced_contexts"], json!([]));
    assert_eq!(body["result"]["revision"], 4);

    for (index, target) in [
        json!("subject"),
        json!({"context": "ctx_9"}),
        json!({"type": "subject", "context_id": "x"}),
        json!({"type": "context"}),
        json!({"type": "unknown"}),
    ]
    .into_iter()
    .enumerate()
    {
        let result = fence(
            &harness,
            &adapter,
            "fence",
            target,
            4,
            &format!("fnc-rejected-{index}"),
        )
        .await;
        let refusal = reject(&result);
        assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
        assert_eq!(retry_class(refusal), "terminal");
    }

    let result = fence(
        &harness,
        &adapter,
        "archive",
        json!({"type": "context", "context_id": "ctx_2"}),
        4,
        "fnc-ctx-archive",
    )
    .await;
    let refusal = reject(&result);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);

    let (status, fenced, revision): (String, String, i64) = sqlx::query_as(
        "SELECT status, fenced_contexts_json, revision FROM memory_subjects \
         WHERE space_id = 'sp_1' AND subject_id = 's_1'",
    )
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("subject row");
    assert_eq!(status, "fenced");
    assert_eq!(
        serde_json::from_str::<Value>(&fenced).expect("json"),
        json!([])
    );
    assert_eq!(revision, 4);
}

/// Seed one live shared record with an explicit `created_at`, which is what
/// recall's ranking orders by.
async fn seed_record(
    tx: &mut Transaction<'_, Sqlite>,
    record_id: &str,
    text: &str,
    created_at: &str,
) {
    seed_record_content(tx, record_id, json!({ "text": text }), created_at).await;
}

/// Seed one live shared record carrying an arbitrary `Content` object.
async fn seed_record_content(
    tx: &mut Transaction<'_, Sqlite>,
    record_id: &str,
    content: Value,
    created_at: &str,
) {
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES (?, ?, ?, 'fact', ?, 'shared', NULL, ?, NULL, NULL, NULL, 1, ?, ?)",
    )
    .bind(record_id)
    .bind(SPACE)
    .bind(SUBJECT)
    .bind(content.to_string())
    .bind(
        json!({
            "source_context_ids": [],
            "anchors": [],
            "captured_by": "adapter",
            "captured_at": NOW
        })
        .to_string(),
    )
    .bind(created_at)
    .bind(created_at)
    .execute(&mut **tx)
    .await
    .expect("seed record");
}

/// The front matter a projection carries, as parsed `key: value` pairs. Values
/// stay in their serialized form so the test can decode the quoted ones.
fn front_matter(content: &str) -> Vec<(String, String)> {
    let mut blocks = content.split("---\n");
    blocks.next().expect("opening delimiter");
    blocks
        .next()
        .expect("front matter block")
        .lines()
        .map(|line| {
            let (key, value) = line.split_once(": ").expect("key: value line");
            (key.to_string(), value.to_string())
        })
        .collect()
}

/// §9.3/BUG-01: a byte-budget overflow must not mint a cursor that repeats the
/// same offset. An oversized first candidate is returned whole (and named via
/// `overflow_record_id`), a later overflow defers, every servable record is
/// served exactly once, and paging terminates.
#[tokio::test]
async fn recall_byte_budget_pages_advance_and_terminate() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["recall"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    seed_record(&mut tx, "rec_a", "aaaaaaaa", "2026-11-20T09:00:03.000Z").await;
    seed_record(
        &mut tx,
        "rec_big",
        &"x".repeat(32_768),
        "2026-11-20T09:00:02.000Z",
    )
    .await;
    seed_record(&mut tx, "rec_b", "bbbbbbbb", "2026-11-20T09:00:01.000Z").await;

    let mut request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "budget": { "max_items": 2, "max_bytes": 64 },
    });
    let (mut served, mut cursors, mut overflow) = (Vec::new(), Vec::new(), Vec::new());
    let mut pages = 0u32;
    loop {
        pages += 1;
        assert!(pages <= 6, "byte-budget paging did not terminate");
        let body = ready(
            adapter
                .recall(&mut tx, &principal(PRINCIPAL), request.clone())
                .await,
        );
        for record in body["records"].as_array().expect("records") {
            served.push(record["record_id"].as_str().expect("id").to_string());
        }
        if let Some(id) = body["overflow_record_id"].as_str() {
            overflow.push(id.to_string());
        }
        let Some(cursor) = body["next_cursor"].as_str() else {
            assert_eq!(body["truncated"], false);
            break;
        };
        assert_eq!(body["truncated"], true);
        assert!(
            !cursors.iter().any(|seen| seen == cursor),
            "cursor repeats {cursor}"
        );
        cursors.push(cursor.to_string());
        request["cursor"] = json!(cursor);
    }
    assert_eq!(served, vec!["rec_a", "rec_big", "rec_b"]);
    assert!(!overflow.is_empty() && overflow.iter().all(|id| id == "rec_big"));

    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["recall"]).await;
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    seed_record(&mut tx, "rec_ok", "aaaaaaaa", "2026-11-20T09:00:02.000Z").await;
    seed_record(
        &mut tx,
        "rec_tail",
        &"x".repeat(32_768),
        "2026-11-20T09:00:01.000Z",
    )
    .await;
    let body = ready(
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 1, "max_bytes": 64 },
                }),
            )
            .await,
    );
    let cursor = body["next_cursor"].as_str().expect("first page advances");
    let body = ready(
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 1, "max_bytes": 64 },
                    "cursor": cursor,
                }),
            )
            .await,
    );
    let records = body["records"].as_array().expect("records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["record_id"], "rec_tail");
    assert_eq!(body["truncated"], false);
    assert_eq!(body["next_cursor"], Value::Null);
    assert_eq!(body["overflow_record_id"], "rec_tail");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §6.6/BUG-02: a caller-derived scalar carrying a newline cannot inject a
/// second front-matter key into the published projection.
#[tokio::test]
async fn record_projection_escapes_injected_front_matter() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["records_write"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stage = adapter
        .create_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "kind": "fact\nrevision: 999",
                "scope": { "visibility": "context", "context_id": "ctx\nvisibility: shared" },
                "content": { "text": "an authored record body" },
                "idempotency_key": "inject-record"
            }),
        )
        .await;
    let receipt_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    let targets = harness.targets(&mut tx, &receipt_id).await;
    let content = targets[0]["content"].as_str().expect("content");
    let fields = front_matter(content);
    let mut keys: Vec<&str> = fields.iter().map(|(key, _)| key.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "context_id",
            "created_at",
            "kind",
            "record_id",
            "revision",
            "space_id",
            "subject_id",
            "updated_at",
            "visibility",
        ]
    );
    let field = |key: &str| {
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .expect("field")
    };
    assert_eq!(field("revision"), "1");
    assert_eq!(
        serde_json::from_str::<String>(&field("kind")).expect("quoted kind"),
        "fact\nrevision: 999"
    );
    assert_eq!(
        serde_json::from_str::<String>(&field("context_id")).expect("quoted context"),
        "ctx\nvisibility: shared"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §6.8/BUG-02: the profile projection escapes both an open-vocabulary
/// `profile_kind` and the caller's principal id (`updated_by`) the same way.
#[tokio::test]
async fn profile_projection_escapes_injected_front_matter() {
    const INJECTED_PRINCIPAL: &str = "p_1\nrevision: 999";
    let harness = Harness::open().await;
    harness
        .seed_grant(INJECTED_PRINCIPAL, &["profile_write"])
        .await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let stage = adapter
        .update_profile(
            &mut tx,
            &principal(INJECTED_PRINCIPAL),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "profile_kind": "personality\nrevision: 999",
                "document": { "body": "an authored personality", "format": "markdown" },
                "expected_revision": null,
                "idempotency_key": "inject-profile"
            }),
        )
        .await;
    let receipt_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    let targets = harness.targets(&mut tx, &receipt_id).await;
    let content = targets[0]["content"].as_str().expect("content");
    let fields = front_matter(content);
    let mut keys: Vec<&str> = fields.iter().map(|(key, _)| key.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "created_at",
            "profile_kind",
            "revision",
            "space_id",
            "subject_id",
            "updated_at",
            "updated_by",
        ]
    );
    let revision = fields
        .iter()
        .filter(|(key, _)| key == "revision")
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(revision, vec!["1"]);
    let field = |key: &str| {
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .expect("field")
    };
    assert_eq!(
        serde_json::from_str::<String>(&field("profile_kind")).expect("quoted profile kind"),
        "personality\nrevision: 999"
    );
    assert_eq!(
        serde_json::from_str::<String>(&field("updated_by")).expect("quoted updated_by"),
        INJECTED_PRINCIPAL
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.7/MEM-R024/I-000056: records.update and records.delete run the fresh-effect
/// gate on the persisted row — a record inside a fenced context, or any record
/// under a fenced subject, refuses `SUBJECT_FENCED`/terminal with no mutation,
/// no receipt and no journal intent. A sibling placement stays writable, a
/// missing subject fails closed like records.promote, and an authorized same-key
/// replay still returns the stored receipt once it has committed.
#[tokio::test]
async fn update_and_delete_refuse_on_fenced_placement() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["records_write"]).await;
    let adapter = MemoryAdapter::new(true);
    for (record_id, visibility, context) in [
        ("rec_fenced", "context", Some("c1")),
        ("rec_sibling", "shared", None),
    ] {
        sqlx::query(
            "INSERT INTO memory_records \
             (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
              scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
              revision, created_at, updated_at) \
             VALUES (?, ?, ?, 'fact', '{\"text\":\"a live record\"}', ?, ?, \
                     '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                       \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                     NULL, NULL, NULL, 1, ?, ?)",
        )
        .bind(record_id)
        .bind(SPACE)
        .bind(SUBJECT)
        .bind(visibility)
        .bind(context)
        .bind(NOW)
        .bind(NOW)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed record");
    }
    sqlx::query(
        "UPDATE memory_subjects SET fenced_contexts_json = '[\"c1\"]' \
         WHERE space_id = ? AND subject_id = ?",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("fence context");

    let update = |key: &str, record: &str| {
        json!({
            "space_id": SPACE,
            "record_id": record,
            "expected_revision": 1,
            "idempotency_key": key,
            "content": { "text": "a fenced overwrite" }
        })
    };
    let delete = |key: &str, record: &str| {
        json!({
            "space_id": SPACE,
            "record_id": record,
            "expected_revision": 1,
            "idempotency_key": key
        })
    };

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for result in [
        adapter
            .update_record(
                &mut tx,
                &principal(PRINCIPAL),
                update("upd-c1", "rec_fenced"),
            )
            .await,
        adapter
            .delete_record(
                &mut tx,
                &principal(PRINCIPAL),
                delete("del-c1", "rec_fenced"),
            )
            .await,
    ] {
        let refusal = reject(&result);
        assert_eq!(refusal.code, SpokeRejectCode::SubjectFenced);
        assert_eq!(retry_class(refusal), "terminal");
        assert_eq!(
            refusal
                .details
                .as_ref()
                .and_then(|details| details.get("scope"))
                .and_then(Value::as_str),
            Some("context")
        );
    }
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    assert_eq!(harness.count(&mut tx, "memory_journal").await, 0);
    let row = sqlx::query!(
        "SELECT revision, content_json, tombstone_json FROM memory_records \
         WHERE space_id = ? AND record_id = 'rec_fenced'",
        SPACE,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("read fenced record");
    assert_eq!(row.revision, 1);
    assert_eq!(row.content_json, r#"{"text":"a live record"}"#);
    assert_eq!(row.tombstone_json.as_deref(), None);

    let sibling = adapter
        .update_record(
            &mut tx,
            &principal(PRINCIPAL),
            update("upd-sib", "rec_sibling"),
        )
        .await;
    assert!(matches!(
        sibling,
        SpokeResult::Ok(MemoryStage::JournalPending { .. })
    ));
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    sqlx::query(
        "UPDATE memory_subjects SET status = 'fenced' \
         WHERE space_id = ? AND subject_id = ?",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("fence subject");
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for result in [
        adapter
            .update_record(
                &mut tx,
                &principal(PRINCIPAL),
                update("upd-f", "rec_sibling"),
            )
            .await,
        adapter
            .delete_record(
                &mut tx,
                &principal(PRINCIPAL),
                delete("del-f", "rec_sibling"),
            )
            .await,
    ] {
        let refusal = reject(&result);
        assert_eq!(refusal.code, SpokeRejectCode::SubjectFenced);
        assert_eq!(retry_class(refusal), "terminal");
    }
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    assert_eq!(harness.count(&mut tx, "memory_journal").await, 0);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    sqlx::query(
        "UPDATE memory_subjects SET status = 'active' \
         WHERE space_id = ? AND subject_id = ?",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("unfence subject");
    sqlx::query("DELETE FROM memory_subjects WHERE space_id = ? AND subject_id = ?")
        .bind(SPACE)
        .bind(SUBJECT)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("remove subject");
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for result in [
        adapter
            .update_record(
                &mut tx,
                &principal(PRINCIPAL),
                update("upd-m", "rec_sibling"),
            )
            .await,
        adapter
            .delete_record(
                &mut tx,
                &principal(PRINCIPAL),
                delete("del-m", "rec_sibling"),
            )
            .await,
    ] {
        let refusal = reject(&result);
        assert_eq!(refusal.code, SpokeRejectCode::NotFound);
        assert_eq!(retry_class(refusal), "terminal");
    }
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 0);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.19/I-000059: deleting an already-tombstoned record under a fresh
/// idempotency key is `INVALID_STATUS_TRANSITION`/terminal — the tombstone,
/// revision and receipt/journal state are untouched — while the original key
/// still replays its committed outcome even after the record's context is
/// fenced (I-000056).
#[tokio::test]
async fn delete_of_tombstoned_rejects_and_the_key_still_replays() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["records_write"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    seed_record(&mut tx, "rec_1", "a record to delete", NOW).await;
    let delete = json!({
        "space_id": SPACE,
        "record_id": "rec_1",
        "expected_revision": 1,
        "idempotency_key": "del-1"
    });
    let stage = adapter
        .delete_record(&mut tx, &principal(PRINCIPAL), delete.clone())
        .await;
    let receipt_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected a journal pending stage, got {other:?}"),
    };
    tx.commit().await.expect("commit");
    drop(lease_of_tx);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let targets = harness.targets(&mut tx, &receipt_id).await;
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
    assert!(harness.publish(&targets).await, "publication must confirm");
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let settled = adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &receipt_id)
        .await;
    assert!(matches!(settled, SpokeResult::Ok(_)), "settle: {settled:?}");
    tx.commit().await.expect("commit settle");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let repeat = adapter
        .delete_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "record_id": "rec_1",
                "expected_revision": 2,
                "idempotency_key": "del-1-repeat"
            }),
        )
        .await;
    let refusal = reject(&repeat);
    assert_eq!(refusal.code, SpokeRejectCode::InvalidStatusTransition);
    assert_eq!(retry_class(refusal), "terminal");
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    assert_eq!(harness.count(&mut tx, "memory_journal").await, 1);
    let (revision, tombstone) = sqlx::query_as::<_, (i64, String)>(
        "SELECT revision, tombstone_json FROM memory_records WHERE record_id = 'rec_1'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("record");
    assert_eq!(revision, 2);
    let tombstone: Value = serde_json::from_str(&tombstone).expect("tombstone json");
    assert!(tombstone.get("deleted_at").is_some());
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    sqlx::query(
        "UPDATE memory_subjects SET status = 'fenced' \
         WHERE space_id = ? AND subject_id = ?",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("fence subject");
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let replay = ready(
        adapter
            .delete_record(&mut tx, &principal(PRINCIPAL), delete)
            .await,
    );
    assert_eq!(replay["status"], "committed");
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.13/C-102 parity/I-000050: an existing by-id row the principal's grants do
/// not cover answers the same terminal `NOT_FOUND` as an id the store never
/// held — for both the candidate and the record arm — while a request-derived
/// operation still reports `NOT_AUTHORIZED`.
#[tokio::test]
async fn uncovered_by_id_rows_read_as_not_found() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["capture", "records_write"])
        .await;
    harness.seed_grant(STRANGER, &["records_read"]).await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let before = adapter
        .update_record(
            &mut tx,
            &principal(STRANGER),
            json!({
                "space_id": SPACE,
                "record_id": "rec_held",
                "expected_revision": 1,
                "idempotency_key": "upd-held-before",
                "content": { "text": "x" }
            }),
        )
        .await;
    let absent_reject = reject(&before);
    assert_eq!(absent_reject.code, SpokeRejectCode::NotFound);
    let absent_envelope = (
        absent_reject.code,
        absent_reject.message.clone(),
        absent_reject.details.clone(),
    );
    seed_record(&mut tx, "rec_held", "a held record", NOW).await;
    let captured = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a held candidate" },
                    "idempotency_key": "cap-held"
                }),
            )
            .await,
    );
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    tx.commit().await.expect("commit seeds");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for result in [
        adapter
            .dismiss_candidate(
                &mut tx,
                &principal(STRANGER),
                json!({
                    "space_id": SPACE,
                    "candidate_id": "cand_absent",
                    "expected_revision": 1,
                    "idempotency_key": "dis-absent"
                }),
            )
            .await,
        adapter
            .dismiss_candidate(
                &mut tx,
                &principal(STRANGER),
                json!({
                    "space_id": SPACE,
                    "candidate_id": candidate_id,
                    "expected_revision": 1,
                    "idempotency_key": "dis-held"
                }),
            )
            .await,
        adapter
            .update_record(
                &mut tx,
                &principal(STRANGER),
                json!({
                    "space_id": SPACE,
                    "record_id": "rec_absent",
                    "expected_revision": 1,
                    "idempotency_key": "upd-absent",
                    "content": { "text": "x" }
                }),
            )
            .await,
        adapter
            .update_record(
                &mut tx,
                &principal(STRANGER),
                json!({
                    "space_id": SPACE,
                    "record_id": "rec_held",
                    "expected_revision": 1,
                    "idempotency_key": "upd-held",
                    "content": { "text": "x" }
                }),
            )
            .await,
        adapter
            .promote_record(
                &mut tx,
                &principal(STRANGER),
                json!({
                    "space_id": SPACE,
                    "record_id": "rec_held",
                    "expected_revision": 1,
                    "target_scope": { "visibility": "context", "context_id": "c9" },
                    "idempotency_key": "pro-held"
                }),
            )
            .await,
        adapter
            .delete_record(
                &mut tx,
                &principal(STRANGER),
                json!({
                    "space_id": SPACE,
                    "record_id": "rec_held",
                    "expected_revision": 1,
                    "idempotency_key": "del-held"
                }),
            )
            .await,
    ] {
        let refusal = reject(&result);
        assert_eq!(refusal.code, SpokeRejectCode::NotFound);
        assert_eq!(retry_class(refusal), "terminal");
    }
    let created = adapter
        .create_record(
            &mut tx,
            &principal(STRANGER),
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "kind": "fact",
                "scope": { "visibility": "shared" },
                "content": { "text": "a stranger write" },
                "idempotency_key": "cre-stranger"
            }),
        )
        .await;
    let refusal = reject(&created);
    assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(retry_class(refusal), "terminal");
    let after = adapter
        .update_record(
            &mut tx,
            &principal(STRANGER),
            json!({
                "space_id": SPACE,
                "record_id": "rec_held",
                "expected_revision": 1,
                "idempotency_key": "upd-held-after",
                "content": { "text": "x" }
            }),
        )
        .await;
    let covered_reject = reject(&after);
    assert_eq!(
        (
            covered_reject.code,
            covered_reject.message.clone(),
            covered_reject.details.clone(),
        ),
        absent_envelope,
        "an uncovered record must be indistinguishable from a missing one",
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    for (grant_id, shared_access, contexts) in [
        ("grt_split_shared", 1, "[\"c1\"]"),
        ("grt_split_c9", 0, "[\"c9\"]"),
    ] {
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, '[\"promote\",\"records_write\"]', ?, ?, NULL, NULL, 1, ?)",
        )
        .bind(grant_id)
        .bind(SPACE)
        .bind(STRANGER)
        .bind(contexts)
        .bind(shared_access)
        .bind(NOW)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed split grant");
    }
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for (record_id, key) in [
        ("rec_held", "pro-held-split"),
        ("rec_absent", "pro-absent-split"),
    ] {
        let result = adapter
            .promote_record(
                &mut tx,
                &principal(STRANGER),
                json!({
                    "space_id": SPACE,
                    "record_id": record_id,
                    "expected_revision": 1,
                    "target_scope": { "visibility": "context", "context_id": "c9" },
                    "idempotency_key": key
                }),
            )
            .await;
        let refusal = reject(&result);
        assert_eq!(
            refusal.code,
            SpokeRejectCode::NotFound,
            "record {record_id}"
        );
        assert_eq!(retry_class(refusal), "terminal");
        assert_eq!(refusal.message, format!("record {record_id} not found"));
    }
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// I-000053/I-000054: a request `filter: null` stages as absent and a selection
/// that omits `include_shared` survives generate → caller commit → complete →
/// caller commit → list; a row whose stored `filter_json` is the literal 'null'
/// also reads back without a filter.
#[tokio::test]
async fn null_filter_and_omitted_include_shared_survive_reflections() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["reflect"]).await;
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_ctx', ?, ?, 'fact', '{\"text\":\"a live basis record\"}', 'context', 'c1', \
                 '{\"source_context_ids\":[\"c1\"],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, NULL, 1, ?, ?)",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .bind(NOW)
    .bind(NOW)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed record");
    sqlx::query(
        "INSERT INTO memory_profiles \
         (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, \
          updated_at) VALUES (?, ?, 'personality', ?, 'adapter', 1, ?, ?)",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .bind(r#"{"body":"a real personality","format":"markdown"}"#)
    .bind(NOW)
    .bind(NOW)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed profile");
    let adapter = MemoryAdapter::new(true);
    let selection = json!({
        "mode": "selected_contexts",
        "context_ids": ["c1"]
    });

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let state = ready(
        adapter
            .get_reflection_state(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": selection, "filter": null }),
            )
            .await,
    );
    let digest = state["state_digest"].as_str().expect("digest").to_string();
    let staged = adapter
        .generate_reflection(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "subject_id": SUBJECT,
                    "selection": selection, "filter": null,
                    "expected_state_digest": digest,
                    "idempotency_key": "gen-null" }),
        )
        .await;
    let work = match staged {
        SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => work,
        other => panic!("expected a reflection pending stage, got {other:?}"),
    };
    tx.commit().await.expect("commit lease");
    drop(lease_of_tx);
    let mut lease_of_tx2 = harness.lease().await;
    let mut tx2 = lease_of_tx2
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let completed = adapter.complete_reflection(&mut tx2, work.compose()).await;
    let body = match completed {
        SpokeResult::Ok(body) => body,
        SpokeResult::Reject(reject) => panic!("completion rejected: {reject:?}"),
    };
    tx2.commit().await.expect("commit completion");
    drop(lease_of_tx2);
    let reflection_id = body["result"]["reflection_id"]
        .as_str()
        .expect("reflection id")
        .to_string();

    let stored_filter: Option<String> =
        sqlx::query_scalar("SELECT filter_json FROM memory_reflections WHERE reflection_id = ?")
            .bind(&reflection_id)
            .fetch_one(
                &mut *harness
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("stored filter");
    assert_eq!(stored_filter.as_deref(), None);

    sqlx::query("UPDATE memory_reflections SET filter_json = 'null' WHERE reflection_id = ?")
        .bind(&reflection_id)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("null filter fixture");

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let listed = ready(
        adapter
            .list_reflections(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT }),
            )
            .await,
    );
    let reflections = listed["reflections"].as_array().expect("reflections");
    assert_eq!(reflections.len(), 1);
    assert_eq!(reflections[0]["reflection_id"], reflection_id);
    assert!(reflections[0].get("filter").is_none());
    assert_eq!(reflections[0]["stale"], false);
    let state = ready(
        adapter
            .get_reflection_state(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": selection, "filter": null }),
            )
            .await,
    );
    assert_eq!(state["last_reflection_id"], reflection_id);
    assert_eq!(state["stale"], false);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// I-000055: a served operation that accepts the `cognition_filter` member in
/// its pinned shape refuses raw presence — including a literal `null` — with
/// `INVALID_INPUT`/`terminal` and `details.field = "cognition_filter"`, before
/// typed decoding erases it and before any repository access. A family this
/// build does not serve still refuses first.
#[tokio::test]
async fn cognition_filter_presence_rejects_at_every_pinned_boundary() {
    let harness = Harness::open().await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let check = |label: &str, result: SpokeResult<MemoryStage>| {
        let refusal = reject(&result);
        assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{label}");
        assert_eq!(retry_class(refusal), "terminal", "{label}");
        assert_eq!(
            refusal.details.as_ref().expect("details")["field"],
            json!("cognition_filter"),
            "{label}"
        );
    };

    check(
        "memory.records.list",
        adapter
            .list_records(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": "sp_absent", "subject_id": SUBJECT,
                        "cognition_filter": {} }),
            )
            .await,
    );
    check(
        "memory.records.list (null)",
        adapter
            .list_records(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": "sp_absent", "subject_id": SUBJECT,
                        "cognition_filter": null }),
            )
            .await,
    );
    check(
        "memory.recall",
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": "sp_absent", "subject_id": SUBJECT,
                        "cognition_filter": { "kinds": ["belief"] } }),
            )
            .await,
    );
    check(
        "memory.reflections.state",
        adapter
            .get_reflection_state(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": "sp_absent", "subject_id": SUBJECT,
                        "cognition_filter": null }),
            )
            .await,
    );
    check(
        "memory.reflections.list",
        adapter
            .list_reflections(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": "sp_absent", "subject_id": SUBJECT,
                        "cognition_filter": { "q_min": 0.5 } }),
            )
            .await,
    );
    check(
        "memory.reflections.generate",
        adapter
            .generate_reflection(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": "sp_absent", "subject_id": SUBJECT,
                        "cognition_filter": null }),
            )
            .await,
    );

    let disabled = MemoryAdapter::new(false);
    let state = disabled
        .get_reflection_state(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": "sp_absent", "subject_id": SUBJECT,
                    "cognition_filter": null }),
        )
        .await;
    let refusal = reject(&state);
    assert_eq!(refusal.code, SpokeRejectCode::CapabilityPortMissing);
    assert_eq!(
        refusal.details.as_ref().expect("details")["op"],
        "memory.reflections.state"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// I-000061: the recall byte budget charges the serialized `Content` object,
/// so `cognition` alone changes the page cut. The deferred record is reached
/// by the next cursor, and a first-candidate overflow is returned whole.
#[tokio::test]
async fn recall_byte_budget_charges_content_cognition() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["recall"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let reference =
        |id: &str| json!({ "kind": "knowledge_entry", "id": id, "namespace": "mindcore" });
    let belief = json!({
        "kind": "belief",
        "order": 0,
        "record_id": "cog_padded",
        "holder": reference("ke_wren"),
        "target": {
            "carrier": reference("ke_carrier"),
            "target_id": "prop_padded_for_the_budget_cut",
            "kind": "proposition",
        },
        "assessor": reference("ke_wren"),
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [reference("mem_hearsay")],
        },
        "assessment_context": { "context_id": "ctx_budget" },
        "effective_at": "2026-11-20T08:00:00Z",
        "assessed_at": "2026-11-20T08:05:00Z",
        "view": "recorded_at",
        "q": {
            "value": 0.4,
            "assertion": "belief_attribution",
            "method": "single_self_report",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    });
    let content = json!({ "text": "a", "cognition": [belief] });
    let cognition_bytes = content.to_string().len() - json!({ "text": "a" }).to_string().len();
    assert!(
        cognition_bytes > 128,
        "the cognition member must outweigh the budget"
    );
    seed_record(&mut tx, "rec_plain", "a", "2026-11-20T09:00:03.000Z").await;
    seed_record_content(&mut tx, "rec_cog", content, "2026-11-20T09:00:02.000Z").await;
    seed_record(&mut tx, "rec_small", "b", "2026-11-20T09:00:01.000Z").await;

    let page = async |cursor: Option<&str>, tx: &mut Transaction<'_, Sqlite>| {
        let mut request = json!({
            "space_id": SPACE,
            "subject_id": SUBJECT,
            "selection": { "mode": "subject_all" },
            "budget": { "max_items": 4, "max_bytes": 48 },
        });
        if let Some(cursor) = cursor {
            request["cursor"] = json!(cursor);
        }
        ready(adapter.recall(tx, &principal(PRINCIPAL), request).await)
    };

    let first = page(None, &mut tx).await;
    let records = first["records"].as_array().expect("records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["record_id"], "rec_plain");
    assert_eq!(first["truncated"], true);
    assert_eq!(first["overflow_record_id"], "rec_cog");
    let cursor = first["next_cursor"].as_str().expect("next cursor");

    let second = page(Some(cursor), &mut tx).await;
    let records = second["records"].as_array().expect("records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["record_id"], "rec_cog");
    assert_eq!(second["truncated"], true);
    let cursor = second["next_cursor"].as_str().expect("next cursor");

    let third = page(Some(cursor), &mut tx).await;
    let records = third["records"].as_array().expect("records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["record_id"], "rec_small");
    assert_eq!(third["truncated"], false);
    assert_eq!(third["next_cursor"], Value::Null);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// The exact refusal every guarded read leaves while the subject has an
/// unsettled intent: the closed vocabulary's `INTERNAL_ERROR` carrying only
/// `reason`/`subject_id` beyond the universal `retry_class`.
fn assert_unreconciled(op: &str, result: &SpokeResult<MemoryStage>, subject_id: &str) {
    let refusal = reject(result);
    assert_eq!(
        refusal.code,
        SpokeRejectCode::InternalError,
        "{op} must refuse the withheld read"
    );
    assert_eq!(retry_class(refusal), "terminal", "{op}");
    let details = refusal.details.as_ref().expect("details");
    assert_eq!(details["reason"], json!("UNRECONCILED"), "{op}");
    assert_eq!(details["subject_id"], json!(subject_id), "{op}");
    for key in details.keys() {
        assert!(
            matches!(key.as_str(), "retry_class" | "reason" | "subject_id"),
            "{op} leaks {key} beyond the withhold details"
        );
    }
}

/// One authorized call for each read the withheld rule guards. The request
/// shapes are the smallest valid envelopes; coverage is seeded per test.
async fn guarded_reads(
    adapter: &MemoryAdapter,
    tx: &mut Transaction<'_, Sqlite>,
    space: &str,
    subject: &str,
    candidate_id: &str,
) -> Vec<(&'static str, SpokeResult<MemoryStage>)> {
    let principal = principal(PRINCIPAL);
    vec![
        (
            "memory.records.get",
            adapter
                .get_record(
                    tx,
                    &principal,
                    json!({ "space_id": space, "record_id": "rec_held" }),
                )
                .await,
        ),
        (
            "memory.records.list",
            adapter
                .list_records(
                    tx,
                    &principal,
                    json!({ "space_id": space, "subject_id": subject,
                            "selection": { "mode": "subject_all" } }),
                )
                .await,
        ),
        (
            "memory.recall",
            adapter
                .recall(
                    tx,
                    &principal,
                    json!({ "space_id": space, "subject_id": subject,
                            "selection": { "mode": "subject_all" },
                            "budget": { "max_items": 4 } }),
                )
                .await,
        ),
        (
            "memory.candidates.get",
            adapter
                .get_candidate(
                    tx,
                    &principal,
                    json!({ "space_id": space, "candidate_id": candidate_id }),
                )
                .await,
        ),
        (
            "memory.candidates.list",
            adapter
                .list_candidates(
                    tx,
                    &principal,
                    json!({ "space_id": space, "subject_id": subject }),
                )
                .await,
        ),
        (
            "memory.profile.get",
            adapter
                .get_profile(
                    tx,
                    &principal,
                    json!({ "space_id": space, "subject_id": subject,
                            "profile_kinds": ["personality"] }),
                )
                .await,
        ),
        (
            "memory.reflections.state",
            adapter
                .get_reflection_state(
                    tx,
                    &principal,
                    json!({ "space_id": space, "subject_id": subject,
                            "selection": { "mode": "subject_all" } }),
                )
                .await,
        ),
        (
            "memory.reflections.list",
            adapter
                .list_reflections(
                    tx,
                    &principal,
                    json!({ "space_id": space, "subject_id": subject }),
                )
                .await,
        ),
    ]
}

/// §5.2/D-10: every guarded content read refuses `UNRECONCILED` while the
/// subject carries an unsettled intent — `pending`, `deferred` or
/// `quarantined` — and serves again once it settles. An unsettled intent for
/// another subject or space never withholds this subject's reads.
#[tokio::test]
async fn unsettled_intent_withholds_guarded_reads() {
    let harness = Harness::open().await;
    harness
        .seed_grant(
            PRINCIPAL,
            &["capture", "review", "records_read", "recall", "reflect"],
        )
        .await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    seed_record(&mut tx, "rec_held", "a withheld record", NOW).await;
    let captured = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a withheld candidate" },
                    "idempotency_key": "cap-withheld"
                }),
            )
            .await,
    );
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    tx.commit().await.expect("commit seeds");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for (op, result) in guarded_reads(&adapter, &mut tx, SPACE, SUBJECT, &candidate_id).await {
        assert!(
            matches!(result, SpokeResult::Ok(_)),
            "{op} must serve before any unsettled intent, got {result:?}"
        );
    }
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    for (index, state) in ["pending", "deferred", "quarantined"].iter().enumerate() {
        harness
            .seed_intent(&format!("rct_withheld_{index}"), SPACE, SUBJECT, state)
            .await;
        let mut lease_of_tx = harness.lease().await;
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        for (op, result) in guarded_reads(&adapter, &mut tx, SPACE, SUBJECT, &candidate_id).await {
            assert_unreconciled(op, &result, SUBJECT);
        }
        tx.rollback().await.expect("rollback");
        drop(lease_of_tx);
        sqlx::query("UPDATE memory_journal SET state = 'applied' WHERE receipt_id = ?")
            .bind(format!("rct_withheld_{index}"))
            .execute(
                &mut *harness
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("apply intent");
    }

    harness
        .seed_intent("rct_other_subject", SPACE, "s_2", "pending")
        .await;
    harness
        .seed_intent("rct_other_space", "sp_2", SUBJECT, "pending")
        .await;
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for (op, result) in guarded_reads(&adapter, &mut tx, SPACE, SUBJECT, &candidate_id).await {
        assert!(
            matches!(result, SpokeResult::Ok(_)),
            "{op} must ignore an intent for another subject or space, got {result:?}"
        );
    }
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    harness
        .seed_intent("rct_reopened", SPACE, SUBJECT, "pending")
        .await;
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for (op, result) in guarded_reads(&adapter, &mut tx, SPACE, SUBJECT, &candidate_id).await {
        assert_unreconciled(op, &result, SUBJECT);
    }
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// An unsettled intent whose `targets_json` cannot decode still withholds:
/// admission probes existence, so every guarded by-ID read answers the
/// terminal `UNRECONCILED` rather than a retryable storage failure — and the
/// refusal precedes any content selection or projection.
#[tokio::test]
async fn corrupt_unsettled_payload_still_refuses_unreconciled() {
    let harness = Harness::open().await;
    harness
        .seed_grant(
            PRINCIPAL,
            &["capture", "review", "records_read", "recall", "reflect"],
        )
        .await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    seed_record(&mut tx, "rec_held", "a withheld record", NOW).await;
    let captured = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a withheld candidate" },
                    "idempotency_key": "cap-corrupt"
                }),
            )
            .await,
    );
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    tx.commit().await.expect("commit seeds");
    drop(lease_of_tx);

    harness
        .seed_intent("rct_corrupt", SPACE, SUBJECT, "pending")
        .await;
    sqlx::query(
        "UPDATE memory_journal SET targets_json = '{\"not\":\"array\"}' \
                 WHERE receipt_id = 'rct_corrupt'",
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("corrupt targets");

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for (op, result) in guarded_reads(&adapter, &mut tx, SPACE, SUBJECT, &candidate_id).await {
        assert_unreconciled(op, &result, SUBJECT);
    }
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §5.2/D-10 (F-001): a by-ID record read whose stored `content_json` cannot
/// decode still answers the terminal `UNRECONCILED` while an intent is
/// unsettled — the withhold probe precedes content selection. Once the intent
/// settles the same read decodes the row and surfaces a retryable storage
/// failure, proving the payload would have been decoded had it been reached.
#[tokio::test]
async fn corrupt_record_content_still_refuses_unreconciled() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["records_read"]).await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    seed_record(&mut tx, "rec_corrupt", "a withheld record", NOW).await;
    tx.commit().await.expect("commit seeds");
    drop(lease_of_tx);

    sqlx::query(
        "UPDATE memory_records SET content_json = 'not json' \
                 WHERE record_id = 'rec_corrupt'",
    )
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("corrupt content");
    harness
        .seed_intent("rct_corrupt_rec", SPACE, SUBJECT, "pending")
        .await;

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let result = adapter
        .get_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "record_id": "rec_corrupt" }),
        )
        .await;
    assert_unreconciled("memory.records.get", &result, SUBJECT);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    sqlx::query("UPDATE memory_journal SET state = 'applied' WHERE receipt_id = 'rct_corrupt_rec'")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("apply intent");
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let result = adapter
        .get_record(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "record_id": "rec_corrupt" }),
        )
        .await;
    let refusal = reject(&result);
    assert_eq!(
        refusal.code,
        SpokeRejectCode::InternalError,
        "memory.records.get must surface the undecodable row"
    );
    assert_eq!(retry_class(refusal), "retryable");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §5.2/D-10 (F-001): a by-ID candidate read whose stored `content_json`
/// cannot decode still answers the terminal `UNRECONCILED` while an intent is
/// unsettled — the withhold probe precedes content selection. Once the intent
/// settles the same read decodes the row and surfaces a retryable storage
/// failure, proving the payload would have been decoded had it been reached.
#[tokio::test]
async fn corrupt_candidate_content_still_refuses_unreconciled() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture", "review"]).await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let captured = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a withheld candidate" },
                    "idempotency_key": "cap-corrupt-content"
                }),
            )
            .await,
    );
    let candidate_id = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    tx.commit().await.expect("commit seeds");
    drop(lease_of_tx);

    sqlx::query("UPDATE memory_candidates SET content_json = 'not json' WHERE candidate_id = ?")
        .bind(candidate_id.as_str())
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("corrupt content");
    harness
        .seed_intent("rct_corrupt_cnd", SPACE, SUBJECT, "pending")
        .await;

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let result = adapter
        .get_candidate(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "candidate_id": candidate_id }),
        )
        .await;
    assert_unreconciled("memory.candidates.get", &result, SUBJECT);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    sqlx::query("UPDATE memory_journal SET state = 'applied' WHERE receipt_id = 'rct_corrupt_cnd'")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("apply intent");
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let result = adapter
        .get_candidate(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "candidate_id": candidate_id }),
        )
        .await;
    let refusal = reject(&result);
    assert_eq!(
        refusal.code,
        SpokeRejectCode::InternalError,
        "memory.candidates.get must surface the undecodable row"
    );
    assert_eq!(retry_class(refusal), "retryable");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// I-000050 wins over withholding: a nonexistent id, an uncovered row and a
/// tombstone under a non-admin read all answer the same `NOT_FOUND` without
/// `subject_id` — the journal is never probed for them.
#[tokio::test]
async fn concealment_and_authorization_precede_the_withhold_probe() {
    let harness = Harness::open().await;
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_ctx', ?, NULL, ?, ?, '[\"c_other\"]', 1, NULL, NULL, 1, ?)",
    )
    .bind(SPACE)
    .bind(PRINCIPAL)
    .bind(serde_json::to_string(&["records_read"]).expect("capabilities"))
    .bind(NOW)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed grant");
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_cap', ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(SPACE)
    .bind(PRINCIPAL)
    .bind(serde_json::to_string(&["capture"]).expect("capabilities"))
    .bind(NOW)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed capture grant");
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_private', ?, ?, 'fact', '{\"text\":\"private\"}', 'context', 'c_private', \
                 '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, NULL, 1, ?, ?)",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *tx)
    .await
    .expect("seed private record");
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_gone', ?, ?, 'fact', '{\"text\":\"\"}', 'shared', NULL, \
                 '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"adapter\",\
                   \"captured_at\":\"2026-11-20T09:20:01.123Z\"}', \
                 NULL, NULL, '{\"deleted_at\":\"2026-11-20T09:30:00.000Z\",\"deleted_by\":\"p_admin\"}', 2, ?, ?)",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *tx)
    .await
    .expect("seed tombstone");
    let captured = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "context", "context_id": "c_private" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a private candidate" },
                    "idempotency_key": "cap-private"
                }),
            )
            .await,
    );
    let private_candidate = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    tx.commit().await.expect("commit seeds");
    drop(lease_of_tx);

    harness
        .seed_intent("rct_pending", SPACE, SUBJECT, "pending")
        .await;
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for (label, result) in [
        (
            "absent record id",
            adapter
                .get_record(
                    &mut tx,
                    &principal(PRINCIPAL),
                    json!({ "space_id": SPACE, "record_id": "rec_absent" }),
                )
                .await,
        ),
        (
            "uncovered record",
            adapter
                .get_record(
                    &mut tx,
                    &principal(PRINCIPAL),
                    json!({ "space_id": SPACE, "record_id": "rec_private" }),
                )
                .await,
        ),
        (
            "non-admin tombstone",
            adapter
                .get_record(
                    &mut tx,
                    &principal(PRINCIPAL),
                    json!({ "space_id": SPACE, "record_id": "rec_gone" }),
                )
                .await,
        ),
        (
            "absent candidate id",
            adapter
                .get_candidate(
                    &mut tx,
                    &principal(PRINCIPAL),
                    json!({ "space_id": SPACE, "candidate_id": "cnd_absent" }),
                )
                .await,
        ),
        (
            "uncovered candidate",
            adapter
                .get_candidate(
                    &mut tx,
                    &principal(PRINCIPAL),
                    json!({ "space_id": SPACE, "candidate_id": private_candidate }),
                )
                .await,
        ),
    ] {
        let refusal = reject(&result);
        assert_eq!(refusal.code, SpokeRejectCode::NotFound, "{label}");
        assert_eq!(retry_class(refusal), "terminal", "{label}");
        assert!(
            refusal
                .details
                .as_ref()
                .and_then(|details| details.get("subject_id"))
                .is_none(),
            "{label} must not name a subject"
        );
    }

    let records = adapter
        .list_records(
            &mut tx,
            &principal("p_nothing"),
            json!({ "space_id": SPACE, "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" } }),
        )
        .await;
    let refusal = reject(&records);
    assert_admission_refusal(
        refusal,
        "a caller with no grant is refused before any existence check",
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// `memory.receipts.get` is never withheld: a pending intent for the same
/// subject leaves every receipt's own answer — `OUTCOME_UNCERTAIN` while the
/// receipt itself is pending, the committed or failed envelope once settled.
#[tokio::test]
async fn receipts_poll_serves_regardless_of_unsettled_intents() {
    let harness = Harness::open().await;
    harness
        .seed_grant(PRINCIPAL, &["capture", "records_read"])
        .await;
    harness.seed_grant(STRANGER, &["records_read"]).await;
    harness
        .seed_receipt("rct_mine_pending", PRINCIPAL, "pending")
        .await;
    harness
        .seed_receipt("rct_mine_failed", PRINCIPAL, "failed")
        .await;
    harness
        .seed_receipt("rct_theirs", STRANGER, "committed")
        .await;
    harness
        .seed_intent("rct_intent", SPACE, SUBJECT, "pending")
        .await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let committed_body = ready(
        adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a captured note" },
                    "idempotency_key": "cap-receipt"
                }),
            )
            .await,
    );
    tx.commit().await.expect("commit capture");
    drop(lease_of_tx);
    let committed_receipt = committed_body["receipt_id"]
        .as_str()
        .expect("receipt id")
        .to_string();

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let pending = adapter
        .get_receipt(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "receipt_id": "rct_mine_pending" }),
        )
        .await;
    let refusal = reject(&pending);
    assert_eq!(refusal.code, SpokeRejectCode::OutcomeUncertain);
    assert_eq!(retry_class(refusal), "uncertain");

    let committed = ready(
        adapter
            .get_receipt(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "receipt_id": committed_receipt }),
            )
            .await,
    );
    assert_eq!(committed["receipt"]["status"], "committed");
    assert_eq!(
        committed["receipt"]["result"], committed_body["result"],
        "committed poll must serve the recorded result"
    );

    let failed = ready(
        adapter
            .get_receipt(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "receipt_id": "rct_mine_failed" }),
            )
            .await,
    );
    assert_eq!(failed["receipt"]["status"], "failed");
    assert_eq!(
        failed["receipt"]["error"],
        json!({
            "code": "INTERNAL_ERROR",
            "message": "a recorded failure",
            "details": {"retry_class": "terminal"},
            "extensions": {},
        }),
        "failed poll must serve the recorded error envelope"
    );

    let theirs = adapter
        .get_receipt(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "receipt_id": "rct_theirs" }),
        )
        .await;
    let refusal = reject(&theirs);
    assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(retry_class(refusal), "terminal");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// Mind admission (one served surface serves many Minds): admission runs before any existence
/// check, so an unknown Mind, an ungranted one and a frozen one the caller holds no grant in
/// answer one byte-equal `NOT_AUTHORIZED` with no details — before any coverage check and before
/// the code could report whether the Mind exists. A granted caller in the frozen Mind is still
/// served a read, because reads are not freeze-gated.
#[tokio::test]
async fn unknown_ungranted_and_frozen_minds_answer_one_refusal() {
    let harness = Harness::open().await;
    let adapter = MemoryAdapter::new(true);
    for (space, status) in [("sp_ungranted", "active"), ("sp_frozen", "frozen")] {
        sqlx::query(
            "INSERT INTO memory_spaces \
             (space_id, display_name, authority_host_id, authority_generation, status, \
              revision, created_at) \
             VALUES (?, NULL, 'host_1', 1, ?, 1, ?)",
        )
        .bind(space)
        .bind(status)
        .bind(NOW)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed space");
    }

    let mut envelopes: Vec<(String, serde_json::Value)> = Vec::new();
    for space in ["sp_absent", "sp_ungranted", "sp_frozen"] {
        let mut lease_of_tx = harness.lease().await;
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        for (op, result) in guarded_reads(&adapter, &mut tx, space, SUBJECT, "cnd_any").await {
            let refusal = reject(&result);
            assert_eq!(
                refusal.code,
                SpokeRejectCode::NotAuthorized,
                "{op} in {space} answers the admission refusal"
            );
            assert!(
                refusal.details.is_none(),
                "{op} in {space} carries no details: {refusal:?}"
            );
            envelopes.push((
                format!("{op} in {space}"),
                serde_json::json!(refusal.message),
            ));
        }
        let receipts = adapter
            .get_receipt(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": space, "receipt_id": "rct_any" }),
            )
            .await;
        let refusal = reject(&receipts);
        assert_eq!(
            refusal.code,
            SpokeRejectCode::NotAuthorized,
            "receipts in {space}"
        );
        assert!(
            refusal.details.is_none(),
            "receipts in {space} carries no details: {refusal:?}"
        );
        envelopes.push((
            format!("receipts in {space}"),
            serde_json::json!(refusal.message),
        ));
        let subjects_get = adapter
            .get_subject(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": space, "subject_id": SUBJECT }),
            )
            .await;
        let refusal = reject(&subjects_get);
        assert_eq!(
            refusal.code,
            SpokeRejectCode::NotAuthorized,
            "subjects.get in {space}"
        );
        assert!(
            refusal.details.is_none(),
            "subjects.get in {space} carries no details: {refusal:?}"
        );
        envelopes.push((
            format!("subjects.get in {space}"),
            serde_json::json!(refusal.message),
        ));
        let grants_list = adapter
            .list_grants(&mut tx, &principal(PRINCIPAL), json!({ "space_id": space }))
            .await;
        let refusal = reject(&grants_list);
        assert_eq!(
            refusal.code,
            SpokeRejectCode::NotAuthorized,
            "grants.list in {space}"
        );
        assert!(
            refusal.details.is_none(),
            "grants.list in {space} carries no details: {refusal:?}"
        );
        envelopes.push((
            format!("grants.list in {space}"),
            serde_json::json!(refusal.message),
        ));
        let mutation = adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": space,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a capture into a mind the caller cannot see" },
                    "idempotency_key": format!("cap-admit-{space}")
                }),
            )
            .await;
        let refusal = reject(&mutation);
        assert_eq!(
            refusal.code,
            SpokeRejectCode::NotAuthorized,
            "capture in {space}"
        );
        assert!(
            refusal.details.is_none(),
            "capture in {space} carries no details: {refusal:?}"
        );
        envelopes.push((
            format!("capture in {space}"),
            serde_json::json!(refusal.message),
        ));
        assert_eq!(
            harness.count(&mut tx, "memory_candidates").await,
            0,
            "nothing is staged in {space}"
        );
        tx.rollback().await.expect("rollback");
        drop(lease_of_tx);
    }
    let messages: std::collections::HashSet<&serde_json::Value> =
        envelopes.iter().map(|(_, value)| value).collect();
    assert_eq!(
        messages.len(),
        1,
        "every refusal in every case is byte-equal: {envelopes:?}"
    );

    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_frozen', 'sp_frozen', NULL, ?, '[\"recall\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(PRINCIPAL)
    .bind(NOW)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed grant");
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let recall = adapter
        .recall(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": "sp_frozen", "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 4 } }),
        )
        .await;
    assert!(
        matches!(recall, SpokeResult::Ok(_)),
        "a granted caller reads a frozen Mind: {recall:?}"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// `memory.spaces.list` takes its set from the registry's join: only the Minds
/// the caller holds a live grant in, in `id` order, a frozen one included; a
/// space with no registry row never appears even under a live grant, and the
/// wire shape is the one the operation projected before.
#[tokio::test]
async fn spaces_list_returns_only_admitted_minds() {
    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_sqlite::minds;
    use mindcore_sqlite::minds::CreateMind;

    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["recall"]).await;
    let adapter = MemoryAdapter::new(true);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for (id, owner) in [
        ("mind_beta", "o_list"),
        ("mind_alpha", "o_list"),
        ("mind_gamma", "o_other"),
    ] {
        let created = minds::create(
            &mut tx,
            &CreateMind {
                mind_id: Some(MindId::new(id)),
                display_name: Some(format!("mind {id}")),
                owner: CallerId::new(owner),
            },
        )
        .await;
        assert!(
            matches!(created, SpokeResult::Ok(_)),
            "create {id}: {created:?}"
        );
    }
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = 'mind_beta'")
        .execute(&mut *tx)
        .await
        .expect("freeze mind_beta");
    tx.commit().await.expect("commit minds");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let body = ready(
        adapter
            .list_spaces(&mut tx, &principal("o_list"), json!({}))
            .await,
    );
    let spaces = body["spaces"].as_array().expect("spaces array");
    let ids: Vec<&str> = spaces
        .iter()
        .map(|space| space["space_id"].as_str().expect("space_id"))
        .collect();
    assert_eq!(
        ids,
        ["mind_alpha", "mind_beta"],
        "only the owner's Minds, in id order, the frozen one included"
    );
    let frozen = spaces
        .iter()
        .find(|space| space["space_id"] == json!("mind_beta"))
        .expect("mind_beta is listed");
    assert_eq!(
        frozen["status"],
        json!("frozen"),
        "a frozen Mind is listed with its frozen status"
    );
    assert!(
        frozen.get("display_name").is_some() && frozen.get("revision").is_some(),
        "the wire shape is the space projection: {frozen}"
    );
    assert_eq!(body["next_cursor"], Value::Null);

    let other = ready(
        adapter
            .list_spaces(&mut tx, &principal("o_other"), json!({}))
            .await,
    );
    let other_ids: Vec<&str> = other["spaces"]
        .as_array()
        .expect("spaces array")
        .iter()
        .map(|space| space["space_id"].as_str().expect("space_id"))
        .collect();
    assert_eq!(other_ids, ["mind_gamma"]);

    let own = ready(
        adapter
            .list_spaces(&mut tx, &principal(PRINCIPAL), json!({}))
            .await,
    );
    assert_eq!(
        own["spaces"],
        json!([]),
        "a space with no registry row is excluded even under a live grant"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// Mind admission reads only the caller's own grant rows: a stranger's malformed row in an
/// existing space never reaches a decode decision, so an unadmitted caller cannot tell that
/// space from one that does not exist — on the guarded reads and on a mutation alike. The
/// caller's own live grant still serves the same space with the malformed row beside it.
#[tokio::test]
async fn a_strangers_malformed_grant_row_cannot_leak_a_mind() {
    let harness = Harness::open().await;
    let adapter = MemoryAdapter::new(true);
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_malformed_stranger', ?, NULL, ?, 'not-json', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(SPACE)
    .bind(STRANGER)
    .bind(NOW)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed the stranger's malformed grant");

    let mut messages: std::collections::HashSet<String> = std::collections::HashSet::new();
    for space in [SPACE, "sp_absent"] {
        let mut lease_of_tx = harness.lease().await;
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        for (op, result) in guarded_reads(&adapter, &mut tx, space, SUBJECT, "cnd_any").await {
            let refusal = reject(&result);
            assert_eq!(
                refusal.code,
                SpokeRejectCode::NotAuthorized,
                "{op} in {space} answers the admission refusal"
            );
            assert!(
                refusal.details.is_none(),
                "{op} in {space} carries no details: {refusal:?}"
            );
            messages.insert(refusal.message.clone());
        }
        let capture = adapter
            .capture(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": space,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
                    "content": { "text": "a capture into a mind the caller cannot see" },
                    "idempotency_key": format!("cap-malformed-{space}")
                }),
            )
            .await;
        let refusal = reject(&capture);
        assert_eq!(
            refusal.code,
            SpokeRejectCode::NotAuthorized,
            "capture in {space}"
        );
        assert!(
            refusal.details.is_none(),
            "capture in {space} carries no details: {refusal:?}"
        );
        messages.insert(refusal.message.clone());
        assert_eq!(
            harness.count(&mut tx, "memory_candidates").await,
            0,
            "nothing is staged in {space}"
        );
        tx.rollback().await.expect("rollback");
        drop(lease_of_tx);
    }
    assert_eq!(
        messages.len(),
        1,
        "the existing space with a stranger's malformed row and an absent space are one answer"
    );

    harness.seed_grant(PRINCIPAL, &["recall"]).await;
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let pack = ready(
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": { "mode": "subject_all" },
                        "budget": { "max_items": 4 } }),
            )
            .await,
    );
    assert!(pack["records"].is_array(), "{pack}");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// `memory.spaces.list` projects only Minds admission would admit: a Mind whose only live grant
/// for the caller cannot decode is skipped, not listed and not an error, while a Mind that also
/// holds a decodable live grant stays listed.
#[tokio::test]
async fn spaces_list_skips_a_mind_whose_only_grant_is_undecodable() {
    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_sqlite::minds::{self, CreateMind};

    let harness = Harness::open().await;
    let adapter = MemoryAdapter::new(true);
    let owner = "o_list";
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    for id in ["mind_broken", "mind_extra", "mind_whole"] {
        let created = minds::create(
            &mut tx,
            &CreateMind {
                mind_id: Some(MindId::new(id)),
                display_name: Some(format!("mind {id}")),
                owner: CallerId::new(owner),
            },
        )
        .await;
        assert!(
            matches!(created, SpokeResult::Ok(_)),
            "create {id}: {created:?}"
        );
    }
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_extra', 'mind_extra', NULL, ?, '[\"recall\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(owner)
    .bind(NOW)
    .execute(&mut *tx)
    .await
    .expect("seed the second grant");
    for space in ["mind_broken", "mind_extra"] {
        sqlx::query(
            "UPDATE memory_grants SET capabilities_json = 'not-json' \
             WHERE grant_id = (SELECT grant_id FROM memory_grants \
                               WHERE space_id = ? AND principal_id = ? \
                               ORDER BY grant_id LIMIT 1)",
        )
        .bind(space)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .expect("corrupt one grant");
    }
    tx.commit().await.expect("commit minds");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let body = ready(
        adapter
            .list_spaces(&mut tx, &principal(owner), json!({}))
            .await,
    );
    let ids: Vec<&str> = body["spaces"]
        .as_array()
        .expect("spaces array")
        .iter()
        .map(|space| space["space_id"].as_str().expect("space_id"))
        .collect();
    assert_eq!(
        ids,
        ["mind_extra", "mind_whole"],
        "a Mind admission would refuse through an undecodable row is not listed"
    );

    let broken = adapter
        .recall(
            &mut tx,
            &principal(owner),
            json!({ "space_id": "mind_broken", "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 4 } }),
        )
        .await;
    assert_eq!(
        reject(&broken).code,
        SpokeRejectCode::NotAuthorized,
        "the skipped Mind answers the admission refusal"
    );

    let mixed = adapter
        .recall(
            &mut tx,
            &principal(owner),
            json!({ "space_id": "mind_extra", "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 4 } }),
        )
        .await;
    assert!(
        matches!(mixed, SpokeResult::Ok(_)),
        "a live decodable row admits beside a broken one: {mixed:?}"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// An undecodable grant row is invisible, not fatal: admission decodes row by row, so a good row
/// sorted after a bad one still admits the caller and serves the read. `query_as`'s `try_map`
/// would have ended the stream at the bad row.
#[tokio::test]
async fn a_good_grant_after_an_undecodable_row_still_admits() {
    let harness = Harness::open().await;
    let adapter = MemoryAdapter::new(true);
    for (grant_id, capabilities) in [
        ("grant_a_bad", "CAST(X'80' AS TEXT)"),
        ("grant_z_good", "'[\"recall\"]'"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('{grant_id}', '{SPACE}', NULL, '{PRINCIPAL}', {capabilities}, '[]', 0, \
              NULL, NULL, 1, '{NOW}')"
        )))
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("insert grant");
    }

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let pack = ready(
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": SPACE, "subject_id": SUBJECT,
                        "selection": { "mode": "subject_all" },
                        "budget": { "max_items": 4 } }),
            )
            .await,
    );
    assert!(
        pack["records"].is_array(),
        "the good row after the bad one still admits the caller: {pack}"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// A create against an existing space needs space-wide `admin`, and its refusal is the fixed
/// admission answer: an admitted caller whose live grant does not cover `admin` learns nothing
/// about the principal, the space or the capability it lacks — the same envelope an unadmitted
/// call receives. Coverage refusals of every other operation keep naming their cause.
#[tokio::test]
async fn create_of_an_existing_space_without_admin_answers_the_admission_refusal() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["recall"]).await;
    let adapter =
        MemoryAdapter::new(true).with_create_admission(CreateAdmission::policy(|caller, space| {
            caller == PRINCIPAL && space == SPACE
        }));
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let refused = adapter
        .create_space(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "idempotency_key": "create-no-admin" }),
        )
        .await;
    let create_reject = reject(&refused);
    assert_admission_refusal(
        create_reject,
        "an existing-space create without space-wide admin",
    );
    for needle in [PRINCIPAL, SPACE, "admin"] {
        assert!(
            !create_reject.message.contains(needle),
            "the create refusal names neither the caller, the space nor the capability \
             ({needle}): {create_reject:?}"
        );
    }
    assert_eq!(
        harness.count(&mut tx, "memory_receipts").await,
        0,
        "a refused create stages no receipt"
    );

    let frozen = adapter
        .freeze_space(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": SPACE,
                "expected_revision": 1,
                "idempotency_key": "freeze-no-admin"
            }),
        )
        .await;
    let freeze_reject = reject(&frozen);
    assert_eq!(freeze_reject.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(retry_class(freeze_reject), "terminal");
    assert!(
        freeze_reject.message.contains(PRINCIPAL) && freeze_reject.message.contains(SPACE),
        "the shared coverage refusal is unchanged: {freeze_reject:?}"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// By default (`CreateAdmission::DenyAll`), served `memory.spaces.create` fails closed before
/// inspecting whether `space_id` exists: both an existing id and a free id return the exact same
/// undetailed `NOT_AUTHORIZED`, closing both the occupancy oracle and ungranted ID pre-emption
/// (`I-000155`), with zero database rows created.
#[tokio::test]
async fn create_default_policy_denies_existing_and_free_ids_identically() {
    let harness = Harness::open().await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let existing_refusal = adapter
        .create_space(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": SPACE, "idempotency_key": "deny-existing" }),
        )
        .await;
    let free_refusal = adapter
        .create_space(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": "sp_unclaimed", "idempotency_key": "deny-free" }),
        )
        .await;
    let existing_reject = reject(&existing_refusal);
    let free_reject = reject(&free_refusal);
    assert_admission_refusal(existing_reject, "default deny on existing space");
    assert_admission_refusal(free_reject, "default deny on free space");
    assert_eq!(existing_reject.code, free_reject.code);
    assert_eq!(existing_reject.message, free_reject.message);
    assert_eq!(existing_reject.details, free_reject.details);

    assert_eq!(
        harness
            .count(&mut tx, "memory_spaces WHERE space_id = 'sp_unclaimed'")
            .await,
        0,
        "denied create must not create a space row"
    );
    assert_eq!(
        harness
            .count(&mut tx, "minds WHERE space_id = 'sp_unclaimed'")
            .await,
        0,
        "denied create must not create a mind registry row"
    );
    assert_eq!(
        harness
            .count(&mut tx, "memory_grants WHERE space_id = 'sp_unclaimed'")
            .await,
        0,
        "denied create must not write a grant row"
    );
    assert_eq!(
        harness.count(&mut tx, "memory_receipts").await,
        0,
        "denied create must not stage a receipt"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// An explicit host create-admission policy permits only the allowed `(principal, space_id)` pair
/// and refuses unpermitted principals and unpermitted space ids with the same undetailed
/// `NOT_AUTHORIZED` whether the target id exists or is free.
#[tokio::test]
async fn create_explicit_policy_allows_permitted_pair_and_denies_others_identically() {
    let harness = Harness::open().await;
    let adapter =
        MemoryAdapter::new(true).with_create_admission(CreateAdmission::policy(|caller, space| {
            caller == PRINCIPAL && space == "sp_allowed"
        }));
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let body = ready(
        adapter
            .create_space(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": "sp_allowed", "idempotency_key": "policy-allow" }),
            )
            .await,
    );
    assert_eq!(body["result"]["space_id"], json!("sp_allowed"));
    assert_eq!(body["result"]["created"], json!(true));
    assert_eq!(
        harness
            .count(
                &mut tx,
                "memory_grants WHERE space_id = 'sp_allowed' AND principal_id = 'p_1'"
            )
            .await,
        1,
        "permitted create writes the creator's default admin grant"
    );

    let other_principal_existing = adapter
        .create_space(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": "sp_allowed", "idempotency_key": "policy-deny-caller-existing" }),
        )
        .await;
    let other_principal_free = adapter
        .create_space(
            &mut tx,
            &principal(STRANGER),
            json!({ "space_id": "sp_other_free", "idempotency_key": "policy-deny-caller-free" }),
        )
        .await;
    let unpermitted_space_free = adapter
        .create_space(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": "sp_other_free", "idempotency_key": "policy-deny-space-free" }),
        )
        .await;
    let unpermitted_space_existing = adapter
        .create_space(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "idempotency_key": "policy-deny-space-existing" }),
        )
        .await;

    for (label, refused) in [
        (
            "other principal on existing space",
            &other_principal_existing,
        ),
        ("other principal on free space", &other_principal_free),
        (
            "permitted principal on unpermitted free space",
            &unpermitted_space_free,
        ),
        (
            "permitted principal on unpermitted existing space",
            &unpermitted_space_existing,
        ),
    ] {
        assert_admission_refusal(reject(refused), label);
    }
    let baseline = reject(&other_principal_existing);
    for refused in [
        &other_principal_free,
        &unpermitted_space_free,
        &unpermitted_space_existing,
    ] {
        let r = reject(refused);
        assert_eq!(r.code, baseline.code);
        assert_eq!(r.message, baseline.message);
        assert_eq!(r.details, baseline.details);
    }
    assert_eq!(
        harness
            .count(&mut tx, "memory_spaces WHERE space_id = 'sp_other_free'")
            .await,
        0,
        "unpermitted space id must not be created"
    );
    assert_eq!(
        harness.count(&mut tx, "memory_receipts").await,
        1,
        "only the permitted create wrote a receipt"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// A create of a new id permitted by the host's create-admission policy needs no prior grant and
/// writes the creator's one default grant row inside the same transaction as the space, the
/// carrier and the registry row. The row is space-wide, with no subject, no context restriction and
/// no expiry.
#[tokio::test]
async fn create_of_a_new_id_writes_the_creators_one_default_grant() {
    let harness = Harness::open().await;
    let adapter =
        MemoryAdapter::new(true).with_create_admission(CreateAdmission::policy(|caller, space| {
            caller == PRINCIPAL && space == "sp_fresh"
        }));
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let body = ready(
        adapter
            .create_space(
                &mut tx,
                &principal(PRINCIPAL),
                json!({ "space_id": "sp_fresh", "idempotency_key": "create-fresh" }),
            )
            .await,
    );
    assert_eq!(body["result"]["space_id"], json!("sp_fresh"));
    assert_eq!(body["result"]["created"], json!(true));
    assert_eq!(body["result"]["status"], json!("active"));
    assert_eq!(body["result"]["revision"], json!(1));

    assert_eq!(
        harness
            .count(&mut tx, "memory_grants WHERE space_id = 'sp_fresh'")
            .await,
        1,
        "a create writes exactly one grant row"
    );
    let (capabilities, grantee, subject, contexts, expires): (
        String,
        String,
        Option<String>,
        String,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT capabilities_json, principal_id, subject_id, context_ids_json, expires_at \
             FROM memory_grants WHERE space_id = 'sp_fresh'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("the creator's grant row");
    let capabilities: Value = serde_json::from_str(&capabilities).expect("capabilities json");
    assert_eq!(
        capabilities,
        json!([
            "recall",
            "capture",
            "review",
            "records_write",
            "knowledge_read",
            "knowledge_write",
            "admin"
        ]),
        "the default grant set, in the owner's order"
    );
    assert_eq!(
        grantee, PRINCIPAL,
        "the default grant is issued to the creating principal"
    );
    assert_eq!(subject, None, "the default grant is space-wide");
    assert_eq!(contexts, "[]", "the default grant restricts no context");
    assert_eq!(expires, None, "the default grant never expires");

    assert_eq!(
        harness
            .count(&mut tx, "minds WHERE space_id = 'sp_fresh'")
            .await,
        1
    );
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// The dedup probe answers before the grant and freeze checks (`ports.rs:333-339`): after the
/// space was frozen and every grant revoked, the same key still replays its recorded receipt and
/// writes nothing — a replay is not a fresh effect and must not be refused by a later state.
#[tokio::test]
async fn a_retained_create_receipt_answers_before_the_grant_and_freeze_checks() {
    let harness = Harness::open().await;
    let adapter =
        MemoryAdapter::new(true).with_create_admission(CreateAdmission::policy(|caller, space| {
            caller == PRINCIPAL && space == "sp_replay"
        }));
    let request = json!({ "space_id": "sp_replay", "idempotency_key": "create-replay" });

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let first = ready(
        adapter
            .create_space(&mut tx, &principal(PRINCIPAL), request.clone())
            .await,
    );
    tx.commit().await.expect("commit");
    drop(lease_of_tx);

    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = 'sp_replay'")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("freeze the mind");
    sqlx::query("DELETE FROM memory_grants WHERE space_id = 'sp_replay'")
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("revoke the creator's grant");

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    // Replay survives even under the default fail-closed create-admission policy.
    let replay = ready(
        MemoryAdapter::new(true)
            .create_space(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    assert_eq!(replay["receipt_id"], first["receipt_id"]);
    assert_eq!(replay["result"], first["result"]);
    assert_eq!(
        replay["result"]["created"],
        json!(true),
        "the replay answers the recorded create, not the space's later state"
    );
    assert_eq!(
        harness
            .count(&mut tx, "memory_grants WHERE space_id = 'sp_replay'")
            .await,
        0,
        "a replay writes no grant"
    );
    assert_eq!(harness.count(&mut tx, "memory_receipts").await, 1);
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// §7.0.5 on the create path: the same key with a different payload is `IDEMPOTENCY_CONFLICT` and
/// leaves the receipt count unchanged. The second request differs only in `display_name`, the one
/// member that reaches the space row, so this fails if the create's digest stops binding it.
#[tokio::test]
async fn a_create_key_reused_with_a_different_display_name_rejects_as_idempotency_conflict() {
    let harness = Harness::open().await;
    let adapter =
        MemoryAdapter::new(true).with_create_admission(CreateAdmission::policy(|caller, space| {
            caller == PRINCIPAL && space == "sp_conflict"
        }));

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    ready(
        adapter
            .create_space(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": "sp_conflict",
                    "display_name": "the name the key was first used for",
                    "idempotency_key": "create-conflict"
                }),
            )
            .await,
    );
    tx.commit().await.expect("commit");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let before = harness.count(&mut tx, "memory_receipts").await;
    let refused = adapter
        .create_space(
            &mut tx,
            &principal(PRINCIPAL),
            json!({
                "space_id": "sp_conflict",
                "display_name": "a different name under the same key",
                "idempotency_key": "create-conflict"
            }),
        )
        .await;
    let reject = reject(&refused);
    assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(retry_class(reject), "terminal");
    assert_eq!(
        harness.count(&mut tx, "memory_receipts").await,
        before,
        "a conflicting key writes no second receipt"
    );
    assert_eq!(
        harness
            .count(&mut tx, "memory_spaces WHERE space_id = 'sp_conflict'")
            .await,
        1,
        "a conflicting key writes no second space"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// A frozen space under a caller holding space-wide `admin` answers `SPACE_FROZEN`, and stages no
/// receipt: the freeze gate is a lifecycle gate on the fresh effect, not a dedup answer.
#[tokio::test]
async fn create_of_a_frozen_space_under_admin_answers_space_frozen() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["admin"]).await;
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .bind(SPACE)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("freeze the space");
    let adapter =
        MemoryAdapter::new(true).with_create_admission(CreateAdmission::policy(|caller, space| {
            caller == PRINCIPAL && space == SPACE
        }));
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    let refused = adapter
        .create_space(
            &mut tx,
            &principal(PRINCIPAL),
            json!({ "space_id": SPACE, "idempotency_key": "create-frozen" }),
        )
        .await;
    let create_reject = reject(&refused);
    assert_eq!(create_reject.code, SpokeRejectCode::SpaceFrozen);
    assert_eq!(retry_class(create_reject), "terminal");
    assert_eq!(
        harness.count(&mut tx, "memory_receipts").await,
        0,
        "a frozen space stages no receipt"
    );
    assert_eq!(
        harness.count(&mut tx, "memory_grants").await,
        1,
        "the seeded admin row is the only grant: create added none"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// A repeat create by an admin under a fresh key changes no space, grant or revision, and leaves
/// the registry row, the carrier entry and the creator's grant exactly as the create wrote them;
/// its own receipt is the only row it adds.
///
/// The Mind is created here rather than seeded, because a seeded space has no registry row for a
/// repeat to leave alone: the snapshot below only proves something when all four rows exist.
#[tokio::test]
async fn a_repeat_create_under_a_fresh_key_writes_one_receipt_and_nothing_else() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["admin"]).await;
    let adapter =
        MemoryAdapter::new(true).with_create_admission(CreateAdmission::policy(|caller, space| {
            caller == PRINCIPAL && space == "sp_repeat"
        }));

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let first = ready(
        adapter
            .create_space(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": "sp_repeat",
                    "display_name": "space",
                    "idempotency_key": "create-repeat-1"
                }),
            )
            .await,
    );
    tx.commit().await.expect("commit");
    drop(lease_of_tx);
    assert_eq!(first["result"]["created"], json!(true));
    assert_eq!(first["result"]["revision"], json!(1));
    assert_eq!(first["result"]["status"], json!("active"));
    assert_eq!(
        harness.count_pool("memory_receipts").await,
        1,
        "the first key recorded one receipt"
    );

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let before = harness.mind_rows(&mut tx, "sp_repeat").await;
    assert!(
        before.0.is_some() && before.1.is_some() && before.2.is_some(),
        "the create wrote the space, the registry row and the carrier: {before:?}"
    );
    let grant_rows: Vec<Value> = before
        .3
        .iter()
        .map(|row| serde_json::from_str(row).expect("grant row json"))
        .collect();
    assert_eq!(
        grant_rows.len(),
        1,
        "the create writes one grant in the new Mind: {grant_rows:?}"
    );
    let creator = &grant_rows[0];
    assert_eq!(
        creator["principal_id"],
        json!(PRINCIPAL),
        "the default grant is issued to the creating principal"
    );
    assert_eq!(
        creator["capabilities_json"],
        json!(
            r#"["recall","capture","review","records_write","knowledge_read","knowledge_write","admin"]"#
        ),
        "the snapshot holds the creator's full default capability set"
    );
    assert_eq!(creator["subject_id"], Value::Null, "space-wide");
    assert_eq!(
        creator["context_ids_json"],
        json!("[]"),
        "no context restriction"
    );
    assert_eq!(creator["expires_at"], Value::Null, "never expiring");
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let repeat = ready(
        adapter
            .create_space(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": "sp_repeat",
                    "display_name": "a name a repeat must not write",
                    "idempotency_key": "create-repeat-2"
                }),
            )
            .await,
    );
    assert_ne!(
        repeat["receipt_id"], first["receipt_id"],
        "a fresh key records its own receipt"
    );
    assert_eq!(repeat["result"]["created"], json!(false));
    assert_eq!(
        repeat["result"]["revision"],
        json!(1),
        "the revision did not move"
    );
    assert_eq!(repeat["result"]["status"], json!("active"));

    assert_eq!(
        harness.mind_rows(&mut tx, "sp_repeat").await,
        before,
        "a repeat writes nothing but its receipt"
    );
    assert_eq!(
        harness.count(&mut tx, "memory_grants").await,
        2,
        "the seeded admin row and the creator's: a repeat adds no third"
    );
    assert_eq!(
        harness.count(&mut tx, "memory_receipts").await,
        2,
        "one receipt per key, nothing more"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// `admitted_mind` is the Mind admission the three faces share: an unknown Mind, an unadmitted
/// one, a frozen one the caller holds no grant in, and a `space_id` with no registry row answer
/// one byte-equal `NOT_AUTHORIZED` with no details, while an admitted Mind names the collection
/// its knowledge lives in.
#[tokio::test]
async fn admitted_mind_answers_one_refusal_and_names_the_registered_collection() {
    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_sqlite::minds::{self, CreateMind};

    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["recall"]).await;
    for (space, status) in [("sp_ungranted", "active"), ("sp_frozen", "frozen")] {
        sqlx::query(
            "INSERT INTO memory_spaces \
             (space_id, display_name, authority_host_id, authority_generation, status, \
              revision, created_at) \
             VALUES (?, NULL, 'host_1', 1, ?, 1, ?)",
        )
        .bind(space)
        .bind(status)
        .bind(NOW)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed space");
    }
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_stranger', 'sp_ungranted', NULL, ?, '[\"recall\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(STRANGER)
    .bind(NOW)
    .execute(&mut *harness.connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("seed the stranger's grant");

    let mut refusals = Vec::new();
    for space in ["sp_absent", "sp_ungranted", "sp_frozen", SPACE] {
        let refused = mindcore_runtime::spoke::admitted_mind(&harness.connection, PRINCIPAL, space)
            .await
            .expect_err("the Mind is not admitted");
        assert_eq!(
            refused.code,
            SpokeRejectCode::NotAuthorized,
            "admission in {space}"
        );
        assert!(
            refused.details.is_none(),
            "admission in {space} carries no details: {refused:?}"
        );
        refusals.push(refused);
    }
    for (index, refused) in refusals.iter().enumerate().skip(1) {
        assert_eq!(
            refused, &refusals[0],
            "refusal {index} is byte-equal to the first: {refusals:?}"
        );
    }

    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let created = minds::create(
        &mut tx,
        &CreateMind {
            mind_id: Some(MindId::new("mind_admitted")),
            display_name: Some("mind admitted".to_string()),
            owner: CallerId::new(PRINCIPAL),
        },
    )
    .await;
    assert!(matches!(created, SpokeResult::Ok(_)), "create: {created:?}");
    tx.commit().await.expect("commit mind");
    drop(lease_of_tx);

    let admitted =
        mindcore_runtime::spoke::admitted_mind(&harness.connection, PRINCIPAL, "mind_admitted")
            .await
            .expect("an admitted Mind is answered");
    assert_eq!(
        admitted.collection,
        minds::knowledge_collection_of(&MindId::new("mind_admitted")),
        "the admission names the collection the registry row registers"
    );
    assert_eq!(
        admitted.carrier_entry_id,
        minds::CARRIER_ENTRY_ID,
        "the admission names the carrier entry the create wrote"
    );
    assert_eq!(
        mindcore_runtime::spoke::admitted_carrier_entry(
            &harness.connection,
            PRINCIPAL,
            "mind_admitted"
        )
        .await
        .expect("the carrier entry is answered"),
        admitted.carrier_entry_id,
        "the deliberate entry stays the carrier id of the same admission"
    );
}

/// AC: a full-document capture anchor is preserved whole and its closed wire `span` is derived from
/// the quote span's byte range, so the stored anchor proves document, version and digest.
#[tokio::test]
async fn capture_preserves_a_full_document_quote_span_and_derives_the_wire_span() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let quote_span = json!({
        "document_ref": { "collection": "mind:spc_wren", "entry_id": "spec.rules" },
        "version": 2,
        "section_id": "note",
        "byte_start": 10,
        "byte_end": 40,
        "span_digest": "0123456789abcdef0123456789abcdef",
    });
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "docs/spec.rules", "quote_span": quote_span } },
        "content": { "text": "a full anchor capture body" },
        "idempotency_key": "cap-full-span"
    });
    let body = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    let candidate_id = body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    let provenance: String = sqlx::query_scalar(
        "SELECT provenance_json FROM memory_candidates WHERE space_id = ? AND candidate_id = ?",
    )
    .bind(SPACE)
    .bind(&candidate_id)
    .fetch_one(&mut *tx)
    .await
    .expect("stored candidate");
    let provenance: Value = serde_json::from_str(&provenance).expect("provenance json");
    assert_eq!(
        provenance["anchors"],
        json!([{
            "schema_version": 1,
            "source_id": "docs/spec.rules",
            "span": { "start": 10, "end": 40 },
            "extensions": { "mindcore": { "quote_span": quote_span } }
        }]),
        "the full quote span is preserved and the wire span derived from its byte range"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

/// AC: a legacy `{start, end}` capture anchor stays stored unchanged — it keeps the derived
/// `span` equal to its own quote span and is never rewritten into a trusted full shape.
#[tokio::test]
async fn legacy_minimal_capture_anchor_stays_stored_and_unpromoted() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["capture"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");
    let request = json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "capture_scope": { "visibility": "shared" },
        "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
        "content": { "text": "a legacy anchor body" },
        "idempotency_key": "cap-legacy-span"
    });
    let body = ready(
        adapter
            .capture(&mut tx, &principal(PRINCIPAL), request)
            .await,
    );
    let candidate_id = body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_string();
    let provenance: String = sqlx::query_scalar(
        "SELECT provenance_json FROM memory_candidates WHERE space_id = ? AND candidate_id = ?",
    )
    .bind(SPACE)
    .bind(&candidate_id)
    .fetch_one(&mut *tx)
    .await
    .expect("stored candidate");
    let provenance: Value = serde_json::from_str(&provenance).expect("provenance json");
    assert_eq!(
        provenance["anchors"][0]["span"],
        json!({ "start": 0, "end": 1 }),
        "a legacy span derives its own wire span"
    );
    assert_eq!(
        provenance["anchors"][0]["extensions"]["mindcore"]["quote_span"],
        json!({ "start": 0, "end": 1 }),
        "the legacy quote span is preserved, never promoted to a full document anchor"
    );
    tx.rollback().await.expect("rollback");
    drop(lease_of_tx);
}

#[tokio::test]
async fn capture_review_promote_and_fragment_roundtrip_extensions_and_preserve_tombstone() {
    let harness = Harness::open().await;
    harness
        .seed_grant(
            PRINCIPAL,
            &[
                "capture",
                "review",
                "records_write",
                "records_read",
                "recall",
                "admin",
            ],
        )
        .await;
    harness
        .seed_grant(STRANGER, &["records_read", "recall"])
        .await;
    let adapter = MemoryAdapter::new(true);
    let caller = principal(PRINCIPAL);
    let reader = principal(STRANGER);

    let custom_ext = json!({
        "app": {
            "tag": "alpha",
            "count": 3,
            "nested": { "flag": true, "items": ["x", "y"] }
        },
        "mindcore": {
            "source_id": "src-ext-1",
            "quote_span": { "start": 0, "end": 12 }
        }
    });

    let mut lease = harness.lease().await;
    let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");

    // 1. Capture -> candidate reads return exact extensions.
    let cap_promote = ready(
        adapter
            .capture(
                &mut tx,
                &caller,
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": custom_ext,
                    "content": { "text": "promote extension payload" },
                    "idempotency_key": "cap-ext-promote"
                }),
            )
            .await,
    );
    let cand_promote = cap_promote["result"]["candidate_ids"][0]
        .as_str()
        .expect("promote candidate id")
        .to_string();

    let got_cand = ready(
        adapter
            .get_candidate(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "candidate_id": cand_promote }),
            )
            .await,
    );
    assert_eq!(got_cand["candidate"]["extensions"], custom_ext);

    let listed_cands = ready(
        adapter
            .list_candidates(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "subject_id": SUBJECT }),
            )
            .await,
    );
    assert_eq!(listed_cands["candidates"][0]["extensions"], custom_ext);

    // 2. Review (promote with content_override) propagates extensions to record and keeps them on
    // the consumed candidate.
    let rev_promote = adapter
        .review_candidate(
            &mut tx,
            &caller,
            json!({
                "space_id": SPACE,
                "candidate_id": cand_promote,
                "expected_revision": 1,
                "decision": {
                    "action": "promote",
                    "kind": "fact",
                    "content_override": { "text": "promoted override text" }
                },
                "idempotency_key": "rev-ext-promote"
            }),
        )
        .await;
    let promoted_receipt = match rev_promote {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected staged promote review, got {other:?}"),
    };
    let settled_promote = adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &promoted_receipt)
        .await;
    let settled_promote = match settled_promote {
        SpokeResult::Ok(value) => value,
        other => panic!("expected settled promote review, got {other:?}"),
    };
    let promoted_record_id = settled_promote["result"]["record_ids"][0]
        .as_str()
        .expect("promoted record id")
        .to_string();

    let consumed_cand = ready(
        adapter
            .get_candidate(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "candidate_id": cand_promote }),
            )
            .await,
    );
    assert_eq!(consumed_cand["candidate"]["status"], "consumed");
    assert_eq!(consumed_cand["candidate"]["extensions"], custom_ext);

    // 3. Capture -> review (fragment) propagates extensions to every fragmented record.
    let frag_ext = json!({
        "app": { "batch": "frag-1", "priority": 2 },
        "mindcore": {
            "source_id": "src-ext-2",
            "quote_span": { "start": 2, "end": 9 }
        }
    });
    let cap_frag = ready(
        adapter
            .capture(
                &mut tx,
                &caller,
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "extensions": frag_ext,
                    "content": { "text": "fragment extension payload" },
                    "idempotency_key": "cap-ext-fragment"
                }),
            )
            .await,
    );
    let cand_frag = cap_frag["result"]["candidate_ids"][0]
        .as_str()
        .expect("fragment candidate id")
        .to_string();
    let rev_frag = adapter
        .review_candidate(
            &mut tx,
            &caller,
            json!({
                "space_id": SPACE,
                "candidate_id": cand_frag,
                "expected_revision": 1,
                "decision": {
                    "action": "fragment",
                    "fragments": [
                        { "kind": "fact", "content": { "text": "first fragment" } },
                        { "kind": "note", "content": { "text": "second fragment" } }
                    ]
                },
                "idempotency_key": "rev-ext-fragment"
            }),
        )
        .await;
    let frag_receipt = match rev_frag {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected staged fragment review, got {other:?}"),
    };
    let settled_frag = match adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &frag_receipt)
        .await
    {
        SpokeResult::Ok(value) => value,
        other => panic!("expected settled fragment review, got {other:?}"),
    };
    let frag_ids: Vec<String> = settled_frag["result"]["record_ids"]
        .as_array()
        .expect("fragment record ids")
        .iter()
        .map(|v| v.as_str().expect("id").to_string())
        .collect();
    assert_eq!(frag_ids.len(), 2);

    // 4. get_record, list_records, and recall all return exact extensions.
    let got_promoted = ready(
        adapter
            .get_record(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "record_id": promoted_record_id }),
            )
            .await,
    );
    assert_eq!(got_promoted["record"]["extensions"], custom_ext);

    for frag_id in &frag_ids {
        let got_frag = ready(
            adapter
                .get_record(
                    &mut tx,
                    &caller,
                    json!({ "space_id": SPACE, "record_id": frag_id }),
                )
                .await,
        );
        assert_eq!(got_frag["record"]["extensions"], frag_ext);
    }

    let listed = ready(
        adapter
            .list_records(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "subject_id": SUBJECT, "selection": { "mode": "subject_all" } }),
            )
            .await,
    );
    let listed_records = listed["records"].as_array().expect("listed records");
    assert_eq!(listed_records.len(), 3);
    for rec in listed_records {
        let id = rec["record_id"].as_str().expect("record_id");
        if id == promoted_record_id {
            assert_eq!(rec["extensions"], custom_ext);
        } else {
            assert_eq!(rec["extensions"], frag_ext);
        }
    }

    let recalled = ready(
        adapter
            .recall(
                &mut tx,
                &caller,
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 10 }
                }),
            )
            .await,
    );
    let recalled_records = recalled["records"].as_array().expect("recalled records");
    assert_eq!(recalled_records.len(), 3);
    for rec in recalled_records {
        let id = rec["record_id"].as_str().expect("record_id");
        if id == promoted_record_id {
            assert_eq!(rec["extensions"], custom_ext);
        } else {
            assert_eq!(rec["extensions"], frag_ext);
        }
    }

    // 5. Tombstone semantics remain intact: delete scrubs content, hides from non-admin get,
    // excludes from default list_records and recall, refuses update, and preserves extensions for
    // admin reads.
    let del = adapter
        .delete_record(
            &mut tx,
            &caller,
            json!({
                "space_id": SPACE,
                "record_id": promoted_record_id,
                "expected_revision": 1,
                "reason": "superseded",
                "idempotency_key": "del-ext-promote"
            }),
        )
        .await;
    let del_receipt = match del {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected staged delete, got {other:?}"),
    };
    let _ = adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &del_receipt)
        .await;

    let non_admin_get = adapter
        .get_record(
            &mut tx,
            &reader,
            json!({ "space_id": SPACE, "record_id": promoted_record_id }),
        )
        .await;
    assert!(
        matches!(
            non_admin_get,
            SpokeResult::Reject(ref reject) if reject.code == SpokeRejectCode::NotFound
        ),
        "non-admin must not see tombstoned record: {non_admin_get:?}"
    );

    let default_list = ready(
        adapter
            .list_records(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "subject_id": SUBJECT, "selection": { "mode": "subject_all" } }),
            )
            .await,
    );
    assert_eq!(
        default_list["records"].as_array().expect("records").len(),
        2
    );

    let recalled_after_del = ready(
        adapter
            .recall(
                &mut tx,
                &caller,
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 10 }
                }),
            )
            .await,
    );
    assert_eq!(
        recalled_after_del["records"]
            .as_array()
            .expect("records")
            .len(),
        2
    );

    let admin_get = ready(
        adapter
            .get_record(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "record_id": promoted_record_id }),
            )
            .await,
    );
    assert_eq!(admin_get["record"]["content"]["text"], "");
    assert_eq!(admin_get["record"]["tombstone"]["reason"], "superseded");
    assert_eq!(admin_get["record"]["extensions"], custom_ext);

    // 6. records.create preserves extensions; records.update keeps them intact.
    let create_ext = json!({ "client": { "origin": "manual" } });
    let created = adapter
        .create_record(
            &mut tx,
            &caller,
            json!({
                "space_id": SPACE,
                "subject_id": SUBJECT,
                "kind": "note",
                "scope": { "visibility": "shared" },
                "content": { "text": "direct record" },
                "extensions": create_ext,
                "idempotency_key": "create-ext-1"
            }),
        )
        .await;
    let create_receipt = match created {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected staged create, got {other:?}"),
    };
    let settled_create = match adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &create_receipt)
        .await
    {
        SpokeResult::Ok(value) => value,
        other => panic!("expected settled create, got {other:?}"),
    };
    let direct_id = settled_create["result"]["record_id"]
        .as_str()
        .expect("record id")
        .to_string();
    let updated = adapter
        .update_record(
            &mut tx,
            &caller,
            json!({
                "space_id": SPACE,
                "record_id": direct_id,
                "expected_revision": 1,
                "content": { "text": "direct record updated" },
                "idempotency_key": "update-ext-1"
            }),
        )
        .await;
    let update_receipt = match updated {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected staged update, got {other:?}"),
    };
    let _ = adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &update_receipt)
        .await;
    let got_direct = ready(
        adapter
            .get_record(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "record_id": direct_id }),
            )
            .await,
    );
    assert_eq!(
        got_direct["record"]["content"]["text"],
        "direct record updated"
    );
    assert_eq!(got_direct["record"]["extensions"], create_ext);

    tx.rollback().await.expect("rollback");
    drop(lease);
}

#[tokio::test]
async fn capture_batch_preserves_extensions_and_strips_batch_envelope() {
    let harness = Harness::open().await;
    harness
        .seed_grant(
            PRINCIPAL,
            &[
                "capture",
                "review",
                "records_write",
                "records_read",
                "recall",
            ],
        )
        .await;
    let adapter = MemoryAdapter::new(true);
    let caller = principal(PRINCIPAL);

    let mut lease = harness.lease().await;
    let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");

    // 1. Only `mindcore.batch` inside `mindcore`: omit empty `mindcore` object while keeping `app`.
    let cap_only_batch = ready(
        adapter
            .capture(
                &mut tx,
                &caller,
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "content": { "text": "" },
                    "extensions": {
                        "app": { "source": "batch" },
                        "mindcore": {
                            "batch": {
                                "items": [
                                    {
                                        "item_id": "item-1",
                                        "source_id": "src-batch-1",
                                        "quote_span": { "start": 0, "end": 5 },
                                        "content": { "text": "batch extension payload" }
                                    }
                                ]
                            }
                        }
                    },
                    "idempotency_key": "cap-batch-ext-1"
                }),
            )
            .await,
    );
    let cand_id = cap_only_batch["result"]["candidate_ids"][0]
        .as_str()
        .expect("batch candidate id")
        .to_string();

    let got_cand = ready(
        adapter
            .get_candidate(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "candidate_id": cand_id }),
            )
            .await,
    );
    let expected_stripped = json!({ "app": { "source": "batch" } });
    assert_eq!(got_cand["candidate"]["extensions"], expected_stripped);

    // 2. Non-`batch` `mindcore` key alongside `mindcore.batch`: preserve non-`batch` key only.
    let cap_with_tenant = ready(
        adapter
            .capture(
                &mut tx,
                &caller,
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "capture_scope": { "visibility": "shared" },
                    "content": { "text": "" },
                    "extensions": {
                        "app": { "source": "batch-2" },
                        "mindcore": {
                            "tenant": "t-batch",
                            "batch": {
                                "items": [
                                    {
                                        "item_id": "item-2",
                                        "source_id": "src-batch-2",
                                        "quote_span": { "start": 0, "end": 5 },
                                        "content": { "text": "batch tenant payload" }
                                    }
                                ]
                            }
                        }
                    },
                    "idempotency_key": "cap-batch-ext-2"
                }),
            )
            .await,
    );
    let cand_id_2 = cap_with_tenant["result"]["candidate_ids"][0]
        .as_str()
        .expect("second batch candidate id")
        .to_string();

    let got_cand_2 = ready(
        adapter
            .get_candidate(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "candidate_id": cand_id_2 }),
            )
            .await,
    );
    let expected_with_tenant = json!({
        "app": { "source": "batch-2" },
        "mindcore": { "tenant": "t-batch" }
    });
    assert_eq!(got_cand_2["candidate"]["extensions"], expected_with_tenant);

    // 3. Promoting the first batch candidate propagates the stripped extensions to get_record and
    // recall.
    let rev = adapter
        .review_candidate(
            &mut tx,
            &caller,
            json!({
                "space_id": SPACE,
                "candidate_id": cand_id,
                "expected_revision": 1,
                "decision": { "action": "promote", "kind": "fact" },
                "idempotency_key": "rev-batch-ext-1"
            }),
        )
        .await;
    let receipt_id = match rev {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        other => panic!("expected staged promote review, got {other:?}"),
    };
    let settled = match adapter
        .settle_journal(&mut tx, &SpaceId::new(SPACE), &receipt_id)
        .await
    {
        SpokeResult::Ok(value) => value,
        other => panic!("expected settled promote review, got {other:?}"),
    };
    let record_id = settled["result"]["record_ids"][0]
        .as_str()
        .expect("promoted record id")
        .to_string();

    let got_record = ready(
        adapter
            .get_record(
                &mut tx,
                &caller,
                json!({ "space_id": SPACE, "record_id": record_id }),
            )
            .await,
    );
    assert_eq!(got_record["record"]["extensions"], expected_stripped);

    let recalled = ready(
        adapter
            .recall(
                &mut tx,
                &caller,
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "budget": { "max_items": 10 }
                }),
            )
            .await,
    );
    let recalled_records = recalled["records"].as_array().expect("recalled records");
    let promoted = recalled_records
        .iter()
        .find(|rec| rec["record_id"] == record_id)
        .expect("promoted record in recall");
    assert_eq!(promoted["extensions"], expected_stripped);

    tx.rollback().await.expect("rollback");
    drop(lease);
}

#[tokio::test]
async fn recall_ranks_english_cjk_single_char_and_mixed_queries() {
    let harness = Harness::open().await;
    harness.seed_grant(PRINCIPAL, &["recall"]).await;
    let adapter = MemoryAdapter::new(true);
    let mut lease_of_tx = harness.lease().await;
    let mut tx = lease_of_tx
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin");

    seed_record(
        &mut tx,
        "rec_en_full",
        "Release policy checklist",
        "2026-11-20T09:00:01.000Z",
    )
    .await;
    seed_record(
        &mut tx,
        "rec_en_part",
        "Release notes",
        "2026-11-20T09:00:02.000Z",
    )
    .await;
    seed_record(
        &mut tx,
        "rec_zh_full",
        "更新发布策略文档",
        "2026-11-20T09:00:03.000Z",
    )
    .await;
    seed_record(
        &mut tx,
        "rec_zh_part",
        "发布新版本",
        "2026-11-20T09:00:04.000Z",
    )
    .await;
    seed_record(&mut tx, "rec_zh_one", "策", "2026-11-20T09:00:05.000Z").await;
    seed_record(
        &mut tx,
        "rec_mix_full",
        "Route A-lite 支持并发写入",
        "2026-11-20T09:00:06.000Z",
    )
    .await;
    seed_record(
        &mut tx,
        "rec_mix_part",
        "Route A-lite 单线程",
        "2026-11-20T09:00:07.000Z",
    )
    .await;
    seed_record(
        &mut tx,
        "rec_other",
        "完全无关的内容",
        "2026-11-20T09:00:08.000Z",
    )
    .await;

    let recall_ids = |body: Value| -> Vec<String> {
        body["records"]
            .as_array()
            .expect("records")
            .iter()
            .map(|rec| rec["record_id"].as_str().expect("record_id").to_string())
            .collect()
    };

    let en = recall_ids(ready(
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "query": "release policy",
                    "budget": { "max_items": 10 }
                }),
            )
            .await,
    ));
    assert_eq!(en[0], "rec_en_full");
    assert_eq!(en[1], "rec_en_part");

    let zh = recall_ids(ready(
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "query": "发布策略",
                    "budget": { "max_items": 10 }
                }),
            )
            .await,
    ));
    assert_eq!(zh[0], "rec_zh_full");
    assert_eq!(zh[1], "rec_zh_part");

    let single = recall_ids(ready(
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "query": "策",
                    "budget": { "max_items": 10 }
                }),
            )
            .await,
    ));
    // Both rec_zh_one ("策") and rec_zh_full ("更新发布策略文档") score 1; rec_zh_one is newer.
    assert_eq!(&single[..2], &["rec_zh_one", "rec_zh_full"]);

    let mixed = recall_ids(ready(
        adapter
            .recall(
                &mut tx,
                &principal(PRINCIPAL),
                json!({
                    "space_id": SPACE,
                    "subject_id": SUBJECT,
                    "selection": { "mode": "subject_all" },
                    "query": "Route A-lite 并发写入",
                    "budget": { "max_items": 10 }
                }),
            )
            .await,
    ));
    assert_eq!(mixed[0], "rec_mix_full");
    assert_eq!(mixed[1], "rec_mix_part");

    tx.rollback().await.expect("rollback");
}
