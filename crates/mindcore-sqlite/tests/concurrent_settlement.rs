//! Competing callers on one database: the retain and settlement paths are exercised over two
//! connections, so a double apply or a torn journal/receipt pair fails here instead of passing on
//! a sequential simulation.
//!
//! One process serves a database file through at most one store (`MindStore::open` refuses a
//! second independent open), so the store owns this file and the competing caller is a test-owned
//! raw connection opened on the same file with the store's options. Settlement contention is
//! constructed rather than scheduled: both caller transactions read the pending pair before
//! either settles, so the loser cannot be a replay of the winner's commit.
//!
//! What a settlement loser observes is SQLite's writer refusal, never the settlement's row
//! predicate: the loser's read pins a snapshot the winner's commit invalidates, and SQLite refuses
//! that connection's first write before any statement runs, so the `rows_affected == 0` branch in
//! `settle_journal` cannot answer on a second connection. It cannot answer on one connection
//! either — settling reads and writes the pair inside one transaction, so nothing else can move
//! the intent between them. The predicate's reachable twin is the sequential pre-read guard
//! asserted by `mindcore-runtime`'s `settle_journal_reports_mismatch_as_uncertain`: the same
//! `OUTCOME_UNCERTAIN` refusal for an intent that moved before the settlement read it.

/// The refusal SQLite's writer produces when it refuses a transaction whose snapshot a competing
/// commit invalidated. `InternalError`/`retryable` is also what an unrelated pre-commit driver
/// failure produces, so on the retain path the contention is asserted by this detail; a settlement
/// upgrades the class to `uncertain` once the pending pair is durable, and that race asserts both.
const REFUSED_BEFORE_COMMIT: &str = "a concurrent writer refused this transaction before commit";

#[allow(dead_code)]
#[path = "support/embedded_story.rs"]
mod embedded_story;

use std::path::Path;
use std::time::Duration;

use mindcore_base::ids::SpaceId;
use mindcore_base::ir::MemoryRepository;
use mindcore_runtime::spoke::{MemoryAdapter, MemoryStage};
use mindcore_sqlite::{MindStore, SqliteMemoryRepository};
use serde_json::{json, Value};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::Principal;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, Sqlite, SqliteConnection, Transaction};

use embedded_story::{
    attempt_retain, capture, create, ensure_subject, expect_ok, principal, recalled, record_ids,
    settle_receipt, stage_review, TempDb,
};

fn hearing(key: &str) -> serde_json::Value {
    json!({
        "space_id": "wren",
        "subject_id": "wren",
        "capture_scope": { "visibility": "context", "context_id": "tavern" },
        "content": { "text": "Two handles hear the same news." },
        "occurred_at": "2026-11-19T17:40:00Z",
        "extensions": {
            "mindcore": {
                "source_id": "docs/two-handles",
                "quote_span": { "start": 0, "end": 33 }
            }
        },
        "idempotency_key": key,
    })
}

/// The retry class a refusal reports: the protocol promises every reject names its `retry_class`,
/// so a refusal without one is itself a defect.
fn retry_class(reject: &SpokeReject) -> &str {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("retry_class"))
        .and_then(Value::as_str)
        .expect("every reject names its retry_class")
}

/// The pair a settlement reads before it writes, asserted inside the caller transaction so that
/// transaction's snapshot is fixed on the pending state: a later write from it is a contended
/// settlement, not a replay of a commit that arrived in between.
async fn assert_pending_pair(tx: &mut Transaction<'_, Sqlite>, receipt_id: &str) {
    let (status, state): (String, String) = sqlx::query_as(
        "SELECT r.status, j.state FROM memory_receipts r \
         JOIN memory_journal j ON j.receipt_id = r.receipt_id WHERE r.receipt_id = ?",
    )
    .bind(receipt_id)
    .fetch_one(&mut **tx)
    .await
    .expect("the pending pair");
    assert_eq!(
        status, "pending",
        "receipt pending before either settlement"
    );
    assert_eq!(state, "pending", "intent pending before either settlement");
}

/// A test-owned connection on the store's file: one process serves the database through one
/// store, so the competing caller is this raw participant, not a second store.
async fn second_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(5))
        .connect()
        .await
        .expect("open the competing connection")
}

fn review_request(candidate_id: &str, key: &str) -> Value {
    json!({
        "space_id": "wren",
        "candidate_id": candidate_id,
        "decision": { "action": "promote" },
        "expected_revision": 1,
        "idempotency_key": key,
    })
}

/// `stage_review` over the competing connection: the same review, target publication and pending
/// receipt, driven by a transaction this connection owns.
async fn stage_review_raw(
    connection: &mut SqliteConnection,
    adapter: &MemoryAdapter,
    caller: &Principal,
    root: &Path,
    candidate_id: &str,
    key: &str,
) -> SpokeResult<String> {
    let mut tx = connection.begin().await.expect("begin the review");
    let stage = adapter
        .review_candidate(&mut tx, caller, review_request(candidate_id, key))
        .await;
    let receipt_id = match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => receipt_id,
        SpokeResult::Ok(other) => panic!("review must stage a journal intent, got {other:?}"),
        SpokeResult::Reject(reject) => {
            tx.rollback().await.expect("rollback the refused review");
            return SpokeResult::Reject(reject);
        }
    };
    tx.commit().await.expect("commit the review");

    let mut tx = connection.begin().await.expect("begin the journal read");
    let intent = SqliteMemoryRepository
        .journal_intent(&mut tx, &SpaceId::new("wren"), &receipt_id)
        .await
        .expect("journal intent")
        .expect("the staged receipt holds a journal intent");
    tx.rollback().await.expect("rollback the journal read");
    let owed = intent.targets;
    assert!(!owed.is_empty(), "the staged intent owes file targets");
    for target in &owed {
        let path = root.join(target["path"].as_str().expect("target path"));
        std::fs::create_dir_all(path.parent().expect("target directory"))
            .expect("create the target directory");
        std::fs::write(&path, target["content"].as_str().expect("target content"))
            .expect("publish the target");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read the published target"),
            target["content"].as_str().expect("target content"),
            "the published bytes are the intent's"
        );
    }
    SpokeResult::Ok(receipt_id)
}

/// `settle_receipt` over the competing connection: one caller transaction this connection owns.
async fn settle_receipt_raw(
    connection: &mut SqliteConnection,
    adapter: &MemoryAdapter,
    space: &str,
    receipt_id: &str,
) -> SpokeResult<Value> {
    let mut tx = connection.begin().await.expect("begin the settlement");
    let settled = adapter
        .settle_journal(&mut tx, &SpaceId::new(space), receipt_id)
        .await;
    match settled {
        SpokeResult::Ok(receipt) => {
            tx.commit().await.expect("commit the settlement");
            SpokeResult::Ok(receipt)
        }
        SpokeResult::Reject(reject) => {
            tx.rollback()
                .await
                .expect("rollback the refused settlement");
            SpokeResult::Reject(reject)
        }
    }
}

/// One full retain attempt over the competing connection: stage, publish, settle.
async fn attempt_retain_raw(
    connection: &mut SqliteConnection,
    adapter: &MemoryAdapter,
    caller: &Principal,
    root: &Path,
    candidate_id: &str,
    key: &str,
) -> SpokeResult<(String, String)> {
    let receipt_id =
        match stage_review_raw(connection, adapter, caller, root, candidate_id, key).await {
            SpokeResult::Ok(receipt_id) => receipt_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
    let receipt = match settle_receipt_raw(connection, adapter, "wren", &receipt_id).await {
        SpokeResult::Ok(receipt) => receipt,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    assert_eq!(receipt["status"], json!("committed"));
    let record_id = receipt["result"]["record_ids"][0]
        .as_str()
        .expect("retained record id")
        .to_string();
    SpokeResult::Ok((receipt_id, record_id))
}

/// `recalled` over the competing connection: the same projection, read in a transaction this
/// connection owns.
async fn recalled_raw(
    connection: &mut SqliteConnection,
    adapter: &MemoryAdapter,
    caller: &Principal,
    space: &str,
    selection: Value,
) -> Vec<Value> {
    let mut tx = connection.begin().await.expect("begin the recall");
    let body = match expect_ok(
        adapter
            .recall(
                &mut tx,
                caller,
                json!({
                    "space_id": space,
                    "subject_id": "wren",
                    "selection": selection,
                    "budget": { "max_items": 10 },
                }),
            )
            .await,
        "recall",
    ) {
        MemoryStage::Ready(body) => body,
        other => panic!("recall: expected a ready recall, got {other:?}"),
    };
    tx.rollback().await.expect("rollback the recall");
    body["records"].as_array().expect("records array").clone()
}

#[tokio::test]
async fn competing_handles_retain_one_candidate() {
    let temp = TempDb::new("retain-race");
    let path = temp.database_path();
    let left = MindStore::open(&path).await.expect("open the store");
    let left_connection = left.connection();
    create(&left, "wren", "caller_wren").await;
    let mut right = second_connection(&path).await;
    let caller = principal("caller_wren");
    let adapter = MemoryAdapter::new(false);
    ensure_subject(&left_connection, &adapter, &caller).await;
    let candidate = capture(&left_connection, &adapter, &caller, hearing("cap-race")).await;

    let (left_result, right_result) = tokio::join!(
        attempt_retain(
            &left_connection,
            &adapter,
            &caller,
            temp.root(),
            &candidate,
            "race-left"
        ),
        attempt_retain_raw(
            &mut right,
            &adapter,
            &caller,
            temp.root(),
            &candidate,
            "race-right"
        ),
    );
    let (_, winner) = match (left_result, right_result) {
        (SpokeResult::Ok(retained), SpokeResult::Reject(reject))
        | (SpokeResult::Reject(reject), SpokeResult::Ok(retained)) => {
            assert!(
                matches!(
                    reject.code,
                    SpokeRejectCode::CandidateConsumed | SpokeRejectCode::RevisionConflict
                ) || (reject.code == SpokeRejectCode::InternalError
                    && retry_class(&reject) == "retryable"
                    && reject.message == REFUSED_BEFORE_COMMIT),
                "a competing retention must lose with a competition outcome or the write-lock \
                 refusal, not {reject:?}"
            );
            retained
        }
        _ => panic!("exactly one concurrent retention must win"),
    };

    let mut left_lease = left_connection
        .acquire()
        .await
        .expect("the store's connection");
    for connection in [&mut *left_lease, &mut right] {
        let records = recalled_raw(
            connection,
            &adapter,
            &caller,
            "wren",
            json!({ "mode": "subject_all" }),
        )
        .await;
        assert_eq!(
            record_ids(&records),
            vec![winner.as_str()],
            "the race must leave exactly the winner's record"
        );
        let applied: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM memory_journal WHERE state = 'applied'")
                .fetch_one(&mut *connection)
                .await
                .expect("count applied intents");
        assert_eq!(applied, 1, "exactly one journal intent is applied");
        let pending: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM memory_receipts WHERE status = 'pending'")
                .fetch_one(&mut *connection)
                .await
                .expect("count pending receipts");
        assert_eq!(pending, 0, "no receipt is left pending");
    }
    drop(left_lease);

    left.close().await;
    right.close().await.expect("close the competing connection");
}

#[tokio::test]
async fn competing_settlements_keep_the_pending_pair_atomic() {
    let temp = TempDb::new("settle-race");
    let path = temp.database_path();
    let left = MindStore::open(&path).await.expect("open the store");
    let left_connection = left.connection();
    create(&left, "wren", "caller_wren").await;
    let mut right = second_connection(&path).await;
    let caller = principal("caller_wren");
    let adapter = MemoryAdapter::new(false);
    ensure_subject(&left_connection, &adapter, &caller).await;
    let candidate = capture(&left_connection, &adapter, &caller, hearing("cap-settle")).await;

    let receipt = expect_ok(
        stage_review(
            &left_connection,
            &adapter,
            &caller,
            temp.root(),
            &candidate,
            "settle-left",
        )
        .await,
        "stage the review",
    );
    {
        let mut winner_lease = left_connection
            .acquire()
            .await
            .expect("the store's connection");
        let mut winner_tx = winner_lease
            .begin()
            .await
            .expect("begin the left settlement");
        let mut loser_tx = right.begin().await.expect("begin the competing settlement");
        for tx in [&mut winner_tx, &mut loser_tx] {
            assert_pending_pair(tx, &receipt).await;
        }
        let space = SpaceId::new("wren");

        let settled = expect_ok(
            adapter
                .settle_journal(&mut winner_tx, &space, &receipt)
                .await,
            "settle on the left handle",
        );
        assert_eq!(settled["status"], json!("committed"));
        assert_eq!(settled["receipt_id"], json!(receipt));
        winner_tx
            .commit()
            .await
            .expect("commit the winning settlement");

        match adapter
            .settle_journal(&mut loser_tx, &space, &receipt)
            .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(
                    reject.code,
                    SpokeRejectCode::OutcomeUncertain,
                    "a contended settlement loses without a terminal second outcome: {reject:?}"
                );
                assert_eq!(
                    retry_class(&reject),
                    "uncertain",
                    "the pending pair is already durable, so this is a resolve-before-retry outcome, \
                 not the retryable pre-commit class a failure before any commit reports: {reject:?}"
                );
                assert_eq!(
                    reject.message, REFUSED_BEFORE_COMMIT,
                    "the write lock answered, not the settlement's row predicate: {reject:?}"
                );
            }
            SpokeResult::Ok(body) => panic!(
                "a settlement that observed the pending pair must not replay the winner's commit: \
             {body}"
            ),
        }
        loser_tx
            .rollback()
            .await
            .expect("rollback the losing settlement");
    }

    let replay = expect_ok(
        settle_receipt(&left_connection, &adapter, "wren", &receipt).await,
        "replay the settlement",
    );
    assert_eq!(replay["status"], json!("committed"));
    assert_eq!(replay["receipt_id"], json!(receipt));

    let (state, targets, status): (String, String, String) = sqlx::query_as(
        "SELECT j.state, j.targets_json, r.status FROM memory_journal j \
         JOIN memory_receipts r ON r.receipt_id = j.receipt_id WHERE j.receipt_id = ?",
    )
    .bind(&receipt)
    .fetch_one(
        &mut *left_connection
            .acquire()
            .await
            .expect("the left handle's connection"),
    )
    .await
    .expect("settled pair");
    assert_eq!(state, "applied");
    assert_eq!(targets, "[]");
    assert_eq!(status, "committed");
    let records = recalled(
        &left_connection,
        &adapter,
        &caller,
        "wren",
        json!({ "mode": "subject_all" }),
    )
    .await;
    assert_eq!(records.len(), 1, "settlement applies the retention once");

    left.close().await;
    right.close().await.expect("close the competing connection");
}
