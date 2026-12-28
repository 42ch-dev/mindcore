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
//! **The daemon drives this pass.** `serve::run` starts one [`Sweeper`] after it warms the tenants and
//! before it accepts, ticks it on an interval, and joins it before the pools close
//! (`knowledge-write-admission` task 6). Nothing else constructs one.
//!
//! [`release`] asks the receipt decider's proof and this request's reserved-target head, then
//! runs the same order the retry path calls: revoke the attempt marker, delete the staging set,
//! then transaction I3. R2 runs on every pass, including one whose marker is already revoked,
//! through `discard_staging` (§5.3, "Collection is not revocation"). One ref read after the
//! revocation asks the reserved-target head once more: a publication that won the attempt fence
//! before R1 is the last one that can land, so the proof is asked again for that head and its
//! proven publication settles into I2 — only a head no proof explains keeps its claim reserved,
//! which is what keeps a published head from being released. The intent snapshot the
//! revocation ran against is the one handed to I3's guarded update, so a retry that advanced the
//! row after the observation cannot be released by this pass.
//!
//! The pass runs on the caller's async driver. Its blocking settlement is handed to the host's
//! worker seam, and its SQLite reads are awaited like any other async call, so a pass never takes
//! the executor's thread for filesystem work.

use std::future::{poll_fn, Future};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use crate::knowledge::store::{operation_id, AttemptState, GitDocumentStore, OperationId};
use chrono::{SecondsFormat, Utc};
use mindcore_spi::knowledge::{AttemptCredential, DocumentRef, KnowledgeError};
use mindcore_spi::HostServices;
use mindcore_sqlite::entry::{
    expired_intents_after, read_intent_in, ClaimState, IntentState, MetadataRow, ReceiptState,
    WriteIntent,
};
use mindcore_sqlite::{ConnectionHandle, TenantAuthorities};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::KnowledgeEntry;

use super::receipt;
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
    /// Documents whose metadata row this pass reconciled (created, confirmed or removed).
    pub metadata_reconciled: usize,
    /// Documents this pass left for the next one because the publication fence was busy. Ordinary
    /// contention, never a tenant failure.
    pub metadata_skipped: usize,
    /// Tenant scans this pass left for the next one because the claim page itself could not be read
    /// within the settlement's patience — a writer held the connection. Ordinary contention, and the
    /// one signal that a pass did not even reach the documents it would otherwise have visited.
    pub metadata_deferred: usize,
    /// Documents whose metadata row this pass could not write or remove. One document's refusal is
    /// counted here and the pass goes on to the next; the next pass retries it.
    pub metadata_failures: usize,
}

/// What one [`release`] did with one intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// R1/R2 revoked the attempt (or none existed) and transaction I3 released the intent.
    Released,
    /// The receipt decider proved this request's publication, so transaction I2 wrote the row's
    /// terminal receipt and promoted its claims: the row became `settled` and left the expiry
    /// queue. I3 never ran.
    Settled,
    /// A ref R1/R2 must edit is locked. The stable invariant is that **I3 did not run**: the row
    /// stays `staging` and its claims stay `reserved`. R1 may already have revoked the marker and R2
    /// may have removed earlier staging refs, so Git-side revocation or collection can have
    /// progressed partially; a later pass retries the row. A busy row does not consume the pass
    /// budget (§5.3).
    Skipped,
    /// The row moved before I3 (a retry or another release won), so this pass changed nothing.
    NotReleased,
    /// The row cannot be released by any pass: a target this request reserves has a head the proof
    /// could not explain. The row stays `staging` and its claims stay `reserved`. Between the proof and R1
    /// the attempt is still live (the write that produced the head can finish); after R1 it is
    /// revoked and the head can move no further. Either way the row needs a person.
    NeedsDecision,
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
    /// The execution seams the pass settles under: the document cache's own value, so a host that
    /// composed a worker seam for its stores sweeps under the same one.
    services: HostServices,
    /// Where the metadata scan resumes, per tenant: the last `(collection, entry_id)` a pass
    /// reconciled. A pass that reaches the end clears it, so the next one starts over.
    metadata_cursor:
        std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<String, (String, String)>>>,
}

impl Sweeper {
    pub fn new(
        tenants: Arc<TenantAuthorities>,
        repos: Arc<TenantRepos>,
        ttl: Duration,
        pass_budget: usize,
    ) -> Self {
        Self {
            services: repos.services().clone(),
            tenants,
            repos,
            ttl,
            pass_budget,
            metadata_cursor: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::BTreeMap::new(),
            )),
        }
    }

    /// The configured attempt lease.
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// One sweep pass over every opened tenant (§5.2).
    ///
    /// The pass is async: the store's settlement is blocking, so it runs on the host's worker
    /// while this future awaits it. An unreadable authority root is the pass's only whole-pass
    /// refusal; one tenant's refusal is counted in `failures` and the next tenant still runs.
    pub async fn run_once(&self) -> Result<SweepReport, SpokeReject> {
        self.run_once_until(&|| false).await
    }

    /// The same pass, stopping before the next unit of work once `stop` answers true.
    ///
    /// The stop is observed between rows and between tenants, never inside one: a release's R1/R2
    /// and I3 stay one unit, so a pass that stops mid-order cannot leave a row half released. The
    /// report is the work actually done, and every unvisited row is selected again by the next
    /// pass — the cursor starts over and the budget bounds releases, not reads (§5.4). Without it,
    /// a backlog of unreleasable intents holds the daemon's shutdown join open for a full scan
    /// (QC3-P2-3).
    pub async fn run_once_until(
        &self,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<SweepReport, SpokeReject> {
        self.run_pass(stop).await
    }

    /// The async half of a pass: what [`Sweeper::run_once_until`] awaits and the daemon's sweeper
    /// task drives. It is the entry a caller can poll itself — the settlement inside it awaits the
    /// tenant's publication fence, so a caller that holds that fence sees this future stay pending.
    pub(crate) async fn run_pass(
        &self,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<SweepReport, SpokeReject> {
        // List without opening: one tenant that cannot open must not hide the rest (§5.4).
        let tenants = match self.tenants.tenant_names() {
            SpokeResult::Ok(tenants) => tenants,
            SpokeResult::Reject(reject) => return Err(reject),
        };
        let mut report = SweepReport::default();
        for tenant in &tenants {
            if stop() {
                break;
            }
            if let Err(reject) = self.pass_tenant(tenant, &mut report, stop).await {
                eprintln!("mindcore sweeper: tenant {tenant}: {reject:?}");
                report.failures += 1;
            }
        }
        Ok(report)
    }

    async fn pass_tenant(
        &self,
        tenant: &str,
        report: &mut SweepReport,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<(), SpokeReject> {
        let db = match self.tenants.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return Err(reject),
        };
        if db.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return Ok(());
        }
        let store = match self.repos.for_tenant(tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return Err(reject),
        };
        // Every cache and lock this pass takes is behind us, and the settlement's first await is
        // the fence: a test can watch this point and know the next pending await is the fence.
        #[cfg(test)]
        gate::fence_attempted(
            &db.repo_path,
            &format!("sweep-settle:{}", db.repo_path.display()),
        );
        let settled = match settle_tenant(
            &db.connection,
            &store,
            FenceWait::Skip,
            &self.services,
            None,
            &[],
        )
        .await
        {
            Ok(Settlement::Done(settled)) => settled,
            // A held fence is ordinary contention, and the release scan would need the same
            // connection: skip the whole pass and leave both halves for the next tick. It is not a
            // tenant failure.
            Ok(Settlement::Busy) => return Ok(()),
            Err(reject) => return Err(reject),
        };
        // One tenant's pass owns its settlement list: the same principal and request id can be
        // mid-write in two tenants, and each tenant's settled operations are counted where they
        // happened. Deduplicating against the whole report would let one tenant swallow another's.
        let mut settled_keys: Vec<String> = settled
            .into_iter()
            .map(|operation| operation.key())
            .collect();
        report.settled.extend(settled_keys.iter().cloned());

        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        // The budget pays for release attempts, not for reads: a row skipped as busy is retried on
        // the next pass and does not starve the rows behind it (§5.4). The keyset cursor is the
        // total order the selection already uses.
        let mut cursor: Option<(String, String, String, String)> = None;
        let mut handled = 0usize;
        // One acquisition budget for the whole release scan: only contended waits spend it, so
        // pre-release reads, uncontended releases and the test park leave it intact, while a
        // timed-out wait zeroes it and every later row skips immediately instead of re-timing.
        let mut release_wait_budget = SETTLEMENT_FENCE_WAIT;
        while handled < self.pass_budget {
            let remaining = i64::try_from(self.pass_budget - handled).unwrap_or(i64::MAX);
            let rows = match expired_intents_after(
                &db.connection,
                &now,
                cursor
                    .as_ref()
                    .map(|(lease, collection, principal, request)| {
                        (
                            lease.as_str(),
                            collection.as_str(),
                            principal.as_str(),
                            request.as_str(),
                        )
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
            for (collection, principal_id, request_id, _, lease_expires_at) in rows {
                // A stop that lands mid-pass ends it here, after the row in flight: an
                // unreleasable backlog must not hold the shutdown join open (§5.4, QC3-P2-3).
                if stop() {
                    return Ok(());
                }
                cursor = Some((
                    lease_expires_at,
                    collection.clone(),
                    principal_id.clone(),
                    request_id.clone(),
                ));
                let observed =
                    match read_intent_in(&db.connection, &collection, &principal_id, &request_id)
                        .await
                    {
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
                let scoped = match operation_id(
                    &principal_id,
                    &super::intent::operation_request_id(&collection, &request_id),
                ) {
                    Ok(operation) => operation,
                    Err(error) => {
                        return Err(internal(format!(
                            "the write operation id of {request_id} could not be formed: {error}"
                        )))
                    }
                };
                // A batch decided before the operation id became Mind-scoped keeps its decision
                // under the legacy id; follow the existing decision so a decided batch is never
                // released as undecided.
                let legacy = match operation_id(&principal_id, &request_id) {
                    Ok(operation) => operation,
                    Err(error) => {
                        return Err(internal(format!(
                            "the legacy operation id of {request_id} could not be formed: {error}"
                        )))
                    }
                };
                let reads = receipt::ProofReads::Offloaded(&store);
                let operation = match crate::spoke::entry::receipt::decided_operation(
                    &reads,
                    scoped,
                    legacy,
                    &collection,
                )
                .await
                {
                    SpokeResult::Ok(operation) => operation,
                    SpokeResult::Reject(reject) => return Err(reject),
                };
                match super::git_job(&store, {
                    let operation = operation.clone();
                    move |store| store.has_batch(&operation)
                })
                .await
                {
                    Ok(Ok(true)) => {
                        report.skipped.push(request_id);
                        continue;
                    }
                    Ok(Ok(false)) => {}
                    Ok(Err(error)) => {
                        // A blocking job that did not finish keeps the host's own refusal; only a
                        // completed read may answer "no decision".
                        if let Some(reject) = error.host_blocking_refusal() {
                            return Err(reject);
                        }
                        return Err(internal(format!(
                            "the decision of {request_id} could not be read: {error}"
                        )));
                    }
                    Err(reject) => return Err(reject),
                }
                #[cfg(test)]
                gate::park(
                    &db.repo_path,
                    &format!(
                        "sweep:{}:{principal_id}:{request_id}",
                        db.repo_path.display()
                    ),
                )
                .await;
                let _registration = store
                    .mutating_work_registry()
                    .map(|registry| registry.register());
                match release_background(
                    &db.connection,
                    &store,
                    &observed,
                    &mut release_wait_budget,
                )
                .await
                {
                    SpokeResult::Ok(Release::Released) => {
                        report.released.push(request_id);
                        handled += 1;
                    }
                    SpokeResult::Ok(Release::Settled) => {
                        // The same list `settle_pending` feeds, scoped to this tenant's pass: a
                        // batch the roll-forward already settled is reported once, and another
                        // tenant's identical operation id is never swallowed by this one.
                        let key = operation.key();
                        if !settled_keys.contains(&key) {
                            settled_keys.push(key.clone());
                            report.settled.push(key);
                        }
                        handled += 1;
                    }
                    SpokeResult::Ok(Release::Skipped) => {
                        // A held ref lock is local to this intent: its claims stay reserved and a
                        // later pass retries it, while this pass reaches the rows behind it.
                        report.skipped.push(request_id);
                    }
                    SpokeResult::Ok(Release::NotReleased) => handled += 1,
                    SpokeResult::Ok(Release::NeedsDecision) => {
                        report.skipped.push(request_id);
                        continue;
                    }
                    SpokeResult::Reject(reject) => {
                        // A decision can land between the read above and `discard`; the retried
                        // ref read decides, so a late decision is a skip, and an unexplainable
                        // head is one intent's failure, never a stalled tenant pass.
                        match super::git_job(&store, {
                            let operation = operation.clone();
                            move |store| store.has_batch(&operation)
                        })
                        .await
                        {
                            Ok(Ok(true)) => {
                                report.skipped.push(request_id);
                                continue;
                            }
                            // A failed decision probe keeps the host's own refusal; it is never
                            // read as "no decision".
                            Ok(Err(error)) => {
                                if let Some(reject) = error.host_blocking_refusal() {
                                    return Err(reject);
                                }
                                return Err(internal(format!(
                                    "the decision of {request_id} could not be re-read after the \
                                     release refused: {error}"
                                )));
                            }
                            // One intent with an unexplainable head is that intent's defect, not
                            // the tenant's: counting it and moving on keeps every later expired
                            // intent reachable, where aborting the pass would starve them all.
                            Ok(Ok(false)) => {
                                eprintln!(
                                    "mindcore sweeper: tenant {tenant}: {request_id} cannot be \
                                     released: {reject:?}"
                                );
                                report.failures += 1;
                                continue;
                            }
                            Err(host) => return Err(host),
                        }
                    }
                }
            }
        }

        // Step 8 for every document the write path published: a document published before its
        // metadata row existed, or one whose row a crash between I2 and step 8 lost, is backfilled
        // here, and a tombstone's leftover row is removed. The reconcile takes the same fence, so a
        // concurrent publish and this pass cannot interleave; it is idempotent against a row that is
        // already right.
        let root = db.repo_path.display().to_string();
        let mut handled = 0usize;
        while handled < self.pass_budget {
            let cursor = self
                .metadata_cursor
                .lock()
                .expect("the metadata cursor")
                .get(tenant)
                .cloned();
            let remaining = i64::try_from(self.pass_budget - handled).unwrap_or(i64::MAX);
            #[cfg(test)]
            crate::spoke::entry::gate::faults::park_metadata(&format!("page:{root}")).await;
            // A writer holding the tenant's connection is ordinary contention for this page too: wait
            // the settlement's patience and leave the whole scan for the next pass instead of queueing
            // behind it — another tenant's pass and the daemon's shutdown must not wait on this read.
            let claims = match within(
                self.services.timer(),
                SETTLEMENT_FENCE_WAIT,
                mindcore_sqlite::entry::published_claims_after(
                    &db.connection,
                    cursor
                        .as_ref()
                        .map(|(collection, entry_id)| (collection.as_str(), entry_id.as_str())),
                    remaining,
                ),
            )
            .await
            {
                Some(SpokeResult::Ok(claims)) => claims,
                Some(SpokeResult::Reject(reject)) => return Err(reject),
                None => {
                    report.metadata_deferred += 1;
                    break;
                }
            };
            if claims.is_empty() {
                // The scan reached the end: the next pass starts from the first document again.
                self.metadata_cursor
                    .lock()
                    .expect("the metadata cursor")
                    .remove(tenant);
                break;
            }
            let page = claims.len();
            for (collection, entry_id) in claims {
                if stop() {
                    return Ok(());
                }
                // Every fetched claim advances the scan, whatever it is: a claim the wire would never
                // mint (a non-reserved id) owes no row, but it still counts as visited — otherwise a
                // page of them would be fetched again by the same pass, forever.
                let reconciled = if entry_id.starts_with(super::split::DOCUMENT_PREFIX) {
                    super::gate::reconcile_document_metadata(
                        &db.connection,
                        &store,
                        &collection,
                        &entry_id,
                        FenceWait::Skip,
                        &root,
                    )
                    .await
                } else {
                    super::gate::Reconciled::Skipped
                };
                match reconciled {
                    super::gate::Reconciled::Done => report.metadata_reconciled += 1,
                    super::gate::Reconciled::Skipped => report.metadata_skipped += 1,
                    super::gate::Reconciled::Failed => report.metadata_failures += 1,
                }
                self.metadata_cursor
                    .lock()
                    .expect("the metadata cursor")
                    .insert(tenant.to_string(), (collection, entry_id));
                handled += 1;
            }
            if page < remaining as usize {
                self.metadata_cursor
                    .lock()
                    .expect("the metadata cursor")
                    .remove(tenant);
                break;
            }
        }
        Ok(())
    }
}

/// How long a background settlement waits for the fence before it leaves the decisions to the next
/// pass: long enough to absorb a returning connection or a short guarded write, far shorter than a
/// sweeper tick.
pub(crate) const SETTLEMENT_FENCE_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// Wait `left` on the host's own clock for `work`, dropping it at the deadline: the runtime-free
/// replacement for a timed await. `None` is the deadline, never the work's own answer.
async fn within<T>(
    timer: &dyn mindcore_spi::Timer,
    left: Duration,
    work: impl Future<Output = T>,
) -> Option<T> {
    let mut work = Box::pin(work);
    let mut delay = timer.sleep(left);
    poll_fn(move |cx| {
        if let Poll::Ready(output) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(output));
        }
        if delay.poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

/// Wait up to the scan's remaining acquisition budget for `work`.
///
/// Only time actually spent suspended on `Poll::Pending` is deducted: an immediately-ready first
/// poll spends nothing, and a wait that reaches the budget zeroes it so later rows skip at once.
async fn within_budget<T>(
    timer: &dyn mindcore_spi::Timer,
    budget: &mut Duration,
    work: impl Future<Output = T>,
) -> Option<T> {
    let allowance = *budget;
    if allowance.is_zero() {
        return None;
    }
    let mut work = Box::pin(work);
    let mut delay = timer.sleep(allowance);
    let mut started: Option<std::time::Instant> = None;
    poll_fn(|cx| {
        if let Poll::Ready(output) = work.as_mut().poll(cx) {
            if let Some(started) = started {
                *budget = (*budget).saturating_sub(started.elapsed());
            }
            return Poll::Ready(Some(output));
        }
        if started.is_none() {
            started = Some(std::time::Instant::now());
        }
        if delay.poll(cx).is_ready() {
            *budget = Duration::ZERO;
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

/// Who is asking for the settlement, and so how a held fence is answered.
pub(crate) enum FenceWait {
    /// A caller that owes an answer: wait for the fence.
    Wait,
    /// A background pass: wait briefly, then leave the decisions for the next pass.
    Skip,
}

/// What one fenced settlement pass found.
pub(crate) enum Settlement {
    /// These decisions rolled forward in this pass.
    Done(Vec<OperationId>),
    /// The fence was held past this settlement's patience: nothing moved, and the decisions wait
    /// for the next pass. Ordinary contention, never a tenant failure.
    Busy,
}

/// Roll every decided batch in one tenant forward, under the publication fence (§2.6).
///
/// The fence is the tenant's one `BEGIN IMMEDIATE`: it is taken before the pass and dropped once the
/// heads have moved, so a settlement cannot advance a head between a guarded write's head check and
/// its commit. This is the single settlement entry — the sweeper's pass and the gate's replay both
/// call it — and the two differ in patience and in ownership: a caller that owes an answer waits, a
/// background pass waits [`SETTLEMENT_FENCE_WAIT`] and then answers [`Settlement::Busy`] instead of
/// queueing behind a writer or counting a failure. Only a fence that cannot be opened at all is an
/// error.
///
/// The pass advances every decided batch's Git heads; transaction I2 — the receipt — is written
/// only for the one batch `decided` names, in the settlement worker after the fence commits. The
/// background sweeper passes `None`, so it settles no receipt of its own: a decided row whose
/// caller is gone is completed by that owner's replay, or by the separate release cleanup when the
/// intent is released. `metadata` is the declarations the caller still holds, so only a receipt
/// written here records their display path; the background pass carries none and writes neither a
/// receipt nor a metadata row.
pub(crate) async fn settle_tenant(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    wait: FenceWait,
    services: &HostServices,
    decided: Option<(OperationId, WriteIntent)>,
    metadata: &[(String, KnowledgeEntry)],
) -> Result<Settlement, SpokeReject> {
    // One window covers the whole pass — the writer exclusion, the connection and the fence that
    // opens on it — so neither a held exclusion nor a writer holding SQLite's write lock can stall
    // it: the pass answers `Busy` without ever running the Git work behind them. A background pass
    // spends `SETTLEMENT_FENCE_WAIT`, and a caller that owes an answer spends the handle's own
    // acquisition window. The order stays exclusion before fence for both.
    let window = match wait {
        FenceWait::Wait => connection.acquire_timeout(),
        FenceWait::Skip => SETTLEMENT_FENCE_WAIT,
    };
    let deadline = std::time::Instant::now() + window;
    let remaining = || deadline.saturating_duration_since(std::time::Instant::now());
    let left = remaining();
    if left.is_zero() {
        return Ok(Settlement::Busy);
    }
    let exclusion = match within(services.timer(), left, store.acquire_writer_exclusion()).await {
        Some(exclusion) => exclusion,
        None => return Ok(Settlement::Busy),
    };
    // The connection is taken inside the same window: `BEGIN IMMEDIATE` opens on it inside the
    // accepted worker, so the fence carries what the exclusion and the lease left of the deadline.
    let left = remaining();
    if left.is_zero() {
        return Ok(Settlement::Busy);
    }
    let lease = match connection.acquire_with_timeout(left).await {
        Ok(lease) => lease,
        Err(mindcore_sqlite::StoreError::AcquireTimeout) => return Ok(Settlement::Busy),
        Err(_) => {
            return Err(internal(
                "the tenant's publication fence could not be taken",
            ))
        }
    };
    // The fence is held across the settlement on purpose: the heads move inside it, on the host's
    // worker, and the lease travels with the job. The worker commits it (or rolls it back when the
    // settlement was refused or its caller was cancelled) before the connection goes back, so a
    // cancelled pass cannot release the fence while a settlement is still moving heads under it.
    let settling = store.clone();
    let registration = store
        .mutating_work_registry()
        .map(|registry| registry.register());
    let guard = super::SettlementGuard {
        lease,
        ownership: crate::knowledge::store::StoreOwnership {
            registration,
            exclusion,
        },
    };
    // A replay that owns a decided batch also owes that row its I2. The step runs in the settlement
    // worker, after the fence committed and while the lease and exclusion are still held: a caller
    // that disappears once the Git settlement returned cannot leave the row without its receipt.
    let i2: Arc<std::sync::Mutex<Option<SpokeResult<bool>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let declared = metadata.to_vec();
    let after_commit = decided.map(|(operation, intent)| {
        let store = store.clone();
        let slot = Arc::clone(&i2);
        Box::new(move |lease: &mut mindcore_sqlite::ConnectionLease| {
            #[cfg(test)]
            receipt::gate::park_armed(
                store.repository_path(),
                &format!("settle-i2:{}/{}", intent.principal_id, intent.request_id),
            );
            let answer = settle_decided(&store, lease, &operation, &intent, &declared);
            *slot.lock().expect("the I2 slot") = Some(answer);
        }) as super::AfterCommit
    });
    let (settled, completion) = match super::fenced_job(
        services,
        guard,
        move || settling.settle_pending(),
        after_commit,
        deadline,
    )
    .await
    {
        Ok(pair) => pair,
        Err(reject) => return Err(reject),
    };
    if let Err(error) = completion {
        // A fence the deadline stopped is the writer contention the acquisition window already
        // answers `Busy` for: nothing moved, and the decisions wait for the next pass.
        if matches!(error, mindcore_sqlite::StoreError::FenceTimeout) {
            return Ok(Settlement::Busy);
        }
        return Err(internal(format!(
            "the publication fence could not be completed: {error}"
        )));
    }
    // The worker's I2 answer decides whether this replay may report success: a failed durable
    // write must surface, not hide behind a settled Git record.
    match i2.lock().expect("the I2 slot").take() {
        Some(SpokeResult::Ok(_)) | None => {}
        Some(SpokeResult::Reject(reject)) => return Err(reject),
    }
    match settled {
        Some(Ok(settled)) => Ok(Settlement::Done(settled)),
        Some(Err(error)) => Err(internal(format!(
            "the document store could not settle its decided batches: {error}"
        ))),
        // The pass spent its patience before the fence opened, so it leaves the decisions to the
        // next pass; the caller's own `Busy` answer already covers the acquisition window.
        None => Ok(Settlement::Busy),
    }
}

/// The Git half of one decided batch's I2: the record's outcomes and the moved dependencies.
struct DecidedI2 {
    state: ReceiptState,
    outcomes: Vec<receipt::Outcome>,
    moves: Vec<mindcore_sqlite::entry::DependencyMove>,
}

/// Read what a decided batch's I2 will write, with synchronous Git primitives only.
fn decided_i2_plan(
    store: &GitDocumentStore,
    operation: &OperationId,
    intent: &WriteIntent,
) -> SpokeResult<Option<DecidedI2>> {
    let record = match store.settled_outcome(operation) {
        Ok(Some(record)) => record,
        Ok(None) => return SpokeResult::Ok(None),
        Err(error) => {
            return SpokeResult::Reject(internal(format!(
                "the settled record of {} could not be read: {error}",
                intent.request_id
            )))
        }
    };
    let outcomes = match receipt::outcomes_from_record(intent, &record) {
        SpokeResult::Ok(outcomes) => outcomes,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let state = receipt::terminal_state(&outcomes);
    let moves = match super::deps::observe_dependency_moves_sync(store, intent) {
        SpokeResult::Ok(moves) => moves,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    SpokeResult::Ok(Some(DecidedI2 {
        state,
        outcomes,
        moves,
    }))
}

/// Transaction I2 for one decided batch, executed by the settlement worker after its fence.
///
/// The worker already owns the tenant's connection, so I2 runs on that lease instead of
/// reacquiring the handle it is holding. Only the declarations `metadata` carries are written: a
/// background settlement passes none, so a crash-recovered publication keeps no display path
/// until the owner's replay fills it.
fn settle_decided(
    store: &GitDocumentStore,
    lease: &mut mindcore_sqlite::ConnectionLease,
    operation: &OperationId,
    intent: &WriteIntent,
    metadata: &[(String, KnowledgeEntry)],
) -> SpokeResult<bool> {
    let plan = match decided_i2_plan(store, operation, intent) {
        SpokeResult::Ok(Some(plan)) => plan,
        SpokeResult::Ok(None) => return SpokeResult::Ok(false),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // Only the declarations of the documents this settlement proves published: a settlement that
    // publishes a subset never records a row for a document it did not publish.
    let metadata: Vec<MetadataRow<'_>> = metadata
        .iter()
        .filter(|(collection, entry)| {
            plan.outcomes.iter().any(|outcome| {
                outcome.published
                    && &outcome.collection == collection
                    && outcome.entry_id == entry.entry_id
            })
        })
        .map(|(collection, entry)| MetadataRow { collection, entry })
        .collect();
    mindcore_sqlite::LocalExecutor::run(receipt::settle_proven_with_metadata_on(
        lease,
        intent,
        plan.state,
        &plan.outcomes,
        &plan.moves,
        &metadata,
    ))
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
/// The receipt proof and the reserved-target head are asked before R1: an unexplainable head is
/// decided while its attempt is still live, so the write that produced it can still finish. R1 is
/// what makes the second answer final: `discard` and `publish` take the same attempt fence, so
/// after R1 returns no publication under this attempt can land. A head that arrived in between is
/// therefore re-proved — a publication that won the window settles into its own receipt through
/// I2 — and only a head the proof still cannot explain is left protected rather than released. A
/// retry that advanced the row in between is caught by I3's own `attempt_seq` guard.
///
/// A `None` attempt never reached the store, so R1/R2 are skipped and R3 alone releases the row. An
/// attempt this store never issued has no marker and no staging set, so nothing can publish and R3
/// is the whole release.
///
/// The release holds no declaration — the intent row names no anchor — so a publication it settles
/// records no display path; only the owner's replay fills it.
pub async fn release(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    observed: &WriteIntent,
) -> SpokeResult<Release> {
    release_holding(
        connection,
        store,
        observed,
        None,
        FenceWait::Wait,
        None,
        &[],
    )
    .await
}

/// The background pass's release: it waits for the tenant exclusion with the scan's remaining
/// acquisition budget, and answers [`Release::Skipped`] when it cannot have it, so one held writer
/// never stalls a sweep or its shutdown.
///
/// It holds no declaration, so a publication it settles records no display path; only the owner's
/// replay fills it.
pub(crate) async fn release_background(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    observed: &WriteIntent,
    budget: &mut Duration,
) -> SpokeResult<Release> {
    release_holding(
        connection,
        store,
        observed,
        None,
        FenceWait::Skip,
        Some(budget),
        &[],
    )
    .await
}

/// The same release for a caller that already holds the tenant ownership.
///
/// A publication that refused after it installed its attempt still holds the exclusion and the
/// registration: re-acquiring the exclusion here would deadlock the tenant against itself, and
/// dropping it first would open the rollback-to-I3 window the exclusion exists for.
///
/// `metadata` carries the declarations the caller still holds: a release that settles a proven
/// publication writes their rows in the receipt's own transaction, so the path is durable in this
/// recovery cycle. A sweep has no declaration to pass — the intent row names no anchor — and its
/// settlement leaves the row to the owner's replay, which fills it from the request it re-sends.
pub(crate) async fn release_holding(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    observed: &WriteIntent,
    held: Option<crate::knowledge::store::StoreOwnership>,
    wait: FenceWait,
    budget: Option<&mut Duration>,
    metadata: &[(String, KnowledgeEntry)],
) -> SpokeResult<Release> {
    if let Some(answer) = ReleaseCleanup::terminal(observed) {
        return SpokeResult::Ok(answer);
    }
    let mut fallback_budget = SETTLEMENT_FENCE_WAIT;
    let budget: &mut Duration = match budget {
        Some(budget) => budget,
        None => &mut fallback_budget,
    };
    // A release takes no SQLite fence, so the tenant's writer exclusion is what keeps a competing
    // publication or settlement out from the first Git read to I3. It is acquired first, and the
    // drain registration is taken with it so the caller's cancellation cannot empty the registry
    // while a queued Git job still mutates the repository.
    let ownership = match held {
        Some(ownership) => ownership,
        None => {
            let exclusion = match wait {
                FenceWait::Wait => store.acquire_writer_exclusion().await,
                FenceWait::Skip => {
                    // One budget for the whole release scan: each row deducts only the time it
                    // spent waiting for the exclusion, and an exhausted budget skips every
                    // remaining row without re-timing.
                    match within_budget(
                        store.services().timer(),
                        budget,
                        store.acquire_writer_exclusion(),
                    )
                    .await
                    {
                        Some(exclusion) => exclusion,
                        // A held exclusion is the same contention a held fence is: the row waits
                        // for the next pass rather than stalling this one.
                        None => return SpokeResult::Ok(Release::Skipped),
                    }
                }
            };
            CleanupOwnership {
                registration: store
                    .mutating_work_registry()
                    .map(|registry| registry.register()),
                exclusion,
            }
        }
    };
    // The connection shares the same patience: a background pass that cannot take it skips the
    // row, and a caller that owes an answer waits for the handle's own deadline.
    let lease = match wait {
        FenceWait::Wait => match connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => {
                drop(ownership);
                return SpokeResult::Reject(internal(
                    "the tenant's connection could not be taken for the release",
                ));
            }
        },
        FenceWait::Skip => {
            if budget.is_zero() {
                return SpokeResult::Ok(Release::Skipped);
            }
            let allowance = *budget;
            match within_budget(
                store.services().timer(),
                budget,
                connection.acquire_with_timeout(allowance),
            )
            .await
            {
                Some(Ok(lease)) => lease,
                Some(Err(mindcore_sqlite::StoreError::AcquireTimeout)) => {
                    *budget = Duration::ZERO;
                    return SpokeResult::Ok(Release::Skipped);
                }
                _ => return SpokeResult::Ok(Release::Skipped),
            }
        }
    };
    // The three segments run as one job on the host's worker, which owns the lease and the
    // ownership for their whole duration: a caller that disappears cannot release the exclusion
    // or the connection while the cleanup still owes SQL.
    let observed = observed.clone();
    let metadata = metadata.to_vec();
    match super::git_job(store, move |store| {
        release_with_ownership(store, &mut { lease }, &observed, ownership, &metadata)
    })
    .await
    {
        Ok(answer) => answer,
        Err(reject) => SpokeResult::Reject(reject),
    }
}

/// The ordered three-segment cleanup on a lease the caller already owns.
///
/// Segment one and three are SQL on that lease; the middle segment is Git with the store's
/// synchronous primitives. Nothing here reacquires the tenant's handle, so the exclusion, the
/// connection and the registration stay one unit from the first read to I3.
fn release_with_ownership(
    store: &GitDocumentStore,
    lease: &mut mindcore_sqlite::ConnectionLease,
    observed: &WriteIntent,
    ownership: crate::knowledge::store::StoreOwnership,
    metadata: &[(String, KnowledgeEntry)],
) -> SpokeResult<Release> {
    let _ownership = ownership;
    let preparation =
        match mindcore_sqlite::LocalExecutor::run(ReleaseCleanup::prepare(lease, observed)) {
            SpokeResult::Ok(preparation) => preparation,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
    match ReleaseCleanup::git(store, lease, preparation, metadata) {
        SpokeResult::Ok(Some(answer)) => SpokeResult::Ok(answer),
        SpokeResult::Ok(None) => SpokeResult::Ok(Release::NotReleased),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The ordered cleanup for a worker that already holds the lease (a refused or panicking
/// publication, or a refused submission the host never started).
///
/// `metadata` carries the declarations the caller still holds: when this cleanup settles the
/// publication, the metadata rows are written in the receipt's own transaction too, so a caller
/// that disappeared after its commit cannot leave the declaration out of the durable record.
pub(crate) fn release_owned(
    lease: &mut mindcore_sqlite::ConnectionLease,
    store: &GitDocumentStore,
    observed: &WriteIntent,
    ownership: crate::knowledge::store::StoreOwnership,
    _wait: FenceWait,
    metadata: &[(String, KnowledgeEntry)],
) -> SpokeResult<Release> {
    release_with_ownership(store, lease, observed, ownership, metadata)
}

/// The receipt proof segment's answer, before any settlement is written.
pub(crate) enum Proof {
    /// The row needs no further segment.
    Terminal(Release),
    /// This request published: transaction I2 must run before the answer.
    Proven {
        state: ReceiptState,
        outcomes: Vec<receipt::Outcome>,
    },
    /// Nothing proven and nothing reserved; `Some` already decided this pass.
    Continue(Option<Release>),
}

/// The guards a cleanup holds from its first Git read to its last SQL statement.
pub(crate) use crate::knowledge::store::StoreOwnership as CleanupOwnership;

/// One release's SQL-only preparation: the facts Git proof and the final transaction need.
///
/// Nothing here reads Git or decides anything. The reserved targets are the ones whose SQL claim is
/// still this request's reservation; the witness rows are the staged candidates of every target.
pub(crate) struct ReleasePreparation {
    pub observed: WriteIntent,
    /// Targets whose SQL claim is still this request's `reserved` claim.
    pub reserved_targets: Vec<DocumentRef>,
    pub sql_facts: ReleaseSqlFacts,
}

/// The owned SQL facts a release's worker carries: the staged witness rows of every target.
pub(crate) struct ReleaseSqlFacts {
    /// The staged witness candidates of each target, in target order.
    witness: Vec<Vec<mindcore_sqlite::entry::StagedCommit>>,
}

/// The three-segment cleanup one publication runs after its fence is completed.
pub(crate) struct ReleaseCleanup;

impl ReleaseCleanup {
    /// The answer that needs no cleanup at all: a row that is not `staging`, or one that already
    /// carries its terminal receipt, has nothing left to release or settle.
    pub(crate) fn terminal(observed: &WriteIntent) -> Option<Release> {
        (observed.state != IntentState::Staging || observed.receipt.is_some())
            .then_some(Release::NotReleased)
    }

    /// Segment one: SQL only. Read the receipt/intent facts, the claim state and the witness rows.
    pub(crate) async fn prepare(
        lease: &mut mindcore_sqlite::ConnectionLease,
        observed: &WriteIntent,
    ) -> SpokeResult<ReleasePreparation> {
        let mut reserved_targets = Vec::new();
        let mut witness = Vec::with_capacity(observed.targets.len());
        for target in &observed.targets {
            match mindcore_sqlite::entry::read_staged_commits_on(
                lease,
                &observed.principal_id,
                &observed.request_id,
                &target.collection,
                &target.entry_id,
            )
            .await
            {
                SpokeResult::Ok(rows) => witness.push(rows),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            let document = DocumentRef {
                collection: target.collection.clone(),
                entry_id: target.entry_id.clone(),
            };
            match mindcore_sqlite::entry::read_claim_row(
                lease,
                &target.collection,
                &target.entry_id,
            )
            .await
            {
                SpokeResult::Ok(Some(claim)) => {
                    if claim.state == ClaimState::Reserved
                        && claim.principal_id.as_deref() == Some(observed.principal_id.as_str())
                        && claim.request_id.as_deref() == Some(observed.request_id.as_str())
                    {
                        reserved_targets.push(document);
                    }
                }
                SpokeResult::Ok(None) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        SpokeResult::Ok(ReleasePreparation {
            observed: observed.clone(),
            reserved_targets,
            sql_facts: ReleaseSqlFacts { witness },
        })
    }

    /// Segment two, worker form: every Git proof and mutation, then the proven settlement's SQL.
    ///
    /// The settlement and the final transaction are SQL on the lease this worker already holds,
    /// driven by the local executor while SQLx runs them on the connection's own worker; nothing
    /// here reacquires the handle or touches the `Blocking` queue the worker occupies.
    pub(crate) fn git(
        store: &GitDocumentStore,
        lease: &mut mindcore_sqlite::ConnectionLease,
        preparation: ReleasePreparation,
        metadata: &[(String, KnowledgeEntry)],
    ) -> SpokeResult<Option<Release>> {
        match Self::proof(store, &preparation) {
            SpokeResult::Ok(Proof::Terminal(answer)) => SpokeResult::Ok(Some(answer)),
            // I2: the proven publication settles before the guards go.
            SpokeResult::Ok(Proof::Proven { state, outcomes }) => settle_on_worker(
                store,
                lease,
                &preparation.observed,
                state,
                &outcomes,
                metadata,
            ),
            SpokeResult::Ok(Proof::Continue(Some(answer))) => SpokeResult::Ok(Some(answer)),
            // I3: the final transaction runs here too, so the surviving job — not a caller that
            // may already be gone — is the owner that finishes the cleanup.
            SpokeResult::Ok(Proof::Continue(None)) => {
                match finish_on_worker(lease, &preparation.observed) {
                    SpokeResult::Ok(answer) => SpokeResult::Ok(Some(answer)),
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                }
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The Git half of the release: the receipt decision, the reserved-head proof, and R1/R2.
    ///
    /// It reads and mutates Git only, with the store's synchronous primitives, so it can run on the
    /// worker that already owns the publication — and it must, because that worker's queue may be
    /// saturated with itself.
    pub(crate) fn proof(
        store: &GitDocumentStore,
        preparation: &ReleasePreparation,
    ) -> SpokeResult<Proof> {
        let observed = &preparation.observed;
        match Self::decided(store, preparation) {
            SpokeResult::Ok(Some(proof)) => return SpokeResult::Ok(proof),
            SpokeResult::Ok(None) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        match reserved_head(store, preparation) {
            SpokeResult::Ok(true) => {
                return SpokeResult::Ok(Proof::Terminal(Release::NeedsDecision))
            }
            SpokeResult::Ok(false) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        #[cfg(test)]
        super::receipt::gate::park_armed(
            store.repository_path(),
            &format!("release:{}:{}", observed.principal_id, observed.request_id),
        );
        let revoked = match revoke(store, observed) {
            SpokeResult::Ok(answer) => answer,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if revoked.is_some() || observed.attempt.is_none() {
            return SpokeResult::Ok(Proof::Continue(revoked));
        }
        // Revocation is what makes this answer final: `discard` and `publish` take the same
        // attempt fence, so a head that appeared between the proof and R1 is the last one this
        // attempt can produce. A target that now has one is re-proved rather than left reserved:
        // the publication that won the window settles into its receipt, and only a head this
        // proof cannot explain is a person's to decide.
        match reserved_head(store, preparation) {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => return SpokeResult::Ok(Proof::Continue(None)),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        match Self::decided(store, preparation) {
            SpokeResult::Ok(Some(proof)) => SpokeResult::Ok(proof),
            SpokeResult::Ok(None) => SpokeResult::Ok(Proof::Terminal(Release::NeedsDecision)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The receipt proof as far as it settles the row: `None` is an intent that may still publish
    /// or has nothing recorded, which only the reserved head or the closing read decides.
    fn decided(
        store: &GitDocumentStore,
        preparation: &ReleasePreparation,
    ) -> SpokeResult<Option<Proof>> {
        let reads = receipt::ProofReads::Direct(store);
        let witness = receipt::WitnessSource::Prepared(&preparation.sql_facts.witness);
        let decision = match futures_executor::block_on(receipt::decide(
            &reads,
            &witness,
            &preparation.observed,
        )) {
            SpokeResult::Ok(decision) => decision,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match decision {
            receipt::Decision::Stored(_) => {
                SpokeResult::Ok(Some(Proof::Terminal(Release::NotReleased)))
            }
            receipt::Decision::Record(record) => {
                match receipt::outcomes_from_record(&preparation.observed, &record) {
                    SpokeResult::Ok(outcomes) => {
                        let state = receipt::terminal_state(&outcomes);
                        SpokeResult::Ok(Some(Proof::Proven { state, outcomes }))
                    }
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                }
            }
            receipt::Decision::Proven(outcomes) => SpokeResult::Ok(Some(Proof::Proven {
                state: ReceiptState::Committed,
                outcomes,
            })),
            receipt::Decision::InFlight | receipt::Decision::Undecided => SpokeResult::Ok(None),
        }
    }

    /// Segment three: SQL only. Transaction I3, and never the boundary again.
    pub(crate) async fn finish(
        lease: &mut mindcore_sqlite::ConnectionLease,
        observed: &WriteIntent,
    ) -> SpokeResult<Release> {
        match intent::release_on(lease, observed).await {
            SpokeResult::Ok(true) => SpokeResult::Ok(Release::Released),
            SpokeResult::Ok(false) => SpokeResult::Ok(Release::NotReleased),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }
}

/// The proven publication's settlement for a worker: its Git half is already observed, so I2 runs
/// on the lease the worker holds.
fn settle_on_worker(
    store: &GitDocumentStore,
    lease: &mut mindcore_sqlite::ConnectionLease,
    observed: &WriteIntent,
    state: ReceiptState,
    outcomes: &[receipt::Outcome],
    metadata: &[(String, KnowledgeEntry)],
) -> SpokeResult<Option<Release>> {
    #[cfg(test)]
    super::receipt::gate::park_armed(
        store.repository_path(),
        &format!("release:{}:{}", observed.principal_id, observed.request_id),
    );
    let moves = match super::deps::observe_dependency_moves_sync(store, observed) {
        SpokeResult::Ok(moves) => moves,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // Only the declarations of the documents this settlement proves published: a release that
    // settles a subset never records a row for a document it did not publish.
    let metadata: Vec<MetadataRow<'_>> = metadata
        .iter()
        .filter(|(collection, entry)| {
            outcomes.iter().any(|outcome| {
                outcome.published
                    && &outcome.collection == collection
                    && outcome.entry_id == entry.entry_id
            })
        })
        .map(|(collection, entry)| MetadataRow { collection, entry })
        .collect();
    let wrote = match mindcore_sqlite::LocalExecutor::run(receipt::settle_proven_with_metadata_on(
        lease, observed, state, outcomes, &moves, &metadata,
    )) {
        SpokeResult::Ok(wrote) => wrote,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    SpokeResult::Ok(Some(if wrote {
        Release::Settled
    } else {
        Release::NotReleased
    }))
}

/// Whether a target this request still reserves already has a head.
///
/// The reserved set is the SQL preparation's, so this is one ref read per reserved target and no
/// claim read at all: a head over a reservation this request owns is exactly the state a person has
/// to decide, and releasing it would leave a published document with no claim.
fn reserved_head(store: &GitDocumentStore, preparation: &ReleasePreparation) -> SpokeResult<bool> {
    for document in &preparation.reserved_targets {
        match store.head_sync(document) {
            Ok(Some(_)) => {
                eprintln!(
                    "mindcore sweeper: {} needs a decision: a target's head names no live request",
                    preparation.observed.request_id
                );
                return SpokeResult::Ok(true);
            }
            Ok(None) => {}
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "the head of {}/{} could not be read: {error}",
                    document.collection, document.entry_id
                )))
            }
        }
    }
    SpokeResult::Ok(false)
}

/// The final transaction on the worker's own lease: I3 is SQL, so it runs after the worker's Git
/// segment and before the cleanup guards are released.
fn finish_on_worker(
    lease: &mut mindcore_sqlite::ConnectionLease,
    observed: &WriteIntent,
) -> SpokeResult<Release> {
    mindcore_sqlite::LocalExecutor::run(ReleaseCleanup::finish(lease, observed))
}

/// R1 and R2: revoke the attempt marker, then collect whatever staging set it left.
fn revoke(store: &GitDocumentStore, observed: &WriteIntent) -> SpokeResult<Option<Release>> {
    let Some(attempt) = &observed.attempt else {
        return SpokeResult::Ok(None);
    };
    let credential = AttemptCredential(attempt.clone());
    match store.attempt_state(attempt) {
        Ok(Some(AttemptState::Live)) => match store.discard_sync(&credential) {
            Ok(()) => {}
            Err(KnowledgeError::RefBusy) => return SpokeResult::Ok(Some(Release::Skipped)),
            Err(error) => {
                return SpokeResult::Reject(internal(format!(
                    "the attempt of {} could not be revoked: {error}",
                    observed.request_id
                )))
            }
        },
        Ok(_) => {}
        Err(error) => {
            return SpokeResult::Reject(internal(format!(
                "the attempt of {} could not be read: {error}",
                observed.request_id
            )))
        }
    }
    match store.discard_staging(&credential) {
        Ok(()) => SpokeResult::Ok(None),
        Err(KnowledgeError::RefBusy) => SpokeResult::Ok(Some(Release::Skipped)),
        Err(error) => SpokeResult::Reject(internal(format!(
            "the staging set of {} could not be collected: {error}",
            observed.request_id
        ))),
    }
}

fn internal(message: impl Into<String>) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: message.into(),
        details: None,
    }
}

/// The test-only per-root park registry shared by receipts, publication and sweep hooks.
#[cfg(test)]
pub(crate) mod gate {
    pub(crate) use crate::spoke::entry::test_gate::*;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::knowledge::store::{operation_id, AttemptState, Attribution, OperationId};
    use mindcore_spi::knowledge::DocumentStore;
    use mindcore_spi::knowledge::{
        KnowledgeError, PublishOutcome, StageRequest, StagedCandidate, UnpublishedReason,
    };
    use mindcore_sqlite::entry::{
        publish_claim, read_claim, AdmittedTarget, ClaimState, ClaimTarget, NewIntent,
        ReceiptState, TargetOperation, WriteIntent,
    };
    use mindcore_sqlite::TenantDb;
    use tempfile::TempDir;

    use crate::spoke::entry::receipt::{receipt, Receipt};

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
        world_on(names, crate::spoke::entry::host_fixture::threaded().0).await
    }

    /// The same world over the host it is given: every store it opens inherits that composition.
    /// `world` above composes the threaded host production uses; this takes the one a test must
    /// observe.
    async fn world_on(names: &[&str], services: HostServices) -> World {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        ));
        let repos =
            Arc::new(TenantRepos::new(Arc::clone(&authorities)).with_host_services(services));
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

    /// The same world, with the document cache composing a worker on its own thread: the threads
    /// every blocking job ran on come back beside it.
    async fn threaded_world(
        names: &[&str],
    ) -> (World, Arc<std::sync::Mutex<Vec<std::thread::ThreadId>>>) {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        ));
        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let repos =
            Arc::new(TenantRepos::new(Arc::clone(&authorities)).with_host_services(services));
        let mut tenants = BTreeMap::new();
        for name in names {
            let db = expect_ok(authorities.for_tenant(name).await, name);
            let store = expect_ok(repos.for_tenant(name).await, name);
            tenants.insert(name.to_string(), Tenant { db, store });
        }
        (
            World {
                _temp: temp,
                authorities,
                repos,
                tenants,
            },
            ran_on,
        )
    }

    /// Q01-AC2, cancellation: dropping the settlement future must not release the fence the
    /// worker is still moving heads under. The cancelled pass waits for its job, so no guarded
    /// writer can enter the fence window and no head moves behind a committed check.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_settlement_keeps_the_fence_until_its_job_ends() {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        ));
        let db = expect_ok(authorities.for_tenant("acme").await, "acme");
        let store = Arc::new(GitDocumentStore::init(&db.repo_path).expect("store"));
        let connection = db.connection.clone();
        let (services, gate) = crate::spoke::entry::host_fixture::gated();

        let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
        let worker_gate = gate.clone();
        let worker_services = services.clone();
        let worker_pool = connection.clone();
        let worker_store = Arc::clone(&store);
        let cancelling = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async move {
                let waker = std::task::Waker::noop();
                let mut cx = std::task::Context::from_waker(waker);
                let mut future = Box::pin(settle_tenant(
                    &worker_pool,
                    &worker_store,
                    FenceWait::Wait,
                    &worker_services,
                    None,
                    &[],
                ));
                loop {
                    if std::future::Future::poll(future.as_mut(), &mut cx).is_ready() {
                        return false;
                    }
                    if worker_gate.wait_started(Duration::from_millis(10)) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                cancelled_tx.send(()).expect("the test is waiting");
                // Cancelled: the guard waits for the worker before releasing the fence.
                drop(future);
                true
            })
        });

        cancelled_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the settlement was cancelled while its job ran");
        // The fence is still held: a guarded writer cannot take it while the job runs.
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                crate::spoke::entry::acquire(&connection)
            )
            .await
            .is_err(),
            "a cancelled settlement released the publication fence under its worker"
        );

        gate.release();
        assert!(
            cancelling.join().expect("the settlement thread"),
            "the settlement future was cancelled, not completed"
        );
        // With the worker done, the fence is free again.
        let fence = expect_ok(
            crate::spoke::entry::acquire(&connection).await,
            "the fence after the job",
        );
        drop(fence);
    }

    /// Q01-AC2: the settlement is a Git job, so the host's worker owns it and the pass that awaits
    /// it keeps its own thread. The settlement answers the same list an inline pass answers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_settlement_runs_on_the_host_worker() {
        let (world, ran_on) = threaded_world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let entries = ["alpha", "beta"];
        admit(&tenant.db, PRINCIPAL, "req-worker", &entries, FUTURE).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-worker",
            &entries,
            FUTURE,
        )
        .await;
        let alpha = stage(&tenant.store, &attempt, PRINCIPAL, "req-worker", "alpha").await;
        let beta = stage(&tenant.store, &attempt, PRINCIPAL, "req-worker", "beta").await;
        let operation = operation(PRINCIPAL, "req-worker");
        tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[alpha, beta], None, false)
            .await
            .expect("the decision");

        let awaiting = std::thread::current().id();
        let report = sweeper(&world, 64).run_once().await.expect("the pass");
        assert_eq!(
            report.settled,
            vec![operation.key()],
            "the composed worker settles the decided batch: {report:?}"
        );
        assert_eq!(report.failures, 0, "{report:?}");
        {
            let ran = ran_on.lock().expect("worker record");
            assert!(!ran.is_empty(), "the settlement ran on the host's worker");
            assert!(
                ran.iter().all(|id| *id != awaiting),
                "every blocking job ran off the awaiting task: {ran:?}"
            );
        }
        // The worker completed its fence through the host executor, so the tenant's one
        // connection is back before the pass returns.
        let fence = expect_ok(
            crate::spoke::entry::acquire(&world.tenants["acme"].db.connection).await,
            "the fence after the settlement",
        );
        drop(fence);
    }

    /// The park key one tenant pass uses for one row: the store's own root, so two fixtures in
    /// one process cannot satisfy or block each other's gate.
    fn row_gate(db: &TenantDb, principal: &str, request: &str) -> String {
        format!("sweep:{}:{principal}:{request}", db.repo_path.display())
    }

    /// A held fence skips the whole tenant pass: the release scan needs the same connection, so
    /// settlement and release both wait for the next tick, and contention is not a failure.
    #[tokio::test]
    async fn a_held_fence_skips_settlement_and_release_until_the_next_pass() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];

        // One expired staging intent the next pass must release.
        admit(&tenant.db, PRINCIPAL, "req-release", &["gamma"], EXPIRED).await;
        let releasing = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-release",
            &["gamma"],
            EXPIRED,
        )
        .await;
        stage(&tenant.store, &releasing, PRINCIPAL, "req-release", "gamma").await;

        // One decided batch whose second head is locked, so the next pass must settle it. Its own
        // lease is not due, so the release scan never owns it.
        let entries = ["alpha", "beta"];
        admit(&tenant.db, PRINCIPAL, "req-settle", &entries, FUTURE).await;
        let settling = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-settle",
            &entries,
            FUTURE,
        )
        .await;
        let alpha = stage(&tenant.store, &settling, PRINCIPAL, "req-settle", "alpha").await;
        let beta = stage(&tenant.store, &settling, PRINCIPAL, "req-settle", "beta").await;
        let operation = operation(PRINCIPAL, "req-settle");
        let guard = lock_head(tenant, "beta");
        tenant
            .store
            .publish_batch_typed(&operation, &settling, &[alpha, beta], None, false)
            .await
            .expect("the decision");

        // The fence a served guarded write holds. The pass must skip it, not wait on it.
        let fence = expect_ok(
            crate::spoke::entry::acquire(&tenant.db.connection).await,
            "the publication fence",
        );
        let report = tokio::time::timeout(
            Duration::from_secs(10),
            sweeper(&world, 64).run_pass(&|| false),
        )
        .await
        .expect("a held fence must not hold the pass")
        .expect("the pass");
        assert!(report.settled.is_empty(), "{report:?}");
        assert!(
            report.released.is_empty(),
            "the release scan waits for the next tick: {report:?}"
        );
        assert_eq!(
            report.failures, 0,
            "contention is not a tenant failure: {report:?}"
        );
        drop(fence);

        // Nothing moved while the fence was held.
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-release").await.state,
            IntentState::Staging,
            "the skipped pass released nothing"
        );
        assert!(
            tenant
                .store
                .settled_outcome(&operation)
                .expect("the settled read")
                .is_none(),
            "the skipped pass settled nothing"
        );

        // The next pass, with the fence free and beta unlocked, settles and releases.
        std::fs::remove_file(&guard).expect("release the head lock");
        let report = tokio::time::timeout(
            Duration::from_secs(30),
            sweeper(&world, 64).run_pass(&|| false),
        )
        .await
        .expect("the next pass")
        .expect("the next pass");
        assert!(report.settled.contains(&operation.key()), "{report:?}");
        assert_eq!(
            report.released,
            vec!["req-release".to_string()],
            "{report:?}"
        );
        assert_eq!(report.failures, 0, "{report:?}");
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-release").await.state,
            IntentState::Released
        );
        let beta = mindcore_spi::knowledge::DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: "beta".to_string(),
        };
        let head = tenant.store.head(&beta).await.expect("the head");
        assert_eq!(head.expect("the settled head").version, 1);
    }

    /// A connection that cannot open a transaction is the fence being broken, not held: that is the one
    /// fence answer a pass counts as a tenant failure.
    #[tokio::test]
    async fn a_broken_fence_is_a_tenant_failure_not_a_skip() {
        let world = world(&["acme"]).await;
        world.tenants["acme"]
            .db
            .connection
            .close()
            .await
            .expect("the test tenant closes");
        let report = sweeper(&world, 64)
            .run_pass(&|| false)
            .await
            .expect("the pass survives one tenant");
        assert_eq!(report.failures, 1, "{report:?}");
        assert!(report.settled.is_empty(), "{report:?}");
    }

    /// The report without the metadata scan's counts: these cases pin settlement and release, and
    /// the scan has its own cases.
    fn without_metadata(report: &SweepReport) -> SweepReport {
        SweepReport {
            metadata_reconciled: 0,
            metadata_skipped: 0,
            metadata_failures: 0,
            metadata_deferred: 0,
            ..report.clone()
        }
    }

    async fn sweep(sweeper: &Arc<Sweeper>) -> SweepReport {
        match sweeper.run_once().await {
            Ok(report) => report,
            Err(reject) => panic!("the sweep: {reject:?}"),
        }
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }

    fn operation(principal_id: &str, request_id: &str) -> OperationId {
        operation_id(
            principal_id,
            &super::intent::operation_request_id(COLLECTION, request_id),
        )
        .expect("the operation id")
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
            collection: COLLECTION,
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
            expect_ok(
                intent::admit(&db.connection, &intent).await,
                "the admission"
            ),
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
            intent::retry(
                &db.connection,
                &observed,
                &attempt.0,
                lease_expires_at,
                &targets,
            )
            .await,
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
            read_intent_in(&db.connection, COLLECTION, principal_id, request_id).await,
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
            without_metadata(&report),
            SweepReport {
                settled: Vec::new(),
                released: vec!["req-one".to_string()],
                skipped: Vec::new(),
                failures: 0,
                ..SweepReport::default()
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
                read_claim(&tenant.db.connection, COLLECTION, "alpha").await,
                "the claim"
            )
            .is_none(),
            "R3 deleted this request's reservation"
        );
        assert_eq!(
            expect_ok(
                receipt(
                    &tenant.db.connection,
                    &tenant.store,
                    COLLECTION,
                    PRINCIPAL,
                    "req-one"
                )
                .await,
                "the receipt"
            ),
            Receipt::Unknown,
            "a revoked attempt is never in_flight"
        );

        // Two passes on one store are idempotent: the second selects nothing and moves nothing.
        let once = read_row(&tenant.db, PRINCIPAL, "req-one").await;
        assert_eq!(
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default()
        );
        assert_eq!(read_row(&tenant.db, PRINCIPAL, "req-one").await, once);
    }

    /// A host that owns a worker but no executor still releases: its I2/I3 SQL is awaited on the
    /// caller's runtime, never driven through the inline completion on a worker thread.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_release_without_a_host_executor_finishes_on_the_caller() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded_inline();
        assert!(
            services.completion_is_inline(),
            "the fixture composes a worker but no executor"
        );
        let world = world_on(&["acme"], services).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-inline", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-inline",
            &["alpha"],
            EXPIRED,
        )
        .await;
        stage(&tenant.store, &attempt, PRINCIPAL, "req-inline", "alpha").await;
        let observed = read_row(&tenant.db, PRINCIPAL, "req-inline").await;

        let released = release(&tenant.db.connection, &tenant.store, &observed).await;
        assert!(
            matches!(released, SpokeResult::Ok(Release::Released)),
            "the release answered: {released:?}"
        );
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Revoked)
        );
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-inline").await.state,
            IntentState::Released
        );
    }

    /// A host whose worker refuses the release's job answers the refusal: the cleanup's SQL is
    /// never driven on the caller's thread as a fallback, so the row is left for the next pass.
    ///
    /// The cleanup runs as one job on the host's worker — the owned lease and the exclusion travel
    /// with it — so the worker's refusal is the release's answer whatever executor the host also
    /// installed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_release_whose_host_worker_refuses_answers_the_refusal() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let world = world_on(&["acme"], services).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-worker", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-worker",
            &["alpha"],
            EXPIRED,
        )
        .await;
        stage(&tenant.store, &attempt, PRINCIPAL, "req-worker", "alpha").await;
        let observed = read_row(&tenant.db, PRINCIPAL, "req-worker").await;

        // Only the release's composition refuses; the world above was built on a working worker.
        let refusing = tenant
            .store
            .as_ref()
            .clone()
            .with_host_services(crate::spoke::entry::host_fixture::failing());
        assert!(
            !refusing.services().completion_is_inline(),
            "the composed host still installed an executor"
        );
        let refused = release(&tenant.db.connection, &refusing, &observed).await;
        let reject = match refused {
            SpokeResult::Reject(reject) => reject,
            other => panic!("the host worker refused the release job: {other:?}"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the fixed details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-worker").await.state,
            IntentState::Staging,
            "the refused I3 left the row for the next pass"
        );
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
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default(),
            "a pass after the release is a no-op"
        );
    }

    /// QC3-2 / PR #163: a held staging lock is local to its intent. The pass skips that row — no
    /// tenant failure, no release budget consumed — and a busy ref is productive release work,
    /// not an acquisition wait, so the row behind it still releases in the same pass.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_busy_staging_ref_skips_its_row_without_spending_the_wait_budget() {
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
            without_metadata(&report),
            SweepReport {
                settled: Vec::new(),
                released: vec!["req-two".to_string()],
                skipped: vec!["req-one".to_string()],
                failures: 0,
                ..SweepReport::default()
            },
            "the busy row is skipped without spending acquisition budget, so the row behind it releases"
        );
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-one").await.state,
            IntentState::Staging,
            "the busy row keeps its reservation for a later pass"
        );
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-two").await.state,
            IntentState::Released,
            "the row behind the busy one still released in this pass"
        );
        assert!(
            expect_ok(
                read_claim(&tenant.db.connection, COLLECTION, "alpha").await,
                "the busy row's claim"
            )
            .is_some(),
            "nothing released a claim the busy row still owns"
        );
        std::fs::remove_file(&guard).expect("release the staging lock");
        let released = sweep(&sweeper(&world, 64)).await.released;
        assert_eq!(
            released,
            vec!["req-one".to_string()],
            "the next pass releases the row the busy lock deferred"
        );
    }

    /// r5: a batch decided before the Mind-scoped operation id keeps its durable decision under
    /// the legacy principal-wide id; the sweeper follows that decision and never releases the
    /// already-decided batch as undecided.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_batch_decided_under_the_legacy_operation_id_is_skipped_and_settled() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let entries = ["alpha", "beta"];
        admit(&tenant.db, PRINCIPAL, "req-legacy-sweep", &entries, EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-legacy-sweep",
            &entries,
            EXPIRED,
        )
        .await;
        let alpha = stage(
            &tenant.store,
            &attempt,
            PRINCIPAL,
            "req-legacy-sweep",
            "alpha",
        )
        .await;
        let beta = stage(
            &tenant.store,
            &attempt,
            PRINCIPAL,
            "req-legacy-sweep",
            "beta",
        )
        .await;
        let legacy = operation_id(PRINCIPAL, "req-legacy-sweep").expect("the legacy id");
        let scoped = operation(PRINCIPAL, "req-legacy-sweep");
        assert!(legacy != scoped, "the two spellings differ");
        let guard = lock_head(tenant, "beta");
        tenant
            .store
            .publish_batch_typed(&legacy, &attempt, &[alpha, beta], None, false)
            .await
            .expect("the legacy decision");
        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(
            report.skipped,
            vec!["req-legacy-sweep".to_string()],
            "the legacy decision is found by the skip read"
        );
        assert!(report.released.is_empty());
        std::fs::remove_file(&guard).expect("release the head lock");
        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(
            report.settled,
            vec![legacy.key()],
            "the roll-forward settles the legacy decision"
        );
        let row = read_row(&tenant.db, PRINCIPAL, "req-legacy-sweep").await;
        assert_eq!(
            row.receipt,
            Some(mindcore_sqlite::entry::ReceiptState::Committed)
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
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-batch").await.receipt,
            None,
            "a skipped row is untouched"
        );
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
        // Settlement published the busy target, so the row now has durable publication evidence.
        // The proof is complete at this point, so the pass finishes the row itself instead of
        // leaving it to a read: never released.
        assert!(
            report.released.is_empty(),
            "a released row for a durable publication denies its document"
        );
        assert!(
            report.skipped.is_empty(),
            "the settled record is the proof, so this pass writes the receipt: {report:?}"
        );
        assert!(tenant.store.pending_batches().expect("pending").is_empty());
        assert!(
            tenant
                .store
                .settled_outcome(&operation)
                .expect("settled")
                .is_some(),
            "the batch settled"
        );
        let settled_row = read_row(&tenant.db, PRINCIPAL, "req-batch").await;
        assert_eq!(
            settled_row.state,
            IntentState::Settled,
            "the pass finished the row with its receipt"
        );
        assert_eq!(settled_row.receipt, Some(ReceiptState::Committed));

        // Nothing is left: no expired row, no decision, and a read answers from the receipt this
        // pass wrote rather than doing the repair itself.
        assert_eq!(
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default()
        );
        assert!(matches!(
            expect_ok(
                receipt(
                    &tenant.db.connection,
                    &tenant.store,
                    COLLECTION,
                    PRINCIPAL,
                    "req-batch"
                )
                .await,
                "the receipt"
            ),
            Receipt::Committed(_)
        ));
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-batch").await,
            settled_row
        );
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

    /// QC3-P2-3: the stop is consulted between units of work, so a backlog of unreleasable
    /// intents cannot hold a pass past it. One row releases, the flag lands while the pass is
    /// parked ahead of the next row, and everything behind it — including the second tenant — is
    /// left for the next pass, which a cleared stop then finishes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_between_intents_ends_the_pass_after_the_row_in_flight() {
        let world = world(&["acme", "globex"]).await;
        let acme = &world.tenants["acme"];
        let globex = &world.tenants["globex"];
        admit(&acme.db, PRINCIPAL, "req-one", &["alpha"], EXPIRED).await;
        admit(&acme.db, PRINCIPAL, "req-two", &["beta"], EXPIRED).await;
        admit(&globex.db, PRINCIPAL, "req-g", &["alpha"], EXPIRED).await;

        // Park the pass ahead of req-one's release, land the stop while it waits, then let the
        // row in flight finish: the check runs at the top of every later row and every tenant.
        let stop = Arc::new(AtomicBool::new(false));
        let key = row_gate(&acme.db, PRINCIPAL, "req-one");
        let root_gate = gate::RootGuard::new(acme.store.repository_path());
        root_gate.arm(&key);
        let passing = sweeper(&world, 64);
        let flagged = Arc::clone(&stop);
        let running = tokio::spawn(async move {
            let stopping = || flagged.load(Ordering::SeqCst);
            passing.run_once_until(&stopping).await
        });
        if let Err(error) = root_gate.wait_until_parked_timeout(&key, Duration::from_secs(10)) {
            root_gate.release(&key);
            panic!("{error}");
        }
        stop.store(true, Ordering::SeqCst);
        root_gate.release(&key);

        let report = running.await.expect("the sweep task").expect("the pass");
        assert_eq!(
            report.released,
            vec!["req-one".to_string()],
            "the row in flight finished: {report:?}"
        );
        assert!(
            report.skipped.is_empty() && report.failures == 0,
            "{report:?}"
        );
        assert_eq!(
            read_row(&acme.db, PRINCIPAL, "req-two").await.state,
            IntentState::Staging,
            "the row behind the stop was never visited"
        );
        assert_eq!(
            read_row(&globex.db, PRINCIPAL, "req-g").await.state,
            IntentState::Staging,
            "the tenant behind the stop was never opened"
        );

        // An already-signalled pass schedules nothing at all.
        let passing = sweeper(&world, 64);
        let flagged = Arc::clone(&stop);
        let stopping = || flagged.load(Ordering::SeqCst);
        let report = passing.run_once_until(&stopping).await.expect("the pass");
        assert_eq!(report, SweepReport::default(), "{report:?}");

        stop.store(false, Ordering::SeqCst);
        assert_eq!(
            sweep(&sweeper(&world, 64)).await.released,
            vec!["req-two".to_string(), "req-g".to_string()],
            "the next pass finishes what the stopped pass left behind"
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
                intent::retry(
                    &tenant.db.connection,
                    &observed,
                    &second.0,
                    FUTURE,
                    &targets
                )
                .await,
                "the retry"
            ),
            Some(2)
        );

        assert_eq!(
            expect_ok(
                release(&tenant.db.connection, &tenant.store, &observed).await,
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
                read_claim(&tenant.db.connection, COLLECTION, "alpha").await,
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
                    read_claim(&tenant.db.connection, COLLECTION, entry_id).await,
                    "the claim"
                )
                .expect("the claim")
                .state,
                ClaimState::Reserved
            );
        }

        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(
            report.settled,
            vec![operation.key()],
            "the roll-forward settled the batch and the pass wrote its receipt: {report:?}"
        );
        assert!(
            report.released.is_empty(),
            "the publication is durable, so the row is never released: {report:?}"
        );
        assert!(
            report.skipped.is_empty(),
            "the settled record is the proof, so this pass finishes the row: {report:?}"
        );
        for entry_id in entries {
            let claim = expect_ok(
                read_claim(&tenant.db.connection, COLLECTION, entry_id).await,
                "the claim survives the settlement",
            )
            .expect("the claim survives the settlement");
            assert_eq!(claim.state, ClaimState::Published, "{entry_id}");
            assert!(claim.principal_id.is_none() && claim.request_id.is_none());
        }
        let settled_row = read_row(&tenant.db, PRINCIPAL, "req-crash").await;
        assert_eq!(
            settled_row.state,
            IntentState::Settled,
            "the pass finished the row with the receipt the settled record proves"
        );
        assert_eq!(settled_row.receipt, Some(ReceiptState::Committed));
        assert_eq!(
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default(),
            "nothing is left: the row left the expiry queue"
        );
        assert!(matches!(
            expect_ok(
                receipt(
                    &tenant.db.connection,
                    &tenant.store,
                    COLLECTION,
                    PRINCIPAL,
                    "req-crash"
                )
                .await,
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

    /// A decision landing after the pass's batch read is never a release and never a failure.
    /// With the head-self proof the decider goes further: the late decision's heads carry this
    /// request's attribution, so the witness answers `committed` ahead of the decided check and
    /// the pass settles the row from proof instead of parking it for a person.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_decision_landing_after_the_read_settles_from_proof() {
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
        let key = row_gate(&tenant.db, PRINCIPAL, "req-late");
        let root_gate = gate::RootGuard::new(tenant.store.repository_path());
        root_gate.arm(&key);
        let sweeper = sweeper(&world, 64);
        let running = tokio::spawn(async move {
            match sweeper.run_once().await {
                Ok(report) => report,
                Err(reject) => panic!("the sweep: {reject:?}"),
            }
        });
        root_gate
            .wait_until_parked_timeout(&key, Duration::from_secs(10))
            .expect("the pass parked");
        // Release before asserting: a failed decision must not leave the parked pass running.
        let decided = tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[alpha, beta], None, false)
            .await;
        root_gate.release(&key);
        decided.expect("the late decision");

        let report = running.await.expect("the sweep task");
        assert_eq!(
            report.settled,
            vec![operation.key()],
            "the late decision is settled from the heads' attribution, not parked: {report:?}"
        );
        assert!(
            report.released.is_empty() && report.skipped.is_empty(),
            "the row is neither released nor left for a person: {report:?}"
        );
        assert_eq!(report.failures, 0, "a late decision is not a failure");
        let settled_row = read_row(&tenant.db, PRINCIPAL, "req-late").await;
        assert_eq!(settled_row.state, IntentState::Settled);
        assert_eq!(settled_row.receipt, Some(ReceiptState::Committed));
        for entry_id in entries {
            let claim = expect_ok(
                read_claim(&tenant.db.connection, COLLECTION, entry_id).await,
                "the claim",
            )
            .expect("the claim");
            assert_eq!(claim.state, ClaimState::Published, "{entry_id}");
            assert!(claim.principal_id.is_none() && claim.request_id.is_none());
        }
        assert!(
            matches!(
                expect_ok(
                    receipt(&tenant.db.connection, &tenant.store, COLLECTION, PRINCIPAL, "req-late").await,
                    "the receipt"
                ),
                Receipt::Committed(ref outcomes)
                    if outcomes.len() == 2
                        && outcomes.iter().all(|outcome| outcome.published)
            ),
            "both targets are named published"
        );
    }

    /// QC1-01 / QC3-P1-1: a single create can win its head compare-and-swap between the release's
    /// proof and the revocation — `publish` and `discard` take the same attempt fence, so the head
    /// lands while this pass waits behind it. The second proof sees it and finishes the row with
    /// its own receipt: the claim is promoted, never deleted, and the row leaves the expiry queue.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_publish_between_the_proof_and_the_revocation_settles_from_proof() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-window", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-window",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let candidate = stage(&tenant.store, &attempt, PRINCIPAL, "req-window", "alpha").await;
        let operation = operation(PRINCIPAL, "req-window");
        // A second handle is the writer that can publish beside this pass: the pass holds this
        // handle's tenant exclusion, not that one's. Opened before the park, because recovery
        // takes the attempt fences the parked release will hold.
        let writer = GitDocumentStore::open(tenant.store.repository_path())
            .expect("a second handle")
            .with_host_services(crate::spoke::entry::host_fixture::threaded().0);

        // Park the release between its proof and R1, publish from the other handle — the write
        // wins the attempt fence and the head — then let it run.
        let key = format!("release:{PRINCIPAL}:req-window");
        let root_gate = gate::RootGuard::new(tenant.store.repository_path());
        root_gate.arm(&key);
        let passing = sweeper(&world, 64);
        let running = tokio::spawn(async move {
            match passing.run_once().await {
                Ok(report) => report,
                Err(reject) => panic!("the sweep: {reject:?}"),
            }
        });
        if let Err(error) = root_gate.wait_until_parked_timeout(&key, Duration::from_secs(10)) {
            root_gate.release(&key);
            panic!("{error}");
        }
        let published = writer.publish(&attempt, &candidate).await;
        root_gate.release(&key);
        published.expect("the publication that queued behind the pass");

        // R1 froze the head the first proof never saw, so the second proof explains it: the row
        // settles instead of leaving a reserved claim no retry can clear.
        let report = running.await.expect("the sweep task");
        assert_eq!(
            report.settled,
            vec![operation.key()],
            "the publication that won the window is proved into its receipt: {report:?}"
        );
        assert!(
            report.released.is_empty() && report.skipped.is_empty() && report.failures == 0,
            "{report:?}"
        );
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Revoked),
            "R1 ran before the second proof: the write can publish no further"
        );
        assert!(
            staging_refs(tenant).is_empty(),
            "R2 collected the staging set"
        );
        let claim = expect_ok(
            read_claim(&tenant.db.connection, COLLECTION, "alpha").await,
            "the claim",
        )
        .expect("the claim");
        assert_eq!(claim.state, ClaimState::Published, "the claim survives I3");
        assert!(claim.principal_id.is_none() && claim.request_id.is_none());
        let settled = read_row(&tenant.db, PRINCIPAL, "req-window").await;
        assert_eq!(settled.state, IntentState::Settled);
        assert_eq!(settled.receipt, Some(ReceiptState::Committed));
        let answer = expect_ok(
            receipt(
                &tenant.db.connection,
                &tenant.store,
                COLLECTION,
                PRINCIPAL,
                "req-window",
            )
            .await,
            "the receipt",
        );
        assert!(
            matches!(&answer, Receipt::Committed(outcomes)
                if outcomes.len() == 1 && outcomes[0].entry_id == "alpha"),
            "the receipt names the publication the window held"
        );
        assert_eq!(
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default(),
            "the settled row has left the expiry queue"
        );
    }

    /// A registry that counts live mutating workers, for the drain-order fixtures.
    struct DrainCounter {
        live: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl mindcore_spi::MutatingWorkRegistry for DrainCounter {
        fn register(&self) -> mindcore_spi::WorkerRegistration {
            let live = Arc::clone(&self.live);
            live.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            mindcore_spi::WorkerRegistration::new(Box::new(move || {
                live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }))
        }
    }

    /// Q01-AC60: a real pass settles first, then competes with a held tenant exclusion for an
    /// expired row. The release answers `Skipped` inside the 250 ms bound, runs no Git, and the
    /// tenant continues as soon as the exclusion is free.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_pass_releases_behind_a_held_exclusion_within_its_bound() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        // A decided batch the pass settles before it reaches the release scan.
        admit(
            &tenant.db,
            PRINCIPAL,
            "req-settled-first",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-settled-first",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let candidate = stage(
            &tenant.store,
            &attempt,
            PRINCIPAL,
            "req-settled-first",
            "alpha",
        )
        .await;
        let operation = operation(PRINCIPAL, "req-settled-first");
        tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[candidate], None, false)
            .await
            .expect("the decision");
        // The expired row the release scan reaches after the settlement.
        admit(
            &tenant.db,
            PRINCIPAL,
            "req-held-release",
            &["beta"],
            EXPIRED,
        )
        .await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-held-release",
            &["beta"],
            EXPIRED,
        )
        .await;
        let _candidate = stage(
            &tenant.store,
            &attempt,
            PRINCIPAL,
            "req-held-release",
            "beta",
        )
        .await;

        let key = row_gate(&tenant.db, PRINCIPAL, "req-held-release");
        let root_gate = gate::RootGuard::new(&tenant.db.repo_path);
        root_gate.arm(&key);
        let world_repos = Arc::clone(&world.repos);
        let world_tenants = Arc::clone(&world.authorities);
        let passing = tokio::spawn(async move {
            let sweeper = Sweeper::new(world_tenants, world_repos, Duration::from_secs(600), 64);
            match sweeper.run_once().await {
                Ok(report) => report,
                Err(reject) => panic!("the sweep: {reject:?}"),
            }
        });
        let root_for_wait = tenant.db.repo_path.clone();
        let key_for_wait = key.clone();
        tokio::task::spawn_blocking(move || gate::wait_until_parked(&root_for_wait, &key_for_wait))
            .await
            .expect("the pass reached the release seam");

        // The settlement already ran free; now hold the exclusion the release needs.
        let held = tenant.store.acquire_writer_exclusion().await;
        let began = std::time::Instant::now();
        root_gate.release(&key);
        let report = tokio::time::timeout(std::time::Duration::from_secs(10), passing)
            .await
            .expect("the pass finished")
            .expect("the pass task");
        let elapsed = began.elapsed();
        assert!(
            report.skipped.contains(&"req-held-release".to_owned()),
            "the held exclusion skipped the row: {report:?}"
        );
        assert!(
            elapsed >= SETTLEMENT_FENCE_WAIT,
            "the pass waited its bound before skipping: {elapsed:?}"
        );
        assert!(
            elapsed <= SETTLEMENT_FENCE_WAIT + std::time::Duration::from_secs(2),
            "the pass bounded its wait: {elapsed:?}"
        );
        assert_eq!(report.failures, 0, "{report:?}");
        let row = read_row(&tenant.db, PRINCIPAL, "req-held-release").await;
        assert_eq!(
            row.state,
            IntentState::Staging,
            "the skipped row was not released"
        );
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Live),
            "no Git work ran for the skipped row"
        );
        assert!(
            !staging_refs(tenant).is_empty(),
            "the skipped row kept its staging refs"
        );

        // The tenant continues once the exclusion is free.
        drop(held);
        let released = release(
            &tenant.db.connection,
            &tenant.store,
            &read_row(&tenant.db, PRINCIPAL, "req-held-release").await,
        )
        .await;
        assert!(
            matches!(released, SpokeResult::Ok(Release::Released)),
            "the tenant released the row after the conflict cleared: {released:?}"
        );
    }

    /// Regression (a): the release budget is not a wall clock started before the scan. Time spent
    /// parked before `release_background` — here past `SETTLEMENT_FENCE_WAIT` — leaves an
    /// uncontended release free to run instead of falsely skipping the row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paused_row_past_the_fence_wait_still_releases_uncontended() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-paused", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-paused",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let _candidate = stage(&tenant.store, &attempt, PRINCIPAL, "req-paused", "alpha").await;

        let key = row_gate(&tenant.db, PRINCIPAL, "req-paused");
        let root_gate = gate::RootGuard::new(&tenant.db.repo_path);
        root_gate.arm(&key);
        let passing = sweeper(&world, 64);
        let running = tokio::spawn(async move {
            match passing.run_once().await {
                Ok(report) => report,
                Err(reject) => panic!("the sweep: {reject:?}"),
            }
        });
        if let Err(error) = root_gate.wait_until_parked_timeout(&key, Duration::from_secs(10)) {
            root_gate.release(&key);
            panic!("{error}");
        }
        tokio::time::sleep(SETTLEMENT_FENCE_WAIT + Duration::from_millis(100)).await;
        root_gate.release(&key);

        let report = tokio::time::timeout(Duration::from_secs(10), running)
            .await
            .expect("the pass finished")
            .expect("the pass task");
        assert_eq!(
            report.released,
            vec!["req-paused".to_string()],
            "the uncontended release ran after the park: {report:?}"
        );
        assert!(
            report.skipped.is_empty() && report.failures == 0,
            "{report:?}"
        );
        assert_eq!(
            read_row(&tenant.db, PRINCIPAL, "req-paused").await.state,
            IntentState::Released
        );
    }

    /// Regression (b): one scan shares one contended acquisition budget. Several expired rows
    /// behind a held writer exclusion spend `SETTLEMENT_FENCE_WAIT` once, and the rows after the
    /// budget ran out skip immediately instead of re-timing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_contended_scan_spends_the_wait_budget_once() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let rows = [
            ("req-wait-a", "alpha"),
            ("req-wait-b", "beta"),
            ("req-wait-c", "gamma"),
        ];
        for (request, entry) in rows {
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
            let _candidate = stage(&tenant.store, &attempt, PRINCIPAL, request, entry).await;
        }

        let key = row_gate(&tenant.db, PRINCIPAL, "req-wait-a");
        let root_gate = gate::RootGuard::new(&tenant.db.repo_path);
        root_gate.arm(&key);
        let passing = sweeper(&world, 64);
        let running = tokio::spawn(async move {
            match passing.run_once().await {
                Ok(report) => report,
                Err(reject) => panic!("the sweep: {reject:?}"),
            }
        });
        if let Err(error) = root_gate.wait_until_parked_timeout(&key, Duration::from_secs(10)) {
            root_gate.release(&key);
            panic!("{error}");
        }
        // Spend past the fence wait before the first contended acquisition, then hold the
        // exclusion the scan needs.
        tokio::time::sleep(SETTLEMENT_FENCE_WAIT + Duration::from_millis(100)).await;
        let held = tenant.store.acquire_writer_exclusion().await;
        let began = std::time::Instant::now();
        root_gate.release(&key);

        let report = tokio::time::timeout(Duration::from_secs(10), running)
            .await
            .expect("the pass finished")
            .expect("the pass task");
        let elapsed = began.elapsed();
        drop(held);
        assert_eq!(
            report.skipped,
            vec![
                "req-wait-a".to_string(),
                "req-wait-b".to_string(),
                "req-wait-c".to_string()
            ],
            "every contended row skipped: {report:?}"
        );
        assert!(
            report.released.is_empty() && report.failures == 0,
            "{report:?}"
        );
        assert!(
            elapsed >= SETTLEMENT_FENCE_WAIT,
            "the scan waited its one budget for the held exclusion: {elapsed:?}"
        );
        assert!(
            elapsed <= SETTLEMENT_FENCE_WAIT + Duration::from_millis(400),
            "later rows spent no second budget: {elapsed:?}"
        );
        for (request, _) in rows {
            assert_eq!(
                read_row(&tenant.db, PRINCIPAL, request).await.state,
                IntentState::Staging,
                "a skipped row stays for the next pass"
            );
        }
    }

    /// Q01-AC51/AC52: a background settlement that cannot take the tenant exclusion inside its
    /// patience answers `Busy` without touching the fence or submitting any Git work.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_exclusion_answers_busy_within_the_settlement_patience() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let store = (*tenant.store).clone().with_host_services(services.clone());
        let held = store.acquire_writer_exclusion().await;

        let began = std::time::Instant::now();
        let settled = settle_tenant(
            &tenant.db.connection,
            &store,
            FenceWait::Skip,
            &services,
            None,
            &[],
        )
        .await;
        let elapsed = began.elapsed();
        assert!(
            matches!(settled, Ok(Settlement::Busy)),
            "a held exclusion bounds the background pass"
        );
        assert!(
            elapsed <= SETTLEMENT_FENCE_WAIT + std::time::Duration::from_millis(400),
            "the whole acquisition window is one bounded deadline: {elapsed:?}"
        );
        assert!(
            ran_on.lock().expect("worker record").is_empty(),
            "a busy pass starts no Git work"
        );
        // The fence was never taken either: it is free while the exclusion is held.
        let fence = expect_ok(
            crate::spoke::entry::acquire(&tenant.db.connection).await,
            "the fence after a busy pass",
        );
        drop(fence);
        drop(held);
    }

    /// Q02: the default host clock ends the settlement patience under a normal wake-driven
    /// executor: the waiting task is woken at the deadline instead of relying on the executor to
    /// re-poll a future that never registers a wake.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_default_host_clock_ends_the_settlement_patience_with_a_wake() {
        let world = world_on(&["acme"], HostServices::single_threaded()).await;
        let tenant = &world.tenants["acme"];
        let held = tenant.store.acquire_writer_exclusion().await;
        let settled = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            settle_tenant(
                &tenant.db.connection,
                &tenant.store,
                FenceWait::Skip,
                world.repos.services(),
                None,
                &[],
            ),
        )
        .await
        .expect("the default clock ends the patience without a re-poll");
        assert!(
            matches!(settled, Ok(Settlement::Busy)),
            "a held exclusion bounds the background pass"
        );
        drop(held);
    }

    /// Q01-AC42/AC50/AC52: a release's drain registration and exclusion live in the surviving
    /// cleanup job, and the SQL finish runs there too, so cancelling the waiting caller neither
    /// empties the registry while R1/R2 mutate Git nor skips I2/I3.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_release_finishes_its_sql_in_the_surviving_job() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-drain", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-drain",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let _candidate = stage(&tenant.store, &attempt, PRINCIPAL, "req-drain", "alpha").await;
        let observed = read_row(&tenant.db, PRINCIPAL, "req-drain").await;

        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (services, gate) = crate::spoke::entry::host_fixture::gated();
        let store = (*tenant.store)
            .clone()
            .with_host_services(services.clone())
            .with_mutating_work_registry(Arc::new(DrainCounter {
                live: Arc::clone(&live),
            }));
        let connection = tenant.db.connection.clone();
        let releasing = tokio::spawn(async move { release(&connection, &store, &observed).await });
        assert!(
            gate.wait_started(std::time::Duration::from_secs(5)),
            "the release submitted its Git job"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the cleanup registered its mutating worker"
        );
        releasing.abort();
        let _ = releasing.await;
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the cancelled caller does not unregister the queued cleanup"
        );
        gate.release();
        let mut drained = false;
        for _ in 0..500 {
            if live.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                drained = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(drained, "the surviving job released its registration");
        // R1/R2 ran inside the job and so did I3: the surviving owner finishes the cleanup even
        // though the caller is gone.
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Revoked),
            "the worker revoked the attempt before the caller disappeared"
        );
        let row = read_row(&tenant.db, PRINCIPAL, "req-drain").await;
        assert_eq!(
            row.state,
            IntentState::Released,
            "the surviving owner finished the SQL release"
        );
    }

    /// Q01-AC43: gate publication and a sweep release share one per-tenant exclusion, so a
    /// writer waits for the release's Git/SQL sequence instead of entering beside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_write_and_a_release_wait_on_the_same_writer_exclusion() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        expect_ok(
            crate::spoke::entry::activation::activate(&tenant.db.connection).await,
            "activation",
        );
        admit(&tenant.db, PRINCIPAL, "req-shared", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-shared",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let _candidate = stage(&tenant.store, &attempt, PRINCIPAL, "req-shared", "alpha").await;
        let observed = read_row(&tenant.db, PRINCIPAL, "req-shared").await;

        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let store = (*tenant.store).clone().with_host_services(services.clone());
        let held = store.acquire_writer_exclusion().await;

        let connection = tenant.db.connection.clone();
        let release_store = store.clone();
        let releasing = tokio::spawn({
            let observed = observed.clone();
            async move { release(&connection, &release_store, &observed).await }
        });
        let write_pool = tenant.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let mut writing = tokio::spawn(async move {
            let bytes = b"---\ncanonical_path: docs/spec.beta\nsummary: Test document\n---\n\n# Test Document\n\n## Part {#part kind=note}\n\nthe beta body.\n";
            crate::spoke::entry::gate::write(
                &write_pool,
                &write_store,
                &crate::spoke::entry::gate::GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: "session-7",
                    request_id: "req-shared-write",
                    request_digest: &"0".repeat(64),
                    tool: "knowledge-port",
                    targets: vec![crate::spoke::entry::gate::Target {
                        collection: COLLECTION.to_string(),
                        entry_id: "spec.beta".to_string(),
                        base: None,
                        bytes: bytes.to_vec(),
                    }],
                    dependencies: None,
                    lease_expires_at: EXPIRED,
                },
                &write_services,
            )
            .await
        });
        if let Ok(finished) =
            tokio::time::timeout(std::time::Duration::from_millis(150), &mut writing).await
        {
            panic!("a write entered while the release held the tenant exclusion: {finished:?}");
        }
        let mut releasing = releasing;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut releasing)
                .await
                .is_err(),
            "the release waited for the exclusion it would take"
        );
        drop(held);
        let released = tokio::time::timeout(std::time::Duration::from_secs(10), releasing)
            .await
            .expect("the release finished once the exclusion was free")
            .expect("the release task");
        assert!(
            matches!(released, SpokeResult::Ok(_)),
            "the release answered: {released:?}"
        );
        let written = tokio::time::timeout(std::time::Duration::from_secs(10), writing)
            .await
            .expect("the write finished once the exclusion was free")
            .expect("the write task");
        assert!(
            matches!(written, SpokeResult::Ok(_)),
            "the write answered: {written:?}"
        );
    }

    /// Q01-AC40: preparation is SQL only and the release decision is Git, taken on the worker.
    ///
    /// The store the cleanup runs on records every `Blocking` submission: a preparation that read
    /// Git, or a Git segment that submitted a job to the queue it occupies, would show up there —
    /// and a saturated single-slot worker (which these services also are) would deadlock.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn release_prepare_is_sql_only_and_git_owns_release_decision() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-prepare", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-prepare",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let candidate = stage(&tenant.store, &attempt, PRINCIPAL, "req-prepare", "alpha").await;
        let operation = operation(PRINCIPAL, "req-prepare");
        tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[candidate], None, false)
            .await
            .expect("the decision");
        let observed = read_row(&tenant.db, PRINCIPAL, "req-prepare").await;

        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let store = (*tenant.store).clone().with_host_services(services);
        let mut lease = tenant
            .db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let preparation = match ReleaseCleanup::prepare(&mut lease, &observed).await {
            SpokeResult::Ok(preparation) => preparation,
            SpokeResult::Reject(reject) => panic!("the preparation: {reject:?}"),
        };
        assert_eq!(
            preparation.reserved_targets.len(),
            1,
            "the SQL claim names the target this request still reserves"
        );
        assert_eq!(
            preparation.sql_facts.witness.len(),
            1,
            "the witness is SQL read"
        );

        let settling = store.clone();
        let release = tokio::task::spawn_blocking(move || {
            ReleaseCleanup::git(&settling, &mut lease, preparation, &[])
        })
        .await
        .expect("the Git segment");
        assert!(
            matches!(release, SpokeResult::Ok(Some(Release::Settled))),
            "the worker's own decision settles the proven publication: {release:?}"
        );
        assert!(
            ran_on.lock().expect("worker record").is_empty(),
            "neither segment submitted to the worker queue it was running on"
        );
        let row = read_row(&tenant.db, PRINCIPAL, "req-prepare").await;
        assert_eq!(row.state, IntentState::Settled);
        assert_eq!(row.receipt, Some(ReceiptState::Committed));
    }

    /// Q01-AC40: the final segment is transaction I3 and nothing else.
    ///
    /// A head that appears after the Git segment cannot be proved by `finish`: the row is released
    /// with no receipt, exactly as the frozen order says, so no second boundary runs inside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn release_finish_does_not_rerun_boundary() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        admit(&tenant.db, PRINCIPAL, "req-finish", &["alpha"], EXPIRED).await;
        begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-finish",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let observed = read_row(&tenant.db, PRINCIPAL, "req-finish").await;
        let mut lease = tenant
            .db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let preparation = match ReleaseCleanup::prepare(&mut lease, &observed).await {
            SpokeResult::Ok(preparation) => preparation,
            SpokeResult::Reject(reject) => panic!("the preparation: {reject:?}"),
        };
        let proof = ReleaseCleanup::proof(&tenant.store, &preparation);
        assert!(
            matches!(proof, SpokeResult::Ok(Proof::Continue(None))),
            "unpublished and unreserved: the release continues to I3"
        );

        // A head lands after the proof — here a second request publishes the same document —
        // and I3 alone answers: a rerun boundary would stop at that head and keep the row.
        let other = tenant
            .store
            .begin_attempt()
            .await
            .expect("the other attempt");
        let other_candidate = stage(
            &tenant.store,
            &other,
            PRINCIPAL,
            "req-finish-other",
            "alpha",
        )
        .await;
        tenant
            .store
            .publish(&other, &other_candidate)
            .await
            .expect("the late publication");
        let released = ReleaseCleanup::finish(&mut lease, &observed).await;
        assert!(
            matches!(released, SpokeResult::Ok(Release::Released)),
            "the final segment releases without re-judging: {released:?}"
        );
        drop(lease);
        let row = read_row(&tenant.db, PRINCIPAL, "req-finish").await;
        assert_eq!(row.state, IntentState::Released);
        assert_eq!(row.receipt, None, "I3 writes no receipt");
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
                &tenant.db.connection,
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
            read_claim(&tenant.db.connection, COLLECTION, "alpha").await,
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
            read_claim(&tenant.db.connection, COLLECTION, "alpha").await,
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
                read_claim(&tenant.db.connection, COLLECTION, entry_id).await,
                "the claim",
            );
            assert_eq!(
                claim.as_ref().map(|claim| claim.state),
                Some(ClaimState::Reserved),
                "the reservation the failed I2 left: {claim:?}"
            );
        }

        // One pass. The proof sees published targets, so nothing is released and nothing is
        // revoked — and the evidence is complete, so the pass finishes the row itself: the
        // receipt the settled record proves is written, and the row leaves the expiry queue
        // without any read ever issuing the repair.
        let report = sweep(&sweeper(&world, 64)).await;
        assert!(
            report.released.is_empty(),
            "a durable publication is never released: {report:?}"
        );
        assert!(
            report.skipped.is_empty(),
            "the row is settled by this pass, not parked for a read: {report:?}"
        );
        assert_eq!(report.settled, vec![operation.key()], "{report:?}");

        // The claim is repaired, the head stands, and the row is *not* `released`.
        for entry_id in entries {
            let claim = expect_ok(
                read_claim(&tenant.db.connection, COLLECTION, entry_id).await,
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
        assert_eq!(
            after.state,
            IntentState::Settled,
            "the pass wrote the receipt a read would otherwise have written"
        );
        assert_eq!(after.receipt, Some(ReceiptState::Committed));

        // A read now answers from the receipt this pass wrote; nothing is left for a second pass.
        let answered = expect_ok(
            receipt(
                &tenant.db.connection,
                &tenant.store,
                COLLECTION,
                PRINCIPAL,
                "req-orphan",
            )
            .await,
            "the receipt read",
        );
        let outcomes = match answered {
            Receipt::Committed(outcomes) => outcomes,
            other => panic!("the receipt answers committed, not {other:?}"),
        };
        assert!(outcomes.iter().all(|outcome| outcome.published));
        assert_eq!(
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default()
        );
        let settled = read_row(&tenant.db, PRINCIPAL, "req-orphan").await;
        assert_eq!(settled.state, IntentState::Settled);
        assert_eq!(settled.receipt, Some(ReceiptState::Committed));
    }

    /// The write the release must never misjudge: v1 published, its I2 failed, and a later
    /// request published v2 before any pass ran. The head's attribution now names the successor,
    /// so a head-only proof would call v1 unexplained and release it — the same defect one
    /// version later. The receipt decider's proof survives supersession: the candidate it
    /// recorded is reachable from the moved head, so the row settles with the version **v1**
    /// published (`tenant-authority.md` §2.2, reachability with no depth cap).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_superseded_publication_settles_with_the_version_it_published() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let document = mindcore_spi::knowledge::DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: "alpha".to_string(),
        };
        admit(&tenant.db, PRINCIPAL, "req-v1", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-v1",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let v1 = stage(&tenant.store, &attempt, PRINCIPAL, "req-v1", "alpha").await;
        tenant
            .store
            .publish(&attempt, &v1)
            .await
            .expect("publish v1");

        // v1's lease is already expired, so the pass that runs before v2's write revokes the
        // attempt and collects its staging set (R1/R2). The commit and its attribution stay: the
        // Git-side collection is not the publication's undoing. The fence is also what let v2
        // stage the same document at all — a live staging set would refuse it.
        tenant.store.discard(&attempt).await.expect("revoke v1");
        tenant
            .store
            .discard_staging(&attempt)
            .expect("collect v1's staging set");

        // v2 publishes over it from another request's write: an update staged against the
        // version it saw. No intent row is admitted for it — the reservation on `alpha` is still
        // req-v1's, which is exactly the crash shape.
        let attempt2 = tenant.store.begin_attempt().await.expect("attempt");
        let v2 = tenant
            .store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/alpha",
                    bytes: b"# alpha, revised\n",
                    expected_base: Some(1),
                    attempt: &attempt2,
                },
                &Attribution {
                    principal: PRINCIPAL.to_string(),
                    session: "session-8".to_string(),
                    request_id: "req-v2".to_string(),
                    digest: "1".repeat(64),
                    tool: "knowledge-port".to_string(),
                    compiler: "canonical-knowledge/2".to_string(),
                    dependencies: Vec::new(),
                },
            )
            .await
            .expect("stage v2");
        tenant
            .store
            .publish(&attempt2, &v2)
            .await
            .expect("publish v2");
        assert_eq!(
            tenant
                .store
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(2),
            "v2 replaced v1 before any pass ran"
        );

        let report = sweep(&sweeper(&world, 64)).await;
        let operation = operation(PRINCIPAL, "req-v1");
        assert_eq!(
            report.settled,
            vec![operation.key()],
            "the pass finished the row: {report:?}"
        );
        assert!(
            report.released.is_empty(),
            "a superseded publication is still this request's: {report:?}"
        );
        assert!(
            report.skipped.is_empty() && report.failures == 0,
            "the superseded write is explained, so no decision is needed: {report:?}"
        );

        let settled = read_row(&tenant.db, PRINCIPAL, "req-v1").await;
        assert_eq!(settled.state, IntentState::Settled);
        assert_eq!(settled.receipt, Some(ReceiptState::Committed));
        assert!(
            matches!(
                expect_ok(
                    receipt(&tenant.db.connection, &tenant.store, COLLECTION, PRINCIPAL, "req-v1").await,
                    "the receipt"
                ),
                Receipt::Committed(ref outcomes)
                    if outcomes.len() == 1
                        && outcomes[0].entry_id == "alpha"
                        && outcomes[0].version == Some(1)
            ),
            "the receipt names the version this request published, not the successor's"
        );
        let claim = expect_ok(
            read_claim(&tenant.db.connection, COLLECTION, "alpha").await,
            "the claim",
        )
        .expect("the claim");
        assert_eq!(claim.state, ClaimState::Published);
        assert!(claim.principal_id.is_none() && claim.request_id.is_none());
        assert_eq!(
            tenant
                .store
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(2),
            "the successor's head stands, untouched by the repair"
        );
        assert_eq!(
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default(),
            "the settled row has left the expiry queue"
        );
    }

    /// A publication still **at** the head, with no witness row recorded: the attribution walk
    /// starts at the head's first parent, so the head itself is invisible to it and only the
    /// head commit's own attribution can prove this one. Without that proof the decider answered
    /// `in_flight` (the attempt is still live) and the release answered `needs-decision` — the
    /// row wedged forever although its publication is the head itself
    /// (`tenant-authority.md` §2.2, proof 1 in the decider's own list).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_publication_at_the_head_settles_from_the_heads_own_attribution() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let document = mindcore_spi::knowledge::DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: "alpha".to_string(),
        };
        admit(&tenant.db, PRINCIPAL, "req-head", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-head",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let v1 = stage(&tenant.store, &attempt, PRINCIPAL, "req-head", "alpha").await;
        tenant
            .store
            .publish(&attempt, &v1)
            .await
            .expect("publish v1");

        // The single-document path writes no batch decision, and the helpers record no witness
        // row: the head commit's attribution naming req-head is the only evidence there is.
        let head = tenant
            .store
            .head(&document)
            .await
            .expect("head")
            .expect("the head");
        assert_eq!(head.version, 1);
        assert_eq!(
            tenant
                .store
                .settled_outcome(&operation(PRINCIPAL, "req-head"))
                .expect("settled"),
            None,
            "no batch decision exists"
        );

        let report = sweep(&sweeper(&world, 64)).await;
        let operation = operation(PRINCIPAL, "req-head");
        assert_eq!(
            report.settled,
            vec![operation.key()],
            "the head itself is the proof: {report:?}"
        );
        assert!(
            report.released.is_empty() && report.skipped.is_empty() && report.failures == 0,
            "{report:?}"
        );
        let settled = read_row(&tenant.db, PRINCIPAL, "req-head").await;
        assert_eq!(settled.state, IntentState::Settled);
        assert_eq!(settled.receipt, Some(ReceiptState::Committed));
        assert!(
            matches!(
                expect_ok(
                    receipt(&tenant.db.connection, &tenant.store, COLLECTION, PRINCIPAL, "req-head").await,
                    "the receipt"
                ),
                Receipt::Committed(ref outcomes)
                    if outcomes.len() == 1
                        && outcomes[0].entry_id == "alpha"
                        && outcomes[0].version == Some(1)
            ),
            "the receipt names the version at the head"
        );
        let claim = expect_ok(
            read_claim(&tenant.db.connection, COLLECTION, "alpha").await,
            "the claim",
        )
        .expect("the claim");
        assert_eq!(claim.state, ClaimState::Published);
        assert!(claim.principal_id.is_none() && claim.request_id.is_none());
        assert_eq!(
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default(),
            "the settled row has left the expiry queue"
        );
    }

    /// The skip case the settle-from-proof fixture sits beside: a decision landing after the
    /// pass's batch read with one target still unpublished. `spec.a`'s head is provably this
    /// request's, but the whole witness stays `None` while `beta` has no head, so the decider
    /// answers `in_flight` and the release answers `needs-decision`: the row is skipped, the
    /// attempt stays live, and nothing Git-side moves. Settling here would write a receipt the
    /// evidence does not hold; revoking would kill a write that can still finish.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_late_decision_with_an_unpublished_target_is_skipped() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let entries = ["alpha", "beta"];
        admit(&tenant.db, PRINCIPAL, "req-late2", &entries, EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-late2",
            &entries,
            EXPIRED,
        )
        .await;
        let alpha = stage(&tenant.store, &attempt, PRINCIPAL, "req-late2", "alpha").await;
        let beta = stage(&tenant.store, &attempt, PRINCIPAL, "req-late2", "beta").await;
        let operation = operation(PRINCIPAL, "req-late2");

        // Park the pass after its batch read; decide with beta's head locked, so the decision
        // publishes alpha and leaves beta unpublished; then let the pass continue.
        let guard = lock_head(tenant, "beta");
        let key = row_gate(&tenant.db, PRINCIPAL, "req-late2");
        let root_gate = gate::RootGuard::new(tenant.store.repository_path());
        root_gate.arm(&key);
        let pass = sweeper(&world, 64);
        let running = tokio::spawn(async move {
            match pass.run_once().await {
                Ok(report) => report,
                Err(reject) => panic!("the sweep: {reject:?}"),
            }
        });
        root_gate
            .wait_until_parked_timeout(&key, Duration::from_secs(10))
            .expect("the pass parked");
        let decided = tenant
            .store
            .publish_batch_typed(&operation, &attempt, &[alpha, beta], None, false)
            .await;
        // The lock comes off **before** the pass resumes, so the beta lock cannot be what blocks
        // the release: what blocks it is the release's own guard, an unexplained head behind a
        // live reservation. The unlock result is captured, not asserted: waking the parked task
        // comes first, so a failed unlock fails the test instead of hanging it on a parked pass.
        let unlock = std::fs::remove_file(&guard);
        root_gate.release(&key);
        decided.expect("the late decision");
        unlock.expect("release the head lock");

        let report = running.await.expect("the sweep task");
        assert_eq!(
            report.skipped,
            vec!["req-late2".to_string()],
            "an unpublished target is never settled and never released: {report:?}"
        );
        assert!(
            report.settled.is_empty() && report.released.is_empty() && report.failures == 0,
            "{report:?}"
        );
        let row = read_row(&tenant.db, PRINCIPAL, "req-late2").await;
        assert_eq!(row.state, IntentState::Staging);
        assert_eq!(
            row.receipt, None,
            "no receipt is written without full proof"
        );
        assert_eq!(
            tenant.store.attempt_state(&attempt.0).expect("marker"),
            Some(AttemptState::Live),
            "the skip never revokes an attempt that can still publish"
        );
        let document = mindcore_spi::knowledge::DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: "beta".to_string(),
        };
        assert!(
            tenant.store.head(&document).await.expect("head").is_none(),
            "the unpublished target was never touched"
        );

        // The next pass settles the batch and the row from the record.
        let report = sweep(&sweeper(&world, 64)).await;
        assert_eq!(
            report.settled,
            vec![operation.key()],
            "the batch settles once its target can publish: {report:?}"
        );
        let settled_row = read_row(&tenant.db, PRINCIPAL, "req-late2").await;
        assert_eq!(settled_row.state, IntentState::Settled);
        assert_eq!(settled_row.receipt, Some(ReceiptState::Committed));
        assert_eq!(
            without_metadata(&sweep(&sweeper(&world, 64)).await),
            SweepReport::default()
        );
    }

    /// The settled report is scoped to the tenant whose pass did the settling: the same principal
    /// and request id can be mid-write in two tenants, and deduplicating against the whole report
    /// let one tenant's entry swallow the other's.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_tenants_settling_the_same_request_report_it_twice() {
        let world = world(&["acme", "beaux"]).await;
        for name in ["acme", "beaux"] {
            let tenant = &world.tenants[name];
            admit(&tenant.db, PRINCIPAL, "req-twin", &["alpha"], EXPIRED).await;
            let attempt = begin_attempt(
                &tenant.db,
                &tenant.store,
                PRINCIPAL,
                "req-twin",
                &["alpha"],
                EXPIRED,
            )
            .await;
            let v1 = stage(&tenant.store, &attempt, PRINCIPAL, "req-twin", "alpha").await;
            tenant
                .store
                .publish(&attempt, &v1)
                .await
                .expect("publish v1");
        }

        let report = sweep(&sweeper(&world, 64)).await;
        let key = operation(PRINCIPAL, "req-twin").key();
        assert_eq!(
            report.settled,
            vec![key.clone(), key],
            "each tenant's settlement is its own: {report:?}"
        );
        assert!(
            report.released.is_empty() && report.skipped.is_empty() && report.failures == 0,
            "{report:?}"
        );
        for name in ["acme", "beaux"] {
            let tenant = &world.tenants[name];
            assert_eq!(
                read_row(&tenant.db, PRINCIPAL, "req-twin").await.state,
                IntentState::Settled,
                "both tenants' rows settled"
            );
        }
    }

    /// A concurrent read's repair can write the receipt between this pass's row read and the
    /// decider's: the stale snapshot still says `staging`, so the state check lets the decider
    /// run — and only its `written == false` tells the pass it did not settle anything. Counting
    /// the row would claim another caller's work.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_settlement_a_concurrent_read_won_is_not_this_passs() {
        let world = world(&["acme"]).await;
        let tenant = &world.tenants["acme"];
        let document = mindcore_spi::knowledge::DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: "alpha".to_string(),
        };
        admit(&tenant.db, PRINCIPAL, "req-race", &["alpha"], EXPIRED).await;
        let attempt = begin_attempt(
            &tenant.db,
            &tenant.store,
            PRINCIPAL,
            "req-race",
            &["alpha"],
            EXPIRED,
        )
        .await;
        let v1 = stage(&tenant.store, &attempt, PRINCIPAL, "req-race", "alpha").await;
        tenant
            .store
            .publish(&attempt, &v1)
            .await
            .expect("publish v1");

        // Park the pass after its snapshot, run the concurrent read to its repair, then let the
        // pass continue into a decider that finds the receipt already stored.
        let key = row_gate(&tenant.db, PRINCIPAL, "req-race");
        let root_gate = gate::RootGuard::new(tenant.store.repository_path());
        root_gate.arm(&key);
        let sweeper = sweeper(&world, 64);
        let running = tokio::spawn(async move {
            match sweeper.run_once().await {
                Ok(report) => report,
                Err(reject) => panic!("the sweep: {reject:?}"),
            }
        });
        if let Err(error) = root_gate.wait_until_parked_timeout(&key, Duration::from_secs(10)) {
            root_gate.release(&key);
            panic!("{error}");
        }
        // Capture the read's result before releasing the pass: an assertion fired while the
        // blocked thread still waits would hang the suite instead of failing.
        let answered = receipt(
            &tenant.db.connection,
            &tenant.store,
            COLLECTION,
            PRINCIPAL,
            "req-race",
        )
        .await;
        root_gate.release(&key);
        let answered = expect_ok(answered, "the concurrent read");
        assert!(
            matches!(answered, Receipt::Committed(_)),
            "the read proves the publication and writes the receipt: {answered:?}"
        );

        let report = running.await.expect("the sweep task");
        assert!(
            report.settled.is_empty(),
            "the pass wrote nothing, so nothing is counted as its settlement: {report:?}"
        );
        assert!(
            report.released.is_empty() && report.skipped.is_empty() && report.failures == 0,
            "{report:?}"
        );
        let settled = read_row(&tenant.db, PRINCIPAL, "req-race").await;
        assert_eq!(settled.state, IntentState::Settled);
        assert_eq!(settled.receipt, Some(ReceiptState::Committed));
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
    }
}
