//! The bare-Git store: one repository per tenant, no working tree, no index.
//!
//! [`Repo`] owns the repository handle, the two attempt sentinels and the single
//! write primitive every namespace uses — one ref edit with an explicit
//! precondition. No multi-ref edit is performed anywhere: git publishes refs one
//! at a time, so an all-or-none advertisement would be false.
//!
//! # Namespaces
//!
//! ```text
//! refs/mindcore/docs/<enc collection>/<enc entry_id>/head   current version commit
//! refs/mindcore/staging/<enc attempt>/<commit>              one staged candidate
//! refs/mindcore/attempts/<enc attempt>                      attempt marker, never deleted
//! refs/mindcore/batch/<enc operation id>                    decision ref, deleted at settlement
//! refs/mindcore/lineage/<enc operation id>                  retained lineage record
//! refs/mindcore/settled/<enc operation id>                  retained settlement record
//! ```
//!
//! `refs` holds the encoding and the constructors, `objects` the blob, tree
//! and commit reads and writes, `stage` the attempt and staging lifecycle,
//! `publish` the single-document compare-and-swap, `lineage` the retained
//! record, and `history` the version-chain reads. The `DocumentStore`
//! implementation lives at the bottom of this file, so one place answers what the
//! provider implements.
//!
//! # Purity
//!
//! This module tree is the crate's storage surface and the only place that reads
//! the clock or names a storage type. The compile and validate modules beside it
//! do neither, which is what keeps a compilation a function of submitted bytes
//! alone.

// The implementation modules are private: consumers need `GitDocumentStore` and its documented
// inherent methods, not writable `Repo` handles, ref edits or object helpers that would let a
// caller bypass the store's fences and state transitions. The crate's own tests and the
// contract fixture reach the provider only through this surface.
mod batch;
mod history;
mod lineage;
mod objects;
mod publish;
mod recovery;
mod refs;
mod stage;

/// The process-global object-read tally: a supported, read-only diagnostic.
///
/// [`tally`](reads::tally) answers `(document reads, commit reads, parent-link reads)` since the last
/// [`reset`](reads::reset), which zeroes all three. The three units are instrumented call sites, not
/// physical I/O or a record-kind taxonomy: one document read per `read_document` invocation,
/// whatever record the commit holds — a document version's body, a tombstone's empty tree, or a
/// retained settlement, lineage, batch or staged record (with the leaf blob and its trees loaded, or
/// none for an empty tree); one commit read per instrumented commit-object load — `read_trailers`,
/// `read_attribution`, `version_and_parent` and `attribution_and_time` — with a commit-object read
/// outside those paths, such as the read-only export view's `head`, leaving the counter untouched;
/// and one parent-link read per `first_parent` call, which is the only path that increments that
/// counter. An object read the instrumented paths do not route through is not counted.
///
/// The counters are process-global because the cost claim is asserted from an integration test binary,
/// which links this crate as an ordinary dependency, so `cfg(test)` cannot hide them from the test
/// that needs them — every store handle in the process adds to the same three statics. Nothing in a
/// running store reads them.
///
/// Diagnostic only: the counters are not an authorization check, a synchronization primitive, or an
/// input to any decision, and [`tally`](reads::tally) reports counts — never document bytes, tenant
/// identity or caller identity. Increments are relaxed while [`reset`](reads::reset) and
/// [`tally`](reads::tally) are sequential, so the tuple is exact for a single-threaded reset →
/// operate → read sequence and may include or exclude concurrent reads otherwise.
pub use objects::reads;

#[cfg(test)]
use objects::ReadTally;
pub use objects::{read_attribution, Attribution, Dependency};
// The v1 standard-id codec applies the ref byte map under its own wire bounds; both halves
// stay crate-private so no consumer can reach the ref-name encoder or its 64-byte rule.
pub(crate) use refs::{dec, encode_bytes};
pub use refs::{operation_id, operation_of, OperationId};

pub use recovery::SettledRecord;
pub use stage::AttemptState;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use gix::hash::ObjectId;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit};
use gix::refs::{FullName, Target};
use mindcore_spi::knowledge::{
    AttemptCredential, BatchOutcome, ChangeEntry, DocumentDiff, DocumentHead, DocumentRef,
    DocumentStore, DocumentVersion, KnowledgeError, LineageRecord, StageRequest, StagedCandidate,
    StoreCapabilities,
};

use objects::Sentinels;

/// Why a compare-and-swap did not apply. Each caller maps its own precondition
/// to the refusal the seam documents for it, so the primitive stays neutral.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precondition {
    /// `MustNotExist` and the ref already exists.
    Exists,
    /// `MustExistAndMatch` and the ref holds another value.
    Mismatch,
    /// `MustExistAndMatch` and the ref does not exist.
    Missing,
    /// The ref lock was not available.
    Busy,
}

/// What one ref edit did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cas {
    Applied,
    Refused(Precondition),
}

/// One bare repository and the sentinels its attempts point at.
///
/// The handle is the thread-safe form: `gix::Repository` is thread-local and
/// neither `Send` nor `Sync`, so holding one would make the store unusable behind
/// the seam's `DocumentStore: Send + Sync`. Each operation materialises a
/// thread-local view, which shares every underlying store with this one.
pub struct Repo {
    repo: gix::ThreadSafeRepository,
    sentinels: Sentinels,
    path: PathBuf,
}

impl Repo {
    /// Create the bare repository at `path`, or adopt the one already there.
    ///
    /// Idempotent: a path that is already a bare repository is opened and
    /// verified instead of re-initialised, so a restart is not a second
    /// repository.
    pub fn init(path: impl AsRef<Path>) -> Result<Self, KnowledgeError> {
        let path = path.as_ref().to_path_buf();
        // A `.git` directory is a working tree's repository; creating a bare one
        // beside it would give the tenant two sources of truth.
        if path.join(".git").is_dir() {
            return Err(KnowledgeError::ProviderFailed(format!(
                "{} is not usable as a store: it holds a working tree",
                path.display()
            )));
        }
        if !path.join("HEAD").is_file() {
            gix::init_bare(&path).map_err(provider_failed)?;
        }
        Self::open(path)
    }

    /// Open the bare repository at `path` and compute its sentinels.
    ///
    /// A repository with a working tree is refused: the store never checks out,
    /// indexes or stages anything, so adopting one would leave a second source
    /// of truth on disk.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, KnowledgeError> {
        let path = path.as_ref().to_path_buf();
        let repo = open_with_bounded_ref_locks(&path)
            .map_err(provider_failed)?
            .into_sync();
        if repo.work_dir().is_some() {
            return Err(KnowledgeError::ProviderFailed(format!(
                "{} is not usable as a store: a bare repository is required",
                path.display()
            )));
        }
        let sentinels = Sentinels::write(&repo.to_thread_local())?;
        Ok(Self {
            repo,
            sentinels,
            path,
        })
    }

    /// The repository directory this store owns.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The attempt sentinels, written by [`Repo::open`].
    pub fn sentinels(&self) -> Sentinels {
        self.sentinels
    }

    /// A thread-local view of the repository, for the object and reference reads
    /// a caller owns. It shares the underlying stores with this handle.
    pub fn local(&self) -> gix::Repository {
        self.repo.to_thread_local()
    }

    /// Create `name` at `commit`, requiring that no ref holds it.
    pub fn cas_create(&self, name: &str, commit: ObjectId) -> Result<Cas, KnowledgeError> {
        self.edit(name, PreviousValue::MustNotExist, Some(commit))
    }

    /// Point `name` at `to`, requiring that it currently holds `from`.
    pub fn cas_advance(
        &self,
        name: &str,
        from: ObjectId,
        to: ObjectId,
    ) -> Result<Cas, KnowledgeError> {
        self.edit(
            name,
            PreviousValue::MustExistAndMatch(Target::Object(from)),
            Some(to),
        )
    }

    /// Delete `name`, requiring that it currently holds `expected`.
    pub fn cas_delete(&self, name: &str, expected: ObjectId) -> Result<Cas, KnowledgeError> {
        self.edit(
            name,
            PreviousValue::MustExistAndMatch(Target::Object(expected)),
            None,
        )
    }

    /// The object id `name` holds, or `None` when no ref holds it.
    ///
    /// A symbolic ref is a value this store never writes, so it is reported as a
    /// provider failure rather than followed.
    pub fn read_ref(&self, name: &str) -> Result<Option<ObjectId>, KnowledgeError> {
        read_ref(&self.local(), name)
    }

    /// Every ref below `prefix`, in ascending ref-name order.
    ///
    /// A listing is a read: it never decides anything, and every caller that then
    /// edits one of these refs compares against the value it saw here.
    pub fn list_refs(&self, prefix: &str) -> Result<Vec<(String, ObjectId)>, KnowledgeError> {
        let local = self.local();
        let platform = local.references().map_err(provider_failed)?;
        // Scoped at the platform, so a caller that only needs one namespace walks
        // that namespace and not every head and staging ref in the repository. The
        // trailing slash is load-bearing: without it gix starts the loose walk at the
        // parent directory and still descends every sibling tree before filtering.
        let scope = gix::bstr::BStr::new(prefix);
        let mut found = Vec::new();
        for reference in platform.prefixed(scope).map_err(provider_failed)? {
            let reference = reference.map_err(provider_failed)?;
            let name = reference.name().as_bstr().to_string();
            if !name.starts_with(prefix) {
                continue;
            }
            let id = reference
                .target()
                .try_id()
                .map(|id| id.to_owned())
                .ok_or_else(|| {
                    KnowledgeError::ProviderFailed(format!(
                        "{name} is symbolic, which this store never writes"
                    ))
                })?;
            found.push((name, id));
        }
        found.sort();
        Ok(found)
    }

    /// One ref edit: at most one ref, one explicit precondition, no transaction
    /// over several refs.
    fn edit(
        &self,
        name: &str,
        expected: PreviousValue,
        new: Option<ObjectId>,
    ) -> Result<Cas, KnowledgeError> {
        let full_name = FullName::try_from(name).map_err(|err| {
            KnowledgeError::ProviderFailed(format!("invalid ref name {name}: {err}"))
        })?;
        let creating = matches!(expected, PreviousValue::MustNotExist);
        let change = match new {
            Some(new) => Change::Update {
                // A reflog is never written: these namespaces are outside
                // `refs/heads`, so git's own rules create none, and a store read
                // never consults one.
                log: LogChange::default(),
                expected: expected.clone(),
                new: Target::Object(new),
            },
            None => Change::Delete {
                expected,
                log: gix::refs::transaction::RefLog::AndReference,
            },
        };
        match self.local().edit_references_as(
            [RefEdit {
                change,
                name: full_name,
                deref: false,
            }],
            None,
        ) {
            // A `MustNotExist` write of the value already present is applied as a
            // no-op and comes back carrying the value it found, which is still a
            // create against an occupied name.
            Ok(edits) => {
                let occupied = creating
                    && edits
                        .first()
                        .is_some_and(|edit| edit.change.previous_value().is_some());
                Ok(if occupied {
                    Cas::Refused(Precondition::Exists)
                } else {
                    Cas::Applied
                })
            }
            Err(error) => match classify(&error) {
                Some(precondition) => Ok(Cas::Refused(precondition)),
                None => Err(provider_failed(error)),
            },
        }
    }
}

/// Read the precondition a failed ref edit reports, or `None` when the failure is
/// not a lost precondition.
fn classify(error: &gix::Error) -> Option<Precondition> {
    use gix::refs::file::transaction::prepare::{MustNotExist, ReferenceOutOfDate};

    if error.is_retryable() {
        // The ref lock is held elsewhere; nothing about the value was learned.
        return Some(Precondition::Busy);
    }
    if error.downcast_any_ref::<MustNotExist>().is_some() {
        return Some(Precondition::Exists);
    }
    if error.downcast_any_ref::<ReferenceOutOfDate>().is_some() {
        return Some(Precondition::Mismatch);
    }
    if storage_fault(error) {
        // A native I/O error anywhere in the tree — a lock file whose path
        // vanished, a directory replaced by a file — is a storage fault, not proof
        // that the compared ref was absent. `gix-error` gives `io::ErrorKind::
        // NotFound` the not-found classification too, so reporting `Missing` on
        // the classification alone would let the next layer answer a stale base or
        // an expired credential for a disk failure.
        return None;
    }
    // The explicit miss of a must-exist-and-match is raised by `gix-ref` as a
    // not-found *message*, and its concrete `MustExist` type is not nameable from
    // outside that crate, so the classification is the only handle on it.
    error.is_not_found().then_some(Precondition::Missing)
}

/// True when the error tree holds a native I/O error.
fn storage_fault(error: &gix::Error) -> bool {
    error
        .iter_errors()
        .any(|source| source.downcast_ref::<std::io::Error>().is_some())
}

/// Open the repository with an explicit ref-lock timeout in force.
///
/// `gix`'s defaults are a 100 ms backoff for loose refs and 1000 ms for packed refs, and a negative
/// configuration value means "wait forever". Inheriting them would make the store's three-attempt
/// budget a fiction: a single CAS could sit in gix longer than the whole retry policy, and
/// `set_config_overrides` applies only to this handle — it never writes the repository's config.
fn open_with_bounded_ref_locks(path: &Path) -> Result<gix::Repository, gix::Error> {
    // 250 ms: long enough to ride out a real concurrent edit, short enough that three attempts
    // still finish inside a second. Both lock kinds are set, since either can be the one a ref
    // edit takes, and an override here is a per-handle option — the repository's own config is
    // never written.
    gix::open_opts(
        path,
        // `Options::default()`, not `isolated()`: the repository's own config must still load
        // (it is how `core.bare` is known); the overrides are layered on top for this handle only.
        gix::open::Options::default()
            .config_overrides(["core.filesRefLockTimeout=250", "core.packedRefsTimeout=250"]),
    )
}

fn provider_failed(error: gix::Error) -> KnowledgeError {
    KnowledgeError::ProviderFailed(error.to_string())
}

/// The object id `name` holds in `repo`, or `None` when no ref holds it.
///
/// A symbolic ref is a value this store never writes, so it is reported as a provider failure
/// rather than followed. Both [`Repo`] and [`ReadOnlyStore`] read through this one body.
fn read_ref(repo: &gix::Repository, name: &str) -> Result<Option<ObjectId>, KnowledgeError> {
    let Some(reference) = repo.try_find_reference(name).map_err(provider_failed)? else {
        return Ok(None);
    };
    reference
        .target()
        .try_id()
        .map(|id| Some(id.to_owned()))
        .ok_or_else(|| {
            KnowledgeError::ProviderFailed(format!(
                "{name} is symbolic, which this store never writes"
            ))
        })
}

// ---------------------------------------------------------------------------
// the provider
// ---------------------------------------------------------------------------

/// `GitDocumentStore`: the bare-Git provider behind the frozen `DocumentStore`.
///
/// The trait impl is a table of delegations to the sibling modules — `history`
/// for the reads, `stage` for the attempt and staging lifecycle, `publish` for
/// the single-document compare-and-swap, `lineage` for the retained record.
/// Adding the provider here rather than in a sixth file keeps one place that
/// answers "what does this store implement".
///
/// `atomic_multi_publish` is false: git publishes refs one at a time, so a crash
/// between two head compare-and-awps leaves a mix that only roll-forward closes
/// after a restart. `publish_batch` answers the seam's capability name until the
/// batch task takes it over; every other member is implemented, which is what the
/// read and write-refusal groups of the S1 contract suite exercise.
///
/// A clone is one more handle to the same repository and the same counters: every cache already
/// shares the store through an `Arc`, and a blocking job has to own its handle, not borrow one.
#[derive(Clone)]
pub struct GitDocumentStore {
    repo: Arc<Repo>,
    /// Reachability walks this store has run: diagnostic state a test reads, never a decision
    /// input. It lives on the store so the tally is per-tenant and dies with the handle, instead of
    /// one process-global map keyed by path.
    ancestry_queries: Arc<std::sync::atomic::AtomicUsize>,
    /// Document blobs this store has handed out, per document: diagnostic state a test reads to
    /// prove a path compiled nothing, never a decision input. Per handle for the same reason as the
    /// tally above. A lock is affordable here because a blob read is one object read, not a hot path.
    blob_reads: Arc<std::sync::Mutex<std::collections::BTreeMap<(String, String), usize>>>,
    /// The execution seams this handle was composed with.
    ///
    /// The async [`DocumentStore`] methods this store implements — [`DocumentStore::stage`],
    /// [`DocumentStore::publish`] and [`DocumentStore::publish_batch`] — run their body inline on
    /// the calling thread today; this value does not offload them by itself. The async composition
    /// that owns the handle runs the `*_sync` forms (`stage_attributed_sync`, `publish_sync`,
    /// `publish_batch_typed_sync`) through these seams — `git_job`/`off_caller` for a plain Git
    /// job, `fenced_job`/`off_caller_guarded` when a publication fence travels with it. Where that
    /// work runs is the worker seam's answer: the default `HostServices::single_threaded()` worker
    /// runs it inline on the awaiting caller, and only a host that injects a worker-backed
    /// `Blocking` implementation moves it to another thread. A clone keeps the same value.
    services: mindcore_spi::HostServices,
    /// The host's drain registry, when this store was opened by a mutating host.
    mutating_work: Option<Arc<dyn mindcore_spi::MutatingWorkRegistry>>,
    /// This tenant's writer exclusion: no connection, no runtime, shared by every clone.
    writer: Arc<WriterGate>,
}

/// The per-tenant writer exclusion one publication holds from its fence through SQL cleanup.
///
/// It is connection-free and runtime-free on purpose: the publication fence is a pooled
/// transaction that must return its connection before cleanup starts, so a competitor cannot be
/// kept out by the fence itself. The gate acquires it before the fence and holds it, through the
/// intent's recovery path, until the release's last SQL statement, so a competing writer waits for
/// the whole unwind. Every public async mutation takes it inside
/// [`GitDocumentStore::excluded`] for that one job — those paths serialize per operation instead
/// of across a publication — and the synchronous bodies belong to jobs that already hold it.
pub struct WriterExclusion {
    gate: Arc<WriterGate>,
}

impl Drop for WriterExclusion {
    fn drop(&mut self) {
        self.gate.release();
    }
}

/// One waiter for a tenant's writer exclusion.
pub struct WriterWait {
    gate: Arc<WriterGate>,
}

impl Future for WriterWait {
    type Output = WriterExclusion;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.gate.state.lock().expect("the writer gate");
        if state.held {
            if !state
                .waiters
                .iter()
                .any(|waker| waker.will_wake(cx.waker()))
            {
                state.waiters.push(cx.waker().clone());
            }
            return std::task::Poll::Pending;
        }
        state.held = true;
        std::task::Poll::Ready(WriterExclusion {
            gate: Arc::clone(&self.gate),
        })
    }
}

#[derive(Default)]
struct WriterGate {
    state: std::sync::Mutex<WriterGateState>,
}

#[derive(Default)]
struct WriterGateState {
    held: bool,
    waiters: Vec<std::task::Waker>,
}

impl WriterGate {
    fn acquire(self: &Arc<Self>) -> WriterWait {
        WriterWait {
            gate: Arc::clone(self),
        }
    }

    fn release(&self) {
        let mut state = self.state.lock().expect("the writer gate");
        state.held = false;
        for waker in state.waiters.drain(..) {
            waker.wake();
        }
    }
}

/// A document's head commit and the write attribution that commit carries.
///
/// The two are read from one ref snapshot: the receipt decider treats the commit as proof that a
/// request published the target only when the attribution names that request and principal
/// (`write-entry-orchestration.md` §2.2 row 5).
pub struct HeadAttribution {
    pub head: DocumentHead,
    pub commit: String,
    pub attribution: Option<Attribution>,
}

/// One minted attempt whose ownership has not been transferred to an intent.
///
/// Dropping it hands the uninstalled credential's revocation to the host's executor without
/// blocking or submitting to the `Blocking` queue; a confirmed installation disarms it. A caller
/// that settles as soon as it returns uses [`Self::revoke`] instead, so the guards are released
/// before the settlement rather than by a detached job it would wait on.
pub struct PendingAttempt {
    store: GitDocumentStore,
    credential: Option<AttemptCredential>,
    /// The tenant exclusion and drain registration the mint job held; they travel with the attempt
    /// until it is installed or revoked, so no window leaves a mutating job unregistered.
    ownership: Option<StoreOwnership>,
}

impl PendingAttempt {
    /// The credential, while this guard still owns it.
    pub fn credential(&self) -> &AttemptCredential {
        self.credential
            .as_ref()
            .expect("the attempt is installed exactly once")
    }

    /// Confirmed installation: ownership moves to the intent's recovery path.
    ///
    /// The guards come back with the credential so the caller can keep them through the publication
    /// it is about to make; dropping them here would release the exclusion before the fence.
    #[must_use]
    pub fn install(mut self) -> (AttemptCredential, StoreOwnership) {
        let credential = self
            .credential
            .take()
            .expect("the attempt is installed exactly once");
        let ownership = self
            .ownership
            .take()
            .expect("a live attempt holds its cleanup ownership");
        (credential, ownership)
    }

    /// Revoke the uninstalled attempt here, before the guards go.
    ///
    /// This is the synchronous body for a caller that will settle immediately: unlike [`Drop`], it
    /// holds the exclusion until the marker is rewritten and releases it before returning, so a
    /// settlement that follows takes it without waiting on the host's executor. A blocking job
    /// calls it; it is Git work, never the awaiting task's.
    pub fn revoke(mut self) -> Result<(), KnowledgeError> {
        let credential = self
            .credential
            .take()
            .expect("the attempt is installed exactly once");
        let ownership = self.ownership.take();
        let answer = self.store.discard_sync(&credential);
        // The guards outlive the revocation and go before the caller's next statement.
        drop(ownership);
        answer
    }
}

impl Drop for PendingAttempt {
    fn drop(&mut self) {
        let Some(credential) = self.credential.take() else {
            return;
        };
        let store = self.store.clone();
        let ownership = self.ownership.take();
        self.store
            .services()
            .completion()
            .abandon(Box::new(move || {
                // The guards outlive the revocation: a drain cannot empty, and a competing writer
                // cannot enter, while this attempt's marker is still being revoked.
                let _ownership = ownership;
                let _ = store.discard_sync(&credential);
            }));
    }
}

/// The guards one mutating job holds from its first Git mutation to its last SQL statement.
///
/// The tenant's writer exclusion is the ordering primitive; the drain registration keeps the host
/// from releasing its store lock while a mutating job is still running. Both travel into the
/// surviving job, so a cancelled caller cannot drop them out from under it.
#[allow(dead_code)] // a holder: its fields exist to stay alive, not to be read
pub struct StoreOwnership {
    pub registration: Option<mindcore_spi::WorkerRegistration>,
    pub exclusion: WriterExclusion,
}

/// One attempt's typed state, without exposing the repository or its refs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptObservation {
    /// The credential's opaque id, exactly as the store issued it.
    pub attempt_id: String,
    /// Whether the attempt is still live or was revoked.
    pub state: AttemptState,
}

impl GitDocumentStore {
    /// Open the bare repository at `path` and run recovery.
    ///
    /// Recovery is what makes a crash transparent rather than something the caller has to know
    /// about: every interrupted settlement completes, every decided batch rolls forward, and every
    /// released attempt's staging set is swept. It is idempotent, and costs two listings when
    /// nothing is pending.
    ///
    /// **Recovery is best-effort, and success here does not mean the store is fully settled.** What
    /// happens depends on **where** a lock is held, not on whether its holder is alive — a lock left
    /// by a killed process behaves exactly like one held by a live writer, because the store cannot
    /// tell them apart without risking corruption:
    ///
    /// - **A lock on a head ref, when that head still has to move.** The compare-and-swap cannot
    ///   proceed, so the target stays `RefBusy`; the pass leaves the batch decided and returns.
    ///   **`open` succeeds and the batch stays unsettled.** The operation is retried on the next
    ///   settlement pass; `settle_pending` **lists it only once it has settled**, so a busy target
    ///   does not appear in that pass's result — the batch remains decided and is picked up again
    ///   later. A head that *already points at the candidate* needs no write, so a lock on it changes
    ///   nothing and the target settles — the lock matters only where a swap is required.
    /// - **A lock on a cleanup ref** — a staging, attempt or decision ref. The pass cannot complete
    ///   steps 3–5 and surfaces a bounded `ProviderFailed`; **`open` fails** until the lock clears.
    ///
    /// Both are the same for a dead holder and a live one, so neither is a transient to retry
    /// blindly: clearing a lock whose owner may still be alive is the corruption `git` itself
    /// refuses to risk, and a lock that outlives every wait is an **operator's** decision. The
    /// attempt fence has no such limit — it is an OS file lock, released by the kernel on process
    /// exit — so it never strands.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, KnowledgeError> {
        let store = Self::open_raw(path)?;
        recovery::recover(store.repo())?;
        Ok(store)
    }

    /// Create the bare repository at `path`, or adopt the one already there, and run recovery.
    ///
    /// Adoption does not imply cleanliness: a store a previous process interrupted carries the
    /// same pending decisions and leftover refs as one `open` observes, so `init` replays them
    /// the same way (idempotent, see [`GitDocumentStore::open`]).
    pub fn init(path: impl AsRef<Path>) -> Result<Self, KnowledgeError> {
        let store = Self {
            repo: Arc::new(Repo::init(path)?),
            ancestry_queries: Arc::default(),
            writer: Arc::default(),
            blob_reads: Arc::default(),
            services: mindcore_spi::HostServices::single_threaded(),
            mutating_work: None,
        };
        recovery::recover(store.repo())?;
        Ok(store)
    }

    /// Open without replay, for a test or diagnostic that must observe the on-disk state
    /// the previous process left.
    ///
    /// [`GitDocumentStore::open`] runs recovery; this is the constructor that does not.
    /// A production caller wants `open`.
    ///
    /// This is the escape hatch, not the interface: it is `pub(crate)` so no consumer can open a
    /// handle that skips recovery, and the crate's own tests reach it directly. A production
    /// caller wants [`GitDocumentStore::open`], which recovers.
    pub(crate) fn open_raw(path: impl AsRef<Path>) -> Result<Self, KnowledgeError> {
        Ok(Self {
            repo: Arc::new(Repo::open(path)?),
            ancestry_queries: Arc::default(),
            writer: Arc::default(),
            blob_reads: Arc::default(),
            services: mindcore_spi::HostServices::single_threaded(),
            mutating_work: None,
        })
    }

    /// The canonical repository root this store owns.
    ///
    /// A host uses this identity to scope its own bookkeeping (for example, a test-only drain or
    /// park registry); it exposes no Git handle and cannot mutate the repository.
    pub fn repository_path(&self) -> &Path {
        self.repo.path()
    }

    /// The repository handle this store owns.
    ///
    /// `pub(crate)`: the raw handle exposes `cas_*` and object helpers that bypass the store's
    /// fences and state transitions, so it stays inside the crate. Consumers use the documented
    /// methods on this type.
    pub(crate) fn repo(&self) -> &Repo {
        &self.repo
    }

    /// Compose the execution seams this handle runs its Git jobs through.
    ///
    /// It installs the value; it does not change where the async [`DocumentStore`] methods run.
    /// The async composition that owns the handle is what submits the `*_sync` forms through these
    /// seams (`git_job`/`off_caller`, or `fenced_job`/`off_caller_guarded` for a fenced
    /// publication). Whether that leaves the awaiting caller is the worker seam's decision: the
    /// default `HostServices::single_threaded()` worker runs inline on the caller, and only an
    /// injected worker-backed `Blocking` runs it elsewhere.
    #[must_use]
    pub fn with_host_services(mut self, services: mindcore_spi::HostServices) -> Self {
        self.services = services;
        self
    }

    /// The worker seam this handle was composed with.
    pub fn services(&self) -> &mindcore_spi::HostServices {
        &self.services
    }

    /// Install the host's drain registry for detached mutating workers.
    #[must_use]
    pub fn with_mutating_work_registry(
        mut self,
        registry: Arc<dyn mindcore_spi::MutatingWorkRegistry>,
    ) -> Self {
        self.mutating_work = Some(registry);
        self
    }

    /// The host's drain registry, when this store belongs to a mutating host.
    pub fn mutating_work_registry(&self) -> Option<&Arc<dyn mindcore_spi::MutatingWorkRegistry>> {
        self.mutating_work.as_ref()
    }

    /// Wait for this tenant's writer exclusion.
    ///
    /// The guard holds no connection and no runtime. The gate takes it **before** its pooled fence
    /// and its worker keeps it until the release's last SQL statement, so a competing writer waits
    /// for the whole unwind rather than for the rollback that frees the connection. The seam's
    /// single-operation mutations take it through [`Self::excluded`] instead.
    pub fn acquire_writer_exclusion(&self) -> WriterWait {
        self.writer.acquire()
    }

    /// Run one synchronous store body on the host's worker.
    ///
    /// The seam's own answer is the body's; a worker that did not finish is the provider failure
    /// that names it, never a silent inline retry on the awaiting thread.
    async fn offloaded<U: Send + 'static>(
        &self,
        job: impl FnOnce(&GitDocumentStore) -> Result<U, KnowledgeError> + Send + 'static,
    ) -> Result<U, KnowledgeError> {
        let owned = self.clone();
        match mindcore_spi::off_caller(self.services(), move || job(&owned)).await {
            Ok(answer) => answer,
            // A job that did not finish keeps its cause: the seam's message and its retry class
            // travel to the consumer boundary instead of a flattened provider failure.
            Err(mindcore_spi::SpiError::Settlement(reject)) => {
                Err(KnowledgeError::HostBlockingFailed {
                    message: reject.message,
                    details: reject.details.unwrap_or_default(),
                })
            }
            Err(error) => Err(KnowledgeError::ProviderFailed(error.to_string())),
        }
    }

    /// Run one mutating store body on the host's worker with the tenant's writer exclusion held.
    ///
    /// This is the seam every public async mutation enters through: a mint, stage, publish or
    /// discard is serialized against every other writer of the tenant for its own duration, so the
    /// gate's ownership-carrying path — which calls the `_sync` bodies with the guards already in
    /// hand — is the only one that can hold it longer than one job.
    async fn excluded<U: Send + 'static>(
        &self,
        job: impl FnOnce(&GitDocumentStore) -> Result<U, KnowledgeError> + Send + 'static,
    ) -> Result<U, KnowledgeError> {
        let exclusion = self.acquire_writer_exclusion().await;
        self.offloaded(move |store| {
            let _exclusion = exclusion;
            job(store)
        })
        .await
    }

    /// The synchronous body behind [`DocumentStore::begin_attempt`], for a blocking job.
    pub fn begin_attempt_sync(&self) -> Result<AttemptCredential, KnowledgeError> {
        stage::begin_attempt(&self.repo)
    }

    /// Every attempt this store has issued, with its live/revoked state.
    pub fn attempt_states(&self) -> Result<Vec<AttemptObservation>, KnowledgeError> {
        let prefix = format!("{}/attempts/", refs::ROOT);
        let mut observations = Vec::new();
        for (name, _) in self.repo.list_refs(&prefix)? {
            let encoded = name.strip_prefix(&prefix).ok_or_else(|| {
                KnowledgeError::ProviderFailed(format!("unexpected attempt ref {name}"))
            })?;
            let attempt_id = String::from_utf8(refs::dec(encoded)).map_err(|_| {
                KnowledgeError::ProviderFailed(format!(
                    "attempt ref {name} does not name a utf-8 id"
                ))
            })?;
            let state = stage::state(&self.repo, &AttemptCredential(attempt_id.clone()))?
                .ok_or_else(|| {
                    KnowledgeError::ProviderFailed(format!("attempt ref {name} has no state"))
                })?;
            observations.push(AttemptObservation { attempt_id, state });
        }
        observations.sort_by(|left, right| left.attempt_id.cmp(&right.attempt_id));
        Ok(observations)
    }

    /// Create an attempt on the host's worker and keep revocation ownership until installation.
    ///
    /// The returned [`PendingAttempt`] revokes the uninstalled credential nonblockingly when it is
    /// dropped — a ready-but-unconsumed mint result or a cancellation during the install await.
    /// Only a confirmed installation transfers ownership to the intent's recovery path.
    pub async fn begin_attempt_owned(
        &self,
    ) -> Result<Result<PendingAttempt, KnowledgeError>, mindcore_spi::SpiError> {
        // The mint is a mutating job: the tenant exclusion and the drain registration are taken
        // first and travel into it, so a revocation this window needs is never unregistered and a
        // competing writer cannot publish under an attempt that is still being minted or revoked.
        // The seam's own mint takes the same exclusion through `excluded`, for its one job.
        let exclusion = self.acquire_writer_exclusion().await;
        let registration = self
            .mutating_work_registry()
            .map(|registry| registry.register());
        let owned = self.clone();
        mindcore_spi::off_caller_owned(self.services(), move |cancelled| {
            let ownership = StoreOwnership {
                registration,
                exclusion,
            };
            match owned.begin_attempt_sync() {
                Ok(credential) => {
                    if cancelled.is_cancelled() {
                        // The caller is gone: revoke here, with the guards still held, and answer
                        // the worker's own handoff of nothing so no guard fires a second revocation.
                        let _ownership = ownership;
                        let _ = owned.discard_sync(&credential);
                        Ok(PendingAttempt {
                            store: owned,
                            credential: None,
                            ownership: None,
                        })
                    } else {
                        Ok(PendingAttempt {
                            store: owned,
                            credential: Some(credential),
                            ownership: Some(ownership),
                        })
                    }
                }
                Err(error) => Err(error),
            }
        })
        .await
    }

    /// The synchronous body behind [`DocumentStore::head`], for a blocking job.
    pub fn head_sync(
        &self,
        document: &DocumentRef,
    ) -> Result<Option<DocumentHead>, KnowledgeError> {
        history::head(&self.repo, document)
    }

    /// The synchronous body behind [`DocumentStore::blob`], for a blocking job.
    pub fn blob_sync(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        let bytes = history::blob(&self.repo, version)?;
        *self
            .blob_reads
            .lock()
            .expect("the blob tally")
            .entry((
                version.document.collection.clone(),
                version.document.entry_id.clone(),
            ))
            .or_insert(0) += 1;
        Ok(bytes)
    }

    /// The synchronous body behind [`DocumentStore::changes`], for a blocking job.
    pub fn changes_sync(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        history::changes(&self.repo, document)
    }

    /// The synchronous body behind [`DocumentStore::discard`], for a blocking job.
    pub fn discard_sync(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        stage::discard(&self.repo, attempt)
    }

    /// The synchronous body behind [`DocumentStore::publish`], for a blocking job.
    pub fn publish_sync(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        publish::publish(&self.repo, attempt, candidate)
    }

    /// Stage with the host-attested attribution the candidate commit carries.
    ///
    /// The frozen seam carries no attribution channel, so the gate holds this concrete
    /// provider and the six scalars plus the declared dependencies reach the commit as
    /// trailers. [`DocumentStore::stage`] is the same operation with [`Attribution::none`],
    /// which composes no `Write-*` line.
    pub async fn stage_attributed(
        &self,
        request: StageRequest<'_>,
        attribution: &Attribution,
    ) -> Result<StagedCandidate, KnowledgeError> {
        // The stage is finite Git work that owns every byte it writes, so it runs on the host's
        // worker: an awaiting task never runs it inline. The `_sync` twin stays the body for gate
        // and cleanup jobs that already own the worker, and never resubmits.
        let document = request.document.clone();
        let path = request.path.to_owned();
        let bytes = request.bytes.to_vec();
        let expected_base = request.expected_base;
        let attempt = request.attempt.clone();
        let attribution = attribution.clone();
        self.excluded(move |store| {
            store.stage_attributed_sync(
                StageRequest {
                    document: &document,
                    path: &path,
                    bytes: &bytes,
                    expected_base,
                    attempt: &attempt,
                },
                &attribution,
            )
        })
        .await
    }

    /// [`Self::stage_attributed`]'s synchronous body: a blocking job calls this directly.
    pub fn stage_attributed_sync(
        &self,
        request: StageRequest<'_>,
        attribution: &Attribution,
    ) -> Result<StagedCandidate, KnowledgeError> {
        stage::stage(&self.repo, request, attribution)
    }

    /// Publish a decided batch under a shape-carrying operation id.
    ///
    /// The frozen seam's operation argument is a string and therefore always bare; a
    /// principal-qualified operation reaches the store only here, the way
    /// [`stage_attributed`](Self::stage_attributed) carries the attribution the seam omits. The
    /// caller composes the value from admission state (`store::operation_id`).
    pub async fn publish_batch_typed(
        &self,
        operation: &OperationId,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        // One compare-and-swap per target, all owned by the job: the async adapter never moves a
        // head on the caller's thread. The `_sync` twin is the body for jobs that already own it.
        let operation = operation.clone();
        let attempt = attempt.clone();
        let candidates = candidates.to_vec();
        let lineage = lineage.cloned();
        self.excluded(move |store| {
            store.publish_batch_typed_sync(
                &operation,
                &attempt,
                &candidates,
                lineage.as_ref(),
                require_atomic,
            )
        })
        .await
    }

    /// [`Self::publish_batch_typed`]'s synchronous body: a blocking job calls this directly.
    pub fn publish_batch_typed_sync(
        &self,
        operation: &OperationId,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        batch::publish_batch_typed(
            &self.repo,
            operation,
            attempt,
            candidates,
            lineage,
            require_atomic,
        )
    }

    /// Settle every decided batch that has no settled record, in ascending ref order.
    /// Returns the operations this pass settled; a busy target leaves its batch decided.
    pub fn settle_pending(&self) -> Result<Vec<OperationId>, KnowledgeError> {
        recovery::settle_pending(self.repo())
    }

    /// The operation ids that own a `batch/<op>` ref and no `settled/<op>` record.
    ///
    /// This is the decided-but-unsettled set: `settle_pending` answers what one pass
    /// finished, and this answers what is still waiting, in the listing's encoded ref-name order
    /// (ascending, but by the encoded operation segment rather than by operation id).
    ///
    /// The decision refs are listed first and each matching settled ref is then point-read, as
    /// settlement itself reads them. Settlement writes its durable record before it deletes the
    /// decision ref, so a decision seen here whose record already exists has an outcome and is
    /// not pending; a decision whose record appears after this read was genuinely pending when
    /// it was answered. The reverse order — snapshot the settled archive, then list decisions —
    /// could report a batch that settled between the two listings.
    pub fn pending_batches(&self) -> Result<Vec<OperationId>, KnowledgeError> {
        let repo = self.repo();
        let operations = operation_ids(repo, "batch")?;
        // A test can park here — after the listing, before the outcome reads. This is the exact
        // window in which a settlement writes its durable record while its decision ref still
        // exists, so a snapshot taken before the listing could report the batch as pending.
        #[cfg(test)]
        stage::gate::wait(&format!(
            "pending-batches:{:?}",
            operations.iter().map(OperationId::key).collect::<Vec<_>>()
        ));
        let mut pending = Vec::new();
        for operation in operations {
            if repo.read_ref(&refs::settled_of(&operation)?)?.is_none() {
                pending.push(operation);
            }
        }
        Ok(pending)
    }

    /// The collections a decided operation's record targets, or `None` when it holds no decision.
    ///
    /// A pre-upgrade batch keeps its decision under a principal-wide id; another Mind may reuse
    /// that id, so the legacy alias is followed only when the decision's own record names the
    /// asking Mind's collection.
    pub fn batch_collections(
        &self,
        operation: &OperationId,
    ) -> Result<Option<Vec<String>>, KnowledgeError> {
        let name = refs::batch_of(operation)?;
        let Some(commit) = self.repo().read_ref(&name)? else {
            return Ok(None);
        };
        let record = batch::read_record(self.repo(), commit)?;
        let mut collections: Vec<String> = record
            .targets
            .into_iter()
            .map(|target| target.collection)
            .collect();
        collections.sort();
        collections.dedup();
        Ok(Some(collections))
    }

    /// Whether `operation_id` holds a decision ref.
    ///
    /// The raw ref read, beside [`pending_batches`](Self::pending_batches)'s decided-and-unsettled
    /// answer: the receipt decider reads this first and the settled record second, the opposite of
    /// settlement's write order, so a batch settling between the two reads is never missed.
    pub fn has_batch(&self, operation: &OperationId) -> Result<bool, KnowledgeError> {
        Ok(self.repo.read_ref(&refs::batch_of(operation)?)?.is_some())
    }

    /// Whether `candidate` is `head` or an ancestor of it: the publication witness's proof (§2.2
    /// row 5).
    ///
    /// Reachability is a graph query with no depth bound, so a superseded publication stays
    /// provable however deep the document's history has grown.
    pub fn reaches(&self, candidate: &str, head: &str) -> Result<bool, KnowledgeError> {
        let candidate = hex_commit(candidate)?;
        let head = hex_commit(head)?;
        self.ancestry_queries
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        history::reaches(self.repo(), candidate, head)
    }

    /// The newest commit below `document`'s head carrying this request's and principal's
    /// attribution, at or after `since_seconds`, within `depth` commits of the head.
    ///
    /// Positive evidence only: a match proves the publication, a miss proves nothing. The receipt
    /// decider uses it as the fallback when no witness was recorded, and never as a reason to answer
    /// `unknown`.
    pub fn attributed_ancestor(
        &self,
        document: &DocumentRef,
        request_id: &str,
        principal_id: &str,
        since_seconds: i64,
        depth: usize,
    ) -> Result<Option<(u64, String)>, KnowledgeError> {
        history::attributed_ancestor(
            self.repo(),
            document,
            request_id,
            principal_id,
            since_seconds,
            depth,
        )
    }

    /// The version a witness commit's trailers name.
    pub fn witness_version(&self, commit: &str) -> Result<u64, KnowledgeError> {
        history::version_of(self.repo(), hex_commit(commit)?)
    }

    /// The reachability queries this store handle has dispatched: a supported, read-only diagnostic.
    ///
    /// One count per [`reaches`](Self::reaches) query that gets past both commit-ID parses, taken
    /// before the walk and regardless of its answer or how many parent steps it takes: a malformed ID
    /// returns an error and counts nothing, and equal, valid IDs count one query that walks no
    /// further. The tally is this handle's own relaxed atomic — another store's queries never appear
    /// here — and dies with the handle.
    ///
    /// Diagnostic only: it is not an authorization check, a synchronization primitive, or an input
    /// to any decision, and it reports a count — never document bytes, tenant identity or caller
    /// identity. The increment and the reset are relaxed operations on that atomic, so the number is
    /// exact for a single-threaded reset → operate → read sequence and may include or exclude a
    /// concurrent query otherwise.
    pub fn ancestry_queries(&self) -> usize {
        self.ancestry_queries
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Zero [`ancestry_queries`](Self::ancestry_queries): a measurement starting point, not a
    /// happens-before edge.
    ///
    /// The reset is deliberately relaxed, so it neither waits for an in-flight query nor orders any
    /// other operation, and no caller may use it as a decision input or as an authorization check.
    pub fn reset_ancestry_queries(&self) {
        self.ancestry_queries
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// The document blobs this store handle has delivered for `document`: a supported, read-only
    /// diagnostic.
    ///
    /// Counts successful [`blob`](DocumentStore::blob) deliveries per document —
    /// `(collection, entry_id)` — since the last [`reset_blob_reads`](Self::reset_blob_reads). Zero
    /// means only that no delivery for that key was counted in the window: a read that reaches the
    /// repository by another route, such as [`diff`](DocumentStore::diff) reading both endpoint
    /// bodies, is not tallied, so zero is not proof that the document was never compiled or re-read.
    /// A caller that knows its path goes through the seam's `blob` can use it as narrower evidence
    /// for that path, not as a store-wide read meter. Only this handle's deliveries are tallied; the
    /// tally dies with the handle.
    ///
    /// Diagnostic only: it is not an authorization check, a synchronization primitive, or an input
    /// to any decision, and it reports a count per document key — never the bytes themselves, tenant
    /// identity or caller identity. The map is lock-protected but a delivery tallies after its bytes
    /// are read, so the count is exact for a single-threaded reset → operate → read sequence and may
    /// include or exclude an in-flight delivery otherwise.
    pub fn blob_reads_for(&self, document: &DocumentRef) -> usize {
        self.blob_reads
            .lock()
            .expect("the blob tally")
            .get(&(document.collection.clone(), document.entry_id.clone()))
            .copied()
            .unwrap_or(0)
    }

    /// Clear the blob tally: every document's count returns to zero, a measurement starting point
    /// rather than an ordering edge.
    ///
    /// A delivery already in flight may tally after the clear, which is why the count is only
    /// exact for a single-threaded reset → operate → read sequence. Like the counts it clears, the
    /// reset is a diagnostic and never an authorization check or decision input.
    pub fn reset_blob_reads(&self) {
        self.blob_reads.lock().expect("the blob tally").clear();
    }

    /// Every head in one collection: one ref listing plus one commit read per head, with no
    /// blob read and no chain walk.
    pub fn heads(&self, collection: &str) -> Result<Vec<DocumentHead>, KnowledgeError> {
        history::heads(self.repo(), collection)
    }

    /// Every collection holding at least one head ref, in collection order: one ref listing and no
    /// commit read, so a rebuild can name the collections whose heads it replays.
    pub fn collections(&self) -> Result<Vec<String>, KnowledgeError> {
        history::collections(self.repo())
    }

    /// The retained settlement record for `operation_id`, or `None` while undecided.
    pub fn settled_outcome(
        &self,
        operation: &OperationId,
    ) -> Result<Option<recovery::SettledRecord>, KnowledgeError> {
        recovery::settled_outcome(self.repo(), operation)
    }

    /// The ref name a lineage record for `operation` lives at.
    ///
    /// A bare and a qualified operation encode to one and two ref segments respectively, so a caller
    /// that enumerates the namespace gets the name and never has to spell the id itself.
    pub fn lineage_ref(&self, operation: &OperationId) -> Result<String, KnowledgeError> {
        refs::lineage_of(operation)
    }

    /// Whether the lineage record at `lineage_ref` belongs to a settled operation.
    ///
    /// The operation's shape comes from the **ref name's segment count**, never from a decoded string
    /// (`refs::operation_of`): a typed batch retains its record under a two-segment qualified ref, and
    /// rebuilding a bare id from the record's `operation_id` would name a different, unsettled
    /// operation — or no operation at all. This inherent method is the concrete provider's, beside
    /// the `019` D9 precedent: the frozen seam is not revised for it.
    pub fn settled_for_ref(&self, lineage_ref: &str) -> Result<bool, KnowledgeError> {
        let Some(operation) = refs::operation_of(lineage_ref, "lineage") else {
            return Err(KnowledgeError::InvalidDocument(format!(
                "{lineage_ref} is not a lineage record ref"
            )));
        };
        Ok(recovery::settled_outcome(self.repo(), &operation)?.is_some())
    }

    /// Every retained lineage record, each with the ref name the enumeration found it at.
    ///
    /// The discovery path compass D20 fixes: the namespace listing, never a commit trailer. The ref
    /// name travels with the record because the bare/qualified shape is the ref's segment count and
    /// the record's string cannot recover it — a caller that rebuilt an id from the record drops a
    /// qualified operation's declarations silently.
    pub fn retained_lineage(&self) -> Result<Vec<(String, LineageRecord)>, KnowledgeError> {
        lineage::retained(self.repo())
    }

    /// `document`'s head commit and the attribution it carries; `None` when no head exists.
    ///
    /// One ref read, then the commit's trailers and its `Write-*` lines. A commit composed without
    /// attribution answers `attribution: None`, which is not proof of any request.
    pub fn head_attribution(
        &self,
        document: &DocumentRef,
    ) -> Result<Option<HeadAttribution>, KnowledgeError> {
        let Some(commit) = self.repo.read_ref(&refs::document_head(document)?)? else {
            return Ok(None);
        };
        let local = self.repo.local();
        let trailers = objects::read_trailers(&local, commit)?;
        let attribution = objects::read_attribution(&local, commit)?;
        Ok(Some(HeadAttribution {
            head: DocumentHead {
                document: document.clone(),
                version: trailers.version,
                deleted: trailers.deleted,
            },
            commit: commit.to_string(),
            attribution,
        }))
    }

    /// What `attempt`'s marker reads; `None` when this store never issued that attempt.
    pub fn attempt_state(
        &self,
        attempt: &str,
    ) -> Result<Option<stage::AttemptState>, KnowledgeError> {
        stage::state(&self.repo, &AttemptCredential(attempt.to_owned()))
    }

    /// Collect the staging refs an interrupted `discard` left behind (R2 alone).
    ///
    /// The release order's R1 revokes the marker and R2 deletes the staging set; a crash between
    /// them leaves a revoked marker with refs that can never publish, and [`Self::discard`] is
    /// terminal on a revoked marker, so repeating it cannot collect them. This method never touches
    /// the marker: an absent marker or an empty set is success, and a live marker is refused with
    /// `InvalidDocument` because its set belongs to an attempt that can still publish.
    pub fn discard_staging(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        stage::discard_staging(&self.repo, attempt)
    }
}

/// One commit id from its canonical lowercase hex spelling.
fn hex_commit(value: &str) -> Result<gix::hash::ObjectId, KnowledgeError> {
    gix::hash::ObjectId::from_hex(value.as_bytes()).map_err(|_| {
        KnowledgeError::ProviderFailed(format!("a witness names a malformed commit id: {value}"))
    })
}

/// The decoded operation ids of one retained namespace, in ascending ref order.
///
/// An operation id is the ref's last component, encoded like every other component; the
/// batch reader decodes it the same way, so the two agree on the spelling.
fn operation_ids(repo: &Repo, namespace: &str) -> Result<Vec<OperationId>, KnowledgeError> {
    let mut ids = Vec::new();
    for (name, _) in repo.list_refs(&format!("{}/{namespace}/", refs::ROOT))? {
        if let Some(operation) = refs::operation_of(&name, namespace) {
            ids.push(operation);
        }
    }
    Ok(ids)
}

#[async_trait]
impl DocumentStore for GitDocumentStore {
    fn capabilities(&self) -> StoreCapabilities {
        batch::capabilities()
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        self.excluded(|store| store.begin_attempt_sync()).await
    }

    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
        let document = document.clone();
        self.offloaded(move |store| store.head_sync(&document))
            .await
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        let version = version.clone();
        self.offloaded(move |store| store.blob_sync(&version)).await
    }

    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        // The public async write runs on the host's worker too: the request is copied into an
        // owned job, because a blocking job cannot borrow the caller's stack.
        let document = request.document.clone();
        let path = request.path.to_owned();
        let bytes = request.bytes.to_vec();
        let expected_base = request.expected_base;
        let attempt = request.attempt.clone();
        self.excluded(move |store| {
            stage::stage(
                &store.repo,
                StageRequest {
                    document: &document,
                    path: &path,
                    bytes: &bytes,
                    expected_base,
                    attempt: &attempt,
                },
                &Attribution::none(),
            )
        })
        .await
    }

    async fn publish(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        let attempt = attempt.clone();
        let candidate = candidate.clone();
        self.excluded(move |store| store.publish_sync(&attempt, &candidate))
            .await
    }

    async fn publish_batch(
        &self,
        operation_id: &str,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        // The seam carries the operation as a string, and a string is always a bare id (§2.5,
        // "Strings are bare; only typed values are qualified"). `batch::publish_batch` converts it
        // after the attempt check; a qualified operation reaches the store through
        // `publish_batch_typed`.
        let operation_id = operation_id.to_owned();
        let attempt = attempt.clone();
        let candidates = candidates.to_vec();
        let lineage = lineage.cloned();
        self.excluded(move |store| {
            batch::publish_batch(
                &store.repo,
                &operation_id,
                &attempt,
                &candidates,
                lineage.as_ref(),
                require_atomic,
            )
        })
        .await
    }

    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        let attempt = attempt.clone();
        self.excluded(move |store| store.discard_sync(&attempt))
            .await
    }

    async fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
        let operation_id = operation_id.to_owned();
        self.offloaded(move |store| lineage::read(&store.repo, &operation_id))
            .await
    }

    async fn write_lineage(&self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        let record = record.clone();
        self.offloaded(move |store| lineage::write(&store.repo, &record))
            .await
    }

    async fn changes(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        let document = document.clone();
        self.offloaded(move |store| store.changes_sync(&document))
            .await
    }

    async fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        let from = from.clone();
        let to = to.clone();
        self.offloaded(move |store| history::log(&store.repo, &from, &to))
            .await
    }

    async fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<DocumentDiff, KnowledgeError> {
        let from = from.clone();
        let to = to.clone();
        self.offloaded(move |store| history::diff(&store.repo, &from, &to))
            .await
    }
}

// ---------------------------------------------------------------------------
// the read-only view
// ---------------------------------------------------------------------------

/// A tenant's document repository, opened for reading under the one containment policy the two
/// read-only callers — the served by-id read (`mindcore-spoke`) and the operator's export — share.
///
/// `repository` is the configured leaf and `directory` the tenant directory that leaf belongs to.
/// The leaf's own existence is judged without following a link: an absent leaf has never held a
/// head, which is a real answer and not a refusal. Everything else is a refusal, and nothing here
/// creates, recovers or writes: a link of any kind, a dangling link, a link loop, a permission, a
/// repository that resolves outside the tenant directory (another tenant's store), and a leaf that
/// is not a directory (a gitfile, which gix would follow) are all refused. A contained leaf is
/// opened by [`ReadOnlyStore::open_read_only`], whose own checks (`common_dir` inside the leaf, no
/// alternates) then decide whether it is a standalone bare repository.
///
/// **A repository leaf is never a link.** The writing side resolves the leaf once, at startup, and
/// keeps that repository for the process's life; a leaf that is a link can be re-pointed under a
/// running server, and each boundary that re-resolves it would then name a different repository.
/// One lifecycle closes that: the configured leaf is a directory in the tenant, all
/// three boundaries refuse a link with the same words, and a re-point is refused by both reads
/// rather than read from two stores.
pub fn open_contained(
    repository: &Path,
    directory: &Path,
) -> Result<Option<ReadOnlyStore>, KnowledgeError> {
    match std::fs::symlink_metadata(repository) {
        Ok(existing) if existing.is_symlink() => {
            return Err(KnowledgeError::ProviderFailed(format!(
                "{} is a link; a repository leaf is never followed",
                repository.display()
            )))
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(KnowledgeError::ProviderFailed(format!(
                "{} cannot be judged: {error}",
                repository.display()
            )))
        }
    }
    std::fs::metadata(repository).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("{} is not usable: {error}", repository.display()))
    })?;
    let resolved = std::fs::canonicalize(repository).map_err(|error| {
        KnowledgeError::ProviderFailed(format!(
            "{} cannot be resolved: {error}",
            repository.display()
        ))
    })?;
    if !resolved.starts_with(directory) {
        return Err(KnowledgeError::ProviderFailed(format!(
            "{} resolves outside the tenant directory",
            repository.display()
        )));
    }
    if !resolved.is_dir() {
        return Err(KnowledgeError::ProviderFailed(format!(
            "{} is not a directory",
            repository.display()
        )));
    }
    ReadOnlyStore::open_read_only(&resolved).map(Some)
}

/// A read-only view of a bare repository: refs and immutable objects, nothing written.
///
/// The export's open (tenant-authority.md §5.1). It is deliberately **not** a
/// [`GitDocumentStore`]: the old `open_read_only` handed a writable handle a read-only name, and
/// this type closes that door for good — it has no `DocumentStore` impl and no mutating method,
/// so it cannot stage, publish or settle. Its open takes no store lock, runs no recovery and
/// writes no sentinel, so an export is safe beside a serving daemon.
pub struct ReadOnlyStore {
    repo: gix::ThreadSafeRepository,
    path: PathBuf,
    /// The object reads this view performed, counted for the view alone.
    #[cfg(test)]
    tally: Arc<ReadTally>,
}

/// One version as an export reads it.
#[derive(Debug, PartialEq, Eq)]
pub struct ExportedVersion {
    pub version: u64,
    /// The version commit's id, which is the content address: a manifest names no separate blob
    /// digest.
    pub commit: String,
    pub deleted: bool,
    /// The blob's exact bytes.
    pub bytes: Vec<u8>,
    /// The `Write-*` trailers of the version commit; `None` for the trait-`stage` path, which
    /// composes none.
    pub attribution: Option<Attribution>,
}

impl ReadOnlyStore {
    /// Open the bare repository at `path` for reading and refuse anything else.
    ///
    /// The path is opened **as it is**: no `.git` probing and no upward discovery. A caller has
    /// already judged the directory it names, so the repository that opens must be exactly that
    /// directory — a `gitfile` hidden inside it, or a link, cannot redirect the open to a
    /// repository that never passed the caller's checks. A working tree is refused, the bounded
    /// ref-lock timeouts stay, and no object or ref is touched.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self, KnowledgeError> {
        // The view keeps the leaf's resolved form, so every comparison it makes — and
        // `path()`, which names what was opened — is on the same real directory.
        let path = std::fs::canonicalize(path.as_ref()).map_err(|_| {
            KnowledgeError::ProviderFailed(format!(
                "{} is not usable as a store: the path cannot be resolved",
                path.as_ref().display()
            ))
        })?;
        let repo = gix::open_opts(
            &path,
            gix::open::Options::default()
                .open_path_as_is(true)
                .config_overrides(["core.filesRefLockTimeout=250", "core.packedRefsTimeout=250"]),
        )
        .map_err(provider_failed)?
        .into_sync();
        if repo.work_dir().is_some() {
            return Err(KnowledgeError::ProviderFailed(format!(
                "{} is not usable as a store: a bare repository is required",
                path.display()
            )));
        }
        // The common directory is where this repository's shared state — refs,
        // objects, config — was actually resolved. A `commondir` file inside the
        // leaf redirects that resolution to another repository, and the redirected
        // repository has no working tree, so the work-tree refusal above cannot catch
        // it. The common directory must be exactly the leaf that was opened: the
        // repository read is the directory judged, not whatever a file inside it names.
        let common = std::fs::canonicalize(repo.to_thread_local().common_dir()).map_err(|_| {
            KnowledgeError::ProviderFailed(format!(
                "{} names a common directory that cannot be resolved",
                path.display()
            ))
        })?;
        if common != path {
            return Err(KnowledgeError::ProviderFailed(format!(
                "{} redirects to the common directory {}",
                path.display(),
                common.display()
            )));
        }
        // The object database must be this leaf's own: an alternate link would let
        // a local ref name a commit that is only present in a foreign store. The
        // open refuses one it starts with; `Self::head` refuses again at every read
        // that depends on it, for a file planted while the view is open.
        objects::refuse_alternates(&repo.to_thread_local())?;
        Ok(Self {
            repo,
            path,
            #[cfg(test)]
            tally: Arc::new(ReadTally::new()),
        })
    }

    /// The repository directory this view reads.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The object reads this view performed: `(documents, trailers)` since it opened.
    ///
    /// Counted for this view alone — a second view, or the writable store, can never add to it —
    /// so a caller (or a test) can assert what one view read without holding a lock.
    #[cfg(test)]
    fn tally(&self) -> (usize, usize) {
        self.tally.tally()
    }

    /// The document's head as one read: its commit, bytes and attribution together.
    ///
    /// One ref read and one commit read, and `None` when no head exists. The three answers are
    /// deliberately not separable: a caller that serves these bytes while proving a different
    /// commit's attribution would be serving a document it cannot explain, so the version, the
    /// blob and the `Write-*` trailers come from the same commit id here. The read
    /// also passes the alternates check, because its commit load carries it: a file
    /// planted while the view was open is caught by this read's own load.
    ///
    /// Opening runs no recovery and writes no sentinel (`Self::open_read_only`), so a reader of an
    /// id the store may never have written pays only these two reads.
    pub fn head(&self, document: &DocumentRef) -> Result<Option<ExportedVersion>, KnowledgeError> {
        // The alternates file is re-examined at this read, because this is the read that depends
        // on it: a file planted while the view was open is caught here, not served through the
        // view's earlier verdict.
        let local = self.repo.to_thread_local();
        let Some(commit) = read_ref(&local, &refs::document_head(document)?)? else {
            return Ok(None);
        };
        // One object read answers the trailers, the blob and the attribution: the three are the
        // same commit's by construction, not by two more reads agreeing in time. (In a production
        // build the answer is uncounted; the per-view tally exists for the count test.)
        #[cfg(test)]
        let (trailers, bytes, attribution) = objects::read_head(&local, commit, &self.tally)?;
        #[cfg(not(test))]
        let (trailers, bytes, attribution) = objects::read_head(&local, commit)?;
        Ok(Some(ExportedVersion {
            version: trailers.version,
            commit: commit.to_string(),
            deleted: trailers.deleted,
            bytes,
            attribution,
        }))
    }

    /// One version of `document`, resolved against one head snapshot.
    ///
    /// The first-parent walk [`history::version_at_local`] serves, minus its `NotFound`: a head that
    /// does not exist and a version outside the chain both answer `None`, and an export names
    /// both "no version".
    pub fn version(
        &self,
        document: &DocumentRef,
        version: u64,
    ) -> Result<Option<ExportedVersion>, KnowledgeError> {
        let head = read_ref(
            &self.repo.to_thread_local(),
            &refs::document_head(document)?,
        )?;
        let local = self.repo.to_thread_local();
        let mut cursor = head;
        while let Some(commit) = cursor {
            let (trailers, parent) = objects::version_and_parent(&local, commit)?;
            if trailers.version == version {
                let bytes = objects::read_document(&local, commit)?;
                let attribution = objects::read_attribution(&local, commit)?;
                return Ok(Some(ExportedVersion {
                    version,
                    commit: commit.to_string(),
                    deleted: trailers.deleted,
                    bytes,
                    attribution,
                }));
            }
            // Versions are contiguous from 1, so the chain does not contain a higher one.
            if trailers.version < version {
                return Ok(None);
            }
            cursor = parent;
        }
        Ok(None)
    }

    /// The document's head version and tombstone flag without touching disk.
    pub fn document_head(
        &self,
        document: &DocumentRef,
    ) -> Result<Option<DocumentHead>, KnowledgeError> {
        history::head_local(&self.repo.to_thread_local(), document)
    }

    /// One version's exact document bytes without touching disk.
    pub fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        history::blob_local(&self.repo.to_thread_local(), version)
    }

    /// Every version of `document`, oldest first, without touching disk.
    pub fn changes(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        history::changes_local(&self.repo.to_thread_local(), document)
    }

    /// Versions `from..=to`, oldest first, without touching disk.
    pub fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        history::log_local(&self.repo.to_thread_local(), from, to)
    }

    /// Every `(entry_id, head_commit)` pair in `collection`, sorted ascending, without touching disk.
    pub fn head_commits(&self, collection: &str) -> Result<Vec<(String, String)>, KnowledgeError> {
        let local = self.repo.to_thread_local();
        let prefix = format!(
            "{}/docs/{}/",
            refs::ROOT,
            refs::enc("collection", collection.as_bytes())?
        );
        let platform = local.references().map_err(provider_failed)?;
        let scope = gix::bstr::BStr::new(&prefix);
        let mut heads = Vec::new();
        for reference in platform.prefixed(scope).map_err(provider_failed)? {
            let reference = reference.map_err(provider_failed)?;
            let name = reference.name().as_bstr().to_string();
            let Some(relative) = name.strip_prefix(&prefix) else {
                continue;
            };
            let Some(encoded) = relative.strip_suffix("/head") else {
                continue;
            };
            if encoded.is_empty() || encoded.contains('/') {
                continue;
            }
            let id = reference
                .target()
                .try_id()
                .map(|id| id.to_owned())
                .ok_or_else(|| {
                    KnowledgeError::ProviderFailed(format!(
                        "{name} is symbolic, which this store never writes"
                    ))
                })?;
            let entry_id = String::from_utf8_lossy(&refs::dec(encoded)).into_owned();
            heads.push((entry_id, id.to_string()));
        }
        heads.sort();
        Ok(heads)
    }

    /// The section delta between two versions of one document without touching disk.
    pub fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<DocumentDiff, KnowledgeError> {
        history::diff_local(&self.repo.to_thread_local(), from, to)
    }

    /// Reads one retained lineage record by `operation_id` without touching disk.
    pub fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
        lineage::read_local(&self.repo.to_thread_local(), operation_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::store::objects::{read_trailers, write_document};

    fn op(id: &str) -> refs::OperationId {
        refs::OperationId::bare(id).expect("operation id")
    }

    fn keys(operations: &[refs::OperationId]) -> Vec<String> {
        operations.iter().map(refs::OperationId::key).collect()
    }

    fn store() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = Repo::init(dir.path()).expect("bare repository");
        (dir, repo)
    }

    #[test]
    fn creating_a_head_publishes_a_root_commit_with_no_parent() {
        let (_dir, repo) = store();
        let path = "docs/a";
        let name = refs::document_head(&mind_contract("a")).expect("ref");
        let root = write_document(&repo.local(), &mind_contract("a"), path, b"body", None, 1)
            .expect("commit");

        assert_eq!(repo.cas_create(&name, root), Ok(Cas::Applied));
        let head = repo.read_ref(&name).expect("read").expect("head");
        assert_eq!(head, root);
        let trailers = read_trailers(&repo.local(), head).expect("trailers");
        assert_eq!(trailers.version, 1);
        assert!(!trailers.deleted);
        assert_eq!(
            objects::first_parent(&repo.local(), head).expect("parent"),
            None
        );
    }

    #[test]
    fn a_create_against_an_existing_head_is_refused() {
        let (_dir, repo) = store();
        let name = refs::document_head(&mind_contract("a")).expect("ref");
        let root = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/a",
            b"body",
            None,
            1,
        )
        .expect("root");
        assert_eq!(repo.cas_create(&name, root), Ok(Cas::Applied));

        // Different bytes, so the candidate is certainly not the id already stored
        // and the refusal must come from the typed precondition, not from gix's
        // same-value no-op path.
        let different = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/a",
            b"other bytes",
            None,
            1,
        )
        .expect("different");
        assert_ne!(different, root);
        assert_eq!(
            repo.cas_create(&name, different),
            Ok(Cas::Refused(Precondition::Exists))
        );
        // Recreation is refused even when the candidate is the very commit the
        // head holds, because the id is occupied once a head exists.
        assert_eq!(
            repo.cas_create(&name, root),
            Ok(Cas::Refused(Precondition::Exists))
        );
        assert_eq!(repo.read_ref(&name).expect("read"), Some(root));
    }

    #[test]
    fn a_tombstone_appends_and_keeps_the_head() {
        let (_dir, repo) = store();
        let name = refs::document_head(&mind_contract("a")).expect("ref");
        let root = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/a",
            b"body",
            None,
            1,
        )
        .expect("root");
        assert_eq!(repo.cas_create(&name, root), Ok(Cas::Applied));

        let tombstone = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/a",
            b"",
            Some(root),
            2,
        )
        .expect("tombstone");
        assert_eq!(repo.cas_advance(&name, root, tombstone), Ok(Cas::Applied));
        let head = repo.read_ref(&name).expect("read").expect("head");
        assert_eq!(head, tombstone);
        assert_eq!(
            read_trailers(&repo.local(), head).expect("trailers"),
            objects::Trailers {
                version: 2,
                deleted: true,
                address: Some(objects::address_of(&mind_contract("a")).expect("address"))
            }
        );
        assert_eq!(
            objects::first_parent(&repo.local(), head).expect("parent"),
            Some(root)
        );

        // A tombstone is a head, so a create still finds the id occupied.
        assert_eq!(
            repo.cas_create(&name, root),
            Ok(Cas::Refused(Precondition::Exists))
        );
    }

    #[test]
    fn a_lost_compare_and_swap_reports_the_observation() {
        let (_dir, repo) = store();
        let name = refs::document_head(&mind_contract("a")).expect("ref");
        let root = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/a",
            b"one",
            None,
            1,
        )
        .expect("root");
        let other = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/a",
            b"two",
            None,
            1,
        )
        .expect("other");
        assert_eq!(repo.cas_create(&name, root), Ok(Cas::Applied));

        assert_eq!(
            repo.cas_advance(&name, other, other),
            Ok(Cas::Refused(Precondition::Mismatch))
        );
        assert_eq!(
            repo.cas_advance(
                &refs::document_head(&mind_contract("absent")).expect("ref"),
                root,
                other
            ),
            Ok(Cas::Refused(Precondition::Missing))
        );
        assert_eq!(
            repo.cas_delete(&name, other),
            Ok(Cas::Refused(Precondition::Mismatch))
        );
        assert_eq!(repo.cas_delete(&name, root), Ok(Cas::Applied));
        assert_eq!(repo.read_ref(&name).expect("read"), None);
    }

    #[test]
    fn case_variant_documents_hold_independent_heads() {
        // On a case-insensitive volume the two names must still be two refs. This
        // asserts the observable outcome through the store, not the spelling.
        let (_dir, repo) = store();
        let upper = refs::document_head(&mind_contract("Doc")).expect("ref");
        let lower = refs::document_head(&mind_contract("doc")).expect("ref");
        assert_ne!(upper, lower);

        let upper_commit = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/Doc",
            b"upper",
            None,
            1,
        )
        .expect("upper");
        let lower_commit = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/doc",
            b"lower",
            None,
            1,
        )
        .expect("lower");
        assert_eq!(repo.cas_create(&upper, upper_commit), Ok(Cas::Applied));
        assert_eq!(repo.cas_create(&lower, lower_commit), Ok(Cas::Applied));

        assert_eq!(repo.read_ref(&upper).expect("read"), Some(upper_commit));
        assert_eq!(repo.read_ref(&lower).expect("read"), Some(lower_commit));
        assert_eq!(
            objects::read_document(&repo.local(), upper_commit).expect("bytes"),
            b"upper"
        );
        assert_eq!(
            objects::read_document(&repo.local(), lower_commit).expect("bytes"),
            b"lower"
        );
    }

    #[test]
    fn the_cas_classifier_separates_absence_from_storage_faults() {
        // Both shapes are classified not-found by gix-error; only the second is a
        // missing ref. Presenting them to the classifier directly is what keeps the
        // two apart, because no filesystem fault is guaranteed to reproduce one.
        let vanished_lock = gix::Error::from_error(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the lock file vanished",
        ));
        assert!(
            vanished_lock.is_not_found(),
            "the fixture must carry the not-found classification"
        );
        assert_eq!(classify(&vanished_lock), None);

        let permission = gix::Error::from_error(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        ));
        assert_eq!(classify(&permission), None);

        let explicit_absence =
            gix::error::Message::from("The reference must exist with content").not_found_error();
        assert!(explicit_absence.is_not_found());
        assert_eq!(classify(&explicit_absence), Some(Precondition::Missing));
    }

    #[test]
    fn a_storage_fault_is_not_reported_as_an_absent_ref() {
        let (dir, repo) = store();
        let name = refs::document_head(&mind_contract("a")).expect("ref");
        let root = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/a",
            b"one",
            None,
            1,
        )
        .expect("root");

        // A file where the ref's parent directory belongs makes the lock write
        // fail with a native I/O error. `gix-error` classifies some of those as
        // not-found, but the compared ref is not absent, so this must not become
        // `Missing` — the caller would answer a stale base for a disk fault.
        std::fs::create_dir_all(dir.path().join("refs/mindcore/docs/mind%3Acontract"))
            .expect("dirs");
        std::fs::write(
            dir.path().join("refs/mindcore/docs/mind%3Acontract/a"),
            b"blocker",
        )
        .expect("blocker");

        assert!(matches!(
            repo.cas_create(&name, root),
            Err(KnowledgeError::ProviderFailed(_))
        ));
    }

    #[test]
    fn a_held_ref_lock_is_reported_as_busy() {
        let (dir, repo) = store();
        let name = refs::document_head(&mind_contract("a")).expect("ref");
        let root = write_document(
            &repo.local(),
            &mind_contract("a"),
            "docs/a",
            b"one",
            None,
            1,
        )
        .expect("root");
        // A stale lock file is what a concurrent writer leaves while it edits.
        let lock = dir.path().join(format!("{name}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held").expect("lock");

        assert_eq!(
            repo.cas_create(&name, root),
            Ok(Cas::Refused(Precondition::Busy))
        );
    }

    #[test]
    fn init_is_idempotent_and_the_repository_stays_bare() {
        let (dir, repo) = store();
        assert_eq!(repo.local().workdir(), None);
        let reopened = Repo::init(dir.path()).expect("reopen");
        assert_eq!(reopened.local().workdir(), None);
        assert_eq!(reopened.path(), dir.path());
    }

    #[test]
    fn a_repository_with_a_working_tree_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        gix::init(dir.path()).expect("non-bare repository");
        assert!(matches!(
            Repo::open(dir.path()),
            Err(KnowledgeError::ProviderFailed(_))
        ));
        assert!(matches!(
            Repo::init(dir.path()),
            Err(KnowledgeError::ProviderFailed(_))
        ));
    }

    #[test]
    fn writes_materialise_no_working_tree_for_the_document_path() {
        let (dir, repo) = store();
        let name = refs::document_head(&mind_contract("a")).expect("ref");
        let root = write_document(
            &repo.local(),
            &mind_contract("a"),
            "mind/docs/a",
            b"body",
            None,
            1,
        )
        .expect("commit");
        assert_eq!(repo.cas_create(&name, root), Ok(Cas::Applied));

        // The document's own path is what a checkout would create, and a bare
        // repository has neither that path nor an index beside its metadata.
        assert!(!dir.path().join("mind/docs/a").exists());
        assert!(!dir.path().join("mind").exists());
        assert!(!dir.path().join("index").exists());
        assert!(!dir.path().join(".git").exists());
        assert_eq!(repo.local().workdir(), None);
    }

    #[tokio::test]
    async fn an_attributed_candidate_publishes_and_its_head_carries_the_attribution() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("attributed");
        let attribution = Attribution {
            principal: "p_wren".to_owned(),
            session: "1733020800000000000-4".to_owned(),
            request_id: "6b0f0d1e-4a3c-4f6e-9a52-0d7f2c1b8e44".to_owned(),
            digest: "3f9a1c07d8b2e45f60a1c3d95e7b284f0a6c1d3e9b42f7a8c05d61e2b9f04a37".to_owned(),
            tool: "knowledge-port".to_owned(),
            compiler: "canonical-knowledge/2".to_owned(),
            dependencies: Vec::new(),
        };
        let candidate = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/a.md",
                    bytes: b"# A\n",
                    expected_base: None,
                    attempt: &attempt,
                },
                &attribution,
            )
            .await
            .expect("stage");

        // The staged-record binding is unchanged: `publish` compares only the document
        // version and address against the staged commit.
        assert_eq!(
            store
                .publish(&attempt, &candidate)
                .await
                .expect("publish")
                .version,
            1
        );

        let head = store
            .repo()
            .read_ref(&refs::document_head(&document).expect("ref"))
            .expect("read")
            .expect("head");
        assert_eq!(
            read_attribution(&store.repo().local(), head).expect("attribution"),
            Some(attribution)
        );
        assert_eq!(
            read_trailers(&store.repo().local(), head)
                .expect("document commit")
                .version,
            1
        );
    }

    #[tokio::test]
    async fn pending_batches_answers_a_decision_until_it_settles() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        assert!(store.pending_batches().expect("pending").is_empty());

        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("pending");
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# P\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store
            .publish_batch(
                "op-pending",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("batch");

        assert_eq!(
            keys(&store.pending_batches().expect("pending")),
            vec!["op-pending".to_owned()]
        );
        assert_eq!(
            keys(&store.settle_pending().expect("settle")),
            vec!["op-pending".to_owned()]
        );
        assert!(store.pending_batches().expect("pending").is_empty());
    }

    #[tokio::test]
    async fn a_long_principal_publishes_and_writes_lineage_under_its_operation_id() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        for (index, principal) in ["é".repeat(16), "a".repeat(refs::MAX_COMPONENT - 1)]
            .into_iter()
            .enumerate()
        {
            let operation = refs::operation_id(&principal, "req-1").expect("operation id");
            assert!(
                operation.key().len() > refs::MAX_COMPONENT,
                "the qualified id exceeds one component"
            );
            // A qualified id reaches the lineage ref only through the batch's typed operation;
            // the standalone seam is bare-only by contract.
            let lineage = LineageRecord {
                operation_id: operation.key(),
                bindings: Vec::new(),
            };
            let attempt = store.begin_attempt().await.expect("attempt");
            let document = mind_contract(&format!("long-{index}"));
            let candidate = store
                .stage(StageRequest {
                    document: &document,
                    path: "docs/a.md",
                    bytes: b"# L\n",
                    expected_base: None,
                    attempt: &attempt,
                })
                .await
                .expect("stage");
            store
                .publish_batch_typed(
                    &operation,
                    &attempt,
                    std::slice::from_ref(&candidate),
                    Some(&lineage),
                    false,
                )
                .await
                .expect("batch under a qualified id");
            assert!(
                store
                    .repo()
                    .read_ref(&refs::lineage_of(&operation).expect("ref"))
                    .expect("read")
                    .is_some(),
                "the lineage record lives under the qualified operation"
            );
            assert_eq!(
                store.settle_pending().expect("settle"),
                vec![operation.clone()]
            );
            assert!(store
                .settled_outcome(&operation)
                .expect("settled")
                .is_some());
        }
    }

    #[tokio::test]
    async fn a_bare_escaped_operation_id_is_found_and_settled_after_a_reopen() {
        let dir = tempfile::tempdir().expect("temp dir");
        let operation = "op 1";
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("escaped-op");
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# E\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store
            .publish_batch(
                operation,
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("batch");
        assert_eq!(
            keys(&store.pending_batches().expect("pending")),
            vec![operation.to_owned()],
            "the listing answers the decoded bare id"
        );
        drop(store);

        // The reopen replays the residual decision; a double-encoded id would miss both its
        // decision ref and its retained record and leave the batch pending.
        let reopened = GitDocumentStore::open(dir.path()).expect("reopen");
        assert!(
            reopened.pending_batches().expect("pending").is_empty(),
            "the reopen settled the pending batch"
        );
        assert!(reopened
            .settled_outcome(&op(operation))
            .expect("settled")
            .is_some());
    }

    /// A seam string is always a bare id (§2.5): a digest-shaped spelling addresses the
    /// one-segment decision and lineage refs, and never the qualified operation that shares the
    /// same text.
    #[tokio::test]
    async fn a_seam_operation_string_is_always_bare() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let digest = "0123456789abcdef0123456789abcdef";
        let field = format!("p/{digest}");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("seam-bare");
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# B\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");

        let lineage = LineageRecord {
            operation_id: field.clone(),
            bindings: Vec::new(),
        };
        store
            .write_lineage(&lineage)
            .await
            .expect("the bare lineage write");
        store
            .publish_batch(
                &field,
                &attempt,
                std::slice::from_ref(&candidate),
                Some(&lineage),
                false,
            )
            .await
            .expect("the seam batch");

        let bare = refs::OperationId::Bare(field.clone());
        let qualified = refs::OperationId::Qualified {
            principal: "p".to_owned(),
            request_digest: digest.to_owned(),
        };
        assert!(store
            .repo()
            .read_ref(&refs::batch_of(&bare).expect("ref"))
            .expect("read")
            .is_some());
        assert!(store
            .repo()
            .read_ref(&refs::batch_of(&qualified).expect("ref"))
            .expect("read")
            .is_none());
        assert!(store
            .repo()
            .read_ref(&refs::lineage_of(&bare).expect("ref"))
            .expect("read")
            .is_some());
        assert!(store
            .repo()
            .read_ref(&refs::lineage_of(&qualified).expect("ref"))
            .expect("read")
            .is_none());
        assert_eq!(
            store.lineage(&field).await.expect("the seam read"),
            Some(lineage)
        );
    }

    /// A decision taken through the typed method is found by the seam's bare spelling, so a late
    /// lineage write answers `AlreadyExists` and creates no second ref.
    #[tokio::test]
    async fn a_lineage_write_after_a_typed_decision_answers_already_exists() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let digest = "0123456789abcdef0123456789abcdef";
        let field = format!("p/{digest}");
        let operation = refs::OperationId::Bare(field.clone());
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("typed-bare");
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# T\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store
            .publish_batch_typed(
                &operation,
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("the typed batch");

        let late = LineageRecord {
            operation_id: field.clone(),
            bindings: Vec::new(),
        };
        assert_eq!(
            store.write_lineage(&late).await,
            Err(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                field.clone()
            ))
        );
        assert!(
            store
                .repo()
                .read_ref(&refs::lineage_of(&operation).expect("ref"))
                .expect("read")
                .is_none(),
            "the refused write created no second ref"
        );
    }

    /// The lineage seam carries bare 018 ids: a digest-shaped field is stored at its one-segment
    /// ref and read back from there, never parsed into a qualified operation.
    #[tokio::test]
    async fn a_lineage_record_is_addressed_by_its_bare_id() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let digest = "0123456789abcdef0123456789abcdef";
        let field = format!("p/{digest}");
        let record = LineageRecord {
            operation_id: field.clone(),
            bindings: Vec::new(),
        };
        store.write_lineage(&record).await.expect("the write");

        let bare = refs::lineage_of(&refs::OperationId::Bare(field.clone())).expect("bare ref");
        let qualified = refs::lineage_of(&refs::OperationId::Qualified {
            principal: "p".to_owned(),
            request_digest: digest.to_owned(),
        })
        .expect("qualified ref");
        assert!(
            store.repo().read_ref(&bare).expect("read").is_some(),
            "the record lives at its one-segment id"
        );
        assert!(
            store.repo().read_ref(&qualified).expect("read").is_none(),
            "the qualified id names another operation"
        );
        assert_eq!(
            store.lineage(&field).await.expect("the read"),
            Some(record),
            "the seam reads the bare id it wrote"
        );
    }

    /// A one-segment layout id may contain a `/` once decoded. Its shape comes from the ref's
    /// segment count, so recovery settles it instead of reading it as a qualified id.
    #[tokio::test]
    async fn a_slash_bearing_bare_operation_id_is_listed_and_settled_after_a_reopen() {
        let dir = tempfile::tempdir().expect("temp dir");
        let operation = "p/h";
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("slash-op");
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# S\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store
            .publish_batch(
                operation,
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("batch");
        assert_eq!(
            store.pending_batches().expect("pending"),
            vec![op(operation)],
            "the listing answers the one-segment shape"
        );
        drop(store);

        let reopened = GitDocumentStore::open(dir.path()).expect("reopen");
        assert!(
            reopened.pending_batches().expect("pending").is_empty(),
            "the reopen settled the slash-bearing bare decision"
        );
        assert!(reopened
            .settled_outcome(&op(operation))
            .expect("settled")
            .is_some());
    }

    /// A bare id whose text ends in 32 hex characters is not a qualified one: the one-segment ref
    /// and `p/<digest>` are two different operations, and the listing keeps them apart.
    #[tokio::test]
    async fn a_digest_shaped_bare_operation_id_does_not_resolve_to_a_qualified_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let digest = "0123456789abcdef0123456789abcdef";
        let qualified = refs::OperationId::Qualified {
            principal: "p".to_owned(),
            request_digest: digest.to_owned(),
        };
        let bare = refs::OperationId::Bare(format!("p/{digest}"));

        // Decide one real qualified batch, then keep a one-segment ref to the same decision: the
        // exact durable pair the old layout could leave behind.
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("digest-shaped");
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# D\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store
            .publish_batch_typed(
                &qualified,
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("batch");
        let decision = store
            .repo()
            .read_ref(&refs::batch_of(&qualified).expect("ref"))
            .expect("read")
            .expect("decision");
        assert_eq!(
            store
                .repo()
                .cas_create(&refs::batch_of(&bare).expect("ref"), decision),
            Ok(Cas::Applied)
        );

        let listed = store.pending_batches().expect("pending");
        assert!(
            listed.contains(&bare),
            "the one-segment decision is listed as itself: {listed:?}"
        );
        assert!(
            listed.contains(&qualified),
            "the qualified decision is unaffected: {listed:?}"
        );
        assert_ne!(
            refs::settled_of(&bare).expect("bare ref"),
            refs::settled_of(&qualified).expect("qualified ref")
        );

        // Both settle under their own ids; neither lookup reads the other's record.
        assert_eq!(store.settle_pending().expect("settle").len(), 2);
        assert!(store.settled_outcome(&bare).expect("bare record").is_some());
        assert!(store
            .settled_outcome(&qualified)
            .expect("qualified record")
            .is_some());
    }

    #[tokio::test]
    async fn pending_batches_does_not_list_a_batch_that_settled_mid_read() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store =
            std::sync::Arc::new(GitDocumentStore::init(dir.path()).expect("bare repository"));
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("settled-mid-read");
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# S\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store
            .publish_batch(
                "op-settled-mid-read",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("batch");
        assert_eq!(
            keys(&store.pending_batches().expect("pending")),
            vec!["op-settled-mid-read".to_owned()]
        );

        // Park one reader after it lists the decision, and one settlement after it writes the
        // durable outcome: the state a concurrent pass occupies is a listed decision whose
        // settled record already exists.
        let probe_gate = crate::knowledge::store::stage::gate::arm(&format!(
            "pending-batches:{:?}",
            vec!["op-settled-mid-read".to_owned()]
        ));
        let probe = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || store.pending_batches())
        };
        probe_gate
            .arrived()
            .expect("the reader listed the decision");

        let settle_gate =
            crate::knowledge::store::stage::gate::arm("settle-after-outcome:op-settled-mid-read");
        let settling = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || store.settle_pending())
        };
        settle_gate.arrived().expect("the outcome is durable");
        assert!(
            store
                .repo()
                .read_ref(&refs::batch("op-settled-mid-read").expect("ref"))
                .expect("read")
                .is_some(),
            "the decision ref is still present while cleanup is parked"
        );

        // The parked reader answers from the durable outcome, not from its earlier listing.
        probe_gate.release();
        let answered = probe.join().expect("reader").expect("pending");
        settle_gate.release();
        assert!(
            answered.is_empty(),
            "a decision with a durable outcome is not pending: {answered:?}"
        );

        assert_eq!(
            keys(&settling.join().expect("thread").expect("settle")),
            vec!["op-settled-mid-read".to_owned()]
        );
        assert!(store.pending_batches().expect("pending").is_empty());
    }

    #[tokio::test]
    async fn a_read_only_open_runs_no_recovery() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("read-only");
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/a.md",
                bytes: b"# R\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store
            .publish_batch(
                "op-read-only",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("batch");

        let read_only = GitDocumentStore::open_raw(dir.path()).expect("read-only");
        assert_eq!(
            keys(&read_only.pending_batches().expect("pending")),
            vec!["op-read-only".to_owned()]
        );
        assert_eq!(
            read_only
                .head(&document)
                .await
                .expect("head")
                .expect("head")
                .version,
            1
        );

        // The same store opened for writing settles the decision, which is the difference.
        let writing = GitDocumentStore::open(dir.path()).expect("recovering");
        assert!(writing.pending_batches().expect("pending").is_empty());
    }

    #[tokio::test]
    async fn the_read_only_view_answers_a_version_and_moves_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("read-only");
        let candidate = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/a.md",
                    bytes: b"# A\n",
                    expected_base: None,
                    attempt: &attempt,
                },
                &Attribution {
                    principal: "p_wren".to_owned(),
                    session: "session-4".to_owned(),
                    request_id: "request-4".to_owned(),
                    digest: "0".repeat(64),
                    tool: "knowledge-port".to_owned(),
                    compiler: crate::knowledge::VERSION.to_owned(),
                    dependencies: Vec::new(),
                },
            )
            .await
            .expect("stage");
        store.publish(&attempt, &candidate).await.expect("publish");
        let before = store.repo.list_refs("refs/mindcore/").expect("refs");

        let view = ReadOnlyStore::open_read_only(dir.path()).expect("read-only");
        let exported = view
            .version(&document, 1)
            .expect("the version read")
            .expect("version 1 exists");
        assert_eq!(exported.bytes, b"# A\n", "the blob's exact bytes");
        assert_eq!(exported.commit, candidate.commit.0);
        assert!(!exported.deleted);
        assert_eq!(
            exported.attribution.expect("attribution").principal,
            "p_wren"
        );

        assert_eq!(
            view.version(&document, 2).expect("the version read"),
            None,
            "a version above the chain does not exist"
        );
        assert_eq!(
            view.version(&document, 0).expect("the version read"),
            None,
            "version 0 is not a chain version"
        );
        assert_eq!(
            store.repo.list_refs("refs/mindcore/").expect("refs"),
            before,
            "the view moved no ref"
        );
    }

    #[tokio::test]
    async fn a_head_read_answers_the_commit_bytes_and_attribution_from_one_commit() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("read-only");
        let candidate = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/a.md",
                    bytes: b"# A\n",
                    expected_base: None,
                    attempt: &attempt,
                },
                &Attribution {
                    principal: "p_wren".to_owned(),
                    session: "session-4".to_owned(),
                    request_id: "request-4".to_owned(),
                    digest: "0".repeat(64),
                    tool: "knowledge-port".to_owned(),
                    compiler: crate::knowledge::VERSION.to_owned(),
                    dependencies: Vec::new(),
                },
            )
            .await
            .expect("stage");
        store.publish(&attempt, &candidate).await.expect("publish");
        let before = store.repo.list_refs("refs/mindcore/").expect("refs");

        let view = ReadOnlyStore::open_read_only(dir.path()).expect("read-only");
        let head = view
            .head(&document)
            .expect("the head read")
            .expect("a head exists");
        assert_eq!(head.commit, candidate.commit.0, "the commit the ref holds");
        assert_eq!(head.bytes, b"# A\n", "the blob's exact bytes");
        assert_eq!(head.version, 1);
        assert!(!head.deleted);
        assert_eq!(
            head.attribution.expect("attribution"),
            Attribution {
                principal: "p_wren".to_owned(),
                session: "session-4".to_owned(),
                request_id: "request-4".to_owned(),
                digest: "0".repeat(64),
                tool: "knowledge-port".to_owned(),
                compiler: crate::knowledge::VERSION.to_owned(),
                dependencies: Vec::new(),
            },
            "the attribution is the published commit's own, not a later head's"
        );

        assert_eq!(
            view.head(&mind_contract("absent")).expect("the head read"),
            None,
            "an absent document answers no head"
        );
        // The read is a read: no ref moved, so the attempt marker the store issued and the head
        // are exactly as the publish left them — this view writes none of them.
        assert_eq!(
            store.repo.list_refs("refs/mindcore/").expect("refs"),
            before,
            "the head read moved no ref"
        );
        let marker = refs::attempt(&attempt.0).expect("the attempt ref");
        assert!(
            store.repo.read_ref(&marker).expect("the marker").is_some(),
            "the attempt marker the store issued is still there"
        );
    }

    #[tokio::test]
    async fn a_head_read_reexamines_alternates_planted_after_the_view_opened() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("read-only");
        let candidate = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/a.md",
                    bytes: b"# A\n",
                    expected_base: None,
                    attempt: &attempt,
                },
                &Attribution {
                    principal: "p_wren".to_owned(),
                    session: "session-4".to_owned(),
                    request_id: "request-4".to_owned(),
                    digest: "0".repeat(64),
                    tool: "knowledge-port".to_owned(),
                    compiler: crate::knowledge::VERSION.to_owned(),
                    dependencies: Vec::new(),
                },
            )
            .await
            .expect("stage");
        store.publish(&attempt, &candidate).await.expect("publish");

        let view = ReadOnlyStore::open_read_only(dir.path()).expect("read-only");
        let head = view
            .head(&document)
            .expect("the head read")
            .expect("a head exists");
        assert_eq!(head.commit, candidate.commit.0);

        // The file is planted while the view is open, so only a re-examination at
        // the read can catch it: the view's open-time verdict is already stale.
        let alternates = dir.path().join("objects/info/alternates");
        std::fs::create_dir_all(alternates.parent().expect("the info directory"))
            .expect("create the info directory");
        std::fs::write(&alternates, "/definitely/not/an/object/store\n")
            .expect("plant the alternates file");

        let refused = view.head(&document).expect_err("the planted file");
        assert!(
            matches!(refused, KnowledgeError::ProviderFailed(_)),
            "a file planted after the open is caught at the read: {refused:?}"
        );
        // The other object-read entry goes through the same commit load, so it
        // refuses too: neither face can serve through the planted link.
        let refused = view
            .version(&document, 1)
            .expect_err("the planted file, historical read");
        assert!(
            matches!(refused, KnowledgeError::ProviderFailed(_)),
            "a historical read through the planted link refuses: {refused:?}"
        );
    }

    #[tokio::test]
    async fn a_head_read_loads_the_commit_object_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = mind_contract("read-only");
        let candidate = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/a.md",
                    bytes: b"# A\n",
                    expected_base: None,
                    attempt: &attempt,
                },
                &Attribution {
                    principal: "p_wren".to_owned(),
                    session: "session-4".to_owned(),
                    request_id: "request-4".to_owned(),
                    digest: "0".repeat(64),
                    tool: "knowledge-port".to_owned(),
                    compiler: crate::knowledge::VERSION.to_owned(),
                    dependencies: Vec::new(),
                },
            )
            .await
            .expect("stage");
        store.publish(&attempt, &candidate).await.expect("publish");

        let view = ReadOnlyStore::open_read_only(dir.path()).expect("read-only");
        assert_eq!(
            view.tally(),
            (0, 0),
            "a fresh view has read nothing, so the count is this test's alone"
        );
        let head = view
            .head(&document)
            .expect("the head read")
            .expect("a head exists");
        assert_eq!(head.commit, candidate.commit.0);

        // One object read answers everything: one document read, one trailer read, and no
        // parent walk. Without the shared loader the same answer costs two trailer reads and a
        // parent walk, because the bytes, the trailers and the attribution would each load the
        // commit again.
        assert_eq!(view.tally(), (1, 1));
    }

    fn mind_contract(entry_id: &str) -> mindcore_spi::knowledge::DocumentRef {
        mindcore_spi::knowledge::DocumentRef {
            collection: "mind:contract".to_owned(),
            entry_id: entry_id.to_owned(),
        }
    }
}

#[cfg(test)]
mod host_offload_tests {
    use super::*;
    use std::any::Any;
    use std::sync::Mutex;

    use mindcore_spi::{
        Blocking, BlockingJoin, BlockingOutcome, DeadlineTimer, HostServices, Timer,
    };

    struct Pending;
    impl Timer for Pending {
        fn sleep(&self, _duration: std::time::Duration) -> DeadlineTimer {
            DeadlineTimer::new(Box::pin(std::future::pending()))
        }
    }

    /// One thread per job, and the thread each job ran on.
    struct Recorded {
        ran_on: Arc<Mutex<Vec<std::thread::ThreadId>>>,
    }
    impl Blocking for Recorded {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            let ran_on = Arc::clone(&self.ran_on);
            let (send, recv) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                ran_on
                    .lock()
                    .expect("worker record")
                    .push(std::thread::current().id());
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                    .map_err(BlockingJoin::new);
                let _ = send.send(outcome);
            });
            BlockingOutcome::new(Box::pin(async move {
                match recv.recv() {
                    Ok(outcome) => outcome,
                    Err(_) => Err(BlockingJoin::new(Box::new(()))),
                }
            }))
        }
    }

    fn attribution() -> Attribution {
        Attribution {
            principal: "peer.acme".to_owned(),
            session: "session-7".to_owned(),
            request_id: "req-async".to_owned(),
            digest: "0".repeat(64),
            tool: "knowledge-port".to_owned(),
            compiler: "canonical-knowledge/2".to_owned(),
            dependencies: Vec::new(),
        }
    }

    /// Q01-AC45: the public async write adapters own their work and run it on the host's worker;
    /// the `_sync` twins are the same bodies for a job that already owns the worker, so they submit
    /// nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_async_wrappers_offload_and_the_sync_twins_do_not() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let ran_on = Arc::new(Mutex::new(Vec::new()));
        let services = HostServices::new(
            Arc::new(Pending),
            Arc::new(Recorded {
                ran_on: Arc::clone(&ran_on),
            }),
        );
        let store = GitDocumentStore::init(temp.path().join("knowledge.git"))
            .expect("a bare repository")
            .with_host_services(services);
        let document = DocumentRef {
            collection: "c1".to_owned(),
            entry_id: "spec.a".to_owned(),
        };
        let awaiting = std::thread::current().id();
        let attempt = store.begin_attempt().await.expect("an attempt");
        let staged = store
            .stage_attributed(
                StageRequest {
                    document: &document,
                    path: "docs/spec.a",
                    bytes: b"# spec.a\n",
                    expected_base: None,
                    attempt: &attempt,
                },
                &attribution(),
            )
            .await
            .expect("a staged candidate");
        let submitted = ran_on.lock().expect("worker record").len();
        assert!(
            submitted >= 2,
            "the attempt and the stage are host jobs: {submitted}"
        );
        assert!(
            ran_on
                .lock()
                .expect("worker record")
                .iter()
                .all(|id| *id != awaiting),
            "the async stage ran off the awaiting task"
        );

        // The sync twins are the same bodies, not a second submission.
        let other = DocumentRef {
            collection: "c1".to_owned(),
            entry_id: "spec.b".to_owned(),
        };
        let attempt = store.begin_attempt_sync().expect("a synchronous attempt");
        let staged_other = store
            .stage_attributed_sync(
                StageRequest {
                    document: &other,
                    path: "docs/spec.b",
                    bytes: b"# spec.b\n",
                    expected_base: None,
                    attempt: &attempt,
                },
                &attribution(),
            )
            .expect("a synchronous stage");
        assert_eq!(
            ran_on.lock().expect("worker record").len(),
            submitted,
            "the synchronous twins submit nothing"
        );

        let operation = operation_id("peer.acme", "req-async").expect("an operation id");
        let published = store
            .publish_batch_typed(&operation, &attempt, &[staged_other], None, false)
            .await
            .expect("the batch published");
        assert!(
            published.is_committed(),
            "the async batch publish moved its head: {published:?}"
        );
        assert_eq!(
            ran_on.lock().expect("worker record").len(),
            submitted + 1,
            "the async batch publish is one host job"
        );
        assert!(
            !staged.commit.0.is_empty(),
            "the async stage answered a commit"
        );
    }

    /// The frozen seam's mint is a writer like any other: it takes the tenant exclusion for its
    /// own job, so it cannot interleave with a publication that holds it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_seam_mint_waits_for_the_tenant_exclusion() {
        use std::future::Future;
        use std::task::{Context, Waker};

        let temp = tempfile::TempDir::new().expect("temporary root");
        let store =
            GitDocumentStore::init(temp.path().join("knowledge.git")).expect("a bare repository");
        let held = store.acquire_writer_exclusion().await;
        let mut mint = std::pin::pin!(DocumentStore::begin_attempt(&store));
        assert!(
            Future::poll(mint.as_mut(), &mut Context::from_waker(Waker::noop())).is_pending(),
            "the seam's mint entered beside a held publication"
        );
        drop(held);
        let credential = mint.await.expect("the mint");
        assert_eq!(
            store.attempt_state(&credential.0).expect("the marker"),
            Some(AttemptState::Live)
        );
    }
}
