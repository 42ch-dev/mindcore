//! The receipt decider: what a `(principal_id, request_id)` write resolved to.
//!
//! [`receipt`] is §2.2 of `write-entry-orchestration.md`: durable reads in the spec's order,
//! stopping at the first answer. The order is the contract, not an optimisation — row 1 is why an
//! absent intent is `unknown` even when the store holds a record under the same request id, row 2
//! is why a repaired row keeps its answer after every restart, and rows 3/4 read in the opposite
//! order from settlement's writes so a batch settling between the two reads is never missed.
//!
//! Every operation lookup goes through the principal-qualified operation id (§2.5):
//! `enc(principal_id)` + `/` + the fixed 32-character digest of the request id. Two principals may
//! choose one request id, and an address under `settled/` or `batch/` is not ownership — the
//! qualification is what makes row 3's record this principal's record by construction.
//!
//! `committed` and `incomplete` are the only states the row stores. `in_flight` and `unknown` are
//! derived and never written, so a restart can only ever observe the persisted answer.
//!
//! Rows 3 and 5 are read repairs: each writes the terminal receipt (transaction I2) after holding
//! durable proof that *this* request published the target — the request's principal-qualified
//! settled batch record, or a staged candidate commit that is the head or an ancestor of it (§2.2,
//! "A repair writes only on durable publication evidence" and "The publication witness is staged,
//! then proved by reachability"). Intent membership alone is never that proof. Row 5 accepts a
//! superseded publication through the witness recorded at step 4b, and — when no witness row was
//! recorded — through the attribution walk, which is positive evidence only: a match proves the
//! publication, a miss proves nothing and never supports `unknown`. A candidate that is not
//! reachable from the head proves nothing either.
//!
//! The order is §2.2's: the persisted receipt column, then `batch`, the attempt marker, the
//! append-only witness, `settled` last among the store reads, and the intent row after it. The two monotone facts — the
//! settled record and the witness — settle the answer, the marker is read before the witness so a
//! revocation cannot hide a candidate, and the closing row read compares `attempt_seq` so a retry
//! that installed itself during the call answers `in_flight`. A live attempt is not evidence of
//! non-publication.

use crate::knowledge::store::{
    operation_id, AttemptState, GitDocumentStore, OperationId, SettledRecord,
};
use mindcore_spi::knowledge::{DocumentRef, KnowledgeError};
use mindcore_sqlite::entry::{
    read_intent_in, read_staged_commits, settle_intent_with_metadata_on, ClaimTarget,
    DependencyMove, FindingRow, IntentTarget, MetadataRow, ReceiptState, Settlement, StagedCommit,
    WriteIntent,
};
use serde::{Deserialize, Serialize};

use mindcore_sqlite::{ConnectionHandle, ConnectionLease};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};

#[cfg(test)]
use mindcore_sqlite::entry::read_intent;

use super::deps;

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
/// The reads are the spec's, in its order, each stopping before the next is attempted.
pub async fn receipt(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    collection: &str,
    principal_id: &str,
    request_id: &str,
) -> SpokeResult<Receipt> {
    match receipt_with(connection, store, collection, principal_id, request_id).await {
        SpokeResult::Ok((answer, _)) => SpokeResult::Ok(answer),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The same decision, carrying whether **this call** wrote the terminal row.
///
/// A terminal answer with `written == false` means the row was already terminal: this call
/// answered from a receipt a concurrent repair wrote (or from one that was stored before the call
/// began), so a caller that counts settlements must not count it as its own work.
pub async fn receipt_with(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    collection: &str,
    principal_id: &str,
    request_id: &str,
) -> SpokeResult<(Receipt, bool)> {
    // 1. The intent row for this principal's request in this Mind. An absent key is unknown before
    //    the store is consulted at all: another principal's records, and another Mind's row under
    //    the same id, are not this request's.
    let intent = ok!(read_intent_in(connection, collection, principal_id, request_id).await);
    let Some(intent) = intent else {
        return SpokeResult::Ok((Receipt::Unknown, false));
    };
    receipt_of(connection, store, &intent).await
}

/// Where one receipt decision's Git reads run.
///
/// The decider's evidence is one sequence, wherever it executes: an ordinary read offloads it to
/// the host's worker so the awaiting task never blocks, and the release cleanup runs it directly on
/// the worker that already owns Git — never on a queue that worker is occupying.
pub(crate) enum ProofReads<'a> {
    /// Through the host's worker seam.
    Offloaded(&'a GitDocumentStore),
    /// Directly on the calling worker, which owns the Git cleanup around it.
    Direct(&'a GitDocumentStore),
}

impl ProofReads<'_> {
    async fn read<T: Send + 'static>(
        &self,
        job: impl FnOnce(&GitDocumentStore) -> Result<T, KnowledgeError> + Send + 'static,
    ) -> SpokeResult<T> {
        match self {
            Self::Offloaded(store) => document_job(store, job).await,
            Self::Direct(store) => document(job(store)),
        }
    }
}

/// Where a decision's staged witness rows come from.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum WitnessSource<'a> {
    /// Read per target, as an ordinary receipt read always has.
    Live(&'a ConnectionHandle),
    /// Read by the caller's SQL-only preparation, in target order.
    Prepared(&'a [Vec<StagedCommit>]),
}

impl WitnessSource<'_> {
    async fn rows(
        &self,
        index: usize,
        intent: &WriteIntent,
        target: &IntentTarget,
    ) -> SpokeResult<Vec<StagedCommit>> {
        match self {
            Self::Live(connection) => {
                read_staged_commits(
                    connection,
                    &intent.principal_id,
                    &intent.request_id,
                    &target.collection,
                    &target.entry_id,
                )
                .await
            }
            Self::Prepared(rows) => SpokeResult::Ok(rows.get(index).cloned().unwrap_or_default()),
        }
    }
}

/// What the decider's evidence proves, before the caller writes anything.
pub(crate) enum Decision {
    /// The row already carries its terminal receipt.
    Stored(ReceiptState),
    /// A settled batch record decides the row.
    Record(SettledRecord),
    /// The head evidence proves this request published these outcomes.
    Proven(Vec<Outcome>),
    /// A batch is decided or an attempt can still publish.
    InFlight,
    /// No record, no proof, no decision and no live attempt; the caller's closing row read decides.
    Undecided,
}

/// The decider's evidence, over reads the caller places and witness rows it supplies.
pub(crate) async fn decide(
    reads: &ProofReads<'_>,
    witness: &WitnessSource<'_>,
    intent: &WriteIntent,
) -> SpokeResult<Decision> {
    if let Some(stored) = intent.receipt {
        return SpokeResult::Ok(Decision::Stored(stored));
    }
    let scoped = ok!(operation(
        &intent.principal_id,
        &intent.collection,
        &intent.request_id,
    ));
    let legacy = ok!(legacy_operation(&intent.principal_id, &intent.request_id));

    #[cfg(test)]
    gate::park_armed(
        reads.repository_path(),
        &format!("receipt-batch:{}", scoped.key()),
    );
    let operation = ok!(decided_operation(reads, scoped, legacy, &intent.collection).await);
    let decided = ok!(reads
        .read({
            let operation = operation.clone();
            move |store| store.has_batch(&operation)
        })
        .await);
    let live = match intent.attempt.as_deref() {
        Some(attempt) => {
            matches!(
                ok!(reads
                    .read({
                        let attempt = attempt.to_owned();
                        move |store| store.attempt_state(&attempt)
                    })
                    .await),
                Some(AttemptState::Live)
            )
        }
        None => false,
    };
    #[cfg(test)]
    gate::park_armed(
        reads.repository_path(),
        &format!("receipt-marker:{}", operation.key()),
    );

    let evidence = ok!(head_evidence(reads, witness, intent).await);

    #[cfg(test)]
    gate::park_armed(
        reads.repository_path(),
        &format!("receipt-settled:{}", operation.key()),
    );
    let settled = ok!(reads
        .read({
            let operation = operation.clone();
            move |store| store.settled_outcome(&operation)
        })
        .await);

    #[cfg(test)]
    gate::park_armed(
        reads.repository_path(),
        &format!("receipt-closing:{}", operation.key()),
    );

    if let Some(record) = settled {
        return SpokeResult::Ok(Decision::Record(record));
    }
    if let Some(outcomes) = evidence {
        return SpokeResult::Ok(Decision::Proven(outcomes));
    }
    if decided || live {
        return SpokeResult::Ok(Decision::InFlight);
    }
    SpokeResult::Ok(Decision::Undecided)
}

impl ProofReads<'_> {
    #[cfg(test)]
    fn repository_path(&self) -> &std::path::Path {
        match self {
            Self::Offloaded(store) | Self::Direct(store) => store.repository_path(),
        }
    }
}

/// The decider over a row the caller already holds.
///
/// [`receipt_with`] reads the row itself, which is the right shape for a caller that answers from
/// `(principal_id, request_id)` alone. A caller that read the row moments before it decided — the
/// sweeper selects the expired rows and reads each before it may release it — hands that snapshot
/// here instead, so the tenant's single connection answers the row once per pass instead of twice.
/// D41's freshness is untouched: the closing row read compares `attempt_seq`, so a row that moved
/// after the caller's read answers `in_flight` exactly as it would behind a fresh read.
pub(crate) async fn receipt_of(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    intent: &WriteIntent,
) -> SpokeResult<(Receipt, bool)> {
    let reads = ProofReads::Offloaded(store);
    let witness = WitnessSource::Live(connection);
    let decision = match decide(&reads, &witness, intent).await {
        SpokeResult::Ok(decision) => decision,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match decision {
        Decision::Stored(stored) => SpokeResult::Ok((ok!(stored_receipt(stored, intent)), false)),
        Decision::Record(record) => settle_from_record(connection, store, intent, &record).await,
        Decision::Proven(outcomes) => {
            let wrote = ok!(repair(
                connection,
                store,
                intent,
                ReceiptState::Committed,
                &outcomes
            )
            .await);
            SpokeResult::Ok((Receipt::Committed(outcomes), wrote))
        }
        Decision::InFlight => SpokeResult::Ok((Receipt::InFlight, false)),
        Decision::Undecided => {
            let closing = ok!(read_intent_in(
                connection,
                &intent.collection,
                &intent.principal_id,
                &intent.request_id,
            )
            .await);
            if closing.map(|row| row.attempt_seq) != Some(intent.attempt_seq) {
                return SpokeResult::Ok((Receipt::InFlight, false));
            }
            SpokeResult::Ok((Receipt::Unknown, false))
        }
    }
}

/// Answer from a settled batch record, repairing the row before returning.
///
/// `false` on the flag means a concurrent repair won the guarded settle and this call only read
/// the receipt it wrote.
async fn settle_from_record(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    intent: &WriteIntent,
    record: &SettledRecord,
) -> SpokeResult<(Receipt, bool)> {
    let outcomes = ok!(outcomes_from_record(intent, record));
    let state = terminal_state(&outcomes);
    let wrote = ok!(repair(connection, store, intent, state, &outcomes).await);
    SpokeResult::Ok((answer(state, outcomes), wrote))
}

/// Answer an already-persisted terminal receipt without touching Git or writing SQLite.
pub(crate) fn stored_receipt(stored: ReceiptState, intent: &WriteIntent) -> SpokeResult<Receipt> {
    SpokeResult::Ok(answer(stored, ok!(stored_outcomes(intent))))
}

/// The answer named by a stored receipt state.
fn answer(stored: ReceiptState, outcomes: Vec<Outcome>) -> Receipt {
    match stored {
        ReceiptState::Committed => Receipt::Committed(outcomes),
        ReceiptState::Incomplete => Receipt::Incomplete(outcomes),
    }
}

/// The terminal state the assembled target outcomes imply (§2.1).
///
/// A settled record classifies *candidates*; the receipt classifies the request's *targets*. A
/// target re-staged twice can leave a failed candidate beside a published one, and the batch record
/// then reads `incomplete` although every target the request names is published. The state is
/// therefore derived from the assembled outcomes, so the stored receipt and the outcomes it travels
/// with always agree: `committed` exactly when no named target is unpublished.
pub(crate) fn terminal_state(outcomes: &[Outcome]) -> ReceiptState {
    if outcomes.iter().all(|outcome| outcome.published) {
        ReceiptState::Committed
    } else {
        ReceiptState::Incomplete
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
pub(crate) fn outcomes_from_record(
    intent: &WriteIntent,
    record: &SettledRecord,
) -> SpokeResult<Vec<Outcome>> {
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

/// Every target's publication by this request, or `None` when any one target has none.
///
/// Four proofs, consulted in this order — written once, because every caller of the decider must
/// mean the same thing by "this request published":
///
/// 1. The head commit's own attribution naming this request and principal. Attribution is written
///    onto the commit the request staged, and only that request's attempt publishes its own
///    candidates, so a head naming this request is a head this request published. It comes first
///    because the walk in (4) starts at the head's first parent: a publication still **at** the
///    head with no surviving witness row — the single-document path — is invisible to the rest.
/// 2. A recorded witness candidate equal to the head.
/// 3. A recorded witness candidate the head descends from: one ancestry query, however deep the
///    document's history has grown, so supersession cannot erase the proof.
/// 4. The attribution walk bounded by the intent's creation time, the fallback when no witness
///    row survived at all.
///
/// The witness is read per target, and only after the head has declined to prove the target
/// itself — so a failed witness read can never hide a head that proves the publication. It is
/// append-only, and `(base, candidate)` makes the negative answer cheap (§2.2, "The publication witness is staged, then proved by reachability"): `head == base`
/// proves the attempt has not published yet with one ref read and no ancestry query. Every
/// recorded candidate of the target is considered, so a later attempt cannot hide an earlier
/// one's publication.
async fn head_evidence(
    reads: &ProofReads<'_>,
    witness: &WitnessSource<'_>,
    intent: &WriteIntent,
) -> SpokeResult<Option<Vec<Outcome>>> {
    let mut outcomes = Vec::with_capacity(intent.targets.len());
    for (index, target) in intent.targets.iter().enumerate() {
        let document_ref = DocumentRef {
            collection: target.collection.clone(),
            entry_id: target.entry_id.clone(),
        };
        // The head is asked first, and proof 1 first of all: a head that names this request is the
        // publication whether or not any witness row survives. Reading the witness first would let
        // a failed witness read refuse the whole call before a head that proves the target by
        // itself is ever examined.
        let Some(head) = ok!(reads
            .read({
                let document_ref = document_ref.clone();
                move |store| store.head_attribution(&document_ref)
            })
            .await)
        else {
            return SpokeResult::Ok(None);
        };
        let head_self = head.attribution.as_ref().is_some_and(|attribution| {
            attribution.request_id == intent.request_id
                && attribution.principal == intent.principal_id
        });
        if head_self {
            outcomes.push(Outcome {
                collection: target.collection.clone(),
                entry_id: target.entry_id.clone(),
                published: true,
                version: Some(head.head.version),
                commit: Some(head.commit.clone()),
                reason: None,
            });
            continue;
        }
        let witness = ok!(witness.rows(index, intent, target).await);
        let mut publication = None;
        for row in &witness {
            if row.base.as_deref() == Some(head.commit.as_str()) {
                // The attempt staged against exactly this head and has not moved it: not published,
                // and no ancestry query is needed.
                continue;
            }
            if head.commit == row.commit {
                publication = Some((head.head.version, row.commit.clone()));
                break;
            }
            if ok!(reads
                .read({
                    let candidate = row.commit.clone();
                    let head = head.commit.clone();
                    move |store| store.reaches(&candidate, &head)
                })
                .await)
            {
                publication = Some((
                    ok!(reads
                        .read({
                            let commit = row.commit.clone();
                            move |store| store.witness_version(&commit)
                        })
                        .await),
                    row.commit.clone(),
                ));
                break;
            }
        }
        // No witness answered. The fallback is the **no-recorded-witness** path only (D43): the
        // witness is append-only and records every candidate this request staged for the target at
        // step 4b, before any publish, so a recorded set that matched nothing proves this request
        // published nothing here and the walk adds cost without a state it could still explain. A
        // skip row (base == head) is a negative answer, never evidence of publication. Without the
        // walk a write whose I2 never ran and whose witness never survived still answers committed;
        // with one, an unchanged base ends the proof at the base instead of paying up to
        // HISTORY_DEPTH commits per poll.
        let publication = match publication {
            Some(found) => Some(found),
            None if witness.is_empty() => {
                let since = ok!(created_at_seconds(intent));
                ok!(reads
                    .read({
                        let document_ref = document_ref.clone();
                        let request_id = intent.request_id.clone();
                        let principal_id = intent.principal_id.clone();
                        move |store| {
                            store.attributed_ancestor(
                                &document_ref,
                                &request_id,
                                &principal_id,
                                since,
                                HISTORY_DEPTH,
                            )
                        }
                    })
                    .await)
            }
            None => None,
        };
        let Some((version, commit)) = publication else {
            return SpokeResult::Ok(None);
        };
        outcomes.push(Outcome {
            collection: target.collection.clone(),
            entry_id: target.entry_id.clone(),
            published: true,
            version: Some(version),
            commit: Some(commit),
            reason: None,
        });
    }
    SpokeResult::Ok(Some(outcomes))
}

/// How far back the fallback walk reads when no witness was recorded (§2.2). A cap this walk
/// stops at is why a miss proves nothing.
const HISTORY_DEPTH: usize = 64;

/// The intent's creation time, as the bound the fallback walk uses.
fn created_at_seconds(intent: &WriteIntent) -> SpokeResult<i64> {
    match chrono::DateTime::parse_from_rfc3339(&intent.created_at) {
        Ok(at) => SpokeResult::Ok(at.timestamp()),
        Err(_) => SpokeResult::Reject(internal_reject(
            "the write intent's created_at is not a timestamp",
        )),
    }
}

/// The durable decision ref a batch lives under: the Mind-scoped id for a batch decided since the
/// upgrade, the legacy principal-wide id for one decided before it. Reads fall back to the legacy
/// id, so an already-decided batch is still recognized (and never decided a second time).
pub(crate) async fn decided_operation(
    reads: &ProofReads<'_>,
    scoped: OperationId,
    legacy: OperationId,
    collection: &str,
) -> SpokeResult<OperationId> {
    match reads
        .read({
            let scoped = scoped.clone();
            move |store| store.has_batch(&scoped)
        })
        .await
    {
        SpokeResult::Ok(true) => SpokeResult::Ok(scoped),
        SpokeResult::Ok(false) => {
            // The legacy id is principal-wide: another Mind may have decided a batch under the
            // same caller id before the key moved. Follow it only when its own record names this
            // Mind's collection.
            match reads
                .read({
                    let legacy = legacy.clone();
                    move |store| store.batch_collections(&legacy)
                })
                .await
            {
                SpokeResult::Ok(Some(collections)) if collections == [collection] => {
                    SpokeResult::Ok(legacy)
                }
                SpokeResult::Ok(Some(_)) => SpokeResult::Ok(scoped),
                SpokeResult::Ok(None) => {
                    // Settlement moves the decision into its durable record and deletes the
                    // decision ref; the legacy record is still this operation's proof when it
                    // names this Mind.
                    match reads
                        .read({
                            let legacy = legacy.clone();
                            move |store| store.settled_outcome(&legacy)
                        })
                        .await
                    {
                        SpokeResult::Ok(Some(record))
                            if record
                                .outcomes
                                .iter()
                                .all(|outcome| outcome.collection == collection) =>
                        {
                            SpokeResult::Ok(legacy)
                        }
                        SpokeResult::Ok(Some(_)) => SpokeResult::Ok(scoped),
                        SpokeResult::Ok(None) => SpokeResult::Ok(scoped),
                        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                    }
                }
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            }
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The pre-upgrade operation id: the principal and request id, without the target Mind.
fn legacy_operation(principal_id: &str, request_id: &str) -> SpokeResult<OperationId> {
    match operation_id(principal_id, request_id) {
        Ok(operation) => SpokeResult::Ok(operation),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the legacy operation id could not be formed: {error}"),
            None,
        ),
    }
}

/// The principal-qualified operation id every store lookup is addressed by (§2.5).
fn operation(principal_id: &str, collection: &str, request_id: &str) -> SpokeResult<OperationId> {
    match operation_id(
        principal_id,
        &super::intent::operation_request_id(collection, request_id),
    ) {
        Ok(operation) => SpokeResult::Ok(operation),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the write operation id could not be formed: {error}"),
            None,
        ),
    }
}

/// Write the terminal receipt, repair the claims the answer proves, and persist the prepared
/// dependency findings (transaction I2).
///
/// The dependency heads are observed **before** the transaction opens (`tenant-authority.md` §2.1),
/// so I2 performs no Git call and the tenant's single connection is never held across one. The
/// published targets are exactly those the outcomes report published; the unpublished ones still
/// hold this request's reservation when the record settles them, and I2 deletes exactly those.
async fn repair(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    intent: &WriteIntent,
    state: ReceiptState,
    outcomes: &[Outcome],
) -> SpokeResult<bool> {
    // I2 is a mutating statement: the tenant exclusion and the drain registration are taken first,
    // and the Git half plus the settlement run as one surviving job, so a caller that disappears
    // after the worker answered cannot skip the SQL finish. The runtime-free composition has no
    // separate worker — the caller is the host — so it awaits its own SQL with the guards held.
    // The exclusion is acquired first, then the drain registration is taken: a repair queued
    // behind another writer must not hold a registration that blocks shutdown while it waits.
    let exclusion = store.acquire_writer_exclusion().await;
    let ownership = crate::knowledge::store::StoreOwnership {
        registration: store
            .mutating_work_registry()
            .map(|registry| registry.register()),
        exclusion,
    };
    if store
        .services()
        .same_composition(&mindcore_spi::HostServices::single_threaded())
    {
        let _ownership = ownership;
        let moves = ok!(deps::observe_dependency_moves(store, intent).await);
        return settle_proven(connection, intent, state, outcomes, &moves).await;
    }
    let worker_connection = connection.clone();
    let worker_intent = intent.clone();
    let worker_outcomes = outcomes.to_vec();
    let (wrote, _ownership) = match super::git_job(store, move |store| {
        let result = match deps::observe_dependency_moves_sync(store, &worker_intent) {
            SpokeResult::Ok(moves) => super::on_host(store.services(), async move {
                settle_proven(
                    &worker_connection,
                    &worker_intent,
                    state,
                    &worker_outcomes,
                    &moves,
                )
                .await
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        };
        (result, ownership)
    })
    .await
    {
        Ok(pair) => pair,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    match wrote {
        SpokeResult::Ok(wrote) => SpokeResult::Ok(wrote),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Transaction I2 over owned inputs: the terminal receipt, the claims it proves, and the prepared
/// dependency findings.
///
/// The Git half is already observed, so this is SQL only and can travel to the host's executor on
/// its own — the release cleanup submits exactly this after its direct Git segment. `true` means
/// this call wrote the terminal row.
pub(crate) async fn settle_proven(
    connection: &ConnectionHandle,
    intent: &WriteIntent,
    state: ReceiptState,
    outcomes: &[Outcome],
    moves: &[DependencyMove],
) -> SpokeResult<bool> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage_reject(),
    };
    settle_proven_on(&mut lease, intent, state, outcomes, moves).await
}

/// Transaction I2 on a lease the caller already holds.
///
/// The release cleanup and the fence's worker own one connection from `BEGIN` through their last
/// statement, so they run I2 there instead of reacquiring the handle they are holding.
pub(crate) async fn settle_proven_on(
    lease: &mut ConnectionLease,
    intent: &WriteIntent,
    state: ReceiptState,
    outcomes: &[Outcome],
    moves: &[DependencyMove],
) -> SpokeResult<bool> {
    settle_proven_with_metadata_on(lease, intent, state, outcomes, moves, &[]).await
}

/// [`settle_proven_on`] carrying the published documents' metadata rows: the declaration's durable
/// record is written with the receipt that proves the publication, in I2's own transaction.
pub(crate) async fn settle_proven_with_metadata_on(
    lease: &mut ConnectionLease,
    intent: &WriteIntent,
    state: ReceiptState,
    outcomes: &[Outcome],
    moves: &[DependencyMove],
    metadata: &[MetadataRow<'_>],
) -> SpokeResult<bool> {
    let published = claim_targets(outcomes, true);
    let unpublished = claim_targets(outcomes, false);
    let findings: Vec<FindingRow<'_>> = outcomes
        .iter()
        .filter(|outcome| outcome.published)
        .filter_map(|outcome| {
            Some(FindingRow {
                principal_id: &intent.principal_id,
                request_id: &intent.request_id,
                document_collection: &outcome.collection,
                document_entry_id: &outcome.entry_id,
                document_version: outcome.version?,
                document_commit: outcome.commit.as_deref()?,
            })
        })
        .collect();
    let outcomes = match serde_json::to_string(outcomes) {
        Ok(encoded) => encoded,
        Err(_) => {
            return SpokeResult::Reject(internal_reject(
                "the receipt outcomes could not be encoded",
            ))
        }
    };
    let wrote = ok!(settle_intent_with_metadata_on(
        lease,
        &Settlement {
            collection: &intent.collection,
            principal_id: &intent.principal_id,
            request_id: &intent.request_id,
            receipt: state,
            outcomes: &outcomes,
            published: &published,
            unpublished: &unpublished,
            findings: &findings,
            moves,
        },
        metadata,
    )
    .await);
    SpokeResult::Ok(wrote)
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

/// One synchronous Git read for the receipt, run on the host's worker.
async fn document_job<T: Send + 'static>(
    store: &GitDocumentStore,
    job: impl FnOnce(&GitDocumentStore) -> Result<T, KnowledgeError> + Send + 'static,
) -> SpokeResult<T> {
    match super::git_job(store, job).await {
        Ok(Ok(value)) => SpokeResult::Ok(value),
        Ok(Err(error)) => document(Err(error)),
        Err(reject) => SpokeResult::Reject(reject),
    }
}

/// A document-store refusal is an internal failure of the receipt read, not a caller refusal.
fn document<T>(result: Result<T, KnowledgeError>) -> SpokeResult<T> {
    match result {
        Ok(value) => SpokeResult::Ok(value),
        // A blocking job that did not finish keeps the host's own refusal: a replay decision must
        // never read it as "no decision" or as a plain storage sentence.
        Err(error) => match error.host_blocking_refusal() {
            Some(reject) => SpokeResult::Reject(reject),
            None => spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the document store could not answer the write receipt: {error}"),
                None,
            ),
        },
    }
}

pub(crate) fn internal_reject(message: &str) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: message.to_string(),
        details: None,
    }
}

/// The shared refusal for a contended or closed tenant connection.
fn storage_reject<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        "mind storage is unavailable",
        None,
    )
}

/// The test-only per-root park registry shared by receipts, publication and sweep hooks.
#[cfg(test)]
pub(crate) mod gate {
    pub(crate) use crate::spoke::entry::test_gate::*;
}

#[cfg(test)]
mod tests {
    /// Q01-AC26: a replay decision whose probe job did not finish answers the host's own refusal;
    /// it is never read as "no decision" and never flattened into a storage sentence.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn replay_decision_join_failure_is_not_swallowed() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let store = GitDocumentStore::init(temp.path().join("knowledge.git"))
            .expect("a store")
            .with_host_services(crate::spoke::entry::host_fixture::failing());
        let scoped = crate::knowledge::store::operation_id("peer.acme", "req-replay")
            .expect("the scoped operation id");
        let legacy = crate::knowledge::store::operation_id("peer.acme", "req-replay")
            .expect("the legacy operation id");
        let reads = ProofReads::Offloaded(&store);
        let reject = match decided_operation(&reads, scoped, legacy, "mind").await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(operation) => panic!("a failed probe cannot decide: {operation:?}"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the frozen details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }

    use super::*;
    use crate::knowledge::store::Attribution;
    use mindcore_spi::knowledge::{DocumentStore, StageRequest, StagedCandidate};
    use mindcore_sqlite::entry::{
        record_staged_commits, AdmittedTarget, IntentTarget, TargetOperation,
    };
    use mindcore_sqlite::TenantAuthorities;
    use std::sync::Arc;
    use tempfile::TempDir;

    const PRINCIPAL: &str = "peer.acme";
    const COLLECTION: &str = "mind_wren";
    const REQUEST: &str = "req-0001";
    const LEASE: &str = "2030-01-01T00:00:00.000000000Z";

    struct Fixture {
        _temp: TempDir,
        _authorities: Arc<TenantAuthorities>,
        _repos: crate::spoke::entry::TenantRepos,
        db: Arc<mindcore_sqlite::TenantDb>,
        store: Arc<GitDocumentStore>,
    }

    async fn fixture() -> Fixture {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = crate::spoke::entry::TenantRepos::new(Arc::clone(&authorities));
        let db = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        let store = match repos.for_tenant("acme").await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("acme's store: {reject:?}"),
        };
        Fixture {
            _temp: temp,
            _authorities: authorities,
            _repos: repos,
            db,
            store,
        }
    }

    fn attribution(request_id: &str) -> Attribution {
        Attribution {
            principal: PRINCIPAL.to_string(),
            session: "session-7".to_string(),
            request_id: request_id.to_string(),
            digest: "0".repeat(64),
            tool: "knowledge-port".to_string(),
            compiler: "canonical-knowledge/2".to_string(),
            dependencies: Vec::new(),
        }
    }

    async fn admit(connection: &mindcore_sqlite::ConnectionHandle, entry_ids: &[&str]) {
        admit_request(connection, REQUEST, entry_ids).await;
    }

    /// The same admission under a caller's request id: the park points the tests arm are keyed by
    /// the operation id, so concurrent tests must not share one.
    async fn admit_request(
        connection: &mindcore_sqlite::ConnectionHandle,
        request_id: &'static str,
        entry_ids: &[&str],
    ) {
        let digest = "0".repeat(64);
        let targets: Vec<AdmittedTarget<'_>> = entry_ids
            .iter()
            .map(|entry_id| AdmittedTarget {
                collection: COLLECTION,
                entry_id,
                operation: TargetOperation::Create,
            })
            .collect();
        let intent = mindcore_sqlite::entry::NewIntent {
            collection: COLLECTION,
            principal_id: PRINCIPAL,
            request_id,
            session_id: "session-7",
            request_digest: &digest,
            tool: "knowledge-port",
            compiler: "canonical-knowledge/2",
            targets: &targets,
            dependencies: &[],
            lease_expires_at: LEASE,
        };
        let admission = match crate::spoke::entry::intent::admit(connection, &intent).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("admission: {reject:?}"),
        };
        assert_eq!(admission, crate::spoke::entry::intent::Admission::Fresh);
    }

    /// Stage an update against `base`, the shape a second version takes.
    async fn stage_update(
        store: &GitDocumentStore,
        attempt: &mindcore_spi::knowledge::AttemptCredential,
        entry_id: &str,
        request_id: &str,
        variant: &str,
        base: u64,
    ) -> mindcore_spi::knowledge::StagedCandidate {
        let document = DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: entry_id.to_string(),
        };
        store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: &format!("spec/{entry_id}"),
                    bytes: format!("# {entry_id} {variant}\n").as_bytes(),
                    expected_base: Some(base),
                    attempt,
                },
                &attribution(request_id),
            )
            .await
            .expect("stage update")
    }

    async fn stage(
        store: &GitDocumentStore,
        attempt: &mindcore_spi::knowledge::AttemptCredential,
        entry_id: &str,
        request_id: &str,
        variant: &str,
    ) -> mindcore_spi::knowledge::StagedCandidate {
        let document = DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: entry_id.to_string(),
        };
        store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: &format!("spec/{entry_id}"),
                    bytes: format!("# {entry_id} {variant}\n").as_bytes(),
                    expected_base: None,
                    attempt,
                },
                &attribution(request_id),
            )
            .await
            .expect("stage")
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }

    /// One published outcome for the `published` assertions below.
    fn published(entry_id: &str, version: u64, commit: String) -> Outcome {
        Outcome {
            collection: COLLECTION.to_string(),
            entry_id: entry_id.to_string(),
            published: true,
            version: Some(version),
            commit: Some(commit),
            reason: None,
        }
    }

    fn lock(path: &std::path::Path) -> std::path::PathBuf {
        let lock = std::path::PathBuf::from(format!("{}.lock", path.display()));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held elsewhere").expect("lock");
        lock
    }

    fn lock_head(fixture: &Fixture, entry_id: &str) -> std::path::PathBuf {
        // The ref name percent-encodes every byte outside `a-z 0-9 - _`: `spec.b`'s head lives at
        // `spec%2Eb`. A lock on the unencoded name guards nothing.
        let encoded = entry_id.replace('.', "%2E");
        lock(
            &fixture
                .db
                .repo_path
                .join(format!("refs/mindcore/docs/{COLLECTION}/{encoded}/head")),
        )
    }

    /// One intent with two targets and a decided batch whose second target could not publish: its
    /// head ref is locked at decision time, so the decision holds an unpublished outcome. The
    /// no-complete-evidence case the D38 tests need: any target without a proof leaves the whole
    /// witness `None` until settlement runs with the lock released.
    async fn busy_batch_fixture(
        request_id: &'static str,
    ) -> (
        Fixture,
        StagedCandidate,
        StagedCandidate,
        OperationId,
        std::path::PathBuf,
    ) {
        busy_batch_fixture_at(request_id, false).await
    }

    /// The same fixture with the decision written under the pre-upgrade principal-wide operation
    /// id: the intent row is still Mind-scoped, as migration 0017 leaves it, but its durable
    /// decision ref predates the scoped id.
    async fn busy_batch_fixture_at(
        request_id: &'static str,
        legacy: bool,
    ) -> (
        Fixture,
        StagedCandidate,
        StagedCandidate,
        OperationId,
        std::path::PathBuf,
    ) {
        let fixture = fixture().await;
        admit_request(&fixture.db.connection, request_id, &["spec.a", "spec.b"]).await;
        let attempt = fixture.store.begin_attempt().await.expect("attempt");
        let admitted = ["spec.a", "spec.b"]
            .iter()
            .map(|entry_id| AdmittedTarget {
                collection: COLLECTION,
                entry_id,
                operation: TargetOperation::Create,
            })
            .collect::<Vec<_>>();
        let advanced = match mindcore_sqlite::entry::advance_intent(
            &fixture.db.connection,
            PRINCIPAL,
            request_id,
            0,
            &attempt.0,
            LEASE,
            &admitted,
        )
        .await
        {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("advance: {reject:?}"),
        };
        assert_eq!(advanced, Some(1));
        let a = stage(&fixture.store, &attempt, "spec.a", request_id, "a").await;
        let b = stage(&fixture.store, &attempt, "spec.b", request_id, "b").await;
        let operation = match if legacy {
            operation_id(PRINCIPAL, request_id)
        } else {
            operation_id(
                PRINCIPAL,
                &crate::spoke::entry::intent::operation_request_id(COLLECTION, request_id),
            )
        } {
            Ok(operation) => operation,
            Err(error) => panic!("operation id: {error}"),
        };
        let guard = lock_head(&fixture, "spec.b");
        let outcome = fixture
            .store
            .publish_batch_typed(&operation, &attempt, &[a.clone(), b.clone()], None, false)
            .await
            .expect("the decision");
        assert!(
            matches!(
                outcome.outcomes.as_slice(),
                [
                    mindcore_spi::knowledge::PublishOutcome::Published { .. },
                    mindcore_spi::knowledge::PublishOutcome::Unpublished {
                        reason: mindcore_spi::knowledge::UnpublishedReason::RefBusy,
                        ..
                    }
                ]
            ),
            "the locked target stays unpublished: {:?}",
            outcome.outcomes
        );
        (fixture, a, b, operation, guard)
    }

    /// r6: the legacy id is principal-wide, so the fallback follows it only when its own record
    /// names this Mind. A legacy batch in one collection is never selected by another Mind's
    /// request under the same principal and id.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_legacy_decision_is_aliased_only_for_its_own_collection() {
        let fixture = fixture().await;
        let legacy = operation_id(PRINCIPAL, "req-shared").expect("the legacy id");
        let attempt = fixture.store.begin_attempt().await.expect("attempt");
        let candidate = stage(&fixture.store, &attempt, "spec.a", "req-shared", "a").await;
        fixture
            .store
            .publish_batch_typed(&legacy, &attempt, &[candidate], None, false)
            .await
            .expect("the legacy decision");
        let scoped_own = operation_id(
            PRINCIPAL,
            &crate::spoke::entry::intent::operation_request_id(COLLECTION, "req-shared"),
        )
        .expect("the own scoped id");
        let scoped_other = operation_id(
            PRINCIPAL,
            &crate::spoke::entry::intent::operation_request_id("mind:other", "req-shared"),
        )
        .expect("the other scoped id");
        assert_eq!(
            expect_ok(
                decided_operation(
                    &ProofReads::Offloaded(&fixture.store),
                    scoped_own,
                    legacy.clone(),
                    COLLECTION,
                )
                .await,
                "the owning Mind",
            ),
            legacy,
            "the owning Mind follows its legacy decision"
        );
        assert_eq!(
            expect_ok(
                decided_operation(
                    &ProofReads::Offloaded(&fixture.store),
                    scoped_other,
                    legacy,
                    "mind:other",
                )
                .await,
                "another Mind",
            ),
            operation_id(
                PRINCIPAL,
                &crate::spoke::entry::intent::operation_request_id("mind:other", "req-shared")
            )
            .expect("the other scoped id"),
            "another Mind never follows a foreign legacy decision"
        );
        // A new batch in the other Mind under the same principal and request id answers from its
        // own (empty) evidence, never from the foreign legacy decision.
        use mindcore_sqlite::entry::{insert_intent, AdmittedTarget, NewIntent, TargetOperation};
        let other_digest = "9".repeat(64);
        let other_targets = [AdmittedTarget {
            collection: "mind:other",
            entry_id: "spec.a",
            operation: TargetOperation::Create,
        }];
        expect_ok(
            insert_intent(
                &fixture.db.connection,
                &NewIntent {
                    collection: "mind:other",
                    principal_id: PRINCIPAL,
                    request_id: "req-shared",
                    session_id: "s1",
                    request_digest: &other_digest,
                    tool: "knowledge-port",
                    compiler: "canonical-knowledge/2",
                    targets: &other_targets,
                    dependencies: &[],
                    lease_expires_at: "2026-12-03T00:00:00.000Z",
                },
            )
            .await,
            "the other Mind's intent",
        );
        assert_eq!(
            expect_ok(
                receipt(
                    &fixture.db.connection,
                    &fixture.store,
                    "mind:other",
                    PRINCIPAL,
                    "req-shared",
                )
                .await,
                "the other Mind's receipt",
            ),
            Receipt::Unknown,
            "a new batch never inherits a foreign legacy decision"
        );
    }

    /// r5: a batch decided under the pre-upgrade principal-wide operation id is still recognized
    /// after the Mind-scoped key: the receipt answers from that decision, and the decided-batch
    /// roll-forward settles it, exactly as for a scoped decision.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_legacy_decided_batch_is_recognized_and_settled() {
        let request = "req-legacy-decision";
        let (fixture, _a, _b, operation, guard) = busy_batch_fixture_at(request, true).await;
        let scoped = operation_id(
            PRINCIPAL,
            &crate::spoke::entry::intent::operation_request_id(COLLECTION, request),
        )
        .expect("the scoped id");
        assert!(
            fixture
                .store
                .has_batch(&operation)
                .expect("the legacy decision"),
            "the fixture decided under the legacy id"
        );
        assert!(
            !fixture
                .store
                .has_batch(&scoped)
                .expect("the scoped decision"),
            "no scoped decision was written"
        );
        let answer = expect_ok(
            receipt(
                &fixture.db.connection,
                &fixture.store,
                COLLECTION,
                PRINCIPAL,
                request,
            )
            .await,
            "the legacy receipt",
        );
        assert_eq!(
            answer,
            Receipt::InFlight,
            "the found decision with a busy target is in flight, never unknown"
        );
        std::fs::remove_file(&guard).expect("release the head lock");
        assert_eq!(
            fixture.store.settle_pending().expect("the roll-forward"),
            vec![operation],
            "the decided-batch roll-forward follows the legacy decision"
        );
        let settled = expect_ok(
            receipt(
                &fixture.db.connection,
                &fixture.store,
                COLLECTION,
                PRINCIPAL,
                request,
            )
            .await,
            "the settled legacy receipt",
        );
        assert!(
            matches!(&settled, Receipt::Committed(outcomes) if outcomes.iter().all(|outcome| outcome.published)),
            "the legacy batch settles after the roll-forward: {settled:?}"
        );
    }

    /// D38(a): a settlement that lands after the marker read but before the final `settled` read
    /// is answered from its record — and with one target unproven at witness time, it can only be
    /// answered from the record: if the final read were not last, or were skipped, the call would
    /// answer `in_flight` for a batch that settled.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_settlement_landing_before_the_final_settled_read_answers_its_outcome() {
        let request = "req-d38a";
        let (fixture, a, b, operation, guard) = busy_batch_fixture(request).await;
        let connection = fixture.db.connection.clone();
        let store = Arc::clone(&fixture.store);
        let key = format!("receipt-settled:{}", operation.key());
        let root_gate = gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&key);
        let reader = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(receipt_with(
                &connection,
                &store,
                COLLECTION,
                PRINCIPAL,
                request,
            ))
        });

        root_gate.wait_until_parked(&key);
        std::fs::remove_file(&guard).expect("release the head lock");
        assert_eq!(
            fixture.store.settle_pending().expect("settlement"),
            vec![operation]
        );
        root_gate.release(&key);

        let (answer, written) = expect_ok(reader.join().expect("reader"), "the receipt");
        assert_eq!(
            answer,
            Receipt::Committed(vec![
                published("spec.a", 1, a.commit.0.clone()),
                published("spec.b", 1, b.commit.0.clone()),
            ]),
            "the final settled read sees the settlement that landed after the marker"
        );
        assert!(written, "this call is what wrote the receipt");
        let stored = match read_intent(&fixture.db.connection, PRINCIPAL, request).await {
            SpokeResult::Ok(value) => value.expect("the intent"),
            SpokeResult::Reject(reject) => panic!("intent: {reject:?}"),
        };
        assert_eq!(stored.receipt, Some(ReceiptState::Committed));
    }

    /// D38(b): a settlement that lands **after** the final settled read is not guessed at. The
    /// call saw an unpublished target and no record, so it answers `(in_flight, false)` — the
    /// strongest fact its evidence held — and only the next call, reading the record, answers
    /// terminal and writes the receipt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_settlement_missing_the_final_record_answers_in_flight_until_the_next_call() {
        let request = "req-d38b";
        let (fixture, a, b, operation, guard) = busy_batch_fixture(request).await;
        let connection = fixture.db.connection.clone();
        let store = Arc::clone(&fixture.store);
        let key = format!("receipt-closing:{}", operation.key());
        let root_gate = gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&key);
        let reader = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(receipt_with(
                &connection,
                &store,
                COLLECTION,
                PRINCIPAL,
                request,
            ))
        });

        root_gate.wait_until_parked(&key);
        std::fs::remove_file(&guard).expect("release the head lock");
        assert_eq!(
            fixture.store.settle_pending().expect("settlement"),
            vec![operation]
        );
        root_gate.release(&key);

        let (answer, written) = expect_ok(reader.join().expect("reader"), "the receipt");
        assert_eq!(
            (answer, written),
            (Receipt::InFlight, false),
            "the record landed after this call's settled read: the answer is the strongest fact it saw"
        );

        // The next call reads the record and is the one that settles.
        let (answer, written) = expect_ok(
            receipt_with(
                &fixture.db.connection,
                &fixture.store,
                COLLECTION,
                PRINCIPAL,
                request,
            )
            .await,
            "the next read",
        );
        assert_eq!(
            answer,
            Receipt::Committed(vec![
                published("spec.a", 1, a.commit.0.clone()),
                published("spec.b", 1, b.commit.0.clone()),
            ]),
            "only the call that sees the record answers terminal"
        );
        assert!(written, "this call is what wrote the receipt");
        let stored = match read_intent(&fixture.db.connection, PRINCIPAL, request).await {
            SpokeResult::Ok(value) => value.expect("the intent"),
            SpokeResult::Reject(reject) => panic!("intent: {reject:?}"),
        };
        assert_eq!(stored.receipt, Some(ReceiptState::Committed));
    }

    /// D38(c): `unknown` is unreachable while any target's candidate is reachable from its head.
    /// The request publishes v1 (its witness recorded at step 4b), a later request supersedes it
    /// with v2, and the attempt is revoked: the only remaining proof is the reachable candidate, and
    /// the answer is `committed`, never `unknown`.
    #[tokio::test]
    async fn unknown_is_unreachable_while_a_candidate_is_reachable() {
        let fixture = fixture().await;
        admit(&fixture.db.connection, &["spec.policy"]).await;
        let first = fixture.store.begin_attempt().await.expect("attempt");
        let v1 = stage(&fixture.store, &first, "spec.policy", REQUEST, "v1").await;
        let witness_entry = [mindcore_sqlite::entry::StagedCommit {
            collection: COLLECTION.to_string(),
            entry_id: "spec.policy".to_string(),
            base: None,
            commit: v1.commit.0.clone(),
        }];
        assert!(expect_ok(
            record_staged_commits(
                &fixture.db.connection,
                PRINCIPAL,
                REQUEST,
                0,
                &witness_entry
            )
            .await,
            "the witness",
        ));
        fixture
            .store
            .publish(&first, &v1)
            .await
            .expect("publish v1");

        let later = fixture.store.begin_attempt().await.expect("attempt");
        let v2 = stage_update(&fixture.store, &later, "spec.policy", "req-later", "v2", 1).await;
        let v2 = fixture
            .store
            .publish(&later, &v2)
            .await
            .expect("publish v2");
        assert!(v2.version > 1);
        fixture.store.discard(&first).await.expect("the revocation");

        let answer = expect_ok(
            receipt(
                &fixture.db.connection,
                &fixture.store,
                COLLECTION,
                PRINCIPAL,
                REQUEST,
            )
            .await,
            "the receipt",
        );
        assert_ne!(answer, Receipt::Unknown);
        assert_eq!(
            answer,
            Receipt::Committed(vec![published("spec.policy", 1, v1.commit.0.clone())]),
            "a reachable candidate makes unknown unreachable"
        );
    }

    /// D37/D43 with a recorded witness whose base equals the head: the recorded set ends the proof
    /// at the base, so the no-witness fallback walk is never taken and a superseded attribution
    /// below the head cannot resurrect itself as the answer. Without the `witness.is_empty()` guard
    /// the walk runs after the skip row matched nothing, finds this request's v1 (its witness row
    /// was never recorded, the pre-gate shape the fallback exists for), and answers `committed` for
    /// an attempt that has staged against the unchanged head and not published.
    #[tokio::test]
    async fn a_recorded_unchanged_base_ends_the_proof_at_the_base() {
        let fixture = fixture().await;
        admit(&fixture.db.connection, &["spec.policy"]).await;

        // v1 is this request's publication, staged and published directly so no witness row was
        // ever recorded for it; v2 is a later request's supersession, so the head does not carry
        // this request's attribution.
        let first = fixture.store.begin_attempt().await.expect("attempt");
        let v1 = stage(&fixture.store, &first, "spec.policy", REQUEST, "v1").await;
        fixture
            .store
            .publish(&first, &v1)
            .await
            .expect("publish v1");
        let later = fixture.store.begin_attempt().await.expect("attempt");
        let v2 = stage_update(&fixture.store, &later, "spec.policy", "req-later", "v2", 1).await;
        fixture
            .store
            .publish(&later, &v2)
            .await
            .expect("publish v2");
        fixture.store.discard(&first).await.expect("revoke v1");

        // The retry: a live attempt staged against the unchanged head, its witness recorded at
        // step 4b. `(base, candidate)` with `base == head` is the cheap negative answer.
        let attempt = fixture.store.begin_attempt().await.expect("attempt");
        let admitted = [AdmittedTarget {
            collection: COLLECTION,
            entry_id: "spec.policy",
            operation: TargetOperation::Update,
        }];
        let advanced = expect_ok(
            mindcore_sqlite::entry::advance_intent(
                &fixture.db.connection,
                PRINCIPAL,
                REQUEST,
                0,
                &attempt.0,
                LEASE,
                &admitted,
            )
            .await,
            "the retry",
        );
        assert_eq!(advanced, Some(1));
        let v3 = stage_update(&fixture.store, &attempt, "spec.policy", REQUEST, "v3", 2).await;
        let witness = [mindcore_sqlite::entry::StagedCommit {
            collection: COLLECTION.to_string(),
            entry_id: "spec.policy".to_string(),
            base: Some(v2.commit.0.clone()),
            commit: v3.commit.0.clone(),
        }];
        assert!(expect_ok(
            record_staged_commits(&fixture.db.connection, PRINCIPAL, REQUEST, 1, &witness).await,
            "the witness",
        ));

        assert_eq!(
            expect_ok(
                receipt(
                    &fixture.db.connection,
                    &fixture.store,
                    COLLECTION,
                    PRINCIPAL,
                    REQUEST
                )
                .await,
                "the receipt"
            ),
            Receipt::InFlight,
            "the recorded unchanged base is the answer: the live attempt has not published"
        );
    }

    /// The fallback walk is positive evidence only (D43): the fixture publishes a *foreign* request,
    /// so the walk finds no commit carrying this request's attribution and proves nothing. The
    /// answer stays `unknown`, which is the only answer a miss can support.
    #[tokio::test]
    async fn an_intent_with_no_recorded_witness_answers_unknown_after_another_request_published() {
        let fixture = fixture().await;
        admit(&fixture.db.connection, &["spec.a"]).await;
        let attempt = fixture.store.begin_attempt().await.expect("attempt");
        let a = stage(&fixture.store, &attempt, "spec.a", "req-foreign", "a").await;
        fixture
            .store
            .publish(&attempt, &a)
            .await
            .expect("the publish");
        fixture
            .store
            .discard(&attempt)
            .await
            .expect("the revocation");

        assert_eq!(
            match receipt(
                &fixture.db.connection,
                &fixture.store,
                COLLECTION,
                PRINCIPAL,
                REQUEST
            )
            .await
            {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(reject) => panic!("receipt: {reject:?}"),
            },
            Receipt::Unknown,
            "nothing recorded a witness, so nothing proves this request published"
        );
    }

    /// The assembly half of a genuinely unpublished target, which only a concurrent lost swap can
    /// leave behind: the decider emits the reason, derives `incomplete`, and selects the target for
    /// release (the release itself is exercised against a real row in the integration suite).
    #[test]
    fn a_settled_record_with_an_unpublished_target_answers_incomplete() {
        let intent = WriteIntent {
            collection: COLLECTION.to_string(),
            principal_id: PRINCIPAL.to_string(),
            request_id: REQUEST.to_string(),
            session_id: "session-7".to_string(),
            request_digest: "0".repeat(64),
            tool: "knowledge-port".to_string(),
            compiler: "canonical-knowledge/2".to_string(),
            targets: vec![
                IntentTarget {
                    collection: COLLECTION.to_string(),
                    entry_id: "spec.a".to_string(),
                },
                IntentTarget {
                    collection: COLLECTION.to_string(),
                    entry_id: "spec.b".to_string(),
                },
            ],
            dependencies: Vec::new(),
            state: mindcore_sqlite::entry::IntentState::Staging,
            attempt: None,
            attempt_seq: 0,
            lease_expires_at: LEASE.to_string(),
            receipt: None,
            outcomes: None,
            created_at: "2030-01-01T00:00:00.000000000Z".to_string(),
            updated_at: "2030-01-01T00:00:00.000000000Z".to_string(),
        };
        let record: SettledRecord = serde_json::from_value(serde_json::json!({
            "operation_id": "peer%2Eacme/0123456789abcdef0123456789abcdef",
            "attempt": "attempt-1",
            "state": "incomplete",
            "outcomes": [
                {"collection": COLLECTION, "entry_id": "spec.a", "published": true,
                 "version": 1, "commit": "5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a", "reason": null},
                {"collection": COLLECTION, "entry_id": "spec.b", "published": false,
                 "version": 1, "commit": null, "reason": "not_found"}
            ]
        }))
        .expect("settled record");

        let outcomes = match outcomes_from_record(&intent, &record) {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("outcomes: {reject:?}"),
        };
        assert_eq!(
            outcomes,
            vec![
                Outcome {
                    collection: COLLECTION.to_string(),
                    entry_id: "spec.a".to_string(),
                    published: true,
                    version: Some(1),
                    commit: Some("5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a".to_string()),
                    reason: None,
                },
                Outcome {
                    collection: COLLECTION.to_string(),
                    entry_id: "spec.b".to_string(),
                    published: false,
                    version: None,
                    commit: None,
                    reason: Some("not_found".to_string()),
                },
            ]
        );
        assert_eq!(terminal_state(&outcomes), ReceiptState::Incomplete);
        let unpublished = claim_targets(&outcomes, false);
        assert_eq!(unpublished.len(), 1);
        assert_eq!(unpublished[0].entry_id, "spec.b");
    }
}
