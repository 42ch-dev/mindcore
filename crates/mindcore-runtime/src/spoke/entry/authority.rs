//! One document store per tenant, opened by name and cached for the process's life.
//!
//! The SQLite crate keeps the pools and the path layout and never names `gix`; this module owns the
//! repository half of the tenant handle because only the entry layer depends on both crates. The
//! store is opened with [`GitDocumentStore::open`], so its recovery runs before the first request,
//! and one tenant's handle cannot reach another tenant's refs.
//!
//! Opening is lazy and cached, like the pool cache in [`TenantAuthorities`], and the cache is
//! bounded by the configured tenant set rather than by traffic.

use std::collections::BTreeMap;
use std::future::poll_fn;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Poll, Waker};

use crate::knowledge::store::{open_contained, GitDocumentStore, ReadOnlyStore};
use mindcore_spi::{HostServices, SpiError};
use mindcore_sqlite::{directory_leaf, AccessMode, TenantAuthorities};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};

/// What an in-crate test may observe about the repository open ordering: whether the directory's
/// identity was already claimed at the instant `init` ran, per leaf.
#[cfg(test)]
pub(crate) mod probe {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    /// Per leaf: whether the last `init` found the identity claimed, and how many ran.
    type Observed = BTreeMap<PathBuf, (bool, usize)>;

    static INIT: Mutex<Option<Observed>> = Mutex::new(None);

    fn with<T>(observe: impl FnOnce(&mut Observed) -> T) -> T {
        let mut init = match INIT.lock() {
            Ok(init) => init,
            Err(poisoned) => poisoned.into_inner(),
        };
        observe(init.get_or_insert_with(BTreeMap::new))
    }

    pub(crate) fn record(leaf: &Path, claimed: bool) {
        with(|init| {
            let entry = init.entry(leaf.to_path_buf()).or_insert((claimed, 0));
            entry.0 = claimed;
            entry.1 += 1;
        });
    }

    /// Whether `init` ran on `leaf`, and whether the leaf was already claimed when it did.
    pub(crate) fn observed(leaf: &Path) -> Option<bool> {
        with(|init| init.get(leaf).map(|(claimed, _)| *claimed))
    }

    /// How many times `init` ran on `leaf`: one open per process is the promise a shared cache keeps.
    pub(crate) fn opens(leaf: &Path) -> usize {
        with(|init| init.get(leaf).map_or(0, |(_, opens)| *opens))
    }

    /// The next cache publication of one repository root parks here until its test releases it.
    ///
    /// The publication itself is cancellation-atomic (one synchronous section), so this seam is
    /// the deterministic way to cancel a caller *before* that section commits: the owner still
    /// holds the store, and nothing has been published. One entry per canonical root, so a test
    /// that parks its own tenant can never be signalled by — or park — another fixture's open.
    /// One parked publication's signal channels: the "entered" sender and the "release" receiver.
    type Park = (
        tokio::sync::watch::Sender<bool>,
        tokio::sync::watch::Receiver<bool>,
    );

    static PUBLISH: Mutex<std::collections::BTreeMap<std::path::PathBuf, Park>> =
        Mutex::new(std::collections::BTreeMap::new());

    /// Own one root's publication seam for a test: dropping the guard removes it and releases any
    /// open still parked there, including while a failing test unwinds.
    pub(crate) struct CachePublishGuard {
        root: std::path::PathBuf,
        release: tokio::sync::watch::Sender<bool>,
    }

    impl Drop for CachePublishGuard {
        fn drop(&mut self) {
            PUBLISH
                .lock()
                .expect("the cache publish gate")
                .remove(&self.root);
            // A parked open is waiting for exactly this switch: waking it here keeps a failed test
            // from holding the tenant's opener forever.
            let _ = self.release.send_replace(true);
        }
    }

    /// The canonical key one root's seam is filed under.
    fn key(root: &std::path::Path) -> std::path::PathBuf {
        std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
    }

    /// Arm the seam for one root: answer the "parked" signal, the "release" switch and its guard.
    pub(crate) fn arm_cache_publish(
        root: &std::path::Path,
    ) -> (
        tokio::sync::watch::Receiver<bool>,
        tokio::sync::watch::Sender<bool>,
        CachePublishGuard,
    ) {
        let (entered, entered_rx) = tokio::sync::watch::channel(false);
        let (release_tx, release_rx) = tokio::sync::watch::channel(false);
        let root = key(root);
        PUBLISH
            .lock()
            .expect("the cache publish gate")
            .insert(root.clone(), (entered, release_rx));
        let guard = CachePublishGuard {
            root,
            release: release_tx.clone(),
        };
        (entered_rx, release_tx, guard)
    }

    /// The seam one root's next cache publication parks at, before the cache section commits.
    pub(crate) async fn cache_publish(root: &std::path::Path) {
        let key = key(root);
        let (entered, mut release) = {
            let gates = PUBLISH.lock().expect("the cache publish gate");
            match gates.get(&key) {
                Some((entered, release)) => (entered.clone(), release.clone()),
                None => return,
            }
        };
        entered.send_replace(true);
        let _ = release.wait_for(|released| *released).await;
    }
}

/// Record, at the instant `init` runs, whether the repository is already in the registry.
///
/// The probe is a claim under a tenant no fixture configures: the registry refuses it exactly when
/// another tenant already holds the identity, and a claim it does make is released when the answer
/// is dropped, so the probe leaves the registry as it found it.
#[cfg(test)]
fn note_claim_at_init(authorities: &TenantAuthorities, leaf: &std::path::Path) {
    let claimed = matches!(
        authorities.claim_leaf("probe", leaf),
        SpokeResult::Reject(_)
    );
    probe::record(leaf, claimed);
}

/// The repository leaf inside a tenant directory: the authority layout's name for it.
pub const REPOSITORY: &str = "knowledge.git";

/// Cached read-only views plus a per-tenant promotion generation counter so an in-flight
/// read-only open started before `try_promote_writer` cannot repopulate the cache afterward.
#[derive(Default)]
struct ReadOnlyCache {
    views: BTreeMap<String, Arc<ReadOnlyStore>>,
    generations: BTreeMap<String, u64>,
}

/// The document stores behind one tenant authority set, one per tenant.
pub struct TenantRepos {
    authorities: Arc<TenantAuthorities>,
    opened: StdMutex<BTreeMap<String, Arc<GitDocumentStore>>>,
    /// Cached read-only views opened via [`ReadOnlyStore::open_read_only`]. Absent repositories are
    /// never cached so a secondary immediately observes a repository created later by the writer.
    read_only: StdMutex<ReadOnlyCache>,
    /// One open in flight per tenant, beside — not inside — the published cache.
    opening: Arc<StdMutex<BTreeMap<String, Arc<InFlight>>>>,
    /// The execution seams a tenant's open and recovery run under. The cache fills it from the
    /// host's value, and the sweeper and every split write read the same one back.
    services: HostServices,
    /// The host's drain registry: startup/rebuild mutations stay registered through cleanup.
    mutating_work: Option<Arc<dyn mindcore_spi::MutatingWorkRegistry>>,
    /// Shared host readiness bit: `false` while SQLite is `ReadWrite` but writable Git store
    /// open or activation has not finished, keeping frame reads on the read-only fallback.
    writer_ready: Arc<AtomicBool>,
}

/// The one open of a tenant that has not ended yet.
///
/// It is created before the open's first await and moved into the job that runs recovery, so a
/// cancelled caller abandons only its own wait: the record survives until recovery, claim handoff
/// and cache publication end. A second open of the tenant is a waiter, never a second recovery,
/// and it may not return a store before this open's owner completes.
struct InFlight {
    terminal: StdMutex<Option<Terminal>>,
    finished: Finished,
    openings: Arc<StdMutex<BTreeMap<String, Arc<InFlight>>>>,
    tenant: String,
}

/// The completion switch one open's waiters park on.
///
/// Sticky: the flag stays set once the owner ends, so a waiter that arrives after the
/// completion observes it without waiting for a notification that already happened.
#[derive(Default)]
struct Finished {
    state: StdMutex<FinishedState>,
}

#[derive(Default)]
struct FinishedState {
    done: bool,
    next_waiter: u64,
    waiters: Vec<(u64, Waker)>,
}

impl Finished {
    /// Record the completion and wake every waiter parked on it.
    fn complete(&self) {
        let wakers = {
            let mut state = self.state.lock().expect("the in-flight completion");
            state.done = true;
            std::mem::take(&mut state.waiters)
        };
        for (_, waker) in wakers {
            waker.wake();
        }
    }

    /// Whether the owner already finished.
    #[cfg(test)]
    fn completed(&self) -> bool {
        self.state.lock().expect("the in-flight completion").done
    }

    /// How many waiters are parked on this switch, for the cancellation regression.
    #[cfg(test)]
    fn waiters(&self) -> usize {
        self.state
            .lock()
            .expect("the in-flight completion")
            .waiters
            .len()
    }

    /// Wait for the completion, including when it happened before this call.
    async fn wait(&self) {
        // The registration belongs to this wait future: a waiter cancelled before the owner ends
        // removes its waker on drop, so repeated cancellations cannot grow the parked list.
        let mut registration = Waiter {
            finished: self,
            id: None,
        };
        poll_fn(|cx| {
            let mut state = self.state.lock().expect("the in-flight completion");
            if state.done {
                return Poll::Ready(());
            }
            match registration.id {
                Some(id) => {
                    if let Some((_, waker)) = state.waiters.iter_mut().find(|(slot, _)| *slot == id)
                    {
                        *waker = cx.waker().clone();
                    } else {
                        // The completion drained every registration: the owner already ended.
                        return Poll::Ready(());
                    }
                }
                None => {
                    let id = state.next_waiter;
                    state.next_waiter += 1;
                    state.waiters.push((id, cx.waker().clone()));
                    registration.id = Some(id);
                }
            }
            Poll::Pending
        })
        .await
    }
}

/// One waiter's registration on a [`Finished`] switch, removed when the wait future is dropped.
struct Waiter<'a> {
    finished: &'a Finished,
    id: Option<u64>,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        let Some(id) = self.id else {
            return;
        };
        let mut state = self
            .finished
            .state
            .lock()
            .expect("the in-flight completion");
        state.waiters.retain(|(slot, _)| *slot != id);
    }
}

/// What one open answered: every waiter joined to it receives exactly this.
#[derive(Clone)]
enum Terminal {
    /// The store was published into the cache, so a waiter reuses it.
    Success(Arc<GitDocumentStore>),
    /// The open refused; a waiter answers the same refusal instead of retrying recovery.
    Refusal(SpokeReject),
    /// The owner ended without an answer: a waiter may start a new recovery.
    Abandoned,
}

/// The seam's fixed join refusal, recorded as a terminal answer by the owner's worker.
fn join_refusal() -> SpokeReject {
    let mut details = serde_json::Map::new();
    details.insert(
        "kind".to_owned(),
        serde_json::Value::String("blocking_join_failed".to_owned()),
    );
    details.insert(
        "retry_class".to_owned(),
        serde_json::Value::String("retryable".to_owned()),
    );
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "the host blocking service failed to finish a job".to_owned(),
        details: Some(details),
    }
}

impl InFlight {
    /// Record the one answer this open gives.
    fn settle(&self, terminal: Terminal) {
        *self.terminal.lock().expect("the in-flight terminal") = Some(terminal);
    }

    /// The answer this open recorded, if it ended.
    fn answer(&self) -> Option<Terminal> {
        self.terminal
            .lock()
            .expect("the in-flight terminal")
            .clone()
    }

    /// End this open: remove its owner entry, then wake every waiter.
    fn finish(&self) {
        let mut openings = self.openings.lock().expect("the in-flight owners");
        if let Some(current) = openings.get(&self.tenant) {
            if std::ptr::eq(Arc::as_ptr(current), self) {
                openings.remove(&self.tenant);
            }
        }
        drop(openings);
        self.finished.complete();
    }
}

/// One open's ownership of its in-flight record, held by the recovery job.
///
/// Dropping it ends the open — including when a cancelled caller's result is dropped on the worker
/// — so the record is never removed by a caller's `Drop` before recovery ended.
struct Opening {
    in_flight: Arc<InFlight>,
    /// Held until cache publication or abandoned cleanup ends.
    registration: Option<mindcore_spi::WorkerRegistration>,
}

impl Drop for Opening {
    fn drop(&mut self) {
        // An owner that ends without an answer (a cancelled caller, a destroyed job) is abandoned:
        // only that state lets a later opener start a new recovery.
        if self
            .in_flight
            .terminal
            .lock()
            .expect("the in-flight terminal")
            .is_none()
        {
            self.in_flight.settle(Terminal::Abandoned);
        }
        self.in_flight.finish();
    }
}

impl TenantRepos {
    pub fn new(authorities: Arc<TenantAuthorities>) -> Self {
        Self {
            authorities,
            opened: StdMutex::new(BTreeMap::new()),
            read_only: StdMutex::new(ReadOnlyCache::default()),
            opening: Arc::default(),
            services: HostServices::single_threaded(),
            mutating_work: None,
            writer_ready: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Share the host's writer-readiness flag so a half-promoted authority (`ReadWrite` SQLite
    /// before writable repository open and activation finish) stays read-only on frame reads.
    #[must_use]
    pub fn with_writer_ready(mut self, ready: Arc<AtomicBool>) -> Self {
        self.writer_ready = ready;
        self
    }

    /// Whether the host has marked this tenant's writer fully ready.
    pub fn is_writer_ready(&self) -> bool {
        self.writer_ready.load(Ordering::SeqCst)
    }

    /// Install the host's execution seams: every store this cache opens runs its recovery there.
    #[must_use]
    pub fn with_host_services(mut self, services: HostServices) -> Self {
        self.services = services;
        self
    }

    /// The execution seams this cache composes.
    pub fn services(&self) -> &HostServices {
        &self.services
    }

    /// Install the host's drain registry for startup/rebuild mutations.
    #[must_use]
    pub fn with_mutating_work_registry(
        mut self,
        registry: Arc<dyn mindcore_spi::MutatingWorkRegistry>,
    ) -> Self {
        self.mutating_work = Some(registry);
        self
    }

    /// Install the host's one composition before this cache opens anything.
    ///
    /// A cache that already published a store, or has an open in flight, cannot be re-composed:
    /// serving two compositions from one cache is refused rather than mixed.
    pub fn install_services(&mut self, services: HostServices) -> SpokeResult<()> {
        // `try_lock`: an assembly running inside a runtime must not block on the cache, and a
        // cache currently held is by definition already in use.
        let empty = match self.opened.try_lock() {
            Ok(opened) => opened.is_empty(),
            Err(_) => false,
        };
        let warm = !empty
            || !self
                .opening
                .lock()
                .expect("the in-flight owners")
                .is_empty();
        if warm {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the document cache already composes a host, so a second composition is refused"
                    .to_owned(),
                None,
            );
        }
        self.services = services;
        SpokeResult::Ok(())
    }

    /// The authority set this cache opens tenants under.
    ///
    /// The cache is the one handle a caller needs: it carries both halves of the tenant selection,
    /// so a write split built over it cannot authorize in one root's database and resolve the
    /// repository in another's (QC1-R2-01).
    pub fn authorities(&self) -> &Arc<TenantAuthorities> {
        &self.authorities
    }

    /// The tenant's effective SQLite [`AccessMode`].
    pub async fn access_mode(&self, tenant: &str) -> SpokeResult<AccessMode> {
        match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => SpokeResult::Ok(db.access_mode()),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Returns the already-cached writable [`GitDocumentStore`] for `tenant`, if any.
    pub(crate) fn cached_writable(&self, tenant: &str) -> Option<Arc<GitDocumentStore>> {
        self.opened
            .lock()
            .expect("the document cache")
            .get(tenant)
            .cloned()
    }

    /// Returns whether a read-only view for `tenant` is currently cached.
    #[cfg(test)]
    pub(crate) fn has_cached_read_only(&self, tenant: &str) -> bool {
        self.read_only
            .lock()
            .expect("the read-only cache")
            .views
            .contains_key(tenant)
    }

    /// Invalidates any cached read-only view for `tenant` and bumps its generation so any
    /// in-flight read-only open cannot repopulate the cache afterward.
    fn invalidate_read_only(&self, tenant: &str) {
        let mut cache = self.read_only.lock().expect("the read-only cache");
        cache.views.remove(tenant);
        *cache.generations.entry(tenant.to_owned()).or_insert(0) += 1;
    }

    /// The tenant's bare-Git repository opened strictly read-only via
    /// [`ReadOnlyStore::open_read_only`] with zero writes, locks, recovery or sentinels.
    ///
    /// Returns `Ok(None)` when the repository directory does not exist yet without creating it and
    /// without caching absence, so a repository created later by the writer process is observed on
    /// the next read.
    pub async fn for_tenant_read_only(
        &self,
        tenant: &str,
    ) -> SpokeResult<Option<Arc<ReadOnlyStore>>> {
        let start_gen = {
            let cache = self.read_only.lock().expect("the read-only cache");
            if let Some(view) = cache.views.get(tenant) {
                return SpokeResult::Ok(Some(Arc::clone(view)));
            }
            cache.generations.get(tenant).copied().unwrap_or(0)
        };
        let db = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let directory = db.directory.clone();
        let path = directory.join(REPOSITORY);
        let opened =
            mindcore_spi::off_caller(&self.services, move || open_contained(&path, &directory))
                .await;
        let view = match opened {
            Ok(Ok(Some(view))) => Arc::new(view),
            Ok(Ok(None)) => return SpokeResult::Ok(None),
            Ok(Err(error)) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("the read-only document store for tenant {tenant} could not be opened: {error}"),
                    None,
                );
            }
            Err(SpiError::Settlement(reject)) => return SpokeResult::Reject(reject),
            Err(error) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("the read-only document store for tenant {tenant} could not be opened: {error}"),
                    None,
                );
            }
        };
        let mut cache = self.read_only.lock().expect("the read-only cache");
        let current_gen = cache.generations.get(tenant).copied().unwrap_or(0);
        if current_gen == start_gen && db.access_mode() != AccessMode::ReadWrite {
            cache.views.insert(tenant.to_owned(), Arc::clone(&view));
        }
        SpokeResult::Ok(Some(view))
    }

    /// Promotes `tenant` from [`AccessMode::ReadOnly`] or [`AccessMode::SharedSqlite`] to
    /// [`AccessMode::ReadWrite`] for both SQLite and its bare-Git document repository.
    ///
    /// If SQLite promotion succeeds, any cached [`ReadOnlyStore`] view for `tenant` is dropped and
    /// the writable [`GitDocumentStore`] is opened so subsequent writes succeed immediately.
    /// Retrying after a partial failure (SQLite promoted, Git store open failed) completes the
    /// remaining repository open instead of short-circuiting.
    pub async fn try_promote_writer(&self, tenant: &str) -> SpokeResult<AccessMode> {
        let mode = match self.authorities.try_promote_writer(tenant).await {
            SpokeResult::Ok(mode) => mode,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if mode != AccessMode::ReadWrite {
            return SpokeResult::Ok(mode);
        }
        self.invalidate_read_only(tenant);
        match self.for_tenant(tenant).await {
            SpokeResult::Ok(_) => SpokeResult::Ok(AccessMode::ReadWrite),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The tenant's document store, created and recovered on first use.
    ///
    /// One open per tenant runs at a time: the caller that claims the in-flight owner runs
    /// recovery and publishes the store, and every other caller of the same tenant waits for that
    /// owner to finish — no cache lock is held across that wait, and no second recovery starts.
    /// A cancelled owner is ended by its job, not by the caller's `Drop`.
    ///
    /// Refuses with [`crate::spoke::reject::READ_ONLY_SECONDARY`] (`retry_class: "retryable"`)
    /// without touching the repository directory when the tenant authority is not
    /// [`AccessMode::ReadWrite`].
    pub async fn for_tenant(&self, tenant: &str) -> SpokeResult<Arc<GitDocumentStore>> {
        loop {
            if let Some(store) = self.opened.lock().expect("the document cache").get(tenant) {
                return SpokeResult::Ok(Arc::clone(store));
            }
            let (in_flight, owner) = self.claim_open(tenant);
            let Some(owner) = owner else {
                // Another caller owns this tenant's open: wait for it, with no cache lock held.
                // The completion is sticky, so an owner that finished before this wait is seen
                // immediately rather than waited on.
                in_flight.finished.wait().await;
                match in_flight.answer() {
                    Some(Terminal::Success(store)) => return SpokeResult::Ok(store),
                    // A terminal refusal is the owner's answer: the waiter never repeats recovery
                    // for it, it returns the exact refusal.
                    Some(Terminal::Refusal(reject)) => return SpokeResult::Reject(reject),
                    Some(Terminal::Abandoned) | None => continue,
                }
            };
            // The cache may have been filled between the check above and claiming the owner.
            if let Some(store) = self.opened.lock().expect("the document cache").get(tenant) {
                drop(owner);
                return SpokeResult::Ok(Arc::clone(store));
            }
            return self.open_tenant(tenant, owner).await;
        }
    }

    /// Claim this tenant's in-flight record, or join the open already running.
    fn claim_open(&self, tenant: &str) -> (Arc<InFlight>, Option<Opening>) {
        let mut openings = self.opening.lock().expect("the in-flight owners");
        if let Some(current) = openings.get(tenant) {
            return (Arc::clone(current), None);
        }
        let in_flight = Arc::new(InFlight {
            terminal: StdMutex::new(None),
            finished: Finished::default(),
            openings: Arc::clone(&self.opening),
            tenant: tenant.to_owned(),
        });
        openings.insert(tenant.to_owned(), Arc::clone(&in_flight));
        let registration = self
            .mutating_work
            .as_ref()
            .map(|registry| registry.register());
        (
            Arc::clone(&in_flight),
            Some(Opening {
                in_flight,
                registration,
            }),
        )
    }

    /// Run one tenant's open and publish its store, owning the in-flight record until the end.
    async fn open_tenant(
        &self,
        tenant: &str,
        owner: Opening,
    ) -> SpokeResult<Arc<GitDocumentStore>> {
        let in_flight = Arc::clone(&owner.in_flight);
        let db = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => {
                in_flight.settle(Terminal::Refusal(reject.clone()));
                return SpokeResult::Reject(reject);
            }
        };
        if db.access_mode() != AccessMode::ReadWrite {
            let reject = crate::spoke::reject::read_only_secondary_reject();
            in_flight.settle(Terminal::Refusal(reject.clone()));
            return SpokeResult::Reject(reject);
        }
        // The configured leaf, not `repo_path`'s resolved target: a repository leaf is never a
        // link, so this is the one path a write, a served read and an export all name — a link
        // re-pointed under the socket cannot move one of them to a store the others do not read.
        let path = db.directory.join(REPOSITORY);
        // The publication seam is keyed by this root, captured before the job owns `path`.
        #[cfg(test)]
        let seam_root = path.clone();
        // The directory is created here and the identity taken before `init` runs recovery, which
        // moves refs: a repository that already exists is refused before the first read, and a
        // fresh one is registered before its initialization writes anything. `directory_leaf`
        // judges the leaf by its own type, so a link is refused here rather than followed.
        if let SpokeResult::Reject(reject) = directory_leaf(&path) {
            in_flight.settle(Terminal::Refusal(reject.clone()));
            return SpokeResult::Reject(reject);
        }
        let claim = match self.authorities.claim_leaf_owned(tenant, &path) {
            SpokeResult::Ok(claim) => claim,
            SpokeResult::Reject(reject) => {
                in_flight.settle(Terminal::Refusal(reject.clone()));
                return SpokeResult::Reject(reject);
            }
        };
        // The claim is released on the failure path below: an identity left behind by a failed
        // open would refuse a later tenant whose leaf received the freed inode.
        #[cfg(test)]
        note_claim_at_init(&self.authorities, &path);
        // Init runs recovery, which is filesystem and object work: the host's worker owns it, so a
        // served write's first labelled call does not block the worker that awaits this open. The
        // claim and the in-flight owner travel with the job: cancelling this open releases
        // neither — the identity stays taken and the next open of the tenant waits for this one.
        let job_registration = owner.registration.clone();
        let release_refusal = join_refusal();
        let initialized = mindcore_spi::off_caller_guarded(
            &self.services,
            (claim, owner),
            move |(claim, owner)| {
                // The host refused the job: record the terminal answer before the owner drops,
                // so a waiter wakes to the refusal rather than a retryable abandoned owner.
                let _claim = claim;
                let in_flight = Arc::clone(&owner.in_flight);
                in_flight.settle(Terminal::Refusal(release_refusal));
                drop(owner);
            },
            move |_cancelled: mindcore_spi::Cancelled, (claim, owner)| {
                let _job_registration = job_registration;
                let in_flight = Arc::clone(&owner.in_flight);
                let initialized = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    GitDocumentStore::init(&path)
                }));
                match initialized {
                    Ok(result) => (claim, owner, result),
                    Err(payload) => {
                        in_flight.settle(Terminal::Refusal(join_refusal()));
                        std::panic::resume_unwind(payload);
                    }
                }
            },
        )
        .await;
        let (claim, owner, initialized) = match initialized {
            Ok(triple) => triple,
            // The worker recorded the terminal refusal before it dropped the owner.
            Err(SpiError::Settlement(reject)) => return SpokeResult::Reject(reject),
            Err(error) => {
                let reason =
                    format!("the document store for tenant {tenant} could not be opened: {error}");
                return spoke_reject(SpokeRejectCode::InternalError, reason, None);
            }
        };
        let store = match initialized {
            Ok(store) => {
                let store = store.with_host_services(self.services.clone());
                match &self.mutating_work {
                    Some(registry) => {
                        Arc::new(store.with_mutating_work_registry(Arc::clone(registry)))
                    }
                    None => Arc::new(store),
                }
            }
            Err(error) => {
                let reason =
                    format!("the document store for tenant {tenant} could not be opened: {error}");
                let reject = match spoke_reject::<()>(SpokeRejectCode::InternalError, reason, None)
                {
                    SpokeResult::Reject(reject) => reject,
                    SpokeResult::Ok(()) => unreachable!("a refusal is a refusal"),
                };
                in_flight.settle(Terminal::Refusal(reject.clone()));
                return SpokeResult::Reject(reject);
            }
        };
        #[cfg(test)]
        probe::cache_publish(&seam_root).await;
        // The cache insertion is the last step, and it happens before the store is visible to
        // waiters: a caller cancelled before it has published nothing, so no waiter can receive a
        // handle the cache does not hold. Insertion, publish and completion are one synchronous
        // section — no cancellation point sits between them.
        self.opened
            .lock()
            .expect("the document cache")
            .insert(tenant.to_owned(), Arc::clone(&store));
        self.invalidate_read_only(tenant);
        // The claim is provisional until this section: it commits only once the store is in the
        // cache, so a cancellation or failure before it leaves no permanent uncached registration.
        claim.commit();
        in_flight.settle(Terminal::Success(Arc::clone(&store)));
        drop(owner);
        SpokeResult::Ok(store)
    }

    /// Every configured tenant's store, in tenant order: the startup warm before a socket is bound.
    ///
    /// Tenants whose authority is not [`AccessMode::ReadWrite`] warm their [`ReadOnlyStore`]
    /// view instead of opening a writable [`GitDocumentStore`].
    pub async fn open_all(&self) -> SpokeResult<Vec<String>> {
        let tenants = match self.authorities.open_all().await {
            SpokeResult::Ok(tenants) => tenants,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        for tenant in &tenants {
            let mode = match self.access_mode(tenant).await {
                SpokeResult::Ok(mode) => mode,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if mode != AccessMode::ReadWrite {
                if let SpokeResult::Reject(reject) = self.for_tenant_read_only(tenant).await {
                    return SpokeResult::Reject(reject);
                }
            } else if let SpokeResult::Reject(reject) = self.for_tenant(tenant).await {
                return SpokeResult::Reject(reject);
            }
        }
        SpokeResult::Ok(tenants)
    }
}

/// Read-only `DocumentStore` wrapper over an optional [`ReadOnlyStore`].
///
/// Kept outside [`ReadOnlyStore`] itself so [`ReadOnlyStore`] retains its invariant of having no
/// `DocumentStore` impl or mutating method. Every read delegates to `ReadOnlyStore` with zero Git
/// writes (answering empty/not-found when the repository directory does not exist yet), and every
/// mutating method fails fast with [`crate::spoke::reject::READ_ONLY_SECONDARY`].
pub(crate) struct ReadOnlyDocumentAdapter {
    store: Option<Arc<ReadOnlyStore>>,
    services: HostServices,
}

impl ReadOnlyDocumentAdapter {
    pub(crate) fn new(store: Option<Arc<ReadOnlyStore>>, services: HostServices) -> Self {
        Self { store, services }
    }

    async fn offloaded<U: Send + 'static>(
        &self,
        store: &Arc<ReadOnlyStore>,
        job: impl FnOnce(&ReadOnlyStore) -> Result<U, mindcore_spi::knowledge::KnowledgeError>
            + Send
            + 'static,
    ) -> Result<U, mindcore_spi::knowledge::KnowledgeError> {
        let store = Arc::clone(store);
        match mindcore_spi::off_caller(&self.services, move || job(&store)).await {
            Ok(answer) => answer,
            Err(SpiError::Settlement(reject)) => Err(
                mindcore_spi::knowledge::KnowledgeError::HostBlockingFailed {
                    message: reject.message,
                    details: reject.details.unwrap_or_default(),
                },
            ),
            Err(error) => Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(
                error.to_string(),
            )),
        }
    }

    fn read_only_err() -> mindcore_spi::knowledge::KnowledgeError {
        let reject = crate::spoke::reject::read_only_secondary_reject();
        mindcore_spi::knowledge::KnowledgeError::HostBlockingFailed {
            message: reject.message,
            details: reject.details.unwrap_or_default(),
        }
    }

    fn not_found(
        document: &mindcore_spi::knowledge::DocumentRef,
    ) -> mindcore_spi::knowledge::KnowledgeError {
        mindcore_spi::knowledge::KnowledgeError::NotFound(format!(
            "{}/{}",
            document.collection, document.entry_id
        ))
    }
}

#[async_trait::async_trait]
impl mindcore_spi::knowledge::DocumentStore for ReadOnlyDocumentAdapter {
    fn capabilities(&self) -> mindcore_spi::knowledge::StoreCapabilities {
        mindcore_spi::knowledge::StoreCapabilities {
            atomic_multi_publish: false,
        }
    }

    async fn begin_attempt(
        &self,
    ) -> Result<mindcore_spi::knowledge::AttemptCredential, mindcore_spi::knowledge::KnowledgeError>
    {
        Err(Self::read_only_err())
    }

    async fn head(
        &self,
        document: &mindcore_spi::knowledge::DocumentRef,
    ) -> Result<
        Option<mindcore_spi::knowledge::DocumentHead>,
        mindcore_spi::knowledge::KnowledgeError,
    > {
        let Some(store) = self.store.as_ref() else {
            return Ok(None);
        };
        let document = document.clone();
        self.offloaded(store, move |store| store.document_head(&document))
            .await
    }

    async fn blob(
        &self,
        version: &mindcore_spi::knowledge::DocumentVersion,
    ) -> Result<Vec<u8>, mindcore_spi::knowledge::KnowledgeError> {
        let Some(store) = self.store.as_ref() else {
            return Err(Self::not_found(&version.document));
        };
        let version = version.clone();
        self.offloaded(store, move |store| store.blob(&version))
            .await
    }

    async fn stage(
        &self,
        _request: mindcore_spi::knowledge::StageRequest<'_>,
    ) -> Result<mindcore_spi::knowledge::StagedCandidate, mindcore_spi::knowledge::KnowledgeError>
    {
        Err(Self::read_only_err())
    }

    async fn publish(
        &self,
        _attempt: &mindcore_spi::knowledge::AttemptCredential,
        _candidate: &mindcore_spi::knowledge::StagedCandidate,
    ) -> Result<mindcore_spi::knowledge::DocumentVersion, mindcore_spi::knowledge::KnowledgeError>
    {
        Err(Self::read_only_err())
    }

    async fn publish_batch(
        &self,
        _operation_id: &str,
        _attempt: &mindcore_spi::knowledge::AttemptCredential,
        _candidates: &[mindcore_spi::knowledge::StagedCandidate],
        _lineage: Option<&mindcore_spi::knowledge::LineageRecord>,
        _require_atomic: bool,
    ) -> Result<mindcore_spi::knowledge::BatchOutcome, mindcore_spi::knowledge::KnowledgeError>
    {
        Err(Self::read_only_err())
    }

    async fn discard(
        &self,
        _attempt: &mindcore_spi::knowledge::AttemptCredential,
    ) -> Result<(), mindcore_spi::knowledge::KnowledgeError> {
        Err(Self::read_only_err())
    }

    async fn lineage(
        &self,
        operation_id: &str,
    ) -> Result<
        Option<mindcore_spi::knowledge::LineageRecord>,
        mindcore_spi::knowledge::KnowledgeError,
    > {
        let Some(store) = self.store.as_ref() else {
            return Ok(None);
        };
        let operation_id = operation_id.to_owned();
        self.offloaded(store, move |store| store.lineage(&operation_id))
            .await
    }

    async fn write_lineage(
        &self,
        _record: &mindcore_spi::knowledge::LineageRecord,
    ) -> Result<(), mindcore_spi::knowledge::KnowledgeError> {
        Err(Self::read_only_err())
    }

    async fn changes(
        &self,
        document: &mindcore_spi::knowledge::DocumentRef,
    ) -> Result<Vec<mindcore_spi::knowledge::ChangeEntry>, mindcore_spi::knowledge::KnowledgeError>
    {
        let Some(store) = self.store.as_ref() else {
            return Err(Self::not_found(document));
        };
        let document = document.clone();
        self.offloaded(store, move |store| store.changes(&document))
            .await
    }

    async fn log(
        &self,
        from: &mindcore_spi::knowledge::DocumentVersion,
        to: &mindcore_spi::knowledge::DocumentVersion,
    ) -> Result<Vec<mindcore_spi::knowledge::ChangeEntry>, mindcore_spi::knowledge::KnowledgeError>
    {
        let Some(store) = self.store.as_ref() else {
            return Err(Self::not_found(&to.document));
        };
        let from = from.clone();
        let to = to.clone();
        self.offloaded(store, move |store| store.log(&from, &to))
            .await
    }

    async fn diff(
        &self,
        from: &mindcore_spi::knowledge::DocumentVersion,
        to: &mindcore_spi::knowledge::DocumentVersion,
    ) -> Result<mindcore_spi::knowledge::DocumentDiff, mindcore_spi::knowledge::KnowledgeError>
    {
        let Some(store) = self.store.as_ref() else {
            return Err(Self::not_found(&from.document));
        };
        let from = from.clone();
        let to = to.clone();
        self.offloaded(store, move |store| store.diff(&from, &to))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_only_document_adapter_delegates_lineage() {
        use mindcore_spi::knowledge::{
            DocumentRef, DocumentStore, LineageBinding, LineageKind, LineageRecord,
        };

        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let writer = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("writer store: {reject:?}"),
        };
        let record = LineageRecord {
            operation_id: "op-adapter-lineage".to_owned(),
            bindings: vec![LineageBinding {
                document: DocumentRef {
                    collection: "wren".to_owned(),
                    entry_id: "spec.alpha".to_owned(),
                },
                from_section: "alpha".to_owned(),
                to_section: "beta".to_owned(),
                kind: LineageKind::Move,
                target: Some(DocumentRef {
                    collection: "wren".to_owned(),
                    entry_id: "spec.beta".to_owned(),
                }),
            }],
        };
        writer
            .write_lineage(&record)
            .await
            .expect("write lineage record");
        let ro_view = ReadOnlyStore::open_read_only(writer.repository_path()).expect("open ro");
        let adapter =
            ReadOnlyDocumentAdapter::new(Some(Arc::new(ro_view)), repos.services().clone());
        assert_eq!(
            adapter
                .lineage("op-adapter-lineage")
                .await
                .expect("adapter lineage"),
            Some(record)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_only_document_adapter_reads_run_on_host_worker() {
        use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};

        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let writer = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("writer store: {reject:?}"),
        };
        let document = DocumentRef {
            collection: "wren".to_owned(),
            entry_id: "spec.worker".to_owned(),
        };
        let attempt1 = writer.begin_attempt().await.expect("attempt 1");
        let staged1 = writer
            .stage(StageRequest {
                document: &document,
                path: "spec.worker.md",
                bytes: b"v1\n",
                expected_base: None,
                attempt: &attempt1,
            })
            .await
            .expect("stage 1");
        let v1 = writer
            .publish(&attempt1, &staged1)
            .await
            .expect("publish 1");
        let attempt2 = writer.begin_attempt().await.expect("attempt 2");
        let staged2 = writer
            .stage(StageRequest {
                document: &document,
                path: "spec.worker.md",
                bytes: b"v2\n",
                expected_base: Some(v1.version),
                attempt: &attempt2,
            })
            .await
            .expect("stage 2");
        let v2 = writer
            .publish(&attempt2, &staged2)
            .await
            .expect("publish 2");

        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let ro_view = ReadOnlyStore::open_read_only(writer.repository_path()).expect("open ro");
        let adapter = ReadOnlyDocumentAdapter::new(Some(Arc::new(ro_view)), services);
        let awaiting = std::thread::current().id();

        assert!(adapter.head(&document).await.expect("head").is_some());
        assert_eq!(adapter.blob(&v1).await.expect("blob"), b"v1\n");
        assert!(!adapter
            .changes(&document)
            .await
            .expect("changes")
            .is_empty());
        assert!(!adapter.log(&v1, &v2).await.expect("log").is_empty());
        let _ = adapter.diff(&v1, &v2).await.expect("diff");
        assert_eq!(adapter.lineage("missing").await.expect("lineage"), None);

        let ran = ran_on.lock().expect("worker record");
        assert_eq!(ran.len(), 6, "all 6 read methods ran on the host worker");
        assert!(
            ran.iter().all(|id| *id != awaiting),
            "every blocking read ran off the awaiting task: {ran:?}"
        );
    }

    /// `init` runs recovery, which moves refs, so a fresh repository directory has to exist and be
    /// claimed before it runs: the probe records the registry's state at the instant it does.
    #[tokio::test]
    async fn a_fresh_repository_is_claimed_before_it_initializes() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };

        match repos.for_tenant("acme").await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("fresh tenant: {reject:?}"),
        }

        assert!(
            acme.repo_path.join("HEAD").is_file(),
            "the open initialized the repository"
        );
        assert_eq!(
            probe::observed(&acme.repo_path),
            Some(true),
            "the fresh repository is claimed before `init` runs"
        );
    }

    /// Q01-AC2: opening a tenant's repository runs its recovery, so the cache hands that job to the
    /// host's worker. The answer is the same warmed store, and the awaiting task keeps its thread.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tenant_open_runs_on_the_host_worker() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let repos = TenantRepos::new(Arc::clone(&authorities)).with_host_services(services.clone());
        let awaiting = std::thread::current().id();

        match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => {
                let warm = match repos.for_tenant("acme").await {
                    SpokeResult::Ok(warm) => warm,
                    SpokeResult::Reject(reject) => panic!("the warmed handle: {reject:?}"),
                };
                assert!(
                    Arc::ptr_eq(&store, &warm),
                    "the answer is the cache's one warmed store, not a second open"
                );
            }
            SpokeResult::Reject(reject) => panic!("fresh tenant: {reject:?}"),
        }
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        assert!(
            acme.repo_path.join("HEAD").is_file(),
            "the worker's open initialized the repository"
        );
        let ran = ran_on.lock().expect("worker record");
        assert!(!ran.is_empty(), "the open ran on the host's worker");
        assert!(
            ran.iter().all(|id| *id != awaiting),
            "every blocking job ran off the awaiting task: {ran:?}"
        );
    }

    /// Q01-AC10, cancellation: a cancelled open keeps its identity claim until `init` actually
    /// ends — the submitted job owns it — and dropping the awaiting future never waits for the
    /// worker. Once the job ends, the final owner releases the identity.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_open_keeps_the_claim_until_initialization_ends() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let (services, gate) = crate::spoke::entry::host_fixture::gated();
        let repos = Arc::new(
            TenantRepos::new(Arc::clone(&authorities)).with_host_services(services.clone()),
        );
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };

        let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
        let worker_gate = gate.clone();
        let worker_repos = Arc::clone(&repos);
        let cancelling = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async move {
                let waker = std::task::Waker::noop();
                let mut cx = std::task::Context::from_waker(waker);
                let mut future = Box::pin(worker_repos.for_tenant("acme"));
                loop {
                    if std::future::Future::poll(future.as_mut(), &mut cx).is_ready() {
                        return std::time::Duration::ZERO;
                    }
                    if worker_gate.wait_started(std::time::Duration::from_millis(10)) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                // Cancelled: only the mark is raised. The claim is the worker's until `init` ends.
                let began = std::time::Instant::now();
                drop(future);
                let elapsed = began.elapsed();
                cancelled_tx.send(elapsed).expect("the test is waiting");
                elapsed
            })
        });

        cancelled_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the open was cancelled while `init` ran");
        // The identity is still taken: another tenant cannot claim the leaf while the job runs.
        match authorities.claim_leaf("initech", &acme.repo_path) {
            SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InternalError),
            SpokeResult::Ok(_) => {
                panic!("a cancelled open released its identity while `init` still ran")
            }
        }

        gate.release();
        let elapsed = cancelling.join().expect("the open thread");
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "cancelling waited for the worker instead of marking it: {elapsed:?}"
        );

        // The job ended, so its final owner released the claim: the identity is free again.
        let mut reclaim = None;
        for _ in 0..500 {
            match authorities.claim_leaf("initech", &acme.repo_path) {
                SpokeResult::Ok(claim) => {
                    reclaim = Some(claim);
                    break;
                }
                SpokeResult::Reject(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await
                }
            }
        }
        let claim = reclaim.expect("the cancelled open never released its claim");
        drop(claim);
        assert!(
            acme.repo_path.join("HEAD").is_file(),
            "the cancelled open's job still initialized the repository"
        );
    }

    /// Q01-AC32/AC39: the cache-publication seam belongs to one repository root and its guard
    /// releases anything parked there, so a fixture can neither park nor be signalled by another
    /// fixture's open.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cache_publish_hook_is_root_keyed_and_drop_releases() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };

        let (mut entered, _release, seam) = probe::arm_cache_publish(&acme.repo_path);
        // Another root's open never sees this seam: it completes while acme is still parked.
        match repos.for_tenant("initech").await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the other tenant's open parked: {reject:?}"),
        }
        assert!(
            entered
                .has_changed()
                .map(|changed| !changed)
                .unwrap_or(true),
            "another root's open signalled this root's seam"
        );

        let opener = {
            let repos = Arc::clone(&repos);
            tokio::spawn(async move { repos.for_tenant("acme").await })
        };
        entered
            .wait_for(|parked| *parked)
            .await
            .expect("acme's open parked at its own seam");
        // The guard releases the parked open and removes the seam, including while a test unwinds.
        drop(seam);
        let opened = tokio::time::timeout(std::time::Duration::from_secs(5), opener)
            .await
            .expect("the guard released the parked open")
            .expect("the open task");
        match opened {
            SpokeResult::Ok(store) => assert!(store.repository_path().ends_with("knowledge.git")),
            SpokeResult::Reject(reject) => panic!("acme's open: {reject:?}"),
        }
    }

    /// Q01-AC19: a caller cancelled before the cache-publication section commits publishes nothing,
    /// so no waiter can receive an uncached handle; the next open recovers and publishes the store
    /// once, and only then is it visible in the cache.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_cache_publish_leaves_no_uncached_store() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };

        let (entered, release, seam) = probe::arm_cache_publish(&acme.repo_path);
        let opener = {
            let repos = Arc::clone(&repos);
            tokio::spawn(async move { repos.for_tenant("acme").await })
        };
        let mut entered = entered;
        let _ = entered.wait_for(|parked| *parked).await;
        assert!(
            repos
                .opened
                .lock()
                .expect("the document cache")
                .get("acme")
                .is_none(),
            "an uncached handle was published before the cache entry existed"
        );
        // At the seam the store must not be visible to waiters either: publication and cache
        // insertion commit together, after this point.
        let owner = repos
            .opening
            .lock()
            .expect("the in-flight owners")
            .get("acme")
            .cloned()
            .expect("the in-flight owner");
        assert!(
            owner.answer().is_none(),
            "the store is visible to waiters before its cache entry exists"
        );

        // Cancel exactly at the publication seam: the owner still holds the store and has
        // published nothing.
        opener.abort();
        let _ = opener.await;
        drop(seam);
        release.send_replace(true);
        assert!(
            repos
                .opened
                .lock()
                .expect("the document cache")
                .get("acme")
                .is_none(),
            "a cancelled publication left a cache entry"
        );
        // The leaf claim was provisional: cancellation before the cache section left no permanent
        // uncached registration, so another tenant can claim the same leaf.
        match authorities.claim_leaf_owned("initech", &acme.repo_path) {
            SpokeResult::Ok(claim) => drop(claim),
            SpokeResult::Reject(reject) => {
                panic!("a cancelled open left a permanent claim: {reject:?}")
            }
        }

        // The next open recovers and publishes: what a caller receives is what the cache holds.
        match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => {
                assert!(
                    repos
                        .opened
                        .lock()
                        .expect("the document cache")
                        .get("acme")
                        .is_some(),
                    "the published store is cached"
                );
                drop(store);
            }
            SpokeResult::Reject(reject) => panic!("the open after the cancellation: {reject:?}"),
        }
        assert!(
            acme.repo_path.join("HEAD").is_file(),
            "the repository is initialized"
        );
    }

    /// Q01-AC20: completion is sticky. A waiter that subscribes after the owner finished observes
    /// it immediately — with the published store when there was one, and without a store when the
    /// open failed — instead of waiting for a notification that already happened.
    #[tokio::test]
    async fn a_waiter_that_subscribes_after_completion_does_not_hang() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));

        // Failure: the owner finished without publishing a store.
        let (in_flight, owner) = repos.claim_open("acme");
        drop(owner.expect("the owner"));
        assert!(
            in_flight.finished.completed(),
            "a late waiter must see the completed owner"
        );
        assert!(matches!(in_flight.answer(), Some(Terminal::Abandoned)));

        // Success: the owner published its store before finishing.
        let store =
            Arc::new(GitDocumentStore::init(temp.path().join("knowledge.git")).expect("a store"));
        let (in_flight, owner) = repos.claim_open("beta");
        in_flight.settle(Terminal::Success(Arc::clone(&store)));
        drop(owner.expect("the owner"));
        assert!(
            in_flight.finished.completed(),
            "a late waiter must see the completed owner"
        );
        assert!(matches!(in_flight.answer(), Some(Terminal::Success(_))));
    }

    /// Q02: a waiter cancelled before the owner ends removes its registration, so repeated
    /// cancellation cannot grow the parked list.
    #[tokio::test]
    async fn a_cancelled_waiter_removes_its_registration() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let (in_flight, owner) = repos.claim_open("acme");
        let owner = owner.expect("the owner");

        for _ in 0..3 {
            let wait = in_flight.finished.wait();
            let cancelled = tokio::time::timeout(std::time::Duration::from_millis(5), wait).await;
            assert!(cancelled.is_err(), "the owner had not finished yet");
        }
        assert_eq!(
            in_flight.finished.waiters(),
            0,
            "a cancelled waiter left its registration behind"
        );

        drop(owner);
        assert!(
            in_flight.finished.completed(),
            "the owner ended after the cancellations"
        );
    }

    /// Q02: a waiter keeps one registration across polls and the completion wakes the latest
    /// waker only; a later poll observes the sticky completion.
    #[test]
    fn a_waiter_updates_one_registration_and_wakes_its_latest_waker() {
        use std::future::Future;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::{Context, Wake};

        struct CountingWaker(AtomicUsize);

        impl Wake for CountingWaker {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }

            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let finished = Finished::default();
        let first = Arc::new(CountingWaker(AtomicUsize::new(0)));
        let second = Arc::new(CountingWaker(AtomicUsize::new(0)));
        let first_waker = Waker::from(Arc::clone(&first));
        let second_waker = Waker::from(Arc::clone(&second));
        let mut wait = std::pin::pin!(finished.wait());

        assert!(wait
            .as_mut()
            .poll(&mut Context::from_waker(&first_waker))
            .is_pending());
        assert_eq!(finished.waiters(), 1);
        assert!(wait
            .as_mut()
            .poll(&mut Context::from_waker(&second_waker))
            .is_pending());
        assert_eq!(
            finished.waiters(),
            1,
            "a second poll updates its own registration"
        );

        finished.complete();
        assert_eq!(
            second.0.load(Ordering::SeqCst),
            1,
            "the latest waker is woken"
        );
        assert_eq!(
            first.0.load(Ordering::SeqCst),
            0,
            "the replaced waker is not woken"
        );
        assert_eq!(finished.waiters(), 0, "completion drains the registrations");
        assert!(wait
            .as_mut()
            .poll(&mut Context::from_waker(&second_waker))
            .is_ready());
    }

    /// Q01-AC36: ordinary initialization/claim errors and worker join refusals are recorded as a
    /// sticky terminal `Refusal` before the owner drops, so a waiter never retries recovery.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn init_and_claim_errors_are_sticky_refusals() {
        // A regular file where the repository leaf belongs: `directory_leaf` refuses the open.
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        std::fs::write(&acme.repo_path, b"not a directory").expect("the regular file");
        let (in_flight, owner) = repos.claim_open("acme");
        let refusal = match repos.open_tenant("acme", owner.expect("the owner")).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("a regular repository leaf cannot open"),
        };
        match in_flight.answer() {
            Some(Terminal::Refusal(seen)) => assert_eq!(seen, refusal),
            _ => panic!("the ordinary error was not a sticky refusal"),
        }

        // A worker that refuses the join: the owner records the exact join refusal before it drops.
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities))
            .with_host_services(crate::spoke::entry::host_fixture::failing());
        let (in_flight, owner) = repos.claim_open("beta");
        let refusal = match repos.open_tenant("beta", owner.expect("the owner")).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("a failed worker cannot open"),
        };
        assert_eq!(
            refusal.message,
            "the host blocking service failed to finish a job"
        );
        // The rejected guard is abandoned nonblockingly; wait for the owner's terminal answer.
        let mut answer = None;
        for _ in 0..500 {
            if let Some(answer_now) = in_flight.answer() {
                answer = Some(answer_now);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        match answer {
            Some(Terminal::Refusal(seen)) => assert_eq!(seen, refusal),
            _ => panic!("the join refusal was not sticky"),
        }
    }

    /// Q01-AC27: a terminal refusal is the owner's answer. A waiter joined to it receives that
    /// exact refusal instead of repeating a recovery, and only an abandoned owner lets a later
    /// opener start a new one.
    #[tokio::test]
    async fn terminal_refusal_is_sticky_for_waiters() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let refusal = SpokeReject {
            code: SpokeRejectCode::InternalError,
            message: "the document store could not be opened".to_owned(),
            details: None,
        };
        let (in_flight, owner) = repos.claim_open("acme");
        in_flight.settle(Terminal::Refusal(refusal.clone()));
        drop(owner.expect("the owner"));

        match in_flight.answer() {
            Some(Terminal::Refusal(seen)) => assert_eq!(seen, refusal),
            Some(Terminal::Abandoned) => panic!("a refusal must not degrade to abandoned"),
            Some(Terminal::Success(_)) => panic!("a refusal is not a success"),
            None => panic!("the refused owner recorded no terminal answer"),
        }
        // An owner that ends without an answer is the only state that permits a new recovery.
        let (abandoned, owner) = repos.claim_open("beta");
        drop(owner.expect("the owner"));
        assert!(matches!(abandoned.answer(), Some(Terminal::Abandoned)));
    }

    /// Q01-AC16: canceling one opener leaves the tenant's in-flight owner intact; a second open of
    /// the same tenant waits for it without the cache lock, starts no second recovery, and cannot
    /// publish or return a store before the first open's job ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_open_waits_for_the_cancelled_one() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let (services, gate) = crate::spoke::entry::host_fixture::gated();
        let repos = Arc::new(
            TenantRepos::new(Arc::clone(&authorities)).with_host_services(services.clone()),
        );
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };

        let (cancelled_tx, cancelled_rx) = std::sync::mpsc::channel();
        let worker_gate = gate.clone();
        let worker_repos = Arc::clone(&repos);
        let cancelling = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async move {
                let waker = std::task::Waker::noop();
                let mut cx = std::task::Context::from_waker(waker);
                let mut future = Box::pin(worker_repos.for_tenant("acme"));
                loop {
                    if std::future::Future::poll(future.as_mut(), &mut cx).is_ready() {
                        return;
                    }
                    if worker_gate.wait_started(std::time::Duration::from_millis(10)) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                cancelled_tx.send(()).expect("the test is waiting");
                drop(future);
            })
        });

        cancelled_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the open was cancelled while `init` ran");
        // The in-flight owner survives the cancelled caller: a second open is a waiter, not a
        // second recovery, and it holds no cache lock while it waits.
        let retry = {
            let repos = Arc::clone(&repos);
            tokio::spawn(async move { repos.for_tenant("acme").await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            gate.starts(),
            1,
            "a second open started a second recovery while the first was in flight"
        );
        assert!(
            !retry.is_finished(),
            "a second open returned before the first open's job ended"
        );
        assert!(
            repos
                .opened
                .lock()
                .expect("the document cache")
                .get("acme")
                .is_none(),
            "the cancelled open published its store before its job ended"
        );

        gate.release();
        cancelling.join().expect("the open thread");
        match retry.await.expect("the second open") {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the second open: {reject:?}"),
        }
        assert!(
            gate.starts() >= 2,
            "the second open ran its own recovery once the first owner ended"
        );
        assert!(
            repos
                .opened
                .lock()
                .expect("the document cache")
                .get("acme")
                .is_some(),
            "the second open published the store"
        );
        assert!(
            acme.repo_path.join("HEAD").is_file(),
            "the repository is initialized"
        );
    }

    /// A repository whose `init` refuses releases the identity the claim took.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_init_releases_the_identity_it_claimed() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        // A store path holding a working tree's `.git` is refused by `init`, after the claim.
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        std::fs::create_dir_all(acme.repo_path.join(".git")).expect("a working tree's repository");

        match repos.for_tenant("acme").await {
            SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InternalError),
            SpokeResult::Ok(_) => panic!("a path holding a working tree is not a store"),
        }
        match authorities.claim_leaf("initech", &acme.repo_path) {
            SpokeResult::Ok(claim) => claim.commit(),
            SpokeResult::Reject(reject) => {
                panic!("the failed init left a claim behind: {reject:?}")
            }
        }
        match repos.for_tenant("globex").await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => {
                panic!("an unrelated tenant after the failure: {reject:?}")
            }
        }
    }

    /// QC1-05: two sessions share the one warmed cache, so a first labelled write opens the
    /// repository exactly once — the second handle is the same `Arc`, not a second `init`.
    ///
    /// The probe is the oracle: it records the registry's state at every `init`, keyed by leaf, so a
    /// cache that reopened the repository would record the leaf again. Warming runs first, exactly
    /// as the daemon's startup phase does, and both "sessions" then ask the shared cache for the
    /// same tenant.
    #[tokio::test]
    async fn a_warmed_cache_is_the_one_every_session_opens() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        let warmed = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("the startup warm: {reject:?}"),
        };
        assert_eq!(
            probe::observed(&acme.repo_path),
            Some(true),
            "the warm opened and recovered the repository once"
        );

        // Two "connection" handles: the same process cache, cloned the way a session's split clones
        // it — no second `TenantRepos`, so no second open.
        for _ in 0..2 {
            let session = Arc::clone(&repos);
            let store = match session.for_tenant("acme").await {
                SpokeResult::Ok(store) => store,
                SpokeResult::Reject(reject) => panic!("a session's first write: {reject:?}"),
            };
            assert!(
                Arc::ptr_eq(&warmed, &store),
                "a session opened the warmed handle rather than recovering a second one"
            );
        }
        assert_eq!(
            probe::opens(&acme.repo_path),
            1,
            "the leaf was initialized once, and only by the startup warm"
        );
        assert_eq!(
            probe::observed(&acme.repo_path),
            Some(true),
            "that one open found the directory already claimed"
        );
    }

    /// The repository leaf must be a directory: a file at that path is refused by its type before
    /// `init` runs.
    #[tokio::test]
    async fn a_repository_leaf_that_is_not_a_directory_is_refused() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let repos = TenantRepos::new(Arc::clone(&authorities));
        let acme = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        std::fs::write(&acme.repo_path, b"not a repository")
            .expect("a file at the repository leaf");

        match repos.for_tenant("acme").await {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InternalError);
                assert!(
                    reject.message.contains("not a directory"),
                    "the refusal names the type: {}",
                    reject.message
                );
            }
            SpokeResult::Ok(_) => panic!("a file cannot be a repository"),
        }
    }
}
