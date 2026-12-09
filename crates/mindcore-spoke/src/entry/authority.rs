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
use std::sync::Arc;

use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::{off_caller_owned, HostServices, SpiError};
use mindcore_sqlite::{directory_leaf, TenantAuthorities};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use tokio::sync::Mutex;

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

/// The document stores behind one tenant authority set, one per tenant.
pub struct TenantRepos {
    authorities: Arc<TenantAuthorities>,
    opened: Mutex<BTreeMap<String, Arc<GitDocumentStore>>>,
    /// The execution seams a tenant's open and recovery run under. The cache fills it from the
    /// host's value, and the sweeper and every split write read the same one back.
    services: HostServices,
}

impl TenantRepos {
    pub fn new(authorities: Arc<TenantAuthorities>) -> Self {
        Self {
            authorities,
            opened: Mutex::new(BTreeMap::new()),
            services: HostServices::single_threaded(),
        }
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

    /// The authority set this cache opens tenants under.
    ///
    /// The cache is the one handle a caller needs: it carries both halves of the tenant selection,
    /// so a write split built over it cannot authorize in one root's database and resolve the
    /// repository in another's (QC1-R2-01).
    pub fn authorities(&self) -> &Arc<TenantAuthorities> {
        &self.authorities
    }

    /// The tenant's document store, created and recovered on first use.
    ///
    /// The cache lock is held across the open, so two concurrent callers cannot build two stores
    /// for one tenant — and two recovery passes cannot race on one repository.
    pub async fn for_tenant(&self, tenant: &str) -> SpokeResult<Arc<GitDocumentStore>> {
        let mut opened = self.opened.lock().await;
        if let Some(store) = opened.get(tenant) {
            return SpokeResult::Ok(Arc::clone(store));
        }
        let db = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The configured leaf, not `repo_path`'s resolved target: a repository leaf is never a
        // link, so this is the one path a write, a served read and an export all name — a link
        // re-pointed under the socket cannot move one of them to a store the others do not read.
        let path = db.directory.join(REPOSITORY);
        // The directory is created here and the identity taken before `init` runs recovery, which
        // moves refs: a repository that already exists is refused before the first read, and a
        // fresh one is registered before its initialization writes anything. `directory_leaf`
        // judges the leaf by its own type, so a link is refused here rather than followed.
        if let SpokeResult::Reject(reject) = directory_leaf(&path) {
            return SpokeResult::Reject(reject);
        }
        let claim = match self.authorities.claim_leaf_owned(tenant, &path) {
            SpokeResult::Ok(claim) => claim,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The claim is released on the failure path below: an identity left behind by a failed
        // open would refuse a later tenant whose leaf received the freed inode.
        #[cfg(test)]
        note_claim_at_init(&self.authorities, &path);
        // Init runs recovery, which is filesystem and object work: the host's worker owns it, so a
        // served write's first labelled call does not block the worker that awaits this open. The
        // claim travels with the job and is handed back with the store, so cancelling this open
        // releases neither: the identity stays taken until `init` ends, and it serializes the next
        // open of the same leaf.
        let initialized = off_caller_owned(&self.services, move |_cancelled| {
            (claim, GitDocumentStore::init(&path))
        })
        .await;
        let (claim, initialized) = match initialized {
            Ok(pair) => pair,
            Err(SpiError::Settlement(reject)) => return SpokeResult::Reject(reject),
            Err(error) => {
                let reason =
                    format!("the document store for tenant {tenant} could not be opened: {error}");
                return spoke_reject(SpokeRejectCode::InternalError, reason, None);
            }
        };
        let store = match initialized {
            Ok(store) => {
                claim.commit();
                Arc::new(store.with_host_services(self.services.clone()))
            }
            Err(error) => {
                let reason =
                    format!("the document store for tenant {tenant} could not be opened: {error}");
                return spoke_reject(SpokeRejectCode::InternalError, reason, None);
            }
        };
        opened.insert(tenant.to_string(), Arc::clone(&store));
        SpokeResult::Ok(store)
    }

    /// Every configured tenant's store, in tenant order: the startup warm before a socket is bound.
    pub async fn open_all(&self) -> SpokeResult<Vec<String>> {
        let tenants = match self.authorities.open_all().await {
            SpokeResult::Ok(tenants) => tenants,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        for tenant in &tenants {
            if let SpokeResult::Reject(reject) = self.for_tenant(tenant).await {
                return SpokeResult::Reject(reject);
            }
        }
        SpokeResult::Ok(tenants)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let (services, ran_on) = crate::entry::host_fixture::threaded();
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
        let (services, gate) = crate::entry::host_fixture::gated();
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
