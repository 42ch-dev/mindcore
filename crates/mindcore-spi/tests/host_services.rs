//! The host service contract as a consumer sees it: a composed timer that ends a
//! deadline, a composed worker that runs a job off the awaiting thread, and the
//! join payload a host keeps unformatted.
//!
//! Everything here drives the public surface only and never enters a runtime:
//! each wait is polled by the test itself, which is what a bare synchronous host
//! does.

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use mindcore_spi::{
    off_caller, off_caller_owned, Blocking, BlockingJoin, BlockingOutcome, Cancelled,
    DeadlineTimer, HostServices, Timer,
};

/// A bare poll loop: poll, and while still pending wait a millisecond and poll
/// again. No executor, no waker delivery, so a timer that only reads a clock is
/// enough.
fn drive<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    let started = Instant::now();
    loop {
        if let Poll::Ready(outcome) = future.as_mut().poll(&mut context) {
            return outcome;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the bare loop must not wait forever"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn the_single_threaded_timer_ends_a_deadline_without_a_thread_or_a_wake() {
    let services = HostServices::single_threaded();
    let mut timer = services.timer().sleep(Duration::from_millis(25));
    let started = Instant::now();
    let elapsed = drive(std::future::poll_fn(move |cx| {
        if timer.poll(cx).is_ready() {
            Poll::Ready(started.elapsed())
        } else {
            Poll::Pending
        }
    }));
    assert!(
        elapsed >= Duration::from_millis(25),
        "the timer cannot fire early: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "the timer fires once its deadline passed: {elapsed:?}"
    );
}

#[test]
fn a_composed_timer_is_the_one_the_services_hand_out() {
    /// A host timer that is already expired: the composition, not the crate,
    /// decides when a deadline ends.
    struct Expired;

    impl Timer for Expired {
        fn sleep(&self, _duration: Duration) -> DeadlineTimer {
            DeadlineTimer::new(Box::pin(std::future::ready(())))
        }
    }

    let services = HostServices::new(Arc::new(Expired), Arc::new(ThreadWorker));
    let mut timer = services.timer().sleep(Duration::from_secs(3600));
    drive(std::future::poll_fn(move |cx| timer.poll(cx)));
}

/// A host worker: each job runs on its own thread and a panic comes back as the
/// payload it was, never as text.
struct ThreadWorker;

impl Blocking for ThreadWorker {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>> {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            let _ = sender.send(outcome.map_err(BlockingJoin::new));
        });
        BlockingOutcome::new(Box::pin(std::future::poll_fn(move |_| {
            match receiver.try_recv() {
                Ok(outcome) => Poll::Ready(outcome),
                Err(mpsc::TryRecvError::Empty) => Poll::Pending,
                Err(mpsc::TryRecvError::Disconnected) => Poll::Ready(Err(BlockingJoin::new(
                    Box::new("the worker thread vanished"),
                ))),
            }
        })))
    }
}

/// The timer the worker cases compose: its waits never end, so the job's own
/// answer is what the test reads.
fn pending_timer() -> &'static HostServices {
    static SERVICES: std::sync::LazyLock<HostServices> = std::sync::LazyLock::new(|| {
        HostServices::new(Arc::new(PendingTimer), Arc::new(ThreadWorker))
    });
    &SERVICES
}

struct PendingTimer;

impl Timer for PendingTimer {
    fn sleep(&self, _duration: Duration) -> DeadlineTimer {
        DeadlineTimer::new(Box::pin(std::future::pending()))
    }
}

#[test]
fn a_composed_worker_runs_the_job_off_the_awaiting_thread() {
    let services = pending_timer();
    let caller = thread::current().id();
    let worker = Arc::new(Mutex::new(None));
    let observed = Arc::clone(&worker);
    let outcome = drive(
        services
            .blocking()
            .call(Box::new(move || {
                *observed.lock().expect("worker slot") = Some(thread::current().id());
                Box::new(7_u32) as Box<dyn Any + Send>
            }))
            .into_future(),
    );
    let value = outcome
        .unwrap_or_else(|_| panic!("the composed worker finishes the job"))
        .downcast::<u32>()
        .expect("the job's own value comes back unchanged");
    assert_eq!(*value, 7);
    let worker = worker.lock().expect("worker slot").expect("the job ran");
    assert_ne!(
        worker, caller,
        "the job runs off the awaiting caller's thread"
    );
}

#[test]
fn a_worker_panic_comes_back_as_its_payload() {
    let services = pending_timer();
    let outcome = drive(
        services
            .blocking()
            .call(Box::new(|| -> Box<dyn Any + Send> {
                panic!("the job failed")
            }))
            .into_future(),
    );
    let join = match outcome {
        Ok(_) => panic!("a panicking job did not finish"),
        Err(join) => join,
    };
    assert_eq!(
        join.downcast::<&str>().expect("the payload, unformatted"),
        "the job failed"
    );
}

/// The inline seam runs finite work where it was submitted and answers ready.
#[test]
fn the_single_threaded_worker_runs_inline() {
    let services = HostServices::single_threaded();
    let runs = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&runs);
    let caller = thread::current().id();
    let outcome = drive(
        services
            .blocking()
            .call(Box::new(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                Box::new(thread::current().id()) as Box<dyn Any + Send>
            }))
            .into_future(),
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(
        *outcome
            .unwrap_or_else(|_| panic!("inline work answers"))
            .downcast::<thread::ThreadId>()
            .expect("the caller's own thread id"),
        caller
    );
}

/// The default worker contains a panicking job: the caller reads a join failure,
/// never an unwind through its own stack.
#[test]
fn the_single_threaded_worker_answers_a_panic_as_a_join_failure() {
    let services = HostServices::single_threaded();
    let outcome = drive(
        services
            .blocking()
            .call(Box::new(|| -> Box<dyn Any + Send> {
                panic!("inline work failed")
            }))
            .into_future(),
    );
    let join = match outcome {
        Ok(_) => panic!("a panicking job did not finish"),
        Err(join) => join,
    };
    assert_eq!(
        join.downcast::<&str>().expect("the payload, unformatted"),
        "inline work failed"
    );
}

/// The composed value is one handle: a clone names the same two seams.
#[test]
fn a_cloned_handle_keeps_the_composed_seams() {
    let services = pending_timer().clone();
    let caller = thread::current().id();
    let outcome = drive(
        services
            .blocking()
            .call(Box::new(move || {
                Box::new(thread::current().id()) as Box<dyn Any + Send>
            }))
            .into_future(),
    );
    assert_ne!(
        *outcome
            .unwrap_or_else(|_| panic!("the cloned handle answers"))
            .downcast::<thread::ThreadId>()
            .expect("a thread id"),
        caller
    );
}

/// A worker that answers another type than its job returned is a host contract violation, not a
/// workflow refusal: the seam fails loudly instead of telling the caller to retry a broken host.
#[test]
fn a_worker_answering_another_type_is_a_contract_violation() {
    struct WrongType;

    impl Blocking for WrongType {
        fn call(
            &self,
            _job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            BlockingOutcome::new(Box::pin(std::future::ready(Ok(
                Box::new("not a number") as Box<dyn Any + Send>
            ))))
        }
    }

    let services = HostServices::new(Arc::new(PendingTimer), Arc::new(WrongType));
    let violation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drive(off_caller::<u32>(&services, || 7))
    }));
    assert!(
        violation.is_err(),
        "a downcast mismatch must not become a retryable join failure"
    );
}

/// Compile-time: the deadline wait and a submitted job cross a `Send` boundary,
/// and the timer needs no `Sync` future.
#[test]
fn the_service_values_cross_a_send_boundary() {
    fn assert_send<T: Send>(_: &T) {}
    let services = HostServices::single_threaded();
    let timer: Pin<Box<DeadlineTimer>> = Box::pin(services.timer().sleep(Duration::ZERO));
    assert_send(&timer);
    let outcome: BlockingOutcome<Box<dyn Any + Send>> = services
        .blocking()
        .call(Box::new(|| Box::new(1_u32) as Box<dyn Any + Send>));
    assert_send(&outcome);
}

/// A worker that starts the job at once and holds it until the test releases it.
struct HeldWorker {
    released: Arc<(Mutex<bool>, std::sync::Condvar)>,
    started: Arc<AtomicUsize>,
}

impl Blocking for HeldWorker {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>> {
        let released = Arc::clone(&self.released);
        let started = Arc::clone(&self.started);
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            started.fetch_add(1, Ordering::SeqCst);
            {
                let (lock, wake) = &*released;
                let mut done = lock.lock().expect("the release gate");
                while !*done {
                    done = wake.wait(done).expect("the release gate");
                }
            }
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            let _ = sender.send(outcome.map_err(BlockingJoin::new));
        });
        BlockingOutcome::new(Box::pin(std::future::poll_fn(move |_| {
            match receiver.try_recv() {
                Ok(outcome) => Poll::Ready(outcome),
                Err(mpsc::TryRecvError::Empty) => Poll::Pending,
                Err(mpsc::TryRecvError::Disconnected) => Poll::Ready(Err(BlockingJoin::new(
                    Box::new("the worker thread vanished"),
                ))),
            }
        })))
    }
}

/// Q01-AC10: dropping the awaiting future only raises the cancellation mark. The
/// drop returns while the job is still held, and the job — which owns whatever the
/// caller would otherwise release — reads the mark when it finishes.
#[test]
fn a_dropped_awaiting_future_marks_the_job_cancelled_without_waiting() {
    let released = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let started = Arc::new(AtomicUsize::new(0));
    let services = HostServices::new(
        Arc::new(PendingTimer),
        Arc::new(HeldWorker {
            released: Arc::clone(&released),
            started: Arc::clone(&started),
        }),
    );
    let saw_cancelled = Arc::new(Mutex::new(None));
    let observed = Arc::clone(&saw_cancelled);
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = Box::pin(off_caller_owned(&services, move |cancelled: Cancelled| {
        *observed.lock().expect("the cancellation record") = Some(cancelled.is_cancelled());
    }));
    assert!(
        matches!(future.as_mut().poll(&mut context), Poll::Pending),
        "the submitted job has not finished"
    );
    for _ in 0..2000 {
        if started.load(Ordering::SeqCst) == 1 {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        started.load(Ordering::SeqCst),
        1,
        "the job starts at submission, not when its result is polled again"
    );

    let began = Instant::now();
    drop(future);
    assert!(
        began.elapsed() < Duration::from_millis(500),
        "cancelling waits for the job instead of marking it: {:?}",
        began.elapsed()
    );

    {
        let (lock, wake) = &*released;
        *lock.lock().expect("the release gate") = true;
        wake.notify_all();
    }
    for _ in 0..2000 {
        if saw_cancelled
            .lock()
            .expect("the cancellation record")
            .is_some()
        {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        *saw_cancelled.lock().expect("the cancellation record"),
        Some(true),
        "the job saw the cancellation its caller raised"
    );
}

/// Q01-AC12: the seam submits the job inside the awaiting future's first poll — the job has
/// started before that poll returns, and no second poll is needed to make it run. Eager
/// submission itself is the host's obligation (see `Blocking::call`); what this pins is that
/// the seam never defers the submission into the returned future.
#[test]
fn a_submitted_job_starts_inside_the_awaiting_future_s_first_poll() {
    /// Records each submission and starts the job on its own thread before `call` returns.
    struct RecordingWorker {
        started: Arc<AtomicUsize>,
    }

    impl Blocking for RecordingWorker {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            let (sender, receiver) = mpsc::channel();
            let started = Arc::clone(&self.started);
            let worker = Arc::clone(&self.started);
            thread::spawn(move || {
                worker.fetch_add(1, Ordering::SeqCst);
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                let _ = sender.send(outcome.map_err(BlockingJoin::new));
            });
            // `call` returns only once the job runs, so the flag is the submission's own fact.
            for _ in 0..2000 {
                if started.load(Ordering::SeqCst) == 1 {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            BlockingOutcome::new(Box::pin(std::future::poll_fn(move |_| {
                match receiver.try_recv() {
                    Ok(outcome) => Poll::Ready(outcome),
                    Err(mpsc::TryRecvError::Empty) => Poll::Pending,
                    Err(mpsc::TryRecvError::Disconnected) => Poll::Ready(Err(BlockingJoin::new(
                        Box::new("the worker thread vanished"),
                    ))),
                }
            })))
        }
    }

    let started = Arc::new(AtomicUsize::new(0));
    let services = HostServices::new(
        Arc::new(PendingTimer),
        Arc::new(RecordingWorker {
            started: Arc::clone(&started),
        }),
    );
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = std::pin::pin!(off_caller_owned(&services, |_cancelled: Cancelled| ()));
    let _ = future.as_mut().poll(&mut context);
    assert_eq!(
        started.load(Ordering::SeqCst),
        1,
        "the seam submitted the job in its first poll, not in a later one"
    );
}

/// Q01-AC33: the erased completion channel returns the task's value to the waiting worker,
/// answers a panic as a join payload, and leaves the unit channel unchanged.
#[test]
fn complete_erased_returns_the_task_value() {
    let services = HostServices::single_threaded();
    let value = match services
        .completion()
        .complete_erased(Box::pin(async { Box::new(7_u32) as Box<dyn Any + Send> }))
    {
        Ok(value) => value,
        Err(_) => panic!("the driver runs the task"),
    };
    assert_eq!(
        *value.downcast::<u32>().expect("the task's own value"),
        7,
        "the erased channel hands the value back unchanged"
    );

    let panicked = services
        .completion()
        .complete_erased(Box::pin(async { panic!("the completion task failed") }));
    assert!(
        panicked.is_err(),
        "a panicking completion task is a join payload"
    );

    // The unit channel keeps its behavior.
    assert!(
        services
            .completion()
            .complete(Box::pin(std::future::ready(())))
            .is_ok(),
        "the unit completion path is unchanged"
    );
}

/// Q01-AC41: the shared guard slot's `Drop` is the one ownership transfer. A host that drops the
/// queued callback without running it abandons the guard exactly once, on the host's completion
/// seam, and the cleanup closure runs there — no eager host is required.
#[test]
fn a_dropped_queued_callback_abandons_the_guard_once() {
    struct Dropping;
    impl Blocking for Dropping {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            // The host loses the callback: it answers a join instead of running it.
            drop(job);
            BlockingOutcome::new(Box::pin(std::future::ready(Err(BlockingJoin::new(
                Box::new(()),
            )))))
        }
    }

    struct Recorder {
        abandoned: Arc<AtomicUsize>,
    }
    impl mindcore_spi::Completion for Recorder {
        fn complete(
            &self,
            _task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            Err(BlockingJoin::new(Box::new("unused")))
        }
        fn complete_erased(
            &self,
            _task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            Err(BlockingJoin::new(Box::new("unused")))
        }
        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            self.abandoned.fetch_add(1, Ordering::SeqCst);
            cleanup();
        }
    }

    let abandoned = Arc::new(AtomicUsize::new(0));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let services = HostServices::new(Arc::new(PendingTimer), Arc::new(Dropping)).with_completion(
        Arc::new(Recorder {
            abandoned: Arc::clone(&abandoned),
        }),
    );
    let guard = Arc::clone(&cleaned);
    let refused = drive(mindcore_spi::off_caller_guarded(
        &services,
        guard,
        move |guard| {
            guard.fetch_add(1, Ordering::SeqCst);
        },
        move |_cancelled: Cancelled, _guard: Arc<AtomicUsize>| unreachable!("the host drops it"),
    ));
    assert!(
        refused.is_err(),
        "a host that lost the callback answers a join refusal"
    );
    assert_eq!(
        abandoned.load(Ordering::SeqCst),
        1,
        "the guard is transferred to the host exactly once"
    );
    assert_eq!(
        cleaned.load(Ordering::SeqCst),
        1,
        "the cleanup ran once, with the guard"
    );
}

/// Q01-AC41: the window the QC seat named — the caller is cancelled while the callback is queued,
/// then the host drops the callback. The guard is abandoned exactly once, by the drop that is last.
#[test]
fn a_cancelled_caller_then_a_dropped_callback_abandons_the_guard_once() {
    type Queued = Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>;
    struct Held {
        queued: Arc<Mutex<Option<Queued>>>,
    }
    impl Blocking for Held {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            *self.queued.lock().expect("the held callback") = Some(job);
            BlockingOutcome::new(Box::pin(std::future::pending()))
        }
    }

    struct Recorder {
        abandoned: Arc<AtomicUsize>,
    }
    impl mindcore_spi::Completion for Recorder {
        fn complete(
            &self,
            _task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            Err(BlockingJoin::new(Box::new("unused")))
        }
        fn complete_erased(
            &self,
            _task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            Err(BlockingJoin::new(Box::new("unused")))
        }
        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            self.abandoned.fetch_add(1, Ordering::SeqCst);
            cleanup();
        }
    }

    let queued = Arc::new(Mutex::new(None));
    let abandoned = Arc::new(AtomicUsize::new(0));
    let cleaned = Arc::new(AtomicUsize::new(0));
    let services = HostServices::new(
        Arc::new(PendingTimer),
        Arc::new(Held {
            queued: Arc::clone(&queued),
        }),
    )
    .with_completion(Arc::new(Recorder {
        abandoned: Arc::clone(&abandoned),
    }));
    let cleaned_guard = Arc::clone(&cleaned);
    let mut future = Box::pin(mindcore_spi::off_caller_guarded(
        &services,
        cleaned_guard,
        move |guard| {
            guard.fetch_add(1, Ordering::SeqCst);
        },
        move |_cancelled: Cancelled, _guard: Arc<AtomicUsize>| unreachable!("never runs"),
    ));
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    assert!(
        matches!(future.as_mut().poll(&mut context), Poll::Pending),
        "the caller waits for the queued job"
    );
    drop(future);
    assert_eq!(
        abandoned.load(Ordering::SeqCst),
        0,
        "the frame's copy does not abandon while the callback still owns the guard"
    );
    // The host now loses the queued callback: its drop is the last owner, and it abandons.
    drop(queued.lock().expect("the held callback").take());
    assert_eq!(
        abandoned.load(Ordering::SeqCst),
        1,
        "the last owner transfers the guard exactly once"
    );
    assert_eq!(
        cleaned.load(Ordering::SeqCst),
        1,
        "the cleanup ran once, with the guard"
    );
}

/// Q01-AC41: a job that took the guard owns it, so no abandonment happens and a later drop of the
/// callback is inert.
#[test]
fn an_accepted_job_never_abandons_its_guard() {
    let abandoned = Arc::new(AtomicUsize::new(0));
    struct Recorder {
        abandoned: Arc<AtomicUsize>,
    }
    impl mindcore_spi::Completion for Recorder {
        fn complete(
            &self,
            _task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            Err(BlockingJoin::new(Box::new("unused")))
        }
        fn complete_erased(
            &self,
            _task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            Err(BlockingJoin::new(Box::new("unused")))
        }
        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            self.abandoned.fetch_add(1, Ordering::SeqCst);
            cleanup();
        }
    }

    let services = HostServices::new(Arc::new(PendingTimer), Arc::new(ThreadWorker))
        .with_completion(Arc::new(Recorder {
            abandoned: Arc::clone(&abandoned),
        }));
    let taken = drive(mindcore_spi::off_caller_guarded(
        &services,
        Arc::new(AtomicUsize::new(0)),
        |_guard: Arc<AtomicUsize>| unreachable!("the job owns it"),
        |_cancelled: Cancelled, guard: Arc<AtomicUsize>| guard.fetch_add(1, Ordering::SeqCst),
    ));
    // `fetch_add` answers the count before the increment, so the job saw the fresh guard.
    assert_eq!(taken, Ok(0), "the accepted job ran with its guard");
    assert_eq!(
        abandoned.load(Ordering::SeqCst),
        0,
        "an accepted job owns its guard; nothing abandons it"
    );
}

/// Q01-AC33: the capability a release routes on — the inline driver has no executor of its own,
/// and only an explicitly installed completion changes that.
#[test]
fn the_completion_capability_names_the_inline_driver() {
    struct Unused;
    impl mindcore_spi::Completion for Unused {
        fn complete(
            &self,
            _task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            Err(BlockingJoin::new(Box::new("unused")))
        }
        fn complete_erased(
            &self,
            _task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            Err(BlockingJoin::new(Box::new("unused")))
        }
        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            cleanup();
        }
    }

    assert!(HostServices::single_threaded().completion_is_inline());
    let bare = HostServices::new(Arc::new(PendingTimer), Arc::new(ThreadWorker));
    assert!(
        bare.completion_is_inline(),
        "composing a clock and a worker leaves the inline driver"
    );
    let composed = bare.with_completion(Arc::new(Unused));
    assert!(
        !composed.completion_is_inline(),
        "an installed executor is not the inline driver"
    );
}
