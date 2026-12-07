//! The producer-side ingest journal: one immutable run manifest and its deterministic source
//! chunks, in the same tenant authority database as the document gate.
//!
//! These rows are producer state. They are never assets and never proof that a document exists:
//! every decision to move the run forward re-reads the document gate's own receipt, and the source
//! bytes stay in the document store. One `BEGIN IMMEDIATE` writes the run row and all of its chunk
//! rows, so a run is either wholly journaled or absent, and a run row is never rewritten.
//!
//! The tables carry no tenant column — the database file is the tenant — so every function takes
//! the tenant's pool and nothing else selects rows.

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{QueryBuilder, Sqlite, SqliteConnection, SqlitePool};

use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};

/// The one state a run and its chunks are journaled in: nothing in this plan executes them.
pub const STATE_DECLARED: &str = "declared";

/// One deterministic source chunk: a byte span of one pinned document version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestChunk {
    /// The versioned identity over `(document_id, version, ordinal, start, end, digest)`.
    pub chunk_id: String,
    pub document_id: String,
    pub version: u64,
    /// The chunk's position in the run's whole source list.
    pub ordinal: u32,
    /// The half-open byte span in the pinned version's exact source bytes.
    pub start: u64,
    pub end: u64,
    /// Lowercase BLAKE3 of the span's bytes.
    pub digest: String,
    /// The checkpoint state; s01 emits only [`STATE_DECLARED`].
    pub state: String,
}

/// One journaled run with its chunks, in ordinal order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IngestRun {
    pub run_id: String,
    pub manifest: Value,
    pub manifest_digest: String,
    pub state: String,
    pub report: Option<Value>,
    pub chunks: Vec<IngestChunk>,
}

/// What journaling one run answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartOutcome {
    /// This call wrote the run and its chunks.
    Created(IngestRun),
    /// The same run id and manifest are already journaled; no row changed.
    Existing(IngestRun),
    /// The run id is journaled under a different manifest; no row changed.
    Conflict,
}

/// How many chunk rows one `INSERT` statement carries: 13 bound columns per row stays far inside
/// SQLite's default 32,766-variable limit, so a line-dense source costs one statement per batch
/// instead of one per chunk.
const CHUNK_INSERT_BATCH: usize = 500;

/// Journal one run and all of its chunks in one immediate-write transaction.
///
/// A run id this requester already journaled answers [`StartOutcome::Existing`] when the manifest
/// digest matches and [`StartOutcome::Conflict`] otherwise, and neither path writes. That replay is
/// resolved by a plain read before any write transaction opens, so a repeated start never takes the
/// tenant's writer slot; the identity is re-checked inside the transaction, which closes the window
/// between the read and the insert. The caller has already verified the source documents against
/// their gate receipt; this function records the decision, it does not make it.
pub async fn start(
    pool: &SqlitePool,
    space_id: &str,
    requester: &str,
    run_id: &str,
    manifest: &Value,
    manifest_digest: &str,
    chunks: Vec<IngestChunk>,
) -> SpokeResult<StartOutcome> {
    if run_id.is_empty() || run_id.len() > 128 {
        return invalid("the run id must be 1 to 128 bytes");
    }
    // The replay read: no transaction, so a repeated start answers from the journal without ever
    // reserving the writer slot the next new run needs.
    match status(pool, space_id, requester, run_id).await {
        SpokeResult::Ok(Some(run)) => {
            return if run.manifest_digest == manifest_digest {
                SpokeResult::Ok(StartOutcome::Existing(run))
            } else {
                SpokeResult::Ok(StartOutcome::Conflict)
            };
        }
        SpokeResult::Ok(None) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    // The span fits are checked once, before the transaction, so the insert loop binds plain
    // integers and never copies a chunk's strings.
    let mut spans: Vec<(i64, i64, i64)> = Vec::with_capacity(chunks.len());
    for chunk in &chunks {
        let (Ok(version), Ok(start), Ok(end)) = (
            i64::try_from(chunk.version),
            i64::try_from(chunk.start),
            i64::try_from(chunk.end),
        ) else {
            return invalid("the chunk span does not fit the journal");
        };
        spans.push((version, start, end));
    }
    let manifest_json = match serde_json::to_string(manifest) {
        Ok(json) => json,
        Err(_) => return storage(),
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let mut transaction = match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(transaction) => transaction,
        Err(_) => return storage(),
    };
    // The identity is re-read inside the transaction: another writer may have journaled this run
    // between the replay read above and this write.
    let journaled: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT manifest_digest FROM ingest_runs \
         WHERE space_id = ? AND requester = ? AND run_id = ?",
    )
    .bind(space_id)
    .bind(requester)
    .bind(run_id)
    .fetch_optional(&mut *transaction)
    .await;
    let journaled = match journaled {
        Ok(journaled) => journaled,
        Err(_) => return storage(),
    };
    if let Some(journaled) = journaled {
        if journaled != manifest_digest {
            drop(transaction);
            return SpokeResult::Ok(StartOutcome::Conflict);
        }
        let run = match read_run(&mut transaction, space_id, requester, run_id).await {
            SpokeResult::Ok(run) => run,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        drop(transaction);
        return match run {
            Some(run) => SpokeResult::Ok(StartOutcome::Existing(run)),
            // The digest was read from this very row inside the transaction.
            None => storage(),
        };
    }
    let written = sqlx::query(
        "INSERT INTO ingest_runs \
         (space_id, requester, run_id, manifest_json, manifest_digest, state, report_json, \
          created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, NULL, ?, ?)",
    )
    .bind(space_id)
    .bind(requester)
    .bind(run_id)
    .bind(&manifest_json)
    .bind(manifest_digest)
    .bind(STATE_DECLARED)
    .bind(&now)
    .bind(&now)
    .execute(&mut *transaction)
    .await;
    if written.is_err() {
        return storage();
    }
    for (rows, spans) in chunks
        .chunks(CHUNK_INSERT_BATCH)
        .zip(spans.chunks(CHUNK_INSERT_BATCH))
    {
        let mut insert: QueryBuilder<Sqlite> = QueryBuilder::new(
            "INSERT INTO ingest_chunks \
             (space_id, requester, run_id, ordinal, document_id, document_version, chunk_id, \
              byte_start, byte_end, digest, state, created_at, updated_at) ",
        );
        insert.push_values(
            rows.iter().zip(spans),
            |mut row, (chunk, (version, start, end))| {
                row.push_bind(space_id)
                    .push_bind(requester)
                    .push_bind(run_id)
                    .push_bind(i64::from(chunk.ordinal))
                    .push_bind(&chunk.document_id)
                    .push_bind(*version)
                    .push_bind(&chunk.chunk_id)
                    .push_bind(*start)
                    .push_bind(*end)
                    .push_bind(&chunk.digest)
                    .push_bind(&chunk.state)
                    .push_bind(&now)
                    .push_bind(&now);
            },
        );
        if insert.build().execute(&mut *transaction).await.is_err() {
            return storage();
        }
    }
    if transaction.commit().await.is_err() {
        return storage();
    }
    SpokeResult::Ok(StartOutcome::Created(IngestRun {
        run_id: run_id.to_owned(),
        manifest: manifest.clone(),
        manifest_digest: manifest_digest.to_owned(),
        state: STATE_DECLARED.to_owned(),
        report: None,
        chunks,
    }))
}

/// One run as this requester journaled it, or `None` when this requester has no such run.
///
/// The lookup is keyed by the Mind and the requester, so another caller's run id answers exactly
/// what a never-seen id answers.
pub async fn status(
    pool: &SqlitePool,
    space_id: &str,
    requester: &str,
    run_id: &str,
) -> SpokeResult<Option<IngestRun>> {
    let mut connection = match pool.acquire().await {
        Ok(connection) => connection,
        Err(_) => return storage(),
    };
    read_run(&mut connection, space_id, requester, run_id).await
}

/// The run columns `read_run` selects: manifest, digest, state and the optional report.
type RunRow = (String, String, String, Option<String>);

/// The chunk columns `read_run` selects, in ordinal order.
type ChunkRow = (String, String, i64, i64, i64, i64, String, String);

/// The run row and its chunks, read on one connection.
async fn read_run(
    connection: &mut SqliteConnection,
    space_id: &str,
    requester: &str,
    run_id: &str,
) -> SpokeResult<Option<IngestRun>> {
    let row: Result<Option<RunRow>, sqlx::Error> = sqlx::query_as(
        "SELECT manifest_json, manifest_digest, state, report_json FROM ingest_runs \
         WHERE space_id = ? AND requester = ? AND run_id = ?",
    )
    .bind(space_id)
    .bind(requester)
    .bind(run_id)
    .fetch_optional(&mut *connection)
    .await;
    let Some((manifest_json, manifest_digest, state, report_json)) = (match row {
        Ok(row) => row,
        Err(_) => return storage(),
    }) else {
        return SpokeResult::Ok(None);
    };
    let manifest = match serde_json::from_str(&manifest_json) {
        Ok(manifest) => manifest,
        Err(_) => return storage(),
    };
    let report = match report_json {
        Some(json) => match serde_json::from_str(&json) {
            Ok(report) => Some(report),
            Err(_) => return storage(),
        },
        None => None,
    };
    let rows: Result<Vec<ChunkRow>, sqlx::Error> = sqlx::query_as(
        "SELECT chunk_id, document_id, document_version, ordinal, byte_start, byte_end, \
             digest, state \
             FROM ingest_chunks WHERE space_id = ? AND requester = ? AND run_id = ? \
             ORDER BY ordinal",
    )
    .bind(space_id)
    .bind(requester)
    .bind(run_id)
    .fetch_all(&mut *connection)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return storage(),
    };
    let mut chunks = Vec::with_capacity(rows.len());
    for (chunk_id, document_id, version, ordinal, start, end, digest, state) in rows {
        let (Ok(version), Ok(ordinal), Ok(start), Ok(end)) = (
            u64::try_from(version),
            u32::try_from(ordinal),
            u64::try_from(start),
            u64::try_from(end),
        ) else {
            return storage();
        };
        chunks.push(IngestChunk {
            chunk_id,
            document_id,
            version,
            ordinal,
            start,
            end,
            digest,
            state,
        });
    }
    SpokeResult::Ok(Some(IngestRun {
        run_id: run_id.to_owned(),
        manifest,
        manifest_digest,
        state,
        report,
        chunks,
    }))
}

fn storage<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        "the ingest journal is unavailable",
        None,
    )
}

fn invalid<T>(message: &str) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}
