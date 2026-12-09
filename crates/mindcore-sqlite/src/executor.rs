//! A runtime-free driver for one top-level future.
//!
//! [`LocalExecutor`] polls the supplied future on the calling thread. It never enters, creates or
//! borrows a Tokio runtime, and it starts no thread of its own: wakes unpark the calling thread and
//! an idle future is re-polled once per [`LOCAL_EXECUTOR_POLL_QUANTUM`], which is what lets a timer
//! that never wakes the caller (the single-threaded host services) still complete.

use std::cell::Cell;
use std::future::Future;
#[cfg(test)]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

/// CPU/latency trade-off: re-polls a pending top-level future at most once per millisecond when no
/// external wake arrives. This is bounded polling, not a claim of zero polling or a dedicated timer
/// thread.
pub const LOCAL_EXECUTOR_POLL_QUANTUM: Duration = Duration::from_millis(1);

/// The synchronous entry's driver: run one top-level future to completion here.
///
/// It is public so the runtime crate can drive synchronous entries without an ambient runtime, but
/// it is not supported consumer API: a future must not hand its waker to work that outlives it. A
/// call made from inside a driven future — an inline host's synchronous seam — drives that future
/// itself instead of starting a second driver.
#[doc(hidden)]
pub struct LocalExecutor;

impl LocalExecutor {
    /// Polls `future` until it is ready, parking the calling thread between polls.
    pub fn run<F: Future>(future: F) -> F::Output {
        // The thread is already driven, so this call is a synchronous seam inside a driven future.
        // It is driven in place by the same standard-library machinery, never by a second
        // invocation of this entry: the depth stays as the outer driver set it, and no runtime,
        // thread or other executor (whose own entry could refuse a nested call) is involved.
        if DRIVER_DEPTH.with(Cell::get) != 0 {
            return drive(future);
        }
        DRIVER_DEPTH.with(|depth| {
            depth.set(1);
            #[cfg(test)]
            DRIVER_MAX.with(|max| max.set(max.get().max(depth.get())));
        });
        let _restore = DriverScope;
        drive(future)
    }
}

/// Polls one future to completion on the calling thread, parking between polls.
fn drive<F: Future>(future: F) -> F::Output {
    let parker = Arc::new(Parker::new());
    let waker = Waker::from(Arc::clone(&parker));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        // Test-only: how many wakes this poll can see, so a regression can tell a wake-driven
        // re-poll from one a park return nobody's wake caused.
        #[cfg(test)]
        WAKE_CALLS_AT_POLL.with(|seen| seen.set(parker.wake_calls.load(Ordering::SeqCst)));
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        // A wake that raced before this swap is not lost: the flag still reads `true`, so the
        // future is polled again before the thread parks.
        if parker.wake.swap(false, Ordering::SeqCst) {
            continue;
        }
        std::thread::park_timeout(poll_quantum());
    }
}

/// The quantum this thread parks for: [`LOCAL_EXECUTOR_POLL_QUANTUM`] unless a test overrides it.
fn poll_quantum() -> Duration {
    #[cfg(test)]
    if let Some(quantum) = QUANTUM_OVERRIDE.with(Cell::get) {
        return quantum;
    }
    LOCAL_EXECUTOR_POLL_QUANTUM
}

thread_local! {
    /// How deep this thread is inside [`LocalExecutor::run`]; zero means no driver is running.
    static DRIVER_DEPTH: Cell<usize> = const { Cell::new(0) };
    /// Deepest nesting this thread reached, for the composition regression.
    #[cfg(test)]
    static DRIVER_MAX: Cell<usize> = const { Cell::new(0) };
    /// Test-only park quantum; a value past a test's completion bound makes a quantum re-poll
    /// impossible, so only the handed-out waker can re-poll.
    #[cfg(test)]
    static QUANTUM_OVERRIDE: Cell<Option<Duration>> = const { Cell::new(None) };
    /// Test-only wake calls the driver had seen when it last polled the future.
    #[cfg(test)]
    static WAKE_CALLS_AT_POLL: Cell<u32> = const { Cell::new(0) };
}

/// Overrides this thread's park quantum, so a regression can rule the periodic re-poll out.
#[cfg(test)]
pub(crate) fn set_poll_quantum(quantum: Option<Duration>) {
    QUANTUM_OVERRIDE.with(|current| current.set(quantum));
}

/// How many wake calls the driver had seen when it last polled, for the external-wake
/// regression.
#[cfg(test)]
pub(crate) fn wake_calls_at_last_poll() -> u32 {
    WAKE_CALLS_AT_POLL.with(Cell::get)
}

/// Restores the thread's driver depth on return and on unwind.
struct DriverScope;

impl Drop for DriverScope {
    fn drop(&mut self) {
        DRIVER_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// How many drivers this thread is inside, for the composition regression.
#[cfg(test)]
pub(crate) fn driver_depth() -> usize {
    DRIVER_DEPTH.with(Cell::get)
}

/// The deepest driver nesting this thread reached, for the composition regression.
#[cfg(test)]
pub(crate) fn max_driver_depth() -> usize {
    DRIVER_MAX.with(Cell::get)
}

/// The parking waker: a wake flag and the thread it must unpark.
struct Parker {
    wake: AtomicBool,
    thread: std::thread::Thread,
    /// Test-only count of wake calls, so a regression can attribute a re-poll to the waker.
    #[cfg(test)]
    wake_calls: AtomicU32,
}

impl Parker {
    fn new() -> Self {
        Self {
            wake: AtomicBool::new(false),
            thread: std::thread::current(),
            #[cfg(test)]
            wake_calls: AtomicU32::new(0),
        }
    }
}

impl Wake for Parker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        #[cfg(test)]
        self.wake_calls.fetch_add(1, Ordering::SeqCst);
        self.wake.store(true, Ordering::SeqCst);
        self.thread.unpark();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::poll_fn;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    /// No external wake ever arrives: the quantum alone re-polls the future past its deadline.
    #[test]
    fn a_pending_future_without_a_waker_is_repolled_after_the_quantum() {
        let started = Instant::now();
        let mut polls = 0;
        let polls = LocalExecutor::run(poll_fn(|_| {
            polls += 1;
            if started.elapsed() >= Duration::from_millis(25) {
                Poll::Ready(polls)
            } else {
                Poll::Pending
            }
        }));
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(25), "the deadline elapsed");
        assert!(
            elapsed < Duration::from_secs(2),
            "bounded polling does not hang: {elapsed:?}"
        );
        assert!(polls > 1, "the future was polled again while pending");
    }

    /// A wake unparks the parked driver thread, so a future that nothing else can complete still
    /// resumes. The thread parks without a timeout: only the wake releases it.
    #[test]
    fn an_external_wake_unparks_the_driver_thread() {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let parker = Arc::new(Parker::new());
            ready_tx
                .send(Waker::from(Arc::clone(&parker)))
                .expect("hand the waker over");
            while !parker.wake.swap(false, Ordering::SeqCst) {
                std::thread::park();
            }
            done_tx.send(()).expect("answer the wake");
        });

        let waker = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the driver thread started");
        waker.wake();
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the external wake released the parked thread");
    }

    /// The driver hands the future a waker that works from another thread, and with the periodic
    /// quantum pushed far past the completion bound the periodic re-poll cannot be the one that
    /// releases it. Two gates then separate a wake-driven re-poll from anything else: the poll
    /// count before the explicit wake stays at the initial poll, and the completing poll sees a
    /// wake call on the handed-out waker. A park return the platform makes on its own carries no
    /// wake call, so it cannot complete the run: a wake path that does nothing fails on these
    /// counts rather than on a release it happened to observe.
    #[test]
    fn only_an_external_wake_repolls_an_untimed_future() {
        let release = Arc::new(AtomicBool::new(false));
        let polls = Arc::new(AtomicUsize::new(0));
        let (waker_tx, waker_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        let driver = std::thread::spawn({
            let release = Arc::clone(&release);
            let polls = Arc::clone(&polls);
            move || {
                set_poll_quantum(Some(Duration::from_secs(3600)));
                LocalExecutor::run(poll_fn(|context| {
                    // Read the flag first, so the initial poll cannot observe a release the test
                    // only sets after the waker below reaches it.
                    let released = release.load(Ordering::SeqCst);
                    if polls.fetch_add(1, Ordering::SeqCst) == 0 {
                        waker_tx
                            .send(context.waker().clone())
                            .expect("hand the driver's waker out");
                    }
                    if released {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                }));
                done_tx
                    .send((polls.load(Ordering::SeqCst), wake_calls_at_last_poll()))
                    .expect("report the completion");
            }
        });

        let waker = waker_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("run started the future and handed its own waker out");
        release.store(true, Ordering::SeqCst);
        assert_eq!(
            polls.load(Ordering::SeqCst),
            1,
            "the parked driver is re-polled before the explicit wake"
        );
        waker.wake();
        let (polls, wake_calls) = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the external wake released the untimed future");
        driver.join().expect("the driver thread");
        assert_eq!(polls, 2, "one handoff poll and one wake-driven poll");
        assert!(
            wake_calls >= 1,
            "the completing re-poll followed a wake call, not a park return: {polls} polls"
        );
    }

    /// A panic from a nested drive unwinds through both drivers and restores the thread's depth,
    /// so the next top-level run still drives instead of taking the nested path.
    #[test]
    fn a_nested_panic_restores_the_driver_depth() {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            LocalExecutor::run(async {
                // The outer driver is running, so this call takes the nested path.
                LocalExecutor::run(async { panic!("the nested future panics") });
            });
        }));
        assert!(outcome.is_err(), "the nested panic reaches its caller");
        assert_eq!(driver_depth(), 0, "the depth guard restored the thread");
        assert_eq!(
            LocalExecutor::run(async { 7 }),
            7,
            "the next top-level run still drives"
        );
    }
}
