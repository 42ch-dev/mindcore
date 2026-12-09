//! The product producer journal: one row per non-skipped item of a Facts or Cognition batch
//! (`wp1-design.md` §7), and the one durable declaration a document batch identity makes.
//!
//! A rule is the atomic unit: [`admit_batch`] (J1) and [`settle_item`] (J2) each open one
//! `BEGIN IMMEDIATE` and compose their statements over that transaction's connection. No journal
//! transaction is open while a boundary call runs, so the tenant's single connection is never held
//! across a boundary write.
//!
//! The tables carry no tenant column — the database file is the tenant — so every function takes
//! the tenant's one connection and nothing else selects rows.

use chrono::Utc;
use serde_json::{Map, Value};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use crate::connection::{ConnectionHandle, ConnectionLease};

macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// The mechanism column value of a declaration bound by the batch gate run.
pub const GATE_MECHANISM: &str = "gate";

/// The mechanism column value of a declaration bound by the sequential fallback.
pub const SEQUENCE_MECHANISM: &str = "sequence";

/// `details.reason` of the refusal an admission answers when the identity's declaration names the
/// sequential fallback: the gate cannot admit or re-admit an identity the sequence owns.
pub const BATCH_MECHANISM_MISMATCH: &str = "BATCH_MECHANISM_MISMATCH";

/// The ownership consult an admission runs in its own transaction, keyed by the batch's gate
/// request id: the mechanism and the declared operation digest.
pub async fn declaration_binding(
    conn: &mut SqliteConnection,
    scope_id: &str,
    principal_id: &str,
    gate_request_id: &str,
) -> SpokeResult<Option<(String, String)>> {
    let binding: Result<Option<(String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT mechanism, request_digest FROM batch_declarations \
         WHERE principal_id = ? AND scope_id = ? AND gate_request_id = ?",
    )
    .bind(principal_id)
    .bind(scope_id)
    .bind(gate_request_id)
    .fetch_optional(conn)
    .await;
    match binding {
        Ok(binding) => SpokeResult::Ok(binding),
        Err(error) => internal(format!("the declaration could not be consulted: {error}")),
    }
}

/// The Mind a knowledge collection belongs to: `mind:<id>` is the collection one writable Mind
/// owns, so its declaration lookup is scoped by that id.
pub(crate) fn scope_of_collection(collection: &str) -> &str {
    collection.strip_prefix("mind:").unwrap_or(collection)
}

/// The mechanism half of [`declaration_binding`]: `Some(SEQUENCE_MECHANISM)` refuses a gate
/// admission, `Some(GATE_MECHANISM)` or `None` allows it.
pub async fn declaration_mechanism(
    conn: &mut SqliteConnection,
    scope_id: &str,
    principal_id: &str,
    gate_request_id: &str,
) -> SpokeResult<Option<String>> {
    match declaration_binding(conn, scope_id, principal_id, gate_request_id).await {
        SpokeResult::Ok(binding) => SpokeResult::Ok(binding.map(|(mechanism, _)| mechanism)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The families whose boundary answers no request receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalFamily {
    Facts,
    Cognition,
}

impl JournalFamily {
    pub fn name(self) -> &'static str {
        match self {
            Self::Facts => "facts",
            Self::Cognition => "cognition",
        }
    }

    fn parse(value: &str) -> SpokeResult<Self> {
        match value {
            "facts" => SpokeResult::Ok(Self::Facts),
            "cognition" => SpokeResult::Ok(Self::Cognition),
            other => internal(format!("unknown journal family {other}")),
        }
    }
}

/// One item's journal state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemState {
    Prepared,
    Settled,
    Refused,
    Conflict,
    Unconfirmed,
}

impl ItemState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Settled => "settled",
            Self::Refused => "refused",
            Self::Conflict => "conflict",
            Self::Unconfirmed => "unconfirmed",
        }
    }

    fn parse(value: &str) -> SpokeResult<Self> {
        match value {
            "prepared" => SpokeResult::Ok(Self::Prepared),
            "settled" => SpokeResult::Ok(Self::Settled),
            "refused" => SpokeResult::Ok(Self::Refused),
            "conflict" => SpokeResult::Ok(Self::Conflict),
            "unconfirmed" => SpokeResult::Ok(Self::Unconfirmed),
            other => internal(format!("unknown journal state {other}")),
        }
    }
}

/// One journal row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemRow {
    pub principal_id: String,
    pub scope_id: String,
    pub family: JournalFamily,
    pub batch_id: String,
    pub correction_round: i64,
    pub position: i64,
    pub item_id: String,
    pub request_id: String,
    pub item_digest: String,
    pub list_digest: String,
    pub state: ItemState,
    pub evidence: Map<String, Value>,
    pub created_at: String,
    pub updated_at: String,
}

/// One item as J1 admits it; `evidence` is the family's `prepared` shape.
pub struct NewItem<'a> {
    pub principal_id: &'a str,
    pub scope_id: &'a str,
    pub family: JournalFamily,
    pub batch_id: &'a str,
    pub correction_round: i64,
    pub position: i64,
    pub item_id: &'a str,
    pub request_id: &'a str,
    pub item_digest: &'a str,
    pub list_digest: &'a str,
    pub evidence: &'a Map<String, Value>,
}

/// One row's full key, as J2 addresses it.
pub struct ItemKey<'a> {
    pub principal_id: &'a str,
    pub scope_id: &'a str,
    pub family: JournalFamily,
    pub batch_id: &'a str,
    pub correction_round: i64,
    pub position: i64,
}

/// J1's answer: fresh rows were admitted, or the batch already exists.
pub enum Admit {
    Fresh,
    Existing(Box<ItemRow>),
}

const SELECT_BATCH: &str =
    "SELECT principal_id, scope_id, family, batch_id, correction_round, position, item_id, \
     request_id, item_digest, list_digest, state, evidence, created_at, updated_at FROM batch_items \
     WHERE principal_id = ? AND scope_id = ? AND family = ? AND batch_id = ? \
       AND correction_round = ? ORDER BY position";

const SELECT_ONE: &str =
    "SELECT principal_id, scope_id, family, batch_id, correction_round, position, item_id, \
     request_id, item_digest, list_digest, state, evidence, created_at, updated_at FROM batch_items \
     WHERE principal_id = ? AND scope_id = ? AND family = ? AND batch_id = ? \
       AND correction_round = ? ORDER BY position LIMIT 1";

/// J1. Insert one `prepared` row per item in one `BEGIN IMMEDIATE`.
///
/// A batch whose full key set already exists writes nothing and answers [`Admit::Existing`] with
/// its first row, so the caller compares `list_digest`: equal is a resume, different is an
/// identity conflict. J1 is all-or-nothing, so an existing row means every row of that batch
/// exists.
pub async fn admit_batch(
    connection: &ConnectionHandle,
    rows: &[NewItem<'_>],
) -> SpokeResult<Admit> {
    // An empty declaration is the caller's own refusal: it resolves before the connection is
    // asked for, so a contended store cannot turn it into a storage failure.
    let Some(first) = rows.first() else {
        return invalid("the batch declares no item");
    };
    let mut lease = ok!(acquire(connection).await);
    if lease.begin_transaction("BEGIN IMMEDIATE").await.is_err() {
        return storage();
    }
    let existing: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT position FROM batch_items \
         WHERE principal_id = ? AND scope_id = ? AND family = ? AND batch_id = ? \
           AND correction_round = ? ORDER BY position LIMIT 1",
    )
    .bind(first.principal_id)
    .bind(first.scope_id)
    .bind(first.family.name())
    .bind(first.batch_id)
    .bind(first.correction_round)
    .fetch_optional(&mut *lease)
    .await;
    match existing {
        Ok(Some(_)) => {
            let row = fetch_one(
                &mut lease,
                first.principal_id,
                first.scope_id,
                first.family,
                first.batch_id,
                first.correction_round,
            )
            .await;
            let row = ok!(row);
            if let Err(error) = lease.commit_transaction().await {
                return internal(format!("the journal read could not commit: {error}"));
            }
            return SpokeResult::Ok(Admit::Existing(Box::new(row)));
        }
        Ok(None) => {}
        Err(error) => return internal(format!("the journal could not be read: {error}")),
    }
    let now = timestamp();
    for row in rows {
        let evidence = match serde_json::to_string(row.evidence) {
            Ok(evidence) => evidence,
            Err(error) => return internal(format!("the evidence could not be encoded: {error}")),
        };
        let inserted = sqlx::query(
            "INSERT INTO batch_items (principal_id, scope_id, family, batch_id, correction_round, \
             position, item_id, request_id, item_digest, list_digest, state, evidence, created_at, \
             updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'prepared', ?, ?, ?)",
        )
        .bind(row.principal_id)
        .bind(row.scope_id)
        .bind(row.family.name())
        .bind(row.batch_id)
        .bind(row.correction_round)
        .bind(row.position)
        .bind(row.item_id)
        .bind(row.request_id)
        .bind(row.item_digest)
        .bind(row.list_digest)
        .bind(evidence)
        .bind(&now)
        .bind(&now)
        .execute(&mut *lease)
        .await;
        if let Err(error) = inserted {
            return internal(format!("the journal row could not be written: {error}"));
        }
    }
    if let Err(error) = lease.commit_transaction().await {
        return internal(format!("the journal could not commit: {error}"));
    }
    SpokeResult::Ok(Admit::Fresh)
}

/// One batch identity's declared operation: the digest over its declared list and fence.
///
/// A document batch binds this before it writes — the gate run before its decision point, the
/// sequential fallback before its first item — so one batch identity names one declaration and one
/// executing mechanism. `gate_request_id` names the batch's own gate request id: a batch that ran
/// through the gate before the declaration table existed (an upgraded store) declared through its
/// write intent, and the first declaration after the upgrade must be coordinated with that record
/// rather than bound beside it.
pub struct Declaration<'a> {
    pub principal_id: &'a str,
    pub scope_id: &'a str,
    pub batch_id: &'a str,
    pub correction_round: i64,
    pub request_digest: &'a str,
    /// The mechanism asking to bind: [`GATE_MECHANISM`] or [`SEQUENCE_MECHANISM`].
    pub mechanism: &'a str,
    /// The batch's own gate request id, whose write intent carries a pre-existing declaration.
    pub gate_request_id: &'a str,
}

/// The digest `declaration`'s identity is already bound to, if any: the declaration record, else
/// the gate's own write intent an upgraded store carries from before that table existed. `None`
/// means the identity is unbound, so a fresh declaration may bind it.
pub async fn recorded_request_digest(
    connection: &ConnectionHandle,
    declaration: &Declaration<'_>,
) -> SpokeResult<Option<String>> {
    let mut lease = ok!(acquire(connection).await);
    let collection = crate::minds::knowledge_collection_of(&mindcore_base::ids::MindId::new(
        declaration.scope_id,
    ));
    let recorded: Result<Option<(String,)>, sqlx::Error> = sqlx::query_as(
        "SELECT request_digest FROM batch_declarations \
         WHERE principal_id = ? AND scope_id = ? AND batch_id = ? AND correction_round = ?",
    )
    .bind(declaration.principal_id)
    .bind(declaration.scope_id)
    .bind(declaration.batch_id)
    .bind(declaration.correction_round)
    .fetch_optional(&mut *lease)
    .await;
    match recorded {
        Ok(Some((digest,))) => return SpokeResult::Ok(Some(digest)),
        Ok(None) => {}
        Err(error) => return internal(format!("the declaration could not be read: {error}")),
    }
    let gate: Result<Option<(String,)>, sqlx::Error> = sqlx::query_as(
        "SELECT request_digest FROM write_intents \
         WHERE collection = ? AND principal_id = ? AND request_id = ?",
    )
    .bind(&collection)
    .bind(declaration.principal_id)
    .bind(declaration.gate_request_id)
    .fetch_optional(&mut *lease)
    .await;
    match gate {
        Ok(gate) => SpokeResult::Ok(gate.map(|(digest,)| digest)),
        Err(error) => internal(format!("the gate intent could not be read: {error}")),
    }
}

/// What [`declare_batch`] did with the declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Declared {
    /// Bound here first: no prior record of this identity anywhere, one adopted from a gate
    /// intent the gate has already released (it refused, nothing was published), or transferred
    /// from the gate to the caller's identical sequential reissue after such a refusal.
    Fresh,
    /// This declaration is already the identity's record, bound by the same mechanism.
    Replayed,
    /// Other bytes hold for this identity — in the declaration record or in the gate's own intent.
    Conflict,
    /// The identity already runs on the other mechanism: the caller refuses by name and corrects
    /// under a new identity instead of running a second mechanism over one identity.
    MechanismMismatch,
}

/// Bind one batch identity's declaration, coordinated with the gate's own record of it.
///
/// One `BEGIN IMMEDIATE` reads both records and writes at most one row, so the coordination of a
/// first declaration with a pre-existing gate intent is atomic and concurrent submissions
/// serialize:
///
/// - other bytes — in either record — answer [`Declared::Conflict`], and nothing is written, so a
///   refused submission never pins the identity to the bytes it was refused for;
/// - the identity already bound by the other mechanism answers
///   [`Declared::MechanismMismatch`];
/// - a gate intent with these exact bytes is **adopted**: the row is bound with the gate's
///   declaration, so a replay of the original list reaches the gate's recorded receipt, and a
///   sequence may only take the identity over if the gate has released it (it refused and
///   published nothing);
/// - an identity the gate bound and then released transfers to the caller's identical sequential
///   reissue, by the same rule: a `released` intent is the durable proof nothing published — the
///   gate refused before its decision point, or the sweeper proved an expired staging attempt
///   published nothing and released it — so the documented degrade stays available under the same
///   identity. An absent intent is **not** that proof — a gate invocation may have bound the
///   declaration and not admitted yet — so an identity recorded without an intent stays the
///   gate's until its own record says released.
pub async fn declare_batch(
    connection: &ConnectionHandle,
    declaration: &Declaration<'_>,
) -> SpokeResult<Declared> {
    let mut lease = ok!(acquire(connection).await);
    if declaration.mechanism != GATE_MECHANISM && declaration.mechanism != SEQUENCE_MECHANISM {
        return invalid("unknown declaration mechanism");
    }
    let collection = crate::minds::knowledge_collection_of(&mindcore_base::ids::MindId::new(
        declaration.scope_id,
    ));
    if lease.begin_transaction("BEGIN IMMEDIATE").await.is_err() {
        return storage();
    }
    let recorded: Result<Option<(String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT request_digest, mechanism FROM batch_declarations \
         WHERE principal_id = ? AND scope_id = ? AND batch_id = ? AND correction_round = ?",
    )
    .bind(declaration.principal_id)
    .bind(declaration.scope_id)
    .bind(declaration.batch_id)
    .bind(declaration.correction_round)
    .fetch_optional(&mut *lease)
    .await;
    let recorded = match recorded {
        Ok(recorded) => recorded,
        Err(error) => return internal(format!("the declaration could not be read: {error}")),
    };
    // The gate's own record of this identity, written by whichever earlier gate run declared it —
    // including one that predates this table on an upgraded store.
    let gate: Result<Option<(String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT request_digest, state FROM write_intents \
         WHERE collection = ? AND principal_id = ? AND request_id = ?",
    )
    .bind(&collection)
    .bind(declaration.principal_id)
    .bind(declaration.gate_request_id)
    .fetch_optional(&mut *lease)
    .await;
    let gate = match gate {
        Ok(gate) => gate,
        Err(error) => return internal(format!("the gate intent could not be read: {error}")),
    };
    // Other bytes anywhere are the identity conflict: the answer is a refusal that writes nothing,
    // so a changed submission is never pinned over the recorded declaration.
    if recorded
        .as_ref()
        .is_some_and(|(digest, _)| digest != declaration.request_digest)
        || gate
            .as_ref()
            .is_some_and(|(digest, _)| digest != declaration.request_digest)
    {
        return SpokeResult::Ok(Declared::Conflict);
    }
    if let Some((_, recorded_mechanism)) = &recorded {
        if recorded_mechanism != declaration.mechanism {
            // A gate that RELEASED its intent refused before its decision point and published
            // nothing — the durable proof that lets the caller's explicit identical reissue
            // transfer the identity to the sequence. An absent intent proves nothing: a gate
            // invocation may have bound this declaration and not admitted yet, so the identity
            // stays the gate's and the sequence refuses until the gate's own record says
            // released. A live or decided gate batch, or an identity the sequence owns, refuses
            // by name.
            let transferable = recorded_mechanism == GATE_MECHANISM
                && declaration.mechanism == SEQUENCE_MECHANISM
                && matches!(gate.as_ref(), Some((_, state)) if state == "released");
            if !transferable {
                return SpokeResult::Ok(Declared::MechanismMismatch);
            }
            // The transfer takes the gate's released intent with the identity, in this same
            // transaction: the row is deleted, so the gate can neither advance it (it answers no
            // row at all) nor admit the request fresh — an admission for this request key
            // consults this row in its own transaction and refuses while the declaration names
            // the sequential fallback. The deleted row recorded a refused, unpublished operation
            // — its receipt answered unknown and its claims were freed at the release — so
            // removing it manufactures no receipt and changes nothing the gate could still
            // answer from.
            let reclaimed = sqlx::query(
                "DELETE FROM write_intents \
                 WHERE collection = ? AND principal_id = ? AND request_id = ?",
            )
            .bind(&collection)
            .bind(declaration.principal_id)
            .bind(declaration.gate_request_id)
            .execute(&mut *lease)
            .await;
            if let Err(error) = reclaimed {
                return internal(format!("the gate intent could not be reclaimed: {error}"));
            }
            let transferred = sqlx::query(
                "UPDATE batch_declarations SET mechanism = ? \
                 WHERE principal_id = ? AND scope_id = ? AND batch_id = ? AND correction_round = ?",
            )
            .bind(declaration.mechanism)
            .bind(declaration.principal_id)
            .bind(declaration.scope_id)
            .bind(declaration.batch_id)
            .bind(declaration.correction_round)
            .execute(&mut *lease)
            .await;
            if let Err(error) = transferred {
                return internal(format!("the declaration could not transfer: {error}"));
            }
            if let Err(error) = lease.commit_transaction().await {
                return internal(format!("the declaration could not commit: {error}"));
            }
            return SpokeResult::Ok(Declared::Fresh);
        }
        return SpokeResult::Ok(Declared::Replayed);
    }
    let answer = match &gate {
        // Adopt the gate's declaration: the row binds it. For the gate this is its own
        // declaration's replay; a released intent hands the identity to the sequence as new.
        Some((_, state)) => {
            if declaration.mechanism == SEQUENCE_MECHANISM && state != "released" {
                return SpokeResult::Ok(Declared::MechanismMismatch);
            }
            if declaration.mechanism == GATE_MECHANISM {
                Declared::Replayed
            } else {
                Declared::Fresh
            }
        }
        None => Declared::Fresh,
    };
    // First adoption of a released pre-`0010` intent retires that intent in this same
    // transaction, exactly as the recorded-row transfer does: leaving it in place would keep the
    // released row's observation able to advance the identity through I1′ after the sequence owns
    // it. Both routes an intent becomes `released` (gate refusal, sweeper release) published
    // nothing, so reclaiming it manufactures no receipt.
    if declaration.mechanism == SEQUENCE_MECHANISM
        && recorded.is_none()
        && matches!(&gate, Some((_, state)) if state == "released")
    {
        let reclaimed = sqlx::query(
            "DELETE FROM write_intents \
             WHERE collection = ? AND principal_id = ? AND request_id = ?",
        )
        .bind(&collection)
        .bind(declaration.principal_id)
        .bind(declaration.gate_request_id)
        .execute(&mut *lease)
        .await;
        if let Err(error) = reclaimed {
            return internal(format!(
                "the released gate intent could not be reclaimed: {error}"
            ));
        }
    }
    let inserted = sqlx::query(
        "INSERT INTO batch_declarations \
         (principal_id, scope_id, batch_id, correction_round, request_digest, gate_request_id, \
          mechanism, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(declaration.principal_id)
    .bind(declaration.scope_id)
    .bind(declaration.batch_id)
    .bind(declaration.correction_round)
    .bind(declaration.request_digest)
    .bind(declaration.gate_request_id)
    .bind(declaration.mechanism)
    .bind(timestamp())
    .execute(&mut *lease)
    .await;
    if let Err(error) = inserted {
        return internal(format!("the declaration could not be written: {error}"));
    }
    if let Err(error) = lease.commit_transaction().await {
        return internal(format!("the declaration could not commit: {error}"));
    }
    SpokeResult::Ok(answer)
}

/// J2. Move one row to its next state under its evidence.
///
/// `false` when the row was neither `prepared` nor `refused` — a caller that moved it owns it, and
/// the caller answers from a re-read.
pub async fn settle_item(
    connection: &ConnectionHandle,
    key: &ItemKey<'_>,
    state: ItemState,
    evidence: &Map<String, Value>,
) -> SpokeResult<bool> {
    let mut lease = ok!(acquire(connection).await);
    let encoded = match serde_json::to_string(evidence) {
        Ok(encoded) => encoded,
        Err(error) => return internal(format!("the evidence could not be encoded: {error}")),
    };
    let now = timestamp();
    if lease.begin_transaction("BEGIN IMMEDIATE").await.is_err() {
        return storage();
    }
    let updated = sqlx::query(
        "UPDATE batch_items SET state = ?, evidence = ?, updated_at = ? \
         WHERE principal_id = ? AND scope_id = ? AND family = ? AND batch_id = ? \
           AND correction_round = ? AND position = ? AND state IN ('prepared', 'refused')",
    )
    .bind(state.name())
    .bind(encoded)
    .bind(&now)
    .bind(key.principal_id)
    .bind(key.scope_id)
    .bind(key.family.name())
    .bind(key.batch_id)
    .bind(key.correction_round)
    .bind(key.position)
    .execute(&mut *lease)
    .await;
    let moved = match updated {
        Ok(result) => result.rows_affected() == 1,
        Err(error) => return internal(format!("the journal row could not be updated: {error}")),
    };
    if let Err(error) = lease.commit_transaction().await {
        return internal(format!("the journal could not commit: {error}"));
    }
    SpokeResult::Ok(moved)
}

/// Every row of one batch in declared order.
pub async fn read_batch(
    connection: &ConnectionHandle,
    principal_id: &str,
    scope_id: &str,
    family: JournalFamily,
    batch_id: &str,
    correction_round: i64,
) -> SpokeResult<Vec<ItemRow>> {
    let mut lease = ok!(acquire(connection).await);
    let rows: Result<Vec<SqliteRow>, sqlx::Error> = sqlx::query(SELECT_BATCH)
        .bind(principal_id)
        .bind(scope_id)
        .bind(family.name())
        .bind(batch_id)
        .bind(correction_round)
        .fetch_all(&mut *lease)
        .await;
    match rows {
        Ok(rows) => {
            let mut items = Vec::with_capacity(rows.len());
            for row in &rows {
                items.push(ok!(item_row(row)));
            }
            SpokeResult::Ok(items)
        }
        Err(error) => internal(format!("the journal could not be read: {error}")),
    }
}

/// The live Fact row's revision and stored payload, or `None`.
pub async fn read_fact(
    transaction: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<(u64, String)>> {
    let row: Result<Option<(i64, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT revision, payload FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ? AND superseded_by IS NULL AND revoked_at IS NULL",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **transaction)
    .await;
    match row {
        Ok(Some((revision, payload))) => match u64::try_from(revision) {
            Ok(revision) => SpokeResult::Ok(Some((revision, payload))),
            Err(_) => internal("the stored revision is not a version"),
        },
        Ok(None) => SpokeResult::Ok(None),
        Err(error) => internal(format!("the Fact row could not be read: {error}")),
    }
}

/// The payload `revision` replaced, or `None` (never written, or pruned below the floor).
pub async fn read_fact_ancestor(
    transaction: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    revision: u64,
) -> SpokeResult<Option<String>> {
    let Ok(revision) = i64::try_from(revision) else {
        return SpokeResult::Ok(None);
    };
    let payload: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT payload FROM knowledge_entry_revisions \
         WHERE collection = ? AND entry_id = ? AND revision = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(revision)
    .fetch_optional(&mut **transaction)
    .await;
    match payload {
        Ok(payload) => SpokeResult::Ok(payload),
        Err(error) => internal(format!("the Fact history could not be read: {error}")),
    }
}

async fn fetch_one(
    transaction: &mut SqliteConnection,
    principal_id: &str,
    scope_id: &str,
    family: JournalFamily,
    batch_id: &str,
    correction_round: i64,
) -> SpokeResult<ItemRow> {
    let row: Result<Option<SqliteRow>, sqlx::Error> = sqlx::query(SELECT_ONE)
        .bind(principal_id)
        .bind(scope_id)
        .bind(family.name())
        .bind(batch_id)
        .bind(correction_round)
        .fetch_optional(&mut *transaction)
        .await;
    match row {
        Ok(Some(row)) => item_row(&row),
        Ok(None) => internal("the journal row vanished inside its own transaction"),
        Err(error) => internal(format!("the journal could not be read: {error}")),
    }
}

fn item_row(row: &SqliteRow) -> SpokeResult<ItemRow> {
    let evidence: String = row.get("evidence");
    let evidence = match serde_json::from_str::<Map<String, Value>>(&evidence) {
        Ok(evidence) => evidence,
        Err(error) => return internal(format!("the journal evidence is unreadable: {error}")),
    };
    let family = ok!(JournalFamily::parse(
        row.get::<String, _>("family").as_str()
    ));
    let state = ok!(ItemState::parse(row.get::<String, _>("state").as_str()));
    SpokeResult::Ok(ItemRow {
        principal_id: row.get("principal_id"),
        scope_id: row.get("scope_id"),
        family,
        batch_id: row.get("batch_id"),
        correction_round: row.get("correction_round"),
        position: row.get("position"),
        item_id: row.get("item_id"),
        request_id: row.get("request_id"),
        item_digest: row.get("item_digest"),
        list_digest: row.get("list_digest"),
        state,
        evidence,
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

fn timestamp() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn internal<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InternalError, message, None)
}

fn invalid<T>(message: &str) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

fn storage<T>() -> SpokeResult<T> {
    internal("mind storage is unavailable")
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

#[cfg(test)]
mod tests {
    use super::*;

    use sqlx::Connection as _;

    /// Holds the store's one connection for the fixture statements that run on it.
    async fn hold(store: &crate::MindStore) -> crate::ConnectionLease {
        store
            .connection()
            .acquire()
            .await
            .expect("the store's connection")
    }

    fn evidence(marker: &str) -> Map<String, Value> {
        Map::from_iter([("marker".to_owned(), Value::String(marker.to_owned()))])
    }

    fn ok<T>(result: SpokeResult<T>) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        }
    }

    #[tokio::test]
    async fn admit_settle_and_read_back_a_batch() {
        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("journal.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let digest = "a".repeat(64);
        let item = |position: i64, item_id: &'static str| NewItem {
            principal_id: "p",
            scope_id: "mind_one",
            family: JournalFamily::Facts,
            batch_id: "batch",
            correction_round: 0,
            position,
            item_id,
            request_id: "b.0",
            item_digest: &digest,
            list_digest: &digest,
            evidence: Box::leak(Box::new(evidence(item_id))),
        };
        let declared = vec![item(0, "a"), item(1, "b")];
        assert!(matches!(
            admit_batch(&connection, &declared).await,
            SpokeResult::Ok(Admit::Fresh)
        ));
        let existing = match admit_batch(&connection, &declared).await {
            SpokeResult::Ok(Admit::Existing(row)) => row,
            SpokeResult::Ok(Admit::Fresh) => panic!("the admitted batch was admitted again"),
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        };
        assert_eq!(existing.list_digest, digest);

        let batch = ok(read_batch(
            &connection,
            "p",
            "mind_one",
            JournalFamily::Facts,
            "batch",
            0,
        )
        .await);
        let order: Vec<&str> = batch.iter().map(|row| row.item_id.as_str()).collect();
        assert_eq!(order, ["a", "b"]);

        let key = ItemKey {
            principal_id: "p",
            scope_id: "mind_one",
            family: JournalFamily::Facts,
            batch_id: "batch",
            correction_round: 0,
            position: 0,
        };
        let mut settled = evidence("a");
        settled.insert("revision".to_owned(), serde_json::json!(1));
        assert!(matches!(
            settle_item(&connection, &key, ItemState::Settled, &settled).await,
            SpokeResult::Ok(true)
        ));
        assert!(
            matches!(
                settle_item(&connection, &key, ItemState::Settled, &settled).await,
                SpokeResult::Ok(false)
            ),
            "a terminal row never leaves its state"
        );
        let batch = ok(read_batch(
            &connection,
            "p",
            "mind_one",
            JournalFamily::Facts,
            "batch",
            0,
        )
        .await);
        assert_eq!(batch[0].state, ItemState::Settled);
        assert_eq!(batch[1].state, ItemState::Prepared);
    }

    fn declaration<'a>(
        digest: &'a str,
        round: i64,
        mechanism: &'a str,
        gate_request_id: &'a str,
    ) -> Declaration<'a> {
        Declaration {
            principal_id: "p",
            scope_id: "m",
            batch_id: "batch",
            correction_round: round,
            request_digest: digest,
            mechanism,
            gate_request_id,
        }
    }

    /// r5: the declaration's gate-intent lookup is Mind-scoped. A foreign Mind's intent under the
    /// same request id neither binds this declaration nor answers its conflict.
    #[tokio::test]
    async fn a_foreign_minds_intent_does_not_bind_this_declaration() {
        use crate::entry::{insert_intent, AdmittedTarget, NewIntent, TargetOperation};

        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("foreign-intent.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let first: &'static str = Box::leak("a".repeat(64).into_boxed_str());
        let second: &'static str = Box::leak("b".repeat(64).into_boxed_str());
        let targets = [AdmittedTarget {
            collection: "mind:m",
            entry_id: "ke",
            operation: TargetOperation::Create,
        }];
        ok(insert_intent(
            &connection,
            &NewIntent {
                collection: "mind:m",
                principal_id: "p",
                request_id: "b.req",
                session_id: "s",
                request_digest: first,
                tool: "knowledge-port",
                compiler: "canonical-knowledge/2",
                targets: &targets,
                dependencies: &[],
                lease_expires_at: "2026-12-03T00:00:00.000Z",
            },
        )
        .await);

        // Another Mind, the same principal and request id, other bytes: its own declaration is
        // fresh — the first Mind's intent is not this batch's record.
        let foreign = Declaration {
            principal_id: "p",
            scope_id: "n",
            batch_id: "batch",
            correction_round: 0,
            request_digest: second,
            mechanism: SEQUENCE_MECHANISM,
            gate_request_id: "b.req",
        };
        assert_eq!(
            ok(declare_batch(&connection, &foreign).await),
            Declared::Fresh
        );
        let mut conn = connection.acquire().await.expect("conn");
        let other = ok(declaration_binding(&mut conn, "n", "p", "b.req").await);
        assert_eq!(
            other.as_ref().map(|(_, digest)| digest.as_str()),
            Some(second)
        );
        let first_mind = ok(declaration_binding(&mut conn, "m", "p", "b.req").await);
        assert_eq!(first_mind, None, "the first Mind has no declaration");
        drop(conn);
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM write_intents WHERE collection = 'mind:m'")
                .fetch_one(&mut *hold(&store).await)
                .await
                .expect("rows");
        assert_eq!(rows, 1, "the foreign declaration reclaimed nothing");
    }

    /// r5: the released-intent reclamation on a transfer is Mind-scoped too. A transfer in one
    /// Mind never deletes another Mind's released intent under the same request id.
    #[tokio::test]
    async fn a_foreign_minds_released_intent_is_not_reclaimed() {
        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("foreign-reclaim.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let digest: &'static str = Box::leak("c".repeat(64).into_boxed_str());
        sqlx::query(
            "INSERT INTO write_intents \
             (collection, principal_id, request_id, session_id, request_digest, tool, compiler, \
              targets, dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, \
              outcomes, created_at, updated_at) \
             VALUES ('mind:m', 'p', 'b.req', 's', ?, 'docs.put', 'mindcore', \
                     '[{\"collection\":\"mind:m\",\"entry_id\":\"spec.alpha\"}]', '[]', \
                     'released', NULL, 0, '2026-12-03T00:00:00.000Z', NULL, NULL, \
                     '2026-12-03T00:00:00.000Z', '2026-12-03T00:00:00.000Z')",
        )
        .bind(digest)
        .execute(&mut *hold(&store).await)
        .await
        .expect("the foreign released intent");
        let foreign = Declaration {
            principal_id: "p",
            scope_id: "n",
            batch_id: "batch",
            correction_round: 0,
            request_digest: digest,
            mechanism: SEQUENCE_MECHANISM,
            gate_request_id: "b.req",
        };
        assert_eq!(
            ok(declare_batch(&connection, &foreign).await),
            Declared::Fresh
        );
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM write_intents WHERE collection = 'mind:m'")
                .fetch_one(&mut *hold(&store).await)
                .await
                .expect("rows");
        assert_eq!(
            rows, 1,
            "another Mind's released intent is not reclaimed by this transfer"
        );
        // The owning Mind still reclaims its own released intent under the same id.
        assert_eq!(
            ok(declare_batch(
                &connection,
                &Declaration {
                    principal_id: "p",
                    scope_id: "m",
                    batch_id: "batch-own",
                    correction_round: 0,
                    request_digest: digest,
                    mechanism: SEQUENCE_MECHANISM,
                    gate_request_id: "b.req",
                }
            )
            .await),
            Declared::Fresh
        );
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM write_intents WHERE collection = 'mind:m'")
                .fetch_one(&mut *hold(&store).await)
                .await
                .expect("rows");
        assert_eq!(rows, 0, "the owning Mind retires its own released intent");
    }

    #[tokio::test]
    async fn a_declaration_replays_under_one_digest_and_conflicts_on_another() {
        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("declarations.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let first: &'static str = Box::leak("a".repeat(64).into_boxed_str());
        let second: &'static str = Box::leak("b".repeat(64).into_boxed_str());
        assert_eq!(
            ok(declare_batch(&connection, &declaration(first, 0, GATE_MECHANISM, "b.0")).await),
            Declared::Fresh
        );
        assert_eq!(
            ok(declare_batch(&connection, &declaration(first, 0, GATE_MECHANISM, "b.0")).await),
            Declared::Replayed
        );
        // The same identity under another declaration is refused, and the conflict wrote nothing:
        // the first declaration still answers a replay.
        assert_eq!(
            ok(declare_batch(&connection, &declaration(second, 0, GATE_MECHANISM, "b.0")).await),
            Declared::Conflict
        );
        assert_eq!(
            ok(declare_batch(&connection, &declaration(first, 0, GATE_MECHANISM, "b.0")).await),
            Declared::Replayed
        );
        // A correction round is its own declaration, with its own gate request id.
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(second, 1, GATE_MECHANISM, "b.gate-1")
            )
            .await),
            Declared::Fresh
        );
        // A gate-bound identity with no gate intent anywhere proves nothing: a gate invocation may
        // still be between its declaration and its admission. The identity stays the gate's, and
        // the gate replays it.
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(first, 0, SEQUENCE_MECHANISM, "b.0")
            )
            .await),
            Declared::MechanismMismatch
        );
        assert_eq!(
            ok(declare_batch(&connection, &declaration(first, 0, GATE_MECHANISM, "b.0")).await),
            Declared::Replayed
        );
    }

    #[tokio::test]
    async fn two_principals_declare_one_batch_id_independently() {
        // Same scope, batch id, round and gate request id — different principals: the declaration
        // key is principal-qualified, so both bind, both replay, and neither consult answers for
        // the other.
        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("two-principals.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let first: &'static str = Box::leak("a".repeat(64).into_boxed_str());
        let shared_gate_id: &'static str =
            Box::leak(format!("b.{}", "a".repeat(64)).into_boxed_str());
        let declaration = |principal_id: &'static str, mechanism: &'static str| Declaration {
            principal_id,
            scope_id: "m",
            batch_id: "batch",
            correction_round: 0,
            request_digest: first,
            mechanism,
            gate_request_id: shared_gate_id,
        };
        assert_eq!(
            ok(declare_batch(&connection, &declaration("p1", GATE_MECHANISM)).await),
            Declared::Fresh
        );
        assert_eq!(
            ok(declare_batch(&connection, &declaration("p2", SEQUENCE_MECHANISM)).await),
            Declared::Fresh
        );
        assert_eq!(
            ok(declare_batch(&connection, &declaration("p1", GATE_MECHANISM)).await),
            Declared::Replayed
        );
        assert_eq!(
            ok(declare_batch(&connection, &declaration("p2", SEQUENCE_MECHANISM)).await),
            Declared::Replayed
        );
        let consulted = ok(declaration_mechanism(
            &mut store.connection().acquire().await.expect("conn"),
            "m",
            "p2",
            shared_gate_id,
        )
        .await);
        assert_eq!(consulted.as_deref(), Some(SEQUENCE_MECHANISM));
        let consulted = ok(declaration_mechanism(
            &mut store.connection().acquire().await.expect("conn"),
            "m",
            "p1",
            shared_gate_id,
        )
        .await);
        assert_eq!(consulted.as_deref(), Some(GATE_MECHANISM));
    }

    #[tokio::test]
    async fn a_first_declaration_is_coordinated_with_the_gate_intent() {
        use crate::entry::{insert_intent, AdmittedTarget, NewIntent, TargetOperation};

        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("upgraded.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let first: &'static str = Box::leak("a".repeat(64).into_boxed_str());
        let second: &'static str = Box::leak("b".repeat(64).into_boxed_str());
        let targets = [AdmittedTarget {
            collection: "mind:m",
            entry_id: "ke",
            operation: TargetOperation::Create,
        }];
        // An upgraded store: the gate ran before the declaration table existed, so only its write
        // intent carries the batch's declaration.
        ok(insert_intent(
            &connection,
            &NewIntent {
                collection: "mind:m",
                principal_id: "p",
                request_id: "b.0",
                session_id: "s",
                request_digest: first,
                tool: "knowledge-port",
                compiler: "canonical-knowledge/2",
                targets: &targets,
                dependencies: &[],
                lease_expires_at: "2026-12-03T00:00:00.000Z",
            },
        )
        .await);
        // Other bytes refuse against the gate's own record, whichever mechanism submits them, and
        // nothing is written: the refused declaration is never pinned over the recorded one.
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(second, 0, SEQUENCE_MECHANISM, "b.0")
            )
            .await),
            Declared::Conflict
        );
        assert_eq!(
            ok(declare_batch(&connection, &declaration(second, 0, GATE_MECHANISM, "b.0")).await),
            Declared::Conflict
        );
        // The original declaration is adopted: the gate keeps its own replay.
        assert_eq!(
            ok(declare_batch(&connection, &declaration(first, 0, GATE_MECHANISM, "b.0")).await),
            Declared::Replayed
        );
        // A gate-submitted identity is not re-run by the sequence while the gate holds it.
        sqlx::query("DELETE FROM batch_declarations")
            .execute(&mut *hold(&store).await)
            .await
            .expect("forget the adopted declaration");
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(first, 0, SEQUENCE_MECHANISM, "b.0")
            )
            .await),
            Declared::MechanismMismatch
        );
        // A released intent is a refused gate run: nothing published, so the sequence may take the
        // identity over.
        sqlx::query("UPDATE write_intents SET state = 'released'")
            .execute(&mut *hold(&store).await)
            .await
            .expect("release the gate intent");
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(first, 0, SEQUENCE_MECHANISM, "b.0")
            )
            .await),
            Declared::Fresh
        );
    }

    #[tokio::test]
    async fn a_released_gate_intent_transfers_the_identity_to_the_identical_sequence() {
        use crate::entry::{
            advance_intent, insert_intent, AdmittedTarget, NewIntent, TargetOperation,
        };

        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("transfer.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let first: &'static str = Box::leak("a".repeat(64).into_boxed_str());
        let second: &'static str = Box::leak("b".repeat(64).into_boxed_str());
        let targets = [AdmittedTarget {
            collection: "mind:m",
            entry_id: "ke",
            operation: TargetOperation::Create,
        }];
        // The real shape: the gate binds its declaration, then refuses before its decision point
        // and releases its intent.
        ok(insert_intent(
            &connection,
            &NewIntent {
                collection: "mind:m",
                principal_id: "p",
                request_id: "b.0",
                session_id: "s",
                request_digest: first,
                tool: "knowledge-port",
                compiler: "canonical-knowledge/2",
                targets: &targets,
                dependencies: &[],
                lease_expires_at: "2026-12-03T00:00:00.000Z",
            },
        )
        .await);
        // Adopting its own intent answers as the replay it is.
        assert_eq!(
            ok(declare_batch(&connection, &declaration(first, 0, GATE_MECHANISM, "b.0")).await),
            Declared::Replayed
        );
        sqlx::query("UPDATE write_intents SET state = 'released'")
            .execute(&mut *hold(&store).await)
            .await
            .expect("release the gate intent");
        // The identical reissue on the sequence transfers the identity to it.
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(first, 0, SEQUENCE_MECHANISM, "b.0")
            )
            .await),
            Declared::Fresh
        );
        let (mechanism,): (String,) =
            sqlx::query_as("SELECT mechanism FROM batch_declarations WHERE principal_id = 'p'")
                .fetch_one(&mut *hold(&store).await)
                .await
                .expect("the transferred row");
        assert_eq!(mechanism, SEQUENCE_MECHANISM);
        // The released intent went with the transfer: the gate's own retry finds no row to
        // advance, so it cannot re-admit an identity the sequence owns.
        let targets = [AdmittedTarget {
            collection: "mind:m",
            entry_id: "ke",
            operation: TargetOperation::Create,
        }];
        assert_eq!(
            ok(advance_intent(
                &connection,
                "p",
                "b.0",
                0,
                "a-later-attempt",
                "2026-12-03T00:00:00.000Z",
                &targets
            )
            .await),
            None
        );
        // Nor can the gate admit the request fresh: the admission consults the declaration in its
        // own transaction and refuses by the ownership state — never replaying, never answering a
        // fabricated receipt.
        let fresh = crate::entry::insert_intent(
            &connection,
            &NewIntent {
                collection: "mind:m",
                principal_id: "p",
                request_id: "b.0",
                session_id: "s",
                request_digest: first,
                tool: "knowledge-port",
                compiler: "canonical-knowledge/2",
                targets: &targets,
                dependencies: &[],
                lease_expires_at: "2026-12-03T00:00:00.000Z",
            },
        )
        .await;
        assert!(matches!(
            fresh,
            SpokeResult::Reject(ref reject) if reject.code == SpokeRejectCode::RevisionConflict
        ));
        let fresh = match fresh {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => unreachable!("checked above"),
        };
        assert_eq!(
            fresh
                .details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str),
            Some(BATCH_MECHANISM_MISMATCH)
        );
        // The sequence owns the identity now: the gate refuses it, the sequence replays, and other
        // bytes still conflict.
        assert_eq!(
            ok(declare_batch(&connection, &declaration(first, 0, GATE_MECHANISM, "b.0")).await),
            Declared::MechanismMismatch
        );
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(first, 0, SEQUENCE_MECHANISM, "b.0")
            )
            .await),
            Declared::Replayed
        );
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(second, 0, SEQUENCE_MECHANISM, "b.0")
            )
            .await),
            Declared::Conflict
        );
    }

    #[tokio::test]
    async fn a_fact_and_its_ancestor_are_readable() {
        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("journal.db"))
            .await
            .expect("store");
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES ('mind:m', 'ke', 2, 'live', '2026-12-03T00:00:00.000Z', \
                     '2026-12-03T00:00:00.000Z')",
        )
        .execute(&mut *hold(&store).await)
        .await
        .expect("entry");
        sqlx::query(
            "INSERT INTO knowledge_entry_revisions \
             (collection, entry_id, revision, payload, recorded_at) \
             VALUES ('mind:m', 'ke', 1, 'first', '2026-12-03T00:00:00.000Z')",
        )
        .execute(&mut *hold(&store).await)
        .await
        .expect("revision");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let live = read_fact(&mut tx, "mind:m", "ke").await;
        let ancestor = read_fact_ancestor(&mut tx, "mind:m", "ke", 1).await;
        tx.commit().await.expect("commit");
        assert_eq!(ok(live), Some((2, "live".to_owned())));
        assert_eq!(ok(ancestor), Some("first".to_owned()));
    }

    #[tokio::test]
    async fn an_admission_with_other_bytes_under_a_gate_declaration_writes_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("declared-admission.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let declared: &'static str = Box::leak("a".repeat(64).into_boxed_str());
        let other: &'static str = Box::leak("b".repeat(64).into_boxed_str());
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(declared, 0, GATE_MECHANISM, "b.req")
            )
            .await),
            Declared::Fresh
        );
        let targets = [crate::entry::AdmittedTarget {
            collection: "mind:m",
            entry_id: "spec.alpha",
            operation: crate::entry::TargetOperation::Create,
        }];
        let intent = |digest: &'static str| crate::entry::NewIntent {
            collection: "mind:m",
            principal_id: "p",
            request_id: "b.req",
            session_id: "s",
            request_digest: digest,
            tool: "docs.put",
            compiler: "mindcore",
            targets: &targets,
            dependencies: &[],
            lease_expires_at: "2026-12-03T00:00:00.000Z",
        };
        // Other bytes than the declaration: refused in the admission transaction, nothing inserted.
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let rejected = crate::entry::insert_intent_row(&mut tx, &intent(other)).await;
        tx.rollback().await.expect("rollback");
        drop(lease);
        match rejected {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict);
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason"))
                        .and_then(Value::as_str),
                    Some(crate::entry::REQUEST_DIGEST_MISMATCH)
                );
            }
            SpokeResult::Ok(()) => panic!("the mismatched admission was accepted"),
        }
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM write_intents")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("rows");
        assert_eq!(rows, 0, "the refusal wrote nothing");
        // The matching bytes still admit: the declaration did not pin the identity against them.
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        ok(crate::entry::insert_intent_row(&mut tx, &intent(declared)).await);
        tx.commit().await.expect("commit");
        drop(lease);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM write_intents")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("rows");
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn first_adoption_of_a_released_pre_0010_intent_retires_it() {
        let dir = tempfile::tempdir().expect("dir");
        let store = crate::MindStore::open(&dir.path().join("adopt-released.db"))
            .await
            .expect("store");
        let connection = store.connection();
        let digest: &'static str = Box::leak("c".repeat(64).into_boxed_str());
        // An upgraded store's released intent, carried from before the declaration table existed.
        sqlx::query(
            "INSERT INTO write_intents \
             (collection, principal_id, request_id, session_id, request_digest, tool, compiler, \
              targets, dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, \
              outcomes, created_at, updated_at) \
             VALUES ('mind:m', 'p', 'b.req', 's', ?, 'docs.put', 'mindcore', \
                     '[{\"collection\":\"mind:m\",\"entry_id\":\"spec.alpha\"}]', '[]', \
                     'released', NULL, 0, '2026-12-03T00:00:00.000Z', NULL, NULL, \
                     '2026-12-03T00:00:00.000Z', '2026-12-03T00:00:00.000Z')",
        )
        .bind(digest)
        .execute(&mut *hold(&store).await)
        .await
        .expect("the released intent");
        assert_eq!(
            ok(declare_batch(
                &connection,
                &declaration(digest, 0, SEQUENCE_MECHANISM, "b.req")
            )
            .await),
            Declared::Fresh
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM write_intents")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("rows");
        assert_eq!(rows, 0, "first adoption retires the released intent");
        // I1' cannot advance the retired intent's observation.
        let mut conn = connection.acquire().await.expect("connection");
        let advanced = crate::entry::advance_intent_row(
            &mut conn,
            "mind:m",
            "p",
            "b.req",
            0,
            "attempt",
            "2026-12-03T00:00:00.000Z",
        )
        .await;
        assert_eq!(ok(advanced), None, "the retired row cannot be advanced");
        drop(conn);
        // And a fresh gate admission under the sequence-owned identity is refused by name.
        let targets = [crate::entry::AdmittedTarget {
            collection: "mind:m",
            entry_id: "spec.alpha",
            operation: crate::entry::TargetOperation::Create,
        }];
        let intent = crate::entry::NewIntent {
            collection: "mind:m",
            principal_id: "p",
            request_id: "b.req",
            session_id: "s",
            request_digest: digest,
            tool: "docs.put",
            compiler: "mindcore",
            targets: &targets,
            dependencies: &[],
            lease_expires_at: "2026-12-03T00:00:00.000Z",
        };
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let rejected = crate::entry::insert_intent_row(&mut tx, &intent).await;
        tx.rollback().await.expect("rollback");
        match rejected {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason"))
                        .and_then(Value::as_str),
                    Some(BATCH_MECHANISM_MISMATCH)
                );
            }
            SpokeResult::Ok(()) => panic!("the gate re-admitted a sequence-owned identity"),
        }
    }
}
