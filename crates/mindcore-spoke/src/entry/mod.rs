//! The write entry: per-tenant storage handles and the state machines that drive a write through
//! the bare-Git store.

pub mod activation;
pub mod authority;
pub mod batch;
pub mod catchup;
pub mod container;
pub mod deps;
pub mod evidence;
pub mod export;
pub mod gate;
pub mod intent;
pub mod rebuild;
pub mod receipt;
pub mod review;
pub mod routing;
pub mod split;
pub mod sweep;

pub use authority::TenantRepos;

/// Run one synchronous Git job for `store` on the host's worker.
///
/// The job owns the ids it reads — a caller clones them into the closure — and it owns the store
/// handle it runs on, so the worker mutates the repository while the awaiting task keeps its own.
/// The answer is the job's own result; a worker that did not finish is the frozen retryable
/// internal refusal, never a store error.
pub(crate) async fn git_job<T: Send + 'static>(
    store: &mindcore_knowledge::store::GitDocumentStore,
    job: impl FnOnce(&mindcore_knowledge::store::GitDocumentStore) -> T + Send + 'static,
) -> Result<T, spoke_operations::SpokeReject> {
    let owned = store.clone();
    mindcore_spi::off_caller(store.services(), move || job(&owned))
        .await
        .map_err(host_failure)
}

/// Run `job` under the tenant's publication fence on the host's worker.
///
/// The fence travels into the job, where the worker takes completion over: it commits the fence
/// when the work stands and rolls it back otherwise — before the connection is let go — so
/// cancelling the waiting call neither releases the fence under a running job nor leaves the
/// connection stranded. A host that never starts the job leaves the unowned fence to the awaiting
/// side, whose drop queues the rollback on the connection's own runtime instead of blocking the
/// caller. The answer carries the work's own result and the completion's, so the caller reports
/// each in its own words.
pub(crate) async fn fenced_job<T, E>(
    services: &mindcore_spi::HostServices,
    fence: mindcore_sqlite::Fence,
    job: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<(Result<T, E>, Result<(), sqlx::Error>), spoke_operations::SpokeReject>
where
    T: Send + 'static,
    E: Send + 'static,
{
    mindcore_spi::off_caller_owned(services, move |cancelled: mindcore_spi::Cancelled| {
        let mut fence = fence.owned();
        let answer = job();
        let completion = fence.complete(answer.is_ok() && !cancelled.is_cancelled());
        (answer, completion)
    })
    .await
    .map_err(host_failure)
}

/// The refusal a host seam that could not answer its job raises: the seam's own typed
/// settlement refusal when it has one, the existing internal failure otherwise.
fn host_failure(error: mindcore_spi::SpiError) -> spoke_operations::SpokeReject {
    match error {
        mindcore_spi::SpiError::Settlement(reject) => reject,
        error => spoke_operations::SpokeReject {
            code: spoke_operations::SpokeRejectCode::InternalError,
            message: format!("the host blocking service failed: {error}"),
            details: None,
        },
    }
}

/// The host seams a test composes when it must observe where work runs.
#[cfg(test)]
pub(crate) mod host_fixture {
    use std::any::Any;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use mindcore_spi::{
        Blocking, BlockingJoin, BlockingOutcome, DeadlineTimer, HostServices, Timer,
    };

    /// A timer no deadline in these cases waits on.
    struct NeverTimer;

    impl Timer for NeverTimer {
        fn sleep(&self, _duration: Duration) -> DeadlineTimer {
            DeadlineTimer::new(Box::pin(std::future::pending()))
        }
    }

    /// The runtime a host worker runs under.
    ///
    /// A pooled SQLite fence returns its connection through the driver's runtime when the worker
    /// completes it — exactly what the daemon's blocking pool provides — so a test host's own
    /// thread enters one too.
    fn host_worker_context() -> tokio::runtime::EnterGuard<'static> {
        static RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> =
            std::sync::LazyLock::new(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .expect("the host worker runtime")
            });
        RUNTIME.enter()
    }

    /// One thread per job, and the thread each job ran on.
    struct ThreadWorker {
        ran_on: Arc<Mutex<Vec<std::thread::ThreadId>>>,
    }

    impl Blocking for ThreadWorker {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            let ran_on = Arc::clone(&self.ran_on);
            let (send, recv) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let _context = host_worker_context();
                ran_on
                    .lock()
                    .expect("worker record")
                    .push(std::thread::current().id());
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                    .map_err(BlockingJoin::new);
                let _ = send.send(outcome);
            });
            BlockingOutcome::new(Box::pin(async move {
                match recv.await {
                    Ok(outcome) => outcome,
                    Err(_) => Err(BlockingJoin::new(Box::new(()))),
                }
            }))
        }
    }

    /// A worker whose jobs wait for the test: the submission is observable, and the job
    /// finishes only when the test releases it.
    #[derive(Clone)]
    pub(crate) struct Gate {
        started: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
        released: Arc<(Mutex<bool>, std::sync::Condvar)>,
    }

    impl Gate {
        /// Wait up to `timeout` for one submitted job to start.
        pub(crate) fn wait_started(&self, timeout: Duration) -> bool {
            self.started
                .lock()
                .expect("gate")
                .recv_timeout(timeout)
                .is_ok()
        }

        /// Let every waiting job run.
        pub(crate) fn release(&self) {
            let (lock, wake) = &*self.released;
            *lock.lock().expect("gate") = true;
            wake.notify_all();
        }
    }

    struct GatedWorker {
        started: std::sync::mpsc::Sender<()>,
        released: Arc<(Mutex<bool>, std::sync::Condvar)>,
    }

    impl Blocking for GatedWorker {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            let started = self.started.clone();
            let released = Arc::clone(&self.released);
            let (send, recv) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let _context = host_worker_context();
                let _ = started.send(());
                {
                    let (lock, wake) = &*released;
                    let mut done = lock.lock().expect("gate");
                    while !*done {
                        done = wake.wait(done).expect("gate");
                    }
                }
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                    .map_err(BlockingJoin::new);
                let _ = send.send(outcome);
            });
            BlockingOutcome::new(Box::pin(async move {
                match recv.await {
                    Ok(outcome) => outcome,
                    Err(_) => Err(BlockingJoin::new(Box::new(()))),
                }
            }))
        }
    }

    /// A worker whose every job fails to finish: the seam's join failure.
    struct FailingWorker;

    impl Blocking for FailingWorker {
        fn call(
            &self,
            _job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            BlockingOutcome::new(Box::pin(std::future::ready(Err(BlockingJoin::new(
                Box::new(()),
            )))))
        }
    }

    /// The composed value whose every job answers a join failure.
    pub(crate) fn failing() -> HostServices {
        HostServices::new(Arc::new(NeverTimer), Arc::new(FailingWorker))
    }

    /// A composed value whose jobs hold until [`Gate::release`], and the gate itself.
    pub(crate) fn gated() -> (HostServices, Gate) {
        let (started, receiver) = std::sync::mpsc::channel();
        let released = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let worker = GatedWorker {
            started,
            released: Arc::clone(&released),
        };
        (
            HostServices::new(Arc::new(NeverTimer), Arc::new(worker)),
            Gate {
                started: Arc::new(Mutex::new(receiver)),
                released,
            },
        )
    }

    /// The composed value and the threads its jobs ran on, in submission order.
    pub(crate) fn threaded() -> (HostServices, Arc<Mutex<Vec<std::thread::ThreadId>>>) {
        let ran_on = Arc::new(Mutex::new(Vec::new()));
        let worker = ThreadWorker {
            ran_on: Arc::clone(&ran_on),
        };
        (
            HostServices::new(Arc::new(NeverTimer), Arc::new(worker)),
            ran_on,
        )
    }
}
