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
//! superseded publication through the witness recorded at step 4b (`staged_commits`); there is no
//! secondary history search, so an intent with no recorded candidate answers `unknown` (nothing
//! published through this gate) and a candidate that is not reachable proves nothing.
//!
//! The read order is fixed by §2.2's "A terminal answer is decided after the reads that can change
//! it": the attempt marker first, then `settled`, `batch`, `settled` again, and only then a
//! persist. Settlement writes its record before it revokes the attempt and deletes the decision
//! ref, so that order never observes neither a live attempt nor a durable record.

use mindcore_knowledge::store::{
    operation_id, AttemptState, GitDocumentStore, OperationId, SettledRecord,
};
use mindcore_spi::knowledge::{DocumentRef, KnowledgeError};
use mindcore_sqlite::entry::{
    read_intent, settle_intent, ClaimTarget, FindingRow, ReceiptState, Settlement, WriteIntent,
};
use serde::{Deserialize, Serialize};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::SqlitePool;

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

    let operation = ok!(operation(principal_id, request_id));

    // 3. The attempt marker first. A live marker can still stage and publish this request, so the
    //    answer is `in_flight` and no later record can make it less true. A non-live marker is only
    //    truthful together with the durable records read next: settlement writes its record before
    //    it revokes the attempt, so a revoked marker implies either a settled record or nothing to
    //    find (§2.2, "A terminal answer is decided after the reads that can change it").
    let live = match intent.attempt.as_deref() {
        Some(attempt) => {
            matches!(
                ok!(document(store.attempt_state(attempt))),
                Some(AttemptState::Live)
            )
        }
        None => false,
    };
    #[cfg(test)]
    gate::park_armed(&format!("receipt-attempt:{}", operation.key()));
    if live {
        return SpokeResult::Ok(Receipt::InFlight);
    }
    #[cfg(test)]
    gate::park_armed(&format!("receipt-settled:{}", operation.key()));

    // 4. `settled` → `batch` → `settled` again. Settlement writes the record before it deletes the
    //    decision ref, so this order observes either the record, the decision, or the record that
    //    replaced the decision — never neither.
    if let Some(record) = ok!(document(store.settled_outcome(&operation))) {
        return settle_from_record(pool, store, &intent, &record).await;
    }
    #[cfg(test)]
    gate::park_armed(&format!("receipt-batch:{}", operation.key()));
    let decided = ok!(document(store.has_batch(&operation)));
    if decided {
        return match ok!(document(store.settled_outcome(&operation))) {
            Some(record) => settle_from_record(pool, store, &intent, &record).await,
            None => SpokeResult::Ok(Receipt::InFlight),
        };
    }
    if let Some(record) = ok!(document(store.settled_outcome(&operation))) {
        return settle_from_record(pool, store, &intent, &record).await;
    }

    // 5. Every target resolves to a publication this request made: the head itself, or a candidate
    //    the intent recorded in `staged_commits` that the head equals or descends from.
    if let Some(outcomes) = ok!(head_evidence(store, &intent)) {
        ok!(repair(pool, store, &intent, ReceiptState::Committed, &outcomes).await);
        return SpokeResult::Ok(Receipt::Committed(outcomes));
    }

    // 6/7. The marker is not live and no durable record proves a publication: nothing published
    //      and nothing can publish, which is the only state a resend is safe in.
    SpokeResult::Ok(Receipt::Unknown)
}

/// Answer from a settled batch record, repairing the row before returning.
async fn settle_from_record(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    intent: &WriteIntent,
    record: &SettledRecord,
) -> SpokeResult<Receipt> {
    let outcomes = ok!(outcomes_from_record(intent, record));
    let state = terminal_state(&outcomes);
    ok!(repair(pool, store, intent, state, &outcomes).await);
    SpokeResult::Ok(answer(state, outcomes))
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
fn terminal_state(outcomes: &[Outcome]) -> ReceiptState {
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

/// Every target's publication by this request, or `None` when any one target has none.
///
/// The head is read first, and the head's own attribution is the shortest proof. When it is not
/// this request's, the witness recorded at step 4b decides: a candidate the head equals or descends
/// from is this request's publication, proved by reachability with no depth bound, and its version
/// comes from its own trailers. An intent with no recorded candidate has no secondary search —
/// nothing published through this gate, so `None` stands. `None` is not an error: no head, no
/// attribution, or no reachable candidate simply means this row cannot answer committed, and the
/// not-live marker decides instead.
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
        let head_carries_request = head.attribution.as_ref().is_some_and(|attribution| {
            attribution.request_id == intent.request_id
                && attribution.principal == intent.principal_id
        });
        let publication = if head_carries_request {
            Some((head.head.version, head.commit.clone()))
        } else {
            let mut published = None;
            for candidate in intent.staged_commits.iter().filter(|candidate| {
                candidate.collection == target.collection && candidate.entry_id == target.entry_id
            }) {
                if ok!(document(store.reaches(&candidate.commit, &head.commit))) {
                    published = Some((
                        ok!(document(store.witness_version(&candidate.commit))),
                        candidate.commit.clone(),
                    ));
                    break;
                }
            }
            published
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

/// The principal-qualified operation id every store lookup is addressed by (§2.5).
fn operation(principal_id: &str, request_id: &str) -> SpokeResult<OperationId> {
    match operation_id(principal_id, request_id) {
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
    pool: &SqlitePool,
    store: &GitDocumentStore,
    intent: &WriteIntent,
    state: ReceiptState,
    outcomes: &[Outcome],
) -> SpokeResult<()> {
    // Git first: the moved set is data by the time I2 opens.
    let moves = ok!(deps::observe_dependency_moves(store, intent).await);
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
    ok!(settle_intent(
        pool,
        &Settlement {
            principal_id: &intent.principal_id,
            request_id: &intent.request_id,
            receipt: state,
            outcomes: &outcomes,
            published: &published,
            unpublished: &unpublished,
            findings: &findings,
            moves: &moves,
        },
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

/// A park point for the one interleaving no deterministic fixture can drive: a settlement landing
/// between the decision read and the retained-record read.
#[cfg(test)]
pub(crate) mod gate {
    use std::collections::BTreeSet;
    use std::sync::{Condvar, LazyLock, Mutex};

    #[derive(Default)]
    struct State {
        armed: BTreeSet<String>,
        parked: BTreeSet<String>,
        released: BTreeSet<String>,
    }

    static STATE: LazyLock<(Mutex<State>, Condvar)> =
        LazyLock::new(|| (Mutex::new(State::default()), Condvar::new()));

    fn state() -> &'static (Mutex<State>, Condvar) {
        &STATE
    }

    /// Arm a key: [`park_armed`] blocks at it once, for the test that drives the interleaving.
    pub(crate) fn arm(key: &str) {
        let (lock, wake) = state();
        let mut state = lock.lock().expect("receipt gate");
        state.armed.insert(key.to_string());
        wake.notify_all();
    }

    /// Park here only when the key was armed; every other read passes straight through.
    pub(crate) fn park_armed(key: &str) {
        let (lock, wake) = state();
        let mut state = lock.lock().expect("receipt gate");
        if !state.armed.contains(key) {
            return;
        }
        state.parked.insert(key.to_string());
        wake.notify_all();
        while !state.released.contains(key) {
            state = wake.wait(state).expect("receipt gate");
        }
    }

    /// Block until a thread is parked at this key.
    pub(crate) fn wait_until_parked(key: &str) {
        let (lock, wake) = state();
        let mut state = lock.lock().expect("receipt gate");
        while !state.parked.contains(key) {
            state = wake.wait(state).expect("receipt gate");
        }
    }

    /// Let a parked thread continue.
    pub(crate) fn release(key: &str) {
        let (lock, wake) = state();
        let mut state = lock.lock().expect("receipt gate");
        state.released.insert(key.to_string());
        wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_knowledge::store::Attribution;
    use mindcore_spi::knowledge::{DocumentStore, StageRequest};
    use mindcore_sqlite::entry::{AdmittedTarget, IntentTarget, TargetOperation};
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
        _repos: crate::entry::TenantRepos,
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
        let repos = crate::entry::TenantRepos::new(Arc::clone(&authorities));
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

    async fn admit(pool: &SqlitePool, entry_ids: &[&str]) {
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
            principal_id: PRINCIPAL,
            request_id: REQUEST,
            session_id: "session-7",
            request_digest: &digest,
            tool: "knowledge-port",
            compiler: "canonical-knowledge/2",
            targets: &targets,
            dependencies: &[],
            lease_expires_at: LEASE,
        };
        let admission = match crate::entry::intent::admit(pool, &intent).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("admission: {reject:?}"),
        };
        assert_eq!(admission, crate::entry::intent::Admission::Fresh);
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

    /// The interleaving the read order exists for: the settlement lands after the decision read.
    ///
    /// The commits name another request, so row 5 cannot answer in place of the settled record; the
    /// only correct answer is the record's, never `unknown`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_batch_that_settles_between_the_two_reads_still_answers_its_outcome() {
        let fixture = fixture().await;
        admit(&fixture.db.pool, &["spec.a", "spec.b"]).await;
        let attempt = fixture.store.begin_attempt().await.expect("attempt");
        let a = stage(&fixture.store, &attempt, "spec.a", "req-foreign", "a").await;
        let b = stage(&fixture.store, &attempt, "spec.b", "req-foreign", "b").await;
        let operation = match operation_id(PRINCIPAL, REQUEST) {
            Ok(operation) => operation,
            Err(error) => panic!("operation id: {error}"),
        };
        fixture
            .store
            .publish_batch_typed(&operation, &attempt, &[a.clone(), b.clone()], None, false)
            .await
            .expect("the decision");

        let pool = fixture.db.pool.clone();
        let store = Arc::clone(&fixture.store);
        let key = format!("receipt-batch:{}", operation.key());
        gate::arm(&key);
        let reader = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(receipt(&pool, &store, PRINCIPAL, REQUEST))
        });

        gate::wait_until_parked(&key);
        assert_eq!(
            fixture.store.settle_pending().expect("settlement"),
            vec![operation]
        );
        gate::release(&key);

        let answer = match reader.join().expect("reader") {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("receipt: {reject:?}"),
        };
        assert_eq!(
            answer,
            Receipt::Committed(vec![
                Outcome {
                    collection: COLLECTION.to_string(),
                    entry_id: "spec.a".to_string(),
                    published: true,
                    version: Some(1),
                    commit: Some(a.commit.0.clone()),
                    reason: None,
                },
                Outcome {
                    collection: COLLECTION.to_string(),
                    entry_id: "spec.b".to_string(),
                    published: true,
                    version: Some(1),
                    commit: Some(b.commit.0.clone()),
                    reason: None,
                },
            ])
        );
        let stored = match read_intent(&fixture.db.pool, PRINCIPAL, REQUEST).await {
            SpokeResult::Ok(value) => value.expect("the intent"),
            SpokeResult::Reject(reject) => panic!("intent: {reject:?}"),
        };
        assert_eq!(stored.receipt, Some(ReceiptState::Committed));
    }

    /// D35: with no recorded witness there is no secondary search — the honest answer is `unknown`,
    /// not a bounded walk that ran out of depth.
    #[tokio::test]
    async fn an_intent_without_a_witness_answers_unknown_even_when_the_head_carries_it() {
        let fixture = fixture().await;
        admit(&fixture.db.pool, &["spec.a"]).await;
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
            match receipt(&fixture.db.pool, &fixture.store, PRINCIPAL, REQUEST).await {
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
            staged_commits: Vec::new(),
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
