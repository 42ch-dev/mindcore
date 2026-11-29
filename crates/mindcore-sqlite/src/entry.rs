//! The write entry's statement layer over one tenant authority database.
//!
//! Every function here is one rule from `write-entry-orchestration.md` and issues its own
//! `BEGIN IMMEDIATE` where the rule names a transaction (I1, I1′, I2, I3, activation). No
//! transaction spans a Git write and no Git operation runs inside one: the orchestrator stages
//! outside, then calls the transaction that records the outcome.
//!
//! The tables carry no tenant column — the database file is the tenant — so each function takes
//! the tenant's pool and nothing else selects rows.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::{Row, SqlitePool};

/// Unwrap a [`SpokeResult`], returning its refusal from the enclosing function.
///
/// `SpokeResult` carries no `Try`, and every statement here answers the protocol envelope rather
/// than a private error type, so the unwrap is one macro instead of a match at each call.
macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// The provider metadata key the activation marker lives under.
pub const ACTIVATION_KEY: &str = "knowledge.activation";

/// The value the activation marker holds once a tenant has seeded its legacy claims.
pub const ACTIVATION_ACTIVE: &str = "active";

/// `details.reason` of a refusal whose intent or claim primary key is already taken.
pub const REQUEST_ID_TAKEN: &str = "REQUEST_ID_TAKEN";

/// `details.reason` of a refusal naming a claim another request reserves or a document occupies.
pub const CLAIM_TAKEN: &str = "CLAIM_TAKEN";

/// One named target of a write: a document's collection and entry id.
///
/// Stored in `write_intents.targets` in the caller's input order, one object per document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentTarget {
    pub collection: String,
    pub entry_id: String,
}

/// One declared dependency: the version of a document the writer read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dependency {
    pub collection: String,
    pub entry_id: String,
    pub version: u64,
}

/// The lifecycle state of one write intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntentState {
    /// Admitted; an attempt may or may not exist, and the lease bounds the attempt.
    Staging,
    /// No attempt can publish this request; the claim is free.
    Released,
    /// The receipt is written; terminal.
    Settled,
}

impl IntentState {
    fn parse(state: &str) -> Option<Self> {
        match state {
            "staging" => Some(Self::Staging),
            "released" => Some(Self::Released),
            "settled" => Some(Self::Settled),
            _ => None,
        }
    }
}

/// The terminal receipt state, written once by the decider's read repair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptState {
    /// Every target the request names is published.
    Committed,
    /// The batch settled with at least one target unpublished.
    Incomplete,
}

impl ReceiptState {
    fn parse(receipt: &str) -> Option<Self> {
        match receipt {
            "committed" => Some(Self::Committed),
            "incomplete" => Some(Self::Incomplete),
            _ => None,
        }
    }
}

/// One stored intent, as the orchestrator and the sweeper read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteIntent {
    pub principal_id: String,
    pub request_id: String,
    pub session_id: String,
    pub request_digest: String,
    pub tool: String,
    pub compiler: String,
    pub targets: Vec<IntentTarget>,
    pub dependencies: Vec<Dependency>,
    pub state: IntentState,
    /// The live attempt credential of the most recent attempt.
    pub attempt: Option<String>,
    pub attempt_seq: i64,
    pub lease_expires_at: String,
    pub receipt: Option<ReceiptState>,
    pub outcomes: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// What transaction I1 writes: the intent row and its reservation lease.
pub struct NewIntent<'a> {
    pub principal_id: &'a str,
    pub request_id: &'a str,
    pub session_id: &'a str,
    pub request_digest: &'a str,
    pub tool: &'a str,
    pub compiler: &'a str,
    pub targets: &'a [IntentTarget],
    pub dependencies: &'a [Dependency],
    pub lease_expires_at: &'a str,
}

/// One reserved document id.
pub struct ClaimTarget<'a> {
    pub collection: &'a str,
    pub entry_id: &'a str,
}

/// The claim inventory states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimState {
    /// An attempt holds the id; no published document exists.
    Reserved,
    /// A file-store document owns the id, live or tombstoned.
    Published,
    /// An existing SQLite row owns the id; activation writes it once and it never changes.
    LegacyOccupied,
}

impl ClaimState {
    fn parse(state: &str) -> Option<Self> {
        match state {
            "reserved" => Some(Self::Reserved),
            "published" => Some(Self::Published),
            "legacy_occupied" => Some(Self::LegacyOccupied),
            _ => None,
        }
    }
}

/// One claim row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub collection: String,
    pub entry_id: String,
    pub state: ClaimState,
    pub principal_id: Option<String>,
    pub request_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One recorded dependency move, as the projection stage reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteFinding {
    pub request_id: String,
    pub document_collection: String,
    pub document_entry_id: String,
    pub document_version: i64,
    pub document_commit: String,
    pub moves: String,
    pub created_at: String,
}

/// One dependency that moved after the write's check: its declared and observed versions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyMove {
    pub collection: String,
    pub entry_id: String,
    pub declared_version: u64,
    pub observed_version: u64,
}

/// Insert one intent row (transaction I1's intent half).
///
/// The primary key is the write's identity, so a racing duplicate of the same
/// `(principal_id, request_id)` is refused rather than merged: the winner's row stands.
pub async fn insert_intent(pool: &SqlitePool, intent: &NewIntent<'_>) -> SpokeResult<()> {
    let targets = ok!(encode_targets(intent.targets));
    let dependencies = ok!(encode_dependencies(intent.dependencies));
    let now = now_stamp();
    let inserted = sqlx::query(
        "INSERT INTO write_intents (\
             principal_id, request_id, session_id, request_digest, tool, compiler, targets, \
             dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, outcomes, \
             created_at, updated_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'staging', NULL, 0, ?, NULL, NULL, ?, ?)",
    )
    .bind(intent.principal_id)
    .bind(intent.request_id)
    .bind(intent.session_id)
    .bind(intent.request_digest)
    .bind(intent.tool)
    .bind(intent.compiler)
    .bind(targets)
    .bind(dependencies)
    .bind(intent.lease_expires_at)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await;
    match inserted {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) if taken(&error) => conflict(
            SpokeRejectCode::IdempotencyConflict,
            REQUEST_ID_TAKEN,
            "this request id already holds an intent",
        ),
        Err(error) => storage("the write intent could not be recorded", &error),
    }
}

/// Advance one intent to `staging` under a new attempt (transaction I1′'s intent half).
///
/// The row is written only while it is not `settled` and still at `expected_attempt_seq`, the
/// value the retry read, so a concurrent retry, the sweeper and this retry cannot both advance
/// the same request. A row that moved under the caller answers `None`; the caller re-reads and
/// re-decides.
pub async fn advance_intent(
    pool: &SqlitePool,
    principal_id: &str,
    request_id: &str,
    expected_attempt_seq: i64,
    attempt: &str,
    lease_expires_at: &str,
) -> SpokeResult<Option<i64>> {
    let advanced = sqlx::query(
        "UPDATE write_intents \
         SET state = 'staging', attempt = ?, attempt_seq = attempt_seq + 1, \
             lease_expires_at = ?, updated_at = ? \
         WHERE principal_id = ? AND request_id = ? \
           AND state <> 'settled' AND attempt_seq = ?",
    )
    .bind(attempt)
    .bind(lease_expires_at)
    .bind(now_stamp())
    .bind(principal_id)
    .bind(request_id)
    .bind(expected_attempt_seq)
    .execute(pool)
    .await;
    match advanced {
        Ok(result) if result.rows_affected() == 1 => {
            SpokeResult::Ok(Some(expected_attempt_seq + 1))
        }
        Ok(_) => SpokeResult::Ok(None),
        Err(error) => storage("the write intent could not be advanced", &error),
    }
}

/// Read one intent by its key, or `None` when the key holds no row.
pub async fn read_intent(
    pool: &SqlitePool,
    principal_id: &str,
    request_id: &str,
) -> SpokeResult<Option<WriteIntent>> {
    let row = sqlx::query(
        "SELECT principal_id, request_id, session_id, request_digest, tool, compiler, targets, \
                dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, outcomes, \
                created_at, updated_at \
         FROM write_intents WHERE principal_id = ? AND request_id = ?",
    )
    .bind(principal_id)
    .bind(request_id)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => return storage("the write intent could not be read", &error),
    };
    let Some(row) = row else {
        return SpokeResult::Ok(None);
    };
    match decode_intent(&row) {
        SpokeResult::Ok(intent) => SpokeResult::Ok(Some(intent)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Every `staging` intent whose lease expired, oldest lease first, bounded by `limit`.
///
/// The order is total, so every sweeper pass makes progress and no row starves.
pub async fn expired_intents(
    pool: &SqlitePool,
    now: &str,
    limit: i64,
) -> SpokeResult<Vec<(String, String, Option<String>)>> {
    let rows = sqlx::query(
        "SELECT principal_id, request_id, attempt FROM write_intents \
         WHERE state = 'staging' AND lease_expires_at <= ? \
         ORDER BY lease_expires_at, principal_id, request_id LIMIT ?",
    )
    .bind(now)
    .bind(limit)
    .fetch_all(pool)
    .await;
    match rows {
        Ok(rows) => SpokeResult::Ok(
            rows.iter()
                .map(|row| {
                    (
                        row.get::<String, _>(0),
                        row.get::<String, _>(1),
                        row.get::<Option<String>, _>(2),
                    )
                })
                .collect(),
        ),
        Err(error) => storage("the expired write intents could not be read", &error),
    }
}

/// Reserve one document id for `(principal_id, request_id)` (transaction I1's claim half).
///
/// A claim another request reserves, or a document an existing row or file already occupies,
/// refuses. Only an absent id becomes `reserved`, so no two requests can both believe they may
/// create one document.
pub async fn reserve_claim(
    pool: &SqlitePool,
    principal_id: &str,
    request_id: &str,
    target: &ClaimTarget<'_>,
) -> SpokeResult<()> {
    let now = now_stamp();
    let inserted = sqlx::query(
        "INSERT INTO knowledge_claims (\
             collection, entry_id, state, principal_id, request_id, created_at, updated_at\
         ) VALUES (?, ?, 'reserved', ?, ?, ?, ?)",
    )
    .bind(target.collection)
    .bind(target.entry_id)
    .bind(principal_id)
    .bind(request_id)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await;
    match inserted {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) if taken(&error) => conflict(
            SpokeRejectCode::RevisionConflict,
            CLAIM_TAKEN,
            "another write holds this document id",
        ),
        Err(error) => storage("the document claim could not be reserved", &error),
    }
}

/// Read one claim, or `None` when the id is unclaimed.
pub async fn read_claim(
    pool: &SqlitePool,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<Claim>> {
    let row = sqlx::query(
        "SELECT collection, entry_id, state, principal_id, request_id, created_at, updated_at \
         FROM knowledge_claims WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(pool)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => return storage("the document claim could not be read", &error),
    };
    let Some(row) = row else {
        return SpokeResult::Ok(None);
    };
    let state: String = row.get(2);
    let Some(state) = ClaimState::parse(&state) else {
        return corrupt("state", &state);
    };
    SpokeResult::Ok(Some(Claim {
        collection: row.get(0),
        entry_id: row.get(1),
        state,
        principal_id: row.get(3),
        request_id: row.get(4),
        created_at: row.get(5),
        updated_at: row.get(6),
    }))
}

/// Mark this request's reservation `published` (transaction I2's claim half).
///
/// A repair writes the same row again, so the statement is idempotent: only a `reserved` row moves,
/// and only while this request owns it. A row already `published` by this request is left alone.
pub async fn publish_claim(
    pool: &SqlitePool,
    principal_id: &str,
    request_id: &str,
    target: &ClaimTarget<'_>,
) -> SpokeResult<()> {
    let published = sqlx::query(
        "UPDATE knowledge_claims SET state = 'published', principal_id = NULL, \
             request_id = NULL, updated_at = ? \
         WHERE collection = ? AND entry_id = ? \
           AND (state = 'published' \
                OR (state = 'reserved' AND principal_id = ? AND request_id = ?))",
    )
    .bind(now_stamp())
    .bind(target.collection)
    .bind(target.entry_id)
    .bind(principal_id)
    .bind(request_id)
    .execute(pool)
    .await;
    match published {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the document claim could not be published", &error),
    }
}

/// Delete this request's reservations for `targets` (transaction I3's claim half).
///
/// A claim that already reads `published` is never deleted: a head first, a claim second, and a
/// claim is never released while a head exists.
pub async fn release_claims(
    pool: &SqlitePool,
    principal_id: &str,
    request_id: &str,
    targets: &[ClaimTarget<'_>],
) -> SpokeResult<()> {
    for target in targets {
        let released = sqlx::query(
            "DELETE FROM knowledge_claims \
             WHERE state = 'reserved' AND principal_id = ? AND request_id = ? \
               AND collection = ? AND entry_id = ?",
        )
        .bind(principal_id)
        .bind(request_id)
        .bind(target.collection)
        .bind(target.entry_id)
        .execute(pool)
        .await;
        if let Err(error) = released {
            return storage("the document claim could not be released", &error);
        }
    }
    SpokeResult::Ok(())
}

/// Record one post-publication dependency finding (transaction I2's finding half).
///
/// The primary key makes the write idempotent: a repeated post-check inserts nothing, and the
/// write stands.
pub async fn insert_finding(
    pool: &SqlitePool,
    request_id: &str,
    document_collection: &str,
    document_entry_id: &str,
    document_version: u64,
    document_commit: &str,
    moves: &[DependencyMove],
) -> SpokeResult<()> {
    let moves = match serde_json::to_string(moves) {
        Ok(moves) => moves,
        Err(error) => {
            return storage(
                "the dependency moves could not be encoded",
                &sqlx::Error::Protocol(error.to_string()),
            )
        }
    };
    let Ok(document_version) = i64::try_from(document_version) else {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            "a published document version has no integer column",
            None,
        );
    };
    let inserted = sqlx::query(
        "INSERT INTO knowledge_write_findings (\
             request_id, document_collection, document_entry_id, document_version, \
             document_commit, moves, created_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (request_id, document_collection, document_entry_id) DO NOTHING",
    )
    .bind(request_id)
    .bind(document_collection)
    .bind(document_entry_id)
    .bind(document_version)
    .bind(document_commit)
    .bind(moves)
    .bind(now_stamp())
    .execute(pool)
    .await;
    match inserted {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the dependency finding could not be recorded", &error),
    }
}

/// Every finding recorded for `request_id`, newest document first within one request.
pub async fn read_findings(pool: &SqlitePool, request_id: &str) -> SpokeResult<Vec<WriteFinding>> {
    let rows = sqlx::query(
        "SELECT request_id, document_collection, document_entry_id, document_version, \
                document_commit, moves, created_at \
         FROM knowledge_write_findings WHERE request_id = ? \
         ORDER BY document_collection, document_entry_id",
    )
    .bind(request_id)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return storage("the dependency findings could not be read", &error),
    };
    SpokeResult::Ok(
        rows.iter()
            .map(|row| WriteFinding {
                request_id: row.get(0),
                document_collection: row.get(1),
                document_entry_id: row.get(2),
                document_version: row.get(3),
                document_commit: row.get(4),
                moves: row.get(5),
                created_at: row.get(6),
            })
            .collect(),
    )
}

/// Whether this authority has run its activation transaction.
pub async fn is_activated(pool: &SqlitePool) -> SpokeResult<bool> {
    let marker: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT value FROM memory_provider_meta WHERE key = ?")
            .bind(ACTIVATION_KEY)
            .fetch_optional(pool)
            .await;
    match marker {
        Ok(Some(value)) => SpokeResult::Ok(value == ACTIVATION_ACTIVE),
        Ok(None) => SpokeResult::Ok(false),
        Err(error) => storage("the activation marker could not be read", &error),
    }
}

/// Run the activation transaction once per authority: seed `legacy_occupied` for every existing
/// `spec.` row and write the marker, in one `BEGIN IMMEDIATE`.
///
/// A second run reads the marker inside the same reservation and writes nothing. The single writer
/// serializes two processes, so both cannot activate: the second reads the marker.
pub async fn activate(pool: &SqlitePool) -> SpokeResult<u64> {
    let mut tx = match pool.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(error) => return storage("the activation transaction could not begin", &error),
    };
    let marker: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT value FROM memory_provider_meta WHERE key = ?")
            .bind(ACTIVATION_KEY)
            .fetch_optional(&mut *tx)
            .await;
    match marker {
        Ok(Some(_)) => {
            if let Err(error) = tx.rollback().await {
                return storage("the activation transaction could not be ended", &error);
            }
            return SpokeResult::Ok(0);
        }
        Ok(None) => {}
        Err(error) => return storage("the activation marker could not be read", &error),
    }
    let now = now_stamp();
    let seeded = sqlx::query(
        "INSERT INTO knowledge_claims (\
             collection, entry_id, state, principal_id, request_id, created_at, updated_at\
         ) SELECT collection, entry_id, 'legacy_occupied', NULL, NULL, ?, ? \
         FROM knowledge_entries WHERE entry_id LIKE 'spec.%' \
         ON CONFLICT (collection, entry_id) DO NOTHING",
    )
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await;
    let seeded = match seeded {
        Ok(result) => result.rows_affected(),
        Err(error) => return storage("the legacy claims could not be seeded", &error),
    };
    let marked =
        sqlx::query("INSERT INTO memory_provider_meta (key, value, updated_at) VALUES (?, ?, ?)")
            .bind(ACTIVATION_KEY)
            .bind(ACTIVATION_ACTIVE)
            .bind(&now)
            .execute(&mut *tx)
            .await;
    if let Err(error) = marked {
        return storage("the activation marker could not be written", &error);
    }
    match tx.commit().await {
        Ok(()) => SpokeResult::Ok(seeded),
        Err(error) => storage("the activation transaction could not be committed", &error),
    }
}

/// `[{"collection":…,"entry_id":…}]` in input order.
fn encode_targets(targets: &[IntentTarget]) -> SpokeResult<String> {
    match serde_json::to_string(targets) {
        Ok(encoded) => SpokeResult::Ok(encoded),
        Err(error) => storage(
            "the intent targets could not be encoded",
            &sqlx::Error::Protocol(error.to_string()),
        ),
    }
}

/// `[{"collection":…,"entry_id":…,"version":…}]` sorted by `(collection, entry_id)`.
///
/// The value is rebuilt from the parsed declaration, never copied from request bytes, so one
/// declaration has one stored spelling.
fn encode_dependencies(dependencies: &[Dependency]) -> SpokeResult<String> {
    let mut dependencies = dependencies.to_vec();
    dependencies.sort_by(|left, right| {
        (&left.collection, &left.entry_id).cmp(&(&right.collection, &right.entry_id))
    });
    match serde_json::to_string(&dependencies) {
        Ok(encoded) => SpokeResult::Ok(encoded),
        Err(error) => storage(
            "the intent dependencies could not be encoded",
            &sqlx::Error::Protocol(error.to_string()),
        ),
    }
}

fn decode_intent(row: &sqlx::sqlite::SqliteRow) -> SpokeResult<WriteIntent> {
    let state: String = row.get(8);
    let Some(state) = IntentState::parse(&state) else {
        return corrupt("state", &state);
    };
    let receipt: Option<String> = row.get(12);
    let receipt = match receipt {
        Some(receipt) => match ReceiptState::parse(&receipt) {
            Some(parsed) => Some(parsed),
            None => return corrupt("receipt", &receipt),
        },
        None => None,
    };
    let targets: String = row.get(6);
    let targets = ok!(decode_json("targets", &targets));
    let dependencies: String = row.get(7);
    let dependencies = ok!(decode_json("dependencies", &dependencies));
    SpokeResult::Ok(WriteIntent {
        principal_id: row.get(0),
        request_id: row.get(1),
        session_id: row.get(2),
        request_digest: row.get(3),
        tool: row.get(4),
        compiler: row.get(5),
        targets,
        dependencies,
        state,
        attempt: row.get(9),
        attempt_seq: row.get(10),
        lease_expires_at: row.get(11),
        receipt,
        outcomes: row.get(13),
        created_at: row.get(14),
        updated_at: row.get(15),
    })
}

/// One stored JSON column as its typed value.
fn decode_json<T: serde::de::DeserializeOwned>(column: &str, value: &str) -> SpokeResult<T> {
    match serde_json::from_str(value) {
        Ok(decoded) => SpokeResult::Ok(decoded),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("stored {column} is not the value this layer writes: {error}"),
            None,
        ),
    }
}

/// The house timestamp: RFC 3339 with nanoseconds in UTC, as every knowledge column writes it.
fn now_stamp() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

/// Whether a statement failed because a primary or unique key is already taken.
fn taken(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(database) if database.is_unique_violation())
}

/// One storage failure as the orchestrator's refusal: the driver message names local tables.
fn storage<T>(context: &str, error: &sqlx::Error) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}

/// A row the schema's `CHECK`s admit but this layer's decode does not.
fn corrupt<T>(column: &str, value: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("stored {column} {value:?} is not a value this layer writes"),
        None,
    )
}

/// The `details.reason` one already-taken key carries, with the code the step's rule names.
fn conflict<T>(code: SpokeRejectCode, reason: &str, message: &str) -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_string(),
        serde_json::Value::String(reason.to_string()),
    );
    SpokeResult::Reject(SpokeReject {
        code,
        message: message.to_string(),
        details: Some(details),
    })
}
