//! The write entry's statement layer over one tenant authority database.
//!
//! A rule is the atomic unit: `insert_intent` (I1), `advance_intent` (I1′), `release_claims` (I3),
//! `publish_claim` (I2-repair) and `activate` each open one `BEGIN IMMEDIATE` and compose their
//! statements over that transaction's connection. The statements themselves
//! ([`insert_intent_row`], [`admit_claim_row`], [`reserve_claim_row`], [`advance_intent_row`],
//! [`release_intent_row`], [`release_claim_rows`], [`publish_claim_row`], [`settle_intent_row`],
//! [`insert_finding_row`])
//! take the caller's connection, so the I2 rule can join them without a second transaction or a
//! second connection.
//!
//! No transaction spans a Git write and no Git operation runs inside one: the orchestrator stages
//! outside, then calls the transaction that records the outcome.
//!
//! The tables carry no tenant column — the database file is the tenant — so each function takes
//! the tenant's one connection and nothing else selects rows.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::KnowledgeEntry;
use sqlx::sqlite::SqliteConnection;
use sqlx::Row;

use crate::connection::{ConnectionHandle, ConnectionLease};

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

/// The byte bound on a request id (`write-entry-orchestration.md` §1.1).
///
/// SQLite's `length()` counts characters, so the DDL's `CHECK` alone admits a multibyte id longer
/// than 128 bytes; this layer is where the byte domain is enforced.
const MAX_REQUEST_ID_BYTES: usize = 128;

/// `details.reason` of a refusal whose intent or claim primary key is already taken.
pub const REQUEST_ID_TAKEN: &str = "REQUEST_ID_TAKEN";

/// `details.reason` of an admission whose request id is declared for other bytes: one batch
/// identity never names two operations, even before its gate intent exists.
pub const REQUEST_DIGEST_MISMATCH: &str = "REQUEST_DIGEST_MISMATCH";

/// `details.reason` of a request id outside its 1–128-byte domain.
pub const REQUEST_ID_REQUIRED: &str = "REQUEST_ID_REQUIRED";

/// `details.reason` of a refusal naming a claim another request reserves.
pub const CLAIM_RESERVED: &str = "CLAIM_RESERVED";

/// `details.reason` of a refusal naming a document id an existing row already owns.
pub const LEGACY_OCCUPIED: &str = "LEGACY_OCCUPIED";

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

/// One target's witness, recorded at step 4b: the commit the attempt staged against (`base`) and
/// the candidate it staged (`commit`). `write-entry-orchestration.md` §2.2, "The publication
/// witness is staged, then proved by reachability".
///
/// Stored in `knowledge_staged_commits`, append-only, in the intent's target input order: one row
/// per `(target, candidate)` that step 4b staged. `base` is what keeps an in-flight poll cheap:
/// `head == base` proves the attempt has not published yet with one ref read and no ancestry query.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedCommit {
    pub collection: String,
    pub entry_id: String,
    /// The head the attempt staged against; `None` for a create, which has no base.
    pub base: Option<String>,
    pub commit: String,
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
    /// The Mind the write targets; part of the intent's key.
    pub collection: String,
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
///
/// `targets` carries each target with the operation the gate resolved for it, so an update or a
/// delete of a published document is admitted while a create racing for one is refused.
pub struct NewIntent<'a> {
    /// The Mind the write targets; one intent is one Mind's operation.
    pub collection: &'a str,
    pub principal_id: &'a str,
    pub request_id: &'a str,
    pub session_id: &'a str,
    pub request_digest: &'a str,
    pub tool: &'a str,
    pub compiler: &'a str,
    pub targets: &'a [AdmittedTarget<'a>],
    pub dependencies: &'a [Dependency],
    pub lease_expires_at: &'a str,
}

/// One reserved document id.
pub struct ClaimTarget<'a> {
    pub collection: &'a str,
    pub entry_id: &'a str,
}

/// What a write does to one target, as the gate resolved it before I1.
///
/// A `published` claim belongs to the document rather than to any request, so an update or a
/// delete keeps it untouched and a create that finds one is refused. I1 carries one of these per
/// target, in the intent's target order (`tenant-authority.md` §2.1, "I1 admission of published
/// targets"); the fence step still owns whether the operation itself is legal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetOperation {
    /// The id must be unclaimed: a document that already exists refuses the create.
    Create,
    /// The document exists; its published claim stays in place.
    Update,
    /// The document exists and this write tombstones it; its published claim stays in place.
    Delete,
}

impl TargetOperation {
    /// Whether an existing published claim for this target stays in place.
    fn keeps_published(self) -> bool {
        matches!(self, Self::Update | Self::Delete)
    }
}

/// One target of a write together with what the operation does to it.
///
/// The gate resolves the operation kind from the claim it read, so I1 never has to guess whether
/// a `published` claim is one this write updates or one a create lost.
pub struct AdmittedTarget<'a> {
    pub collection: &'a str,
    pub entry_id: &'a str,
    pub operation: TargetOperation,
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
    pub principal_id: String,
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

/// Transaction I1: record the intent and admit every target, in one `BEGIN IMMEDIATE`.
///
/// One rule, one transaction: a target another request holds rolls the intent row back, so a
/// write the gate refused leaves no intent and no reservation behind. A target whose operation
/// updates or deletes a document whose claim already reads `published` keeps that claim: I1
/// inserts no `reserved` row and never rewrites `published` back.
pub async fn insert_intent(
    connection: &ConnectionHandle,
    intent: &NewIntent<'_>,
) -> SpokeResult<()> {
    let mut lease = ok!(acquire(connection).await);
    ok!(begin(&mut lease, "the write intent transaction").await);
    ok!(insert_intent_row(&mut lease, intent).await);
    for target in intent.targets {
        ok!(admit_claim_row(
            &mut lease,
            intent.principal_id,
            intent.request_id,
            &ClaimTarget {
                collection: target.collection,
                entry_id: target.entry_id,
            },
            target.operation,
        )
        .await);
    }
    ok!(commit(&mut lease, "the write intent transaction").await);
    SpokeResult::Ok(())
}

/// Admit one target for `(principal_id, request_id)`, inside the caller's transaction.
///
/// A `published` claim a create reaches is refused, because a document already owns the id; the
/// same claim under an update or a delete stays untouched, so the write continues against the
/// document instead of reserving it (`tenant-authority.md` §2.1). Every other state routes to
/// [`reserve_claim_row`].
pub async fn admit_claim_row(
    conn: &mut SqliteConnection,
    principal_id: &str,
    request_id: &str,
    target: &ClaimTarget<'_>,
    operation: TargetOperation,
) -> SpokeResult<()> {
    let existing = ok!(read_claim_row(conn, target.collection, target.entry_id).await);
    if let Some(claim) = existing {
        if claim.state == ClaimState::Published && operation.keeps_published() {
            return SpokeResult::Ok(());
        }
    }
    reserve_claim_row(conn, principal_id, request_id, target).await
}

/// Insert one intent row, inside the caller's transaction.
///
/// The primary key is the write's identity, so a racing duplicate of the same
/// `(principal_id, request_id)` is refused rather than merged: the winner's row stands. The
/// request id's byte bound is checked here, because `length()` in the DDL counts characters.
pub async fn insert_intent_row(
    conn: &mut SqliteConnection,
    intent: &NewIntent<'_>,
) -> SpokeResult<()> {
    let bytes = intent.request_id.len();
    if bytes == 0 || bytes > MAX_REQUEST_ID_BYTES {
        return refusal(
            SpokeRejectCode::InvalidInput,
            REQUEST_ID_REQUIRED,
            &format!("the request id is {bytes} bytes; the domain is 1 to {MAX_REQUEST_ID_BYTES}"),
        );
    }
    // The ownership consult, in this admission's own transaction: a request id a batch
    // declaration has taken (the batch gate's own request id, transferred to the sequential
    // fallback) cannot be admitted by the gate afterwards — the refusal names the ownership
    // state, and the sequence remains the identity's only writer.
    if let Some((mechanism, declared_digest)) = ok!(crate::batch::declaration_binding(
        conn,
        crate::batch::scope_of_collection(intent.collection),
        intent.principal_id,
        intent.request_id,
    )
    .await)
    {
        if mechanism != crate::batch::GATE_MECHANISM {
            return refusal(
                SpokeRejectCode::RevisionConflict,
                crate::batch::BATCH_MECHANISM_MISMATCH,
                "this batch identity already runs on the other document mechanism",
            );
        }
        // The declaration commits before its gate intent exists, so the mechanism alone cannot
        // bind the bytes: an admission naming other bytes must conflict here, without inserting,
        // or it would pin a different operation under the identity the batch still names.
        if declared_digest != intent.request_digest {
            return refusal(
                SpokeRejectCode::IdempotencyConflict,
                REQUEST_DIGEST_MISMATCH,
                "this batch identity already holds different bytes",
            );
        }
    }
    let targets = ok!(encode_targets(intent.targets));
    let dependencies = ok!(encode_dependencies(intent.dependencies));
    let now = now_stamp();
    let inserted = sqlx::query(
        "INSERT INTO write_intents (\
             collection, principal_id, request_id, session_id, request_digest, tool, compiler, \
             targets, dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, \
             outcomes, created_at, updated_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'staging', NULL, 0, ?, NULL, NULL, ?, ?)",
    )
    .bind(intent.collection)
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
    .execute(&mut *conn)
    .await;
    match inserted {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) if taken(&error) => refusal(
            SpokeRejectCode::IdempotencyConflict,
            REQUEST_ID_TAKEN,
            "this request id already holds an intent",
        ),
        Err(error) => storage("the write intent could not be recorded", &error),
    }
}

/// Transaction I1′: advance one intent to `staging` under a new attempt and re-admit its targets,
/// in one transaction.
///
/// A row that moved under the caller answers `None`; the caller re-reads and re-decides. The
/// retry's target list is compared with the persisted one **first**, in the same transaction, so an
/// empty, partial, superset or substituted list refuses `DOCUMENT_REF_MISMATCH` before the row is
/// touched. The targets are then admitted in the same transaction as the advance, so a claim
/// another request took after this one released it rolls the advance back: no intent can read
/// `staging` while a target it must own is held elsewhere (`tenant-authority.md` §2.1). A published
/// claim that belongs to the document stays in place exactly as it does in I1.
///
/// The comparison is on the stored addresses only, because the stored target carries no operation:
/// an operation kind is what the gate resolved for this request, and admission reads it per target.
pub async fn advance_intent(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    expected_attempt_seq: i64,
    attempt: &str,
    lease_expires_at: &str,
    targets: &[AdmittedTarget<'_>],
) -> SpokeResult<Option<i64>> {
    let mut lease = ok!(acquire(connection).await);
    let Some(collection) = targets.first().map(|target| target.collection) else {
        return refusal(
            SpokeRejectCode::InvalidInput,
            DOCUMENT_REF_MISMATCH,
            "the retry names no target",
        );
    };
    ok!(begin(&mut lease, "the attempt transaction").await);
    let Some(declared) =
        (ok!(read_intent_targets(&mut lease, collection, principal_id, request_id).await))
    else {
        return SpokeResult::Ok(None);
    };
    ok!(same_targets(&declared, targets));
    let advanced = ok!(advance_intent_row(
        &mut lease,
        collection,
        principal_id,
        request_id,
        expected_attempt_seq,
        attempt,
        lease_expires_at,
    )
    .await);
    if advanced.is_none() {
        return SpokeResult::Ok(None);
    }
    for target in targets {
        ok!(admit_claim_row(
            &mut lease,
            principal_id,
            request_id,
            &ClaimTarget {
                collection: target.collection,
                entry_id: target.entry_id,
            },
            target.operation,
        )
        .await);
    }
    ok!(commit(&mut lease, "the attempt transaction").await);
    SpokeResult::Ok(advanced)
}

/// The persisted target list of one intent, read through the caller's connection.
///
/// `None` means the key holds no row; an empty list is stored, never possible — the DDL's
/// `json_array_length(targets) > 0` — so a stored empty list is an error, not a mismatch.
async fn read_intent_targets(
    conn: &mut SqliteConnection,
    collection: &str,
    principal_id: &str,
    request_id: &str,
) -> SpokeResult<Option<Vec<IntentTarget>>> {
    let declared: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT targets FROM write_intents \
         WHERE collection = ? AND principal_id = ? AND request_id = ?",
    )
    .bind(collection)
    .bind(principal_id)
    .bind(request_id)
    .fetch_optional(&mut *conn)
    .await;
    match declared {
        Ok(Some(stored)) => match decode_json("targets", &stored) {
            SpokeResult::Ok(targets) => SpokeResult::Ok(Some(targets)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        },
        Ok(None) => SpokeResult::Ok(None),
        Err(error) => storage("the write intent could not be read", &error),
    }
}

/// Refuse unless `requested` names exactly the persisted addresses, in the same order.
///
/// Order is part of the stored value (`encode_targets` keeps input order) and the retry re-reads
/// the row it is retrying, so an exact list reproduces it. A duplicate address in the request is a
/// different multiset even when the addresses are the right ones, and is refused: the intent stores
/// one object per document, so its list never repeats one.
fn same_targets(declared: &[IntentTarget], requested: &[AdmittedTarget<'_>]) -> SpokeResult<()> {
    let same = declared.len() == requested.len()
        && declared.iter().zip(requested).all(|(stored, asked)| {
            stored.collection == asked.collection && stored.entry_id == asked.entry_id
        });
    if same {
        return SpokeResult::Ok(());
    }
    refusal(
        SpokeRejectCode::InvalidInput,
        DOCUMENT_REF_MISMATCH,
        &format!(
            "the retry names {} target(s); this request declared {}",
            requested.len(),
            declared.len()
        ),
    )
}

/// Advance one intent row under a new attempt, inside the caller's transaction.
///
/// The row is written only while it is not `settled` and still at `expected_attempt_seq`, the
/// value the retry read, so a concurrent retry, the sweeper and this retry cannot both advance
/// the same request. An exhausted sequence refuses before the update: `attempt_seq + 1` would
/// otherwise leave the integer domain, which SQLite would store as a `REAL` the `CHECK` admits.
pub async fn advance_intent_row(
    conn: &mut SqliteConnection,
    collection: &str,
    principal_id: &str,
    request_id: &str,
    expected_attempt_seq: i64,
    attempt: &str,
    lease_expires_at: &str,
) -> SpokeResult<Option<i64>> {
    let Some(next) = expected_attempt_seq.checked_add(1) else {
        return spoke_reject(
            SpokeRejectCode::InternalError,
            "the attempt sequence is exhausted; no further attempt can be recorded",
            None,
        );
    };
    let advanced = sqlx::query(
        "UPDATE write_intents \
         SET state = 'staging', attempt = ?, attempt_seq = ?, \
             lease_expires_at = ?, updated_at = ? \
         WHERE collection = ? AND principal_id = ? AND request_id = ? \
           AND state <> 'settled' AND attempt_seq = ?",
    )
    .bind(attempt)
    .bind(next)
    .bind(lease_expires_at)
    .bind(now_stamp())
    .bind(collection)
    .bind(principal_id)
    .bind(request_id)
    .bind(expected_attempt_seq)
    .execute(&mut *conn)
    .await;
    match advanced {
        Ok(result) if result.rows_affected() == 1 => SpokeResult::Ok(Some(next)),
        Ok(_) => SpokeResult::Ok(None),
        Err(error) => storage("the write intent could not be advanced", &error),
    }
}

/// Read one intent by its Mind-scoped key, or `None` when this Mind holds no row.
///
/// A request id recorded under another Mind is invisible: the caller's own id is not an oracle for
/// another Mind's operation, and the two may coexist as independent writes.
pub async fn read_intent_in(
    connection: &ConnectionHandle,
    collection: &str,
    principal_id: &str,
    request_id: &str,
) -> SpokeResult<Option<WriteIntent>> {
    let mut lease = ok!(acquire(connection).await);
    let row = sqlx::query(
        "SELECT collection, principal_id, request_id, session_id, request_digest, tool, compiler, \
                targets, dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, \
                outcomes, created_at, updated_at \
         FROM write_intents WHERE collection = ? AND principal_id = ? AND request_id = ?",
    )
    .bind(collection)
    .bind(principal_id)
    .bind(request_id)
    .fetch_optional(&mut *lease)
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

/// Read one intent by its key, or `None` when the key holds no row.
pub async fn read_intent(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
) -> SpokeResult<Option<WriteIntent>> {
    let mut lease = ok!(acquire(connection).await);
    // Unscoped compatibility read: one row for a single-Mind database. Production paths decide a
    // write through [`read_intent_in`], which filters by the target Mind.
    let row = sqlx::query(
        "SELECT collection, principal_id, request_id, session_id, request_digest, tool, compiler, \
                targets, dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, \
                outcomes, created_at, updated_at \
         FROM write_intents WHERE principal_id = ? AND request_id = ? LIMIT 1",
    )
    .bind(principal_id)
    .bind(request_id)
    .fetch_optional(&mut *lease)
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

/// Record the candidates this attempt staged, at step 4b (`write-entry-orchestration.md` §2.2,
/// "The publication witness is staged, then proved by reachability").
///
/// **Append-only.** Each call inserts one row per `(target, candidate)`; nothing deletes a witness.
/// A retry of one request reuses the request key and, for a single-document write, adds no decision
/// ref and no settled record, so an earlier attempt's candidate is the only evidence that it
/// published — a single overwritten column would lose it. `attempt_seq` is the caller's own fence:
/// the write is accepted only while the intent is still `staging` at that sequence, so a caller that
/// resumed after a release and a retry cannot add a candidate to the newer attempt's generation.
/// A row that moved answers `false`, and the caller must treat that as "this attempt no longer owns
/// step 4b", not retry the insert.
pub async fn record_staged_commits(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    attempt_seq: i64,
    commits: &[StagedCommit],
) -> SpokeResult<bool> {
    // An empty staging set writes nothing: the no-op answers before the connection is asked for,
    // so a contended store cannot turn it into a storage failure.
    if commits.is_empty() {
        return SpokeResult::Ok(true);
    }
    let mut lease = ok!(acquire(connection).await);
    record_staged_commits_on(&mut lease, principal_id, request_id, attempt_seq, commits).await
}

/// The same witness write on a lease the caller already holds.
///
/// The caller takes the lease before the job that stages the candidate, so a blocked acquisition
/// never queues behind a job no executor can poll; the statement order is unchanged.
pub async fn record_staged_commits_on(
    lease: &mut ConnectionLease,
    principal_id: &str,
    request_id: &str,
    attempt_seq: i64,
    commits: &[StagedCommit],
) -> SpokeResult<bool> {
    let Some(collection) = commits.first().map(|commit| commit.collection.as_str()) else {
        return SpokeResult::Ok(true);
    };
    ok!(begin(lease, "the witness transaction").await);
    let current: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT attempt_seq FROM write_intents \
         WHERE collection = ? AND principal_id = ? AND request_id = ? AND state = 'staging'",
    )
    .bind(collection)
    .bind(principal_id)
    .bind(request_id)
    .fetch_optional(&mut **lease)
    .await;
    match current {
        Ok(Some(sequence)) if sequence == attempt_seq => {}
        Ok(_) => {
            ok!(commit(lease, "the witness transaction").await);
            return SpokeResult::Ok(false);
        }
        Err(error) => return storage("the write intent could not be read", &error),
    }
    let now = now_stamp();
    for commit in commits {
        let inserted = sqlx::query(
            "INSERT INTO knowledge_staged_commits (\
                 principal_id, request_id, document_collection, document_entry_id, base, candidate, \
                 created_at\
             ) VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (principal_id, request_id, document_collection, document_entry_id, \
                          candidate) DO NOTHING",
        )
        .bind(principal_id)
        .bind(request_id)
        .bind(&commit.collection)
        .bind(&commit.entry_id)
        .bind(&commit.base)
        .bind(&commit.commit)
        .bind(&now)
        .execute(&mut **lease)
        .await;
        if let Err(error) = inserted {
            return storage("the staged commit could not be recorded", &error);
        }
    }
    ok!(commit(lease, "the witness transaction").await);
    SpokeResult::Ok(true)
}

/// Every witness this principal's request records for one target, in insertion order.
///
/// The read is per `(request, collection, entry)` because the witness is append-only: a retry adds
/// candidates beside the earlier attempt's, and the decider must see all of them.
pub async fn read_staged_commits(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Vec<StagedCommit>> {
    let mut lease = ok!(acquire(connection).await);
    read_staged_commits_on(&mut lease, principal_id, request_id, collection, entry_id).await
}

/// The staged witnesses of one target on a lease the caller already holds.
pub async fn read_staged_commits_on(
    lease: &mut ConnectionLease,
    principal_id: &str,
    request_id: &str,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Vec<StagedCommit>> {
    let rows = sqlx::query(
        "SELECT document_collection, document_entry_id, base, candidate \
         FROM knowledge_staged_commits \
         WHERE principal_id = ? AND request_id = ? \
           AND document_collection = ? AND document_entry_id = ? \
         ORDER BY created_at, candidate",
    )
    .bind(principal_id)
    .bind(request_id)
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut **lease)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return storage("the staged commits could not be read", &error),
    };
    SpokeResult::Ok(
        rows.iter()
            .map(|row| StagedCommit {
                collection: row.get(0),
                entry_id: row.get(1),
                base: row.get(2),
                commit: row.get(3),
            })
            .collect(),
    )
}

/// Every `staging` intent whose lease expired, oldest lease first, bounded by `limit`.
///
/// The order is total, so every sweeper pass makes progress and no row starves.
pub async fn expired_intents(
    connection: &ConnectionHandle,
    now: &str,
    limit: i64,
) -> SpokeResult<Vec<(String, String, String, Option<String>)>> {
    match expired_intents_after(connection, now, None, limit).await {
        SpokeResult::Ok(rows) => SpokeResult::Ok(
            rows.into_iter()
                .map(|(collection, principal_id, request_id, attempt, _)| {
                    (collection, principal_id, request_id, attempt)
                })
                .collect(),
        ),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Expired `staging` intents after `after` in the total `(lease, collection, principal, request)`
/// order.
///
/// The tuple carries `lease_expires_at` back so the caller can use the row it just read as the
/// next keyset cursor. A busy row a sweep skips does not consume its budget, and this is how the
/// pass reaches the rows behind it without an offset that a concurrent release could shift.
pub async fn expired_intents_after(
    connection: &ConnectionHandle,
    now: &str,
    after: Option<(&str, &str, &str, &str)>,
    limit: i64,
) -> SpokeResult<Vec<(String, String, String, Option<String>, String)>> {
    let mut lease = ok!(acquire(connection).await);
    let rows = match after {
        Some((after_lease, collection, principal_id, request_id)) => {
            sqlx::query(
                "SELECT collection, principal_id, request_id, attempt, lease_expires_at \
                 FROM write_intents \
             WHERE state = 'staging' AND lease_expires_at <= ? \
               AND (lease_expires_at > ? \
                    OR (lease_expires_at = ? AND collection > ?) \
                    OR (lease_expires_at = ? AND collection = ? AND principal_id > ?) \
                    OR (lease_expires_at = ? AND collection = ? AND principal_id = ? \
                        AND request_id > ?)) \
             ORDER BY lease_expires_at, collection, principal_id, request_id LIMIT ?",
            )
            .bind(now)
            .bind(after_lease)
            .bind(after_lease)
            .bind(collection)
            .bind(after_lease)
            .bind(collection)
            .bind(principal_id)
            .bind(after_lease)
            .bind(collection)
            .bind(principal_id)
            .bind(request_id)
            .bind(limit)
            .fetch_all(&mut *lease)
            .await
        }
        None => {
            sqlx::query(
                "SELECT collection, principal_id, request_id, attempt, lease_expires_at \
                 FROM write_intents \
             WHERE state = 'staging' AND lease_expires_at <= ? \
             ORDER BY lease_expires_at, collection, principal_id, request_id LIMIT ?",
            )
            .bind(now)
            .bind(limit)
            .fetch_all(&mut *lease)
            .await
        }
    };
    match rows {
        Ok(rows) => SpokeResult::Ok(
            rows.iter()
                .map(|row| {
                    (
                        row.get::<String, _>(0),
                        row.get::<String, _>(1),
                        row.get::<String, _>(2),
                        row.get::<Option<String>, _>(3),
                        row.get::<String, _>(4),
                    )
                })
                .collect(),
        ),
        Err(error) => storage("the expired write intents could not be read", &error),
    }
}

/// Reserve one document id for `(principal_id, request_id)`, inside the caller's transaction.
///
/// A taken id is re-read in the same transaction and answered by what the row now holds: this
/// request's own reservation is a no-op, another request's reads `CLAIM_RESERVED`, and an
/// occupied row names the document that already exists. Only an absent id becomes `reserved`, so
/// no two requests can both believe they may create one document.
/// One page of this tenant's `published` claims, after `cursor` in `(collection, entry_id)` order.
///
/// The claim is the authoritative list of documents the gate owns; the metadata row is their
/// disclosure record, and a pass reconciles the two. The page is keyset-bounded like the release
/// scan, so a pass reconciles at most `limit` documents and resumes from the last key it saw.
pub async fn published_claims_after(
    connection: &ConnectionHandle,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> SpokeResult<Vec<(String, String)>> {
    let mut lease = ok!(acquire(connection).await);
    let (collection, entry_id) = cursor.unwrap_or(("", ""));
    let rows: Result<Vec<(String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT collection, entry_id FROM knowledge_claims \
         WHERE state = 'published' \
           AND (collection > ?1 OR (collection = ?1 AND entry_id > ?2)) \
         ORDER BY collection, entry_id LIMIT ?3",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(limit)
    .fetch_all(&mut *lease)
    .await;
    match rows {
        Ok(rows) => SpokeResult::Ok(rows),
        Err(error) => storage("the published claims could not be read", &error),
    }
}

pub async fn reserve_claim_row(
    conn: &mut SqliteConnection,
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
    .execute(&mut *conn)
    .await;
    match inserted {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) if taken(&error) => {
            let existing = ok!(read_claim_row(conn, target.collection, target.entry_id).await);
            match existing {
                Some(claim)
                    if claim.state == ClaimState::Reserved
                        && claim.principal_id.as_deref() == Some(principal_id)
                        && claim.request_id.as_deref() == Some(request_id) =>
                {
                    SpokeResult::Ok(())
                }
                Some(claim) if claim.state == ClaimState::Reserved => refusal(
                    SpokeRejectCode::RevisionConflict,
                    CLAIM_RESERVED,
                    "another write holds this document id",
                ),
                Some(claim) if claim.state == ClaimState::LegacyOccupied => refusal(
                    SpokeRejectCode::KnowledgeEntryAlreadyExists,
                    LEGACY_OCCUPIED,
                    "an existing entry owns this document id",
                ),
                Some(_) => spoke_reject(
                    SpokeRejectCode::KnowledgeEntryAlreadyExists,
                    "a document already exists at this id",
                    None,
                ),
                None => spoke_reject(
                    SpokeRejectCode::InternalError,
                    "the competing claim vanished inside its own transaction",
                    None,
                ),
            }
        }
        Err(error) => storage("the document claim could not be reserved", &error),
    }
}

/// Read one claim, or `None` when the id is unclaimed.
pub async fn read_claim(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<Claim>> {
    let mut lease = ok!(acquire(connection).await);
    read_claim_row(&mut lease, collection, entry_id).await
}

/// Read one claim through the caller's connection.
pub async fn read_claim_row(
    conn: &mut SqliteConnection,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<Claim>> {
    let row = sqlx::query(
        "SELECT collection, entry_id, state, principal_id, request_id, \
                created_at, updated_at \
         FROM knowledge_claims WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut *conn)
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

/// `details.reason` of a refusal naming a document the request did not declare.
pub const DOCUMENT_REF_MISMATCH: &str = "DOCUMENT_REF_MISMATCH";

/// Mark this request's reservation `published`, inside the caller's transaction.
///
/// A published claim carries no owner, so the owner is proved by the request's own intent: only
/// an admitted request publishes, and only for a target its intent declared. The update then
/// matches only a row this request still holds, so a repair writes nothing and its `updated_at`
/// stands. A re-read answers every other case: a row already `published` for a declared target is
/// the idempotent success, a row another request reserves is `CLAIM_RESERVED`, an occupied row
/// names the existing document, and a reservation that vanished is an error, not a success.
pub async fn publish_claim_row(
    conn: &mut SqliteConnection,
    principal_id: &str,
    request_id: &str,
    target: &ClaimTarget<'_>,
) -> SpokeResult<()> {
    let declared: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT targets FROM write_intents \
         WHERE collection = ? AND principal_id = ? AND request_id = ?",
    )
    .bind(target.collection)
    .bind(principal_id)
    .bind(request_id)
    .fetch_optional(&mut *conn)
    .await;
    let declared = match declared {
        Ok(Some(targets)) => targets,
        Ok(None) => {
            return refusal(
                SpokeRejectCode::InvalidInput,
                REQUEST_ID_REQUIRED,
                "this request has no admitted intent to publish",
            )
        }
        Err(error) => return storage("the write intent could not be read", &error),
    };
    let declared: Vec<IntentTarget> = ok!(decode_json("targets", &declared));
    if !declared
        .iter()
        .any(|named| named.collection == target.collection && named.entry_id == target.entry_id)
    {
        return refusal(
            SpokeRejectCode::InvalidInput,
            DOCUMENT_REF_MISMATCH,
            "this request declared no such target",
        );
    }
    let published = sqlx::query(
        "UPDATE knowledge_claims SET state = 'published', principal_id = NULL, \
             request_id = NULL, updated_at = ? \
         WHERE collection = ? AND entry_id = ? \
           AND state = 'reserved' AND principal_id = ? AND request_id = ?",
    )
    .bind(now_stamp())
    .bind(target.collection)
    .bind(target.entry_id)
    .bind(principal_id)
    .bind(request_id)
    .execute(&mut *conn)
    .await;
    let published = match published {
        Ok(result) => result.rows_affected(),
        Err(error) => return storage("the document claim could not be published", &error),
    };
    if published == 1 {
        return SpokeResult::Ok(());
    }
    match ok!(read_claim_row(conn, target.collection, target.entry_id).await) {
        Some(claim) if claim.state == ClaimState::Published => SpokeResult::Ok(()),
        Some(claim) if claim.state == ClaimState::Reserved => refusal(
            SpokeRejectCode::RevisionConflict,
            CLAIM_RESERVED,
            "another write holds this document id",
        ),
        Some(_) => refusal(
            SpokeRejectCode::KnowledgeEntryAlreadyExists,
            LEGACY_OCCUPIED,
            "an existing entry owns this document id",
        ),
        None => spoke_reject(
            SpokeRejectCode::InternalError,
            "the reservation this request published is absent",
            None,
        ),
    }
}

/// Transaction I3: release the intent and delete this request's reservations, in one
/// `BEGIN IMMEDIATE`.
///
/// The delete is gated on the same guarded update: a stale call whose sequence no longer matches
/// moves nothing and deletes nothing, so it can never free the reservation of a newer attempt that
/// does hold this request id. The answer is whether the intent moved to `released`.
pub async fn release_claims(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    expected_attempt_seq: i64,
    targets: &[ClaimTarget<'_>],
) -> SpokeResult<bool> {
    let mut lease = ok!(acquire(connection).await);
    release_claims_on(
        &mut lease,
        principal_id,
        request_id,
        expected_attempt_seq,
        targets,
    )
    .await
}

/// Transaction I3 on a lease the caller already holds.
pub async fn release_claims_on(
    lease: &mut ConnectionLease,
    principal_id: &str,
    request_id: &str,
    expected_attempt_seq: i64,
    targets: &[ClaimTarget<'_>],
) -> SpokeResult<bool> {
    let Some(collection) = targets.first().map(|target| target.collection) else {
        return SpokeResult::Ok(false);
    };
    ok!(begin(lease, "the release transaction").await);
    let released = ok!(release_intent_row(
        &mut *lease,
        collection,
        principal_id,
        request_id,
        expected_attempt_seq,
    )
    .await);
    if released {
        ok!(release_claim_rows(&mut *lease, principal_id, request_id, targets).await);
    }
    ok!(commit(lease, "the release transaction").await);
    SpokeResult::Ok(released)
}

/// Release one intent, inside the caller's transaction, guarded by the attempt the caller read.
pub async fn release_intent_row(
    conn: &mut SqliteConnection,
    collection: &str,
    principal_id: &str,
    request_id: &str,
    expected_attempt_seq: i64,
) -> SpokeResult<bool> {
    let released = sqlx::query(
        "UPDATE write_intents SET state = 'released', updated_at = ? \
         WHERE collection = ? AND principal_id = ? AND request_id = ? \
           AND state = 'staging' AND attempt_seq = ?",
    )
    .bind(now_stamp())
    .bind(collection)
    .bind(principal_id)
    .bind(request_id)
    .bind(expected_attempt_seq)
    .execute(&mut *conn)
    .await;
    match released {
        Ok(result) => SpokeResult::Ok(result.rows_affected() == 1),
        Err(error) => storage("the write intent could not be released", &error),
    }
}

/// Delete this request's reservations for `targets`, inside the caller's transaction.
///
/// A claim that already reads `published` is never deleted: a head first, a claim second, and a
/// claim is never released while a head exists.
pub async fn release_claim_rows(
    conn: &mut SqliteConnection,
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
        .execute(&mut *conn)
        .await;
        if let Err(error) = released {
            return storage("the document claim could not be released", &error);
        }
    }
    SpokeResult::Ok(())
}

/// Mark this request's reservation `published` as its own transaction, for the I2 repair that
/// writes the claim and nothing else.
///
/// **Precondition:** the caller holds durable publication evidence for *this* request and target —
/// the settled record of the request's batch, or the head commit's trailers carrying this request
/// id (`write-entry-orchestration.md` §2.2, "A repair writes only on durable publication
/// evidence"). Intent membership alone is not that proof: a request can reserve and release a
/// target that a later request then publishes, and this rule would report success for the earlier
/// request. The caller (the decider) owns the check; this rule cannot see the Git refs.
pub async fn publish_claim(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    target: &ClaimTarget<'_>,
) -> SpokeResult<()> {
    let mut lease = ok!(acquire(connection).await);
    ok!(begin(&mut lease, "the publish transaction").await);
    ok!(publish_claim_row(&mut lease, principal_id, request_id, target).await);
    ok!(commit(&mut lease, "the publish transaction").await);
    SpokeResult::Ok(())
}

/// One finding row to write: the principal-qualified identity of the write, the document it
/// published, and the commit and version that publication reached.
///
/// The principal belongs in the key because two principals may use one request id independently.
pub struct FindingRow<'a> {
    pub principal_id: &'a str,
    pub request_id: &'a str,
    pub document_collection: &'a str,
    pub document_entry_id: &'a str,
    pub document_version: u64,
    pub document_commit: &'a str,
}

/// One document metadata row transaction I2 creates with its receipt.
///
/// Only a published target's row is ever passed here: the receipt is what proves the publication,
/// so a row can never expose an unpublished declaration.
pub struct MetadataRow<'a> {
    pub collection: &'a str,
    pub entry: &'a KnowledgeEntry,
}

/// Everything transaction I2 writes for one request.
///
/// `findings` and `moves` are the post-publication evidence the caller observed before the
/// transaction opened (`tenant-authority.md` §2.1): I2 receives data and performs no Git call. An
/// empty `moves` writes no finding.
pub struct Settlement<'a> {
    /// The Mind the settled write targets.
    pub collection: &'a str,
    pub principal_id: &'a str,
    pub request_id: &'a str,
    pub receipt: ReceiptState,
    pub outcomes: &'a str,
    pub published: &'a [ClaimTarget<'a>],
    pub unpublished: &'a [ClaimTarget<'a>],
    pub findings: &'a [FindingRow<'a>],
    pub moves: &'a [DependencyMove],
}

/// Transaction I2: the claim transitions, the prepared dependency findings and the terminal
/// receipt, in one `BEGIN IMMEDIATE`.
///
/// **Precondition:** the caller holds durable publication evidence for *this* request — the
/// settled record of the request's batch, or every target's head commit carrying this request id
/// and principal (`write-entry-orchestration.md` §2.2, "A repair writes only on durable publication
/// evidence"). Intent membership alone is not that proof, so the decider owns the check; this rule
/// cannot see the Git refs. `published` names the targets that proof covers and `unpublished` the
/// settled record's failures, whose reservations this request still holds.
///
/// The guarded intent update comes **first**, and the claims and findings follow only when it won:
/// the findings are part of the same transition that writes the terminal receipt, so a loser of the
/// exactly-once guard writes nothing at all and leaves the winner's rows untouched (QC2 finding 3).
/// A crash after the row settles but before this transaction commits rolls the whole set back, and
/// the next read repairs both the receipt and the findings together.
///
/// A published target's reservation that no longer exists is not a failure: the write landed, so the
/// claim moved on — released by a lease expiry, or taken by a later request — and rewriting it would
/// be wrong either way. Refusing instead would turn the one repair path into a permanent rejection
/// of a write whose evidence is already durable.
pub async fn settle_intent(
    connection: &ConnectionHandle,
    settlement: &Settlement<'_>,
) -> SpokeResult<bool> {
    let mut lease = ok!(acquire(connection).await);
    settle_intent_on(&mut lease, settlement).await
}

/// Transaction I2 on a lease the caller already holds.
///
/// A publication or release worker owns one connection from its fence to its last statement, so it
/// settles there instead of reacquiring the handle it is holding.
pub async fn settle_intent_on(
    lease: &mut ConnectionLease,
    settlement: &Settlement<'_>,
) -> SpokeResult<bool> {
    settle_intent_with_metadata_on(lease, settlement, &[]).await
}

/// [`settle_intent_with_metadata_on`] over the handle: the settlement takes the connection itself.
pub async fn settle_intent_with_metadata(
    connection: &ConnectionHandle,
    settlement: &Settlement<'_>,
    metadata: &[MetadataRow<'_>],
) -> SpokeResult<bool> {
    let mut lease = ok!(acquire(connection).await);
    settle_intent_with_metadata_on(&mut lease, settlement, metadata).await
}

/// Transaction I2 with the published documents' metadata rows.
///
/// A declaration that carries display metadata is written here, with the receipt that proves the
/// publication, in the same `BEGIN IMMEDIATE`: a crash after I2 can never leave a published
/// document without the path its declaration carried. A row that cannot be written refuses the
/// settlement, because an import is never acknowledged with a path that has no durable evidence;
/// the replay and the next publish still repair a row this transaction lost.
///
/// The rows are the caller's. A settlement that holds no declaration — the background sweep
/// settling a publication proved only after its writer died before I2 — records no path: the
/// intent row names no anchor and nothing here can invent one. Its receipt is still written (the
/// publication is real), and the owner's replay of the same request fills the row from the
/// declaration it re-sends.
pub async fn settle_intent_with_metadata_on(
    lease: &mut ConnectionLease,
    settlement: &Settlement<'_>,
    metadata: &[MetadataRow<'_>],
) -> SpokeResult<bool> {
    let collection = settlement.collection;
    ok!(begin(lease, "the receipt transaction").await);
    let settled = ok!(settle_intent_row(
        &mut *lease,
        collection,
        settlement.principal_id,
        settlement.request_id,
        settlement.receipt,
        settlement.outcomes,
    )
    .await);
    if !settled {
        // A concurrent repair already made the row terminal: its receipt, claims and findings are
        // the answer, so this one commits nothing.
        ok!(commit(lease, "the receipt transaction").await);
        return SpokeResult::Ok(false);
    }
    for target in settlement.published {
        ok!(repair_claim_row(
            &mut *lease,
            settlement.principal_id,
            settlement.request_id,
            target,
        )
        .await);
    }
    if !settlement.unpublished.is_empty() {
        ok!(release_claim_rows(
            &mut *lease,
            settlement.principal_id,
            settlement.request_id,
            settlement.unpublished,
        )
        .await);
    }
    // The published documents' metadata rows: written with the receipt that proves the publication,
    // after the claim moved, so the row passes the reserved-prefix rule and no unpublished
    // declaration is ever exposed. A row that cannot be written is the settlement's own failure:
    // the receipt is not committed, so no caller is told the import succeeded without its path.
    // Only the declarations the caller handed in are written; a background settlement passes none
    // and records none (see the doc above).
    for row in metadata {
        ok!(
            crate::write_document_metadata_row_in(&mut *lease, row.collection, row.entry.clone(),)
                .await
        );
    }
    if !settlement.moves.is_empty() {
        for finding in settlement.findings {
            ok!(insert_finding_row(&mut *lease, finding, settlement.moves).await);
        }
    }
    ok!(commit(lease, "the receipt transaction").await);
    SpokeResult::Ok(true)
}

/// Mark a reservation this request published, restoring the claim its publication proves.
///
/// **Precondition:** the caller holds durable publication evidence for *this* request and target —
/// the settled record of the request's batch, or the head commit carrying this request id
/// (`write-entry-orchestration.md` §2.2). The settlement's `published` list is that proof; this
/// rule cannot see the Git refs.
///
/// The evidence already proves the publication, so the claim is record keeping, not a lock. This
/// request's own `reserved` row moves to `published`; a row a lease expiry released is absent, and
/// the claim the publication proves is restored as `published` — the reserved-prefix rule and the
/// published-claims pass both read it, so a replay that settles from proof must not be refused for
/// the release a crash window left behind. A row another request now holds keeps its own state.
async fn repair_claim_row(
    conn: &mut SqliteConnection,
    principal_id: &str,
    request_id: &str,
    target: &ClaimTarget<'_>,
) -> SpokeResult<()> {
    let published = sqlx::query(
        "UPDATE knowledge_claims SET state = 'published', principal_id = NULL, \
             request_id = NULL, updated_at = ? \
         WHERE collection = ? AND entry_id = ? \
           AND state = 'reserved' AND principal_id = ? AND request_id = ?",
    )
    .bind(now_stamp())
    .bind(target.collection)
    .bind(target.entry_id)
    .bind(principal_id)
    .bind(request_id)
    .execute(&mut *conn)
    .await;
    let published = match published {
        Ok(result) => result.rows_affected(),
        Err(error) => return storage("the document claim could not be published", &error),
    };
    if published == 1 {
        return SpokeResult::Ok(());
    }
    match ok!(read_claim_row(conn, target.collection, target.entry_id).await) {
        // A row another request holds — reserved or published — keeps its own state.
        Some(_) => SpokeResult::Ok(()),
        // The reservation this publication proved was released: restore the authority it held.
        None => {
            let now = now_stamp();
            let restored = sqlx::query(
                "INSERT INTO knowledge_claims (\
                     collection, entry_id, state, principal_id, request_id, created_at, updated_at\
                 ) VALUES (?, ?, 'published', NULL, NULL, ?, ?)",
            )
            .bind(target.collection)
            .bind(target.entry_id)
            .bind(&now)
            .bind(&now)
            .execute(&mut *conn)
            .await;
            match restored {
                Ok(_) => SpokeResult::Ok(()),
                Err(error) => storage("the published document claim could not be restored", &error),
            }
        }
    }
}

/// Write the terminal receipt, inside the caller's transaction.
///
/// The guard is the legal set's "exactly once": a row that is already `settled` matches nothing,
/// so a repair never moves a receipt and never rewrites the column that records when it did.
pub async fn settle_intent_row(
    conn: &mut SqliteConnection,
    collection: &str,
    principal_id: &str,
    request_id: &str,
    receipt: ReceiptState,
    outcomes: &str,
) -> SpokeResult<bool> {
    let receipt = match receipt {
        ReceiptState::Committed => "committed",
        ReceiptState::Incomplete => "incomplete",
    };
    let settled = sqlx::query(
        "UPDATE write_intents SET state = 'settled', receipt = ?, outcomes = ?, updated_at = ? \
         WHERE collection = ? AND principal_id = ? AND request_id = ? AND state <> 'settled'",
    )
    .bind(receipt)
    .bind(outcomes)
    .bind(now_stamp())
    .bind(collection)
    .bind(principal_id)
    .bind(request_id)
    .execute(&mut *conn)
    .await;
    match settled {
        Ok(result) => SpokeResult::Ok(result.rows_affected() == 1),
        Err(error) => storage("the write intent could not be settled", &error),
    }
}

/// Record one post-publication dependency finding, inside the caller's transaction.
///
/// `pub(crate)`: the only writer is [`settle_intent`], which wins the receipt transition before it
/// writes anything, so no caller can persist a finding outside the guarded I2 (QC1-r3 item 3).
///
/// The primary key — principal, request, document — makes the write idempotent: a repeated
/// post-check of one write inserts nothing, while another principal's same request id on the same
/// document keeps its own row.
pub(crate) async fn insert_finding_row(
    conn: &mut SqliteConnection,
    finding: &FindingRow<'_>,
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
    let Ok(document_version) = i64::try_from(finding.document_version) else {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            "a published document version has no integer column",
            None,
        );
    };
    let inserted = sqlx::query(
        "INSERT INTO knowledge_write_findings (\
             principal_id, request_id, document_collection, document_entry_id, \
             document_version, document_commit, moves, created_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (principal_id, request_id, document_collection, document_entry_id) \
         DO NOTHING",
    )
    .bind(finding.principal_id)
    .bind(finding.request_id)
    .bind(finding.document_collection)
    .bind(finding.document_entry_id)
    .bind(document_version)
    .bind(finding.document_commit)
    .bind(moves)
    .bind(now_stamp())
    .execute(&mut *conn)
    .await;
    match inserted {
        Ok(_) => SpokeResult::Ok(()),
        Err(error) => storage("the dependency finding could not be recorded", &error),
    }
}

/// Every finding recorded for one principal's `request_id`, in document order.
pub async fn read_findings(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
) -> SpokeResult<Vec<WriteFinding>> {
    let mut lease = ok!(acquire(connection).await);
    let rows = sqlx::query(
        "SELECT principal_id, request_id, document_collection, document_entry_id, \
                document_version, document_commit, moves, created_at \
         FROM knowledge_write_findings WHERE principal_id = ? AND request_id = ? \
         ORDER BY document_collection, document_entry_id",
    )
    .bind(principal_id)
    .bind(request_id)
    .fetch_all(&mut *lease)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return storage("the dependency findings could not be read", &error),
    };
    SpokeResult::Ok(
        rows.iter()
            .map(|row| WriteFinding {
                principal_id: row.get(0),
                request_id: row.get(1),
                document_collection: row.get(2),
                document_entry_id: row.get(3),
                document_version: row.get(4),
                document_commit: row.get(5),
                moves: row.get(6),
                created_at: row.get(7),
            })
            .collect(),
    )
}

/// Whether this authority's activation transaction ran to completion.
///
/// The active value is the fact (`write-entry-orchestration.md` §6.3), and [`activate`] reads the
/// same one: a row carrying anything else is a marker the seed never wrote, so it neither admits a
/// document write here nor ends the transaction there — the re-run seeds and overwrites it.
pub async fn is_activated(connection: &ConnectionHandle) -> SpokeResult<bool> {
    let mut lease = ok!(acquire(connection).await);
    let marker: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT value FROM memory_provider_meta WHERE key = ?")
            .bind(ACTIVATION_KEY)
            .fetch_optional(&mut *lease)
            .await;
    match marker {
        // Presence alone is not activation. A marker carrying any other value — hand-written, or
        // left by a version whose seed never ran — must not admit document writes while the
        // `legacy_occupied` rows it should have produced are missing: that is how a document would
        // shadow a live SQLite citation.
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
pub async fn activate(connection: &ConnectionHandle) -> SpokeResult<u64> {
    let mut lease = ok!(acquire(connection).await);
    ok!(begin(&mut lease, "the activation transaction").await);
    let marker: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT value FROM memory_provider_meta WHERE key = ?")
            .bind(ACTIVATION_KEY)
            .fetch_optional(&mut *lease)
            .await;
    match marker {
        // Only the active value ends the transaction. A row carrying anything else is a marker the
        // seed never wrote (hand-written, or left by another version); treating it as done would
        // leave `legacy_occupied` unseeded while the gate — which reads the value — refuses every
        // document write, so the tenant could never leave that state.
        Ok(Some(value)) if value == ACTIVATION_ACTIVE => {
            if let Err(error) = lease.rollback_transaction().await {
                return storage("the activation transaction could not be ended", &error);
            }
            return SpokeResult::Ok(0);
        }
        Ok(_) => {}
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
    .execute(&mut *lease)
    .await;
    let seeded = match seeded {
        Ok(result) => result.rows_affected(),
        Err(error) => return storage("the legacy claims could not be seeded", &error),
    };
    let marked = sqlx::query(
        "INSERT INTO memory_provider_meta (key, value, updated_at) VALUES (?, ?, ?) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(ACTIVATION_KEY)
    .bind(ACTIVATION_ACTIVE)
    .bind(&now)
    .execute(&mut *lease)
    .await;
    if let Err(error) = marked {
        return storage("the activation marker could not be written", &error);
    }
    ok!(commit(&mut lease, "the activation transaction").await);
    SpokeResult::Ok(seeded)
}

/// One rule's transaction: the reservation that makes its statements one atomic unit.
///
/// The terminal is the lease's own, so an early refusal or a failed statement inside the rule
/// still ends with an observed rollback instead of returning the connection mid-transaction.
async fn begin(lease: &mut ConnectionLease, context: &str) -> SpokeResult<()> {
    match lease.begin_transaction("BEGIN IMMEDIATE").await {
        Ok(()) => SpokeResult::Ok(()),
        Err(error) => storage(context, &error),
    }
}

async fn commit(lease: &mut ConnectionLease, context: &str) -> SpokeResult<()> {
    match lease.commit_transaction().await {
        Ok(()) => SpokeResult::Ok(()),
        Err(error) => storage(context, &error),
    }
}

/// Takes the store's one connection, or answers the shared refusal for a contended store.
async fn acquire(connection: &ConnectionHandle) -> SpokeResult<ConnectionLease> {
    match connection.acquire().await {
        Ok(lease) => SpokeResult::Ok(lease),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the store connection could not be acquired: {error}"),
            None,
        ),
    }
}

/// `[{"collection":…,"entry_id":…}]` in input order.
///
/// The stored target carries no operation: the operation is what the gate resolved for this
/// request, not a property of the document, and the intent names only what it writes.
fn encode_targets(targets: &[AdmittedTarget<'_>]) -> SpokeResult<String> {
    let named = targets
        .iter()
        .map(|target| IntentTarget {
            collection: target.collection.to_string(),
            entry_id: target.entry_id.to_string(),
        })
        .collect::<Vec<_>>();
    match serde_json::to_string(&named) {
        Ok(encoded) => SpokeResult::Ok(encoded),
        Err(error) => storage(
            "the intent targets could not be encoded",
            &sqlx::Error::Protocol(error.to_string()),
        ),
    }
}

/// `[{"collection":…,"entry_id":…,"version":…}]` sorted by `(collection, entry_id, version)`.
///
/// §4.1 refuses a document declared twice (`DEPENDENCY_DUPLICATE`), so the pair is total over an
/// admissible declaration. `version` stays the last sort key anyway: it costs nothing, and it keeps
/// the stored spelling canonical for any declaration the gate admits. The
/// value is rebuilt from the parsed declaration, never copied from request bytes.
fn encode_dependencies(dependencies: &[Dependency]) -> SpokeResult<String> {
    let mut dependencies = dependencies.to_vec();
    dependencies.sort_by(|left, right| {
        (&left.collection, &left.entry_id, left.version).cmp(&(
            &right.collection,
            &right.entry_id,
            right.version,
        ))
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
    let state: String = row.get(9);
    let Some(state) = IntentState::parse(&state) else {
        return corrupt("state", &state);
    };
    let receipt: Option<String> = row.get(13);
    let receipt = match receipt {
        Some(receipt) => match ReceiptState::parse(&receipt) {
            Some(parsed) => Some(parsed),
            None => return corrupt("receipt", &receipt),
        },
        None => None,
    };
    let targets: String = row.get(7);
    let targets = ok!(decode_json("targets", &targets));
    let dependencies: String = row.get(8);
    let dependencies = ok!(decode_json("dependencies", &dependencies));
    SpokeResult::Ok(WriteIntent {
        collection: row.get(0),
        principal_id: row.get(1),
        request_id: row.get(2),
        session_id: row.get(3),
        request_digest: row.get(4),
        tool: row.get(5),
        compiler: row.get(6),
        targets,
        dependencies,
        state,
        attempt: row.get(10),
        attempt_seq: row.get(11),
        lease_expires_at: row.get(12),
        receipt,
        outcomes: row.get(14),
        created_at: row.get(15),
        updated_at: row.get(16),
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

/// The `details.reason` one refused step carries, with the code the step's rule names.
fn refusal<T>(code: SpokeRejectCode, reason: &str, message: &str) -> SpokeResult<T> {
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
