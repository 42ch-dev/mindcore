//! The ingest journal writes a run and its chunks in bounded statements and answers a replay
//! without taking a write transaction.
//!
//! A line-dense source yields one chunk per line, so the journal must not cost one awaited
//! `INSERT` per chunk while `BEGIN IMMEDIATE` holds the tenant's only connection. The count below
//! is a statement count, not a duration: it fails if the writer ever returns to one statement per
//! chunk, and it stays independent of machine speed.

use std::sync::atomic::{AtomicUsize, Ordering};

use mindcore_sqlite::ingest::{self, IngestChunk, RunKey, StartOutcome};
use mindcore_sqlite::MindStore;
use serde_json::json;
use spoke_operations::{SpokeRejectCode, SpokeResult};
use tempfile::TempDir;

const SPACE: &str = "spc_ingest_journal";
const REQUESTER: &str = "p_journal";
const STATE_DECLARED: &str = "declared";

static STATEMENTS: AtomicUsize = AtomicUsize::new(0);

/// The statement counter is process-wide, so the tests in this binary take turns: one test's writes
/// must never land in another test's window.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

/// Counts the driver's per-statement `sqlx::query` events, the only statement-level signal sqlx
/// exposes.
struct StatementCounter;

impl tracing::Subscriber for StatementCounter {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "sqlx::query"
    }

    fn event(&self, _event: &tracing::Event<'_>) {
        STATEMENTS.fetch_add(1, Ordering::Relaxed);
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

fn rejected<T>(result: SpokeResult<T>) -> SpokeRejectCode {
    match result {
        SpokeResult::Reject(reject) => reject.code,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

/// Two documents of one run: `spec.doc_a` in chunks 0 and 1, `spec.doc_b` in chunk 2.
fn perspective_chunks() -> Vec<IngestChunk> {
    [("spec.doc_a", 0), ("spec.doc_a", 1), ("spec.doc_b", 2)]
        .into_iter()
        .map(|(document_id, ordinal)| {
            let start = u64::from(ordinal) * 10;
            IngestChunk {
                chunk_id: format!("chunk_{ordinal:08}"),
                document_id: document_id.to_owned(),
                version: 1,
                ordinal,
                start,
                end: start + 10,
                digest: "a".repeat(64),
                state: STATE_DECLARED.to_owned(),
                extractor_digest: None,
                reviewer_digest: None,
                reason: None,
            }
        })
        .collect()
}

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

/// `count` chunks of one pinned document, in ordinal order.
fn chunks(count: usize) -> Vec<IngestChunk> {
    (0..count)
        .map(|ordinal| {
            let start = u64::try_from(ordinal).expect("ordinal") * 10;
            IngestChunk {
                chunk_id: format!("chunk_{ordinal:08}"),
                document_id: "spec.dense".to_owned(),
                version: 1,
                ordinal: u32::try_from(ordinal).expect("ordinal"),
                start,
                end: start + 10,
                digest: "a".repeat(64),
                state: STATE_DECLARED.to_owned(),
                extractor_digest: None,
                reviewer_digest: None,
                reason: None,
            }
        })
        .collect()
}

#[tokio::test]
async fn an_access_decision_is_journaled_once_on_the_first_chunk_and_survives_a_reopen() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open store");
    let connection = store.connection();
    let manifest = json!({"request_id": "b.perspective"});
    ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-perspective",
        &manifest,
        &"b".repeat(64),
        perspective_chunks(),
    )
    .await);
    let key = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-perspective",
    };
    let decision = json!({"access": "experienced", "anchors": ["第一段"], "date_quote": null});
    let decision_json = decision.to_string();
    let digest = "d".repeat(64);

    ok(ingest::checkpoint_access(&connection, key, "spec.doc_a", &decision_json, &digest).await);
    // The decision is document-wide, so it lands on the first chunk only.
    let landed: Vec<(i64, Option<String>)> = sqlx::query_as(
        "SELECT ordinal, access_json FROM ingest_chunks WHERE run_id = 'run-perspective' \
         ORDER BY ordinal",
    )
    .fetch_all(&mut *connection.acquire().await.expect("the store's connection"))
    .await
    .expect("the chunk rows");
    assert_eq!(landed[0].1.as_deref(), Some(decision_json.as_str()));
    assert_eq!(
        landed[1].1, None,
        "a later chunk of the same document carries no decision"
    );
    assert_eq!(landed[2].1, None, "an undecided document carries none");

    let decisions = ok(ingest::access_checkpoints(&connection, key).await);
    assert_eq!(decisions.len(), 1, "one decided document");
    assert_eq!(decisions[0].document_id, "spec.doc_a");
    assert_eq!(decisions[0].version, 1);
    assert_eq!(decisions[0].output, decision_json);
    assert_eq!(decisions[0].digest, digest);

    // The same reply replays without a write: the row keeps the timestamp the first write set.
    let written_at: String = sqlx::query_scalar(
        "SELECT updated_at FROM ingest_chunks WHERE run_id = 'run-perspective' AND ordinal = 0",
    )
    .fetch_one(&mut *connection.acquire().await.expect("the store's connection"))
    .await
    .expect("the decision's timestamp");
    ok(ingest::checkpoint_access(&connection, key, "spec.doc_a", &decision_json, &digest).await);
    let replayed_at: String = sqlx::query_scalar(
        "SELECT updated_at FROM ingest_chunks WHERE run_id = 'run-perspective' AND ordinal = 0",
    )
    .fetch_one(&mut *connection.acquire().await.expect("the store's connection"))
    .await
    .expect("the replay's timestamp");
    assert_eq!(
        replayed_at, written_at,
        "an identical replay rewrites nothing"
    );

    // Another reply under the same document refuses and leaves the first decision in place.
    let other = json!({"access": "none", "anchors": [], "date_quote": null}).to_string();
    assert_eq!(
        rejected(
            ingest::checkpoint_access(&connection, key, "spec.doc_a", &other, &"e".repeat(64))
                .await
        ),
        SpokeRejectCode::IdempotencyConflict
    );
    assert_eq!(
        ok(ingest::access_checkpoints(&connection, key).await),
        decisions,
        "a refused reply changes no row"
    );

    // Another requester's run id answers the same not-found as an unseen document.
    let stranger = RunKey {
        space_id: SPACE,
        requester: "p_stranger",
        run_id: "run-perspective",
    };
    assert_eq!(
        rejected(
            ingest::checkpoint_access(&connection, stranger, "spec.doc_a", &decision_json, &digest)
                .await
        ),
        SpokeRejectCode::InvalidInput
    );
    assert!(
        ok(ingest::access_checkpoints(&connection, stranger).await).is_empty(),
        "another requester reads no decision"
    );
    assert_eq!(
        rejected(
            ingest::checkpoint_access(
                &connection,
                key,
                "spec.doc_missing",
                &decision_json,
                &digest
            )
            .await
        ),
        SpokeRejectCode::InvalidInput,
        "a document this run never pinned is refused like an unseen one"
    );

    // The decision is durable: a store reopened before the next call still answers it.
    store.close().await;
    let store = MindStore::open(&path).await.expect("reopen the store");
    let connection = store.connection();
    assert_eq!(
        ok(ingest::access_checkpoints(&connection, key).await),
        decisions,
        "the decision survives reopening"
    );
    ok(ingest::checkpoint_access(&connection, key, "spec.doc_a", &decision_json, &digest).await);
    store.close().await;
}

#[tokio::test]
async fn judgment_batches_are_ordered_pinned_and_refuse_a_second_answer() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open store");
    let connection = store.connection();
    let manifest = json!({"request_id": "b.perspective"});
    ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-batches",
        &manifest,
        &"b".repeat(64),
        perspective_chunks(),
    )
    .await);
    let key = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-batches",
    };
    let (i0, o0, od0) = (
        "1".repeat(64),
        json!({"judgments": []}).to_string(),
        "2".repeat(64),
    );
    let (i1, o1, od1) = (
        "3".repeat(64),
        json!({"judgments": [{"target": "cy-c1"}]}).to_string(),
        "4".repeat(64),
    );

    // Ordinal 1 is written first: the read orders by ordinal, not by insertion.
    ok(ingest::checkpoint_batch(&connection, key, 1, &i1, &o1, &od1).await);
    ok(ingest::checkpoint_batch(&connection, key, 0, &i0, &o0, &od0).await);
    let batches = ok(ingest::batch_checkpoints(&connection, key).await);
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].ordinal, 0);
    assert_eq!(batches[0].input_digest, i0);
    assert_eq!(batches[0].output, o0);
    assert_eq!(batches[0].output_digest, od0);
    assert_eq!(batches[1].ordinal, 1, "batches read in ordinal order");

    // An identical replay writes nothing.
    let written_at: String = sqlx::query_scalar(
        "SELECT created_at FROM ingest_batches WHERE run_id = 'run-batches' AND ordinal = 0",
    )
    .fetch_one(&mut *connection.acquire().await.expect("the store's connection"))
    .await
    .expect("the batch's timestamp");
    ok(ingest::checkpoint_batch(&connection, key, 0, &i0, &o0, &od0).await);
    let replayed_at: String = sqlx::query_scalar(
        "SELECT created_at FROM ingest_batches WHERE run_id = 'run-batches' AND ordinal = 0",
    )
    .fetch_one(&mut *connection.acquire().await.expect("the store's connection"))
    .await
    .expect("the replay's timestamp");
    assert_eq!(
        replayed_at, written_at,
        "an identical replay rewrites nothing"
    );

    // Another answer under the same ordinal, and another input pin, both refuse.
    assert_eq!(
        rejected(
            ingest::checkpoint_batch(
                &connection,
                key,
                0,
                &i0,
                &json!({"judgments": [{"target": "other"}]}).to_string(),
                &"5".repeat(64)
            )
            .await
        ),
        SpokeRejectCode::IdempotencyConflict
    );
    assert_eq!(
        rejected(ingest::checkpoint_batch(&connection, key, 0, &"6".repeat(64), &o0, &od0).await),
        SpokeRejectCode::IdempotencyConflict
    );
    assert_eq!(
        ok(ingest::batch_checkpoints(&connection, key).await),
        batches,
        "a refused batch changes no row"
    );

    // Another requester's run id is refused and reads nothing; so is an unseen run id.
    let stranger = RunKey {
        space_id: SPACE,
        requester: "p_stranger",
        run_id: "run-batches",
    };
    assert_eq!(
        rejected(ingest::checkpoint_batch(&connection, stranger, 0, &i0, &o0, &od0).await),
        SpokeRejectCode::InvalidInput
    );
    assert!(
        ok(ingest::batch_checkpoints(&connection, stranger).await).is_empty(),
        "another requester reads no batch"
    );
    let unseen = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-unseen",
    };
    assert_eq!(
        rejected(ingest::checkpoint_batch(&connection, unseen, 0, &i0, &o0, &od0).await),
        SpokeRejectCode::InvalidInput
    );

    // The batches are durable and still replay after reopening.
    store.close().await;
    let store = MindStore::open(&path).await.expect("reopen the store");
    let connection = store.connection();
    assert_eq!(
        ok(ingest::batch_checkpoints(&connection, key).await),
        batches,
        "the batches survive reopening"
    );
    ok(ingest::checkpoint_batch(&connection, key, 0, &i0, &o0, &od0).await);
    store.close().await;
}

#[tokio::test]
async fn a_many_chunk_run_writes_in_bounded_statements_and_replays_read_only() {
    let _serial = serial().await;
    tracing::subscriber::set_global_default(StatementCounter).expect("install statement counter");
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open store");
    let connection = store.connection();
    let manifest = json!({"request_id": "b.journal", "sources": ["spec.dense"]});

    let before = STATEMENTS.load(Ordering::Relaxed);
    let created = ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-dense",
        &manifest,
        &"b".repeat(64),
        chunks(1_000),
    )
    .await);
    let statements = STATEMENTS.load(Ordering::Relaxed) - before;
    assert!(
        matches!(created, StartOutcome::Created(_)),
        "the run is journaled"
    );
    // 1,000 chunks cost a handful of statements: the replay read, the identity recheck, the run
    // row and one batched insert per 500 chunk rows. A per-chunk insert would need at least 1,000.
    // Both bounds are asserted: an upper bound alone would also pass if the counter observed
    // nothing, so a live counter must report at least the four statements above.
    assert!(
        (4..20).contains(&statements),
        "1,000 chunks were journaled in {statements} statements; the writer is per-chunk again or \
         the statement counter is observing nothing"
    );

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ingest_chunks")
        .fetch_one(&mut *connection.acquire().await.expect("the store's connection"))
        .await
        .expect("the chunk rows");
    assert_eq!(rows, 1_000, "every chunk row is written");

    // The replay takes the read path: the same run and manifest answer the journaled run, and no
    // row changes.
    let before = STATEMENTS.load(Ordering::Relaxed);
    let replayed = ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-dense",
        &manifest,
        &"b".repeat(64),
        chunks(1_000),
    )
    .await);
    let replay_statements = STATEMENTS.load(Ordering::Relaxed) - before;
    assert!(
        matches!(replayed, StartOutcome::Existing(_)),
        "the replay answers the journaled run"
    );
    assert!(
        (1..=3).contains(&replay_statements),
        "the replay read {replay_statements} statements; it must answer from the read path \
         through a live counter, never the write transaction"
    );
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ingest_chunks")
        .fetch_one(&mut *connection.acquire().await.expect("the store's connection"))
        .await
        .expect("the chunk rows");
    assert_eq!(rows, 1_000, "the replay wrote no chunk row");

    // A different manifest under the same run id conflicts and writes nothing.
    let before = STATEMENTS.load(Ordering::Relaxed);
    let conflicted = ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-dense",
        &json!({"request_id": "b.other"}),
        &"c".repeat(64),
        chunks(1),
    )
    .await);
    let conflict_statements = STATEMENTS.load(Ordering::Relaxed) - before;
    assert!(matches!(conflicted, StartOutcome::Conflict));
    assert!(
        (1..=3).contains(&conflict_statements),
        "a conflict answered in {conflict_statements} statements; it also answers from the read \
         path through a live counter, not the writer"
    );

    // All-or-none: a run whose span does not fit the journal leaves no run and no chunk row.
    let mut broken = chunks(2);
    broken[0].start = u64::MAX;
    broken[0].end = u64::MAX;
    let refused = ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-broken",
        &manifest,
        &"b".repeat(64),
        broken,
    )
    .await;
    assert!(refused.is_reject(), "the overflow refuses the run");
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ingest_runs")
        .fetch_one(&mut *connection.acquire().await.expect("the store's connection"))
        .await
        .expect("the run rows");
    assert_eq!(runs, 1, "only the first run exists");
}
