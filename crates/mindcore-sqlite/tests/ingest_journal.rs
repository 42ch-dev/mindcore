//! The ingest journal writes a run and its chunks in bounded statements and answers a replay
//! without taking a write transaction.
//!
//! A line-dense source yields one chunk per line, so the journal must not cost one awaited
//! `INSERT` per chunk while `BEGIN IMMEDIATE` holds the tenant's only connection. The count below
//! is a statement count, not a duration: it fails if the writer ever returns to one statement per
//! chunk, and it stays independent of machine speed.

use std::sync::atomic::{AtomicUsize, Ordering};

use mindcore_sqlite::ingest::{
    self, AccessCheckpoint, IngestChunk, ProposalRow, RunKey, StartOutcome,
};
use mindcore_sqlite::MindStore;
use serde_json::json;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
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

fn refused<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn reason(refusal: &SpokeReject) -> Option<&str> {
    refusal
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(|reason| reason.as_str())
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

#[tokio::test]
async fn a_run_listing_is_bounded_ordered_and_answers_only_its_requesters() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open store");
    let connection = store.connection();
    let manifest = json!({"request_id": "b.list", "methodology_version": ingest::PERSPECTIVE_METHODOLOGY_VERSION});
    ok(ingest::start_exclusive(
        &connection,
        SPACE,
        REQUESTER,
        "run-docs",
        &manifest,
        &"a".repeat(64),
        perspective_chunks(),
    )
    .await);
    let key = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-docs",
    };
    ok(ingest::set_chunk_state(&connection, key, "chunk_00000000", "committed", None).await);
    ok(ingest::set_chunk_state(
        &connection,
        key,
        "chunk_00000001",
        "rejected",
        Some("nothing to record"),
    )
    .await);

    // The same run id under another requester and another Mind is not this requester's listing.
    let foreign = json!({"request_id": "b.foreign"});
    ok(ingest::start(
        &connection,
        SPACE,
        "p_stranger",
        "run-docs",
        &foreign,
        &"b".repeat(64),
        Vec::new(),
    )
    .await);
    ok(ingest::start(
        &connection,
        "spc_other",
        REQUESTER,
        "run-docs",
        &foreign,
        &"c".repeat(64),
        Vec::new(),
    )
    .await);

    let listed = ok(ingest::runs(&connection, SPACE, REQUESTER, "mindcore-source-memory-v1").await);
    assert_eq!(listed.len(), 1, "only this requester's runs on this Mind");
    assert_eq!(listed[0].run_id, "run-docs");
    assert_eq!(listed[0].state, STATE_DECLARED);
    assert_eq!(listed[0].manifest, manifest);
    assert_eq!(listed[0].total_documents, 2);
    assert_eq!(
        listed[0].settled_documents, 1,
        "two committed-or-rejected chunks settle one document; the declared one does not"
    );

    // The bound keeps the newest runs: the older run-docs falls off once it is exceeded.
    for index in 0..ingest::RUN_LIST_LIMIT {
        let run_id = format!("run-fill-{index:04}");
        ok(ingest::start(
            &connection,
            SPACE,
            REQUESTER,
            &run_id,
            &json!({"request_id": run_id}),
            &"d".repeat(64),
            Vec::new(),
        )
        .await);
    }
    let listed = ok(ingest::runs(&connection, SPACE, REQUESTER, "mindcore-source-memory-v1").await);
    assert_eq!(
        listed.len(),
        usize::try_from(ingest::RUN_LIST_LIMIT).expect("the limit fits a length")
    );
    assert_eq!(
        listed[0].run_id,
        format!("run-fill-{:04}", ingest::RUN_LIST_LIMIT - 1),
        "the newest run comes first"
    );
    assert!(
        !listed.iter().any(|run| run.run_id == "run-docs"),
        "the oldest run is past the listing bound"
    );
    // The order and the bound are stable across reads and survive reopening.
    assert_eq!(
        ok(ingest::runs(&connection, SPACE, REQUESTER, "mindcore-source-memory-v1").await),
        listed
    );
    store.close().await;
    let store = MindStore::open(&path).await.expect("reopen the store");
    let connection = store.connection();
    assert_eq!(
        ok(ingest::runs(&connection, SPACE, REQUESTER, "mindcore-source-memory-v1").await),
        listed
    );
    store.close().await;
}

#[tokio::test]
async fn an_unfinished_run_stays_listed_behind_newer_v1_pressure() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open store");
    let connection = store.connection();
    let perspective = "mindcore-perspective-v2";
    let active = json!({"request_id": "b.active", "methodology_version": perspective});
    ok(ingest::start_exclusive(
        &connection,
        SPACE,
        REQUESTER,
        "run-active",
        &active,
        &"a".repeat(64),
        perspective_chunks(),
    )
    .await);
    // The still-supported v1 entry point can journal more newer runs of either state than the
    // listing bound: the unfinished perspective run must stay discoverable above both.
    let pressure = ingest::RUN_LIST_LIMIT + 1;
    let v1 = json!({"request_id": "b.fill", "methodology_version": "mindcore-source-memory-v1"});
    for index in 0..pressure {
        let run_id = format!("run-v1-finished-{index:04}");
        ok(ingest::start(
            &connection,
            SPACE,
            REQUESTER,
            &run_id,
            &v1,
            &"b".repeat(64),
            Vec::new(),
        )
        .await);
        ok(ingest::finish(
            &connection,
            RunKey {
                space_id: SPACE,
                requester: REQUESTER,
                run_id: &run_id,
            },
            "completed",
            &json!({"run_id": run_id}),
        )
        .await);
    }
    for index in 0..pressure {
        let run_id = format!("run-v1-open-{index:04}");
        ok(ingest::start(
            &connection,
            SPACE,
            REQUESTER,
            &run_id,
            &v1,
            &"c".repeat(64),
            Vec::new(),
        )
        .await);
    }

    let listed = ok(ingest::runs(&connection, SPACE, REQUESTER, perspective).await);
    assert_eq!(
        listed.len(),
        usize::try_from(ingest::RUN_LIST_LIMIT).expect("the limit fits a length")
    );
    assert_eq!(
        listed[0].run_id, "run-active",
        "the unfinished perspective run stays listed ahead of more than the bound of newer v1 runs in either state"
    );
    assert_eq!(listed[0].state, STATE_DECLARED);
    assert_eq!(
        listed[1].run_id,
        format!("run-v1-open-{:04}", pressure - 1),
        "the other runs stay newest first"
    );
    assert!(
        listed[1..].iter().all(|run| run.state == STATE_DECLARED),
        "the newest window is filled by the newer unfinished v1 runs"
    );
    // The order and the bound survive reopening.
    store.close().await;
    let store = MindStore::open(&path).await.expect("reopen the store");
    let connection = store.connection();
    assert_eq!(
        ok(ingest::runs(&connection, SPACE, REQUESTER, perspective).await),
        listed
    );
    store.close().await;
}

#[tokio::test]
async fn one_documents_access_decision_is_read_by_point_and_a_corrupt_one_is_not_empty() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open store");
    let connection = store.connection();
    let manifest = json!({"request_id": "b.point"});
    ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-point",
        &manifest,
        &"a".repeat(64),
        perspective_chunks(),
    )
    .await);
    let key = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-point",
    };
    let decision = json!({"access": "experienced", "anchors": ["第一段"], "date_quote": null});
    let decision_json = decision.to_string();
    let digest = "d".repeat(64);
    ok(ingest::checkpoint_access(&connection, key, "spec.doc_a", &decision_json, &digest).await);

    let decided = AccessCheckpoint {
        document_id: "spec.doc_a".to_owned(),
        version: 1,
        output: decision_json.clone(),
        digest: digest.clone(),
    };
    assert_eq!(
        ok(ingest::access_checkpoint(&connection, key, "spec.doc_a").await),
        Some(decided.clone()),
        "the point read answers the document's decision and its pinned version"
    );
    // A pinned but undecided document, an unseen document, another requester's run and another
    // Mind all read as no answer; none of them exposes a checkpoint.
    assert_eq!(
        ok(ingest::access_checkpoint(&connection, key, "spec.doc_b").await),
        None,
        "a pinned but undecided document is no answer"
    );
    assert_eq!(
        ok(ingest::access_checkpoint(&connection, key, "spec.doc_missing").await),
        None,
        "a document this run never pinned is no answer"
    );
    let stranger = RunKey {
        space_id: SPACE,
        requester: "p_stranger",
        run_id: "run-point",
    };
    assert_eq!(
        ok(ingest::access_checkpoint(&connection, stranger, "spec.doc_a").await),
        None,
        "another requester reads no decision"
    );
    let other_mind = RunKey {
        space_id: "spc_other",
        requester: REQUESTER,
        run_id: "run-point",
    };
    assert_eq!(
        ok(ingest::access_checkpoint(&connection, other_mind, "spec.doc_a").await),
        None,
        "another Mind reads no decision"
    );

    // The decision is durable: a reopened store answers it identically.
    store.close().await;
    let store = MindStore::open(&path).await.expect("reopen the store");
    let connection = store.connection();
    assert_eq!(
        ok(ingest::access_checkpoint(&connection, key, "spec.doc_a").await),
        Some(decided),
        "the decision survives reopening"
    );

    // A decision whose digest was lost is a corrupt checkpoint, not an undecided document: asking
    // again could overwrite what is already journaled, so the read refuses instead of answering
    // `None`.
    let corrupted = sqlx::query(
        "UPDATE ingest_chunks SET access_digest = NULL \
         WHERE space_id = ? AND requester = ? AND run_id = ? AND document_id = ? \
           AND access_json IS NOT NULL",
    )
    .bind(SPACE)
    .bind(REQUESTER)
    .bind("run-point")
    .bind("spec.doc_a")
    .execute(&mut *connection.acquire().await.expect("the store's connection"))
    .await
    .expect("corrupt the checkpoint");
    assert_eq!(corrupted.rows_affected(), 1);
    assert_eq!(
        rejected(ingest::access_checkpoint(&connection, key, "spec.doc_a").await),
        SpokeRejectCode::InternalError,
        "a decision without its digest is corrupt, not empty"
    );
    // The other half is equally corrupt: an orphan digest must not read as an undecided document
    // whose next decision would overwrite the pinned record.
    let corrupted = sqlx::query(
        "UPDATE ingest_chunks SET access_json = NULL, access_digest = ? \
         WHERE space_id = ? AND requester = ? AND run_id = ? AND document_id = ? \
           AND ordinal = (SELECT MIN(ordinal) FROM ingest_chunks \
                          WHERE space_id = ? AND requester = ? AND run_id = ? \
                            AND document_id = ?)",
    )
    .bind(&digest)
    .bind(SPACE)
    .bind(REQUESTER)
    .bind("run-point")
    .bind("spec.doc_a")
    .bind(SPACE)
    .bind(REQUESTER)
    .bind("run-point")
    .bind("spec.doc_a")
    .execute(&mut *connection.acquire().await.expect("the store's connection"))
    .await
    .expect("corrupt the checkpoint");
    assert_eq!(corrupted.rows_affected(), 1);
    assert_eq!(
        rejected(ingest::access_checkpoint(&connection, key, "spec.doc_a").await),
        SpokeRejectCode::InternalError,
        "a digest without its decision is corrupt, not empty"
    );
    store.close().await;
}

#[tokio::test]
async fn one_unfinished_perspective_run_refuses_without_naming_its_identifier() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open store");
    let connection = store.connection();
    let perspective = "mindcore-perspective-v2";
    let v2 = json!({"request_id": "b.v2", "methodology_version": perspective});
    let v1 = json!({"request_id": "b.v1", "methodology_version": "mindcore-source-memory-v1"});

    assert!(
        !ok(ingest::has_unfinished_run(&connection, SPACE, perspective).await),
        "a Mind that hosted no run has no unfinished perspective run"
    );
    // A guard needs a manifest that names its methodology; nothing is journaled without one.
    assert_eq!(
        refused(
            ingest::start_exclusive(
                &connection,
                SPACE,
                REQUESTER,
                "run-untyped",
                &json!({"request_id": "b.none"}),
                &"a".repeat(64),
                Vec::new(),
            )
            .await
        )
        .code,
        SpokeRejectCode::InvalidInput
    );

    // A v1 run on the same Mind is not the perspective run.
    ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-v1",
        &v1,
        &"a".repeat(64),
        Vec::new(),
    )
    .await);
    // The plain entry point refuses the perspective methodology and writes nothing, while the
    // alternate (v1) methodology above keeps working through it.
    let refusal = refused(
        ingest::start(
            &connection,
            SPACE,
            REQUESTER,
            "run-v2-plain",
            &v2,
            &"a".repeat(64),
            Vec::new(),
        )
        .await,
    );
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert!(
        ok(ingest::status(&connection, SPACE, REQUESTER, "run-v2-plain").await).is_none(),
        "the refused plain start wrote no run"
    );
    assert!(!ok(ingest::has_unfinished_run(
        &connection,
        SPACE,
        perspective
    )
    .await));

    // The first perspective run journals under the guard.
    assert!(matches!(
        ok(ingest::start_exclusive(
            &connection,
            SPACE,
            REQUESTER,
            "run-v2",
            &v2,
            &"b".repeat(64),
            Vec::new(),
        )
        .await),
        StartOutcome::Created(_)
    ));
    assert!(ok(ingest::has_unfinished_run(
        &connection,
        SPACE,
        perspective
    )
    .await));
    assert!(
        !ok(ingest::has_unfinished_run(&connection, "spc_other", perspective).await),
        "another Mind is unaffected"
    );
    // Its own replay answers the journaled run, never the guard.
    assert!(matches!(
        ok(ingest::start_exclusive(
            &connection,
            SPACE,
            REQUESTER,
            "run-v2",
            &v2,
            &"b".repeat(64),
            Vec::new(),
        )
        .await),
        StartOutcome::Existing(_)
    ));

    // Another requester cannot journal one while it is unfinished, and the refusal names no run.
    let refusal = refused(
        ingest::start_exclusive(
            &connection,
            SPACE,
            "p_stranger",
            "run-other",
            &v2,
            &"c".repeat(64),
            Vec::new(),
        )
        .await,
    );
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refusal), Some(ingest::RUN_IN_PROGRESS));
    assert!(
        !format!("{refusal:?}").contains("run-v2"),
        "no unfinished run's identifier crosses this boundary"
    );
    assert!(
        ok(ingest::status(&connection, SPACE, "p_stranger", "run-other").await).is_none(),
        "the refused start wrote no run"
    );

    // The older entry point keeps its behavior: a v1 run journals while the perspective run is open.
    ok(ingest::start(
        &connection,
        SPACE,
        "p_stranger",
        "run-v1-b",
        &v1,
        &"d".repeat(64),
        Vec::new(),
    )
    .await);

    // Finishing the run releases the guard; a second perspective run is then admitted.
    let key = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-v2",
    };
    ok(ingest::finish(&connection, key, "completed", &json!({"run_id": "run-v2"})).await);
    assert!(!ok(ingest::has_unfinished_run(
        &connection,
        SPACE,
        perspective
    )
    .await));
    assert!(matches!(
        ok(ingest::start_exclusive(
            &connection,
            SPACE,
            "p_stranger",
            "run-other",
            &v2,
            &"c".repeat(64),
            Vec::new(),
        )
        .await),
        StartOutcome::Created(_)
    ));
    // The guard is the space's, not the requester's: the new op cannot start a third run.
    let refusal = refused(
        ingest::start_exclusive(
            &connection,
            SPACE,
            REQUESTER,
            "run-third",
            &v2,
            &"e".repeat(64),
            Vec::new(),
        )
        .await,
    );
    assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&refusal), Some(ingest::RUN_IN_PROGRESS));
    assert_eq!(
        ok(ingest::status(&connection, SPACE, REQUESTER, "run-third").await),
        None
    );

    // Every terminal state releases the guard, not only `completed`: a run that ends partial or
    // failed left no work open, so the Mind can accept the next perspective run.
    let other_key = RunKey {
        space_id: SPACE,
        requester: "p_stranger",
        run_id: "run-other",
    };
    ok(ingest::finish(
        &connection,
        other_key,
        "partial",
        &json!({"run_id": "run-other"}),
    )
    .await);
    assert!(!ok(ingest::has_unfinished_run(
        &connection,
        SPACE,
        perspective
    )
    .await));
    assert!(matches!(
        ok(ingest::start_exclusive(
            &connection,
            SPACE,
            REQUESTER,
            "run-after-partial",
            &v2,
            &"f".repeat(64),
            Vec::new(),
        )
        .await),
        StartOutcome::Created(_)
    ));
    let after_partial = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-after-partial",
    };
    ok(ingest::finish(
        &connection,
        after_partial,
        "failed",
        &json!({"run_id": "run-after-partial"}),
    )
    .await);
    assert!(!ok(ingest::has_unfinished_run(
        &connection,
        SPACE,
        perspective
    )
    .await));
    assert!(matches!(
        ok(ingest::start_exclusive(
            &connection,
            SPACE,
            REQUESTER,
            "run-after-failed",
            &v2,
            &"a1".repeat(32),
            Vec::new(),
        )
        .await),
        StartOutcome::Created(_)
    ));
    store.close().await;
}

#[tokio::test]
async fn the_store_owner_settles_an_abandoned_perspective_run_offline() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    let store = MindStore::open(&path).await.expect("open store");
    let connection = store.connection();
    let perspective = ingest::PERSPECTIVE_METHODOLOGY_VERSION;
    let v2 = json!({"request_id": "b.abandon", "methodology_version": perspective});
    let v1 = json!({"request_id": "b.v1", "methodology_version": "mindcore-source-memory-v1"});
    ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-v1-old",
        &v1,
        &"a".repeat(64),
        Vec::new(),
    )
    .await);
    ok(ingest::start_exclusive(
        &connection,
        SPACE,
        REQUESTER,
        "run-lost",
        &v2,
        &"b".repeat(64),
        perspective_chunks(),
    )
    .await);
    let lost = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-lost",
    };

    // Another requester's key matches no row: the refusal is the absent-run refusal and the
    // perspective run keeps its state.
    let stranger = RunKey {
        space_id: SPACE,
        requester: "p_stranger",
        run_id: "run-lost",
    };
    assert_eq!(
        refused(ingest::abandon_run_offline(&connection, stranger).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        ok(ingest::status(&connection, SPACE, REQUESTER, "run-lost").await).map(|run| run.state),
        Some(STATE_DECLARED.to_owned())
    );
    // A v1 run is never a target of the perspective release.
    let v1_key = RunKey {
        space_id: SPACE,
        requester: REQUESTER,
        run_id: "run-v1-old",
    };
    assert_eq!(
        refused(ingest::abandon_run_offline(&connection, v1_key).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        ok(ingest::status(&connection, SPACE, REQUESTER, "run-v1-old").await).map(|run| run.state),
        Some(STATE_DECLARED.to_owned())
    );

    // The offline owner settles the abandoned run and its facts stay.
    ok(ingest::abandon_run_offline(&connection, lost).await);
    let settled = ok(ingest::status(&connection, SPACE, REQUESTER, "run-lost").await)
        .expect("the settled run");
    assert_eq!(settled.state, "failed");
    assert_eq!(settled.report, Some(json!({"abandoned": true})));
    assert_eq!(settled.manifest, v2);
    assert_eq!(settled.chunks.len(), 3, "the chunks are retained");
    assert!(!ok(ingest::has_unfinished_run(
        &connection,
        SPACE,
        perspective
    )
    .await));

    // A terminal target is untouched by a second call.
    assert_eq!(
        refused(ingest::abandon_run_offline(&connection, lost).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        ok(ingest::status(&connection, SPACE, REQUESTER, "run-lost").await),
        Some(settled.clone())
    );

    // The Mind admits the next perspective run; a stale call for the settled identity leaves it
    // and its state alone.
    let next = json!({"request_id": "b.next", "methodology_version": perspective});
    assert!(matches!(
        ok(ingest::start_exclusive(
            &connection,
            SPACE,
            REQUESTER,
            "run-next",
            &next,
            &"c".repeat(64),
            Vec::new(),
        )
        .await),
        StartOutcome::Created(_)
    ));
    assert_eq!(
        refused(ingest::abandon_run_offline(&connection, lost).await).code,
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(
        ok(ingest::status(&connection, SPACE, REQUESTER, "run-next").await).map(|run| run.state),
        Some(STATE_DECLARED.to_owned())
    );
    assert!(ok(ingest::has_unfinished_run(
        &connection,
        SPACE,
        perspective
    )
    .await));

    // Prior history persists: the abandoned run stays readable in the bounded listing.
    let listed = ok(ingest::runs(&connection, SPACE, REQUESTER, perspective).await);
    let old = listed
        .iter()
        .find(|run| run.run_id == "run-lost")
        .expect("the abandoned run stays listed");
    assert_eq!(old.state, "failed");
    assert_eq!(old.total_documents, 2);
    store.close().await;
}

/// One committed proposal naming `record_id`, as a settlement pass journals it.
fn committed(proposal_id: &str, chunk_id: &str, text: &str, record_id: &str) -> ProposalRow {
    ProposalRow {
        proposal_id: proposal_id.to_owned(),
        chunk_id: chunk_id.to_owned(),
        claim_index: 0,
        kind: "observation".to_owned(),
        text: text.to_owned(),
        anchor: json!({
            "document_id": "spec.dense",
            "version": 1,
            "chunk_id": chunk_id,
            "byte_start": 0,
            "byte_end": 1,
            "digest": "a".repeat(64),
        }),
        extractor_digest: "b".repeat(64),
        reviewer_digest: Some("c".repeat(64)),
        action: Some("accept".to_owned()),
        reviewer_reason: Some("supported".to_owned()),
        outcome: "committed".to_owned(),
        detail: None,
        retryable: false,
        candidate_id: None,
        capture_receipt_id: None,
        review_receipt_id: None,
        record_ids: vec![record_id.to_owned()],
        decision: None,
    }
}

/// Journal one perspective run and its chunks; the caller settles and finishes it.
async fn start_perspective(
    connection: &mindcore_sqlite::ConnectionHandle,
    space: &str,
    requester: &str,
    run_id: &str,
    chunks: Vec<IngestChunk>,
) {
    let manifest = json!({ "methodology_version": ingest::PERSPECTIVE_METHODOLOGY_VERSION });
    ok(ingest::start_exclusive(
        connection,
        space,
        requester,
        run_id,
        &manifest,
        &"d".repeat(64),
        chunks,
    )
    .await);
}

async fn finish_run(
    connection: &mindcore_sqlite::ConnectionHandle,
    space: &str,
    requester: &str,
    run_id: &str,
) {
    ok(ingest::finish(
        connection,
        RunKey {
            space_id: space,
            requester,
            run_id,
        },
        "completed",
        &json!({}),
    )
    .await);
}

async fn propose(
    connection: &mindcore_sqlite::ConnectionHandle,
    space: &str,
    requester: &str,
    run_id: &str,
    proposal: &ProposalRow,
) {
    ok(ingest::record_proposal(
        connection,
        RunKey {
            space_id: space,
            requester,
            run_id,
        },
        proposal,
    )
    .await);
}

#[tokio::test]
async fn a_settled_fact_page_crosses_empty_runs_and_answers_newest_first() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let store = MindStore::open(&dir.path().join("authority.sqlite3"))
        .await
        .expect("open store");
    let connection = store.connection();

    // The oldest settlement of the Mind.
    start_perspective(&connection, SPACE, REQUESTER, "run-old", chunks(1)).await;
    propose(
        &connection,
        SPACE,
        REQUESTER,
        "run-old",
        &committed("p_old", "chunk_00000000", "第一段", "rec_old"),
    )
    .await;
    finish_run(&connection, SPACE, REQUESTER, "run-old").await;

    // 51 later perspective runs with no settlement at all.
    for ordinal in 0..51 {
        let run_id = format!("run-empty-{ordinal:02}");
        start_perspective(&connection, SPACE, REQUESTER, &run_id, chunks(1)).await;
        finish_run(&connection, SPACE, REQUESTER, &run_id).await;
    }

    // A later run settles more facts than one page carries.
    start_perspective(&connection, SPACE, REQUESTER, "run-new", chunks(1)).await;
    for ordinal in 0..40 {
        propose(
            &connection,
            SPACE,
            REQUESTER,
            "run-new",
            &committed(
                &format!("p_new_{ordinal:03}"),
                "chunk_00000000",
                &format!("第{ordinal}段"),
                &format!("rec_new_{ordinal:03}"),
            ),
        )
        .await;
    }
    finish_run(&connection, SPACE, REQUESTER, "run-new").await;

    // The first page is the newest settlement the run window cannot hide.
    let (first, cursor) = ok(ingest::settled_facts(&connection, SPACE, None).await);
    assert_eq!(first.len() as i64, ingest::SETTLED_FACT_PAGE);
    assert_eq!(first[0].record_id, "rec_new_039");
    assert_eq!(first[0].text, "第39段");
    let cursor = cursor.expect("a full page continues");

    // The next page finishes the later run and still reaches the oldest settlement.
    let (second, cursor) = ok(ingest::settled_facts(&connection, SPACE, Some(&cursor)).await);
    assert_eq!(second.len(), 9);
    assert_eq!(second[0].record_id, "rec_new_007");
    assert_eq!(second[8].record_id, "rec_old");
    assert!(cursor.is_none(), "the last page ends the walk");

    // The requested fact resolves outside both the run window and the first page.
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_old").await),
        Some(ingest::SettledFact {
            record_id: "rec_old".to_owned(),
            text: "第一段".to_owned(),
        })
    );
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_new_000").await),
        Some(ingest::SettledFact {
            record_id: "rec_new_000".to_owned(),
            text: "第0段".to_owned(),
        })
    );
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_unknown").await),
        None
    );
    store.close().await;
}

#[tokio::test]
async fn one_runs_settlements_answer_newest_first_under_ties() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let store = MindStore::open(&dir.path().join("authority.sqlite3"))
        .await
        .expect("open store");
    let connection = store.connection();
    start_perspective(&connection, SPACE, REQUESTER, "run-single", chunks(1)).await;
    for ordinal in 0..70 {
        propose(
            &connection,
            SPACE,
            REQUESTER,
            "run-single",
            &committed(
                &format!("p{ordinal:03}"),
                "chunk_00000000",
                &format!("第{ordinal}段"),
                &format!("rec{ordinal:03}"),
            ),
        )
        .await;
    }
    finish_run(&connection, SPACE, REQUESTER, "run-single").await;
    // Equal settlement instants: the proposal id alone decides the order.
    sqlx::query(
        "UPDATE ingest_proposals SET updated_at = '2026-12-01T00:00:00Z' WHERE space_id = ?",
    )
    .bind(SPACE)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the settlements share one instant");

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let (page, next) = ok(ingest::settled_facts(&connection, SPACE, cursor.as_ref()).await);
        seen.extend(page.into_iter().map(|fact| fact.record_id));
        match next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let expected: Vec<String> = (0..70)
        .rev()
        .map(|ordinal| format!("rec{ordinal:03}"))
        .collect();
    assert_eq!(
        seen, expected,
        "every settlement is answered exactly once, newest first"
    );
    store.close().await;
}

#[tokio::test]
async fn only_committed_perspective_facts_of_this_space_are_candidates() {
    let _serial = serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let store = MindStore::open(&dir.path().join("authority.sqlite3"))
        .await
        .expect("open store");
    let connection = store.connection();

    start_perspective(&connection, SPACE, REQUESTER, "run-a", chunks(1)).await;
    propose(
        &connection,
        SPACE,
        REQUESTER,
        "run-a",
        &committed("p_committed", "chunk_00000000", "已结算", "rec_committed"),
    )
    .await;
    let mut pending = committed("p_pending", "chunk_00000000", "待定", "rec_pending");
    pending.outcome = "pending".to_owned();
    pending.retryable = true;
    propose(&connection, SPACE, REQUESTER, "run-a", &pending).await;
    let mut rejected = committed("p_rejected", "chunk_00000000", "被拒", "rec_rejected");
    rejected.outcome = "rejected".to_owned();
    rejected.action = Some("reject".to_owned());
    propose(&connection, SPACE, REQUESTER, "run-a", &rejected).await;
    finish_run(&connection, SPACE, REQUESTER, "run-a").await;

    // Another writer of the same space: its committed artifact is a candidate too.
    start_perspective(&connection, SPACE, "p_other", "run-other", chunks(1)).await;
    propose(
        &connection,
        SPACE,
        "p_other",
        "run-other",
        &committed("p_other", "chunk_00000000", "他人结算", "rec_other"),
    )
    .await;
    finish_run(&connection, SPACE, "p_other", "run-other").await;

    // A v1 run's committed proposal is not a perspective settlement.
    ok(ingest::start(
        &connection,
        SPACE,
        REQUESTER,
        "run-v1",
        &json!({ "request_id": "v1" }),
        &"e".repeat(64),
        chunks(1),
    )
    .await);
    propose(
        &connection,
        SPACE,
        REQUESTER,
        "run-v1",
        &committed("p_v1", "chunk_00000000", "旧方法学", "rec_v1"),
    )
    .await;
    finish_run(&connection, SPACE, REQUESTER, "run-v1").await;

    // Another Mind's settlement never appears in this Mind's candidates.
    start_perspective(&connection, "spc_another", REQUESTER, "run-b", chunks(1)).await;
    propose(
        &connection,
        "spc_another",
        REQUESTER,
        "run-b",
        &committed("p_b", "chunk_00000000", "另一个 Mind", "rec_foreign"),
    )
    .await;
    finish_run(&connection, "spc_another", REQUESTER, "run-b").await;

    let (page, _) = ok(ingest::settled_facts(&connection, SPACE, None).await);
    let ids: Vec<&str> = page.iter().map(|fact| fact.record_id.as_str()).collect();
    assert_eq!(ids, ["rec_other", "rec_committed"]);
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_foreign").await),
        None
    );
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_rejected").await),
        None
    );
    store.close().await;
}
