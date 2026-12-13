//! The producer-side ingest journal: one immutable run manifest and its deterministic source
//! chunks, in the same tenant authority database as the document gate.
//!
//! These rows are producer state. They are never assets and never proof that a document exists:
//! every decision to move the run forward re-reads the document gate's own receipt, and the source
//! bytes stay in the document store. One `BEGIN IMMEDIATE` writes the run row and all of its chunk
//! rows, so a run is either wholly journaled or absent, and a run row is never rewritten.
//!
//! The tables carry no tenant column — the database file is the tenant — so every function takes
//! the tenant's one connection and nothing else selects rows.

use std::collections::BTreeSet;

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{QueryBuilder, Sqlite, SqliteConnection};

use crate::connection::ConnectionHandle;

use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};

/// The state a run and its chunks are journaled in before any role runs.
pub const STATE_DECLARED: &str = "declared";
/// The extractor leg is running or its checkpoint is durable.
pub const STATE_EXTRACTING: &str = "extracting";
/// The reviewer leg is running or its checkpoint is durable.
pub const STATE_REVIEWING: &str = "reviewing";
/// Every claim of the chunk settled into a record.
pub const STATE_COMMITTED: &str = "committed";
/// The chunk yielded nothing to record.
pub const STATE_REJECTED: &str = "rejected";
/// A settlement is held for a human decision.
pub const STATE_PENDING: &str = "pending";
/// The chunk's role or settlement work ended in an error.
pub const STATE_FAILED: &str = "failed";
/// Every chunk and every proposal of the run reached a terminal outcome.
pub const STATE_COMPLETED: &str = "completed";
/// The attempt ended without full terminal accounting.
///
/// Under the exclusive perspective contract this state is terminal for the attempt: it releases
/// the guard, ranks with the finished runs and is never resumed under the same run id. The
/// exclusive driver must not journal it while a retryable proposal or an unsynthesized judgment
/// remains; such a run stays nonterminal and is resumed under its id, and a later attempt over
/// closed work journals a new run id and reuses the documents an earlier attempt settled.
///
/// A v1 run keeps its v1 semantics: `partial` is the ended state of a pass that may still leave
/// held, uncertain or unfinished work, and `resume_ingest` may continue that same run id.
pub const STATE_PARTIAL: &str = "partial";

/// `details.reason` of the refusal [`start_exclusive`] answers while another run of its
/// methodology is unfinished on the Mind.
pub const RUN_IN_PROGRESS: &str = "RUN_IN_PROGRESS";

/// The perspective methodology whose run holds the Mind's only unfinished slot.
///
/// The driver that journals these runs reuses this constant instead of repeating the literal, so
/// storage keeps one policy: [`start`] refuses this methodology and [`abandon_run_offline`] is the
/// only operation that may end its abandoned run without a live owner.
pub const PERSPECTIVE_METHODOLOGY_VERSION: &str = "mindcore-perspective-v2";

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
    /// The chunk's checkpoint state.
    pub state: String,
    /// Lowercase JCS SHA-256 of the checkpointed extractor reply, when one is durable.
    #[serde(default)]
    pub extractor_digest: Option<String>,
    /// Lowercase JCS SHA-256 of the checkpointed reviewer reply, when one is durable.
    #[serde(default)]
    pub reviewer_digest: Option<String>,
    /// Why this chunk ended without a record, when it did.
    #[serde(default)]
    pub reason: Option<String>,
}

/// One run's scope: every key of this journal is the Mind, the requester and the run.
#[derive(Clone, Copy, Debug)]
pub struct RunKey<'a> {
    pub space_id: &'a str,
    pub requester: &'a str,
    pub run_id: &'a str,
}

/// Both role replies one chunk carries, as the providers answered them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkCheckpoint {
    pub chunk_id: String,
    pub extractor_output: Option<String>,
    pub reviewer_output: Option<String>,
}

/// One settled proposal: the extractor's claim, the reviewer's decision and the outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalRow {
    pub proposal_id: String,
    pub chunk_id: String,
    pub claim_index: u32,
    pub kind: String,
    pub text: String,
    /// The extractor's [`ValidatedAnchor`](crate::ingest) as the journal holds it.
    pub anchor: Value,
    pub extractor_digest: String,
    /// The reviewer's output digest; `None` exactly when no reviewer output exists.
    pub reviewer_digest: Option<String>,
    /// `accept`, `reject` or `revise`; `None` when the reviewer produced no decision.
    pub action: Option<String>,
    /// The reviewer's stated reason; `None` when the reviewer produced no decision.
    pub reviewer_reason: Option<String>,
    /// `committed`, `rejected`, `pending` or `failed`.
    pub outcome: String,
    pub detail: Option<String>,
    /// Whether a resumed pass retries this proposal: an uncertain settlement does, a policy
    /// deferral does not.
    pub retryable: bool,
    pub candidate_id: Option<String>,
    pub capture_receipt_id: Option<String>,
    pub review_receipt_id: Option<String>,
    pub record_ids: Vec<String>,
    /// The settlement decision this proposal was staged under, as the producer recorded it before
    /// settlement: a resumed pass replays it, and a recovered drop reads its rationale.
    pub decision: Option<Value>,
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
    connection: &ConnectionHandle,
    space_id: &str,
    requester: &str,
    run_id: &str,
    manifest: &Value,
    manifest_digest: &str,
    chunks: Vec<IngestChunk>,
) -> SpokeResult<StartOutcome> {
    start_run(
        connection,
        RunKey {
            space_id,
            requester,
            run_id,
        },
        manifest,
        manifest_digest,
        chunks,
        None,
    )
    .await
}

/// Journal one run that is the only unfinished run of its manifest's methodology on this Mind.
///
/// The refusal and the run row are decided in the same immediate-write transaction, so two
/// callers cannot both observe an idle Mind and journal a run. The guarded methodology is the one
/// the manifest names, never a second argument that could disagree with the journaled row; a
/// methodology that is not the new contract's keeps its former behavior through [`start`]. An
/// abandoned run of this methodology has no live owner to release it, so a trusted store owner
/// settles it offline through [`abandon_run_offline`]; no ordinary caller releases a run.
///
/// Under this exclusive contract only an unfinished run holds the slot: `completed`, `failed` and
/// `partial` are all terminal. `partial` closes the attempt, so the driver must never finish a run
/// that way while a retryable proposal or an unsynthesized judgment remains. Such a run stays
/// nonterminal and resumable under this id; only work whose attempt genuinely ended is retried by
/// journaling a new run. The v1 driver keeps its own `resume_ingest` path and never takes this
/// slot.
pub async fn start_exclusive(
    connection: &ConnectionHandle,
    space_id: &str,
    requester: &str,
    run_id: &str,
    manifest: &Value,
    manifest_digest: &str,
    chunks: Vec<IngestChunk>,
) -> SpokeResult<StartOutcome> {
    let Some(methodology) = manifest.get("methodology_version").and_then(Value::as_str) else {
        return invalid("the manifest names no methodology to hold exclusively");
    };
    start_run(
        connection,
        RunKey {
            space_id,
            requester,
            run_id,
        },
        manifest,
        manifest_digest,
        chunks,
        Some(methodology),
    )
    .await
}

/// The journal write [`start`] and [`start_exclusive`] share, with the optional methodology guard
/// resolved inside the write transaction.
async fn start_run(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    manifest: &Value,
    manifest_digest: &str,
    chunks: Vec<IngestChunk>,
    exclusive_methodology: Option<&str>,
) -> SpokeResult<StartOutcome> {
    if key.run_id.is_empty() || key.run_id.len() > 128 {
        return invalid("the run id must be 1 to 128 bytes");
    }
    // The replay read: no transaction, so a repeated start answers from the journal without ever
    // reserving the writer slot the next new run needs.
    match status(connection, key.space_id, key.requester, key.run_id).await {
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
    // The guard belongs to the journaled methodology, not to the entry point or an argument: the
    // plain entry never journals the perspective methodology unguarded, and a guard that names
    // another methodology cannot leave the perspective row outside it.
    let manifest_methodology = manifest.get("methodology_version").and_then(Value::as_str);
    let exclusive_methodology = match exclusive_methodology {
        Some(methodology) if manifest_methodology != Some(methodology) => {
            return invalid("the manifest names a different methodology than the guard");
        }
        Some(methodology) => Some(methodology),
        None if manifest_methodology == Some(PERSPECTIVE_METHODOLOGY_VERSION) => {
            return invalid("the perspective methodology starts only through its exclusive entry");
        }
        None => None,
    };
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
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    if lease.begin_transaction("BEGIN IMMEDIATE").await.is_err() {
        return storage();
    }
    // The identity is re-read inside the transaction: another writer may have journaled this run
    // between the replay read above and this write.
    let journaled: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT manifest_digest FROM ingest_runs \
         WHERE space_id = ? AND requester = ? AND run_id = ?",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .fetch_optional(&mut *lease)
    .await;
    let journaled = match journaled {
        Ok(journaled) => journaled,
        Err(_) => return storage(),
    };
    if let Some(journaled) = journaled {
        if journaled != manifest_digest {
            if lease.rollback_transaction().await.is_err() {
                return storage();
            }
            return SpokeResult::Ok(StartOutcome::Conflict);
        }
        let run = match read_run(&mut lease, key.space_id, key.requester, key.run_id).await {
            SpokeResult::Ok(run) => run,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if lease.rollback_transaction().await.is_err() {
            return storage();
        }
        return match run {
            Some(run) => SpokeResult::Ok(StartOutcome::Existing(run)),
            // The digest was read from this very row inside the transaction.
            None => storage(),
        };
    }
    if let Some(methodology) = exclusive_methodology {
        match unfinished_run(&mut lease, key.space_id, methodology).await {
            Ok(false) => {}
            Ok(true) => {
                if lease.rollback_transaction().await.is_err() {
                    return storage();
                }
                return invalid_with_reason(
                    "another run of this methodology is unfinished on this Mind",
                    RUN_IN_PROGRESS,
                );
            }
            Err(_) => return storage(),
        }
    }
    let written = sqlx::query(
        "INSERT INTO ingest_runs \
         (space_id, requester, run_id, manifest_json, manifest_digest, state, report_json, \
          created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, NULL, ?, ?)",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .bind(&manifest_json)
    .bind(manifest_digest)
    .bind(STATE_DECLARED)
    .bind(&now)
    .bind(&now)
    .execute(&mut *lease)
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
                row.push_bind(key.space_id)
                    .push_bind(key.requester)
                    .push_bind(key.run_id)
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
        if insert.build().execute(&mut *lease).await.is_err() {
            return storage();
        }
    }
    if lease.commit_transaction().await.is_err() {
        return storage();
    }
    SpokeResult::Ok(StartOutcome::Created(IngestRun {
        run_id: key.run_id.to_owned(),
        manifest: manifest.clone(),
        manifest_digest: manifest_digest.to_owned(),
        state: STATE_DECLARED.to_owned(),
        report: None,
        chunks,
    }))
}

/// Whether any requester has a run of `methodology_version` on this Mind that is not terminal.
///
/// `completed`, `failed` and `partial` are terminal for this guard. A run finished as `partial`
/// never holds the exclusive slot, so it does not count as unfinished work here. A v1 `partial`
/// run may still be resumed by the v1 driver under the same id; that path does not use this probe.
/// The answer is one boolean: no other run's identifier crosses this boundary, and a Mind whose
/// runs all finished answers exactly what a Mind that never hosted one answers.
pub async fn has_unfinished_run(
    connection: &ConnectionHandle,
    space_id: &str,
    methodology_version: &str,
) -> SpokeResult<bool> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    match unfinished_run(&mut lease, space_id, methodology_version).await {
        Ok(unfinished) => SpokeResult::Ok(unfinished),
        Err(_) => storage(),
    }
}

/// Whether a run of this methodology on the Mind has not reached a terminal state; shared by
/// [`has_unfinished_run`] and the guard inside [`start_exclusive`]. `partial` is terminal for the
/// exclusive guard even though the held or refused work it names stays in the journal; the v1
/// driver's own resume path does not read this probe.
async fn unfinished_run(
    connection: &mut SqliteConnection,
    space_id: &str,
    methodology_version: &str,
) -> Result<bool, sqlx::Error> {
    let hit: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM ingest_runs \
         WHERE space_id = ? AND state NOT IN (?, ?, ?) \
           AND json_extract(manifest_json, '$.methodology_version') = ? LIMIT 1",
    )
    .bind(space_id)
    .bind(STATE_COMPLETED)
    .bind(STATE_FAILED)
    .bind(STATE_PARTIAL)
    .bind(methodology_version)
    .fetch_optional(connection)
    .await?;
    Ok(hit.is_some())
}

/// One run of one requester as the run listing reads it, without its chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunSummary {
    pub run_id: String,
    pub state: String,
    /// The manifest written once with the run; the caller decodes its typed members.
    pub manifest: Value,
    pub total_documents: u32,
    pub settled_documents: u32,
}

/// How many runs one listing answers.
pub const RUN_LIST_LIMIT: i64 = 50;

/// The listing columns per run: id, state, manifest and the two document counts.
type RunSummaryRow = (String, String, String, i64, i64);

/// This requester's runs on one Mind, at most [`RUN_LIST_LIMIT`].
///
/// The listing is scoped to the Mind and the requester: another requester's run, even under the
/// same run id, never appears. Under the exclusive perspective contract the unfinished run whose
/// own manifest names `methodology_version` comes first, so the exclusive run a mixed v1/v2 Mind
/// must resume stays listed even when newer runs of either state outnumber the bound; every other
/// run follows newest first. The order and the bound choose the runs before any document count is
/// computed, so an out-of-window run costs nothing.
///
/// Only a nonterminal run of `methodology_version` is a resume candidate under that contract.
/// `completed`, `failed` and `partial` are terminal for the rank and merely follow newest first,
/// so a closed attempt may fall past the bound while its manifest and counts stay readable in the
/// journal. The exclusive driver must therefore never finish a run as `partial` while a retryable
/// proposal or unsynthesized work remains: it stays nonterminal and is the protected entry.
///
/// A v1 run keeps its v1 semantics. A v1 `partial` run with held, uncertain or unfinished work can
/// still be resumed by `resume_ingest` under the same id, but it ranks with the terminal runs and
/// may fall past this bound; this listing never promised otherwise for the v1 half.
/// A document counts as settled when each of its chunks reached `committed` or `rejected` and no
/// proposal of those chunks is retryable.
pub async fn runs(
    connection: &ConnectionHandle,
    space_id: &str,
    requester: &str,
    methodology_version: &str,
) -> SpokeResult<Vec<RunSummary>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let rows: Result<Vec<RunSummaryRow>, sqlx::Error> = sqlx::query_as(
        "SELECT b.run_id, b.state, b.manifest_json, \
           (SELECT COUNT(DISTINCT c.document_id) FROM ingest_chunks c \
            WHERE c.space_id = b.space_id AND c.requester = b.requester \
              AND c.run_id = b.run_id), \
           (SELECT COUNT(*) FROM ( \
              SELECT c.document_id FROM ingest_chunks c \
              WHERE c.space_id = b.space_id AND c.requester = b.requester \
                AND c.run_id = b.run_id \
              GROUP BY c.document_id \
              HAVING SUM(CASE WHEN c.state IN (?, ?) \
                              AND NOT EXISTS ( \
                                  SELECT 1 FROM ingest_proposals p \
                                  WHERE p.space_id = c.space_id AND p.requester = c.requester \
                                    AND p.run_id = c.run_id AND p.chunk_id = c.chunk_id \
                                    AND p.retryable = 1) \
                         THEN 0 ELSE 1 END) = 0)) \
         FROM ( \
           SELECT r.run_id, r.state, r.manifest_json, r.space_id, r.requester, r.created_at, \
                  CASE \
                    WHEN r.state NOT IN (?, ?, ?) \
                      AND json_extract(r.manifest_json, '$.methodology_version') = ? THEN 0 \
                    ELSE 1 \
                  END AS rank \
           FROM ingest_runs r \
           WHERE r.space_id = ? AND r.requester = ? \
           ORDER BY rank, r.created_at DESC, r.run_id DESC \
           LIMIT ? \
         ) b \
         ORDER BY b.rank, b.created_at DESC, b.run_id DESC",
    )
    .bind(STATE_COMMITTED)
    .bind(STATE_REJECTED)
    .bind(STATE_COMPLETED)
    .bind(STATE_FAILED)
    .bind(STATE_PARTIAL)
    .bind(methodology_version)
    .bind(space_id)
    .bind(requester)
    .bind(RUN_LIST_LIMIT)
    .fetch_all(&mut *lease)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return storage(),
    };
    let mut runs = Vec::with_capacity(rows.len());
    for (run_id, state, manifest_json, total, settled) in rows {
        let (Ok(total), Ok(settled)) = (u32::try_from(total), u32::try_from(settled)) else {
            return storage();
        };
        let manifest: Value = match serde_json::from_str(&manifest_json) {
            Ok(manifest) => manifest,
            Err(_) => return storage(),
        };
        runs.push(RunSummary {
            run_id,
            state,
            manifest,
            total_documents: total,
            settled_documents: settled,
        });
    }
    SpokeResult::Ok(runs)
}

/// One requested source a projection must match: the document id and the full digest of the bytes
/// whose identity that id names.
#[derive(Clone, Copy, Debug)]
pub struct SourcePin<'a> {
    pub document_id: &'a str,
    pub digest: &'a str,
}

/// The requested sources that a finished run of `methodology_version` settled in full.
///
/// A source counts only when one terminal run pinned exactly these bytes — the manifest names the
/// document at the version the run's chunks carry, with this full digest — and every chunk of that
/// pinned document in the run is `committed` or `rejected` with no retryable proposal left. A run
/// that pinned other bytes, holds no chunk for the source, is still unfinished, or belongs to
/// another methodology leaves the source out, so a merely present or matched-but-unsettled source
/// is never reported analyzed. One statement answers the whole batch.
///
/// **No disclosure filter.** This is an internal journal read: it sees every requester's terminal
/// run in the space and returns only document ids, never a run id, a requester or a chunk. A caller
/// must pass only document ids the calling principal may currently see (the runtime projection
/// consults the document disclosure record first), so a hidden candidate never reaches this read.
/// For such a visible document the answer is deliberately document-level: another requester's
/// finished run does satisfy the settled bit, and this function never exposes who ran it.
pub async fn analyzed_sources(
    connection: &ConnectionHandle,
    space_id: &str,
    methodology_version: &str,
    sources: &[SourcePin<'_>],
) -> SpokeResult<BTreeSet<String>> {
    if sources.is_empty() {
        return SpokeResult::Ok(BTreeSet::new());
    }
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let mut builder = QueryBuilder::<Sqlite>::new("WITH requested(document_id, digest) AS (");
    builder.push_values(sources.iter(), |mut row, source| {
        row.push_bind(source.document_id).push_bind(source.digest);
    });
    builder.push(
        ") SELECT DISTINCT c.document_id \
         FROM requested q \
         JOIN ingest_runs r ON r.space_id = ",
    );
    builder.push_bind(space_id);
    builder.push(" AND r.state IN (");
    let mut states = builder.separated(", ");
    for state in [STATE_COMPLETED, STATE_FAILED, STATE_PARTIAL] {
        states.push_bind(state);
    }
    states.push_unseparated(")");
    builder.push(
        " JOIN ingest_chunks c \
             ON c.space_id = r.space_id \
            AND c.requester = r.requester \
            AND c.run_id = r.run_id \
            AND c.document_id = q.document_id \
          WHERE json_extract(r.manifest_json, '$.methodology_version') = ",
    );
    builder.push_bind(methodology_version);
    builder.push(
        " AND EXISTS ( \
              SELECT 1 FROM json_each(r.manifest_json, '$.sources') s \
               WHERE json_extract(s.value, '$.document_id') = q.document_id \
                 AND json_extract(s.value, '$.version') = c.document_version \
                 AND json_extract(s.value, '$.digest') = q.digest) \
          GROUP BY c.space_id, c.requester, c.run_id, c.document_id, c.document_version \
         HAVING SUM(CASE WHEN c.state IN (",
    );
    let mut settled = builder.separated(", ");
    for state in [STATE_COMMITTED, STATE_REJECTED] {
        settled.push_bind(state);
    }
    settled.push_unseparated(")");
    builder.push(
        " AND NOT EXISTS ( \
              SELECT 1 FROM ingest_proposals p \
               WHERE p.space_id = c.space_id AND p.requester = c.requester \
                 AND p.run_id = c.run_id AND p.chunk_id = c.chunk_id AND p.retryable = 1) \
            THEN 0 ELSE 1 END) = 0",
    );
    let rows: Result<Vec<(String,)>, sqlx::Error> =
        builder.build_query_as().fetch_all(&mut *lease).await;
    match rows {
        Ok(rows) => SpokeResult::Ok(rows.into_iter().map(|(id,)| id).collect()),
        Err(_) => storage(),
    }
}

/// One run as this requester journaled it, or `None` when this requester has no such run.
///
/// The lookup is keyed by the Mind and the requester, so another caller's run id answers exactly
/// what a never-seen id answers.
pub async fn status(
    connection: &ConnectionHandle,
    space_id: &str,
    requester: &str,
    run_id: &str,
) -> SpokeResult<Option<IngestRun>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    read_run(&mut lease, space_id, requester, run_id).await
}

/// The run columns `read_run` selects: manifest, digest, state and the optional report.
type RunRow = (String, String, String, Option<String>);

/// The chunk columns `read_run` selects, in ordinal order.
type ChunkRow = (
    String,
    String,
    i64,
    i64,
    i64,
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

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
             digest, state, extractor_digest, reviewer_digest, reason \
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
    for (
        chunk_id,
        document_id,
        version,
        ordinal,
        start,
        end,
        digest,
        state,
        extractor_digest,
        reviewer_digest,
        reason,
    ) in rows
    {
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
            extractor_digest,
            reviewer_digest,
            reason,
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

/// Move a run out of `declared`: the caller has already passed every preflight check, so this is
/// the first row the executor writes.
pub async fn begin(connection: &ConnectionHandle, key: RunKey<'_>) -> SpokeResult<()> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let written = sqlx::query(
        "UPDATE ingest_runs SET state = ?, updated_at = ? \
         WHERE space_id = ? AND requester = ? AND run_id = ?",
    )
    .bind(STATE_EXTRACTING)
    .bind(&now)
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .execute(&mut *lease)
    .await;
    match written {
        Ok(written) if written.rows_affected() == 1 => SpokeResult::Ok(()),
        _ => storage(),
    }
}

/// Journal one chunk's validated extractor reply before its review starts.
///
/// An exact output and digest replay is read-only. A different pair conflicts, and a missing
/// chunk or incomplete checkpoint fails without overwriting the journal.
pub async fn checkpoint_extractor(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    chunk_id: &str,
    output_json: &str,
    digest: &str,
) -> SpokeResult<()> {
    checkpoint_chunk(
        connection,
        key,
        chunk_id,
        ChunkRole::Extractor,
        output_json,
        digest,
    )
    .await
}

/// Journal one chunk's validated reviewer reply before settlement starts.
///
/// Replay and corruption follow the same rules as [`checkpoint_extractor`].
pub async fn checkpoint_reviewer(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    chunk_id: &str,
    output_json: &str,
    digest: &str,
) -> SpokeResult<()> {
    checkpoint_chunk(
        connection,
        key,
        chunk_id,
        ChunkRole::Reviewer,
        output_json,
        digest,
    )
    .await
}

enum ChunkRole {
    Extractor,
    Reviewer,
}

async fn checkpoint_chunk(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    chunk_id: &str,
    role: ChunkRole,
    output_json: &str,
    digest: &str,
) -> SpokeResult<()> {
    let (read, write, state) = match role {
        ChunkRole::Extractor => (
            "SELECT extractor_output_json, extractor_digest FROM ingest_chunks \
             WHERE space_id = ? AND requester = ? AND run_id = ? AND chunk_id = ?",
            "UPDATE ingest_chunks SET extractor_output_json = ?, extractor_digest = ?, \
             state = ?, reason = NULL, updated_at = ? \
             WHERE space_id = ? AND requester = ? AND run_id = ? AND chunk_id = ? \
               AND extractor_output_json IS NULL AND extractor_digest IS NULL",
            STATE_EXTRACTING,
        ),
        ChunkRole::Reviewer => (
            "SELECT reviewer_output_json, reviewer_digest FROM ingest_chunks \
             WHERE space_id = ? AND requester = ? AND run_id = ? AND chunk_id = ?",
            "UPDATE ingest_chunks SET reviewer_output_json = ?, reviewer_digest = ?, \
             state = ?, reason = NULL, updated_at = ? \
             WHERE space_id = ? AND requester = ? AND run_id = ? AND chunk_id = ? \
               AND reviewer_output_json IS NULL AND reviewer_digest IS NULL",
            STATE_REVIEWING,
        ),
    };
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let existing = sqlx::query_as::<_, (Option<String>, Option<String>)>(read)
        .bind(key.space_id)
        .bind(key.requester)
        .bind(key.run_id)
        .bind(chunk_id)
        .fetch_one(&mut *lease)
        .await;
    match existing {
        Ok((None, None)) => {}
        Ok((Some(output), Some(stored_digest))) => {
            return if output == output_json && stored_digest == digest {
                SpokeResult::Ok(())
            } else {
                conflict("the chunk's role reply is already journaled")
            };
        }
        _ => return storage(),
    }

    let written = sqlx::query(write)
        .bind(output_json)
        .bind(digest)
        .bind(state)
        .bind(Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true))
        .bind(key.space_id)
        .bind(key.requester)
        .bind(key.run_id)
        .bind(chunk_id)
        .execute(&mut *lease)
        .await;
    match written {
        Ok(written) if written.rows_affected() == 1 => SpokeResult::Ok(()),
        _ => storage(),
    }
}

/// Record a chunk's terminal (or held) state and, when it has one, the error that ended its work.
pub async fn set_chunk_state(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    chunk_id: &str,
    state: &str,
    reason: Option<&str>,
) -> SpokeResult<()> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let written = sqlx::query(
        "UPDATE ingest_chunks SET state = ?, reason = ?, updated_at = ? \
         WHERE space_id = ? AND requester = ? AND run_id = ? AND chunk_id = ?",
    )
    .bind(state)
    .bind(reason)
    .bind(&now)
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .bind(chunk_id)
    .execute(&mut *lease)
    .await;
    match written {
        Ok(written) if written.rows_affected() == 1 => SpokeResult::Ok(()),
        _ => storage(),
    }
}

/// The checkpoint columns `checkpoints` selects, in ordinal order.
type CheckpointRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Both role replies of every chunk in the run, in ordinal order.
///
/// A chunk that carries one half of either reply without the other is corrupt and answers the
/// fixed internal failure instead of an absent reply a resume would ask again.
pub async fn checkpoints(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
) -> SpokeResult<Vec<ChunkCheckpoint>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let rows: Result<Vec<CheckpointRow>, sqlx::Error> = sqlx::query_as(
        "SELECT chunk_id, extractor_output_json, extractor_digest, reviewer_output_json, \
             reviewer_digest FROM ingest_chunks \
         WHERE space_id = ? AND requester = ? AND run_id = ? ORDER BY ordinal",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .fetch_all(&mut *lease)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return storage(),
    };
    let mut checkpoints = Vec::with_capacity(rows.len());
    for (chunk_id, extractor_output, extractor_digest, reviewer_output, reviewer_digest) in rows {
        if extractor_output.is_some() != extractor_digest.is_some()
            || reviewer_output.is_some() != reviewer_digest.is_some()
        {
            return storage();
        }
        checkpoints.push(ChunkCheckpoint {
            chunk_id,
            extractor_output,
            reviewer_output,
        });
    }
    SpokeResult::Ok(checkpoints)
}

/// The point read's one row: pinned version, decision and its digest.
type AccessPointRow = (i64, Option<String>, Option<String>);

/// The write's conflict read: a decided row's two halves.
type AccessHalves = (Option<String>, Option<String>);

/// The bulk access read's one row: document, pinned version, decision and its digest.
type AccessBulkRow = (String, i64, Option<String>, Option<String>);

/// One document's journaled access decision: the receipt and date anchors, on the document's first
/// chunk of the run, with the version they were decided against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessCheckpoint {
    pub document_id: String,
    /// The version the run pinned for this document.
    pub version: u64,
    /// The validated access reply, exactly as it was checkpointed.
    pub output: String,
    /// Lowercase JCS SHA-256 of `output`.
    pub digest: String,
}

/// One journaled judgment batch: the digest of the inputs it answered and its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchCheckpoint {
    pub ordinal: u32,
    /// Lowercase JCS SHA-256 of the batch's pinned inputs.
    pub input_digest: String,
    /// The validated synthesis reply, exactly as it was checkpointed.
    pub output: String,
    /// Lowercase JCS SHA-256 of `output`.
    pub output_digest: String,
}

/// Journal one document's validated access decision on its first chunk, once per run.
///
/// The decision is document-wide, so it is bound to the first chunk in the run's ordinal order: the
/// same row carries the pinned version the receipt and date anchors were read from. A replay under
/// the same digest answers [`SpokeResult::Ok`] without writing; another reply is refused with
/// `IDEMPOTENCY_CONFLICT` and the journal keeps the first one. The write lands only while neither
/// half of the decision is journaled, so a corrupt row that lost one half is refused instead of
/// overwritten. The write is scoped to the Mind, the requester and the run, so another requester's
/// run id finds no chunk and refuses exactly as an unseen id does.
pub async fn checkpoint_access(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    document_id: &str,
    output_json: &str,
    digest: &str,
) -> SpokeResult<()> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let written = sqlx::query(
        "UPDATE ingest_chunks SET access_json = ?, access_digest = ?, updated_at = ? \
         WHERE space_id = ? AND requester = ? AND run_id = ? AND document_id = ? \
           AND access_json IS NULL AND access_digest IS NULL \
           AND ordinal = (SELECT MIN(ordinal) FROM ingest_chunks \
                          WHERE space_id = ? AND requester = ? AND run_id = ? \
                            AND document_id = ?)",
    )
    .bind(output_json)
    .bind(digest)
    .bind(&now)
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .bind(document_id)
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .bind(document_id)
    .execute(&mut *lease)
    .await;
    match written {
        Ok(written) if written.rows_affected() == 1 => SpokeResult::Ok(()),
        Ok(_) => {
            // Either the document is already decided or this run has no chunk for it; the scoped
            // read answers both and never sees another requester's row.
            let existing: Result<Option<AccessHalves>, sqlx::Error> = sqlx::query_as(
                "SELECT access_json, access_digest FROM ingest_chunks \
                     WHERE space_id = ? AND requester = ? AND run_id = ? AND document_id = ? \
                       AND (access_json IS NOT NULL OR access_digest IS NOT NULL) \
                     ORDER BY ordinal LIMIT 1",
            )
            .bind(key.space_id)
            .bind(key.requester)
            .bind(key.run_id)
            .bind(document_id)
            .fetch_optional(&mut *lease)
            .await;
            match existing {
                Ok(Some((Some(_), Some(journaled)))) if journaled == digest => SpokeResult::Ok(()),
                Ok(Some((Some(_), Some(_)))) => {
                    conflict("the document's access decision is already journaled")
                }
                Ok(Some(_)) => storage(),
                Ok(None) => invalid("the run has no chunk for this document"),
                Err(_) => storage(),
            }
        }
        Err(_) => storage(),
    }
}

/// The access decision of every decided document of the run, in first-chunk ordinal order.
///
/// A row that carries one half of a decision without the other is corrupt and answers the fixed
/// internal failure instead of an undecided document whose next decision would overwrite it.
pub async fn access_checkpoints(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
) -> SpokeResult<Vec<AccessCheckpoint>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let rows: Result<Vec<AccessBulkRow>, sqlx::Error> = sqlx::query_as(
        "SELECT document_id, document_version, access_json, access_digest FROM ingest_chunks \
         WHERE space_id = ? AND requester = ? AND run_id = ? \
           AND (access_json IS NOT NULL OR access_digest IS NOT NULL) \
         ORDER BY ordinal",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .fetch_all(&mut *lease)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return storage(),
    };
    let mut decisions = Vec::with_capacity(rows.len());
    for (document_id, version, output, digest) in rows {
        let (Some(output), Some(digest)) = (output, digest) else {
            return storage();
        };
        let Ok(version) = u64::try_from(version) else {
            return storage();
        };
        decisions.push(AccessCheckpoint {
            document_id,
            version,
            output,
            digest,
        });
    }
    SpokeResult::Ok(decisions)
}

/// One document's access decision as this run journaled it, or `None` when the run has not
/// decided that document.
///
/// The read is scoped to the Mind, the requester and the run, so a document this run never pinned
/// and another requester's run id answer `None` exactly as an undecided document does. The
/// decision and its digest are written together on the document's first chunk; a first chunk that
/// carries only one of them is a corrupt checkpoint and answers the fixed internal failure rather
/// than the empty answer that would ask the caller to decide it again.
pub async fn access_checkpoint(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    document_id: &str,
) -> SpokeResult<Option<AccessCheckpoint>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let row: Result<Option<AccessPointRow>, sqlx::Error> = sqlx::query_as(
        "SELECT document_version, access_json, access_digest FROM ingest_chunks \
         WHERE space_id = ? AND requester = ? AND run_id = ? AND document_id = ? \
         ORDER BY ordinal LIMIT 1",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .bind(document_id)
    .fetch_optional(&mut *lease)
    .await;
    match row {
        Ok(None) | Ok(Some((_, None, None))) => SpokeResult::Ok(None),
        Ok(Some((version, Some(output), Some(digest)))) => {
            let Ok(version) = u64::try_from(version) else {
                return storage();
            };
            SpokeResult::Ok(Some(AccessCheckpoint {
                document_id: document_id.to_owned(),
                version,
                output,
                digest,
            }))
        }
        Ok(Some(_)) | Err(_) => storage(),
    }
}

/// Journal one answered judgment batch under its run ordinal, once per run.
///
/// The row pins the batch by its input digest as well as by its ordinal, so a resume reuses an
/// answer only for the batch that produced it. An identical replay answers [`SpokeResult::Ok`]
/// without writing; another input or output digest under the same ordinal is refused with
/// `IDEMPOTENCY_CONFLICT`, and a run this requester did not journal is `INVALID_INPUT` — the same
/// answer an unseen run id gets.
pub async fn checkpoint_batch(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    ordinal: u32,
    input_digest: &str,
    output_json: &str,
    output_digest: &str,
) -> SpokeResult<()> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let written = sqlx::query(
        "INSERT INTO ingest_batches \
         (space_id, requester, run_id, ordinal, input_digest, output_json, output_digest, \
          created_at) \
         SELECT ?, ?, ?, ?, ?, ?, ?, ? \
         WHERE EXISTS (SELECT 1 FROM ingest_runs \
                       WHERE space_id = ? AND requester = ? AND run_id = ?) \
         ON CONFLICT (space_id, requester, run_id, ordinal) DO NOTHING",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .bind(i64::from(ordinal))
    .bind(input_digest)
    .bind(output_json)
    .bind(output_digest)
    .bind(&now)
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .execute(&mut *lease)
    .await;
    match written {
        Ok(written) if written.rows_affected() == 1 => SpokeResult::Ok(()),
        Ok(_) => {
            let existing: Result<Option<(String, String)>, sqlx::Error> = sqlx::query_as(
                "SELECT input_digest, output_digest FROM ingest_batches \
                 WHERE space_id = ? AND requester = ? AND run_id = ? AND ordinal = ?",
            )
            .bind(key.space_id)
            .bind(key.requester)
            .bind(key.run_id)
            .bind(i64::from(ordinal))
            .fetch_optional(&mut *lease)
            .await;
            match existing {
                Ok(Some((inputs, outputs)))
                    if inputs == input_digest && outputs == output_digest =>
                {
                    SpokeResult::Ok(())
                }
                Ok(Some(_)) => {
                    conflict("the judgment batch under this ordinal was answered differently")
                }
                Ok(None) => invalid("the run is not journaled for this requester"),
                Err(_) => storage(),
            }
        }
        Err(_) => storage(),
    }
}

/// Every answered batch of the run, in ordinal order.
pub async fn batch_checkpoints(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
) -> SpokeResult<Vec<BatchCheckpoint>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let rows: Result<Vec<(i64, String, String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT ordinal, input_digest, output_json, output_digest FROM ingest_batches \
         WHERE space_id = ? AND requester = ? AND run_id = ? ORDER BY ordinal",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .fetch_all(&mut *lease)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return storage(),
    };
    let mut batches = Vec::with_capacity(rows.len());
    for (ordinal, input_digest, output, output_digest) in rows {
        let Ok(ordinal) = u32::try_from(ordinal) else {
            return storage();
        };
        batches.push(BatchCheckpoint {
            ordinal,
            input_digest,
            output,
            output_digest,
        });
    }
    SpokeResult::Ok(batches)
}

/// Write one proposal's outcome under its stable identity, replacing this pass's earlier reading
/// of the same proposal and leaving ``created_at`` as first written.
pub async fn record_proposal(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    proposal: &ProposalRow,
) -> SpokeResult<()> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let (anchor, record_ids, decision) = match (
        serde_json::to_string(&proposal.anchor),
        serde_json::to_string(&proposal.record_ids),
        proposal
            .decision
            .as_ref()
            .map(serde_json::to_string)
            .transpose(),
    ) {
        (Ok(anchor), Ok(record_ids), Ok(decision)) => (anchor, record_ids, decision),
        _ => return storage(),
    };
    let claim_index = i64::from(proposal.claim_index);
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let written = sqlx::query(
        "INSERT INTO ingest_proposals \
         (space_id, requester, run_id, proposal_id, chunk_id, claim_index, kind, text, anchor_json, \
          extractor_digest, reviewer_digest, action, reviewer_reason, outcome, detail, retryable, \
          candidate_id, capture_receipt_id, review_receipt_id, record_ids_json, decision_json, \
          created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (space_id, requester, run_id, proposal_id) DO UPDATE SET \
          kind = excluded.kind, text = excluded.text, \
          reviewer_digest = excluded.reviewer_digest, action = excluded.action, \
          reviewer_reason = excluded.reviewer_reason, outcome = excluded.outcome, \
          detail = excluded.detail, retryable = excluded.retryable, \
          candidate_id = excluded.candidate_id, \
          capture_receipt_id = excluded.capture_receipt_id, \
          review_receipt_id = excluded.review_receipt_id, \
          record_ids_json = excluded.record_ids_json, \
          decision_json = excluded.decision_json, updated_at = excluded.updated_at",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .bind(&proposal.proposal_id)
    .bind(&proposal.chunk_id)
    .bind(claim_index)
    .bind(&proposal.kind)
    .bind(&proposal.text)
    .bind(&anchor)
    .bind(&proposal.extractor_digest)
    .bind(proposal.reviewer_digest.as_deref())
    .bind(proposal.action.as_deref())
    .bind(proposal.reviewer_reason.as_deref())
    .bind(&proposal.outcome)
    .bind(&proposal.detail)
    .bind(i64::from(proposal.retryable))
    .bind(&proposal.candidate_id)
    .bind(&proposal.capture_receipt_id)
    .bind(&proposal.review_receipt_id)
    .bind(&record_ids)
    .bind(decision.as_deref())
    .bind(&now)
    .bind(&now)
    .execute(&mut *lease)
    .await;
    match written {
        Ok(written) if written.rows_affected() == 1 => SpokeResult::Ok(()),
        _ => storage(),
    }
}

/// Every settled proposal of the run, in chunk ordinal then claim index order.
pub async fn proposals(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
) -> SpokeResult<Vec<ProposalRow>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let rows: Result<Vec<ProposalColumns>, sqlx::Error> = sqlx::query_as(
        "SELECT p.proposal_id, p.chunk_id, p.claim_index, p.kind, p.text, p.anchor_json, \
                p.extractor_digest, p.reviewer_digest, p.action, p.reviewer_reason, p.outcome, \
                p.detail, p.retryable, p.candidate_id, p.capture_receipt_id, \
                p.review_receipt_id, p.record_ids_json, p.decision_json \
         FROM ingest_proposals p \
         JOIN ingest_chunks c \
           ON c.space_id = p.space_id AND c.requester = p.requester AND c.run_id = p.run_id \
          AND c.chunk_id = p.chunk_id \
         WHERE p.space_id = ? AND p.requester = ? AND p.run_id = ? \
         ORDER BY c.ordinal, p.claim_index",
    )
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .fetch_all(&mut *lease)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return storage(),
    };
    match rows
        .into_iter()
        .map(proposal_of)
        .collect::<Option<Vec<_>>>()
    {
        Some(proposals) => SpokeResult::Ok(proposals),
        None => storage(),
    }
}

/// The proposal columns `proposals` selects, before the JSON members are decoded.
#[derive(sqlx::FromRow)]
struct ProposalColumns {
    proposal_id: String,
    chunk_id: String,
    claim_index: i64,
    kind: String,
    text: String,
    anchor_json: String,
    extractor_digest: String,
    reviewer_digest: Option<String>,
    action: Option<String>,
    reviewer_reason: Option<String>,
    outcome: String,
    detail: Option<String>,
    retryable: i64,
    candidate_id: Option<String>,
    capture_receipt_id: Option<String>,
    review_receipt_id: Option<String>,
    record_ids_json: String,
    decision_json: Option<String>,
}

fn proposal_of(columns: ProposalColumns) -> Option<ProposalRow> {
    Some(ProposalRow {
        proposal_id: columns.proposal_id,
        chunk_id: columns.chunk_id,
        claim_index: u32::try_from(columns.claim_index).ok()?,
        kind: columns.kind,
        text: columns.text,
        anchor: serde_json::from_str(&columns.anchor_json).ok()?,
        extractor_digest: columns.extractor_digest,
        reviewer_digest: columns.reviewer_digest,
        action: columns.action,
        reviewer_reason: columns.reviewer_reason,
        outcome: columns.outcome,
        detail: columns.detail,
        retryable: columns.retryable != 0,
        candidate_id: columns.candidate_id,
        capture_receipt_id: columns.capture_receipt_id,
        review_receipt_id: columns.review_receipt_id,
        record_ids: serde_json::from_str(&columns.record_ids_json).ok()?,
        decision: match columns.decision_json {
            Some(decision) => Some(serde_json::from_str(&decision).ok()?),
            None => None,
        },
    })
}

/// The provenance a proposal journaled, or `null` when it does not decode: a candidate whose
/// journaled evidence is unreadable is never admitted rather than falling back to the artifact.
fn journaled_anchor(anchor_json: &str) -> Value {
    serde_json::from_str(anchor_json).unwrap_or(Value::Null)
}

/// One document version's validated access reply, as some perspective run of this space journaled
/// it. Only the reply and its digest leave the store: the run id, its requester and its state stay
/// in the row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessReceipt {
    pub output: String,
    pub digest: String,
}

/// The newest journaled access reply carrying a date for one document version, whatever run or
/// writer of this space decided it.
///
/// The answer is space-wide, never one writer's bounded run list: a document another authorized
/// writer decided, or one decided long before the listing horizon, still answers its receipt. A
/// later `none` decision of the same version journals no date, so it is not a candidate here and
/// never replaces a date an earlier run read. A row whose reply and digest do not agree is
/// answered as it is: the caller's validation refuses it as a corrupt checkpoint, never as an
/// undecided document.
pub async fn access_receipt(
    connection: &ConnectionHandle,
    space_id: &str,
    document_id: &str,
    version: u64,
) -> SpokeResult<Option<AccessReceipt>> {
    let Ok(version) = i64::try_from(version) else {
        return SpokeResult::Ok(None);
    };
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let row: Result<Option<(String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT c.access_json, c.access_digest FROM ingest_chunks c \
         JOIN ingest_runs r ON r.space_id = c.space_id AND r.requester = c.requester \
                           AND r.run_id = c.run_id \
         WHERE c.space_id = ? AND c.document_id = ? AND c.document_version = ? \
           AND c.access_json IS NOT NULL AND c.access_digest IS NOT NULL \
           AND json_extract(c.access_json, '$.date_quote') IS NOT NULL \
           AND json_extract(r.manifest_json, '$.methodology_version') = ? \
         ORDER BY r.updated_at DESC, r.run_id DESC LIMIT 1",
    )
    .bind(space_id)
    .bind(document_id)
    .bind(version)
    .bind(PERSPECTIVE_METHODOLOGY_VERSION)
    .fetch_optional(&mut *lease)
    .await;
    match row {
        Ok(Some((output, digest))) => SpokeResult::Ok(Some(AccessReceipt { output, digest })),
        Ok(None) => SpokeResult::Ok(None),
        Err(_) => storage(),
    }
}

/// The most committed-fact candidates one candidate page answers.
pub const SETTLED_FACT_PAGE: i64 = 32;

/// One candidate committed fact of this Mind's perspective journal: the settled artifact's id, the
/// text settlement wrote, and the evidence settlement journaled for it. The run, the requester and
/// every other row member stay in the store, so a reader never learns whose writer settled it.
///
/// `anchor` is the proposal's own settlement-time record — the facts it resolved into and the date
/// it settled under — not the durable artifact's anchor, which any authorized writer may replace
/// afterwards. A read that compares the two proves the artifact still carries what settlement
/// wrote; a row whose anchor no longer decodes answers `null` and is never admitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettledFact {
    pub record_id: String,
    pub text: String,
    pub anchor: Value,
}

/// Where the next candidate page resumes: the newest row the previous page answered.
///
/// The cursor is opaque and only the candidate read interprets it. Its hidden members are the
/// sort key `(updated_at, requester, run_id, proposal_id)`: a proposal id is unique only inside one
/// writer's run (`PRIMARY KEY (space_id, requester, run_id, proposal_id)`), so two writers or two
/// runs can hold the same id at the same instant and the cursor must name the whole row.
#[derive(Clone, PartialEq, Eq)]
pub struct SettledFactCursor {
    updated_at: String,
    requester: String,
    run_id: String,
    proposal_id: String,
}

/// The predicates every candidate read shares: this Mind's committed, non-retryable perspective
/// proposals that name a settled artifact.
macro_rules! committed_facts {
    () => {
        "FROM ingest_proposals p \
         JOIN ingest_runs r ON r.space_id = p.space_id AND r.requester = p.requester \
                           AND r.run_id = p.run_id \
         WHERE p.space_id = ? \
           AND p.outcome = 'committed' AND p.retryable = 0 \
           AND (p.action IS NULL OR p.action <> 'reject') \
           AND json_type(p.record_ids_json, '$[0]') = 'text' \
           AND json_extract(r.manifest_json, '$.methodology_version') = ?"
    };
}

/// The newest page of committed facts, continued strictly after the previous page's newest row.
///
/// The sort key is the complete row identity plus the settlement write time, so equal instants
/// and equal proposal ids across writers or runs still answer each row exactly once.
const SETTLED_FACTS_PAGE: &str = concat!(
    "SELECT json_extract(p.record_ids_json, '$[0]') AS record_id, p.text AS text, \
            p.anchor_json AS anchor_json, \
            p.updated_at AS updated_at, p.requester AS requester, p.run_id AS run_id, \
            p.proposal_id AS proposal_id ",
    committed_facts!(),
    " AND (? IS NULL OR (p.updated_at, p.requester, p.run_id, p.proposal_id) < (?, ?, ?, ?)) \
     ORDER BY p.updated_at DESC, p.requester DESC, p.run_id DESC, p.proposal_id DESC LIMIT ?"
);

/// One committed fact by its settled artifact's id, the newest settlement of it first.
const SETTLED_FACT_BY_ID: &str = concat!(
    "SELECT json_extract(p.record_ids_json, '$[0]') AS record_id, p.text AS text, \
            p.anchor_json AS anchor_json, \
            p.updated_at AS updated_at, p.requester AS requester, p.run_id AS run_id, \
            p.proposal_id AS proposal_id ",
    committed_facts!(),
    " AND json_extract(p.record_ids_json, '$[0]') = ? \
     ORDER BY p.updated_at DESC, p.requester DESC, p.run_id DESC, p.proposal_id DESC LIMIT 1"
);

/// One bounded page of this Mind's committed facts, newest settlement first.
///
/// The page is space-wide: the artifacts another writer settled in this Mind are candidates here
/// too, because the caller's own live read of each artifact decides whether it can be admitted.
/// Ordering is each proposal's own settlement write time, then the row identity, so ties — even a
/// repeated proposal id across writers or runs — are deterministic. A page never materialises the
/// whole journal: the cursor continues strictly after the newest row the previous page answered,
/// and the run list, the run ids and the requesters never leave this function.
pub async fn settled_facts(
    connection: &ConnectionHandle,
    space_id: &str,
    after: Option<&SettledFactCursor>,
) -> SpokeResult<(Vec<SettledFact>, Option<SettledFactCursor>)> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let cursor = after.map(|cursor| {
        (
            cursor.updated_at.as_str(),
            cursor.requester.as_str(),
            cursor.run_id.as_str(),
            cursor.proposal_id.as_str(),
        )
    });
    let rows: Result<Vec<SettledFactColumns>, sqlx::Error> = sqlx::query_as(SETTLED_FACTS_PAGE)
        .bind(space_id)
        .bind(PERSPECTIVE_METHODOLOGY_VERSION)
        .bind(cursor.map(|cursor| cursor.0))
        .bind(cursor.map(|cursor| cursor.0))
        .bind(cursor.map(|cursor| cursor.1))
        .bind(cursor.map(|cursor| cursor.2))
        .bind(cursor.map(|cursor| cursor.3))
        .bind(SETTLED_FACT_PAGE)
        .fetch_all(&mut *lease)
        .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(_) => return storage(),
    };
    let next = if rows.len() as i64 == SETTLED_FACT_PAGE {
        rows.last().map(|row| SettledFactCursor {
            updated_at: row.updated_at.clone(),
            requester: row.requester.clone(),
            run_id: row.run_id.clone(),
            proposal_id: row.proposal_id.clone(),
        })
    } else {
        None
    };
    SpokeResult::Ok((
        rows.into_iter()
            .map(|row| SettledFact {
                record_id: row.record_id,
                text: row.text,
                anchor: journaled_anchor(&row.anchor_json),
            })
            .collect(),
        next,
    ))
}

/// One committed fact of this Mind by the settled artifact's id, whatever run or writer settled it.
///
/// Another Mind's artifact, a pending, retryable or rejected proposal and a row of another
/// methodology answer `None`, exactly like an id nothing settled.
pub async fn settled_fact(
    connection: &ConnectionHandle,
    space_id: &str,
    record_id: &str,
) -> SpokeResult<Option<SettledFact>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let row: Result<Option<SettledFactColumns>, sqlx::Error> = sqlx::query_as(SETTLED_FACT_BY_ID)
        .bind(space_id)
        .bind(PERSPECTIVE_METHODOLOGY_VERSION)
        .bind(record_id)
        .fetch_optional(&mut *lease)
        .await;
    match row {
        Ok(Some(row)) => SpokeResult::Ok(Some(SettledFact {
            record_id: row.record_id,
            text: row.text,
            anchor: journaled_anchor(&row.anchor_json),
        })),
        Ok(None) => SpokeResult::Ok(None),
        Err(_) => storage(),
    }
}

/// The tombstone marker of one memory record in this space, or `None` when the space has no such
/// row. Only the marker is selected: no content, provenance or anchor column crosses this read, so
/// a caller that already holds the committed id can tell a permitted deletion from an absent row.
pub async fn record_tombstone(
    connection: &ConnectionHandle,
    space_id: &str,
    record_id: &str,
) -> SpokeResult<Option<bool>> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let row: Result<Option<Option<String>>, sqlx::Error> = sqlx::query_scalar(
        "SELECT tombstone_json FROM memory_records WHERE space_id = ? AND record_id = ?",
    )
    .bind(space_id)
    .bind(record_id)
    .fetch_optional(&mut *lease)
    .await;
    match row {
        Ok(Some(tombstone)) => SpokeResult::Ok(Some(tombstone.is_some())),
        Ok(None) => SpokeResult::Ok(None),
        Err(_) => storage(),
    }
}

/// The candidate columns both reads select.
#[derive(sqlx::FromRow)]
struct SettledFactColumns {
    record_id: String,
    text: String,
    anchor_json: String,
    updated_at: String,
    requester: String,
    run_id: String,
    proposal_id: String,
}

/// Persist the complete report in the same statement that marks the run terminal.
pub async fn finish(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
    state: &str,
    report: &Value,
) -> SpokeResult<()> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let Ok(report_json) = serde_json::to_string(report) else {
        return storage();
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let written = sqlx::query(
        "UPDATE ingest_runs SET state = ?, report_json = ?, updated_at = ? \
         WHERE space_id = ? AND requester = ? AND run_id = ?",
    )
    .bind(state)
    .bind(&report_json)
    .bind(&now)
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .execute(&mut *lease)
    .await;
    match written {
        Ok(written) if written.rows_affected() == 1 => SpokeResult::Ok(()),
        _ => storage(),
    }
}

/// Offline store-owner recovery for the one unfinished perspective run of a Mind.
///
/// **Offline maintenance only.** The caller must be the database's single owner with no live
/// worker: the owning session has exited and this maintenance process opened the store in its
/// place. Nothing here proves liveness, expires a run, seizes a run from a live session or grants
/// any caller permission; it is reachable only from this storage boundary, never from the Viewer
/// or the Native Shell surface.
///
/// The row is marked `failed` only while it is unfinished and only when its own manifest names
/// [`PERSPECTIVE_METHODOLOGY_VERSION`]. Its manifest, chunks, proposals and batch checkpoints stay,
/// so prior history is retained; only the terminal state and a fixed report are written. A
/// finished or absent run, another requester's run under the same id and a run journaled under
/// another methodology match no row and answer one refusal, so a stale replacement is never
/// touched and nothing about a foreign run is revealed.
///
/// `completed`, `failed` and `partial` are terminal for this release: a run finished as `partial`
/// already closed its exclusive attempt, so this release never revives or reopens it. It settles
/// only the run that still holds the exclusive slot; a v1 `partial` run is not this contract's
/// target and keeps its v1 resume path.
pub async fn abandon_run_offline(
    connection: &ConnectionHandle,
    key: RunKey<'_>,
) -> SpokeResult<()> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage(),
    };
    let Ok(report_json) = serde_json::to_string(&serde_json::json!({"abandoned": true})) else {
        return storage();
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let written = sqlx::query(
        "UPDATE ingest_runs SET state = ?, report_json = ?, updated_at = ? \
         WHERE space_id = ? AND requester = ? AND run_id = ? \
           AND state NOT IN (?, ?, ?) \
           AND json_extract(manifest_json, '$.methodology_version') = ?",
    )
    .bind(STATE_FAILED)
    .bind(&report_json)
    .bind(&now)
    .bind(key.space_id)
    .bind(key.requester)
    .bind(key.run_id)
    .bind(STATE_COMPLETED)
    .bind(STATE_FAILED)
    .bind(STATE_PARTIAL)
    .bind(PERSPECTIVE_METHODOLOGY_VERSION)
    .execute(&mut *lease)
    .await;
    match written {
        Ok(written) if written.rows_affected() == 1 => SpokeResult::Ok(()),
        Ok(_) => invalid("no unfinished perspective run matches this identity"),
        Err(_) => storage(),
    }
}

fn storage<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        "the ingest journal is unavailable",
        None,
    )
}

fn conflict<T>(message: &str) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::IdempotencyConflict, message, None)
}

fn invalid<T>(message: &str) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

fn invalid_with_reason<T>(message: &str, reason: &str) -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert("reason".to_string(), Value::from(reason));
    spoke_reject(SpokeRejectCode::InvalidInput, message, Some(details))
}
