//! The daemon sweeper: expired attempts released, decided batches settled
//! (`write-entry-orchestration.md` §5).
//!
//! One pass (§5.2), per tenant in path order: [`GitDocumentStore::settle_pending`] rolls every
//! decided batch forward; then the tenant's expired `staging` intents are read in lease order and
//! each is released ([`release`]) unless a decided batch owns its request. `pass_budget` bounds the
//! releases one pass performs, not the rows it reads: a skipped, failed or not-yet-due row leaves the
//! scan without consuming budget, so a tenant whose first rows are wedged still reaches the ones
//! behind them. The decision is read from the store's own `has_batch` ref before release, so the row
//! is reported as skipped and a later pass settles it; a decided batch is never abandoned.
//!
//! **Wiring is deferred, deliberately.** Nothing constructs a [`Sweeper`] yet: the daemon's periodic
//! task is `knowledge-write-admission` task 6, the plan that follows this one, which owns the
//! per-tenant selection the task needs. This module is the pass that task drives; until it lands, no
//! process runs one, and the gap is stated here rather than implied.
//!
//! [`release`] is the ADR's R1/R2/R3 order and is the same code the retry path calls: revoke the
//! attempt marker, delete the staging set, then transaction I3. R2 runs on every pass, including
//! one whose marker is already revoked, through `discard_staging` (§5.3, "Collection is not
//! revocation"). The intent snapshot the revocation ran against is the one handed to I3's guarded
//! update, so a retry that advanced the row after the observation cannot be released by this pass.
//!
//! The pass is synchronous because the store's settlement path is blocking and §5.4 runs it on
//! `spawn_blocking`; its SQLite reads are awaited through the caller's runtime handle, the same way
//! the runtime facade drives its synchronous admission callbacks.

use std::sync::Arc;
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use mindcore_knowledge::store::{operation_id, AttemptState, GitDocumentStore};
use mindcore_spi::knowledge::{AttemptCredential, DocumentRef, DocumentStore, KnowledgeError};
use mindcore_sqlite::entry::{
    expired_intents_after, publish_claim, read_claim, read_intent, ClaimState, ClaimTarget,
    IntentState, WriteIntent,
};
use mindcore_sqlite::TenantAuthorities;
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::SqlitePool;
use tokio::runtime::Handle;

use super::{intent, TenantRepos};

/// The counts one pass reports (§5.1).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Operation ids settled this pass, in ref order per tenant.
    pub settled: Vec<String>,
    /// Request ids released this pass, in selection order per tenant.
    pub released: Vec<String>,
    /// Request ids this pass left alone, in selection order per tenant: an attempt a decided batch
    /// owns, or one whose release met a busy ref lock and will be retried on the next pass.
    pub skipped: Vec<String>,
    /// Refusals this pass: a tenant's whole pass, or one intent the pass could not release.
    /// Each is logged with its tenant, and a per-intent one names the request id and cause.
    pub failures: usize,
}

/// What one [`release`] did with one intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// R1/R2 revoked the attempt (or none existed) and transaction I3 released the intent.
    Released,
    /// A ref R1/R2 must edit is locked. The stable invariant is that **I3 did not run**: the row
    /// stays `staging` and its claims stay `reserved`. R1 may already have revoked the marker and R2
    /// may have removed earlier staging refs, so Git-side revocation or collection can have
    /// progressed partially; a later pass retries the row. A busy row does not consume the pass
    /// budget (§5.3).
    Skipped,
    /// The row moved before I3 (a retry or another release won), so this pass changed nothing.
    NotReleased,
    /// The row cannot be released by any pass: a target has a head no durable evidence explains.
    /// Everything was left untouched — the attempt may still publish — and the row needs a person.
    NeedsDecision,
    /// This request published a target and its I2 write never landed: the claim is repaired to
    /// `published` and the row stays `staging`, because a released row for a durable publication
    /// would deny its own document. The **next receipt read** finishes the row from the settled
    /// record or the head's attribution (`write-entry-orchestration.md` §2.2 rows 3 and 5), which
    /// is the only writer of a terminal receipt.
    AwaitingReceipt,
}

/// What this request's targets prove, before anything is revoked or released.
///
/// Three answers, because the release has three different obligations: nothing published is free
/// to release, a proven publication must not be released at all, and an unproven head is neither —
/// it needs a person.
enum Evidence {
    /// No target of this request has a head: nothing is published, so I3 may run.
    Nothing,
    /// At least one target's head is this request's publication (settled record or attribution).
    Published,
    /// A head exists that no durable evidence names as this request's.
    Unexplained,
}

/// The daemon's sweeper: one pass over every tenant's authority and document store.
///
/// `ttl` is the attempt lease the daemon grants writes. The row's `lease_expires_at` is absolute,
/// so the pass compares it rather than re-deriving it; the value is kept on the handle so the
/// daemon configures the lease and the sweeper from one place.
#[derive(Clone)]
pub struct Sweeper {
    tenants: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
    ttl: Duration,
    pass_budget: usize,
}

impl Sweeper {
    pub fn new(
        tenants: Arc<TenantAuthorities>,
        repos: Arc<TenantRepos>,
        ttl: Duration,
        pass_budget: usize,
    ) -> Self {
        Self {
            tenants,
            repos,
            ttl,
            pass_budget,
        }
    }

    /// The configured attempt lease.
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// One sweep pass over every opened tenant (§5.2).
    ///
    /// Run this on a blocking thread (`tokio::task::spawn_blocking`): the store's settlement is
    /// blocking, and the pass therefore blocks the thread it runs on. An unreadable authority root
    /// is the pass's only whole-pass refusal; one tenant's refusal is counted in `failures` and the
    /// next tenant still runs.
    pub fn run_once(&self) -> Result<SweepReport, SpokeReject> {
        match Handle::try_current() {
            Ok(handle) => handle.block_on(self.pass()),
            Err(_) => Err(internal(
                "the sweeper needs the daemon's runtime to read the tenant authorities",
            )),
        }
    }

    async fn pass(&self) -> Result<SweepReport, SpokeReject> {
        // List without opening: one tenant that cannot open must not hide the rest (§5.4).
        let tenants = match self.tenants.tenant_names() {
            SpokeResult::Ok(tenants) => tenants,
            SpokeResult::Reject(reject) => return Err(reject),
        };
        let mut report = SweepReport::default();
        for tenant in &tenants {
            if let Err(reject) = self.pass_tenant(tenant, &mut report).await {
                eprintln!("mindcore sweeper: tenant {tenant}: {reject:?}");
                report.failures += 1;
            }
        }
        Ok(report)
    }

    async fn pass_tenant(&self, tenant: &str, report: &mut SweepReport) -> Result<(), SpokeReject> {
        let db = match self.tenants.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return Err(reject),
        };
        let store = match self.repos.for_tenant(tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return Err(reject),
        };
        let settled = match store.settle_pending() {
            Ok(settled) => settled,
            Err(error) => {
                return Err(internal(format!(
                    "the document store could not settle its decided batches: {error}"
                )))
            }
        };
        report
            .settled
            .extend(settled.into_iter().map(|operation| operation.key()));

        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        // The budget pays for release attempts, not for reads: a row skipped as busy is retried on
        // the next pass and does not starve the rows behind it (§5.4). The keyset cursor is the
        // total order the selection already uses.
        let mut cursor: Option<(String, String, String)> = None;
        let mut handled = 0usize;
        while handled < self.pass_budget {
            let remaining = i64::try_from(self.pass_budget - handled).unwrap_or(i64::MAX);
            let rows = match expired_intents_after(
                &db.pool,
                &now,
                cursor.as_ref().map(|(lease, principal, request)| {
                    (lease.as_str(), principal.as_str(), request.as_str())
                }),
                remaining,
            )
            .await
            {
                SpokeResult::Ok(rows) => rows,
                SpokeResult::Reject(reject) => return Err(reject),
            };
            if rows.is_empty() {
                break;
            }
            for (principal_id, request_id, _, lease_expires_at) in rows {
                cursor = Some((lease_expires_at, principal_id.clone(), request_id.clone()));
                let observed = match read_intent(&db.pool, &principal_id, &request_id).await {
                    SpokeResult::Ok(Some(observed)) => observed,
                    SpokeResult::Ok(None) => continue,
                    SpokeResult::Reject(reject) => return Err(reject),
                };
                // Selection and read are two statements; a retry may have advanced the row in
                // between. The advanced row's lease is in the future, so its new attempt is not
                // this pass's to revoke.
                if observed.state != IntentState::Staging || observed.lease_expires_at > now {
                    continue;
                }
                // The decided-batch skip is a ref read, not the store's refusal text: a decision
                // this request owns is settled by a later pass and is never released (§5.2 step 3).
                let operation = match operation_id(&principal_id, &request_id) {
                    Ok(operation) => operation,
                    Err(error) => {
                        return Err(internal(format!(
                            "the write operation id of {request_id} could not be formed: {error}"
                        )))
                    }
                };
                match store.has_batch(&operation) {
                    Ok(true) => {
                        report.skipped.push(request_id);
                        continue;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        return Err(internal(format!(
                            "the decision of {request_id} could not be read: {error}"
                        )))
                    }
                }
                #[cfg(test)]
                gate::park(&format!("sweep:{principal_id}:{request_id}"));
                match release(&db.pool, &store, &observed).await {
                    SpokeResult::Ok(Release::Released) => {
                        report.released.push(request_id);
                        handled += 1;
                    }
                    SpokeResult::Ok(Release::Skipped) => {
                        // A held ref lock is local to this intent: its claims stay reserved and a
                        // later pass retries it, while this pass reaches the rows behind it.
                        report.skipped.push(request_id);
                    }
                    SpokeResult::Ok(Release::NotReleased) => handled += 1,
                    SpokeResult::Ok(Release::NeedsDecision | Release::AwaitingReceipt) => {
                        // A row awaiting its receipt is finished by the next read, not by a pass;
                        // it consumes no budget, so the rows behind it stay reachable.
                        report.skipped.push(request_id);
                        continue;
                    }
                    SpokeResult::Reject(reject) => {
                        // A decision can land between the read above and `discard`; the retried
                        // ref read decides, so a late decision is a skip, and an unexplainable
                        // head is one intent's failure, never a stalled tenant pass.
                        match store.has_batch(&operation) {
                            Ok(true) => {
                                report.skipped.push(request_id);
                                continue;
                            }
                            // One intent with an unexplainable head is that intent's defect, not
                            // the tenant's: counting it and moving on keeps every later expired
                            // intent reachable, where aborting the pass would starve them all.
                            Ok(false) => {
                                eprintln!(
                                    "mindcore sweeper: tenant {tenant}: {request_id} cannot be \
                                     released: {reject:?}"
                                );
                                report.failures += 1;
                                continue;
                            }
                            Err(error) => {
                                return Err(internal(format!(
                                    "the decision of {request_id} could not be re-read: {error}"
                                )))
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Release one observed `staging` intent in the ADR's order (§5.3).
///
/// R1 revokes a live attempt marker through the store's `discard`, which also performs R2. R2 is
/// then run on every path — including a marker that was already revoked or absent — through
/// `discard_staging`: `discard` is terminal on a revoked marker, so only that call can collect a
/// sweep a crashed pass left behind. R3 is transaction I3 over `observed`, never a re-read: the
/// sequence the revocation was based on is the only one the guarded update accepts, so a retry that
/// advanced the row keeps its reservation.
///
/// A `None` attempt never reached the store, so R1/R2 are skipped and R3 alone releases the row. An
/// attempt this store never issued has no marker and no staging set, so nothing can publish and R3
/// is the whole release.
pub async fn release(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    observed: &WriteIntent,
) -> SpokeResult<Release> {
    if observed.state != IntentState::Staging {
        return SpokeResult::Ok(Release::NotReleased);
    }
    // The proof check runs **before** the revocation. A head this request cannot explain refuses the
    // release, and revoking first would leave the row `staging` with its claim reserved, re-selected
    // and re-refused on every pass: the document id would be blocked forever with no automatic exit.
    // Checking first keeps that state observable and leaves the attempt live, so the write that
    // produced the head can still finish.
    match repair_published(pool, store, observed).await {
        SpokeResult::Ok(Evidence::Nothing) => {}
        // A durable publication this request owns is never released. The claim is already repaired,
        // so the read routes to the file store; releasing would mark the row `released` while its
        // document stands, and no later pass could tell the two apart. The attempt is left live:
        // the next receipt read is what finishes the row.
        SpokeResult::Ok(Evidence::Published) => {
            return SpokeResult::Ok(Release::AwaitingReceipt);
        }
        // Nothing is touched: the attempt may still be the one about to publish, so its staging set
        // must survive, and the claim must not move. The row is reported as skipped rather than
        // counted as a failure on every pass — it needs a person, not a retry — and the message
        // names what could not be explained.
        SpokeResult::Ok(Evidence::Unexplained) => {
            eprintln!(
                "mindcore sweeper: {} needs a decision: a target's head names no live request",
                observed.request_id
            );
            return SpokeResult::Ok(Release::NeedsDecision);
        }
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    if let Some(attempt) = &observed.attempt {
        let credential = AttemptCredential(attempt.clone());
        let marker = match store.attempt_state(attempt) {
            Ok(marker) => marker,
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "the attempt of {} could not be read: {error}",
                    observed.request_id
                )))
            }
        };
        if marker == Some(AttemptState::Live) {
            if let Err(error) = store.discard(&credential).await {
                // A held ref lock is not this tenant's failure: I3 did not run, the claims stay
                // reserved, and a later pass retries (§5.3, "A pass must not be starved or aborted").
                // The revocation marker may already be advanced, so the row is not "untouched".
                if matches!(error, KnowledgeError::RefBusy) {
                    return SpokeResult::Ok(Release::Skipped);
                }
                return SpokeResult::Reject(internal(format!(
                    "the attempt of {} could not be revoked: {error}",
                    observed.request_id
                )));
            }
        }
        // R2 on every pass. A concurrent releaser may have revoked the marker between the read
        // above and `discard`, which leaves the staging set of that interrupted sweep to this pass.
        if let Err(error) = store.discard_staging(&credential) {
            if matches!(error, KnowledgeError::RefBusy) {
                return SpokeResult::Ok(Release::Skipped);
            }
            return SpokeResult::Reject(internal(format!(
                "the staging set of {} could not be collected: {error}",
                observed.request_id
            )));
        }
    }
    match intent::release(pool, observed).await {
        SpokeResult::Ok(true) => SpokeResult::Ok(Release::Released),
        SpokeResult::Ok(false) => SpokeResult::Ok(Release::NotReleased),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// R3's head check: repair this request's reservations whose target already has a head.
///
/// A crash between a published compare-and-swap and its I2 repair leaves the claim `reserved`
/// while the head exists. I3 deletes reservations, so the claim must be repaired to `published`
/// first — never deleted (§5.3). The proof is this request's durable evidence: the settled record
/// of its operation, or the head commit's attribution naming this request and principal. A head
/// without either is a state this request cannot explain, so the release is refused rather than
/// silently deleting a live document's reservation.
async fn repair_published(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    observed: &WriteIntent,
) -> SpokeResult<Evidence> {
    let operation = match operation_id(&observed.principal_id, &observed.request_id) {
        Ok(operation) => operation,
        Err(error) => {
            return SpokeResult::Reject(internal(format!(
                "the write operation id of {} could not be formed: {error}",
                observed.request_id
            )))
        }
    };
    let record = match store.settled_outcome(&operation) {
        Ok(record) => record,
        Err(error) => {
            return SpokeResult::Reject(internal(format!(
                "the settled record of {} could not be read: {error}",
                observed.request_id
            )))
        }
    };
    let mut published = false;
    for target in &observed.targets {
        // This request holds a live reservation only while its write can still land; a claim
        // another pass promoted, or one an update legitimately found `published`, is not its own.
        // The reservation is what makes an unexplained head this request's problem.
        let reserved = match read_claim(pool, &target.collection, &target.entry_id).await {
            SpokeResult::Ok(Some(claim)) => {
                claim.state == ClaimState::Reserved
                    && claim.principal_id.as_deref() == Some(observed.principal_id.as_str())
                    && claim.request_id.as_deref() == Some(observed.request_id.as_str())
            }
            SpokeResult::Ok(None) => false,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let document = DocumentRef {
            collection: target.collection.clone(),
            entry_id: target.entry_id.clone(),
        };
        let head = match store.head(&document).await {
            Ok(head) => head,
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "the head of {}/{} could not be read: {error}",
                    target.collection, target.entry_id
                )))
            }
        };
        if head.is_none() {
            continue;
        }
        // Two independent proofs of *this* request's publication: the settled record of its batch,
        // and the head commit's own attribution. Either one means the write landed even though its
        // I2 did not, so the row must not be released.
        let settled = record.as_ref().is_some_and(|record| {
            record.outcomes.iter().any(|outcome| {
                outcome.collection == target.collection
                    && outcome.entry_id == target.entry_id
                    && outcome.published
            })
        });
        let proven = settled
            || match store.head_attribution(&document) {
                Ok(Some(head)) => head.attribution.is_some_and(|attribution| {
                    attribution.request_id == observed.request_id
                        && attribution.principal == observed.principal_id
                }),
                Ok(None) => false,
                Err(error) => {
                    return SpokeResult::Reject(internal(format!(
                        "the attribution of {}/{} could not be read: {error}",
                        target.collection, target.entry_id
                    )))
                }
            };
        if !proven {
            // A head this request never reserved is somebody else's document — an update against a
            // published target is exactly that — so nothing of this request's is out there and the
            // release may proceed. A head behind this request's own reservation is the crash
            // window where the write may have landed without leaving proof.
            if reserved {
                return SpokeResult::Ok(Evidence::Unexplained);
            }
            continue;
        }
        published = true;
        if !reserved {
            // Already repaired by an earlier pass, or by the read that answered the publication.
            continue;
        }
        let claim = ClaimTarget {
            collection: &target.collection,
            entry_id: &target.entry_id,
        };
        match publish_claim(pool, &observed.principal_id, &observed.request_id, &claim).await {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    SpokeResult::Ok(if published {
        Evidence::Published
    } else {
        Evidence::Nothing
    })
}

fn internal(message: impl Into<String>) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: message.into(),
        details: None,
    }
}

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

    /// Arm one park point; a pass reaching it without an arm runs through.
    pub(crate) fn arm(key: &str) {
        let (lock, _) = state();
        lock.lock()
            .expect("sweep gate")
            .armed
            .insert(key.to_string());
    }

    /// Park the calling thread at an armed key until it is released.
    pub(crate) fn park(key: &str) {
        let (lock, wake) = state();
        let mut state = lock.lock().expect("sweep gate");
        if !state.armed.contains(key) {
            return;
        }
        state.parked.insert(key.to_string());
        wake.notify_all();
        while !state.released.contains(key) {
            state = wake.wait(state).expect("sweep gate");
        }
    }

    /// Block until a thread is parked at this key, failing after `timeout`.
    ///
    /// The bound is what keeps a pass that exits before parking from hanging the suite; the
    /// caller releases the key on error, so a parked pass can still finish.
    pub(crate) fn wait_until_parked(key: &str, timeout: std::time::Duration) -> Result<(), String> {
        let (lock, wake) = state();
        let mut state = lock.lock().expect("sweep gate");
        let deadline = std::time::Instant::now() + timeout;
        while !state.parked.contains(key) {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(format!(
                    "no sweep pass reached gate {key} within {timeout:?}"
                ));
            }
            let (next, waited) = wake
                .wait_timeout(state, deadline - now)
                .expect("sweep gate");
            state = next;
            if waited.timed_out() && !state.parked.contains(key) {
                return Err(format!(
                    "no sweep pass reached gate {key} within {timeout:?}"
                ));
            }
        }
        Ok(())
    }

    /// Let a parked thread continue.
    pub(crate) fn release(key: &str) {
        let (lock, wake) = state();
        let mut state = lock.lock().expect("sweep gate");
        state.released.insert(key.to_string());
        wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use mindcore_knowledge::store::{operation_id, AttemptState, Attribution, OperationId};
    use mindcore_spi::knowledge::DocumentStore;
    use mindcore_spi::knowledge::{
        KnowledgeError, PublishOutcome, StageRequest, StagedCandidate, UnpublishedReason,
    };
    use mindcore_sqlite::entry::{
        publish_claim, read_claim, AdmittedTarget, ClaimState, ClaimTarget, NewIntent,
        TargetOperation, WriteIntent,
    };
    use mindcore_sqlite::TenantDb;
    use tempfile::TempDir;

    use crate::entry::receipt::{receipt, Receipt};

    const PRINCIPAL: &str = "peer.acme";
    const COLLECTION: &str = "mind_wren";
    const EXPIRED: &str = "2020-01-01T00:00:00.000000000Z";
    const FUTURE: &str = "2030-01-01T00:00:00.000000000Z";

    struct Tenant {
        db: Arc<TenantDb>,
        store: Arc<GitDocumentStore>,
    }

    struct World {
        _temp: TempDir,
        authorities: Arc<TenantAuthorities>,
        repos: Arc<TenantRepos>,
        tenants: BTreeMap<String, Tenant>,
    }

    async fn world(names: &[&str]) -> World {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        ));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let mut tenants = BTreeMap::new();
        for name in names {
            let db = expect_ok(authorities.for_tenant(name).await, name);
            let store = expect_ok(repos.for_tenant(name).await, name);
            tenants.insert(name.to_string(), Tenant { db, store });
        }
        World {
            _temp: temp,
            authorities,
            repos,
            tenants,
        }
    }

    fn sweeper(world: &World, pass_budget: usize) -> Arc<Sweeper> {
        Arc::new(Sweeper::new(
            Arc::clone(&world.authorities),
            Arc::clone(&world.repos),
            Duration::from_secs(600),
            pass_budget,
        ))
    }

    async fn sweep(sweeper: &Arc<Sweeper>) -> SweepReport {
        let sweeper = Arc::clone(sweeper);
        tokio::task::spawn_blocking(move || match sweeper.run_once() {
            Ok(report) => report,
            Err(reject) => panic!("the sweep: {reject:?}"),
        })
        .await
        .expect("the sweep task")
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }

    fn operation(principal_id: &str, request_id: &str) -> OperationId {
        operation_id(principal_id, request_id).expect("the operation id")
    }

    async fn admit(
        db: &TenantDb,
        principal_id: &str,
        request_id: &str,
        entries: &[&str],
        lease_expires_at: &str,
    ) {
        admit_operation(
            db,
            principal_id,
            request_id,
            entries,
            TargetOperation::Create,
            lease_expires_at,
        )
        .await;
    }

    async fn admit_operation(
        db: &TenantDb,
        principal_id: &str,
        request_id: &str,
        entries: &[&str],
        operation: TargetOperation,
        lease_expires_at: &str,
    ) {
        let digest = "0".repeat(64);
        let targets: Vec<AdmittedTarget<'_>> = entries
            .iter()
            .map(|entry_id| AdmittedTarget {
                collection: COLLECTION,
                entry_id,
                operation,
            })
            .collect();
        let intent = NewIntent {
            principal_id,
            request_id,
            session_id: "session-7",
            request_digest: &digest,
            tool: "knowledge-port",
            compiler: "canonical-knowledge/2",
            targets: &targets,
            dependencies: &[],
            lease_expires_at,
        };
        assert_eq!(
            expect_ok(intent::admit(&db.pool, &intent).await, "the admission"),
            intent::Admission::Fresh
        );
    }

    /// The gate's re-fence: begin an attempt and record it on the intent (I1′).
    async fn begin_attempt(
        db: &TenantDb,
        store: &GitDocumentStore,
        principal_id: &str,
        request_id: &str,
        entries: &[&'static str],
        lease_expires_at: &str,
    ) -> AttemptCredential {
        let attempt = store.begin_attempt().await.expect("attempt");
        let observed = read_row(db, principal_id, request_id).await;
        let targets: Vec<AdmittedTarget<'static>> = entries
            .iter()
            .map(|entry_id| AdmittedTarget {
                collection: COLLECTION,
                entry_id,
                operation: TargetOperation::Create,
            })
            .collect();
        let advanced = expect_ok(
            intent::retry(&db.pool, &observed, &attempt.0, lease_expires_at, &targets).await,
            "the attempt is recorded",
        );
        assert!(advanced.is_some(), "a staging row advances under I1′");
        attempt
    }

    async fn stage(
        store: &GitDocumentStore,
        attempt: &AttemptCredential,
        principal_id: &str,
        request_id: &str,
        entry_id: &str,
    ) -> StagedCandidate {
        let document = mindcore_spi::knowledge::DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: entry_id.to_string(),
        };
        store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: &format!("docs/{entry_id}"),
                    bytes: format!("# {entry_id}\n").as_bytes(),
                    expected_base: None,
                    attempt,
                },
                &Attribution {
                    principal: principal_id.to_string(),
                    session: "session-7".to_string(),
                    request_id: request_id.to_string(),
                    digest: "0".repeat(64),
                    tool: "knowledge-port".to_string(),
                    compiler: "canonical-knowledge/2".to_string(),
                    dependencies: Vec::new(),
                },
            )
            .await
            .expect("stage")
    }

    async fn read_row(db: &TenantDb, principal_id: &str, request_id: &str) -> WriteIntent {
        expect_ok(
            read_intent(&db.pool, principal_id, request_id).await,
            "the write intent",
        )
        .expect("the write intent exists")
    }

    /// The loose ref files below one ref namespace, `.lock` files excluded.
    fn loose_refs(repo_path: &Path, namespace: &str) -> Vec<PathBuf> {
        fn walk(directory: &Path, found: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(directory) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".lock"))
                {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        walk(&repo_path.join(namespace), &mut found);
        found.sort();
        found
    }

    fn staging_refs(tenant: &Tenant) -> Vec<PathBuf> {
        loose_refs(&tenant.db.repo_path, "refs/mindcore/staging")
    }

    fn lock(path: &Path) -> PathBuf {
        let lock = PathBuf::from(format!("{}.lock", path.display()));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held elsewhere").expect("lock");
        lock
    }

    fn lock_head(tenant: &Tenant, entry_id: &str) -> PathBuf {
        lock(
            &tenant
                .db
                .repo_path
                .join(format!("refs/mindcore/docs/{COLLECTION}/{entry_id}/head")),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_expired_undecided_intent_releases_once_and_a_revoked_attempt_is_never_in_flight() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-one", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-one",
            &["alpha"],
            EXPIRED,
        )
        .await;
        stage(&tenant.store, &attempt, PRINCIPAL, "req-one", "alpha").await;
        assert_eq!(staging_refs(tenant).len(), 1, "the candidate is staged");

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(
            report,
            SweepReport {
                settled: Vec::new(),
                released: vec!["req-one".to_string()],
                skipped: Vec::new(),
                failures: 0,
            }
        );
        let released = read_row(&tenant.db, PRINCIPAL, "req-one").await;
        assert_eq!(released.state, IntentState::Released);
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Revoked),
            "R1 rewrote the marker before the row released"
        );
        assert!(
            staging_refs(tenant).is_empty(),
            "R2 deleted the staging set"
        );
        assert!(
            expect_ok(
                read_claim(&tenant.db.pool, COLLECTION, "alpha").await,
                "the claim"
            )
            .is_none(),
            "R3 deleted this request's reservation"
        );
        assert_eq!(
            expect_ok(
                receipt(&tenant.db.pool, &tenant.store, PRINCIPAL, "req-one").await,
                "the receipt"
            ),
            Receipt::Unknown,
            "a revoked attempt is never in_flight"
        );

        // Two passes on one store are idempotent: the second selects nothing and moves nothing.
        let once = read_row(&tenant.db, PRINCIPAL, "req-one").await;
        assert_eq!(sweep(&sweeper(&world, 64)).await, SweepReport::default());
        assert_eq!(read_row(&tenant.db, PRINCIPAL, "req-one").await, once);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn release_collects_an_interrupted_sweep_on_the_next_pass() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-one", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-one",
            &["alpha"],
            EXPIRED,
        )
        .await;
        stage(&tenant.store, &attempt, PRINCIPAL, "req-one", "alpha").await;

        // A held staging lock makes R2 fail after R1 succeeded.
        let staging = staging_refs(tenant);
        assert_eq!(staging.len(), 1);
        let guard = lock(&staging[0]);

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(
            report.failures, 0,
            "a busy ref is a skip, not a tenant failure"
        );
        assert!(report.released.is_empty());
        assert_eq!(report.skipped, vec!["req-one".to_string()]);
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-one").await.state,
            IntentState::Staging,
            "I3 must not run before the revocation completed"
        );
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Revoked),
            "R1 ran before the failing R2"
        );
        assert_eq!(
            staging_refs(tenant),
            staging,
            "R2 failed, so the staging set is still there"
        );

        std::fs::remove_file(&guard).expect("release the staging lock");
        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(report.released, vec!["req-one".to_string()]);
        assert_eq!(report.failures, 0);
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-one").await.state,
            IntentState::Released
        );
        // Collection is not revocation (§5.3, D27): `discard` is terminal on the revoked marker,
        // so the pass re-runs R2 alone through `discard_staging` before R3.
        assert!(
            staging_refs(tenant).is_empty(),
            "the next pass collected the interrupted R2"
        );
        assert_eq!(
            sweep(&sweeper(&world, 64)).await,
            SweepReport::default(),
            "a pass after the release is a no-op"
        );
    }

    /// QC3-2: a held staging lock is local to its intent. The pass skips that row — no tenant
    /// failure, no budget consumed — and still releases the rows behind it in the same pass.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_busy_staging_ref_skips_its_row_and_a_later_row_releases_in_the_same_pass() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        for (request, entry) in [("req-one", "alpha"), ("req-two", "beta")] {
            admit(&tenant.db, PRINCIPAL, request, &[entry], EXPIRED).await;
            let attempt = begin_attempt(
                &tenant.db,
                &tenant.store,
                PRINCIPAL,
                request,
                &[entry],
                EXPIRED,
            )
            .await;
            stage(&tenant.store, &attempt, PRINCIPAL, request, entry).await;
        }

        // Hold the first row's staging ref: R1 succeeds, R2 answers busy for that row alone.
        let first_attempt = read_row(&tenant.db, PRINCIPAL, "req-one")
            .await
            .attempt
            .expect("the first attempt");
        let locked = staging_refs(tenant)
            .into_iter()
            .find(|path| {
                path.to_string_lossy()
                    .contains(&format!("/{first_attempt}/"))
            })
            .expect("the first row's candidate");
        let guard = lock(&locked);

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(
            report,
            SweepReport {
                settled: Vec::new(),
                released: vec!["req-two".to_string()],
                skipped: vec!["req-one".to_string()],
                failures: 0,
            },
            "the busy row is skipped and the later row releases in the same pass"
        );
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-one").await.state,
            IntentState::Staging,
            "the busy row keeps its reservation for a later pass"
        );
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-two").await.state,
            IntentState::Released
        );
        assert!(
            expect_ok(
                read_claim(&tenant.db.pool, COLLECTION, "alpha").await,
                "the busy row's claim"
            )
            .is_some(),
            "nothing released a claim the busy row still owns"
        );
        std::fs::remove_file(&guard).expect("release the staging lock");
        assert_eq!(
            sweep(&sweeper(&world, 64)).await.released,
            vec!["req-one".to_string()],
            "the next pass releases the row the lock blocked"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_decided_batch_is_skipped_while_busy_and_settles_exactly_once() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let entries = ["alpha", "beta"];
        admit(&tenant.db, PRINCIPAL, "req-batch", &entries, EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-batch",
            &entries,
            EXPIRED,
        )
        .await;
        let alpha = stage(&tenant.store, &attempt, PRINCIPAL, "req-batch", "alpha").await;
        let beta = stage(&tenant.store, &attempt, PRINCIPAL, "req-batch", "beta").await;
        let operation = operation(PRINCIPAL, "req-batch");

        // One target cannot move while its head is locked, so the batch decides but does not
        // settle: the decision ref is retained, which is the state settlement owns.
        let guard = lock_head(tenant, "beta");
        let outcome = tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[alpha, beta], None, false)
            .await
            .expect("the decision");
        assert!(
            outcome.outcomes.iter().any(|outcome| matches!(
                outcome,
                PublishOutcome::Unpublished {
                    reason: UnpublishedReason::RefBusy,
                    ..
                }
            )),
            "the locked target stays unpublished: {:?}",
            outcome.outcomes
        );
        assert_eq!(
            tenant.store.pending_batches().expect("pending"),
            vec![operation.clone()]
        );

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(report.settled, Vec::<String>::new(), "a busy batch waits");
        assert_eq!(report.skipped, vec!["req-batch".to_string()]);
        assert!(
            report.released.is_empty(),
            "a decided batch is never released"
        );
        assert_eq!(report.failures, 0);
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-batch").await.state,
            IntentState::Staging
        );
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Live),
            "the decided-batch skip never enters release, so the marker stays live"
        );
        assert_eq!(
            tenant.store.pending_batches().expect("pending"),
            vec![operation.clone()]
        );

        std::fs::remove_file(&guard).expect("release the head lock");
        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(report.settled, vec![operation.key()]);
        // Settlement published the busy target, so the row now has durable publication evidence:
        // the pass repairs the claim and leaves the row for its receipt read, never releases it.
        assert!(
            report.released.is_empty(),
            "a released row for a durable publication denies its document"
        );
        assert_eq!(report.skipped, vec!["req-batch".to_string()]);
        assert!(tenant.store.pending_batches().expect("pending").is_empty());
        assert!(
            tenant
                .store
                .settled_outcome(&operation)
                .expect("settled")
                .is_some(),
            "the batch settled"
        );
        let awaiting = read_row(&tenant.db, PRINCIPAL, "req-batch").await;
        assert_eq!(awaiting.state, IntentState::Staging);
        assert_eq!(awaiting.receipt, None, "a pass writes no terminal receipt");

        // The first pass settled the decision, so a second one settles nothing; the row is still
        // awaiting its receipt, and no pass releases it.
        let again = sweep(&sweeper(&world, 64)).await;
        assert_eq!(again.settled, Vec::<String>::new());
        assert!(
            again.released.is_empty(),
            "the row is never released while its publication stands: {again:?}"
        );
        assert_eq!(again.skipped, vec!["req-batch".to_string()]);

        // The read repair finishes the row.
        assert!(matches!(
            expect_ok(
                receipt(&tenant.db.pool, &tenant.store, PRINCIPAL, "req-batch").await,
                "the receipt"
            ),
            Receipt::Committed(_)
        ));
        let settled = read_row(&tenant.db, PRINCIPAL, "req-batch").await;
        assert_eq!(settled.state, IntentState::Settled);
        assert_eq!(sweep(&sweeper(&world, 64)).await, SweepReport::default());
        assert!(tenant
            .store
            .settled_outcome(&operation)
            .expect("settled")
            .is_some());
        assert_eq!(read_row(&tenant.db, PRINCIPAL, "req-batch").await, settled);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn discard_staging_refuses_a_live_marker_and_is_idempotent_on_an_empty_set() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let attempt = tenant.store.begin_attempt().await.expect("attempt");
        stage(&tenant.store, &attempt, PRINCIPAL, "req-live", "alpha").await;

        assert_eq!(
            tenant.store.discard_staging(&attempt),
            Err(KnowledgeError::InvalidDocument(
                "attempt is live".to_owned()
            )),
            "a live attempt's staging set belongs to a write that can still publish"
        );
        assert_eq!(staging_refs(tenant).len(), 1, "nothing was deleted");
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Live),
            "the marker was not touched"
        );
        assert_eq!(
            tenant
                .store
                .discard_staging(&AttemptCredential("never-issued".to_owned())),
            Ok(()),
            "an absent marker has no staging set to collect"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_budget_and_the_lease_order_are_per_tenant() {
        let world = world(&["acme", "globex"]).await;
        let acme = &world.tenants["acme"];
        let globex = &world.tenants["globex"];
        admit(&acme.db, PRINCIPAL, "req-a", &["alpha"], EXPIRED).await;
        admit(&acme.db, PRINCIPAL, "req-b", &["beta"], EXPIRED).await;
        admit(&acme.db, PRINCIPAL, "req-live", &["gamma"], FUTURE).await;
        admit(&globex.db, PRINCIPAL, "req-g", &["alpha"], EXPIRED).await;

        let sweeper = sweeper(&world, 1);
        assert_eq!(
            sweep(&sweeper).await.released,
            vec!["req-a".to_string(), "req-g".to_string()],
            "one row per tenant per pass, tenants in path order"
        );
        assert_eq!(
            sweep(&sweeper).await.released,
            vec!["req-b".to_string()],
            "the next pass continues the tenant's own order"
        );
        assert_eq!(sweep(&sweeper).await, SweepReport::default());
        assert_eq!(
            read_row(&acme.db, PRINCIPAL, "req-live").await.state,
            IntentState::Staging,
            "a lease in the future is not expired"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_release_off_a_superseded_snapshot_releases_nothing() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-one", &["alpha"], EXPIRED).await;
        let first = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-one",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let observed = read_row(&tenant.db, PRINCIPAL, "req-one").await;

        // A retry advances the row to a new attempt after the release decided from the snapshot.
        let second = tenant.store.begin_attempt().await.expect("attempt");
        let targets = [AdmittedTarget {
            collection: COLLECTION,
            entry_id: "alpha",
            operation: TargetOperation::Create,
        }];
        assert_eq!(
            expect_ok(
                intent::retry(&tenant.db.pool, &observed, &second.0, FUTURE, &targets).await,
                "the retry"
            ),
            Some(2)
        );

        assert_eq!(
            expect_ok(
                release(&tenant.db.pool, &tenant.store, &observed).await,
                "the stale release"
            ),
            Release::NotReleased,
            "I3 is guarded by the observed sequence, never a re-read"
        );
        let row = read_row(&tenant.db, PRINCIPAL, "req-one").await;
        assert_eq!(row.state, IntentState::Staging);
        assert_eq!(row.attempt.as_deref(), Some(second.0.as_str()));
        assert_eq!(
            tenant.store.attempt_state(&first.0).expect("marker"),
            Some(AttemptState::Revoked),
            "R1 acted on the observed attempt"
        );
        assert_eq!(
            tenant.store.attempt_state(&second.0).expect("marker"),
            Some(AttemptState::Live),
            "the newer attempt was not revoked"
        );
        assert!(
            expect_ok(
                read_claim(&tenant.db.pool, COLLECTION, "alpha").await,
                "the claim"
            )
            .is_some(),
            "the newer attempt keeps its reservation"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_published_targets_reservation_is_repaired_not_deleted() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let entries = ["alpha", "beta"];
        admit(&tenant.db, PRINCIPAL, "req-crash", &entries, EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-crash",
            &entries,
            EXPIRED,
        )
        .await;
        let alpha = stage(&tenant.store, &attempt, PRINCIPAL, "req-crash", "alpha").await;
        let beta = stage(&tenant.store, &attempt, PRINCIPAL, "req-crash", "beta").await;
        let operation = operation(PRINCIPAL, "req-crash");

        // The crash shape: both heads moved, no settled record, both claims still reserved.
        let outcome = tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[alpha, beta], None, false)
            .await
            .expect("the decision");
        assert!(outcome.is_committed());
        assert!(tenant
            .store
            .settled_outcome(&operation)
            .expect("settled")
            .is_none());
        for entry_id in entries {
            assert_eq!(
                expect_ok(
                    read_claim(&tenant.db.pool, COLLECTION, entry_id).await,
                    "the claim"
                )
                .expect("the claim")
                .state,
                ClaimState::Reserved
            );
        }

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(report.settled, vec![operation.key()]);
        assert!(
            report.released.is_empty(),
            "the publication is durable, so the row is never released: {report:?}"
        );
        assert_eq!(report.skipped, vec!["req-crash".to_string()]);
        for entry_id in entries {
            let claim = expect_ok(
                read_claim(&tenant.db.pool, COLLECTION, entry_id).await,
                "the claim survives the release",
            )
            .expect("the claim survives the release");
            assert_eq!(claim.state, ClaimState::Published, "{entry_id}");
            assert!(claim.principal_id.is_none() && claim.request_id.is_none());
        }
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-crash").await.state,
            IntentState::Staging,
            "the row awaits its receipt, it is not released"
        );
        assert!(matches!(
            expect_ok(
                receipt(&tenant.db.pool, &tenant.store, PRINCIPAL, "req-crash").await,
                "the receipt"
            ),
            Receipt::Committed(_)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_unopenable_tenant_does_not_abort_the_pass() {
        let world = world(&["zulu"]).await;
        // A tenant that sorts first and cannot open: its authority file is not a database.
        let broken = world._temp.path().join("root/tenants/aaa");
        std::fs::create_dir_all(&broken).expect("the broken tenant directory");
        std::fs::write(broken.join("authority.sqlite3"), b"not a database").expect("garbage");
        admit(
            &world.tenants["zulu"].db,
            PRINCIPAL,
            "req-z",
            &["alpha"],
            EXPIRED,
        )
        .await;

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(report.failures, 1, "the broken tenant is one failure");
        assert_eq!(
            report.released,
            vec!["req-z".to_string()],
            "the pass continues with the tenant after the broken one"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn busy_skips_do_not_consume_the_budget() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let mut guards = Vec::new();
        for (entry_id, request_id) in [
            ("busy-a", "req-a"),
            ("busy-b", "req-b"),
            ("busy-c", "req-c"),
        ] {
            admit(&tenant.db, PRINCIPAL, request_id, &[entry_id], EXPIRED).await;
            let attempt = begin_attempt(
                &tenant.db,
                &tenant.store,
                PRINCIPAL,
                request_id,
                &[entry_id],
                EXPIRED,
            )
            .await;
            let candidate = stage(&tenant.store, &attempt, PRINCIPAL, request_id, entry_id).await;
            let operation = operation(PRINCIPAL, request_id);
            let guard = lock_head(tenant, entry_id);
            let outcome = tenant
                .store
                .publish_batch_typed(&operation, &attempt, &[candidate], None, false)
                .await
                .expect("the decision");
            assert!(matches!(
                outcome.outcomes.as_slice(),
                [PublishOutcome::Unpublished {
                    reason: UnpublishedReason::RefBusy,
                    ..
                }]
            ));
            guards.push(guard);
        }
        admit(&tenant.db, PRINCIPAL, "req-d", &["free"], EXPIRED).await;

        let report = sweep(&sweeper(&world, 2)).await;
        assert_eq!(
            report.skipped,
            vec![
                "req-a".to_string(),
                "req-b".to_string(),
                "req-c".to_string()
            ],
            "three busy records exceed the budget without consuming it"
        );
        assert_eq!(
            report.released,
            vec!["req-d".to_string()],
            "the row behind the busy ones is handled in the same pass"
        );
        assert_eq!(report.failures, 0);
        assert_eq!(guards.len(), 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_decision_landing_after_the_read_is_skipped() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let entries = ["alpha", "beta"];
        admit(&tenant.db, PRINCIPAL, "req-late", &entries, EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-late",
            &entries,
            EXPIRED,
        )
        .await;
        let alpha = stage(&tenant.store, &attempt, PRINCIPAL, "req-late", "alpha").await;
        let beta = stage(&tenant.store, &attempt, PRINCIPAL, "req-late", "beta").await;
        let operation = operation(PRINCIPAL, "req-late");

        // Park the pass after its batch read, decide the batch, then let it continue into release.
        let key = format!("sweep:{PRINCIPAL}:req-late");
        gate::arm(&key);
        let sweeper = sweeper(&world, 64);
        let running = tokio::task::spawn_blocking(move || match sweeper.run_once() {
            Ok(report) => report,
            Err(reject) => panic!("the sweep: {reject:?}"),
        });
        if let Err(error) = gate::wait_until_parked(&key, Duration::from_secs(10)) {
            gate::release(&key);
            panic!("{error}");
        }
        // Release before asserting: a failed decision must not leave the parked pass running.
        let decided = tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[alpha, beta], None, false)
            .await;
        gate::release(&key);
        decided.expect("the late decision");

        let report = running.await.expect("the sweep task");
        assert_eq!(report.skipped, vec!["req-late".to_string()]);
        assert!(report.released.is_empty());
        assert_eq!(report.failures, 0, "a late decision is not a failure");
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-late").await.state,
            IntentState::Staging
        );
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Live),
            "release never revoked the attempt it could not release"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_expired_update_to_a_published_target_releases_without_a_proof_check() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        // Seed: alpha is published by another request and its claim is repaired to published (the
        // shape I1+I2 leave behind), so an update legitimately targets it without a reservation.
        admit(&tenant.db, PRINCIPAL, "req-seed", &["alpha"], FUTURE).await;
        let attempt = tenant.store.begin_attempt().await.expect("attempt");
        let candidate = stage(&tenant.store, &attempt, PRINCIPAL, "req-seed", "alpha").await;
        tenant
            .store
            .publish(&attempt, &candidate)
            .await
            .expect("publish");
        expect_ok(
            publish_claim(
                &tenant.db.pool,
                PRINCIPAL,
                "req-seed",
                &ClaimTarget {
                    collection: COLLECTION,
                    entry_id: "alpha",
                },
            )
            .await,
            "the seeded claim",
        );
        admit_operation(
            &tenant.db,
            PRINCIPAL,
            "req-update",
            &["alpha"],
            TargetOperation::Update,
            EXPIRED,
        )
        .await;

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(report.failures, 0, "a published target needs no proof here");
        assert_eq!(report.released, vec!["req-update".to_string()]);
        let claim = expect_ok(
            read_claim(&tenant.db.pool, COLLECTION, "alpha").await,
            "the claim",
        )
        .expect("the claim");
        assert_eq!(claim.state, ClaimState::Published);
        assert!(claim.principal_id.is_none() && claim.request_id.is_none());
        assert!(tenant
            .store
            .head(&mindcore_spi::knowledge::DocumentRef {
                collection: COLLECTION.to_string(),
                entry_id: "alpha".to_string(),
            })
            .await
            .expect("head")
            .is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_expired_create_with_a_head_and_no_proof_is_skipped_not_retried_forever() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-ghost", &["alpha"], EXPIRED).await;
        // A head appears under another request's attribution while req-ghost holds the reservation.
        let attempt = tenant.store.begin_attempt().await.expect("attempt");
        let candidate = stage(&tenant.store, &attempt, PRINCIPAL, "req-foreign", "alpha").await;
        tenant
            .store
            .publish(&attempt, &candidate)
            .await
            .expect("publish");

        // A later expired intent must still be released: the unexplainable head is one intent's
        // defect, and aborting the pass on it would starve every intent behind it.
        admit(&tenant.db, PRINCIPAL, "req-later", &["beta"], EXPIRED).await;

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(
            report.failures, 0,
            "an unexplainable head is not retried as a failure: it needs a person"
        );
        assert_eq!(
            report.skipped,
            vec!["req-ghost".to_string()],
            "the row is reported once and left untouched"
        );
        assert_eq!(
            report.released,
            vec!["req-later".to_string()],
            "the intent behind the wedged one is still released"
        );
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-ghost").await.state,
            IntentState::Staging
        );
        let claim = expect_ok(
            read_claim(&tenant.db.pool, COLLECTION, "alpha").await,
            "the claim",
        )
        .expect("the claim");
        assert_eq!(claim.state, ClaimState::Reserved);
        assert_eq!(claim.request_id.as_deref(), Some("req-ghost"));
        assert!(
            tenant
                .store
                .head(&mindcore_spi::knowledge::DocumentRef {
                    collection: COLLECTION.to_string(),
                    entry_id: "alpha".to_string(),
                })
                .await
                .expect("head")
                .is_some(),
            "the document is never disturbed"
        );
    }
    /// A published batch whose I2 never landed is never released.
    ///
    /// This is the row a failed step-7 write leaves: the batch is decided and settlement wrote its
    /// record, but `write_intents` is still `staging` and the claim still `reserved`. A pass that
    /// repaired the claim and then ran I3 would mark the row `released` while its publication is
    /// durable — a row that denies its own document. The pass must instead leave the row `staging`
    /// for the next receipt read to finish.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_published_batch_without_its_i2_is_not_released() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let entries = ["spec.a", "spec.b"];
        admit(&tenant.db, PRINCIPAL, "req-orphan", &entries, EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-orphan",
            &entries,
            EXPIRED,
        )
        .await;
        let alpha = stage(&tenant.store, &attempt, PRINCIPAL, "req-orphan", "spec.a").await;
        let beta = stage(&tenant.store, &attempt, PRINCIPAL, "req-orphan", "spec.b").await;
        let operation = operation(PRINCIPAL, "req-orphan");
        let decided = tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[alpha, beta], None, false)
            .await
            .expect("the decision");
        assert!(
            decided.is_committed(),
            "both targets published: {decided:?}"
        );

        // The state a failed I2 leaves: decision and record durable, the row still `staging`, and
        // the claims still `reserved` — settlement ran, so the record exists.
        tenant.store.settle_pending().expect("the settlement");
        assert!(
            tenant
                .store
                .settled_outcome(&operation)
                .expect("settled")
                .is_some(),
            "the settled record is durable"
        );
        let before = read_row(&tenant.db, PRINCIPAL, "req-orphan").await;
        assert_eq!(before.state, IntentState::Staging);
        assert_eq!(before.receipt, None, "no receipt was written");
        for entry_id in entries {
            let claim = expect_ok(
                read_claim(&tenant.db.pool, COLLECTION, entry_id).await,
                "the claim",
            );
            assert_eq!(
                claim.as_ref().map(|claim| claim.state),
                Some(ClaimState::Reserved),
                "the reservation the failed I2 left: {claim:?}"
            );
        }

        // One pass. The proof sees published targets, so nothing is released and nothing is revoked.
        let report = sweep(&sweeper(&world, 64)).await;
        assert!(
            report.released.is_empty(),
            "a durable publication is never released: {report:?}"
        );
        assert_eq!(report.skipped, vec!["req-orphan".to_string()]);

        // The claim is repaired, the head stands, and the row is *not* `released`.
        for entry_id in entries {
            let claim = expect_ok(
                read_claim(&tenant.db.pool, COLLECTION, entry_id).await,
                "the claim",
            );
            assert_eq!(
                claim.as_ref().map(|claim| claim.state),
                Some(ClaimState::Published),
                "the pass repaired the claim: {claim:?}"
            );
        }
        let document = mindcore_spi::knowledge::DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: "spec.a".to_string(),
        };
        assert_eq!(
            tenant
                .store
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1),
            "the publication stands"
        );
        let after = read_row(&tenant.db, PRINCIPAL, "req-orphan").await;
        assert_ne!(
            after.state,
            IntentState::Released,
            "a released row for a durable publication denies its own document"
        );
        assert_eq!(after.state, IntentState::Staging);
        assert_eq!(after.receipt, None, "the pass writes no terminal receipt");

        // The next read finishes the row from the settled record.
        let answered = expect_ok(
            receipt(&tenant.db.pool, &tenant.store, PRINCIPAL, "req-orphan").await,
            "the receipt read",
        );
        let outcomes = match answered {
            Receipt::Committed(outcomes) => outcomes,
            other => panic!("the receipt answers committed, not {other:?}"),
        };
        assert!(outcomes.iter().all(|outcome| outcome.published));
        let settled = read_row(&tenant.db, PRINCIPAL, "req-orphan").await;
        assert_eq!(settled.state, IntentState::Settled);
        assert_eq!(
            settled.receipt,
            Some(mindcore_sqlite::entry::ReceiptState::Committed)
        );
    }
}
