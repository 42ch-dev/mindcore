//! The host-owned execution seams: one explicit value carrying the timer that
//! bounds provider work and the worker that runs blocking jobs off the awaiting
//! caller's thread.
//!
//! [`HostServices`] is composed once at a host boundary and borrowed into every
//! workflow call. This crate never looks a service up: there is no registry, no
//! process-global default and no runtime import. A bare synchronous host uses
//! [`HostServices::single_threaded`]; a multithreaded host supplies its own
//! [`Timer`] and [`Blocking`].

use std::any::Any;
use std::future::{ready, Future};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use serde_json::{json, Map};
use spoke_operations::{SpokeReject, SpokeRejectCode};

use crate::SpiError;

/// One host timer future, created by [`Timer::sleep`] for one deadline.
///
/// `Send` but not `Clone`: a deadline belongs to exactly one wait. No `Sync`
/// requirement is imposed on the wrapped future.
pub struct DeadlineTimer {
    future: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl DeadlineTimer {
    /// Wrap `future` as the deadline wait.
    ///
    /// A [`Timer`] implementation is the intended caller: it owns how the time
    /// passes, while the workflow only polls what [`Timer::sleep`] returned.
    pub fn new(future: Pin<Box<dyn Future<Output = ()> + Send>>) -> Self {
        Self { future }
    }

    /// Poll the host timer: `Ready` means the deadline elapsed.
    pub fn poll(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        self.future.as_mut().poll(cx)
    }
}

/// The host's clock: the only thing that may end a provider deadline.
pub trait Timer: Send + Sync {
    /// A future that completes once `duration` elapsed.
    fn sleep(&self, duration: Duration) -> DeadlineTimer;
}

/// The payload of a blocking job that did not finish: the panic the host
/// caught, kept unformatted so no worker internals reach a refusal.
pub struct BlockingJoin(pub(crate) Box<dyn Any + Send>);

impl BlockingJoin {
    /// Wrap the panic payload a worker caught.
    ///
    /// A [`Blocking`] implementation is the intended caller; the payload is kept
    /// unformatted, so nothing from the worker's internals can reach a refusal.
    pub fn new(payload: Box<dyn Any + Send>) -> Self {
        Self(payload)
    }

    /// The panic payload, when it is a `T`.
    pub fn downcast<T: Any>(self) -> Result<T, Box<dyn Any + Send>> {
        self.0.downcast::<T>().map(|payload| *payload)
    }
}

/// One submitted blocking job and the future that resolves it.
pub struct BlockingOutcome<T> {
    future: Pin<Box<dyn Future<Output = Result<T, BlockingJoin>> + Send>>,
}

impl<T> BlockingOutcome<T> {
    /// Wrap the host's own future. A [`Blocking`] implementation is the
    /// intended caller.
    pub fn new(future: Pin<Box<dyn Future<Output = Result<T, BlockingJoin>> + Send>>) -> Self {
        Self { future }
    }

    /// The sole polling accessor: the async composition never waits inline.
    pub fn into_future(self) -> Pin<Box<dyn Future<Output = Result<T, BlockingJoin>> + Send>> {
        self.future
    }
}

/// The host's worker seam for finite blocking work.
///
/// The job and its result are type-erased because a host uses this trait as
/// `dyn Blocking`: the caller upcasts the job and downcasts the value it gets
/// back. A job must own everything it reads — it cannot borrow the caller's
/// stack — and the host resolves a caught panic as [`BlockingJoin`].
pub trait Blocking: Send + Sync {
    /// Submit one job. It must start before this call returns and run off the
    /// awaiting caller's thread; the returned future only reports completion.
    ///
    /// Eager submission is the host's own obligation: nothing in
    /// [`off_caller`] or [`off_caller_owned`] can observe a job an adapter keeps
    /// until its returned future is polled, so an adapter that does that is
    /// unsupported and must refuse loudly instead of letting protected work wait
    /// for a poll. The future resolves to the job's value or its join failure.
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>>;
}

/// The host's async executor, for the one kind of job that must finish on a runtime.
///
/// A pooled database transaction is that kind: its driver returns the connection through the
/// runtime that owns the pool, so completing it on a worker thread without that runtime would
/// strand the connection. The completion seam hands the host's runtime to the worker without the
/// library ever looking one up.
pub trait Completion: Send + Sync {
    /// Run `task` on the host's executor and wait here for it.
    ///
    /// The caller is a worker thread — never the executor's own runtime thread — so blocking here
    /// is safe and the caller's cancellation never reaches this wait. A task that panicked is a
    /// host contract failure and answers its join payload.
    fn complete(
        &self,
        task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    ) -> Result<(), BlockingJoin>;

    /// Run `task` on the host's executor and answer the value it produced.
    ///
    /// This is the channel for work that must run where the runtime lives yet must hand a value
    /// back to the worker that waits for it — an async SQL release whose outcome decides the
    /// worker's next step. A task that panicked is a host contract failure and answers its join
    /// payload.
    fn complete_erased(
        &self,
        task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
    ) -> Result<Box<dyn Any + Send>, BlockingJoin>;

    /// Schedule `cleanup` on the host's executor and return without waiting.
    ///
    /// This is the path of a submission the host never accepted: the guard a job would have owned
    /// must still be released, but the thread that submitted it may be the executor's own runtime
    /// thread, so the cleanup is moved there instead of run here. A host that has no executor runs
    /// it where it stands, so a cleanup must never wait on the database: a fence's release only
    /// hands its transaction over.
    fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>);
}

/// The inline completion: a standard-library driver for a host that installs no executor.
///
/// It runs the task on the calling thread, which is enough for a composition whose worker is that
/// same thread — a single-threaded host running finite work inline. A pooled fence can complete
/// here, but only while nothing else needs the calling thread: when that thread is the only driver
/// of the pool's runtime, blocking it stalls the connection return the completion waits for. An
/// async host therefore installs its own executor ([`HostServices::with_completion`]), and a worker
/// thread completes its fence there instead of on the caller's runtime thread.
struct InlineCompletion;

impl Completion for InlineCompletion {
    fn complete(
        &self,
        task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    ) -> Result<(), BlockingJoin> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            futures_executor::block_on(task)
        }))
        .map_err(BlockingJoin::new)
    }

    fn complete_erased(
        &self,
        task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
    ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            futures_executor::block_on(task)
        }))
        .map_err(BlockingJoin::new)
    }

    fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
        // The inline driver has no executor of its own: it runs the cleanup here, which is the
        // same thread the host already accepted for its blocking work.
        cleanup();
    }
}

/// The timer, worker and completion seams one host boundary owns.
///
/// Cloning keeps the same implementations: the value names no service it did
/// not receive, so two clones cannot disagree about where work runs.
#[derive(Clone)]
pub struct HostServices {
    timer: Arc<dyn Timer>,
    blocking: Arc<dyn Blocking>,
    completion: Arc<dyn Completion>,
    /// Whether `completion` is the inline driver above. Derived from how the value was composed,
    /// never from the seam's behavior: only [`HostServices::with_completion`] installs an executor.
    inline_completion: bool,
}

impl HostServices {
    /// Compose the host's timer and worker; completion stays the inline driver.
    pub fn new(timer: Arc<dyn Timer>, blocking: Arc<dyn Blocking>) -> Self {
        Self {
            timer,
            blocking,
            completion: Arc::new(InlineCompletion),
            inline_completion: true,
        }
    }

    /// Install the host's async executor: the one seam that completes a pooled transaction.
    ///
    /// An async host whose pool belongs to a runtime must supply it here: the inline driver runs
    /// its task on the calling thread, and completing a pooled fence there stalls the connection
    /// return whenever that thread is the only driver of the pool's runtime. A host with no runtime
    /// keeps the inline driver, whose worker is the thread already holding the pool.
    #[must_use]
    pub fn with_completion(mut self, completion: Arc<dyn Completion>) -> Self {
        self.completion = completion;
        self.inline_completion = false;
        self
    }

    /// Whether completion is the inline driver that has no executor of its own.
    ///
    /// A task it is handed runs on the calling thread, so a caller that owns a runtime must await
    /// its pooled SQL there instead of routing it through this seam. A host that installed its own
    /// executor with [`Self::with_completion`] answers `false`.
    pub fn completion_is_inline(&self) -> bool {
        self.inline_completion
    }

    /// The explicit runtime-free composition for bare synchronous hosts.
    ///
    /// Its timer reads the host's clock and arms one sleeper thread per pending
    /// deadline, so a waiting task is woken at the deadline under any executor;
    /// its worker runs finite work inline and answers a panic as a join failure.
    /// It creates a thread only while a deadline is pending; a multithreaded host
    /// supplies [`Self::new`] with its own [`Timer`] and [`Blocking`].
    pub fn single_threaded() -> Self {
        // One cached value, not an ambient lookup: every caller that asks for the bare host gets
        // the same composition, so a host can compare two handles for identity — a store and a
        // cache composed separately both hold *this* value, never two look-alikes.
        static BARE: std::sync::LazyLock<HostServices> =
            std::sync::LazyLock::new(|| HostServices::new(Arc::new(BareTimer), Arc::new(Inline)));
        BARE.clone()
    }

    /// The composed timer.
    pub fn timer(&self) -> &dyn Timer {
        self.timer.as_ref()
    }

    /// The composed worker seam.
    pub fn blocking(&self) -> &dyn Blocking {
        self.blocking.as_ref()
    }

    /// The composed async executor.
    pub fn completion(&self) -> &dyn Completion {
        self.completion.as_ref()
    }

    /// Whether `other` names this same composition.
    ///
    /// Two clones of one value share every seam; two values built separately never do, even when
    /// their implementations look alike. A host that must serve one execution ownership uses this
    /// to refuse an assembly whose halves were composed twice.
    pub fn same_composition(&self, other: &HostServices) -> bool {
        Arc::ptr_eq(&self.timer, &other.timer)
            && Arc::ptr_eq(&self.blocking, &other.blocking)
            && Arc::ptr_eq(&self.completion, &other.completion)
    }
}

/// Run one finite blocking job on the host's worker seam and answer its value unchanged.
///
/// The job owns everything it reads: it cannot borrow the caller's stack. A join
/// failure answers the fixed retryable internal refusal, and the panic payload never
/// reaches a caller. A worker that hands back another type is a host contract
/// violation, not a refusal: it panics with a fixed diagnostic rather than telling
/// the caller to retry a broken host.
pub async fn off_caller<T: Send + 'static>(
    services: &HostServices,
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, SpiError> {
    // A host that cannot accept the job refuses loudly, as its contract says: the submission's
    // panic becomes this seam's join failure instead of unwinding the awaiting caller.
    let submission = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        services
            .blocking()
            .call(Box::new(move || Box::new(job()) as Box<dyn Any + Send>))
    }));
    let outcome = match submission {
        Ok(outcome) => outcome.into_future().await,
        Err(_) => return Err(join_failed()),
    };
    into_result(outcome)
}

/// The cancellation mark of one submitted job.
///
/// The awaiting side raises it when its future is dropped; the job reads it before
/// it completes the state it owns. It is a flag, never a handshake: no side waits
/// for the other.
#[derive(Clone)]
pub struct Cancelled(Arc<AtomicBool>);

impl Cancelled {
    /// Whether the awaiting future was dropped before the job finished.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Run one finite blocking job that owns the state protecting it, and answer its value.
///
/// The job receives the cancellation mark, and the guard — a publication fence, a
/// repository claim — travels into the job: it completes that guard itself before it
/// returns, so the worker is the only owner until it is done. Dropping the awaiting
/// future only raises the mark: nothing waits, joins, or completes the guard on the
/// caller's thread, and a job that already started still finishes its own cleanup.
pub async fn off_caller_owned<T: Send + 'static>(
    services: &HostServices,
    job: impl FnOnce(Cancelled) -> T + Send + 'static,
) -> Result<T, SpiError> {
    let cancelled = Cancelled(Arc::new(AtomicBool::new(false)));
    let marker = cancelled.clone();
    let submission = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        services.blocking().call(Box::new(move || {
            Box::new(job(marker)) as Box<dyn Any + Send>
        }))
    }));
    let outcome = match submission {
        Ok(outcome) => {
            Marking {
                future: outcome.into_future(),
                cancelled,
            }
            .await
        }
        Err(_) => return Err(join_failed()),
    };
    into_result(outcome)
}

/// Run one finite blocking job whose guard is released by the host when it is never accepted.
///
/// The job receives the cancellation mark and the guard; the guard travels into the job, which
/// completes it before returning. A worker that refuses the job before its first statement — a
/// panic in `Blocking::call`, a host that drops the queued callback, an answer that never ran it —
/// leaves the guard in a shared owner whose `Drop` is the one ownership transfer: it moves the
/// guard into [`Completion::abandon`] on the host's executor exactly once, whichever of the frame
/// and the callback is destroyed last. The thread that made the submission never drives a pooled
/// transaction, and no eager host is required.
pub async fn off_caller_guarded<T, G>(
    services: &HostServices,
    guard: G,
    release: impl FnOnce(G) + Send + 'static,
    job: impl FnOnce(Cancelled, G) -> T + Send + 'static,
) -> Result<T, SpiError>
where
    T: Send + 'static,
    G: Send + 'static,
{
    let cancelled = Cancelled(Arc::new(AtomicBool::new(false)));
    let marker = cancelled.clone();
    let owner = Arc::new(GuardOwner::new(guard, Box::new(release), services.clone()));
    let job_owner = Arc::clone(&owner);
    let submission = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        services.blocking().call(Box::new(move || {
            let guard = job_owner.take().expect("a guarded job runs once");
            Box::new(job(marker, guard)) as Box<dyn Any + Send>
        }))
    }));
    let outcome = match submission {
        Ok(outcome) => {
            Marking {
                future: outcome.into_future(),
                cancelled,
            }
            .await
        }
        // A submission that panicked never took the guard: this frame's owner abandons it as it
        // drops, on the host's executor.
        Err(_) => return Err(join_failed()),
    };
    // A host answers only once its job returned or its callback was dropped. A guard still held
    // here was never claimed, and the owner hands it to `abandon` as this call returns.
    if owner.is_held() {
        return Err(join_failed());
    }
    into_result(outcome)
}

/// The shared guard slot: its `Drop` is the one transfer of an unclaimed guard to the host.
///
/// The awaiting frame and the queued callback each hold one `Arc`; whichever drops last runs this
/// `Drop`. A job that took the guard empties the slot, so the transfer happens exactly once.
/// One unclaimed guard and the host-side cleanup that takes it.
type Guarded<G> = Option<(G, Box<dyn FnOnce(G) + Send>)>;

struct GuardOwner<G: Send + 'static> {
    slot: Mutex<Guarded<G>>,
    services: HostServices,
}

impl<G: Send + 'static> GuardOwner<G> {
    fn new(guard: G, release: Box<dyn FnOnce(G) + Send>, services: HostServices) -> Self {
        Self {
            slot: Mutex::new(Some((guard, release))),
            services,
        }
    }

    /// Take the guard for the job that owns it from now on.
    fn take(&self) -> Option<G> {
        self.slot
            .lock()
            .expect("the guarded job slot")
            .take()
            .map(|(guard, _release)| guard)
    }

    fn is_held(&self) -> bool {
        self.slot.lock().expect("the guarded job slot").is_some()
    }
}

impl<G: Send + 'static> Drop for GuardOwner<G> {
    fn drop(&mut self) {
        let slot = match self.slot.get_mut() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some((guard, release)) = slot.take() else {
            return;
        };
        self.services
            .completion()
            .abandon(Box::new(move || release(guard)));
    }
}

/// The downcast back to the job's own type.
fn into_result<T: 'static>(
    outcome: Result<Box<dyn Any + Send>, BlockingJoin>,
) -> Result<T, SpiError> {
    match outcome {
        Ok(value) => match value.downcast::<T>() {
            Ok(value) => Ok(*value),
            Err(_) => {
                panic!("the host blocking service answered another type than its job returned")
            }
        },
        Err(_) => Err(join_failed()),
    }
}

/// One submitted job's erased answer.
type ErasedOutcome = Result<Box<dyn Any + Send>, BlockingJoin>;

/// One submitted job's future, as the worker seam hands it out.
type ErasedFuture = Pin<Box<dyn Future<Output = ErasedOutcome> + Send>>;

/// One submitted job's future, with the cancellation mark its abandonment raises.
struct Marking {
    future: ErasedFuture,
    cancelled: Cancelled,
}

impl Future for Marking {
    type Output = ErasedOutcome;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.get_mut().future.as_mut().poll(cx)
    }
}

impl Drop for Marking {
    fn drop(&mut self) {
        // A dropped future is a cancellation and nothing more: the job owns whatever
        // must be released, so this thread neither waits nor completes it.
        self.cancelled.0.store(true, Ordering::SeqCst);
    }
}

/// The one refusal a blocking job that did not finish answers.
///
/// Fixed message and details on purpose: nothing from the worker's internals — the
/// panic payload included — may reach the caller's refusal.
fn join_failed() -> SpiError {
    let mut details = Map::new();
    details.insert("kind".to_string(), json!("blocking_join_failed"));
    details.insert("retry_class".to_string(), json!("retryable"));
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "the host blocking service failed to finish a job".into(),
        details: Some(details),
    })
}

/// The default host's clock.
///
/// The first pending poll arms one sleeper thread that wakes the task at the deadline, so a bare
/// host needs neither an async runtime nor an executor that re-polls a waiting future on its own:
/// a deadline the production path reads ends under any executor.
struct BareTimer;

impl Timer for BareTimer {
    fn sleep(&self, duration: Duration) -> DeadlineTimer {
        DeadlineTimer::new(Box::pin(Sleeper {
            state: sleep_state(duration),
            #[cfg(test)]
            track: Arc::new(SleeperTrack::default()),
        }))
    }
}

impl BareTimer {
    /// A deadline whose test-only instance markers the caller can observe.
    #[cfg(test)]
    fn deadline_tracked(&self, duration: Duration, track: Arc<SleeperTrack>) -> DeadlineTimer {
        DeadlineTimer::new(Box::pin(Sleeper {
            state: sleep_state(duration),
            track,
        }))
    }
}

/// The shared state one deadline's polls and sleeper thread exchange under one lock.
fn sleep_state(duration: Duration) -> Arc<(Mutex<SleepState>, Condvar)> {
    Arc::new((
        Mutex::new(SleepState {
            deadline: Instant::now() + duration,
            expired: false,
            stopped: false,
            armed: false,
            waker: None,
        }),
        Condvar::new(),
    ))
}

/// The deadline one sleeper waits on: the expiry, the drop stop, whether the sleeper is armed, and
/// the latest waiter. Every field is read and written under the same lock, so the expiry, the stop
/// and a registration can never cross each other unheard.
struct SleepState {
    deadline: Instant,
    expired: bool,
    /// Set by dropping the timer: the sleeper exits without waiting for the deadline.
    stopped: bool,
    armed: bool,
    /// The latest waiter: each pending poll replaces it and the sleeper takes it at expiry.
    waker: Option<Waker>,
}

/// Test-only per-instance markers, so a regression proves this deadline's own sleeper started and
/// exited instead of inferring it from a global count.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct SleeperTrack {
    pub(crate) started: AtomicBool,
    pub(crate) exited: AtomicBool,
}

/// One default-host deadline: polls read the clock and keep the latest waiter, the sleeper ends it,
/// and dropping the wait stops the sleeper immediately instead of leaving it parked to the deadline.
struct Sleeper {
    state: Arc<(Mutex<SleepState>, Condvar)>,
    #[cfg(test)]
    track: Arc<SleeperTrack>,
}

impl Future for Sleeper {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let (lock, _) = &*self.state;
        let mut state = lock.lock().expect("the default host's deadline");
        if state.expired || state.stopped || Instant::now() >= state.deadline {
            state.expired = true;
            state.waker = None;
            return Poll::Ready(());
        }
        state.waker = Some(cx.waker().clone());
        if !state.armed {
            state.armed = true;
            let shared = Arc::clone(&self.state);
            #[cfg(test)]
            let track = Arc::clone(&self.track);
            std::thread::Builder::new()
                .name("mindcore-deadline".to_owned())
                .spawn(move || {
                    #[cfg(test)]
                    let _active = crate::host::tests::sleepers::active();
                    #[cfg(test)]
                    {
                        track.started.store(true, Ordering::SeqCst);
                        let _exited = crate::host::tests::sleepers::Exited(Arc::clone(&track));
                    }
                    let (lock, wake) = &*shared;
                    let mut state = lock.lock().expect("the default host's deadline");
                    loop {
                        if state.expired || state.stopped {
                            break;
                        }
                        let left = state.deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            state.expired = true;
                            break;
                        }
                        // The wait is interruptible: dropping the timer notifies this thread, so
                        // it exits instead of sleeping to a deadline nobody waits for.
                        let (next, _) = wake
                            .wait_timeout(state, left)
                            .expect("the default host's deadline");
                        state = next;
                    }
                    if state.stopped {
                        return;
                    }
                    // One critical section: the expiry is published together with the waker it
                    // ends, so a registration that lands after this poll still reads it.
                    let waker = state.waker.take();
                    drop(state);
                    if let Some(waker) = waker {
                        waker.wake();
                    }
                })
                .expect("the default host's deadline sleeper");
        }
        Poll::Pending
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let (lock, wake) = &*self.state;
        let mut state = lock.lock().expect("the default host's deadline");
        state.stopped = true;
        wake.notify_all();
    }
}

/// A worker with no thread of its own: finite work runs where it is submitted.
///
/// A job that panics answers the same [`BlockingJoin`] a worker thread would, so
/// no caller sees an unwind this seam promised to contain.
struct Inline;

impl Blocking for Inline {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>> {
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).map_err(BlockingJoin::new);
        BlockingOutcome::new(Box::pin(ready(outcome)))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    /// Test-only live count of default-host sleeper threads: the regressions wait on it instead of
    /// guessing with sleeps.
    pub(crate) mod sleepers {
        use std::sync::{Condvar, Mutex};
        use std::time::{Duration, Instant};

        static LIVE: Mutex<usize> = Mutex::new(0);
        static IDLE: Condvar = Condvar::new();

        /// One running sleeper; its drop records the exit.
        pub(crate) struct Active;

        /// Marks this deadline's own sleeper as exited when the thread ends.
        pub(crate) struct Exited(pub(crate) std::sync::Arc<super::super::SleeperTrack>);

        impl Drop for Exited {
            fn drop(&mut self) {
                self.0
                    .exited
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }

        /// Record one running sleeper.
        pub(crate) fn active() -> Active {
            *LIVE.lock().expect("the sleeper count") += 1;
            IDLE.notify_all();
            Active
        }

        impl Drop for Active {
            fn drop(&mut self) {
                let mut live = LIVE.lock().expect("the sleeper count");
                *live -= 1;
                if *live == 0 {
                    IDLE.notify_all();
                }
            }
        }

        /// Wait (bounded) until at least `count` sleepers run.
        pub(crate) fn wait_for(count: usize, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut live = LIVE.lock().expect("the sleeper count");
            loop {
                if *live >= count {
                    return true;
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                let (next, _) = IDLE.wait_timeout(live, left).expect("the sleeper count");
                live = next;
            }
        }

        /// Wait (bounded) until every sleeper exited.
        pub(crate) fn wait_drained(timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            let mut live = LIVE.lock().expect("the sleeper count");
            loop {
                if *live == 0 {
                    return true;
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                let (next, _) = IDLE.wait_timeout(live, left).expect("the sleeper count");
                live = next;
            }
        }
    }

    /// A waker that only counts its wakes.
    struct CountingWaker(AtomicUsize);

    impl Wake for CountingWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counting() -> (Arc<CountingWaker>, Waker) {
        let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&counter));
        (counter, waker)
    }

    /// The sleep keeps the latest waiter: a second pending poll replaces the first waker, and the
    /// deadline wakes only the latest one.
    #[test]
    fn a_sleeper_wakes_its_latest_waiter() {
        let (first, first_waker) = counting();
        let (second, second_waker) = counting();
        let mut delay = BareTimer.sleep(Duration::from_millis(100));
        assert!(delay
            .poll(&mut Context::from_waker(&first_waker))
            .is_pending());
        assert!(delay
            .poll(&mut Context::from_waker(&second_waker))
            .is_pending());

        let waited = Instant::now();
        while second.0.load(Ordering::SeqCst) == 0 && waited.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            second.0.load(Ordering::SeqCst),
            1,
            "the latest waiter is woken at the deadline"
        );
        assert_eq!(
            first.0.load(Ordering::SeqCst),
            0,
            "the replaced waiter is not woken"
        );
        assert!(
            delay
                .poll(&mut Context::from_waker(&second_waker))
                .is_ready(),
            "the expiry is sticky for a later poll"
        );
    }

    /// A deadline that passed before its first poll answers `Ready` without arming a sleeper.
    #[test]
    fn an_expired_sleeper_answers_without_a_wake() {
        let mut delay = BareTimer.sleep(Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(20));
        let (_, waker) = counting();
        assert!(delay.poll(&mut Context::from_waker(&waker)).is_ready());
    }

    /// Wait (bounded) for one flag another thread publishes.
    fn wait_flag(flag: &AtomicBool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !flag.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    }

    /// Dropping a not-yet-expired deadline stops its own sleeper immediately: this instance's
    /// thread started and then exited, no thread sleeps to the deadline, and the dropped wait is
    /// never woken.
    #[test]
    fn a_dropped_deadline_stops_its_sleeper() {
        let track = Arc::new(SleeperTrack::default());
        let mut delay = BareTimer.deadline_tracked(Duration::from_secs(60), Arc::clone(&track));
        let (counter, waker) = counting();
        assert!(delay.poll(&mut Context::from_waker(&waker)).is_pending());
        assert!(
            wait_flag(&track.started, Duration::from_secs(5)),
            "this deadline's sleeper started"
        );
        assert!(
            sleepers::wait_for(1, Duration::from_secs(5)),
            "the global count agrees a sleeper runs"
        );

        drop(delay);
        assert!(
            wait_flag(&track.exited, Duration::from_secs(5)),
            "this deadline's sleeper exited when the timer dropped"
        );
        assert!(
            sleepers::wait_drained(Duration::from_secs(5)),
            "no sleeper remains after the drop"
        );
        assert_eq!(
            counter.0.load(Ordering::SeqCst),
            0,
            "a dropped deadline wakes nobody"
        );
    }
}
