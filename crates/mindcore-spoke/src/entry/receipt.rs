//! The receipt decider: what a `(principal_id, request_id)` write resolved to.
//!
//! [`receipt`] is §2.2 of `write-entry-orchestration.md`: seven durable reads in the spec's order,
//! stopping at the first answer. The order is the contract, not an optimisation — row 1 is why an
//! absent intent is `unknown` even when the store holds a request id's records, row 2 is why a
//! repaired row keeps its answer after every restart, and row 4 is why a decided batch that has not
//! settled is never reported `committed` while a target is unpublished.
//!
//! `committed` and `incomplete` are the only states the row stores. `in_flight` and `unknown` are
//! derived and never written, so a restart can only ever observe the persisted answer.
//!
//! Rows 3 and 5 are read repairs: each writes the terminal receipt (transaction I2) after holding
//! durable proof that *this* request published the target — the request's settled batch record, or
//! the head commit's trailers naming this request and principal (§2.2, "A repair writes only on
//! durable publication evidence"). Intent membership alone is never that proof.

use mindcore_knowledge::store::{AttemptState, GitDocumentStore, SettledRecord, SettledState};
use mindcore_spi::knowledge::{DocumentRef, KnowledgeError};
use mindcore_sqlite::entry::{read_intent, settle_intent, ClaimTarget, ReceiptState, WriteIntent};
use serde::{Deserialize, Serialize};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::SqlitePool;

macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// One target's publication result, in target input order (§2.3).
///
/// A caller branches on `reason`; it never parses prose. The stored `outcomes` column carries
/// exactly this shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub collection: String,
    pub entry_id: String,
    pub published: bool,
    pub version: Option<u64>,
    pub commit: Option<String>,
    pub reason: Option<String>,
}

/// The decider's answer (§2.1).
///
/// The two terminal states travel with their per-target outcomes; `in_flight` and `unknown` carry
/// none, and neither is ever stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Receipt {
    /// Every target the request names is published.
    Committed(Vec<Outcome>),
    /// The batch settled with at least one target unpublished.
    Incomplete(Vec<Outcome>),
    /// A live attempt can still publish this request, or a decided batch has not settled.
    InFlight,
    /// No reservation exists under this principal, no commit matches, and no attempt can publish:
    /// the only state in which a resend is safe.
    Unknown,
}

/// Decide `(principal_id, request_id)` from durable records only, repairing rows 3 and 5.
///
/// The seven reads are the spec's, in its order, each stopping before the next is attempted.
pub async fn receipt(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    principal_id: &str,
    request_id: &str,
) -> SpokeResult<Receipt> {
    // 1. The intent row for this principal's request. An absent key is unknown before the store is
    //    consulted at all: another principal's records under the same id are not this request's.
    let intent = ok!(read_intent(pool, principal_id, request_id).await);
    let Some(intent) = intent else {
        return SpokeResult::Ok(Receipt::Unknown);
    };

    // 2. The persisted receipt wins: a repaired row answers the same state after every restart.
    if let Some(stored) = intent.receipt {
        return SpokeResult::Ok(answer(stored, ok!(stored_outcomes(&intent))));
    }

    // 3. The request's settled batch record: its state and outcomes, repaired into the row.
    let settled = ok!(document(store.settled_outcome(request_id)));
    if let Some(record) = settled {
        let outcomes = ok!(outcomes_from_record(&intent, &record));
        let state = match record.state {
            SettledState::Committed => ReceiptState::Committed,
            SettledState::Incomplete => ReceiptState::Incomplete,
        };
        ok!(repair(pool, &intent, state, &outcomes).await);
        return SpokeResult::Ok(answer(state, outcomes));
    }

    // 4. A decided batch without a settled record is in flight. Answered before row 5, so heads
    //    this request's batch already moved are never reported committed while the batch is open.
    let pending = ok!(document(store.pending_batches()));
    if pending.iter().any(|operation| operation == request_id) {
        return SpokeResult::Ok(Receipt::InFlight);
    }

    // 5. Every target's head commit carrying this request id and principal is proof of a single
    //    publication the row never recorded: committed, repaired into the row.
    if let Some(outcomes) = ok!(head_evidence(store, &intent)) {
        ok!(repair(pool, &intent, ReceiptState::Committed, &outcomes).await);
        return SpokeResult::Ok(Receipt::Committed(outcomes));
    }

    // 6. A live attempt marker can still stage and publish this request, whatever the lease says.
    if let Some(attempt) = intent.attempt.as_deref() {
        if let Some(AttemptState::Live) = ok!(document(store.attempt_state(attempt))) {
            return SpokeResult::Ok(Receipt::InFlight);
        }
    }

    // 7. No marker, or the revoked one: nothing was published and nothing can publish.
    SpokeResult::Ok(Receipt::Unknown)
}

/// The answer named by a stored receipt state.
fn answer(stored: ReceiptState, outcomes: Vec<Outcome>) -> Receipt {
    match stored {
        ReceiptState::Committed => Receipt::Committed(outcomes),
        ReceiptState::Incomplete => Receipt::Incomplete(outcomes),
    }
}

/// The outcomes a settled row carries, parsed back into the §2.3 shape.
fn stored_outcomes(intent: &WriteIntent) -> SpokeResult<Vec<Outcome>> {
    let Some(outcomes) = intent.outcomes.as_deref() else {
        return SpokeResult::Reject(internal_reject(
            "the settled write intent carries no outcomes",
        ));
    };
    match serde_json::from_str::<Vec<Outcome>>(outcomes) {
        Ok(outcomes) => SpokeResult::Ok(outcomes),
        Err(_) => SpokeResult::Reject(internal_reject(
            "the settled write intent carries malformed outcomes",
        )),
    }
}

/// The settled record's outcomes, in the intent's target input order.
///
/// A record names candidates, an intent names targets: a target re-staged twice has two record
/// outcomes, and its honest answer is the published one. A record naming a target the intent never
/// declared is a contradiction rather than an answer.
fn outcomes_from_record(intent: &WriteIntent, record: &SettledRecord) -> SpokeResult<Vec<Outcome>> {
    let declared = |collection: &str, entry_id: &str| {
        intent
            .targets
            .iter()
            .any(|target| target.collection == collection && target.entry_id == entry_id)
    };
    if record
        .outcomes
        .iter()
        .any(|outcome| !declared(&outcome.collection, &outcome.entry_id))
    {
        return SpokeResult::Reject(internal_reject(
            "the settled record names a target the write intent did not declare",
        ));
    }
    let mut outcomes = Vec::with_capacity(intent.targets.len());
    for target in &intent.targets {
        let found = record
            .outcomes
            .iter()
            .filter(|outcome| {
                outcome.collection == target.collection && outcome.entry_id == target.entry_id
            })
            .find(|outcome| outcome.published)
            .or_else(|| {
                record.outcomes.iter().find(|outcome| {
                    outcome.collection == target.collection && outcome.entry_id == target.entry_id
                })
            });
        let Some(found) = found else {
            return SpokeResult::Reject(internal_reject(
                "the settled record names no outcome for a declared target",
            ));
        };
        outcomes.push(Outcome {
            collection: target.collection.clone(),
            entry_id: target.entry_id.clone(),
            published: found.published,
            version: if found.published {
                Some(found.version)
            } else {
                None
            },
            commit: if found.published {
                found.commit.clone()
            } else {
                None
            },
            reason: if found.published {
                None
            } else {
                found.reason.clone()
            },
        });
    }
    SpokeResult::Ok(outcomes)
}

/// Every target's head carrying this request id and principal, or `None` when any one does not.
///
/// `None` is not an error: a target with no head, an unattributed commit, or another request's
/// attribution simply means this row cannot answer committed, and row 6 decides instead.
fn head_evidence(
    store: &GitDocumentStore,
    intent: &WriteIntent,
) -> SpokeResult<Option<Vec<Outcome>>> {
    let mut outcomes = Vec::with_capacity(intent.targets.len());
    for target in &intent.targets {
        let document_ref = DocumentRef {
            collection: target.collection.clone(),
            entry_id: target.entry_id.clone(),
        };
        let Some(head) = ok!(document(store.head_attribution(&document_ref))) else {
            return SpokeResult::Ok(None);
        };
        let Some(attribution) = head.attribution else {
            return SpokeResult::Ok(None);
        };
        if attribution.request_id != intent.request_id
            || attribution.principal != intent.principal_id
        {
            return SpokeResult::Ok(None);
        }
        outcomes.push(Outcome {
            collection: target.collection.clone(),
            entry_id: target.entry_id.clone(),
            published: true,
            version: Some(head.head.version),
            commit: Some(head.commit),
            reason: None,
        });
    }
    SpokeResult::Ok(Some(outcomes))
}

/// Write the terminal receipt and repair the claims the answer proves (transaction I2).
///
/// The published targets are exactly those the outcomes report published; the unpublished ones
/// still hold this request's reservation when the record settles them, and I2 deletes exactly
/// those.
async fn repair(
    pool: &SqlitePool,
    intent: &WriteIntent,
    state: ReceiptState,
    outcomes: &[Outcome],
) -> SpokeResult<()> {
    let published = claim_targets(outcomes, true);
    let unpublished = claim_targets(outcomes, false);
    let outcomes = match serde_json::to_string(outcomes) {
        Ok(encoded) => encoded,
        Err(_) => {
            return SpokeResult::Reject(internal_reject(
                "the receipt outcomes could not be encoded",
            ))
        }
    };
    ok!(settle_intent(
        pool,
        &intent.principal_id,
        &intent.request_id,
        state,
        &outcomes,
        &published,
        &unpublished,
    )
    .await);
    SpokeResult::Ok(())
}

/// The claim addresses of the outcomes reporting `published`.
fn claim_targets(outcomes: &[Outcome], published: bool) -> Vec<ClaimTarget<'_>> {
    outcomes
        .iter()
        .filter(|outcome| outcome.published == published)
        .map(|outcome| ClaimTarget {
            collection: &outcome.collection,
            entry_id: &outcome.entry_id,
        })
        .collect()
}

/// A document-store refusal is an internal failure of the receipt read, not a caller refusal.
fn document<T>(result: Result<T, KnowledgeError>) -> SpokeResult<T> {
    match result {
        Ok(value) => SpokeResult::Ok(value),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the document store could not answer the write receipt: {error}"),
            None,
        ),
    }
}

fn internal_reject(message: &str) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: message.to_string(),
        details: None,
    }
}
