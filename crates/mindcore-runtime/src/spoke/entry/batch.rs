//! The product batch path: one identity per family, one receipt, and the additive entry points
//! that write each family through its delivered boundary.
//!
//! A batch is one admitted operation writing `n` items of **one** family and answering one
//! [`BatchReceipt`] in declared list order
//! (`2026-12-02-batch-production-and-capability-degrade.md`). It adds no fifth boundary and no
//! cross-family transaction. This module holds the identity and receipt algebra (pure) and the
//! per-family drivers; the journal statements live beside the write entry's own
//! (`mindcore_sqlite::batch`).
//!
//! wp2 adds the explicit sequential fallback ([`documents_fallback`]) — the `Batch` degrade, whose
//! feature name [`BATCH_FEATURE`] a carrier declares — the declared-list digest the gate run
//! publishes and a producer's own load of the same declared list answers
//! ([`documents_declared_digest`]), and the backfill coverage computed from receipts
//! ([`backfill_coverage`]). Both document mechanisms — the gate run and the fallback — bind the
//! batch's declaration in one record before they write, so one identity names one declared
//! operation whichever mechanism runs it, and the fallback refuses a strict requirement instead of
//! running the weaker sequence under it. Facts, Memory and Cognition need no fallback entry point:
//! one boundary call per item is their native mechanism, and their drivers already answer
//! `Mode::Sequential`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use spoke_operations::{
    jcs_sha256_hex, ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::{KnowledgeEntry, Scope};

use mindcore_sqlite::batch::{ItemKey, ItemState, JournalFamily};
#[cfg(feature = "deliberation")]
use mindcore_sqlite::TenantDb;
use mindcore_sqlite::{ConnectionHandle, TransactionGuard};

use crate::spoke::MindKnowledgePort;

/// `details.reason` of a batch whose identity or item list is outside its domain.
pub const BATCH_IDENTITY_INVALID: &str = "BATCH_IDENTITY_INVALID";

/// `details.reason` of a second concurrent submission of one batch identity.
pub const BATCH_IN_FLIGHT: &str = "BATCH_IN_FLIGHT";

/// `details.reason` of a batch that declares no item.
pub const BATCH_EMPTY: &str = "BATCH_EMPTY";

/// `details.reason` of a batch whose shape is not an object with an item array.
pub const BATCH_SHAPE: &str = "BATCH_SHAPE";

/// `details.reason` of a batch whose request-level provenance is invalid.
pub const PROVENANCE_INVALID: &str = "PROVENANCE_INVALID";

/// `details.reason` of a batch identity answered with other bytes.
pub const REQUEST_DIGEST_MISMATCH: &str = mindcore_sqlite::entry::REQUEST_DIGEST_MISMATCH;

/// The longest `batch_id` and `item_id`, in bytes.
const MAX_ID_BYTES: usize = 128;

/// The family a batch writes. One batch writes one family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Documents,
    Facts,
    Memory,
    Cognition,
}

impl Family {
    /// The family's stable name, as the journal stores it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Documents => "documents",
            Self::Facts => "facts",
            Self::Memory => "memory",
            Self::Cognition => "cognition",
        }
    }
}

/// One batch identity: the caller's token, the family and the correction round.
///
/// `correction_round` is `0` for the first production of a set and increments for every
/// post-import correction; it is part of the identity, so a corrected set is a new identity and
/// never one `batch_id` over two byte sequences (BPD).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchIdentity {
    /// Caller-chosen, 1–128 bytes; a consumer's own identifier rides here.
    pub batch_id: String,
    pub family: Family,
    pub correction_round: u32,
}

impl BatchIdentity {
    /// `b.` + 64 lowercase hex: sha256 over the JCS canonical form of
    /// `{"batch_id", "scope_id", "family", "correction_round", "item_id"}`.
    ///
    /// `scope_id` is the Mind the batch writes, because one tenant database holds every Mind and
    /// the document intent key is `(principal_id, request_id)` with no Mind of its own.
    ///
    /// `item_id == ""` names the batch itself (the document gate write, the Memory capture); any
    /// other value names one item and is what an independent retry of that item uses.
    pub fn request_id(&self, scope_id: &str, item_id: &str) -> SpokeResult<String> {
        match validate_identity(self) {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        let digest = match digest(&json!({
            "batch_id": self.batch_id,
            "scope_id": scope_id,
            "family": self.family,
            "correction_round": self.correction_round,
            "item_id": item_id,
        })) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(format!("b.{digest}"))
    }
}

/// Validate a batch identity; `item_id == ""` is allowed for the batch itself.
///
/// A violation refuses the whole batch before any journal row exists.
pub fn validate_identity(identity: &BatchIdentity) -> SpokeResult<()> {
    if !identifier_ok(&identity.batch_id) {
        return invalid(BATCH_IDENTITY_INVALID, "batch_id must be 1 to 128 bytes");
    }
    SpokeResult::Ok(())
}

/// Validate one declared item list: non-empty ids, unique inside the batch.
pub fn validate_items<'a>(item_ids: impl IntoIterator<Item = &'a str>) -> SpokeResult<()> {
    let mut seen = std::collections::HashSet::new();
    for item_id in item_ids {
        if !identifier_ok(item_id) {
            return invalid(BATCH_IDENTITY_INVALID, "item_id must be 1 to 128 bytes");
        }
        if !seen.insert(item_id) {
            return invalid(
                BATCH_IDENTITY_INVALID,
                "item_id must be unique inside one batch",
            );
        }
    }
    SpokeResult::Ok(())
}

fn identifier_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && !value.chars().any(|character| character.is_control())
}

fn digest(value: &Value) -> SpokeResult<String> {
    match jcs_sha256_hex(value) {
        SpokeResult::Ok(digest) => SpokeResult::Ok(digest),
        SpokeResult::Reject(_) => {
            invalid(BATCH_IDENTITY_INVALID, "the value is not canonicalizable")
        }
    }
}

fn invalid<T>(reason: &str, message: &str) -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: message.to_owned(),
        details: Some(Map::from_iter([(
            "reason".to_string(),
            Value::String(reason.to_owned()),
        )])),
    })
}

/// One item as the item-list digest names it.
#[derive(Clone, Debug)]
pub struct ListItem {
    /// 0-based declared list position.
    pub position: usize,
    pub item_id: String,
    /// The item's operation digest, or `None` for a skipped item.
    pub digest: Option<String>,
    /// The skip reason, or `None` for a written item.
    pub skip: Option<String>,
}

/// `item_list_digest` over the declared list (`wp1-design.md` §5.1).
///
/// Pure: the same inputs answer the same digest on every replay. `batch_id` is deliberately not an
/// input — the digest names the bytes, the identity names the caller's token, and the pair is what
/// a conflict is judged on.
pub fn item_list_digest(
    family: Family,
    correction_round: u32,
    items: &[ListItem],
) -> SpokeResult<String> {
    let items: Vec<Value> = items
        .iter()
        .map(|item| {
            json!({
                "position": item.position,
                "item_id": item.item_id,
                "digest": item.digest,
                "skip": item.skip,
            })
        })
        .collect();
    digest(&json!({
        "family": family,
        "correction_round": correction_round,
        "items": items,
    }))
}

/// Which mechanism answered a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// One decision point (`publish_batch`).
    Gate,
    /// One boundary call per item; for facts, memory and cognition this is the native mechanism,
    /// not a degrade.
    Sequential,
}

/// The batch's derived answer (`wp1-design.md` §6). Never stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchState {
    Committed,
    InFlight,
    Incomplete,
    Unknown,
}

/// What the family's boundary committed — the identity every write owes (KPA).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CommittedIdentity {
    Document {
        collection: String,
        entry_id: String,
        version: u64,
        commit: String,
    },
    Fact {
        collection: String,
        entry_id: String,
        revision: u64,
    },
    Candidate {
        candidate_id: String,
    },
    Cognition {
        record_id: String,
        append_seq: u64,
        carrier_revision: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommittedItem {
    pub position: usize,
    pub item_id: String,
    pub identity: CommittedIdentity,
}

/// Whether an incomplete item may be retried alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retry {
    /// A replay of the batch resubmits this item and nothing else.
    Alone,
    /// Terminal; a correction is a new identity (conflict, unconfirmed).
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedItem {
    pub position: usize,
    pub item_id: String,
    /// The wire code the boundary answered, or `None` where the family has none.
    pub code: Option<String>,
    pub reason: String,
    pub retry: Retry,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedItem {
    pub position: usize,
    pub item_id: String,
    pub reason: String,
}

/// The one receipt a batch answers, in the delivered states (BPD §One receipt).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchReceipt {
    pub batch_id: String,
    pub family: Family,
    pub mode: Mode,
    /// The declared list length, skipped items included.
    pub n: usize,
    pub item_list_digest: String,
    pub correction_round: u32,
    /// Declared list order.
    pub committed: Vec<CommittedItem>,
    /// Declared list order.
    pub incomplete: Vec<RefusedItem>,
    /// Declared list order. Every skip carries a reason; nothing is dropped silently.
    pub skipped: Vec<SkippedItem>,
    /// Derived on every answer; never stored.
    pub state: BatchState,
}

/// The one gate answer that is not per-item (`wp1-design.md` §6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateAnswer {
    /// The gate answered committed or incomplete: every target has an outcome.
    Decided,
    InFlight,
    Unknown,
}

impl BatchReceipt {
    /// Assemble a receipt and derive its state, asserting the partition every driver owes:
    /// `committed + incomplete + skipped == n`.
    #[allow(clippy::too_many_arguments)]
    pub fn derive(
        identity: &BatchIdentity,
        mode: Mode,
        n: usize,
        item_list_digest: String,
        mut committed: Vec<CommittedItem>,
        mut incomplete: Vec<RefusedItem>,
        mut skipped: Vec<SkippedItem>,
        gate: GateAnswer,
    ) -> SpokeResult<BatchReceipt> {
        if !matches!(gate, GateAnswer::Decided) {
            return SpokeResult::Ok(BatchReceipt {
                batch_id: identity.batch_id.clone(),
                family: identity.family,
                mode,
                n,
                item_list_digest,
                correction_round: identity.correction_round,
                committed: Vec::new(),
                incomplete: Vec::new(),
                skipped,
                state: if matches!(gate, GateAnswer::InFlight) {
                    BatchState::InFlight
                } else {
                    BatchState::Unknown
                },
            });
        }
        if committed.len() + incomplete.len() + skipped.len() != n {
            return invalid(
                BATCH_IDENTITY_INVALID,
                "the receipt does not partition the declared list",
            );
        }
        committed.sort_by_key(|item| item.position);
        incomplete.sort_by_key(|item| item.position);
        skipped.sort_by_key(|item| item.position);
        let state = if incomplete.is_empty() {
            BatchState::Committed
        } else {
            BatchState::Incomplete
        };
        SpokeResult::Ok(BatchReceipt {
            batch_id: identity.batch_id.clone(),
            family: identity.family,
            mode,
            n,
            item_list_digest,
            correction_round: identity.correction_round,
            committed,
            incomplete,
            skipped,
            state,
        })
    }
}

/// One in-process submission guard per batch identity (`wp1-design.md` §9.6).
///
/// A tenant's pool is one connection and the daemon holds a single-instance lock, so one process
/// is the supported writer per authority. A crashed process leaves no guard behind and the next
/// call resumes through the family's own classify step.
static IN_FLIGHT: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

struct Submission(Option<String>);

impl Drop for Submission {
    fn drop(&mut self) {
        let Some(key) = self.0.take() else {
            return;
        };
        let mut in_flight = IN_FLIGHT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        in_flight.remove(&key);
    }
}

/// Whether an execution guard for this identity is currently held by an in-flight invocation.
///
/// Read-only: it observes the guard's own state and mutates nothing. Compiled for this module's
/// tests only, so it is absent from production and from the published API.
#[cfg(test)]
fn execution_guard_held(key: &str) -> bool {
    IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(key)
}

/// Key resolution: the key [`execution_guard_held`] observes.
///
/// Resolving the key reads the admitted authority (which may open a tenant), so this is separate
/// from the pure probe and is not part of its read-only contract. Test-only, for the same reason.
#[cfg(test)]
async fn execution_guard_key(
    split: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
) -> SpokeResult<String> {
    document_guard_key(split, scope, identity).await
}

fn submit(key: String) -> SpokeResult<Submission> {
    let mut in_flight = IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !in_flight.insert(key.clone()) {
        return SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::RevisionConflict,
            message: "this batch identity is already being submitted".to_owned(),
            details: Some(Map::from_iter([(
                "reason".to_string(),
                Value::String(BATCH_IN_FLIGHT.to_owned()),
            )])),
        });
    }
    SpokeResult::Ok(Submission(Some(key)))
}

/// The execution guard's key for one document batch: both mechanisms contend on it, so an
/// identity runs on one mechanism at a time and a sequence can never decide on an identity whose
/// gate invocation is between its declaration and its admission.
async fn document_guard_key(
    split: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
) -> SpokeResult<String> {
    // One identity is exclusive inside the authority that owns its declaration, never across
    // authorities: the same local identity may run concurrently in another tenant's database.
    let authority = match split.authority_identity(scope).await {
        SpokeResult::Ok(authority) => authority,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let principal = crate::spoke::entry::split::caller_principal(scope).unwrap_or_default();
    SpokeResult::Ok(format!(
        "{authority}|{}",
        submission_key(&principal, &scope.scope_id, identity)
    ))
}

fn submission_key(principal_id: &str, scope_id: &str, identity: &BatchIdentity) -> String {
    format!(
        "{principal_id}:{scope_id}:{}:{}:{}",
        identity.family.name(),
        identity.batch_id,
        identity.correction_round
    )
}

/// One Fact a batch writes.
#[derive(Clone, Debug)]
pub struct FactItem {
    pub item_id: String,
    pub entry: KnowledgeEntry,
    pub base: Option<u64>,
}

/// `n` Fact puts under one identity (`wp1-design.md` §10.2).
///
/// Every item is attempted; an item the journal cannot attribute is reported and never retried
/// automatically. Resume reads the journal row and, for a `prepared` row, the Fact itself.
pub async fn facts(
    port: &MindKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[FactItem],
) -> SpokeResult<BatchReceipt> {
    if identity.family != Family::Facts {
        return invalid(BATCH_IDENTITY_INVALID, "the identity names another family");
    }
    if items.is_empty() {
        return invalid(BATCH_EMPTY, "the batch declares no item");
    }
    // The journal identity is the authenticated scope's, never a caller argument: two principals
    // that choose one batch id never read each other's rows.
    let Some(principal_id) = mindcore_sqlite::bound_caller(scope) else {
        return not_authorized();
    };
    let principal_id = principal_id.to_owned();
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        ids.push(item.item_id.as_str());
    }
    match validate_items(ids) {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    // The submission guard is taken before any read of the tenant: a second call of one identity
    // must be refused before it touches storage, and the crash reentry path never holds a
    // connection across the guard.
    let _submission = match submit(submission_key(
        &principal_id,
        scope.scope_id.as_str(),
        identity,
    )) {
        SpokeResult::Ok(submission) => submission,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    #[cfg(test)]
    faults::park_if_armed(&format!("facts-park:{}", identity.batch_id));
    // The port's own selected authority and its live grant: the journal and every read-back run
    // on that authority, and the admission is read before any journal row or boundary call, so a
    // revoked grant never answers an old receipt and two roots with equal names cannot cross.
    let (authority, admitted_principal) = match port.batch_context(scope).await {
        SpokeResult::Ok(context) => context,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if admitted_principal != principal_id {
        return not_authorized();
    }
    let authority = authority.as_ref();
    let collection = {
        let mut lease = match authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return internal("mind storage is unavailable"),
        };
        match mindcore_sqlite::minds::registered_collection(&mut *lease, scope.scope_id.as_str())
            .await
        {
            SpokeResult::Ok(Some(collection)) => collection,
            SpokeResult::Ok(None) => return not_authorized(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
    let mut prepared = Vec::with_capacity(items.len());
    let mut declared = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let expected_version = item.base.map_or(1, |base| base + 1);
        let payload_digest = match as_stored_digest(&item.entry) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The operation digest names the target and the fence too: the same content under a
        // different base is a different operation and must conflict on replay, not resume.
        let operation_digest = match fact_operation_digest(
            &collection,
            item.entry.entry_id.as_str(),
            &item.entry,
            item.base,
        ) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let request_id = match identity.request_id(scope.scope_id.as_str(), item.item_id.as_str()) {
            SpokeResult::Ok(request_id) => request_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        declared.push(DeclaredItem {
            position,
            item_id: item.item_id.clone(),
            request_id,
            item_digest: operation_digest,
            skip: None,
        });
        prepared.push(fact_evidence(
            &collection,
            item.entry.entry_id.as_str(),
            item.base,
            expected_version,
            &payload_digest,
        ));
    }
    let list_digest = match declared_digest(identity, &declared) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match admit(
        &principal_id,
        scope.scope_id.as_str(),
        identity,
        JournalFamily::Facts,
        &declared,
        &prepared,
        &list_digest,
        &authority.connection,
    )
    .await
    {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let rows = match mindcore_sqlite::batch::read_batch(
        &authority.connection,
        &principal_id,
        scope.scope_id.as_str(),
        JournalFamily::Facts,
        identity.batch_id.as_str(),
        i64::from(identity.correction_round),
    )
    .await
    {
        SpokeResult::Ok(rows) => rows,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    #[cfg(test)]
    if faults::consume_fail(&format!("facts-pre:{}", identity.batch_id)) {
        return internal("the process stopped after J1");
    }
    let mut committed = Vec::with_capacity(items.len());
    let mut incomplete = Vec::new();
    for (position, item) in items.iter().enumerate() {
        let Some(row) = rows.get(position) else {
            return internal("the journal lost a declared item");
        };
        let key = ItemKey {
            principal_id: &principal_id,
            scope_id: scope.scope_id.as_str(),
            family: JournalFamily::Facts,
            batch_id: identity.batch_id.as_str(),
            correction_round: i64::from(identity.correction_round),
            position: position as i64,
        };
        let entry_id = item.entry.entry_id.as_str().to_owned();
        match row.state {
            ItemState::Settled => {
                let Some(revision) = evidence_revision(&row.evidence) else {
                    return internal("a settled journal row carries no revision");
                };
                committed.push(CommittedItem {
                    position,
                    item_id: item.item_id.clone(),
                    identity: CommittedIdentity::Fact {
                        collection: collection.clone(),
                        entry_id,
                        revision,
                    },
                });
                continue;
            }
            ItemState::Conflict | ItemState::Unconfirmed => {
                incomplete.push(RefusedItem {
                    position,
                    item_id: item.item_id.clone(),
                    code: None,
                    reason: row.state.name().to_owned(),
                    retry: Retry::Never,
                });
                continue;
            }
            ItemState::Prepared | ItemState::Refused => {}
        }
        if row.state == ItemState::Refused {
            match mindcore_sqlite::batch::settle_item(
                &authority.connection,
                &key,
                ItemState::Prepared,
                &prepared[position],
            )
            .await
            {
                SpokeResult::Ok(true) => {}
                SpokeResult::Ok(false) => return internal("the journal row moved under this call"),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        let expected_version = item.base.map_or(1, |base| base + 1);
        let payload_digest = prepared[position]
            .get("payload_digest")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match classify_fact(
            &authority.connection,
            &collection,
            &entry_id,
            item.base,
            expected_version,
            &payload_digest,
        )
        .await
        {
            SpokeResult::Ok(FactClassification::Settled(revision)) => {
                let mut evidence = prepared[position].clone();
                evidence.insert("revision".to_owned(), json!(revision));
                match settle(&authority.connection, &key, ItemState::Settled, &evidence).await {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                committed.push(CommittedItem {
                    position,
                    item_id: item.item_id.clone(),
                    identity: CommittedIdentity::Fact {
                        collection: collection.clone(),
                        entry_id: entry_id.clone(),
                        revision,
                    },
                });
            }
            SpokeResult::Ok(FactClassification::Conflict(observed)) => {
                let mut evidence = prepared[position].clone();
                evidence.insert("observed_revision".to_owned(), json!(observed));
                match settle(&authority.connection, &key, ItemState::Conflict, &evidence).await {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                incomplete.push(RefusedItem {
                    position,
                    item_id: item.item_id.clone(),
                    code: None,
                    reason: "conflict".to_owned(),
                    retry: Retry::Never,
                });
            }
            SpokeResult::Ok(FactClassification::Unconfirmed(observed)) => {
                let mut evidence = prepared[position].clone();
                evidence.insert(
                    "observed_revision".to_owned(),
                    observed.map_or(Value::Null, |revision| json!(revision)),
                );
                match settle(
                    &authority.connection,
                    &key,
                    ItemState::Unconfirmed,
                    &evidence,
                )
                .await
                {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                incomplete.push(RefusedItem {
                    position,
                    item_id: item.item_id.clone(),
                    code: None,
                    reason: "unconfirmed".to_owned(),
                    retry: Retry::Never,
                });
            }
            SpokeResult::Ok(FactClassification::NotWritten) => {
                match port
                    .put_scoped_knowledge_entry(scope, item.entry.clone(), item.base)
                    .await
                {
                    SpokeResult::Ok(stored) => {
                        #[cfg(test)]
                        if faults::consume_fail(&format!("facts-post:{}", identity.batch_id)) {
                            return internal("the process stopped after the Fact write");
                        }
                        let revision = stored.revision.unwrap_or(expected_version);
                        let mut evidence = prepared[position].clone();
                        evidence.insert("revision".to_owned(), json!(revision));
                        match settle(&authority.connection, &key, ItemState::Settled, &evidence)
                            .await
                        {
                            SpokeResult::Ok(()) => {}
                            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                        }
                        committed.push(CommittedItem {
                            position,
                            item_id: item.item_id.clone(),
                            identity: CommittedIdentity::Fact {
                                collection: collection.clone(),
                                entry_id,
                                revision,
                            },
                        });
                    }
                    SpokeResult::Reject(reject) => {
                        let mut evidence = prepared[position].clone();
                        evidence.insert(
                            "code".to_owned(),
                            Value::String(reject.code.as_str().to_owned()),
                        );
                        evidence.insert("reason".to_owned(), Value::String(reject.message.clone()));
                        match settle(&authority.connection, &key, ItemState::Refused, &evidence)
                            .await
                        {
                            SpokeResult::Ok(()) => {}
                            SpokeResult::Reject(error) => return SpokeResult::Reject(error),
                        }
                        incomplete.push(RefusedItem {
                            position,
                            item_id: item.item_id.clone(),
                            code: Some(reject.code.as_str().to_owned()),
                            reason: reject.message,
                            retry: Retry::Alone,
                        });
                    }
                }
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    BatchReceipt::derive(
        identity,
        Mode::Sequential,
        items.len(),
        list_digest,
        committed,
        incomplete,
        Vec::new(),
        GateAnswer::Decided,
    )
}

/// Test-only one-shot fault and park points, compiled out of every non-test build.
///
/// The crash-window fixtures stop the driver after J1 (before the boundary) or after the
/// boundary's write (before J2) and prove the next call resumes from the durable state. The
/// in-flight fixture parks one call after it takes the submission guard, then proves a second
/// call of the same identity is refused.
#[cfg(test)]
pub(crate) mod faults {
    use std::collections::BTreeSet;
    use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};

    #[derive(Default)]
    struct State {
        fail: BTreeSet<String>,
        armed: BTreeSet<String>,
        parked: BTreeSet<String>,
        released: BTreeSet<String>,
    }

    static STATE: LazyLock<(Mutex<State>, Condvar)> =
        LazyLock::new(|| (Mutex::new(State::default()), Condvar::new()));

    /// Never poisoned: a failed test must not abort every other gate in the process.
    fn guard() -> MutexGuard<'static, State> {
        STATE
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn wake() -> &'static Condvar {
        &STATE.1
    }

    /// Fail once at `key`.
    pub(crate) fn fail_once(key: &str) {
        guard().fail.insert(key.to_string());
        wake().notify_all();
    }

    /// Whether this call consumed the armed failure at `key`.
    pub(crate) fn consume_fail(key: &str) -> bool {
        let mut state = guard();
        let consumed = state.fail.remove(key);
        if consumed {
            drop(state);
            wake().notify_all();
        }
        consumed
    }

    /// Arm a park point; a call reaching it parks until [`release`].
    pub(crate) fn arm(key: &str) {
        guard().armed.insert(key.to_string());
        wake().notify_all();
    }

    pub(crate) fn park_if_armed(key: &str) {
        let mut state = guard();
        if !state.armed.contains(key) {
            return;
        }
        state.parked.insert(key.to_string());
        wake().notify_all();
        while !state.released.contains(key) {
            state = wake().wait(state).expect("batch gate");
        }
    }

    /// Whether a call is parked at this key right now.
    pub(crate) fn is_parked(key: &str) -> bool {
        guard().parked.contains(key)
    }

    pub(crate) fn release(key: &str) {
        guard().released.insert(key.to_string());
        wake().notify_all();
    }
}

/// One item as the drivers declare it to the journal.
struct DeclaredItem {
    position: usize,
    item_id: String,
    request_id: String,
    item_digest: String,
    skip: Option<String>,
}

fn declared_digest(identity: &BatchIdentity, declared: &[DeclaredItem]) -> SpokeResult<String> {
    let list: Vec<ListItem> = declared
        .iter()
        .map(|item| ListItem {
            position: item.position,
            item_id: item.item_id.clone(),
            digest: if item.skip.is_some() {
                None
            } else {
                Some(item.item_digest.clone())
            },
            skip: item.skip.clone(),
        })
        .collect();
    item_list_digest(identity.family, identity.correction_round, &list)
}

/// J1 for one batch: admit every declared non-skipped row, or resume an admitted batch.
///
/// A taken identity re-reads one row: an equal list digest is a resume, a different one is
/// `IDEMPOTENCY_CONFLICT` before any boundary call.
#[allow(clippy::too_many_arguments)]
async fn admit(
    principal_id: &str,
    scope_id: &str,
    identity: &BatchIdentity,
    family: JournalFamily,
    declared: &[DeclaredItem],
    prepared: &[Map<String, Value>],
    list_digest: &str,
    connection: &ConnectionHandle,
) -> SpokeResult<()> {
    let mut rows = Vec::with_capacity(declared.len());
    for item in declared {
        if item.skip.is_some() {
            continue;
        }
        let Some(evidence) = prepared.get(item.position) else {
            return internal("the journal evidence is missing for a declared item");
        };
        rows.push(mindcore_sqlite::batch::NewItem {
            principal_id,
            scope_id,
            family,
            batch_id: identity.batch_id.as_str(),
            correction_round: i64::from(identity.correction_round),
            position: item.position as i64,
            item_id: item.item_id.as_str(),
            request_id: item.request_id.as_str(),
            item_digest: item.item_digest.as_str(),
            list_digest,
            evidence,
        });
    }
    if rows.is_empty() {
        return SpokeResult::Ok(());
    }
    match mindcore_sqlite::batch::admit_batch(connection, &rows).await {
        SpokeResult::Ok(mindcore_sqlite::batch::Admit::Fresh) => SpokeResult::Ok(()),
        SpokeResult::Ok(mindcore_sqlite::batch::Admit::Existing(row)) => {
            if row.list_digest == list_digest && row.family == family {
                SpokeResult::Ok(())
            } else {
                idempotency_conflict()
            }
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

fn fact_evidence(
    collection: &str,
    entry_id: &str,
    base: Option<u64>,
    expected_version: u64,
    payload_digest: &str,
) -> Map<String, Value> {
    Map::from_iter([
        ("collection".to_owned(), json!(collection)),
        ("entry_id".to_owned(), json!(entry_id)),
        (
            "base".to_owned(),
            base.map_or(Value::Null, |base| json!(base)),
        ),
        ("expected_version".to_owned(), json!(expected_version)),
        ("payload_digest".to_owned(), json!(payload_digest)),
    ])
}

fn evidence_revision(evidence: &Map<String, Value>) -> Option<u64> {
    evidence.get("revision").and_then(Value::as_u64)
}

async fn settle(
    connection: &ConnectionHandle,
    key: &mindcore_sqlite::batch::ItemKey<'_>,
    state: ItemState,
    evidence: &Map<String, Value>,
) -> SpokeResult<()> {
    match mindcore_sqlite::batch::settle_item(connection, key, state, evidence).await {
        SpokeResult::Ok(true) => SpokeResult::Ok(()),
        SpokeResult::Ok(false) => internal("the journal row moved under this call"),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The three-way comparison of `wp1-design.md` §9.3.
enum FactClassification {
    NotWritten,
    Settled(u64),
    Conflict(u64),
    Unconfirmed(Option<u64>),
}

async fn classify_fact(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
    base: Option<u64>,
    expected_version: u64,
    payload_digest: &str,
) -> SpokeResult<FactClassification> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return internal("mind storage is unavailable"),
    };
    let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN").await {
        Ok(transaction) => transaction,
        Err(_) => return internal("mind storage is unavailable"),
    };
    let read = async {
        let stored =
            match mindcore_sqlite::batch::read_fact(&mut transaction, collection, entry_id).await {
                SpokeResult::Ok(stored) => stored,
                SpokeResult::Reject(reject) => return Err(reject),
            };
        let ancestor = match &stored {
            Some((revision, _)) if *revision != expected_version => {
                match mindcore_sqlite::batch::read_fact_ancestor(
                    &mut transaction,
                    collection,
                    entry_id,
                    expected_version,
                )
                .await
                {
                    SpokeResult::Ok(ancestor) => ancestor,
                    SpokeResult::Reject(reject) => return Err(reject),
                }
            }
            _ => None,
        };
        Ok((stored, ancestor))
    }
    .await;
    let (stored, ancestor) = match read {
        Ok(read) => read,
        Err(reject) => {
            let _ = transaction.rollback().await;
            return SpokeResult::Reject(reject);
        }
    };
    if let Err(error) = transaction.commit().await {
        return internal(format!("the Fact read could not commit: {error}"));
    }
    let Some((revision, payload)) = stored else {
        return SpokeResult::Ok(FactClassification::NotWritten);
    };
    let observed = Some(revision);
    if revision == expected_version {
        return match stored_digest(&payload) {
            SpokeResult::Ok(digest) if digest == payload_digest => {
                SpokeResult::Ok(FactClassification::Settled(expected_version))
            }
            SpokeResult::Ok(_) => SpokeResult::Ok(FactClassification::Conflict(revision)),
            SpokeResult::Reject(_) => {
                SpokeResult::Ok(FactClassification::Unconfirmed(Some(revision)))
            }
        };
    }
    // An update whose base is still the live revision has not been applied: submit it, never
    // report an unattributable later revision for a write that simply has not happened yet.
    if base == Some(revision) {
        return SpokeResult::Ok(FactClassification::NotWritten);
    }
    if revision < expected_version {
        return SpokeResult::Ok(FactClassification::Unconfirmed(Some(revision)));
    }
    match ancestor {
        Some(payload) => match stored_digest(&payload) {
            SpokeResult::Ok(digest) if digest == payload_digest => {
                SpokeResult::Ok(FactClassification::Settled(expected_version))
            }
            SpokeResult::Ok(_) => SpokeResult::Ok(FactClassification::Conflict(revision)),
            SpokeResult::Reject(_) => {
                SpokeResult::Ok(FactClassification::Unconfirmed(Some(revision)))
            }
        },
        None => SpokeResult::Ok(FactClassification::Unconfirmed(observed)),
    }
}

/// The digest of one stored payload, normalized to the shape the writer submitted.
fn stored_digest(payload: &str) -> SpokeResult<String> {
    let entry: KnowledgeEntry = match serde_json::from_str(payload) {
        Ok(entry) => entry,
        Err(error) => return internal(format!("a stored entry is unreadable: {error}")),
    };
    as_stored_digest(&entry)
}

/// The digest of an entry as the boundary stores it: `revision` and `created_at` removed and a
/// carrier's `modules.cognition.records` empty, so the submitted entry and the stored payload
/// digest to one value (`wp1-design.md` §9.3).
fn as_stored_digest(entry: &KnowledgeEntry) -> SpokeResult<String> {
    let value = match as_stored_value(entry) {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    digest(&value)
}

/// The operation digest of one Fact: its target, its fence and its normalized content.
fn fact_operation_digest(
    collection: &str,
    entry_id: &str,
    entry: &KnowledgeEntry,
    base: Option<u64>,
) -> SpokeResult<String> {
    let stored = match as_stored_value(entry) {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    digest(&json!({
        "collection": collection,
        "entry_id": entry_id,
        "entry": stored,
        "base": base,
    }))
}

/// An entry as the boundary stores it: `revision` and `created_at` removed and a carrier's
/// `modules.cognition.records` empty.
fn as_stored_value(entry: &KnowledgeEntry) -> SpokeResult<Value> {
    let mut value = match serde_json::to_value(entry) {
        Ok(value) => value,
        Err(error) => return internal(format!("the entry could not be encoded: {error}")),
    };
    if let Some(object) = value.as_object_mut() {
        object.remove("revision");
        object.remove("created_at");
        if let Some(modules) = object.get_mut("modules").and_then(Value::as_object_mut) {
            if let Some(cognition) = modules.get_mut("cognition").and_then(Value::as_object_mut) {
                cognition.insert("records".to_owned(), Value::Array(Vec::new()));
            }
        }
    }
    SpokeResult::Ok(value)
}

fn idempotency_conflict<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::IdempotencyConflict,
        message: "this batch identity already holds different bytes".to_owned(),
        details: Some(Map::from_iter([(
            "reason".to_string(),
            Value::String(REQUEST_DIGEST_MISMATCH.to_owned()),
        )])),
    })
}

fn not_authorized<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "the caller is not admitted to this Mind".to_owned(),
        details: None,
    })
}

fn internal<T>(message: impl Into<String>) -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: message.into(),
        details: None,
    })
}

/// One document a batch writes.
#[derive(Clone, Debug)]
pub struct DocumentItem<'a> {
    pub item_id: String,
    pub entry: KnowledgeEntry,
    /// `document_ref.collection`, or `None` for the Mind's registered collection.
    pub collection: Option<&'a str>,
    /// The version the writer read; `None` for a create.
    pub base: Option<u64>,
    /// The document bytes; `None` is a tombstone (a delete).
    pub bytes: Option<Vec<u8>>,
}

/// The display path an item declares, refused before the declaration row exists: the gate's own
/// path check runs only after that row would be durable.
fn validate_item_path(entry: &KnowledgeEntry) -> SpokeResult<()> {
    match crate::spoke::entry::split::path_anchor(entry) {
        SpokeResult::Ok(_) => SpokeResult::Ok(()),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// One batch document write: one gate request, one decision point, per-target outcomes.
///
/// The batch identity's declaration is bound before the decision point — the same record the
/// sequential fallback binds — so one identity names one declared operation whichever mechanism
/// runs it, and a run under a list another mechanism already declared conflicts and writes nothing.
///
/// A refusal before the decision point publishes nothing and is answered as the gate answered it;
/// only `Committed`, `Incomplete`, `InFlight` and the gate's `WRITE_UNSETTLED` build a receipt
/// (`wp1-design.md` §10.1).
pub async fn documents(
    port: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[DocumentItem<'_>],
    dependencies: Option<&Value>,
) -> SpokeResult<BatchReceipt> {
    match documents_with_request_digest(port, scope, identity, items, dependencies).await {
        SpokeResult::Ok((receipt, _)) => SpokeResult::Ok(receipt),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// One document batch's computed declaration: the digests the identity binds and the gate
/// publishes under. It owns no borrow of the items, so a caller can compare a retained digest and
/// then hand the very same declaration to the gate without encoding the list twice.
pub struct DeclaredDocumentBatch {
    list_digest: String,
    request_digest: String,
}

impl DeclaredDocumentBatch {
    /// The operation digest this batch binds, which the gate's declaration records.
    #[must_use]
    pub fn request_digest(&self) -> &str {
        &self.request_digest
    }
}

/// Compute — validate, encode and fold — a document batch's declaration without declaring or
/// publishing anything. It is exactly the work [`documents_with_request_digest`] does before its
/// decision point, so a caller that must compare a retained identity's digest encodes the list
/// once and reuses the result at the gate.
pub fn declare_document_batch(
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[DocumentItem<'_>],
    dependencies: Option<&Value>,
) -> SpokeResult<DeclaredDocumentBatch> {
    if identity.family != Family::Documents {
        return invalid(BATCH_IDENTITY_INVALID, "the identity names another family");
    }
    if items.is_empty() {
        return invalid(BATCH_EMPTY, "the batch declares no item");
    }
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        ids.push(item.item_id.as_str());
    }
    match validate_items(ids) {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    // One gate decision covers the whole list, so a malformed item refuses the batch before the
    // declaration rather than letting the gate write it as a document.
    for item in items {
        if item.entry.entry_type != crate::spoke::entry::split::DOCUMENT_TYPE {
            return invalid(
                DOCUMENT_ITEM_INVALID,
                "a document batch item must be a document entry (entry_type `spec`)",
            );
        }
        if matches!(item.bytes.as_deref(), Some(bytes) if bytes.is_empty()) {
            return invalid(
                EMPTY_DOCUMENT,
                "empty document bytes are not content; omit the bytes to delete",
            );
        }
        if let SpokeResult::Reject(reject) = validate_item_path(&item.entry) {
            return SpokeResult::Reject(reject);
        }
    }
    let mut declared = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let digest = match document_digest(item) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let request_id = match identity.request_id(scope.scope_id.as_str(), item.item_id.as_str()) {
            SpokeResult::Ok(request_id) => request_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        declared.push(DeclaredItem {
            position,
            item_id: item.item_id.clone(),
            request_id,
            item_digest: digest,
            skip: None,
        });
    }
    let list_digest = match declared_digest(identity, &declared) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // The gate's identity covers the declared dependencies too: the same targets under a
    // different fence are a different write and must conflict instead of answering the old
    // receipt. The item digests above are folded as they are, so no item payload is encoded twice.
    let request_digest = match declared_request_digest(identity, &declared, dependencies) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    SpokeResult::Ok(DeclaredDocumentBatch {
        list_digest,
        request_digest,
    })
}

/// [`documents`], carrying the gate request digest the declaration actually bound.
///
/// A caller that must name the operation digest its receipt was written under — the source-import
/// facade does — reads it from here instead of folding the item payload a second time. Both answer
/// the same receipt for the same inputs.
pub async fn documents_with_request_digest(
    port: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[DocumentItem<'_>],
    dependencies: Option<&Value>,
) -> SpokeResult<(BatchReceipt, String)> {
    match documents_with_admission(port, scope, identity, items, dependencies).await {
        SpokeResult::Ok((receipt, request_digest, _)) => SpokeResult::Ok((receipt, request_digest)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// [`documents_with_request_digest`] carrying the gate's own admission verdict: `true` exactly
/// when a terminal receipt already stood for this request when the call arrived, so this call
/// replayed it instead of publishing. The flag comes from the gate's settlement and is never
/// inferred from the declaration, a row count or a repair signal.
pub async fn documents_with_admission(
    port: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[DocumentItem<'_>],
    dependencies: Option<&Value>,
) -> SpokeResult<(BatchReceipt, String, bool)> {
    let declared = match declare_document_batch(scope, identity, items, dependencies) {
        SpokeResult::Ok(declared) => declared,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    documents_with_declared_batch(port, scope, identity, items, dependencies, declared).await
}

/// [`documents_with_request_digest`] over a declaration already computed by
/// [`declare_document_batch`]: the same gate and the same receipt, with the items encoded and
/// hashed once.
///
/// Crate-private on purpose: it accepts the items and their declaration as separate arguments, so
/// a caller outside this crate could pair a declaration with items it did not describe. External
/// callers take [`documents_with_request_digest`], which derives the declaration from the items it
/// runs.
pub(crate) async fn documents_with_declared_batch(
    port: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[DocumentItem<'_>],
    dependencies: Option<&Value>,
    declared: DeclaredDocumentBatch,
) -> SpokeResult<(BatchReceipt, String, bool)> {
    let DeclaredDocumentBatch {
        list_digest,
        request_digest,
    } = declared;
    let targets: Vec<crate::spoke::entry::split::DocumentTarget<'_>> = items
        .iter()
        .map(|item| crate::spoke::entry::split::DocumentTarget {
            entry: &item.entry,
            collection: item.collection,
            expected_base: item.base,
            bytes: item.bytes.as_deref(),
        })
        .collect();
    // One execution per identity at a time (`wp1-design.md` §9.6): the guard spans this whole
    // call — declaration, admission, settlement — so the sequence can never decide on an identity
    // whose gate invocation is between its declaration and its admission, and a released intent
    // cannot be re-admitted while a transfer owns the identity.
    let _execution = match document_guard_key(port, scope, identity).await {
        SpokeResult::Ok(key) => match submit(key) {
            // A competing invocation of this identity is refused here, not silently proceeded
            // past: the guard is what keeps one identity on one mechanism at a time.
            SpokeResult::Ok(submission) => submission,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        },
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // The declaration is bound before the decision point, exactly as the fallback binds it before
    // its first item: one batch identity names one declared operation whichever mechanism runs
    // it, so a gate run under a list the fallback already declared — or the reverse — conflicts
    // and writes nothing.
    match port
        .declare_documents(
            scope,
            identity,
            &request_digest,
            mindcore_sqlite::batch::GATE_MECHANISM,
        )
        .await
    {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let request_id = match identity.request_id(scope.scope_id.as_str(), "") {
        SpokeResult::Ok(request_id) => request_id,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let (receipt, replayed) = match port
        .publish_documents(scope, &request_id, &request_digest, &targets, dependencies)
        .await
    {
        SpokeResult::Ok(bound) => bound,
        SpokeResult::Reject(reject)
            if reject.code == SpokeRejectCode::RevisionConflict
                && reject
                    .details
                    .as_ref()
                    .and_then(|details| details.get("reason"))
                    .and_then(Value::as_str)
                    == Some(crate::spoke::entry::gate::WRITE_UNSETTLED) =>
        {
            return bound(
                BatchReceipt::derive(
                    identity,
                    Mode::Gate,
                    items.len(),
                    list_digest,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    GateAnswer::Unknown,
                ),
                &request_digest,
                false,
            );
        }
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let outcomes = match receipt {
        crate::spoke::entry::receipt::Receipt::Committed(outcomes)
        | crate::spoke::entry::receipt::Receipt::Incomplete(outcomes) => outcomes,
        crate::spoke::entry::receipt::Receipt::InFlight => {
            return bound(
                BatchReceipt::derive(
                    identity,
                    Mode::Gate,
                    items.len(),
                    list_digest,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    GateAnswer::InFlight,
                ),
                &request_digest,
                false,
            )
        }
        crate::spoke::entry::receipt::Receipt::Unknown => {
            return bound(
                BatchReceipt::derive(
                    identity,
                    Mode::Gate,
                    items.len(),
                    list_digest,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    GateAnswer::Unknown,
                ),
                &request_digest,
                false,
            )
        }
    };
    let mut committed = Vec::with_capacity(outcomes.len());
    let mut incomplete = Vec::new();
    for (position, outcome) in outcomes.iter().enumerate() {
        let Some(item) = items.get(position) else {
            return internal("the gate answered a target this batch did not declare");
        };
        if outcome.published {
            let Some(version) = outcome.version else {
                return internal("a published outcome names no version");
            };
            let Some(commit) = outcome.commit.clone() else {
                return internal("a published outcome names no commit");
            };
            committed.push(CommittedItem {
                position,
                item_id: item.item_id.clone(),
                identity: CommittedIdentity::Document {
                    collection: outcome.collection.clone(),
                    entry_id: outcome.entry_id.clone(),
                    version,
                    commit,
                },
            });
        } else {
            incomplete.push(RefusedItem {
                position,
                item_id: item.item_id.clone(),
                code: None,
                reason: outcome
                    .reason
                    .clone()
                    .unwrap_or_else(|| "unpublished".to_owned()),
                retry: Retry::Alone,
            });
        }
    }
    bound(
        BatchReceipt::derive(
            identity,
            Mode::Gate,
            items.len(),
            list_digest,
            committed,
            incomplete,
            Vec::new(),
            GateAnswer::Decided,
        ),
        &request_digest,
        replayed,
    )
}

/// One derived receipt with the request digest its declaration bound and the gate's replay flag.
fn bound(
    receipt: SpokeResult<BatchReceipt>,
    request_digest: &str,
    replayed: bool,
) -> SpokeResult<(BatchReceipt, String, bool)> {
    match receipt {
        SpokeResult::Ok(receipt) => SpokeResult::Ok((receipt, request_digest.to_owned(), replayed)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The same digest over a list already declared: the item digests the batch computed once are
/// reused instead of re-encoding every item's payload.
fn declared_request_digest(
    identity: &BatchIdentity,
    declared: &[DeclaredItem],
    dependencies: Option<&Value>,
) -> SpokeResult<String> {
    let items: Vec<Value> = declared
        .iter()
        .map(|item| {
            json!({
                "position": item.position,
                "item_id": item.item_id,
                // The request digest never carries a skip reason: a document batch declares no
                // skipped item, and the wire form stays `null` either way.
                "digest": item.item_digest,
                "skip": Value::Null,
            })
        })
        .collect();
    digest(&json!({
        "family": identity.family,
        "correction_round": identity.correction_round,
        "items": items,
        "dependencies": dependencies,
    }))
}

/// A minimal `std::io::Write` that feeds every written byte into a [`Digest`], so
/// `serde_jcs::to_writer` streams canonical bytes straight into the hasher. sha2 0.11's digest 0.11 no longer
/// implements `std::io::Write` for hashers, so this adapter carries the hasher through
/// [`canonical_into`].
struct DigestWriter<'a, D>(&'a mut D);

impl<D: Digest> std::io::Write for DigestWriter<'_, D> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// One document's operation digest: what the boundary is asked to write, without the caller's
/// host namespace (`wp1-design.md` §5.2).
///
/// The digest is SHA-256 over the same JCS canonical bytes [`jcs_sha256_hex`] would produce for
/// `{"base":…,"bytes":…,"collection":…,"entry":…}`, written straight into the hasher: the bytes
/// payload is emitted as decimal numbers one at a time instead of being expanded into a
/// `serde_json` number per payload byte. JCS orders these keys `base`, `bytes`, `collection`,
/// `entry`, and each non-payload member is canonicalized from its own small value.
fn document_digest(item: &DocumentItem<'_>) -> SpokeResult<String> {
    let mut entry = match serde_json::to_value(&item.entry) {
        Ok(entry) => entry,
        Err(error) => return internal(format!("the entry could not be encoded: {error}")),
    };
    if let Some(extensions) = entry.get_mut("extensions").and_then(Value::as_object_mut) {
        extensions.remove("mindcore");
    }
    let mut hasher = Sha256::new();
    hasher.update(br#"{"base":"#);
    if let SpokeResult::Reject(reject) =
        canonical_into(DigestWriter(&mut hasher), &json!(item.base))
    {
        return SpokeResult::Reject(reject);
    }
    hasher.update(br#","bytes":"#);
    match item.bytes.as_deref() {
        None => hasher.update(b"null"),
        Some(bytes) => {
            hasher.update(b"[");
            let mut scratch = [0u8; 3];
            for (index, byte) in bytes.iter().enumerate() {
                if index != 0 {
                    hasher.update(b",");
                }
                // Every `u8` is inside JCS's safe integer range, so this is exactly the spelling
                // `serde_jcs` emits for the same number: decimal, no leading zero, no exponent.
                let written = decimal_into(*byte, &mut scratch);
                hasher.update(&scratch[..written]);
            }
            hasher.update(b"]");
        }
    }
    hasher.update(br#","collection":"#);
    if let SpokeResult::Reject(reject) =
        canonical_into(DigestWriter(&mut hasher), &json!(item.collection))
    {
        return SpokeResult::Reject(reject);
    }
    hasher.update(br#","entry":"#);
    if let SpokeResult::Reject(reject) = canonical_into(DigestWriter(&mut hasher), &entry) {
        return SpokeResult::Reject(reject);
    }
    hasher.update(b"}");
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    SpokeResult::Ok(out)
}

/// Write `value`'s RFC 8785 canonical bytes into `writer`, the same bytes [`jcs_sha256_hex`]
/// hashes. Only the small envelope members come through here; the payload does not.
fn canonical_into<W: std::io::Write>(writer: W, value: &Value) -> SpokeResult<()> {
    match serde_jcs::to_writer(writer, value) {
        Ok(()) => SpokeResult::Ok(()),
        // The old representation answered a canonicalization failure the same way, so a value the
        // hasher cannot canonicalize is still this caller's invalid input, not an internal error.
        Err(_) => invalid(BATCH_IDENTITY_INVALID, "the value is not canonicalizable"),
    }
}

/// One payload byte as canonical decimal, filled into `scratch`; returns the length written.
fn decimal_into(byte: u8, scratch: &mut [u8; 3]) -> usize {
    if byte < 10 {
        scratch[0] = b'0' + byte;
        return 1;
    }
    if byte < 100 {
        scratch[0] = b'0' + byte / 10;
        scratch[1] = b'0' + byte % 10;
        return 2;
    }
    scratch[0] = b'0' + byte / 100;
    scratch[1] = b'0' + (byte / 10) % 10;
    scratch[2] = b'0' + byte % 10;
    3
}

/// The declared `item_list_digest` of a document batch: the one declared pipeline (`wp1-design.md`
/// §5.1) over the item list as a producer holds it.
///
/// The gate run publishes this digest as its receipt's `item_list_digest`, so a producer that hashes
/// its declared list with this function and a batch that writes the same list agree on the list's
/// identity — the condition `tooling/eval` may switch its loader on (BPD:130). It is **not** the
/// gate request digest: that one names the operation, so it also covers the declared dependencies
/// fence and is computed separately ([`documents`]). Pure: no admission, no write, no clock, and the
/// same list answers the same digest on every replay.
pub fn documents_declared_digest(
    identity: &BatchIdentity,
    items: &[DocumentItem<'_>],
) -> SpokeResult<String> {
    if identity.family != Family::Documents {
        return invalid(BATCH_IDENTITY_INVALID, "the identity names another family");
    }
    let mut list = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let item_digest = match document_digest(item) {
            SpokeResult::Ok(item_digest) => item_digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        list.push(ListItem {
            position,
            item_id: item.item_id.clone(),
            digest: Some(item_digest),
            skip: None,
        });
    }
    item_list_digest(identity.family, identity.correction_round, &list)
}

/// The peer batch carrier contract the S9 extension phase consumes
/// (`2026-11-27-spoke-knowledge-protocol-gaps.md`).
///
/// A carrier carries the request bytes the in-process entry points build — one [`BatchIdentity`],
/// the declared item ids with their derived request ids ([`BatchIdentity::request_id`]) and the
/// declared `item_list_digest` ([`documents_declared_digest`]) — and answers the [`BatchReceipt`]
/// wire shape, never a receipt of its own. S9 declares this name in the manifest's
/// `extensions.mindcore.features[]`; a peer that reads no `batch` feature takes
/// [`documents_fallback`] for documents and the single-item face for the other three families, and
/// never assumes the capability. The versioned declaration object is the carrier's to define; this
/// side owns only the name, the bytes and the answer.
pub const BATCH_FEATURE: &str = "batch";

/// `details.reason` when a batch identity is submitted to the mechanism that does not own its
/// declaration: the identity runs where it was first bound, and the caller resumes there or
/// corrects under a new identity. The admission path answers the same value from the declaration
/// record.
pub const BATCH_MECHANISM_MISMATCH: &str = mindcore_sqlite::batch::BATCH_MECHANISM_MISMATCH;

/// `details.reason` of a document item that is not a document entry label.
pub const DOCUMENT_ITEM_INVALID: &str = "DOCUMENT_ITEM_INVALID";

/// `details.reason` of a document item whose bytes are present but empty: only omitted bytes
/// are a delete, on both mechanisms.
pub const EMPTY_DOCUMENT: &str = "EMPTY_DOCUMENT";

/// The capability a sequence cannot honour: all-or-nothing publication (`require_atomic`).
pub const ATOMIC_CAPABILITY: &str = "knowledge.publish.atomic";

/// The capability a sequence cannot honour: one decision point with a total pre-decision refusal.
pub const BATCH_CAPABILITY: &str = "knowledge.publish.batch";

/// What a caller requires of the batch it is asking the fallback to run.
///
/// The degrade is explicit, so the requirement is part of the request rather than assumed: a
/// sequence can honour [`BatchRequirement::PerItem`] alone, and the two strict classes are refused
/// with the capability they need instead of being run under weaker semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchRequirement {
    /// Each item stands alone; the per-item outcomes are the whole answer.
    PerItem,
    /// Every item publishes or none does — the batch path's `require_atomic`.
    Atomic,
    /// Nothing publishes unless every item validates — the gate run's total pre-decision refusal.
    TotalRefusal,
}

impl BatchRequirement {
    /// The capability this requirement needs and a sequence does not have.
    fn missing_capability(self) -> Option<&'static str> {
        match self {
            Self::PerItem => None,
            Self::Atomic => Some(ATOMIC_CAPABILITY),
            Self::TotalRefusal => Some(BATCH_CAPABILITY),
        }
    }
}

/// The explicit sequential fallback for a document batch (`mode: sequential`).
///
/// This is the `Batch` degrade: the entry point a caller takes **itself** when the batch
/// capability is unavailable — a surface with no batch operation, a peer before the carriers, a
/// provider that answers `CapabilityUnavailable`. No batch entry point constructs this call on a
/// caller's behalf, so a strict request stays on the path that can honour it.
///
/// [`BatchRequirement`] is where that strictness is preserved instead of dropped: a batch run's
/// total pre-decision refusal and an all-or-nothing publication both need the one decision point a
/// sequence does not have, so they are refused here — before any item is written — with the
/// capability they name. Only [`BatchRequirement::PerItem`] runs.
///
/// Equivalence with the gate run is claimed only inside a matched outcome domain and matched
/// publication preconditions. A pre-decision refusal is outside it: the gate run refuses the whole
/// list and publishes nothing, while the sequence refuses the offending item alone. So is a list
/// whose items are not independent: the declared `dependencies` fence travels with every item, so
/// an item written before another item's write moves a fenced version answers preconditions the
/// decision point did not have.
///
/// The complete declaration is bound before the first item is written, in the same record the gate
/// run binds before its decision point: a replay of the same declaration answers, and
/// `IDEMPOTENCY_CONFLICT` answers any other, so one identity never names two lists and a reused
/// identity writes nothing — including against a gate intent an upgraded store already carries,
/// which the record is coordinated with. The record fixes identity to declaration and to its
/// running mechanism: an identity another mechanism bound answers `BATCH_MECHANISM_MISMATCH`, so a
/// set is never run twice over. It is not a resume authority, and no receipt crosses mechanisms: a
/// set started on one mechanism keeps that mechanism's own per-item and batch records.
///
/// Each item is one ordinary single put through the same gate, under the item's own derived
/// request id ([`BatchIdentity::request_id`]) — the same identity the single-item retry of
/// [`Retry::Alone`](crate::spoke::entry::batch::Retry::Alone) uses, so the two paths are interchangeable
/// and a replay of the fallback never rewrites a committed item. The per-item answers aggregate
/// into one `BatchReceipt` with `Mode::Sequential`. A sequence has no decided-but-unsettled batch:
/// a target another writer holds answers the single put's own refusal with the store's reason,
/// retryable alone, and the receipt never answers `in_flight` or `unknown`.
pub async fn documents_fallback(
    split: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[DocumentItem<'_>],
    dependencies: Option<&Value>,
    requirement: BatchRequirement,
) -> SpokeResult<BatchReceipt> {
    if identity.family != Family::Documents {
        return invalid(BATCH_IDENTITY_INVALID, "the identity names another family");
    }
    if items.is_empty() {
        return invalid(BATCH_EMPTY, "the batch declares no item");
    }
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        ids.push(item.item_id.as_str());
    }
    match validate_items(ids) {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    if let Some(capability) = requirement.missing_capability() {
        return SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::CapabilityPortMissing,
            message: format!(
                "a sequence cannot honour {capability}; run the batch path or drop the requirement"
            ),
            details: Some(Map::from_iter([(
                "reason".to_owned(),
                Value::String(capability.to_owned()),
            )])),
        });
    }
    let mut declared = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let item_digest = match document_digest(item) {
            SpokeResult::Ok(item_digest) => item_digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let request_id = match identity.request_id(scope.scope_id.as_str(), item.item_id.as_str()) {
            SpokeResult::Ok(request_id) => request_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        declared.push(DeclaredItem {
            position,
            item_id: item.item_id.clone(),
            request_id,
            item_digest,
            skip: None,
        });
    }
    let list_digest = match declared_digest(identity, &declared) {
        SpokeResult::Ok(list_digest) => list_digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // The declaration is bound before the first item: a reused identity under another list or
    // fence is a conflict that writes nothing, never a second batch that happens to overlap.
    let request_digest = match declared_request_digest(identity, &declared, dependencies) {
        SpokeResult::Ok(request_digest) => request_digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // The same whole-call execution guard the gate run holds: one identity, one mechanism, one
    // invocation at a time.
    let _execution = match document_guard_key(split, scope, identity).await {
        SpokeResult::Ok(key) => match submit(key) {
            // A competing invocation of this identity is refused here, not silently proceeded
            // past: the guard is what keeps one identity on one mechanism at a time.
            SpokeResult::Ok(submission) => submission,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        },
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match split
        .declare_documents(
            scope,
            identity,
            &request_digest,
            mindcore_sqlite::batch::SEQUENCE_MECHANISM,
        )
        .await
    {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let mut committed = Vec::with_capacity(items.len());
    let mut incomplete = Vec::new();
    for (item, declared) in items.iter().zip(&declared) {
        let position = declared.position;
        // The generic split put would route any non-document entry to the legacy store and
        // commit a row this receipt cannot attribute; refuse that item alone and keep walking.
        if item.entry.entry_type != crate::spoke::entry::split::DOCUMENT_TYPE {
            incomplete.push(RefusedItem {
                position,
                item_id: item.item_id.clone(),
                code: Some(SpokeRejectCode::InvalidInput.as_str().to_owned()),
                reason: DOCUMENT_ITEM_INVALID.to_owned(),
                retry: Retry::Never,
            });
            continue;
        }
        // Only omitted bytes are a delete; present-but-empty content is refused on both
        // mechanisms so identical bytes cannot delete under one and be retained under the other.
        if matches!(item.bytes.as_deref(), Some(bytes) if bytes.is_empty()) {
            incomplete.push(RefusedItem {
                position,
                item_id: item.item_id.clone(),
                code: Some(SpokeRejectCode::InvalidInput.as_str().to_owned()),
                reason: EMPTY_DOCUMENT.to_owned(),
                retry: Retry::Never,
            });
            continue;
        }
        let answered = match document(split, scope, item, &declared.request_id, dependencies).await
        {
            SpokeResult::Ok(answered) => answered,
            SpokeResult::Reject(reject) => {
                incomplete.push(RefusedItem {
                    position,
                    item_id: item.item_id.clone(),
                    code: Some(reject.code.as_str().to_owned()),
                    reason: reject.message,
                    retry: Retry::Alone,
                });
                continue;
            }
        };
        match fallback_outcome(position, item, &answered) {
            SpokeResult::Ok(FallbackSlot::Committed(committed_item)) => {
                committed.push(committed_item)
            }
            SpokeResult::Ok(FallbackSlot::Refused(refused)) => incomplete.push(refused),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    BatchReceipt::derive(
        identity,
        Mode::Sequential,
        items.len(),
        list_digest,
        committed,
        incomplete,
        Vec::new(),
        GateAnswer::Decided,
    )
}

/// One document through the split's single-put gate, shaped exactly as the sequential fallback
/// shapes it: the caller's own request id, its bytes and its fence in the host namespace.
///
/// This is the one writer behind both a batch item and a facade's single document write, so a
/// document reaches the gate the same way whichever surface declared it. The caller's live grant
/// is not read here: the face that composes this call reads it first, as `MindKnowledgePort::
/// batch_context` does for a batch.
pub async fn document(
    split: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    item: &DocumentItem<'_>,
    request_id: &str,
    dependencies: Option<&Value>,
) -> SpokeResult<KnowledgeEntry> {
    match document_with_replay(split, scope, item, request_id, dependencies).await {
        SpokeResult::Ok((entry, _)) => SpokeResult::Ok(entry),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// [`document`] carrying whether this call replayed a persisted receipt instead of writing.
pub async fn document_with_replay(
    split: &crate::spoke::entry::split::SplitKnowledgePort,
    scope: &Scope,
    item: &DocumentItem<'_>,
    request_id: &str,
    dependencies: Option<&Value>,
) -> SpokeResult<(KnowledgeEntry, bool)> {
    let wire = match wire_put_entry(item, request_id, dependencies) {
        SpokeResult::Ok(wire) => wire,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    split.put_document(scope, wire, item.base).await
}

/// One item as the single-put wire shape carries it: the entry with its intent members set under
/// the host namespace — the batch's own derived request id, the qualified target when the item
/// names one, the document bytes and the declared dependency fence.
///
/// The namespace is rebuilt from the typed item, never inherited: any member the caller's entry
/// happens to carry (a stale `document`, a stale `document_ref`, another fence, an old receipt) is
/// dropped first. Otherwise a tombstone declared by `bytes: None` would publish bytes the caller
/// never declared, and the receipt would describe a different operation than the one executed —
/// the declared digest excludes this namespace, so nothing else would catch it.
///
/// The bytes travel as the wire's string member, so a non-UTF-8 item is refused alone — the gate
/// itself never sees it.
fn wire_put_entry(
    item: &DocumentItem<'_>,
    request_id: &str,
    dependencies: Option<&Value>,
) -> SpokeResult<KnowledgeEntry> {
    let document = match item.bytes.as_deref() {
        Some(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => Some(text.to_owned()),
            Err(_) => {
                return SpokeResult::Reject(SpokeReject {
                    code: SpokeRejectCode::InvalidInput,
                    message: "the document bytes are not UTF-8 text".to_owned(),
                    details: None,
                });
            }
        },
        // Omission is the tombstone, exactly as a served put without the member is.
        None => None,
    };
    let mut entry = item.entry.clone();
    entry
        .extensions
        .remove(&crate::spoke::entry::split::host_key());
    let namespace = entry
        .extensions
        .entry(crate::spoke::entry::split::host_key())
        .or_default();
    namespace.insert(
        crate::spoke::entry::split::REQUEST_ID_MEMBER.to_owned(),
        Value::String(request_id.to_owned()),
    );
    if let Some(collection) = item.collection {
        namespace.insert(
            crate::spoke::entry::split::DOCUMENT_REF_MEMBER.to_owned(),
            json!({
                "collection": collection,
                "entry_id": entry.entry_id,
            }),
        );
    }
    if let Some(document) = document {
        namespace.insert(
            crate::spoke::entry::split::DOCUMENT_MEMBER.to_owned(),
            Value::String(document),
        );
    }
    if let Some(dependencies) = dependencies {
        namespace.insert(
            crate::spoke::entry::split::DEPENDENCIES_MEMBER.to_owned(),
            dependencies.clone(),
        );
    }
    SpokeResult::Ok(entry)
}

/// Project one single-put answer onto the item's receipt slot.
///
/// A publish that names no identity is the gate's own fault, answered as `internal`; every
/// per-item outcome — committed or refused — is a normal slot.
enum FallbackSlot {
    Committed(CommittedItem),
    Refused(RefusedItem),
}

fn fallback_outcome(
    position: usize,
    item: &DocumentItem<'_>,
    answered: &KnowledgeEntry,
) -> SpokeResult<FallbackSlot> {
    let refused = |reason: String| {
        FallbackSlot::Refused(RefusedItem {
            position,
            item_id: item.item_id.clone(),
            code: None,
            reason,
            retry: Retry::Alone,
        })
    };
    let Some(member) = answered
        .extensions
        .get(&crate::spoke::entry::split::host_key())
        .and_then(|namespace| namespace.get(crate::spoke::entry::split::RECEIPT_MEMBER))
    else {
        return internal("a single put answered without its write receipt");
    };
    let state = member
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let outcome = member
        .get("outcomes")
        .and_then(Value::as_array)
        .and_then(|outcomes| outcomes.first());
    let published = outcome
        .and_then(|outcome| outcome.get("published"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if published {
        let version = outcome
            .and_then(|outcome| outcome.get("version"))
            .and_then(Value::as_u64);
        let commit = outcome
            .and_then(|outcome| outcome.get("commit"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let collection = outcome
            .and_then(|outcome| outcome.get("collection"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let entry_id = outcome
            .and_then(|outcome| outcome.get("entry_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        match (collection, entry_id, version, commit) {
            (Some(collection), Some(entry_id), Some(version), Some(commit)) => {
                return SpokeResult::Ok(FallbackSlot::Committed(CommittedItem {
                    position,
                    item_id: item.item_id.clone(),
                    identity: CommittedIdentity::Document {
                        collection,
                        entry_id,
                        version,
                        commit,
                    },
                }));
            }
            _ => return internal("a published fallback item names no version or commit"),
        }
    }
    if state == "in_flight" {
        // A sequence has no decided-but-unsettled batch: the item is unconfirmed, retryable
        // alone, and the receipt never answers `in_flight`.
        SpokeResult::Ok(refused("in_flight".to_owned()))
    } else {
        let reason = outcome
            .and_then(|outcome| outcome.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or(state);
        SpokeResult::Ok(refused(reason.to_owned()))
    }
}

/// Backfill coverage computed from batch receipts — a reported progress metric that never grants
/// autonomy: readiness is orthogonal to coverage by design
/// (`2026-12-02-production-hardening-and-data-control.md`). The value is a pure function of the
/// receipts; it carries no permission, level or gate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BackfillCoverage {
    /// Nothing was intended, or nothing intended has been produced yet.
    None,
    /// Every tier-1 hot class has produced all its declared items; other classes lag.
    Tier1Hot,
    /// The produced share of the intended items, `0.0..1.0`.
    Partial(f64),
    /// Every class has produced every declared item.
    Complete,
}

/// Compute backfill coverage from receipts, one per batch identity (a replay answers the same
/// receipt, so a caller passes each identity once).
///
/// An asset class has produced the share of its declared items that receipts report `committed`;
/// skipped and incomplete items are declared, not produced. `tier1` names the hot classes whose
/// completion alone answers [`BackfillCoverage::Tier1Hot`] while other classes lag; a tier-1 name
/// that declared no item, or that no receipt was given for, is not complete.
pub fn backfill_coverage<'a>(
    classes: impl IntoIterator<Item = (&'a str, &'a [BatchReceipt])>,
    tier1: &[&str],
) -> BackfillCoverage {
    let mut declared_by_class: Vec<(&str, usize, usize)> = Vec::new();
    for (name, receipts) in classes {
        let declared: usize = receipts.iter().map(|receipt| receipt.n).sum();
        let produced: usize = receipts.iter().map(|receipt| receipt.committed.len()).sum();
        declared_by_class.push((name, declared, produced));
    }
    let total_declared: usize = declared_by_class
        .iter()
        .map(|(_, declared, _)| *declared)
        .sum();
    let total_produced: usize = declared_by_class
        .iter()
        .map(|(_, _, produced)| *produced)
        .sum();
    if total_declared == 0 || total_produced == 0 {
        return BackfillCoverage::None;
    }
    if total_produced == total_declared {
        return BackfillCoverage::Complete;
    }
    let complete = |name: &str| {
        declared_by_class.iter().any(|(class, declared, produced)| {
            *class == name && *declared > 0 && declared == produced
        })
    };
    if !tier1.is_empty() && tier1.iter().all(|name| complete(name)) {
        return BackfillCoverage::Tier1Hot;
    }
    BackfillCoverage::Partial(total_produced as f64 / total_declared as f64)
}

/// One Memory item a batch captures.
#[derive(Clone, Debug)]
pub struct MemoryItem {
    pub item_id: String,
    pub content: Value,
    /// Passed through verbatim: an item whose hint is not a string is refused alone.
    pub kind_hint: Option<Value>,
    /// Passed through verbatim: an item whose timestamp is not a string is refused alone.
    pub occurred_at: Option<Value>,
    pub source_id: String,
    pub quote_span: Value,
}

/// One `memory.capture` staging `n` candidates under one identity (`wp1-design.md` §10.3).
///
/// The capture receipt is the resume authority: a replay answers the recorded `items` and stages
/// nothing. Each candidate's `review` is a separate write whose idempotency key is
/// `identity.request_id(space_id, item_id)`.
#[allow(clippy::too_many_arguments)]
pub async fn memory(
    adapter: &crate::spoke::MemoryAdapter,
    tx: &mut crate::spoke::Tx<'_>,
    principal: &spoke_schemas::Principal,
    identity: &BatchIdentity,
    space_id: &str,
    subject_id: &str,
    capture_scope: &Value,
    items: &[MemoryItem],
) -> SpokeResult<BatchReceipt> {
    if identity.family != Family::Memory {
        return invalid(BATCH_IDENTITY_INVALID, "the identity names another family");
    }
    if items.is_empty() {
        return invalid(BATCH_EMPTY, "the batch declares no item");
    }
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        ids.push(item.item_id.as_str());
    }
    match validate_items(ids) {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let request_id = match identity.request_id(space_id, "") {
        SpokeResult::Ok(request_id) => request_id,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut declared = Vec::with_capacity(items.len());
    let mut wire_items = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let mut wire = json!({
            "item_id": item.item_id,
            "content": item.content,
            "source_id": item.source_id,
            "quote_span": item.quote_span,
        });
        if let Some(kind_hint) = &item.kind_hint {
            wire["kind_hint"] = kind_hint.clone();
        }
        if let Some(occurred_at) = &item.occurred_at {
            wire["occurred_at"] = occurred_at.clone();
        }
        let digest = match digest(&wire) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        declared.push(DeclaredItem {
            position,
            item_id: item.item_id.clone(),
            request_id: match identity.request_id(space_id, item.item_id.as_str()) {
                SpokeResult::Ok(request_id) => request_id,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
            item_digest: digest,
            skip: None,
        });
        wire_items.push(wire);
    }
    let list_digest = match declared_digest(identity, &declared) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let request = json!({
        "space_id": space_id,
        "subject_id": subject_id,
        "capture_scope": capture_scope,
        "content": { "text": "" },
        "idempotency_key": request_id,
        "extensions": {
            "mindcore": {
                "batch": {
                    "batch_id": identity.batch_id,
                    "correction_round": identity.correction_round,
                    "items": wire_items.clone(),
                }
            }
        },
    });
    // `memory()` never sets request-level anchors or source_context_ids, so the reconstruction
    // below reads the same (empty) provenance context the staging branch saw.
    let request_context = Map::new();
    let (stage, _replayed) = match adapter.capture_with_replay(tx, principal, request).await {
        SpokeResult::Ok(stage) => stage,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let body = match stage {
        crate::spoke::MemoryStage::Ready(body) => body,
        other => {
            return internal(format!(
                "memory.capture staged an unserveable answer: {other:?}"
            ))
        }
    };
    let Some(candidate_ids) = body
        .get("result")
        .and_then(|result| result.get("candidate_ids"))
        .and_then(Value::as_array)
    else {
        return internal("the capture receipt carries no candidate ids");
    };
    // The capture response schema has no per-item shape, so a replay reconstructs each item's
    // outcome from the recorded candidate ids and the same declared list under the same pure
    // rules the staging branch applied.
    let mut committed = Vec::with_capacity(candidate_ids.len());
    let mut incomplete = Vec::new();
    let mut skipped = Vec::new();
    let mut next_candidate = 0usize;
    for (position, wire) in wire_items.iter().enumerate() {
        let Some(item) = wire.as_object() else {
            return internal("a declared Memory item is not an object");
        };
        let item_id = items
            .get(position)
            .map(|item| item.item_id.clone())
            .unwrap_or_default();
        match crate::spoke::content::batch_item_disposition(
            item,
            &request_context,
            principal.principal_id.as_str(),
            chrono::Utc::now(),
        ) {
            crate::spoke::content::BatchItemDisposition::Refused { code, reason } => {
                incomplete.push(RefusedItem {
                    position,
                    item_id,
                    code: Some(code),
                    reason,
                    retry: Retry::Alone,
                });
            }
            crate::spoke::content::BatchItemDisposition::Skipped { reason, .. } => {
                skipped.push(SkippedItem {
                    position,
                    item_id,
                    reason,
                });
            }
            crate::spoke::content::BatchItemDisposition::Candidate { .. } => {
                let Some(candidate_id) = candidate_ids.get(next_candidate).and_then(Value::as_str)
                else {
                    return internal("the capture receipt names fewer candidates than its items");
                };
                next_candidate += 1;
                committed.push(CommittedItem {
                    position,
                    item_id,
                    identity: CommittedIdentity::Candidate {
                        candidate_id: candidate_id.to_owned(),
                    },
                });
            }
        }
    }
    if next_candidate != candidate_ids.len() {
        return internal("the capture receipt names candidates no item accounts for");
    }
    BatchReceipt::derive(
        identity,
        Mode::Sequential,
        items.len(),
        list_digest,
        committed,
        incomplete,
        skipped,
        GateAnswer::Decided,
    )
}

/// One Cognition record a batch appends, in declared order.
#[cfg(feature = "deliberation")]
#[derive(Clone)]
pub struct CognitionItem<'a> {
    pub item_id: String,
    pub request: mindcore_spi::DeliberateRequest<'a>,
}

/// `n` Cognition appends in declared order under one identity (`wp1-design.md` §10.4).
///
/// The chain is kept on the carrier's cognition head, which advances by exactly one per append.
/// A head the journal cannot attribute is `unconfirmed`, never settled: the append may have
/// committed before its J2 write, and that window is honest uncertainty.
#[cfg(feature = "deliberation")]
pub async fn cognition(
    workflows: &dyn mindcore_spi::MindWorkflows,
    authority: &TenantDb,
    principal: &spoke_schemas::Principal,
    identity: &BatchIdentity,
    items: &[CognitionItem<'_>],
    lens: Option<&dyn mindcore_spi::DomainLens>,
    caps: &mindcore_spi::MindCapabilities<'_>,
) -> SpokeResult<BatchReceipt> {
    if identity.family != Family::Cognition {
        return invalid(BATCH_IDENTITY_INVALID, "the identity names another family");
    }
    let mut ids = Vec::with_capacity(items.len());
    for item in items {
        ids.push(item.item_id.as_str());
    }
    match validate_items(ids) {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let Some(first) = items.first() else {
        return invalid(BATCH_EMPTY, "the batch declares no item");
    };
    let space_id = first.request.space_id.to_owned();
    let holder_id = first.request.holder.id.as_str().to_owned();
    for item in items {
        if item.request.space_id != space_id || item.request.holder.id.as_str() != holder_id {
            return invalid(
                BATCH_IDENTITY_INVALID,
                "one Cognition batch names one space and one carrier",
            );
        }
    }
    let _submission = match submit(submission_key(
        principal.principal_id.as_str(),
        &space_id,
        identity,
    )) {
        SpokeResult::Ok(submission) => submission,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    #[cfg(test)]
    faults::park_if_armed(&format!("cog-park:{}", identity.batch_id));
    let collection = {
        let mut lease = match authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return internal("mind storage is unavailable"),
        };
        match mindcore_sqlite::minds::registered_collection(&mut *lease, &space_id).await {
            SpokeResult::Ok(Some(collection)) => collection,
            SpokeResult::Ok(None) => return not_authorized(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
    let head_before = match carrier_head(&authority.connection, &collection, &holder_id).await {
        SpokeResult::Ok(head) => head,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut declared = Vec::with_capacity(items.len());
    let mut prepared = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let request_digest = match cognition_digest(item) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let request_id = match identity.request_id(&space_id, item.item_id.as_str()) {
            SpokeResult::Ok(request_id) => request_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        declared.push(DeclaredItem {
            position,
            item_id: item.item_id.clone(),
            request_id,
            item_digest: request_digest.clone(),
            skip: None,
        });
        prepared.push(Map::from_iter([
            ("carrier_collection".to_owned(), json!(collection)),
            ("carrier_entry_id".to_owned(), json!(holder_id)),
            ("head_before".to_owned(), json!(head_before)),
            ("request_digest".to_owned(), json!(request_digest)),
        ]));
    }
    let list_digest = match declared_digest(identity, &declared) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match admit(
        principal.principal_id.as_str(),
        &space_id,
        identity,
        JournalFamily::Cognition,
        &declared,
        &prepared,
        &list_digest,
        &authority.connection,
    )
    .await
    {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let rows = match mindcore_sqlite::batch::read_batch(
        &authority.connection,
        principal.principal_id.as_str(),
        &space_id,
        JournalFamily::Cognition,
        identity.batch_id.as_str(),
        i64::from(identity.correction_round),
    )
    .await
    {
        SpokeResult::Ok(rows) => rows,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    #[cfg(test)]
    if faults::consume_fail(&format!("cog-pre:{}", identity.batch_id)) {
        return internal("the process stopped after J1");
    }
    let mut committed = Vec::new();
    let mut incomplete = Vec::new();
    let mut skipped = Vec::new();
    // A resume continues the chain the first call recorded, never a head read now: the recorded
    // `head_before` is what makes an append that landed before its J2 write detectable.
    let mut expected = rows
        .first()
        .and_then(|row| row.evidence.get("head_before").and_then(Value::as_u64))
        .unwrap_or(head_before);
    for (position, item) in items.iter().enumerate() {
        let Some(row) = rows.get(position) else {
            return internal("the journal lost a declared item");
        };
        let key = ItemKey {
            principal_id: principal.principal_id.as_str(),
            scope_id: &space_id,
            family: JournalFamily::Cognition,
            batch_id: identity.batch_id.as_str(),
            correction_round: i64::from(identity.correction_round),
            position: position as i64,
        };
        match row.state {
            ItemState::Settled => {
                if row
                    .evidence
                    .get("written")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let Some(record_id) = row.evidence.get("record_id").and_then(Value::as_str)
                    else {
                        return internal("a settled Cognition row names no record");
                    };
                    let Some(append_seq) = row.evidence.get("append_seq").and_then(Value::as_u64)
                    else {
                        return internal("a settled Cognition row names no append sequence");
                    };
                    let carrier_revision = row
                        .evidence
                        .get("carrier_revision")
                        .and_then(Value::as_u64)
                        .unwrap_or_default();
                    expected = append_seq;
                    committed.push(CommittedItem {
                        position,
                        item_id: item.item_id.clone(),
                        identity: CommittedIdentity::Cognition {
                            record_id: record_id.to_owned(),
                            append_seq,
                            carrier_revision,
                        },
                    });
                } else {
                    let verdict = row
                        .evidence
                        .get("verdict")
                        .and_then(Value::as_str)
                        .unwrap_or("no_change")
                        .to_owned();
                    skipped.push(SkippedItem {
                        position,
                        item_id: item.item_id.clone(),
                        reason: verdict,
                    });
                }
                continue;
            }
            ItemState::Conflict | ItemState::Unconfirmed => {
                incomplete.push(RefusedItem {
                    position,
                    item_id: item.item_id.clone(),
                    code: None,
                    reason: row.state.name().to_owned(),
                    retry: Retry::Never,
                });
                continue;
            }
            ItemState::Prepared | ItemState::Refused => {}
        }
        if row.state == ItemState::Refused {
            match mindcore_sqlite::batch::settle_item(
                &authority.connection,
                &key,
                ItemState::Prepared,
                &prepared[position],
            )
            .await
            {
                SpokeResult::Ok(true) => {}
                SpokeResult::Ok(false) => return internal("the journal row moved under this call"),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        let now_head = match carrier_head(&authority.connection, &collection, &holder_id).await {
            SpokeResult::Ok(head) => head,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if now_head != expected {
            let mut evidence = prepared[position].clone();
            evidence.insert("observed_head".to_owned(), json!(now_head));
            match settle(
                &authority.connection,
                &key,
                ItemState::Unconfirmed,
                &evidence,
            )
            .await
            {
                SpokeResult::Ok(()) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            incomplete.push(RefusedItem {
                position,
                item_id: item.item_id.clone(),
                code: None,
                reason: "unconfirmed".to_owned(),
                retry: Retry::Never,
            });
            continue;
        }
        match workflows
            .deliberate(principal, item.request.clone(), lens, caps)
            .await
        {
            Ok(mindcore_spi::DeliberateOutcome::Settled { record, .. }) => {
                #[cfg(test)]
                if faults::consume_fail(&format!("cog-post:{}", identity.batch_id)) {
                    return internal("the process stopped after the Cognition append");
                }
                let record_value = match serde_json::to_value(&record) {
                    Ok(value) => value,
                    Err(error) => {
                        return internal(format!("the settled record is unreadable: {error}"))
                    }
                };
                let Some(record_id) = record_value
                    .get("record_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    return internal("the settled record names no id");
                };
                let append_seq =
                    match append_seq_of(&authority.connection, &collection, &holder_id, &record_id)
                        .await
                    {
                        SpokeResult::Ok(seq) => seq,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                let carrier_revision =
                    match carrier_revision(&authority.connection, &collection, &holder_id).await {
                        SpokeResult::Ok(revision) => revision,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                let mut evidence = prepared[position].clone();
                evidence.insert("written".to_owned(), json!(true));
                evidence.insert("record_id".to_owned(), json!(record_id));
                evidence.insert("append_seq".to_owned(), json!(append_seq));
                evidence.insert("carrier_revision".to_owned(), json!(carrier_revision));
                match settle(&authority.connection, &key, ItemState::Settled, &evidence).await {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                expected = append_seq;
                committed.push(CommittedItem {
                    position,
                    item_id: item.item_id.clone(),
                    identity: CommittedIdentity::Cognition {
                        record_id,
                        append_seq,
                        carrier_revision,
                    },
                });
            }
            Ok(mindcore_spi::DeliberateOutcome::NoChange { .. }) => {
                match settle_no_write(
                    &authority.connection,
                    &key,
                    &prepared[position],
                    "no_change",
                )
                .await
                {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                skipped.push(SkippedItem {
                    position,
                    item_id: item.item_id.clone(),
                    reason: "no_change".to_owned(),
                });
            }
            Ok(mindcore_spi::DeliberateOutcome::NeedsReview { .. }) => {
                match settle_no_write(
                    &authority.connection,
                    &key,
                    &prepared[position],
                    "needs_review",
                )
                .await
                {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                skipped.push(SkippedItem {
                    position,
                    item_id: item.item_id.clone(),
                    reason: "needs_review".to_owned(),
                });
            }
            Err(error) => {
                let mut evidence = prepared[position].clone();
                evidence.insert("reason".to_owned(), json!(error.to_string()));
                match settle(&authority.connection, &key, ItemState::Refused, &evidence).await {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                incomplete.push(RefusedItem {
                    position,
                    item_id: item.item_id.clone(),
                    code: None,
                    reason: error.to_string(),
                    retry: Retry::Alone,
                });
            }
        }
    }
    BatchReceipt::derive(
        identity,
        Mode::Sequential,
        items.len(),
        list_digest,
        committed,
        incomplete,
        skipped,
        GateAnswer::Decided,
    )
}

#[cfg(feature = "deliberation")]
fn cognition_digest(item: &CognitionItem<'_>) -> SpokeResult<String> {
    let evidence: Vec<Value> = item
        .request
        .evidence
        .iter()
        .map(|evidence| json!({ "id": evidence.id, "text": evidence.text }))
        .collect();
    let holder = match serde_json::to_value(item.request.holder) {
        Ok(holder) => holder,
        Err(error) => return internal(format!("the carrier reference is unreadable: {error}")),
    };
    let target = match serde_json::to_value(item.request.target) {
        Ok(target) => target,
        Err(error) => return internal(format!("the cognition target is unreadable: {error}")),
    };
    digest(&json!({
        "space_id": item.request.space_id,
        "subject_id": item.request.subject_id,
        "assessment_context_id": item.request.assessment_context_id,
        "holder": holder,
        "target": target,
        "evidence": evidence,
        "timeout_ms": u64::try_from(item.request.timeout.as_millis()).unwrap_or(u64::MAX),
    }))
}

#[cfg(feature = "deliberation")]
async fn carrier_head(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<u64> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return internal("mind storage is unavailable"),
    };
    let header = match mindcore_sqlite::read_carrier_header(&mut *lease, collection, entry_id).await
    {
        SpokeResult::Ok(header) => header,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    SpokeResult::Ok(header.head_seq.unwrap_or(0).max(0) as u64)
}

#[cfg(feature = "deliberation")]
async fn carrier_revision(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<u64> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return internal("mind storage is unavailable"),
    };
    match mindcore_sqlite::read_carrier_header(&mut *lease, collection, entry_id).await {
        SpokeResult::Ok(header) => SpokeResult::Ok(header.revision),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

#[cfg(feature = "deliberation")]
async fn append_seq_of(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
    record_id: &str,
) -> SpokeResult<u64> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return internal("mind storage is unavailable"),
    };
    let seq: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT append_seq FROM cognition_records \
         WHERE collection = ? AND entry_id = ? AND record_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(record_id)
    .fetch_optional(&mut *lease)
    .await;
    match seq {
        Ok(Some(seq)) => match u64::try_from(seq) {
            Ok(seq) => SpokeResult::Ok(seq),
            Err(_) => internal("the append sequence is not a version"),
        },
        Ok(None) => internal("the settled record has no stored append"),
        Err(error) => internal(format!("the record could not be read back: {error}")),
    }
}

#[cfg(feature = "deliberation")]
async fn settle_no_write(
    connection: &ConnectionHandle,
    key: &ItemKey<'_>,
    prepared: &Map<String, Value>,
    verdict: &str,
) -> SpokeResult<()> {
    let mut evidence = prepared.clone();
    evidence.insert("written".to_owned(), json!(false));
    evidence.insert("verdict".to_owned(), json!(verdict));
    settle(connection, key, ItemState::Settled, &evidence).await
}

#[cfg(test)]
mod tests {
    use super::*;

    use sqlx::Connection as _;

    /// The explicit runtime-free services a fixture composes: inline work, no thread.
    fn bare_services() -> &'static mindcore_spi::HostServices {
        static SERVICES: std::sync::LazyLock<mindcore_spi::HostServices> =
            std::sync::LazyLock::new(mindcore_spi::HostServices::single_threaded);
        &SERVICES
    }

    fn bare_caps() -> MindCapabilities<'static> {
        MindCapabilities {
            embedder: None,
            reasoner: None,
            judge: None,
            router: None,
            policy_hook: None,
            prompt_extensions: &[],
            services: bare_services(),
        }
    }

    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use serde_json::json;

    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    #[cfg(feature = "deliberation")]
    use mindcore_spi::Evidence;
    use mindcore_spi::{
        MindCapabilities, PolicyDecision, PolicyHook, Reasoner, SettlementDraft, SpiError,
        SpiMindWorkflows, StructuredReasonRequest,
    };
    use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
    use mindcore_sqlite::{bind_caller, RoutedKnowledgeStore, TenantAuthorities, TenantDb};
    use tempfile::TempDir;

    use crate::spoke::entry::split::SplitKnowledgePort;
    use crate::spoke::entry::TenantRepos;
    use crate::spoke::served_knowledge::ScopedKnowledgeBoundary;
    use crate::spoke::MemoryWorkflowBinding;

    const TENANT: &str = "acme";
    const PRINCIPAL: &str = "p_unit";

    fn ok<T>(result: SpokeResult<T>) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        }
    }

    fn identity(batch_id: &str, family: Family) -> BatchIdentity {
        BatchIdentity {
            batch_id: batch_id.to_owned(),
            family,
            correction_round: 0,
        }
    }

    fn fact_entry(entry_id: &str) -> KnowledgeEntry {
        serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": entry_id,
            "entry_type": "fact",
            "canonical_name": format!("{entry_id} name"),
            "status": "confirmed",
            "body": { "summary": "one" },
            "extensions": {},
            "source_anchor": {
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": { "mindcore": {} },
            },
        }))
        .expect("fact")
    }

    fn fact_item(id: &str) -> FactItem {
        FactItem {
            item_id: id.to_owned(),
            entry: fact_entry(&format!("spec.fact_{id}")),
            base: None,
        }
    }

    struct FactsFixture {
        _dir: TempDir,
        connection: mindcore_sqlite::ConnectionHandle,
        port: MindKnowledgePort,
    }

    async fn facts_fixture() -> FactsFixture {
        let dir = TempDir::new().expect("dir");
        let authorities = Arc::new(ok(
            TenantAuthorities::open(dir.path().join("authority")).await
        ));
        let db = ok(authorities.for_tenant(TENANT).await);
        let mut lease = db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut transaction = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        ok(mindcore_sqlite::minds::create(
            &mut transaction,
            &CreateMind {
                mind_id: Some(MindId::new("spc_unit_facts")),
                display_name: None,
                owner: CallerId::new(PRINCIPAL),
            },
        )
        .await);
        transaction.commit().await.expect("commit");
        drop(lease);
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('grt_unit', 'spc_unit_facts', NULL, ?, '[\"knowledge_read\", \"knowledge_write\"]', \
                     '[]', 0, NULL, NULL, 1, '2026-12-03T00:00:00.000Z')",
        )
        .bind(PRINCIPAL)
        .execute(&mut *db.connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("grant");
        let legacy = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let split = Arc::new(SplitKnowledgePort::new(
            Arc::clone(&authorities),
            legacy.clone(),
            Arc::clone(&repos),
        ));
        let store: Arc<dyn ScopedKnowledgeBoundary> = split;
        let port = MindKnowledgePort::new(Arc::clone(&authorities), repos, store, legacy);
        FactsFixture {
            _dir: dir,
            connection: db.connection.clone(),
            port,
        }
    }

    fn facts_scope() -> Scope {
        let mut scope: Scope =
            serde_json::from_value(json!({ "scope_id": "spc_unit_facts" })).expect("scope");
        bind_caller(&mut scope, PRINCIPAL, TENANT, "1733020800000000000-1");
        scope
    }

    async fn fact_rows(
        connection: &mindcore_sqlite::ConnectionHandle,
        entry_id: &str,
    ) -> Option<i64> {
        sqlx::query_scalar(
            "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(knowledge_collection_of(&MindId::new("spc_unit_facts")))
        .bind(entry_id)
        .fetch_optional(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the stored row")
    }

    const DOCS_MIND: &str = "spc_unit_docs";

    struct DocumentsFixture {
        _dir: TempDir,
        connection: mindcore_sqlite::ConnectionHandle,
        split: Arc<SplitKnowledgePort>,
    }

    /// The documents fixture the execution-guard regressions need: one paired split over one
    /// authority root, with the write entry activated so a declaration can be parked on the
    /// authority's write lock.
    async fn documents_fixture() -> DocumentsFixture {
        let dir = TempDir::new().expect("dir");
        let authorities = Arc::new(ok(
            TenantAuthorities::open(dir.path().join("authority")).await
        ));
        let db = ok(authorities.for_tenant(TENANT).await);
        let mut lease = db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut transaction = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        ok(mindcore_sqlite::minds::create(
            &mut transaction,
            &CreateMind {
                mind_id: Some(MindId::new(DOCS_MIND)),
                display_name: None,
                owner: CallerId::new(PRINCIPAL),
            },
        )
        .await);
        transaction.commit().await.expect("commit");
        drop(lease);
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('grt_unit_docs', 'spc_unit_docs', NULL, ?, \
                     '[\"knowledge_read\", \"knowledge_write\"]', '[]', 0, NULL, NULL, 1, \
                     '2026-12-03T00:00:00.000Z')",
        )
        .bind(PRINCIPAL)
        .execute(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("grant");
        ok(mindcore_sqlite::entry::activate(&db.connection).await);
        let legacy = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let split = Arc::new(SplitKnowledgePort::new(
            Arc::clone(&authorities),
            legacy,
            repos,
        ));
        DocumentsFixture {
            _dir: dir,
            connection: db.connection.clone(),
            split,
        }
    }

    fn docs_scope() -> Scope {
        let mut scope: Scope =
            serde_json::from_value(json!({ "scope_id": DOCS_MIND })).expect("scope");
        bind_caller(&mut scope, PRINCIPAL, TENANT, "1733020800000000000-1");
        scope
    }

    fn docs_identity(batch_id: &str) -> BatchIdentity {
        identity(batch_id, Family::Documents)
    }

    fn docs_item(entry_id: &str, body: &str) -> DocumentItem<'static> {
        let entry: KnowledgeEntry = serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": entry_id,
            "entry_type": "spec",
            "canonical_name": format!("{entry_id} name"),
            "status": "confirmed",
            "body": {},
            "extensions": {},
        }))
        .expect("entry");
        DocumentItem {
            item_id: entry_id.trim_start_matches("spec.").to_owned(),
            entry,
            collection: None,
            base: None,
            bytes: Some(
                format!(
                    "---\ncanonical_path: docs/{entry_id}\nsummary: Test\n---\n\n# Test\n\n\
                     ## rule {{#rule kind=note}}\n\n{body}\n"
                )
                .into_bytes(),
            ),
        }
    }

    // The batch folds the item digests it already computed into the request digest. The reference
    // below is the full JSON object hashed independently, so a field the fold drops or renames
    // changes the comparison.
    #[test]
    fn the_request_digest_fold_matches_the_full_reference_and_covers_the_order() {
        let batch = docs_identity("unit-request-digest");
        let items = [
            docs_item("spec.alpha", "one"),
            docs_item("spec.beta", "two"),
        ];
        let declared: Vec<DeclaredItem> = items
            .iter()
            .enumerate()
            .map(|(position, item)| DeclaredItem {
                position,
                item_id: item.item_id.clone(),
                // The declaration carries the per-item request ids the digest must not read.
                request_id: ok(batch.request_id(DOCS_MIND, &item.item_id)),
                item_digest: ok(document_digest(item)),
                skip: None,
            })
            .collect();
        let reference = |declared: &[DeclaredItem], dependencies: &Value| {
            ok(jcs_sha256_hex(&json!({
                "family": batch.family,
                "correction_round": batch.correction_round,
                "items": declared
                    .iter()
                    .map(|item| json!({
                        "position": item.position,
                        "item_id": item.item_id,
                        "digest": item.item_digest,
                        "skip": Value::Null,
                    }))
                    .collect::<Vec<_>>(),
                "dependencies": dependencies,
            })))
        };
        assert_eq!(
            ok(declared_request_digest(&batch, &declared, None)),
            reference(&declared, &Value::Null),
            "the single-pass fold reuses the item digests without changing a byte"
        );

        let reordered: Vec<DeclaredItem> = items
            .iter()
            .rev()
            .enumerate()
            .map(|(position, item)| DeclaredItem {
                position,
                item_id: item.item_id.clone(),
                request_id: String::new(),
                item_digest: ok(document_digest(item)),
                skip: None,
            })
            .collect();
        assert_ne!(
            ok(declared_request_digest(&batch, &reordered, None)),
            reference(&declared, &Value::Null),
            "the declared order is part of the request digest"
        );

        let dependencies = json!({"prerequisite": "batch-0"});
        assert_ne!(
            ok(declared_request_digest(
                &batch,
                &declared,
                Some(&dependencies)
            )),
            reference(&declared, &Value::Null),
            "the declared dependencies are part of the request digest"
        );
        assert_eq!(
            ok(declared_request_digest(
                &batch,
                &declared,
                Some(&dependencies)
            )),
            reference(&declared, &dependencies),
            "a dependency fence the fold reads agrees with the reference"
        );
    }

    async fn docs_revision(fixture: &DocumentsFixture, entry_id: &str) -> Option<i64> {
        sqlx::query_scalar(
            "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(knowledge_collection_of(&MindId::new(DOCS_MIND)))
        .bind(entry_id)
        .fetch_optional(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the stored row")
    }

    // The execution guard is one process-wide set keyed by the resolved authority, so the same
    // local batch identity proceeds in a second authority while the first is parked. Moved here
    // from the integration suite so the probe stays `cfg(test)`-only; the documents entry points
    // are exercised through the same fixture.
    #[tokio::test]
    async fn one_identity_runs_in_two_authorities_and_serializes_inside_one() {
        let a = documents_fixture().await;
        let b = documents_fixture().await;
        let batch = docs_identity("across-authorities");
        let items = vec![docs_item("spec.alpha", "one")];
        // Hold authority A's write lock so the sequence parks after it takes the guard.
        let mut conn = tokio::time::timeout(Duration::from_secs(10), a.connection.acquire())
            .await
            .expect("the connection acquisition finished")
            .expect("a connection");
        tokio::time::timeout(
            Duration::from_secs(10),
            sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn),
        )
        .await
        .expect("the write lock acquisition finished")
        .expect("the write lock");
        tokio::time::timeout(
            Duration::from_secs(10),
            sqlx::query(
                "INSERT INTO batch_declarations \
                 (principal_id, scope_id, batch_id, correction_round, request_digest, \
                  gate_request_id, mechanism, created_at) \
                 VALUES ('p_test_blocker', ?, 'write-blocker', 0, \
                         'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', \
                         'b.write-blocker', 'gate', '2026-12-03T00:00:00.000Z')",
            )
            .bind(DOCS_MIND)
            .execute(&mut *conn),
        )
        .await
        .expect("the lock-holding write finished")
        .expect("the lock-holding write");
        let split_a = Arc::clone(&a.split);
        let scope_a = docs_scope();
        let task_batch = batch.clone();
        let task_items = items.clone();
        let task = tokio::spawn(async move {
            documents_fallback(
                &split_a,
                &scope_a,
                &task_batch,
                &task_items,
                None,
                BatchRequirement::PerItem,
            )
            .await
        });
        let guard_key = ok(execution_guard_key(&a.split, &docs_scope(), &batch).await);
        let started = std::time::Instant::now();
        while !execution_guard_held(&guard_key) {
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "the sequence never acquired the execution guard"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // The same local identity proceeds in the other authority: its guard key carries the
        // authority, not only the tenant-blind local tuple.
        let other = ok(documents(&b.split, &docs_scope(), &batch, &items, None).await);
        assert_eq!(other.state, BatchState::Committed);
        tokio::time::timeout(
            Duration::from_secs(10),
            sqlx::query("ROLLBACK").execute(&mut *conn),
        )
        .await
        .expect("the rollback finished")
        .expect("the rollback");
        drop(conn);
        let first = ok(task.await.expect("the parked sequence"));
        assert_eq!(first.state, BatchState::Committed);
    }

    // The gate call that follows an in-flight sequence into the same identity is refused at the
    // guard, before any database access. Moved with the seam so it stays out of the published
    // crate.
    #[tokio::test]
    async fn a_sequence_in_flight_refuses_the_gate_call_that_follows_it_in() {
        let fixture = documents_fixture().await;
        let batch = docs_identity("in-flight-guard");
        let items = vec![docs_item("spec.alpha", "one")];
        let gate_split = Arc::clone(&fixture.split);
        let fallback_split = Arc::clone(&fixture.split);
        let probe_split = Arc::clone(&fixture.split);
        let scope_sequence = docs_scope();
        let scope_probe = scope_sequence.clone();
        let sequence_batch = batch.clone();
        let probe_batch = sequence_batch.clone();
        let sequence_items = items.clone();
        // The controlled pause (acquisition bounded): the authority's write lock is held BEFORE
        // the sequence is spawned, so the sequence acquires the execution guard and then parks
        // at its first blocking authority write — its declaration insert — holding the guard for
        // as long as the lock is held.
        let mut conn = tokio::time::timeout(Duration::from_secs(10), fixture.connection.acquire())
            .await
            .expect("the connection acquisition finished")
            .expect("a connection");
        tokio::time::timeout(
            Duration::from_secs(10),
            sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn),
        )
        .await
        .expect("the write lock acquisition finished")
        .expect("the write lock");
        tokio::time::timeout(
            Duration::from_secs(10),
            sqlx::query(
                "INSERT INTO batch_declarations \
                 (principal_id, scope_id, batch_id, correction_round, request_digest, \
                  gate_request_id, mechanism, created_at) \
                 VALUES ('p_test_blocker', ?, 'write-blocker', 0, \
                         'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', \
                         'b.write-blocker', 'gate', '2026-12-03T00:00:00.000Z')",
            )
            .bind(DOCS_MIND)
            .execute(&mut *conn),
        )
        .await
        .expect("the lock-holding write finished")
        .expect("the lock-holding write");
        let sequence = tokio::spawn(async move {
            documents_fallback(
                &fallback_split,
                &scope_sequence,
                &sequence_batch,
                &sequence_items,
                None,
                BatchRequirement::PerItem,
            )
            .await
        });
        // The two-way handshake: the probe reports held only while the sequence holds the guard,
        // and with the write lock held the sequence cannot finish — so probe-held means
        // guard-still-held. The poll is bounded, and the task's join state is checked on every
        // iteration, surfacing an early failure here.
        let guard_key = ok(execution_guard_key(&probe_split, &scope_probe, &probe_batch).await);
        let mut sequence = Some(sequence);
        let started = std::time::Instant::now();
        loop {
            if sequence.as_ref().expect("the sequence task").is_finished() {
                let answer = sequence
                    .as_mut()
                    .expect("the sequence task")
                    .await
                    .expect("the sequence task");
                panic!("the sequence failed before acquiring the execution guard: {answer:?}");
            }
            if execution_guard_held(&guard_key) {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "the sequence never acquired the execution guard"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        // The gate call submitted mid-flight is refused before any database access. Its own
        // bound matches the probe deadline: a swallowed guard would stall it behind the parked
        // sequence and the bound would answer instead — the recorded falsification mode.
        let gate = tokio::time::timeout(
            Duration::from_secs(3),
            documents(&gate_split, &docs_scope(), &batch, &items, None),
        )
        .await
        .expect("the gate call finished");
        let gate = match gate {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the mid-flight gate call was admitted"),
        };
        assert_eq!(gate.code, SpokeRejectCode::RevisionConflict);
        assert_eq!(
            gate.details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str),
            Some(BATCH_IN_FLIGHT)
        );
        // Release the pause: the sequence's parked declaration proceeds and it completes as the
        // identity's only writer.
        tokio::time::timeout(
            Duration::from_secs(10),
            sqlx::query("ROLLBACK").execute(&mut *conn),
        )
        .await
        .expect("the rollback finished")
        .expect("the rollback");
        drop(conn);
        let receipt = tokio::time::timeout(
            Duration::from_secs(10),
            sequence.as_mut().expect("the sequence task"),
        )
        .await
        .expect("the sequence finished")
        .expect("the sequence task");
        let receipt = ok(receipt);
        assert_eq!(receipt.state, BatchState::Committed);
        assert_eq!(
            docs_revision(&fixture, "spec.alpha").await,
            Some(1),
            "the sequence published its one revision"
        );
    }

    #[tokio::test]
    async fn a_crash_before_the_facts_boundary_resumes_and_writes_once() {
        let fixture = facts_fixture().await;
        let identity = identity("crash-pre", Family::Facts);
        let items = vec![fact_item("a"), fact_item("b")];
        faults::fail_once("facts-pre:crash-pre");
        assert!(matches!(
            facts(&fixture.port, &facts_scope(), &identity, &items).await,
            SpokeResult::Reject(_)
        ));
        assert!(fact_rows(&fixture.connection, "spec.fact_a")
            .await
            .is_none());
        let receipt = ok(facts(&fixture.port, &facts_scope(), &identity, &items).await);
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(fact_rows(&fixture.connection, "spec.fact_a").await, Some(1));
    }

    #[tokio::test]
    async fn a_crash_before_an_update_resumes_and_submits() {
        let fixture = facts_fixture().await;
        let seed = identity("update-seed", Family::Facts);
        let created = ok(facts(&fixture.port, &facts_scope(), &seed, &[fact_item("a")]).await);
        assert_eq!(created.committed.len(), 1);
        let update = identity("update-crash", Family::Facts);
        let update_items = vec![FactItem {
            item_id: "a".to_owned(),
            entry: fact_entry("spec.fact_a"),
            base: Some(1),
        }];
        faults::fail_once("facts-pre:update-crash");
        assert!(matches!(
            facts(&fixture.port, &facts_scope(), &update, &update_items,).await,
            SpokeResult::Reject(_)
        ));
        assert_eq!(fact_rows(&fixture.connection, "spec.fact_a").await, Some(1));
        let receipt = ok(facts(&fixture.port, &facts_scope(), &update, &update_items).await);
        assert_eq!(receipt.state, BatchState::Committed, "{receipt:?}");
        assert_eq!(
            fact_rows(&fixture.connection, "spec.fact_a").await,
            Some(2),
            "the unchanged base proves the update had not been applied"
        );
    }

    #[tokio::test]
    async fn a_crash_after_the_fact_write_settles_without_a_second_mutation() {
        let fixture = facts_fixture().await;
        let identity = identity("crash-post", Family::Facts);
        let items = vec![fact_item("a")];
        faults::fail_once("facts-post:crash-post");
        assert!(matches!(
            facts(&fixture.port, &facts_scope(), &identity, &items).await,
            SpokeResult::Reject(_)
        ));
        assert_eq!(fact_rows(&fixture.connection, "spec.fact_a").await, Some(1));
        let receipt = ok(facts(&fixture.port, &facts_scope(), &identity, &items).await);
        assert_eq!(receipt.committed.len(), 1);
        assert_eq!(
            fact_rows(&fixture.connection, "spec.fact_a").await,
            Some(1),
            "the resume settled from the read-back and wrote nothing"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_second_facts_call_of_one_identity_is_refused_in_flight() {
        let fixture = facts_fixture().await;
        let port = Arc::new(fixture.port);
        let identity = identity("inflight", Family::Facts);
        let items = vec![fact_item("a")];
        faults::arm("facts-park:inflight");
        let task_port = Arc::clone(&port);
        let task_identity = identity.clone();
        let task_items = items.clone();
        let running = tokio::spawn(async move {
            facts(&task_port, &facts_scope(), &task_identity, &task_items).await
        });
        for _ in 0..1_000 {
            if faults::is_parked("facts-park:inflight") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            faults::is_parked("facts-park:inflight"),
            "the first call parked"
        );
        let second = facts(&port, &facts_scope(), &identity, &items).await;
        faults::release("facts-park:inflight");
        match second {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason"))
                        .and_then(Value::as_str),
                    Some(BATCH_IN_FLIGHT)
                );
            }
            SpokeResult::Ok(_) => panic!("the second call was admitted"),
        }
        let first = ok(running.await.expect("the parked call"));
        assert_eq!(first.committed.len(), 1);
    }

    fn reference(id: &str) -> Value {
        json!({ "kind": "knowledge_entry", "namespace": "mindcore", "id": id })
    }

    #[cfg(feature = "deliberation")]
    static EVIDENCE: [Evidence<'static>; 1] = [Evidence {
        id: "ev_gate",
        text: "the gate test passed on this commit",
    }];

    struct FixedReasoner;

    #[async_trait]
    impl Reasoner for FixedReasoner {
        async fn reason_structured(
            &self,
            _request: StructuredReasonRequest<'_>,
        ) -> Result<Value, SpiError> {
            Ok(json!({
                "recommendation": { "kind": "promote", "target_kind": "adr" },
                "rationale": "the gate test passed on the cited record",
                "evidence_ids": ["ev_gate"],
                "record_ids": ["rec_gate"],
                "record": {
                    "kind": "belief",
                    "order": 1,
                    "q": {
                        "value": 0.8,
                        "assertion": "belief_attribution",
                        "method": "two_witness_reports",
                        "calibration": "uncalibrated"
                    },
                    "assessor_role": "holder_self_report",
                    "basis": {
                        "kind": "evidence",
                        "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_gate" }]
                    }
                }
            }))
        }
    }

    struct AutoPolicy;

    #[async_trait]
    impl PolicyHook for AutoPolicy {
        async fn evaluate_settlement(
            &self,
            _draft: SettlementDraft<'_>,
        ) -> Result<PolicyDecision, SpiError> {
            Ok(PolicyDecision::AutoSettle)
        }
    }

    #[cfg(feature = "deliberation")]
    struct CognitionFixture {
        _dir: TempDir,
        connection: mindcore_sqlite::ConnectionHandle,
        authority: TenantDb,
        workflows: SpiMindWorkflows,
    }

    #[cfg(feature = "deliberation")]
    async fn cognition_fixture() -> CognitionFixture {
        let dir = TempDir::new().expect("dir");
        let connection = mindcore_sqlite::MindStore::open(&dir.path().join("cognition.db"))
            .await
            .expect("store")
            .connection();
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        let mut transaction = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        mindcore_sqlite::SqliteMemoryRepository
            .insert_space(
                &mut transaction,
                &mindcore_base::ir::MemorySpaceRow {
                    space_id: mindcore_base::ids::SpaceId::new("spc_unit_cog"),
                    display_name: Some("space".to_owned()),
                    authority_host_id: "host".to_owned(),
                    authority_generation: 1,
                    status: "active".to_owned(),
                    revision: serde_json::Number::from(1),
                    created_at: "2026-12-03T00:00:00.000Z".to_owned(),
                    pending_receipts: 0,
                },
            )
            .await
            .expect("space");
        transaction.commit().await.expect("commit");
        drop(lease);
        sqlx::query(
            "INSERT INTO memory_subjects \
             (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, \
              created_at) VALUES ('spc_unit_cog', 'subj', NULL, NULL, 'active', '[]', 1, \
              '2026-12-03T00:00:00.000Z')",
        )
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("subject");
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES ('wren', 'ke_wren', 1, ?, '2026-12-03T00:00:00.000Z', \
                     '2026-12-03T00:00:00.000Z')",
        )
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": "ke_wren",
                "entry_type": "character",
                "canonical_name": "ke_wren carrier",
                "status": "confirmed",
                "revision": 1,
                "body": {},
                "extensions": {}
            })
            .to_string(),
        )
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("carrier");
        sqlx::query(
            "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) \
             VALUES ('spc_unit_cog', 'wren', 'ke_wren')",
        )
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("mind");
        sqlx::query(
            "INSERT INTO memory_records \
             (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
              scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
              revision, created_at, updated_at) \
             VALUES ('rec_gate', 'spc_unit_cog', 'subj', 'fact', ?, 'shared', NULL, ?, NULL, \
                     NULL, NULL, 1, '2026-12-03T00:00:00.000Z', '2026-12-03T00:00:00.000Z')",
        )
        .bind(json!({ "text": "the gate test passed on this commit" }).to_string())
        .bind(
            json!({
                "source_context_ids": [],
                "anchors": [{
                    "schema_version": 1,
                    "source_id": "docs/gate",
                    "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 5 } } }
                }],
                "captured_by": "adapter",
                "captured_at": "2026-12-03T00:00:00.000Z"
            })
            .to_string(),
        )
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("record");
        for (id, capability) in [
            ("grt_recall", "recall"),
            ("grt_knowledge", "knowledge_read"),
            ("grt_carrier", "knowledge_write"),
        ] {
            sqlx::query(
                "INSERT INTO memory_grants \
                 (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
                  shared_access, expires_at, revoked_at, revision, created_at) \
                 VALUES (?, 'spc_unit_cog', NULL, ?, ?, '[]', 0, NULL, NULL, 1, \
                         '2026-12-03T00:00:00.000Z')",
            )
            .bind(id)
            .bind(PRINCIPAL)
            .bind(json!([capability]).to_string())
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("grant");
        }
        let workflows = SpiMindWorkflows::new(MemoryWorkflowBinding::new(connection.clone(), true));
        let authority = TenantDb {
            tenant: TENANT.to_owned(),
            connection: connection.clone(),
            directory: dir.path().to_path_buf(),
            repo_path: dir.path().join("repo"),
        };
        CognitionFixture {
            _dir: dir,
            connection,
            authority,
            workflows,
        }
    }

    #[cfg(feature = "deliberation")]
    fn cog_principal() -> spoke_schemas::Principal {
        serde_json::from_value(json!({ "principal_id": PRINCIPAL, "extensions": {} }))
            .expect("principal")
    }

    #[cfg(feature = "deliberation")]
    fn cog_request_parts<'a>(
        holder: &'a spoke_schemas::data::cognition::CognitionReference,
        target: &'a spoke_schemas::data::cognition::CognitionTarget,
    ) -> mindcore_spi::DeliberateRequest<'a> {
        mindcore_spi::DeliberateRequest {
            space_id: "spc_unit_cog",
            subject_id: Some("subj"),
            assessment_context_id: None,
            holder,
            target,
            evidence: &EVIDENCE,
            timeout: Duration::from_secs(30),
        }
    }

    #[cfg(feature = "deliberation")]
    fn cog_holder() -> spoke_schemas::data::cognition::CognitionReference {
        serde_json::from_value(reference("ke_wren")).expect("holder")
    }

    #[cfg(feature = "deliberation")]
    fn cog_target() -> spoke_schemas::data::cognition::CognitionTarget {
        serde_json::from_value(json!({
            "carrier": reference("ke_shared_gate"),
            "target_id": "prop_1",
            "kind": "proposition",
        }))
        .expect("target")
    }

    #[cfg(feature = "deliberation")]
    async fn cognition_records(connection: &mindcore_sqlite::ConnectionHandle) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM cognition_records WHERE entry_id = 'ke_wren'")
            .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("records")
    }

    #[cfg(feature = "deliberation")]
    #[tokio::test]
    async fn a_crash_before_the_cognition_append_resumes_with_one_append() {
        let fixture = cognition_fixture().await;
        let identity = identity("cog-pre", Family::Cognition);
        let holder = cog_holder();
        let target = cog_target();
        let items = vec![CognitionItem {
            item_id: "c0".to_owned(),
            request: cog_request_parts(&holder, &target),
        }];
        let reasoner = FixedReasoner;
        let policy = AutoPolicy;
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            reasoner: Some(&reasoner),
            policy_hook: Some(&policy),
            ..bare_caps()
        };
        faults::fail_once("cog-pre:cog-pre");
        assert!(matches!(
            cognition(
                &fixture.workflows,
                &fixture.authority,
                &cog_principal(),
                &identity,
                &items,
                None,
                &caps,
            )
            .await,
            SpokeResult::Reject(_)
        ));
        assert_eq!(cognition_records(&fixture.connection).await, 0);
        let receipt = ok(cognition(
            &fixture.workflows,
            &fixture.authority,
            &cog_principal(),
            &identity,
            &items,
            None,
            &caps,
        )
        .await);
        assert_eq!(receipt.committed.len(), 1);
        assert_eq!(cognition_records(&fixture.connection).await, 1);
    }

    #[cfg(feature = "deliberation")]
    #[tokio::test]
    async fn a_crash_after_the_cognition_append_answers_unconfirmed() {
        let fixture = cognition_fixture().await;
        let identity = identity("cog-post", Family::Cognition);
        let holder = cog_holder();
        let target = cog_target();
        let items = vec![CognitionItem {
            item_id: "c0".to_owned(),
            request: cog_request_parts(&holder, &target),
        }];
        let reasoner = FixedReasoner;
        let policy = AutoPolicy;
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            reasoner: Some(&reasoner),
            policy_hook: Some(&policy),
            ..bare_caps()
        };
        faults::fail_once("cog-post:cog-post");
        let failed = cognition(
            &fixture.workflows,
            &fixture.authority,
            &cog_principal(),
            &identity,
            &items,
            None,
            &caps,
        )
        .await;
        assert!(matches!(failed, SpokeResult::Reject(_)), "{failed:?}");
        assert!(matches!(failed, SpokeResult::Reject(_)), "{failed:?}");
        assert_eq!(cognition_records(&fixture.connection).await, 1);
        let receipt = ok(cognition(
            &fixture.workflows,
            &fixture.authority,
            &cog_principal(),
            &identity,
            &items,
            None,
            &caps,
        )
        .await);
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].reason, "unconfirmed");
        assert_eq!(receipt.incomplete[0].retry, Retry::Never);
        assert_eq!(
            cognition_records(&fixture.connection).await,
            1,
            "no second append"
        );
    }

    #[cfg(feature = "deliberation")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_second_cognition_call_of_one_identity_is_refused_in_flight() {
        let fixture = cognition_fixture().await;
        let identity = identity("cog-inflight", Family::Cognition);
        faults::arm("cog-park:cog-inflight");
        let workflows = Arc::new(fixture.workflows);
        let authority = Arc::new(fixture.authority);
        let task_workflows = Arc::clone(&workflows);
        let task_authority = Arc::clone(&authority);
        let task_identity = identity.clone();
        let running = tokio::spawn(async move {
            let holder = cog_holder();
            let target = cog_target();
            let items = vec![CognitionItem {
                item_id: "c0".to_owned(),
                request: cog_request_parts(&holder, &target),
            }];
            let reasoner = FixedReasoner;
            let policy = AutoPolicy;
            let caps = MindCapabilities {
                services: bare_services(),
                router: None,
                reasoner: Some(&reasoner),
                policy_hook: Some(&policy),
                ..bare_caps()
            };
            cognition(
                &*task_workflows,
                &task_authority,
                &cog_principal(),
                &task_identity,
                &items,
                None,
                &caps,
            )
            .await
        });
        for _ in 0..1_000 {
            if faults::is_parked("cog-park:cog-inflight") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            faults::is_parked("cog-park:cog-inflight"),
            "the first call parked"
        );
        let holder = cog_holder();
        let target = cog_target();
        let items = vec![CognitionItem {
            item_id: "c0".to_owned(),
            request: cog_request_parts(&holder, &target),
        }];
        let reasoner = FixedReasoner;
        let policy = AutoPolicy;
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            reasoner: Some(&reasoner),
            policy_hook: Some(&policy),
            ..bare_caps()
        };
        let second = cognition(
            &*workflows,
            &authority,
            &cog_principal(),
            &identity,
            &items,
            None,
            &caps,
        )
        .await;
        faults::release("cog-park:cog-inflight");
        match second {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason"))
                        .and_then(Value::as_str),
                    Some(BATCH_IN_FLIGHT)
                );
            }
            SpokeResult::Ok(_) => panic!("the second call was admitted"),
        }
        ok(running.await.expect("the parked call"));
    }

    /// The streaming digest answers exactly the bytes the old `Value` representation hashed.
    ///
    /// The reference is the representation this digest replaced: `{"collection":…,"entry":…,
    /// "base":…,"bytes":…}` built as a `serde_json::Value` and folded by the shared JCS helper.
    /// Every shape the envelope admits is covered — an absent collection, an absent base, a
    /// tombstone, ASCII, non-ASCII, JSON escapes, every byte value and a payload large enough that
    /// the old form materialized one number per byte.
    #[test]
    fn the_document_digest_matches_the_value_representation_byte_for_byte() {
        fn legacy(item: &DocumentItem<'_>) -> String {
            let mut entry = serde_json::to_value(&item.entry).expect("the entry");
            if let Some(extensions) = entry.get_mut("extensions").and_then(Value::as_object_mut) {
                extensions.remove("mindcore");
            }
            match jcs_sha256_hex(&json!({
                "collection": item.collection,
                "entry": entry,
                "base": item.base,
                "bytes": item.bytes,
            })) {
                SpokeResult::Ok(digest) => digest,
                SpokeResult::Reject(reject) => panic!("the reference digest: {reject:?}"),
            }
        }

        fn document(entry_id: &str) -> KnowledgeEntry {
            let mut entry: KnowledgeEntry = serde_json::from_value(json!({
                "schema_version": 1,
                "entry_id": entry_id,
                "entry_type": "spec",
                "canonical_name": format!("docs/{entry_id}.md"),
                "status": "confirmed",
                "body": {},
                "extensions": {},
                "source_anchor": {
                    "schema_version": 1,
                    "source_id": format!("docs/{entry_id}"),
                    "extensions": {"mindcore": {"dependencies": []}},
                },
            }))
            .expect("the document entry");
            // The host namespace is stripped by the digest, so it must not change the answer.
            entry.extensions = serde_json::from_value(json!({
                "mindcore": {"request_id": "b.unused", "document": "host only"},
            }))
            .expect("the host extensions");
            entry
        }

        let every_byte: Vec<u8> = (0..=255u8).cycle().take(1024).collect();
        let large: Vec<u8> = (0..200_000u32).map(|index| (index % 251) as u8).collect();
        let cases: Vec<DocumentItem<'_>> = vec![
            // A plain ASCII create: no collection, no base.
            DocumentItem {
                item_id: "alpha".to_owned(),
                entry: document("spec.alpha"),
                collection: None,
                base: None,
                bytes: Some(b"# Alpha\n\nOne line.\n".to_vec()),
            },
            // Non-ASCII source bytes: the envelope only ever sees base64, so the payload is raw.
            DocumentItem {
                item_id: "unicode".to_owned(),
                entry: document("spec.unicode"),
                collection: Some("spc_shared"),
                base: Some(7),
                bytes: Some("Grüße — 日本語 — 🎉\r\n".as_bytes().to_vec()),
            },
            // JSON metacharacters and control bytes in the payload's numeric array.
            DocumentItem {
                item_id: "escapes".to_owned(),
                entry: document("spec.escapes"),
                collection: None,
                base: Some(0),
                bytes: Some(b"\"quoted\" \\ \t \x00 \x1f\n".to_vec()),
            },
            // A tombstone: absent bytes carry no array at all.
            DocumentItem {
                item_id: "gone".to_owned(),
                entry: document("spec.gone"),
                collection: Some("spc_archive"),
                base: Some(3),
                bytes: None,
            },
            // Every byte value, including ones no UTF-8 document could carry.
            DocumentItem {
                item_id: "bytes".to_owned(),
                entry: document("spec.bytes"),
                collection: None,
                base: None,
                bytes: Some(every_byte),
            },
            // A payload large enough that the old form expanded one `Value` per byte.
            DocumentItem {
                item_id: "large".to_owned(),
                entry: document("spec.large"),
                collection: None,
                base: None,
                bytes: Some(large),
            },
        ];

        for item in &cases {
            let streamed = match document_digest(item) {
                SpokeResult::Ok(digest) => digest,
                SpokeResult::Reject(reject) => panic!("{reject:?}"),
            };
            assert_eq!(
                streamed,
                legacy(item),
                "{} keeps the canonical digest bytes",
                item.item_id
            );
            assert_eq!(
                streamed.len(),
                64,
                "{} is lowercase sha256 hex",
                item.item_id
            );
        }
    }
}
