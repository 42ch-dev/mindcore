//! The ingest journal writes a run and its chunks in bounded statements and answers a replay
//! without taking a write transaction.
//!
//! A line-dense source yields one chunk per line, so the journal must not cost one awaited
//! `INSERT` per chunk while `BEGIN IMMEDIATE` holds the tenant's only connection. The count below
//! is a statement count, not a duration: it fails if the writer ever returns to one statement per
//! chunk, and it stays independent of machine speed.

use std::sync::atomic::{AtomicUsize, Ordering};

use mindcore_sqlite::ingest::{self, IngestChunk, StartOutcome};
use mindcore_sqlite::MindStore;
use serde_json::json;
use spoke_operations::SpokeResult;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{ConnectOptions, SqlitePool};
use tempfile::TempDir;

const SPACE: &str = "spc_ingest_journal";
const REQUESTER: &str = "p_journal";
const STATE_DECLARED: &str = "declared";

static STATEMENTS: AtomicUsize = AtomicUsize::new(0);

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

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

/// A logging pool over an already-migrated store file, so every statement is observable.
async fn logging_pool(path: &std::path::Path) -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .foreign_keys(true)
                .log_statements(log::LevelFilter::Debug),
        )
        .await
        .expect("open logging pool")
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
async fn a_many_chunk_run_writes_in_bounded_statements_and_replays_read_only() {
    tracing::subscriber::set_global_default(StatementCounter).expect("install statement counter");
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("authority.sqlite3");
    MindStore::open(&path)
        .await
        .expect("open store")
        .close()
        .await;
    let pool = logging_pool(&path).await;
    let manifest = json!({"request_id": "b.journal", "sources": ["spec.dense"]});

    let before = STATEMENTS.load(Ordering::Relaxed);
    let created = ok(ingest::start(
        &pool,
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
        .fetch_one(&pool)
        .await
        .expect("the chunk rows");
    assert_eq!(rows, 1_000, "every chunk row is written");

    // The replay takes the read path: the same run and manifest answer the journaled run, and no
    // row changes.
    let before = STATEMENTS.load(Ordering::Relaxed);
    let replayed = ok(ingest::start(
        &pool,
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
        .fetch_one(&pool)
        .await
        .expect("the chunk rows");
    assert_eq!(rows, 1_000, "the replay wrote no chunk row");

    // A different manifest under the same run id conflicts and writes nothing.
    let before = STATEMENTS.load(Ordering::Relaxed);
    let conflicted = ok(ingest::start(
        &pool,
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
        &pool,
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
        .fetch_one(&pool)
        .await
        .expect("the run rows");
    assert_eq!(runs, 1, "only the first run exists");
}
