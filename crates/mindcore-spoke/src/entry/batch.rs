//! The product batch path: one identity per family, one receipt, and the additive entry points
//! that write each family through its delivered boundary.
//!
//! A batch is one admitted operation writing `n` items of **one** family and answering one
//! [`BatchReceipt`] in declared list order
//! (`2026-12-02-batch-production-and-capability-degrade.md`). It adds no fifth boundary and no
//! cross-family transaction. This module holds the identity and receipt algebra (pure) and the
//! per-family drivers; the journal statements live beside the write entry's own
//! (`mindcore_sqlite::batch`).

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use spoke_operations::{
    jcs_sha256_hex, ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::{KnowledgeEntry, Scope};

use mindcore_sqlite::batch::{ItemKey, ItemState, JournalFamily};
use mindcore_sqlite::TenantDb;

use crate::MindKnowledgePort;

/// `details.reason` of a batch whose identity or item list is outside its domain.
pub const BATCH_IDENTITY_INVALID: &str = "BATCH_IDENTITY_INVALID";

/// `details.reason` of a second concurrent submission of one batch identity.
pub const BATCH_IN_FLIGHT: &str = "BATCH_IN_FLIGHT";

/// `details.reason` of a batch identity answered with other bytes.
pub const REQUEST_DIGEST_MISMATCH: &str = "REQUEST_DIGEST_MISMATCH";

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
    authority: &TenantDb,
    principal_id: &str,
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[FactItem],
) -> SpokeResult<BatchReceipt> {
    if identity.family != Family::Facts {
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
    let collection = match mindcore_sqlite::minds::registered_collection(
        &authority.pool,
        scope.scope_id.as_str(),
    )
    .await
    {
        SpokeResult::Ok(Some(collection)) => collection,
        SpokeResult::Ok(None) => return not_authorized(),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let _submission = match submit(submission_key(
        principal_id,
        scope.scope_id.as_str(),
        identity,
    )) {
        SpokeResult::Ok(submission) => submission,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut prepared = Vec::with_capacity(items.len());
    let mut declared = Vec::with_capacity(items.len());
    for (position, item) in items.iter().enumerate() {
        let expected_version = item.base.map_or(1, |base| base + 1);
        let payload_digest = match as_stored_digest(&item.entry) {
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
            item_digest: payload_digest.clone(),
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
        principal_id,
        scope.scope_id.as_str(),
        identity,
        JournalFamily::Facts,
        &declared,
        &prepared,
        &list_digest,
        &authority.pool,
    )
    .await
    {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let rows = match mindcore_sqlite::batch::read_batch(
        &authority.pool,
        principal_id,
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
    let mut committed = Vec::with_capacity(items.len());
    let mut incomplete = Vec::new();
    for (position, item) in items.iter().enumerate() {
        let Some(row) = rows.get(position) else {
            return internal("the journal lost a declared item");
        };
        let key = ItemKey {
            principal_id,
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
                &authority.pool,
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
        let payload_digest = declared[position].item_digest.clone();
        match classify_fact(
            &authority.pool,
            &collection,
            &entry_id,
            expected_version,
            &payload_digest,
        )
        .await
        {
            SpokeResult::Ok(FactClassification::Settled(revision)) => {
                let mut evidence = prepared[position].clone();
                evidence.insert("revision".to_owned(), json!(revision));
                match settle(&authority.pool, &key, ItemState::Settled, &evidence).await {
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
                match settle(&authority.pool, &key, ItemState::Conflict, &evidence).await {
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
                match settle(&authority.pool, &key, ItemState::Unconfirmed, &evidence).await {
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
                        let revision = stored.revision.unwrap_or(expected_version);
                        let mut evidence = prepared[position].clone();
                        evidence.insert("revision".to_owned(), json!(revision));
                        match settle(&authority.pool, &key, ItemState::Settled, &evidence).await {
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
                        match settle(&authority.pool, &key, ItemState::Refused, &evidence).await {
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
    pool: &sqlx::SqlitePool,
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
    match mindcore_sqlite::batch::admit_batch(pool, &rows).await {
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
    pool: &sqlx::SqlitePool,
    key: &mindcore_sqlite::batch::ItemKey<'_>,
    state: ItemState,
    evidence: &Map<String, Value>,
) -> SpokeResult<()> {
    match mindcore_sqlite::batch::settle_item(pool, key, state, evidence).await {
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
    pool: &sqlx::SqlitePool,
    collection: &str,
    entry_id: &str,
    expected_version: u64,
    payload_digest: &str,
) -> SpokeResult<FactClassification> {
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(_) => return internal("mind storage is unavailable"),
    };
    let stored =
        match mindcore_sqlite::batch::read_fact(&mut transaction, collection, entry_id).await {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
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
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        _ => None,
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
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        };
    }
    match ancestor {
        Some(payload) => match stored_digest(&payload) {
            SpokeResult::Ok(digest) if digest == payload_digest => {
                SpokeResult::Ok(FactClassification::Settled(expected_version))
            }
            SpokeResult::Ok(_) => SpokeResult::Ok(FactClassification::Conflict(revision)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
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
    digest(&value)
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

/// One batch document write: one gate request, one decision point, per-target outcomes.
///
/// A refusal before the decision point publishes nothing and is answered as the gate answered it;
/// only `Committed`, `Incomplete`, `InFlight` and the gate's `WRITE_UNSETTLED` build a receipt
/// (`wp1-design.md` §10.1).
pub async fn documents(
    port: &crate::entry::split::SplitKnowledgePort,
    scope: &Scope,
    identity: &BatchIdentity,
    items: &[DocumentItem<'_>],
    dependencies: Option<&Value>,
) -> SpokeResult<BatchReceipt> {
    if identity.family != Family::Documents {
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
    let mut declared = Vec::with_capacity(items.len());
    let mut targets = Vec::with_capacity(items.len());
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
        targets.push(crate::entry::split::DocumentTarget {
            entry: &item.entry,
            collection: item.collection,
            expected_base: item.base,
            bytes: item.bytes.as_deref(),
        });
    }
    let list_digest = match declared_digest(identity, &declared) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let request_id = match identity.request_id(scope.scope_id.as_str(), "") {
        SpokeResult::Ok(request_id) => request_id,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let receipt = match port
        .publish_documents(scope, &request_id, &list_digest, &targets, dependencies)
        .await
    {
        SpokeResult::Ok(receipt) => receipt,
        SpokeResult::Reject(reject)
            if reject.code == SpokeRejectCode::RevisionConflict
                && reject
                    .details
                    .as_ref()
                    .and_then(|details| details.get("reason"))
                    .and_then(Value::as_str)
                    == Some(crate::entry::gate::WRITE_UNSETTLED) =>
        {
            return BatchReceipt::derive(
                identity,
                Mode::Gate,
                items.len(),
                list_digest,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                GateAnswer::Unknown,
            );
        }
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let outcomes = match receipt {
        crate::entry::receipt::Receipt::Committed(outcomes)
        | crate::entry::receipt::Receipt::Incomplete(outcomes) => outcomes,
        crate::entry::receipt::Receipt::InFlight => {
            return BatchReceipt::derive(
                identity,
                Mode::Gate,
                items.len(),
                list_digest,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                GateAnswer::InFlight,
            )
        }
        crate::entry::receipt::Receipt::Unknown => {
            return BatchReceipt::derive(
                identity,
                Mode::Gate,
                items.len(),
                list_digest,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                GateAnswer::Unknown,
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
    BatchReceipt::derive(
        identity,
        Mode::Gate,
        items.len(),
        list_digest,
        committed,
        incomplete,
        Vec::new(),
        GateAnswer::Decided,
    )
}

/// One document's operation digest: what the boundary is asked to write, without the caller's
/// host namespace (`wp1-design.md` §5.2).
fn document_digest(item: &DocumentItem<'_>) -> SpokeResult<String> {
    let mut entry = match serde_json::to_value(&item.entry) {
        Ok(entry) => entry,
        Err(error) => return internal(format!("the entry could not be encoded: {error}")),
    };
    if let Some(extensions) = entry.get_mut("extensions").and_then(Value::as_object_mut) {
        extensions.remove("mindcore");
    }
    digest(&json!({
        "collection": item.collection,
        "entry": entry,
        "base": item.base,
        "bytes": item.bytes,
    }))
}

/// One Memory item a batch captures.
#[derive(Clone, Debug)]
pub struct MemoryItem {
    pub item_id: String,
    pub content: Value,
    pub kind_hint: Option<String>,
    pub occurred_at: Option<String>,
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
    adapter: &crate::MemoryAdapter,
    tx: &mut crate::Tx<'_>,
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
            wire["kind_hint"] = json!(kind_hint);
        }
        if let Some(occurred_at) = &item.occurred_at {
            wire["occurred_at"] = json!(occurred_at);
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
                    "items": wire_items,
                }
            }
        },
    });
    let (stage, _replayed) = match adapter.capture_with_replay(tx, principal, request).await {
        SpokeResult::Ok(stage) => stage,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let body = match stage {
        crate::MemoryStage::Ready(body) => body,
        other => {
            return internal(format!(
                "memory.capture staged an unserveable answer: {other:?}"
            ))
        }
    };
    let Some(rows) = body
        .get("result")
        .and_then(|result| result.get("items"))
        .and_then(Value::as_array)
    else {
        return internal("the capture receipt carries no per-item outcomes");
    };
    let mut committed = Vec::with_capacity(rows.len());
    let mut incomplete = Vec::new();
    let mut skipped = Vec::new();
    for (position, row) in rows.iter().enumerate() {
        let Some(item) = items.get(position) else {
            return internal("the capture receipt names an undeclared item");
        };
        if let Some(candidate_id) = row.get("candidate_id").and_then(Value::as_str) {
            committed.push(CommittedItem {
                position,
                item_id: item.item_id.clone(),
                identity: CommittedIdentity::Candidate {
                    candidate_id: candidate_id.to_owned(),
                },
            });
        } else if let Some(skip) = row.get("skip").and_then(Value::as_object) {
            skipped.push(SkippedItem {
                position,
                item_id: item.item_id.clone(),
                reason: skip
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("drop")
                    .to_owned(),
            });
        } else if let Some(refusal) = row.get("refusal").and_then(Value::as_object) {
            incomplete.push(RefusedItem {
                position,
                item_id: item.item_id.clone(),
                code: refusal
                    .get("code")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                reason: refusal
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("refused")
                    .to_owned(),
                retry: Retry::Alone,
            });
        } else {
            return internal("a capture item outcome names no state");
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

/// One Cognition record a batch appends, in declared order.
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
        return invalid(BATCH_IDENTITY_INVALID, "the batch declares no item");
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
    let collection =
        match mindcore_sqlite::minds::registered_collection(&authority.pool, &space_id).await {
            SpokeResult::Ok(Some(collection)) => collection,
            SpokeResult::Ok(None) => return not_authorized(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
    let _submission = match submit(submission_key(
        principal.principal_id.as_str(),
        &space_id,
        identity,
    )) {
        SpokeResult::Ok(submission) => submission,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let head_before = match carrier_head(&authority.pool, &collection, &holder_id).await {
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
        &authority.pool,
    )
    .await
    {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let rows = match mindcore_sqlite::batch::read_batch(
        &authority.pool,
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
    let mut committed = Vec::new();
    let mut incomplete = Vec::new();
    let mut skipped = Vec::new();
    let mut expected = head_before;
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
                &authority.pool,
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
        let now_head = match carrier_head(&authority.pool, &collection, &holder_id).await {
            SpokeResult::Ok(head) => head,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if now_head != expected {
            let mut evidence = prepared[position].clone();
            evidence.insert("observed_head".to_owned(), json!(now_head));
            match settle(&authority.pool, &key, ItemState::Unconfirmed, &evidence).await {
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
                    match append_seq_of(&authority.pool, &collection, &holder_id, &record_id).await
                    {
                        SpokeResult::Ok(seq) => seq,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                let carrier_revision =
                    match carrier_revision(&authority.pool, &collection, &holder_id).await {
                        SpokeResult::Ok(revision) => revision,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                let mut evidence = prepared[position].clone();
                evidence.insert("written".to_owned(), json!(true));
                evidence.insert("record_id".to_owned(), json!(record_id));
                evidence.insert("append_seq".to_owned(), json!(append_seq));
                evidence.insert("carrier_revision".to_owned(), json!(carrier_revision));
                match settle(&authority.pool, &key, ItemState::Settled, &evidence).await {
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
                match settle_no_write(&authority.pool, &key, &prepared[position], "no_change").await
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
                match settle_no_write(&authority.pool, &key, &prepared[position], "needs_review")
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
                match settle(&authority.pool, &key, ItemState::Refused, &evidence).await {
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

async fn carrier_head(
    pool: &sqlx::SqlitePool,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<u64> {
    let header = match mindcore_sqlite::read_carrier_header(pool, collection, entry_id).await {
        SpokeResult::Ok(header) => header,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    SpokeResult::Ok(header.head_seq.unwrap_or(0).max(0) as u64)
}

async fn carrier_revision(
    pool: &sqlx::SqlitePool,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<u64> {
    match mindcore_sqlite::read_carrier_header(pool, collection, entry_id).await {
        SpokeResult::Ok(header) => SpokeResult::Ok(header.revision),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

async fn append_seq_of(
    pool: &sqlx::SqlitePool,
    collection: &str,
    entry_id: &str,
    record_id: &str,
) -> SpokeResult<u64> {
    let seq: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT append_seq FROM cognition_records \
         WHERE collection = ? AND entry_id = ? AND record_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(record_id)
    .fetch_optional(pool)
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

async fn settle_no_write(
    pool: &sqlx::SqlitePool,
    key: &ItemKey<'_>,
    prepared: &Map<String, Value>,
    verdict: &str,
) -> SpokeResult<()> {
    let mut evidence = prepared.clone();
    evidence.insert("written".to_owned(), json!(false));
    evidence.insert("verdict".to_owned(), json!(verdict));
    settle(pool, key, ItemState::Settled, &evidence).await
}
