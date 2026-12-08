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
use std::future::{poll_fn, ready, Future};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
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
    /// Submit one job. It runs off the awaiting caller's thread and the
    /// returned future resolves to its value or its join failure.
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>>;
}

/// The timer and worker seams one host boundary owns.
///
/// Cloning keeps the same two implementations: the value names no service it
/// did not receive, so two clones cannot disagree about where work runs.
#[derive(Clone)]
pub struct HostServices {
    timer: Arc<dyn Timer>,
    blocking: Arc<dyn Blocking>,
}

impl HostServices {
    /// Compose the host's own seams.
    pub fn new(timer: Arc<dyn Timer>, blocking: Arc<dyn Blocking>) -> Self {
        Self { timer, blocking }
    }

    /// The explicit runtime-free composition for bare synchronous hosts.
    ///
    /// Its timer reads the host's clock and never wakes the caller, so the
    /// caller must poll again once the deadline passed; its worker runs finite
    /// work inline and answers a panic as a join failure. It creates no thread,
    /// which suits only a host that drives its own polling; a multithreaded host
    /// supplies [`Self::new`].
    pub fn single_threaded() -> Self {
        Self::new(Arc::new(BareTimer), Arc::new(Inline))
    }

    /// The composed timer.
    pub fn timer(&self) -> &dyn Timer {
        self.timer.as_ref()
    }

    /// The composed worker seam.
    pub fn blocking(&self) -> &dyn Blocking {
        self.blocking.as_ref()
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
    let outcome = services
        .blocking()
        .call(Box::new(move || Box::new(job()) as Box<dyn Any + Send>))
        .into_future()
        .await;
    into_result(outcome)
}

/// Run one finite blocking job while `guard` protects it, and answer both.
///
/// The guard is released on the awaiting thread only after the worker actually
/// finished: a fence transaction, attempt credential or claim reservation travels
/// with the job, so dropping the awaiting future waits for the job instead of
/// unwinding past a lock the worker is still using. The caller gets the guard back
/// and performs its own commit or release; a dropped future waits, then releases.
pub async fn off_caller_guarded<G, T>(
    services: &HostServices,
    guard: G,
    job: impl FnOnce() -> T + Send + 'static,
) -> (G, Result<T, SpiError>)
where
    T: Send + 'static,
    G: Send,
{
    let (done, finished) = JobDone::pair();
    let future = services
        .blocking()
        .call(Box::new(move || {
            let _finished = finished;
            Box::new(job()) as Box<dyn Any + Send>
        }))
        .into_future();
    let (guard, outcome) = Guarded {
        future,
        done,
        guard: Some(Box::new(guard)),
    }
    .await;
    (guard, into_result(outcome))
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

/// One submitted job and the guard that must outlive it.
struct Guarded<G> {
    future: ErasedFuture,
    done: JobDone,
    guard: Option<Box<G>>,
}

impl<G> Future for Guarded<G> {
    type Output = (G, Result<Box<dyn Any + Send>, BlockingJoin>);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match this.future.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(outcome) => {
                this.done.wait();
                let guard = this.guard.take().expect("the guard is taken once");
                Poll::Ready((*guard, outcome))
            }
        }
    }
}

impl<G> Drop for Guarded<G> {
    fn drop(&mut self) {
        // A dropped future is a cancellation, not a reason to release the fence the
        // worker is still holding: wait for it, then let the guard go.
        self.done.wait();
        self.guard.take();
    }
}

/// Whether one submitted job finished, and the wait a protecting guard uses.
#[derive(Clone)]
struct JobDone(Arc<JobDoneState>);

struct JobDoneState {
    done: std::sync::Mutex<bool>,
    signal: std::sync::Condvar,
}

impl JobDone {
    /// The waiting side and the marker the job drops when it ends.
    fn pair() -> (Self, JobFinished) {
        let state = Arc::new(JobDoneState {
            done: std::sync::Mutex::new(false),
            signal: std::sync::Condvar::new(),
        });
        (Self(Arc::clone(&state)), JobFinished { state })
    }

    /// Block until the job ended: normally, by panicking, or by being abandoned.
    fn wait(&self) {
        let mut done = self
            .0
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*done {
            done = self
                .0
                .signal
                .wait(done)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn complete(&self) {
        let mut done = self
            .0
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *done = true;
        self.0.signal.notify_all();
    }
}

/// The job's own completion marker: it drops when the job ends, panic included.
struct JobFinished {
    state: Arc<JobDoneState>,
}

impl Drop for JobFinished {
    fn drop(&mut self) {
        JobDone(Arc::clone(&self.state)).complete();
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

/// A timer that only reads the host's clock, so a bare host re-polls on its own
/// schedule instead of being woken.
struct BareTimer;

impl Timer for BareTimer {
    fn sleep(&self, duration: Duration) -> DeadlineTimer {
        let deadline = Instant::now() + duration;
        DeadlineTimer::new(Box::pin(poll_fn(move |_| {
            if Instant::now() >= deadline {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })))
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
