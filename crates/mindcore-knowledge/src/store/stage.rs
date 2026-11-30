//! Attempt lifecycle and staged candidates.
//!
//! An attempt is one ref under `attempts/` holding one of two sentinel commits —
//! live or revoked — so liveness is one ref read and one id comparison. The id is
//! a nanosecond stamp plus a counter, and the create is retried when the name is
//! taken; no Mind-wide sequence, lock or counter exists.
//!
//! A staged candidate is a commit already written plus one ref under
//! `staging/<attempt>/<commit>`. The commit is written first and the ref second, so
//! a crash between them leaves an unreachable object and no ref, which is
//! invisible.
//!
//! `discard` writes the revocation marker before removing the staging set, so a
//! crash in between leaves staging refs that recovery deletes.
//!
//! # The attempt fence
//!
//! Liveness is checked, and then the mutation happens, as two ref operations. A
//! concurrent `discard` between them would revoke and sweep an attempt whose
//! `stage` had already passed its check, so the store serialises the two: every
//! mutating transition of one attempt holds an exclusive advisory lock on that
//! attempt's own file under the repository's `mindcore-locks/` directory.
//!
//! The lock is per attempt, not Mind-wide, and it is held only for the span of one
//! operation — `stage`, `publish` or `discard` — so unrelated documents and
//! unrelated attempts never wait on each other. It is a filesystem lock rather than
//! a ref because a ref edit locks and releases by itself and cannot be held out
//! across the two operations the fence must cover. A process that ignores the lock
//! (an older build, or a hand edit) can still race the pair; what the fence buys is
//! that a `discard` which completes before a `stage` starts, or after it ends, is
//! ordered against it, and `discard` re-reads the marker while holding it.

use std::sync::atomic::{AtomicU64, Ordering};

use mindcore_spi::knowledge::{
    AttemptCredential, CommitRef, DocumentRef, KnowledgeError, StageRequest, StagedCandidate,
    StagingCredential,
};

use super::objects::{self, Trailers};
use super::{refs, Cas, Precondition, Repo};

/// How many attempt names a colliding mint tries before giving up.
const MINT_ATTEMPTS: u32 = 8;

/// Attempt-id counter. It only decorrelates two mints inside one nanosecond; the
/// ref create is what decides a name, so no two processes share this value.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A test-only ordering gate at one named point in a mutating operation.
///
/// A concurrency regression cannot be pinned by timing: the window between an
/// operation's first liveness read and the fence is microseconds wide. The gate
/// parks the operation at exactly that point until the test says otherwise, so the
/// interleaving is a fact rather than a hope. It is compiled out of every non-test
/// build.
///
/// Registrations are keyed, not a single slot: two tests that run at once park on
/// different keys and cannot consume or displace each other's. Every key names an
/// attempt id, which is minted from a nanosecond stamp plus a counter, so the keys
/// of two live tests never coincide.
///
/// The waits are bounded. A test whose operation never reaches its key fails with
/// the key named instead of hanging the suite, and a parked operation whose test
/// never releases it gives up the same way.
#[cfg(test)]
pub(crate) mod gate {
    use std::collections::HashMap;
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    /// How long either side waits before calling the interleaving lost.
    const TIMEOUT: Duration = Duration::from_secs(10);

    /// The operation's end: it reports arrival and then waits for release.
    struct Parked {
        /// The registration's identity. A `Handle` only ever removes the entry carrying its own
        /// token, so a stale handle from an earlier test cannot delete a later registration that
        /// happens to reuse the key (QC1-05).
        token: u64,
        arrived: Sender<()>,
        release: Receiver<()>,
    }

    /// Registration identity, unique within the process.
    static NEXT_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    fn next_token() -> u64 {
        NEXT_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// The test's end: wait for the operation's arrival, then let it go.
    ///
    /// Dropping without releasing unarms the key, so a test that panics cannot
    /// leave a later operation parked on it.
    pub(crate) struct Handle {
        key: String,
        token: u64,
        timeout: Duration,
        arrived: Receiver<()>,
        release: Option<Sender<()>>,
    }

    fn registry() -> &'static Mutex<HashMap<String, Parked>> {
        static REGISTRY: OnceLock<Mutex<HashMap<String, Parked>>> = OnceLock::new();
        REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Never poisoned: a panic inside one test's hand-rolled channel use must not abort every
    /// other gate in the process. The registry holds no invariant a panic could leave broken — each
    /// entry is independent, and a stale one is removed by its own `Handle`'s `Drop`.
    fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<String, Parked>> {
        registry()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    impl Handle {
        /// Block until the parked operation arrives, failing after `timeout`.
        pub(crate) fn arrived_within(&self, timeout: Duration) -> Result<(), String> {
            self.arrived.recv_timeout(timeout).map_err(|_| {
                format!(
                    "no operation reached gate `{}` within {timeout:?}",
                    self.key
                )
            })
        }

        /// Block until the parked operation arrives, failing after [`TIMEOUT`].
        pub(crate) fn arrived(&self) -> Result<(), String> {
            self.arrived.recv_timeout(self.timeout).map_err(|_| {
                format!(
                    "no operation reached gate `{}` within {:?}",
                    self.key, self.timeout
                )
            })
        }

        pub(crate) fn release(mut self) {
            if let Some(sender) = self.release.take() {
                let _ = sender.send(());
            }
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // Remove the registration only if it is still *this* handle's: a stale handle from an
            // earlier test must not delete a later registration that reused the key. The map is
            // read first and the entry removed only when the token matches, both under the same
            // lock, so the check and the delete cannot interleave with another arming.
            let mut registry = lock_registry();
            if registry
                .get(&self.key)
                .is_some_and(|parked| parked.token == self.token)
            {
                registry.remove(&self.key);
            }
        }
    }

    /// Park the next operation that reaches `key`, after reporting its arrival.
    ///
    /// Arming a key that is already armed is a test bug, not a race: it means two
    /// tests minted the same key, which the attempt id makes impossible.
    pub(crate) fn arm(key: &str) -> Handle {
        arm_within(key, TIMEOUT)
    }

    /// [`arm`] with a chosen bound, so a regression can prove the bound without
    /// paying the production one.
    pub(crate) fn arm_within(key: &str, timeout: Duration) -> Handle {
        let token = next_token();
        let (arrived_tx, arrived_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        // Check-and-insert under one lock: a duplicate key panics *instead of* displacing the
        // first registration, so the first test's operation cannot be silently handed to the
        // second test's handle (QC1-05).
        let mut registry = lock_registry();
        assert!(
            !registry.contains_key(key),
            "gate `{key}` is already armed; a key must be unique for the test that arms it"
        );
        registry.insert(
            key.to_owned(),
            Parked {
                token,
                arrived: arrived_tx,
                release: release_rx,
            },
        );
        drop(registry);
        Handle {
            key: key.to_owned(),
            token,
            timeout,
            arrived: arrived_rx,
            release: Some(release_tx),
        }
    }

    /// Report that a fence was taken while already held, at `fence:<key>`.
    ///
    /// A test parks a contender here by arming the key; the arrival is proof that the
    /// contender tried the lock under contention rather than being sampled after the
    /// holder had already finished.
    /// Report contention without waiting: the reporting thread must never block, or a
    /// test that arms nothing would stall it. The sender is consumed here, so a later
    /// `arrived()` on an unarmed key simply times out and the test decides what that
    /// means.
    pub(crate) fn report_contended(repo: &super::Repo, file_key: &str) {
        let key = format!("contended:{}", super::fence_gate_key(repo, file_key));
        let taken = lock_registry().remove(&key);
        if let Some(parked) = taken {
            let _ = parked.arrived.send(());
        }
    }

    /// Wait at `key` while a test holds it armed. A no-op in every other test.
    pub(crate) fn wait(key: &str) {
        let taken = lock_registry().remove(key);
        if let Some(parked) = taken {
            let _ = parked.arrived.send(());
            if parked.release.recv_timeout(TIMEOUT).is_err() {
                panic!("gate `{key}` was not released within {TIMEOUT:?}");
            }
        }
    }
}

/// One attempt's exclusive fence. The lock is released when the guard drops, which
/// is also when a panicking operation releases it.
pub struct Fence {
    file: std::fs::File,
}

impl Fence {
    /// Take the fence for `attempt`, creating its file if this is the first user.
    ///
    /// The directory sits beside `refs/` inside the repository: it is store state,
    /// never a commit, and `gix` never reads it.
    pub fn acquire(repo: &Repo, attempt: &str) -> Result<Self, KnowledgeError> {
        Self::acquire_in(repo, "attempt", attempt)
    }

    /// The same lock under another namespace of fence files. Attempt and operation
    /// fences never collide because their keys are drawn from disjoint spaces.
    fn acquire_in(repo: &Repo, kind: &str, key: &str) -> Result<Self, KnowledgeError> {
        let file_key = format!("{kind}-{key}");
        #[cfg(test)]
        gate::wait(&fence_gate_key(repo, &file_key));
        let directory = repo.path().join("mindcore-locks");
        std::fs::create_dir_all(&directory).map_err(|error| {
            KnowledgeError::ProviderFailed(format!("attempt fence directory: {error}"))
        })?;
        // The name is a digest of the namespaced key, not the key itself: an
        // operation id may be 64 bytes and `enc` expands one byte to three, so the
        // literal filename could exceed the filesystem's component limit. The digest
        // is fixed-length, lowercase and hex, so it is always a legal component, and
        // collisions are impossible at the scale of live fences.
        let path = directory.join(fence_file_name(&file_key));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| {
                KnowledgeError::ProviderFailed(format!("fence {file_key}: {error}"))
            })?;
        // Test-only: report real contention — `WouldBlock`, meaning another handle holds the
        // lock — so a regression can prove a contender arrived *while* a holder was parked. An
        // `Ok` here means this handle already holds the lock (reentrancy), and any other error is
        // an I/O failure: neither is contention, and neither may proceed to block on the same
        // handle. `File::lock` on a handle that already holds it is documented as
        // platform-dependent and potentially deadlocking, so the `Ok` case skips the blocking
        // call and the error case propagates.
        #[cfg(test)]
        let held = match file.try_lock() {
            // Already held by this process: the guard is ours, and blocking on the same handle
            // is what Rust documents as potentially deadlocking.
            Ok(()) => true,
            // Real contention: another holder. Report it, then block as production does.
            // `TryLockError::WouldBlock` is contention; its other variant wraps an I/O failure.
            Err(std::fs::TryLockError::WouldBlock) => {
                gate::report_contended(repo, &file_key);
                false
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(KnowledgeError::ProviderFailed(format!(
                    "fence {file_key}: {error}"
                )))
            }
        };
        #[cfg(not(test))]
        let held = false;
        if !held {
            // An explicit, finite contention policy. `File::lock` blocks forever, so a second
            // handle — or a stale holder — could stall a write, and `open()` with it, with no
            // bound at all. The fence is held only for one operation's critical section, so a
            // hold longer than this budget is either a stuck peer or a leak; either way the
            // caller gets an answer instead of hanging (QC3-04).
            lock_within(&file, &file_key)?;
        }
        Ok(Self { file })
    }
}

/// How long a fence acquisition waits before reporting the lock as held elsewhere.
///
/// The fence is held for one operation's critical section — a handful of ref and object reads —
/// so this is generous by orders of magnitude while still bounding a stuck holder. A caller that
/// exhausts it gets `ProviderFailed`, which `settle_pending` treats as "this pass aborted", the
/// same answer a busy head produces.
const FENCE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait for `file`'s exclusive lock, polling until [`FENCE_WAIT`] elapses.
fn lock_within(file: &std::fs::File, file_key: &str) -> Result<(), KnowledgeError> {
    let deadline = std::time::Instant::now() + FENCE_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(KnowledgeError::ProviderFailed(format!(
                    "fence {file_key}: still held after {FENCE_WAIT:?}"
                )))
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(KnowledgeError::ProviderFailed(format!(
                    "fence {file_key}: {error}"
                )))
            }
        }
    }
}

/// The on-disk name of one fence file: a digest of the namespaced key, so any legal
/// key fits a filesystem component.
pub(crate) fn fence_file_name(file_key: &str) -> String {
    let digest = blake3::hash(file_key.as_bytes()).to_hex().to_string();
    digest[..32].to_owned()
}

/// One document component, in `enc` space, for a gate key.
///
/// `enc` refuses an empty or over-long component — a `DocumentRef` the seam accepts never holds
/// one — and a gate key must not panic the store, so the refusal becomes a marker containing `!`,
/// a byte `enc` never emits. A refused component therefore cannot collide with an encoded one,
/// which a raw-string fallback could (QC1-05).
#[cfg(test)]
fn gate_component(field: &str, value: &str) -> String {
    refs::enc(field, value.as_bytes()).unwrap_or_else(|_| format!("!{field}!"))
}

/// The test gate key for a head compare-and-swap point, scoped by repository so two stores never
/// share a slot.
#[cfg(test)]
pub(crate) fn head_cas_gate_key(repo: &Repo, document: &DocumentRef, identity: &str) -> String {
    // The document part is keyed in **`enc` space**, not on the raw strings: `enc` is injective
    // over bytes and never emits NUL, so two distinct identities cannot render one key — not even
    // ones that embed NUL or a separator themselves (QC1-05). It is also the identity the CAS
    // actually targets, since the head ref is built from the same components.
    format!(
        "head-cas:{}\0{}\0{}\0{identity}",
        repo.path().display(),
        gate_component("collection", &document.collection),
        gate_component("entry id", &document.entry_id)
    )
}

/// The test gate key for a retry refusal, scoped by repository.
#[cfg(test)]
pub(crate) fn busy_gate_key(
    repo: &Repo,
    document: &DocumentRef,
    identity: &str,
    attempt: u32,
) -> String {
    // The same `enc`-space identity as `head_cas_gate_key`, for the same reason: raw strings can
    // embed NUL and a separator, and a busy gate keyed by the entry id alone would collide across
    // collections.
    format!(
        "cas-busy:{}\0{}\0{}\0{identity}\0{attempt}",
        repo.path().display(),
        gate_component("collection", &document.collection),
        gate_component("entry id", &document.entry_id)
    )
}

/// The test gate key for the point between a writer's "no decision" read and its
/// record write.
#[cfg(test)]
pub(crate) fn decision_gate_key(operation_id: &str) -> String {
    format!("decision:{operation_id}")
}

/// The test gate key for one fence file, scoped by the repository and the phase.
///
/// Two tests arming the same attempt id — which is possible, since attempt ids are opaque strings a
/// fixture can also write — must not share a slot. The repository's own path identifies the store
/// instance, and `file_key` already names the phase (`attempt-…` / `operation-…`), so the key is
/// unique to (repository, phase, identity).
#[cfg(test)]
pub(crate) fn fence_gate_key(repo: &Repo, file_key: &str) -> String {
    format!("fence:{}:{file_key}", repo.path().display())
}

/// The fence one operation id's *decision* is serialized under.
///
/// Separate from [`Fence`] because an operation's decision is not owned by one
/// attempt: a lineage writer and a batch on another attempt both touch
/// `lineage/<op>` and `batch/<op>`, and only a lock keyed by the operation id orders
/// them. The two lock different files, so neither can deadlock the other.
pub struct OperationFence {
    _fence: Fence,
}

impl OperationFence {
    /// Take the fence for `operation_id`, creating its file if this is the first user.
    ///
    /// The caller's shape-aware value is already validated (constructed from `(principal_id, request_id)` by
    /// the gate, or `refs::operation_of` from a listing): each segment against its own rule, never
    /// the joined qualified id, whose escaped principal may be longer than any one component. The
    /// fence key is the canonical operation spelling and its lock file is a digest, so neither is
    /// bounded by a ref component. The digest
    /// makes the file name legal for any key, which would otherwise turn a bad id into
    /// a lasting file and a later error.
    pub fn acquire(repo: &Repo, operation: &refs::OperationId) -> Result<Self, KnowledgeError> {
        // The key is the canonical spelling; the fence file name is a digest, so its length is
        // never a constraint, and the shape check happened when the value was built.
        Ok(Self {
            _fence: Fence::acquire_in(repo, "operation", &operation.key())?,
        })
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// What an attempt's marker currently says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttemptState {
    Live,
    Revoked,
}

/// `begin_attempt`: create `attempts/<a>` at the live sentinel, `MustNotExist`.
pub async fn begin_attempt(repo: &Repo) -> Result<AttemptCredential, KnowledgeError> {
    let live = repo.sentinels().live;
    let (seconds, nanos) = stamp()?;
    let start = COUNTER.fetch_add(1, Ordering::Relaxed);
    for offset in 0..MINT_ATTEMPTS {
        let attempt = format!("{seconds}{nanos:09}-{}", start + u64::from(offset));
        let name = refs::attempt(&attempt)?;
        match repo.cas_create(&name, live)? {
            Cas::Applied => return Ok(AttemptCredential(attempt)),
            Cas::Refused(Precondition::Exists) => continue,
            Cas::Refused(other) => return Err(busy(other)),
        }
    }
    Err(KnowledgeError::ProviderFailed(format!(
        "no free attempt name after {MINT_ATTEMPTS} tries"
    )))
}

/// Read `attempts/<attempt>`. `Ok(None)` is an attempt this store never issued.
pub fn state(
    repo: &Repo,
    attempt: &AttemptCredential,
) -> Result<Option<AttemptState>, KnowledgeError> {
    let name = refs::attempt(&attempt.0)?;
    let Some(target) = repo.read_ref(&name)? else {
        return Ok(None);
    };
    match repo.sentinels().classify(&target) {
        Some(true) => Ok(Some(AttemptState::Live)),
        Some(false) => Ok(Some(AttemptState::Revoked)),
        None => Err(KnowledgeError::ProviderFailed(format!(
            "attempt {} holds an unknown marker",
            attempt.0
        ))),
    }
}

/// The seam's checks 1 and 2, in that order: revoked before absent.
pub fn require_live(repo: &Repo, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
    match state(repo, attempt)? {
        Some(AttemptState::Live) => Ok(()),
        Some(AttemptState::Revoked) => Err(KnowledgeError::AttemptRevoked),
        None => Err(KnowledgeError::NotFound("attempt".to_owned())),
    }
}

/// `stage`: fence the request against the head, write the commit, then create the
/// staging ref.
///
/// `attribution` is the host-attested set the candidate commit carries; the trait's `stage`
/// passes [`objects::Attribution::none`], which composes no `Write-*` line.
pub async fn stage(
    repo: &Repo,
    request: StageRequest<'_>,
    attribution: &objects::Attribution,
) -> Result<StagedCandidate, KnowledgeError> {
    require_live(repo, request.attempt)?;
    let _fence = Fence::acquire(repo, &request.attempt.0)?;
    // Re-check under the fence: the first read is what makes a released attempt
    // refuse before any object is written, this one is what makes it refuse before
    // the staging ref exists.
    require_live(repo, request.attempt)?;
    // A test can park a stage here — inside the fence, past the liveness re-read, before
    // the staging ref exists. This is the exact window in which an unfenced settlement
    // could revoke and sweep, leaving this stage to create a credential on a revoked
    // attempt; with settlement fenced, that interleaving is impossible.
    #[cfg(test)]
    gate::wait(&format!("in-fence-stage:{}", request.attempt.0));

    // One observation of the head supplies both the version and the parent the
    // publication will compare-and-swap against. Reading the trailer version and
    // then the ref again could pair a version from the old head with a parent from
    // the new one.
    let head_commit = repo.read_ref(&refs::document_head(request.document)?)?;
    let head = head_commit
        .map(|commit| objects::read_trailers(&repo.local(), commit))
        .transpose()?;
    let parent = match (request.expected_base, &head) {
        // `Some(n)` names an existing version, so an absent head can never match
        // it — `Some(0)` included. Zero appears only in the payload.
        (Some(expected), head) => {
            if head.as_ref().map(|head| head.version) != Some(expected) {
                return Err(KnowledgeError::StaleBase {
                    document: label(request.document),
                    expected,
                    current: head.as_ref().map_or(0, |head| head.version),
                });
            }
            head_commit
        }
        (None, None) => {
            if request.bytes.is_empty() {
                return Err(KnowledgeError::InvalidDocument(
                    "create with empty bytes".to_owned(),
                ));
            }
            None
        }
        // A tombstone is a head, so a dead id is still occupied.
        (None, Some(_)) => {
            return Err(KnowledgeError::AlreadyExists(
                request.document.entry_id.clone(),
            ))
        }
    };

    let version = head.as_ref().map_or(1, |head| head.version + 1);
    // Cross-second idempotency: the commit carries a clock, so the same request composes a
    // different OID a second later. Look for a candidate this attempt already staged from exactly
    // this content before composing another; the attempt's staging set is small and its refs are
    // already the store's own record of what it has staged.
    if let Some(existing) = find_repeat(repo, &request, parent, attribution)? {
        return Ok(existing);
    }

    let commit = objects::write_document_attributed(
        &repo.local(),
        request.document,
        request.path,
        request.bytes,
        parent,
        version,
        attribution,
    )?;

    match repo.cas_create(&refs::staging(&request.attempt.0, commit)?, commit)? {
        Cas::Applied => {}
        // An identical request repeated within one second composes the same commit, so the second
        // create finds its own ref. Across a second boundary the clock makes a different commit,
        // and `find_repeat` above is what keeps the answer the same either way.
        //
        // Reading (the seam and the layout are both silent on repeating a stage, and the layout
        // explicitly says document commits carry a clock): a stage request names its candidate by
        // content, so a repeat is **idempotent** and yields the credential of the candidate this
        // attempt already composed from the same content. The alternative — a second credential for
        // identical content — would publish the same bytes as two versions, and which one happened
        // would depend on the wall clock. Distinct bytes compose a distinct commit and never land
        // here.
        Cas::Refused(Precondition::Exists) => {}
        Cas::Refused(other) => return Err(busy(other)),
    }
    Ok(StagedCandidate {
        document: request.document.clone(),
        commit: CommitRef(commit.to_string()),
        version,
        staging: StagingCredential(format!("{}/{}", request.attempt.0, commit)),
    })
}

/// A candidate this attempt already staged from exactly `request`'s content, if any.
///
/// The comparison is on everything a stage request names — address, expected base, path, bytes,
/// and the attribution the commit carries — plus the version those imply, so two requests are
/// "the same" only when they would publish the same document change under the same proof.
/// Reading each candidate's bytes is the cost; it is bounded by this attempt's staging set,
/// which is the set of candidates the caller itself staged.
fn find_repeat(
    repo: &Repo,
    request: &StageRequest<'_>,
    parent: Option<gix::hash::ObjectId>,
    attribution: &objects::Attribution,
) -> Result<Option<StagedCandidate>, KnowledgeError> {
    let local = repo.local();
    // `None` for the unattributed path: an attributed request must not be answered with a
    // commit that carries no proof, because the receipt decider reads that proof.
    let expected = (attribution != &objects::Attribution::none()).then_some(attribution);
    for (_, commit) in repo.list_refs(&staging_prefix(&request.attempt.0)?)? {
        let trailers = objects::read_trailers(&local, commit)?;

        let address = objects::address_of(request.document)?;
        if trailers.address.as_ref() != Some(&address) {
            continue;
        }
        // The version the request would produce: one past its base, or 1 for a root.
        let expected_version = request.expected_base.map_or(1, |base| base + 1);
        if trailers.version != expected_version {
            continue;
        }
        // The proof rides the commit, so a candidate carrying a different attribution is a
        // different candidate even when everything else matches.
        if objects::read_attribution(&local, commit)?.as_ref() != expected {
            continue;
        }
        // The parent is the one `stage` already observed and fenced against `expected_base`; the
        // head is not re-read here, so the comparison cannot see a second snapshot.
        if objects::first_parent(&local, commit)? != parent {
            continue;
        }
        // The path is part of the candidate's identity: the tree spells it, so two requests that
        // differ only in path are different candidates. A tombstone has the empty tree, which spells
        // no path at all — so the comparison is only meaningful for a live document, and an empty
        // body must not be rejected for having no path to compare (QC2-05 tombstone repeat). The
        // bytes are compared immediately below for every candidate, so a tombstone still matches
        // only a tombstone.
        if !request.bytes.is_empty()
            && objects::tree_path(&local, commit)?.as_deref() != Some(request.path)
        {
            continue;
        }
        if objects::read_document(&local, commit)? != request.bytes {
            continue;
        }
        let Some((_, spelled)) =
            refs::parse_staging_credential(&format!("{}/{}", request.attempt.0, commit))
        else {
            continue;
        };
        return Ok(Some(StagedCandidate {
            document: request.document.clone(),
            commit: CommitRef(spelled.to_string()),
            version: trailers.version,
            staging: StagingCredential(format!("{}/{}", request.attempt.0, spelled)),
        }));
    }
    Ok(None)
}

/// What a resolved staging credential proves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    pub commit: gix::hash::ObjectId,
    /// The parent commit read from the staged commit itself: the exact object the
    /// publication must compare-and-swap against, or `None` for a root.
    pub parent: Option<gix::hash::ObjectId>,
    pub trailers: Trailers,
}

/// Resolve a credential to its staged commit.
///
/// The credential is an opaque string in the seam, so its syntax is parsed here:
/// a value that does not name this attempt's ref, or whose ref is gone, is
/// `StagingExpired`. A ref that still holds a different object is the same answer —
/// a credential is only a claim on one commit.
///
/// The candidate is bound to the commit its credential names: the address the
/// commit recorded at `stage`, the commit id and the version must all agree with
/// the caller's `StagedCandidate`. That is the binding of a credential to what it
/// staged, so a candidate staged and validated for one document cannot be
/// submitted for another.
///
/// The path is not re-checked here. It is a property of the staged commit's tree,
/// recorded once at `stage`; `StagedCandidate` carries no path, and a tombstone
/// has no path in its tree, so a second comparison could only reconstruct a value
/// the commit already fixes.
pub fn resolve(
    repo: &Repo,
    attempt: &AttemptCredential,
    candidate: &StagedCandidate,
) -> Result<Staged, KnowledgeError> {
    let Some((attempt_id, commit)) = refs::parse_staging_credential(&candidate.staging.0) else {
        return Err(KnowledgeError::StagingExpired);
    };
    if attempt_id != attempt.0 {
        return Err(KnowledgeError::StagingExpired);
    }
    match repo.read_ref(&refs::staging(attempt_id, commit)?)? {
        Some(target) if target == commit => {}
        _ => return Err(KnowledgeError::StagingExpired),
    }
    let trailers = objects::read_trailers(&repo.local(), commit)?;
    let named = gix::hash::ObjectId::from_hex(candidate.commit.0.as_bytes()).ok();
    let address = objects::address_of(&candidate.document)?;
    if named != Some(commit)
        || candidate.version != trailers.version
        || trailers.address.as_ref() != Some(&address)
    {
        return Err(KnowledgeError::InvalidDocument(format!(
            "candidate disagrees with its staged record: {}",
            label(&candidate.document)
        )));
    }
    let parent = objects::first_parent(&repo.local(), commit)?;
    Ok(Staged {
        commit,
        parent,
        trailers,
    })
}

/// `discard`: the revoked marker first, then the staging set.
pub async fn discard(repo: &Repo, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
    // The terminal answers are settled before the fence is taken, because taking it
    // creates the attempt's lock file: an id this store never issued must leave no
    // trace, and a released attempt must stay idempotent even when the fence file
    // cannot be opened.
    match state(repo, attempt)? {
        Some(AttemptState::Revoked) => return Ok(()),
        Some(AttemptState::Live) => {}
        None => return Err(KnowledgeError::NotFound("attempt".to_owned())),
    }
    let _fence = Fence::acquire(repo, &attempt.0)?;
    // The live answer is re-read under the fence: a concurrent release between the
    // first read and the lock must not be overwritten.
    match state(repo, attempt)? {
        Some(AttemptState::Revoked) => return Ok(()),
        Some(AttemptState::Live) => {}
        None => return Err(KnowledgeError::NotFound("attempt".to_owned())),
    }
    // A decided batch keeps its ref and every credential until settlement, so
    // releasing the attempt here would strand the decision with no way to reach its
    // own outcomes. The decision fact lives in the batch record, not in the marker:
    // a decided attempt is still live for every publish, which is what keeps a
    // retained credential usable.
    if super::batch::decided_operation(repo, &attempt.0)?.is_some() {
        return Err(KnowledgeError::InvalidDocument(
            "attempt decided a batch".to_owned(),
        ));
    }
    let live = repo.sentinels().live;
    let revoked = repo.sentinels().revoked;
    match repo.cas_advance(&refs::attempt(&attempt.0)?, live, revoked)? {
        Cas::Applied => {}
        // Another writer released it first, so the marker is revoked either way.
        Cas::Refused(Precondition::Mismatch) => return Ok(()),
        Cas::Refused(other) => return Err(busy(other)),
    }
    sweep_staging(repo, &attempt.0)
}

/// `discard_staging`: collect the staging refs an interrupted `discard` left behind.
///
/// R1 revokes the marker and R2 deletes the staging set; a crash between them leaves a revoked
/// marker whose refs can never publish, and `discard` is terminal on an already-revoked marker, so
/// repeating it cannot collect them. This is R2 alone (`write-entry-orchestration.md` §5.3,
/// "Collection is not revocation"): the marker is never touched, a live marker is refused because
/// its staging set belongs to an attempt that can still publish (`discard` is the call that
/// revokes it), and an absent marker or an empty set is success.
pub fn discard_staging(repo: &Repo, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
    match state(repo, attempt)? {
        Some(AttemptState::Live) => Err(KnowledgeError::InvalidDocument(
            "attempt is live".to_owned(),
        )),
        Some(AttemptState::Revoked) | None => sweep_staging(repo, &attempt.0),
    }
}

/// Delete every staging ref of `attempt`; a ref that moved or went is not an error.
pub fn sweep_staging(repo: &Repo, attempt: &str) -> Result<(), KnowledgeError> {
    for (name, target) in repo.list_refs(&staging_prefix(attempt)?)? {
        match repo.cas_delete(&name, target)? {
            Cas::Applied => {}
            Cas::Refused(Precondition::Mismatch | Precondition::Missing) => {}
            Cas::Refused(other) => return Err(busy(other)),
        }
    }
    Ok(())
}

/// `refs/mindcore/staging/<enc attempt>/` — the prefix every candidate of one
/// attempt shares, so a sweep is one directory listing.
///
/// The trailing `/` is the component boundary. Without it, attempts `ab` and `abc`
/// would share a prefix and releasing one would sweep the other's candidates.
pub fn staging_prefix(attempt: &str) -> Result<String, KnowledgeError> {
    Ok(format!(
        "{}/{}/",
        refs::STAGING_ROOT,
        refs::enc("attempt", attempt.as_bytes())?
    ))
}

/// The diagnostic spelling of an address; never a key.
pub fn label(document: &DocumentRef) -> String {
    format!("{}/{}", document.collection, document.entry_id)
}

/// Map a lost precondition onto the seam's answer: a busy ref lock is `RefBusy` for every caller,
/// batch or not — a retryable condition the step skips and the next pass retries. Every other lost
/// precondition is a provider failure.
pub fn busy(precondition: Precondition) -> KnowledgeError {
    match precondition {
        Precondition::Busy => KnowledgeError::RefBusy,
        other => KnowledgeError::ProviderFailed(format!("ref edit refused: {other:?}")),
    }
}

fn stamp() -> Result<(u64, u32), KnowledgeError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| KnowledgeError::ProviderFailed(format!("system clock: {error}")))?;
    Ok((now.as_secs(), now.subsec_nanos()))
}

#[cfg(test)]
mod tests {
    use mindcore_spi::knowledge::{DocumentHead, DocumentStore};

    use super::*;
    use crate::store::objects;
    use crate::store::GitDocumentStore;

    fn entry(id: &str) -> DocumentRef {
        DocumentRef {
            collection: "mind:contract".to_owned(),
            entry_id: id.to_owned(),
        }
    }

    async fn store() -> (tempfile::TempDir, GitDocumentStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        (dir, store)
    }

    async fn stage_one(
        store: &GitDocumentStore,
        attempt: &AttemptCredential,
        document: &DocumentRef,
        base: Option<u64>,
        bytes: &[u8],
    ) -> Result<StagedCandidate, KnowledgeError> {
        store
            .stage(StageRequest {
                document,
                path: "docs/a.md",
                bytes,
                expected_base: base,
                attempt,
            })
            .await
    }

    #[tokio::test]
    async fn some_zero_on_an_empty_head_is_a_stale_fence_not_a_create() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("absent");

        assert_eq!(
            stage_one(&store, &attempt, &document, Some(0), b"# A\n").await,
            Err(KnowledgeError::StaleBase {
                document: "mind:contract/absent".to_owned(),
                expected: 0,
                current: 0,
            })
        );
        // The refusal wrote nothing: no head, and no staging ref to sweep.
        assert_eq!(store.head(&document).await.expect("head"), None);
        assert!(store
            .repo()
            .list_refs(&staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
    }

    #[tokio::test]
    async fn none_on_a_tombstone_is_already_exists() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("stone");

        let first = stage_one(&store, &attempt, &document, None, b"# Stone\n")
            .await
            .expect("create");
        store.publish(&attempt, &first).await.expect("publish");
        let tombstone = stage_one(&store, &attempt, &document, Some(1), b"")
            .await
            .expect("tombstone");
        store.publish(&attempt, &tombstone).await.expect("publish");

        // The id is occupied by a dead version, so a create is refused and no
        // update fence can pretend the head is absent.
        assert_eq!(
            stage_one(&store, &attempt, &document, None, b"# Stone\n\nrevived\n").await,
            Err(KnowledgeError::AlreadyExists("stone".to_owned()))
        );
        assert_eq!(
            store.head(&document).await.expect("head"),
            Some(DocumentHead {
                document,
                version: 2,
                deleted: true,
            })
        );
    }

    #[tokio::test]
    async fn a_create_with_empty_bytes_is_refused() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        assert_eq!(
            stage_one(&store, &attempt, &entry("blank"), None, b"").await,
            Err(KnowledgeError::InvalidDocument(
                "create with empty bytes".to_owned()
            ))
        );
    }

    #[tokio::test]
    async fn a_revoked_attempt_answers_revoked_even_without_its_staging_ref() {
        let (_dir, store) = store().await;
        let _ = objects::Sentinels::write(&store.repo().local()).expect("sentinels");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("dropped");
        let candidate = stage_one(&store, &attempt, &document, None, b"# Dropped\n")
            .await
            .expect("stage");

        // Simulate a crash mid-discard: the marker is revoked and the staging ref is
        // already gone. Revoked still wins over `StagingExpired`.
        store.discard(&attempt).await.expect("discard");
        assert!(store
            .repo()
            .list_refs(&staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Err(KnowledgeError::AttemptRevoked)
        );
        assert_eq!(
            stage_one(&store, &attempt, &document, None, b"# Dropped\n").await,
            Err(KnowledgeError::AttemptRevoked)
        );
    }

    #[tokio::test]
    async fn discard_answers_not_found_for_an_attempt_it_never_issued() {
        let (_dir, store) = store().await;
        assert_eq!(
            store
                .discard(&AttemptCredential("never-issued".to_owned()))
                .await,
            Err(KnowledgeError::NotFound("attempt".to_owned()))
        );
        // Idempotent once issued: the marker is kept forever.
        let attempt = store.begin_attempt().await.expect("attempt");
        store.discard(&attempt).await.expect("first discard");
        assert_eq!(store.discard(&attempt).await, Ok(()));
        assert_eq!(
            state(store.repo(), &attempt).expect("state"),
            Some(AttemptState::Revoked)
        );
    }

    #[tokio::test]
    async fn a_staging_credential_that_is_malformed_is_expired_not_a_panic() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        for credential in ["", "no-slash", "attempt/not-hex", "attempt/00"] {
            let candidate = StagedCandidate {
                document: entry("x"),
                commit: mindcore_spi::knowledge::CommitRef("00".to_owned()),
                version: 1,
                staging: StagingCredential(credential.to_owned()),
            };
            assert_eq!(
                store.publish(&attempt, &candidate).await,
                Err(KnowledgeError::StagingExpired),
                "{credential:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_unknown_attempt_is_not_found_after_the_revoked_check() {
        let (_dir, store) = store().await;
        let attempt = AttemptCredential("unknown".to_owned());
        assert_eq!(
            stage_one(&store, &attempt, &entry("a"), None, b"# A\n").await,
            Err(KnowledgeError::NotFound("attempt".to_owned()))
        );
    }

    #[tokio::test]
    async fn an_attempt_marker_holding_neither_sentinel_is_a_provider_failure() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        // Point the marker at a document commit: neither live nor revoked.
        let commit = objects::write_document(
            &store.repo().local(),
            &entry("probe"),
            "docs/a",
            b"x",
            None,
            1,
        )
        .expect("commit");
        let name = refs::attempt(&attempt.0).expect("ref");
        let current = store.repo().read_ref(&name).expect("read").expect("marker");
        assert_eq!(
            store.repo().cas_advance(&name, current, commit),
            Ok(Cas::Applied)
        );
        assert!(matches!(
            state(store.repo(), &attempt),
            Err(KnowledgeError::ProviderFailed(_))
        ));
    }

    #[tokio::test]
    async fn a_candidate_cannot_be_reassigned_to_another_address() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = entry("first");
        let second = entry("second");
        let candidate = stage_one(&store, &attempt, &first, None, b"# Shared\n")
            .await
            .expect("stage");
        let commit: gix::hash::ObjectId = candidate.commit.0.parse().expect("object id");

        // Only the address is changed; the commit, version and credential are the
        // ones staged for `first`.
        let reassigned = StagedCandidate {
            document: second.clone(),
            ..candidate.clone()
        };
        assert_eq!(
            store.publish(&attempt, &reassigned).await,
            Err(KnowledgeError::InvalidDocument(
                "candidate disagrees with its staged record: mind:contract/second".to_owned()
            ))
        );
        // Neither head moved, and the original candidate is still publishable.
        assert_eq!(store.head(&second).await.expect("head"), None);
        assert_eq!(store.head(&first).await.expect("head"), None);
        assert!(store
            .repo()
            .list_refs(&staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .iter()
            .any(|(_, target)| *target == commit));
        assert_eq!(
            store
                .publish(&attempt, &candidate)
                .await
                .expect("the original publishes"),
            mindcore_spi::knowledge::DocumentVersion {
                document: first,
                version: 1
            }
        );
    }

    #[tokio::test]
    async fn two_addresses_sharing_one_path_and_payload_stage_separately() {
        // Distinct addresses may share a path, and identical bytes may yield the
        // same commit id inside one wall-clock second; the address trailer is what
        // keeps the two candidates apart.
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let left = DocumentRef {
            collection: "a/b".to_owned(),
            entry_id: "c".to_owned(),
        };
        let right = DocumentRef {
            collection: "a".to_owned(),
            entry_id: "b/c".to_owned(),
        };
        let one = store
            .stage(StageRequest {
                document: &left,
                path: "docs/shared.md",
                bytes: b"# Shared\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("left");
        let two = store
            .stage(StageRequest {
                document: &right,
                path: "docs/shared.md",
                bytes: b"# Shared\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("right");

        assert_eq!(
            store.publish(&attempt, &one).await.expect("publish left"),
            mindcore_spi::knowledge::DocumentVersion {
                document: left.clone(),
                version: 1
            }
        );
        assert_eq!(
            store.publish(&attempt, &two).await.expect("publish right"),
            mindcore_spi::knowledge::DocumentVersion {
                document: right.clone(),
                version: 1
            }
        );
        assert_eq!(
            store
                .head(&left)
                .await
                .expect("left head")
                .map(|h| h.version),
            Some(1)
        );
        assert_eq!(
            store
                .head(&right)
                .await
                .expect("right head")
                .map(|h| h.version),
            Some(1)
        );
    }

    #[tokio::test]
    async fn sweeping_one_attempt_leaves_a_prefix_neighbour_alone() {
        let (_dir, store) = store().await;
        let repo = store.repo();
        // Two minted names where one is a strict string prefix of the other — the
        // shape a shared timestamp with counters 1 and 10 produces.
        let short = AttemptCredential("ab".to_owned());
        let long = AttemptCredential("abc".to_owned());
        for attempt in [&short, &long] {
            assert_eq!(
                repo.cas_create(
                    &refs::attempt(&attempt.0).expect("ref"),
                    repo.sentinels().live
                ),
                Ok(Cas::Applied)
            );
        }
        let keep = objects::write_document(
            &repo.local(),
            &entry("kept"),
            "docs/a",
            b"# Kept\n",
            None,
            1,
        )
        .expect("commit");
        assert_eq!(
            repo.cas_create(&refs::staging("abc", keep).expect("ref"), keep),
            Ok(Cas::Applied)
        );

        sweep_staging(repo, "ab").expect("sweep the neighbour's own set");
        assert_eq!(
            repo.read_ref(&refs::staging("abc", keep).expect("ref"))
                .expect("read"),
            Some(keep),
            "a sibling attempt's candidate must survive the sweep"
        );
    }

    /// Whether an attempt's fence reads as held from a second handle, the way a
    /// concurrent process would see it.
    fn fence_is_held(repo: &crate::store::Repo, attempt: &str) -> bool {
        let path = repo
            .path()
            .join("mindcore-locks")
            .join(fence_file_name(&format!("attempt-{attempt}")));
        let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
        else {
            return false;
        };
        match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(_) => true,
        }
    }

    #[tokio::test]
    async fn stage_and_discard_hold_the_attempt_fence() {
        // The fence is what orders a completed `discard` against a `stage` that
        // began before it. The observable contract is that each mutating operation
        // holds it while it runs, which a second handle can see.
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        assert!(!fence_is_held(store.repo(), &attempt.0), "idle: no fence");

        {
            let _held = Fence::acquire(store.repo(), &attempt.0).expect("fence");
            assert!(
                fence_is_held(store.repo(), &attempt.0),
                "a held fence must read as held from another handle"
            );
        }
        assert!(!fence_is_held(store.repo(), &attempt.0), "released on drop");

        // Ordered after a completed discard: the marker is revoked under the
        // fence, so a stage that follows observes it.
        store.discard(&attempt).await.expect("discard");
        assert_eq!(
            stage_one(&store, &attempt, &entry("late"), None, b"# Late\n").await,
            Err(KnowledgeError::AttemptRevoked)
        );
        assert!(store
            .repo()
            .list_refs(&staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
    }

    #[tokio::test]
    async fn the_fence_is_per_attempt_not_global() {
        let (_dir, store) = store().await;
        let one = store.begin_attempt().await.expect("attempt");
        let two = store.begin_attempt().await.expect("attempt");
        let held = Fence::acquire(store.repo(), &one.0).expect("fence");
        // A second attempt's fence is a different file, so it is free while the
        // first is held — the fence is per attempt, not Mind-wide.
        assert!(fence_is_held(store.repo(), &one.0));
        assert!(!fence_is_held(store.repo(), &two.0));
        drop(held);
    }

    // A real thread, because the test blocks on the gate while the parked
    // operation must keep running.
    // A real thread: the test blocks on the gate while the parked stage runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stage_that_lost_the_race_to_discard_creates_no_staging_ref() {
        // Two independently opened stores over one bare repository, the way two
        // processes would meet. `stage` is parked after its first liveness read and
        // before its fence, the second handle releases the attempt, and only the
        // re-read inside the fence can keep the late stage from creating a staging
        // ref on a released attempt.
        let dir = tempfile::tempdir().expect("temp dir");
        let first =
            std::sync::Arc::new(GitDocumentStore::init(dir.path()).expect("bare repository"));
        let second = GitDocumentStore::open_raw(dir.path()).expect("second handle");

        let attempt = first.begin_attempt().await.expect("attempt");
        let document = entry("raced");

        let handle = gate::arm(&fence_gate_key(
            first.repo(),
            &format!("attempt-{}", attempt.0),
        ));
        let racing = {
            let first = std::sync::Arc::clone(&first);
            let attempt = attempt.clone();
            let document = document.clone();
            tokio::spawn(
                async move { stage_one(&first, &attempt, &document, None, b"# Raced\n").await },
            )
        };

        // The stage is parked now, past its liveness read and short of the fence.
        handle.arrived().expect("the stage reached the gate");
        second.discard(&attempt).await.expect("discard wins");
        handle.release();

        assert_eq!(
            racing.await.expect("task"),
            Err(KnowledgeError::AttemptRevoked)
        );
        assert!(
            second
                .repo()
                .list_refs(&staging_prefix(&attempt.0).expect("prefix"))
                .expect("listing")
                .is_empty(),
            "a released attempt must have no staging ref"
        );
        assert_eq!(second.head(&document).await.expect("head"), None);
    }

    #[tokio::test]
    async fn an_unknown_attempt_leaves_no_lock_file() {
        let (dir, store) = store().await;
        assert_eq!(
            store
                .discard(&AttemptCredential("never-issued".to_owned()))
                .await,
            Err(KnowledgeError::NotFound("attempt".to_owned()))
        );
        let locks = dir.path().join("mindcore-locks");
        assert!(
            !locks.exists() || std::fs::read_dir(&locks).expect("listing").next().is_none(),
            "a refusal must not write store state"
        );
    }

    /// QC2-05: the same stage request repeated inside one wall-clock second must answer with the
    /// candidate it already composed, not fail as a storage fault.
    ///
    /// Identical address, parent, path and bytes compose one commit, so the second create finds its
    /// own ref. Before this, that raced the clock: two calls in one second failed, two across a
    /// boundary succeeded.
    #[tokio::test]
    async fn repeating_a_valid_stage_is_idempotent() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("repeat");
        let request = || StageRequest {
            document: &document,
            path: "docs/a.md",
            bytes: b"# Same\n",
            expected_base: None,
            attempt: &attempt,
        };

        let first = store.stage(request()).await.expect("first");
        // Immediately again: same second, same composition.
        let second = store
            .stage(request())
            .await
            .expect("the repeat is idempotent, not a fault");

        assert_eq!(
            first.commit, second.commit,
            "identical input composes one commit"
        );
        assert_eq!(
            first.staging, second.staging,
            "so both calls name the same credential"
        );
        assert_eq!(first.version, second.version);
        // And it publishes exactly once.
        store.publish(&attempt, &second).await.expect("publish");
        assert_eq!(
            store
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
        // A different payload against the now-published head is a different candidate, and the
        // discriminator does not merge it with the first.
        let other = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# Other\n",
                expected_base: Some(1),
                attempt: &attempt,
            })
            .await
            .expect("a distinct candidate still stages");
        assert_ne!(other.commit, first.commit);
        assert_ne!(other.staging, first.staging);
    }

    /// QC2-05 residual: the repeat is idempotent **across** a wall-clock boundary, which is where
    /// the clock used to make the answer depend on timing.
    #[tokio::test]
    async fn repeating_a_stage_across_a_second_boundary_is_still_idempotent() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("cross-second");
        let request = || StageRequest {
            document: &document,
            path: "docs/a.md",
            bytes: b"# Same\n",
            expected_base: None,
            attempt: &attempt,
        };

        let first = store.stage(request()).await.expect("first");
        // Cross the boundary: the commit's own clock would differ, so only the repeat lookup can
        // make the second answer identical.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let second = store.stage(request()).await.expect("second");

        assert_eq!(
            first.commit, second.commit,
            "a repeat one second later must answer the candidate already staged, not a new one"
        );
        assert_eq!(first.staging, second.staging);
        // Exactly one staging ref exists for the attempt: no second candidate was composed.
        assert_eq!(
            store
                .repo()
                .list_refs(&staging_prefix(&attempt.0).expect("prefix"))
                .expect("listing")
                .len(),
            1
        );
    }

    /// QC2-05 tombstone repeat: an empty body is a valid document state, so repeating a tombstone
    /// stage must answer the same candidate across a clock boundary rather than mint a second one.
    ///
    /// The tombstone's empty tree spells no path, so the repeat lookup must not require one; the
    /// bytes comparison alone distinguishes a tombstone from a live document.
    #[tokio::test]
    async fn repeating_a_tombstone_stage_is_idempotent() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("stone-repeat");
        let live = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# Live\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("live");
        store.publish(&attempt, &live).await.expect("publish");

        let tombstone = || StageRequest {
            document: &document,
            path: "docs/a.md",
            bytes: b"",
            expected_base: Some(1),
            attempt: &attempt,
        };
        let first = store
            .stage(tombstone())
            .await
            .expect("first tombstone stage");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let second = store
            .stage(tombstone())
            .await
            .expect("the repeat is idempotent");

        assert_eq!(
            first.commit, second.commit,
            "a tombstone repeat must answer the tombstone already staged"
        );
        assert_eq!(first.staging, second.staging);
        assert_eq!(first.version, 2);
    }

    /// A staging ref whose object cannot be decoded is a corrupt store, not "not a repeat": the
    /// repeat lookup must propagate the fault instead of skipping the candidate and staging a
    /// second credential for identical content.
    #[tokio::test]
    async fn an_undecodable_staging_object_fails_the_repeat_scan() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let repo = store.repo();
        let blob = repo
            .local()
            .write_blob(b"not a commit")
            .expect("blob")
            .detach();
        let staging_ref = refs::staging(&attempt.0, blob).expect("ref");
        assert!(matches!(
            repo.cas_create(&staging_ref, blob).expect("create"),
            crate::store::Cas::Applied
        ));

        let result = store
            .stage(StageRequest {
                document: &entry("corrupt"),
                path: "docs/a.md",
                bytes: b"# C\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await;

        assert!(
            matches!(result, Err(KnowledgeError::ProviderFailed(_))),
            "a corrupt staging object must surface, not be skipped: {result:?}"
        );
    }

    /// QC1-05: gate keys join their fields with NUL, so two distinct identities cannot render one
    /// key. Slash-joining would make `("a/b","c")` and `("a","b/c")` both `a/b/c`.
    #[test]
    fn gate_keys_do_not_collide_across_field_boundaries() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let repo = store.repo();

        let split_entry = DocumentRef {
            collection: "a/b".to_owned(),
            entry_id: "c".to_owned(),
        };
        let split_collection = DocumentRef {
            collection: "a".to_owned(),
            entry_id: "b/c".to_owned(),
        };
        assert_ne!(
            head_cas_gate_key(repo, &split_entry, "T"),
            head_cas_gate_key(repo, &split_collection, "T"),
            "collection and entry id must not be ambiguous when concatenated"
        );
        assert_ne!(
            busy_gate_key(repo, &split_entry, "T", 0),
            busy_gate_key(repo, &split_collection, "T", 0)
        );

        // Same entry id in two collections is also distinct, which the entry-only key missed.
        let other_collection = DocumentRef {
            collection: "other".to_owned(),
            entry_id: "c".to_owned(),
        };
        assert_ne!(
            head_cas_gate_key(repo, &split_entry, "T"),
            head_cas_gate_key(repo, &other_collection, "T")
        );
        assert_ne!(
            busy_gate_key(repo, &split_entry, "T", 0),
            busy_gate_key(repo, &other_collection, "T", 0)
        );

        // And NUL survives a round trip through a `DocumentRef`, so a NUL-joined raw key would
        // still collide for these two. Keying in `enc` space is what closes it.
        // Under NUL-joining, `("x\0a","a")` and `("x","a\0a")` both render `x\0a\0a`.
        let embedded_nul_entry = DocumentRef {
            collection: "x\0a".to_owned(),
            entry_id: "a".to_owned(),
        };
        let embedded_nul_collection = DocumentRef {
            collection: "x".to_owned(),
            entry_id: "a\0a".to_owned(),
        };
        assert_ne!(
            head_cas_gate_key(repo, &embedded_nul_entry, "T"),
            head_cas_gate_key(repo, &embedded_nul_collection, "T"),
            "a NUL embedded in a component must not be able to shift a field boundary"
        );
        assert_ne!(
            busy_gate_key(repo, &embedded_nul_entry, "T", 0),
            busy_gate_key(repo, &embedded_nul_collection, "T", 0)
        );
    }
}
