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
#[cfg(test)]
mod test_gate;

pub use authority::TenantRepos;

/// Takes the tenant's one connection, or answers the shared refusal for a contended store.
pub(crate) async fn acquire(
    connection: &mindcore_sqlite::ConnectionHandle,
) -> spoke_operations::SpokeResult<mindcore_sqlite::ConnectionLease> {
    match connection.acquire().await {
        Ok(lease) => spoke_operations::SpokeResult::Ok(lease),
        Err(error) => spoke_operations::spoke_reject(
            spoke_operations::SpokeRejectCode::InternalError,
            format!("the store connection could not be acquired: {error}"),
            None,
        ),
    }
}

/// Run one synchronous Git job for `store` on the host's worker.
///
/// The job owns the ids it reads — a caller clones them into the closure — and it owns the store
/// handle it runs on, so the worker mutates the repository while the awaiting task keeps its own.
/// The answer is the job's own result; a worker that did not finish is the frozen retryable
/// internal refusal, never a store error.
pub(crate) async fn git_job<T: Send + 'static>(
    store: &crate::knowledge::store::GitDocumentStore,
    job: impl FnOnce(&crate::knowledge::store::GitDocumentStore) -> T + Send + 'static,
) -> Result<T, spoke_operations::SpokeReject> {
    let owned = store.clone();
    mindcore_spi::off_caller(store.services(), move || job(&owned))
        .await
        .map_err(host_failure)
}

/// The gate's attempt submission: the store owns revocation when the caller disappears before
/// the credential is installed.
pub(crate) async fn begin_attempt_owned(
    store: &crate::knowledge::store::GitDocumentStore,
) -> Result<
    Result<crate::knowledge::store::PendingAttempt, mindcore_spi::knowledge::KnowledgeError>,
    spoke_operations::SpokeReject,
> {
    store.begin_attempt_owned().await.map_err(host_failure)
}

/// The post-commit step a settlement worker runs before it releases its guards.
pub(crate) type AfterCommit = Box<dyn FnOnce(&mut mindcore_sqlite::ConnectionLease) + Send>;

/// One settlement's guards: the tenant's leased connection and its ownership together.
///
/// They travel as one value into the accepted worker or into the abandonment owner, so neither
/// guard can be left captured only by a callback the host may drop before it starts. The accepted
/// worker opens the fence on that lease, ends it before cleanup and keeps the lease through the
/// settlement's last statement; the exclusion is released last.
pub(crate) struct SettlementGuard {
    pub(crate) lease: mindcore_sqlite::ConnectionLease,
    pub(crate) ownership: crate::knowledge::store::StoreOwnership,
}

impl SettlementGuard {
    /// Hand the whole bundle to the host's executor: return the unopened connection, then release
    /// the ownership — never the other way round, and never on the submitting thread.
    fn abandon(self, services: &mindcore_spi::HostServices) {
        let SettlementGuard { lease, ownership } = self;
        services.completion().abandon(Box::new(move || {
            // No transaction was opened here, so returning the lease is the whole abandonment.
            drop(lease);
            drop(ownership);
        }));
    }
}

/// Run `job` under the tenant's publication fence on the host's worker.
///
/// The settlement bundle — the lease and the tenant's ownership — travels into the job that uses
/// it. The accepted worker opens `BEGIN IMMEDIATE` on the lease before the heads it protects,
/// commits when the work stands and rolls it back otherwise, and it owns the panic path too:
/// cancelling the waiting call cannot release the fence or the exclusion under a running job. The
/// same lease then runs the post-commit step and the settlement's SQL, so nothing reacquires the
/// handle this job is holding. A submission the host never starts abandons the same bundle through
/// `Completion::abandon`: the unopened connection returns and the ownership follows.
///
/// The job is submitted to the host's worker seam, which is what keeps an awaiting caller's
/// runtime free while the worker drives the connection's own SQL worker. A host whose seam runs
/// the job on the calling thread is that host's composition, not a second path here.
/// The answer carries the work's own result and the fence's, so the caller reports each in its own
/// words. `deadline` bounds the fence itself: a `BEGIN` SQLite cannot open before it answers
/// [`mindcore_sqlite::StoreError::FenceTimeout`], and the job is not run.
pub(crate) async fn fenced_job<T, E>(
    services: &mindcore_spi::HostServices,
    guard: SettlementGuard,
    job: impl FnOnce() -> Result<T, E> + Send + 'static,
    after_commit: Option<AfterCommit>,
    deadline: std::time::Instant,
) -> Result<
    (
        Option<Result<T, E>>,
        Result<(), mindcore_sqlite::StoreError>,
    ),
    spoke_operations::SpokeReject,
>
where
    T: Send + 'static,
    E: Send + 'static,
{
    let release_services = services.clone();
    mindcore_spi::off_caller_guarded(
        services,
        guard,
        move |guard| guard.abandon(&release_services),
        move |cancelled: mindcore_spi::Cancelled, guard: SettlementGuard| {
            let SettlementGuard {
                mut lease,
                ownership,
            } = guard;
            let _job_ownership = ownership;
            // The accepted job owns the panic path: `fenced` rolls back and observes that rollback
            // before the unwind leaves this worker.
            let mut answered: Option<Result<T, E>> = None;
            let fenced = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                lease.fenced_until_observed(
                    deadline,
                    |_fence| {
                        let answer = job();
                        let stands = answer.is_ok();
                        answered = Some(answer);
                        stands
                    },
                    |stands| *stands && !cancelled.is_cancelled(),
                )
            }));
            match fenced {
                Ok(Ok((_, terminal))) => {
                    // A post-commit step runs in this same worker, after the fence *committed* and
                    // before the ownership is released: a decided batch's I2 is submitted here, so
                    // a caller that disappears cannot leave the settlement without its receipt. A
                    // rollback — decided, or forced by a cancelled caller — runs none of it.
                    let stands = terminal == mindcore_sqlite::FenceTerminal::Committed
                        && !cancelled.is_cancelled();
                    if stands {
                        if let Some(after_commit) = after_commit {
                            after_commit(&mut lease);
                        }
                    }
                    Ok((answered, Ok(())))
                }
                Ok(Err(error)) => Ok((answered, Err(error))),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        },
    )
    .await
    .map_err(host_failure)?
}

/// Run one SQL-only task on the host's executor and hand its typed answer back.
///
/// This is the seam a worker uses for the SQL half of a cleanup: it blocks the worker (never the
/// executor's own runtime thread) and submits nothing to the `Blocking` queue the worker occupies.
pub(crate) fn on_host<T, F>(
    services: &mindcore_spi::HostServices,
    task: F,
) -> spoke_operations::SpokeResult<T>
where
    T: Send + 'static,
    F: std::future::Future<Output = spoke_operations::SpokeResult<T>> + Send + 'static,
{
    let task: std::pin::Pin<
        Box<dyn std::future::Future<Output = Box<dyn std::any::Any + Send>> + Send>,
    > = Box::pin(async move { Box::new(task.await) as Box<dyn std::any::Any + Send> });
    match services.completion().complete_erased(task) {
        Ok(value) => match value.downcast::<spoke_operations::SpokeResult<T>>() {
            Ok(answer) => *answer,
            Err(_) => {
                panic!("the host completion service answered another type than its job returned")
            }
        },
        Err(_) => spoke_operations::SpokeResult::Reject(spoke_operations::SpokeReject {
            code: spoke_operations::SpokeRejectCode::InternalError,
            message: "the host blocking service failed to finish a job".to_owned(),
            details: Some(serde_json::Map::from_iter([
                ("kind".to_owned(), serde_json::json!("blocking_join_failed")),
                ("retry_class".to_owned(), serde_json::json!("retryable")),
            ])),
        }),
    }
}

/// Compile one document's bytes on the host's worker, handing the bytes back.
///
/// The compiler is pure over bytes the caller already owns: it reads no storage, writes no row and
/// takes no lock, so it is finite work the host's worker runs off the awaiting task. A worker that
/// did not finish answers the typed host refusal, never a flattened compile failure.
pub(crate) async fn compile_on_host(
    services: &mindcore_spi::HostServices,
    bytes: Vec<u8>,
) -> Result<(mindcore_spi::knowledge::Compilation, Vec<u8>), mindcore_spi::knowledge::KnowledgeError>
{
    match mindcore_spi::off_caller(services, move || {
        #[cfg(test)]
        compile_probe::record();
        let compilation = mindcore_spi::knowledge::Compiler::compile(
            &crate::knowledge::CanonicalCompiler,
            &bytes,
        );
        (compilation, bytes)
    })
    .await
    {
        Ok((compilation, bytes)) => compilation.map(|compilation| (compilation, bytes)),
        Err(mindcore_spi::SpiError::Settlement(reject)) => Err(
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

/// The threads one compile job ran on (test evidence only).
#[cfg(test)]
pub(crate) mod compile_probe {
    use std::sync::{LazyLock, Mutex};

    static RAN_ON: LazyLock<Mutex<Vec<std::thread::ThreadId>>> = LazyLock::new(Mutex::default);

    pub(crate) fn record() {
        RAN_ON
            .lock()
            .expect("the compile probe")
            .push(std::thread::current().id());
    }

    pub(crate) fn take() -> Vec<std::thread::ThreadId> {
        std::mem::take(&mut *RAN_ON.lock().expect("the compile probe"))
    }
}

/// The one refusal an assembly whose halves name different host compositions answers.
///
/// A surface, a port, a frame and a handle each carry one composition; two of them disagreeing is a
/// construction defect the host must fix, never a request the caller can retry.
pub(crate) fn composition_refusal() -> spoke_operations::SpokeReject {
    spoke_operations::SpokeReject {
        code: spoke_operations::SpokeRejectCode::InternalError,
        message: "the assembly cannot serve two host compositions".to_owned(),
        details: None,
    }
}

/// Whether `left` and `right` are the same host composition, for an assembly entry to check.
pub fn ensure_same_composition(
    left: &mindcore_spi::HostServices,
    right: &mindcore_spi::HostServices,
) -> spoke_operations::SpokeResult<()> {
    if left.same_composition(right) {
        spoke_operations::SpokeResult::Ok(())
    } else {
        spoke_operations::SpokeResult::Reject(composition_refusal())
    }
}

/// The refusal a host seam that could not answer its job raises: the seam's own typed
/// settlement refusal when it has one, the existing internal failure otherwise.
pub(crate) fn host_failure(error: mindcore_spi::SpiError) -> spoke_operations::SpokeReject {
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use std::future::Future;
    use std::pin::Pin;

    use mindcore_spi::{
        Blocking, BlockingJoin, BlockingOutcome, Completion, DeadlineTimer, HostServices, Timer,
    };

    /// The tests' clock: a real wait on the case's own runtime, so a deadline the production path
    /// consults ends when it would in production.
    struct TestTimer;

    impl Timer for TestTimer {
        fn sleep(&self, duration: Duration) -> DeadlineTimer {
            DeadlineTimer::new(Box::pin(tokio::time::sleep(duration)))
        }
    }

    /// The async executor a test host composes: its own runtime, captured at composition.
    ///
    /// A pooled SQLite fence returns its connection through the pool's runtime, so the worker that
    /// owns the fence drives the completion there instead of looking a runtime up. The worker
    /// threads below are plain `std::thread`s with no runtime context of their own.
    struct HostCompletion {
        handle: tokio::runtime::Handle,
    }

    impl Completion for HostCompletion {
        fn complete(
            &self,
            task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
        ) -> Result<(), BlockingJoin> {
            let (send, recv) = std::sync::mpsc::channel();
            self.handle.spawn(async move {
                let joined = tokio::spawn(task);
                let _ = send.send(joined.await.is_ok());
            });
            match recv.recv() {
                Ok(true) => Ok(()),
                Ok(false) => Err(BlockingJoin::new(Box::new("the completion task panicked"))),
                Err(_) => Err(BlockingJoin::new(Box::new(
                    "the completion executor vanished",
                ))),
            }
        }

        fn complete_erased(
            &self,
            task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
        ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
            let (send, recv) = std::sync::mpsc::channel();
            self.handle.spawn(async move {
                let joined = tokio::spawn(task);
                let _ = send.send(joined.await);
            });
            match recv.recv() {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(_)) => Err(BlockingJoin::new(Box::new("the completion task panicked"))),
                Err(_) => Err(BlockingJoin::new(Box::new(
                    "the completion executor vanished",
                ))),
            }
        }

        fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
            // The host's blocking pool carries the runtime context the pooled connection return
            // needs; this call never waits for the cleanup.
            self.handle.spawn_blocking(cleanup);
        }
    }

    /// The host's executor: one runtime for every case, kept for the process.
    pub(crate) fn host_completion() -> Arc<dyn Completion> {
        static RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> =
            std::sync::LazyLock::new(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("the host completion runtime")
            });
        Arc::new(HostCompletion {
            handle: RUNTIME.handle().clone(),
        })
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
        starts: Arc<std::sync::atomic::AtomicUsize>,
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

        /// How many jobs the worker has started.
        pub(crate) fn starts(&self) -> usize {
            self.starts.load(std::sync::atomic::Ordering::SeqCst)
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
        starts: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Blocking for GatedWorker {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
        ) -> BlockingOutcome<Box<dyn Any + Send>> {
            let started = self.started.clone();
            let released = Arc::clone(&self.released);
            let starts = Arc::clone(&self.starts);
            let (send, recv) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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

    /// A worker that runs its first `pass` jobs and refuses every later one: the deterministic way
    /// to fail a *later* job of one call rather than its first read.
    pub(crate) fn fail_after(pass: usize) -> HostServices {
        struct FailsAfter {
            pass: usize,
            seen: Arc<AtomicUsize>,
        }

        impl Blocking for FailsAfter {
            fn call(
                &self,
                job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn Any + Send>> {
                let seen = self.seen.fetch_add(1, Ordering::SeqCst);
                let outcome = if seen < self.pass {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                        .map_err(BlockingJoin::new)
                } else {
                    drop(job);
                    Err(BlockingJoin::new(Box::new(())))
                };
                BlockingOutcome::new(Box::pin(std::future::ready(outcome)))
            }
        }

        HostServices::new(
            Arc::new(TestTimer),
            Arc::new(FailsAfter {
                pass,
                seen: Arc::default(),
            }),
        )
        .with_completion(host_completion())
    }

    /// The composed value whose every job answers a join failure.
    pub(crate) fn failing() -> HostServices {
        HostServices::new(Arc::new(TestTimer), Arc::new(FailingWorker))
            .with_completion(host_completion())
    }

    /// A composed value whose jobs hold until [`Gate::release`], and the gate itself.
    pub(crate) fn gated() -> (HostServices, Gate) {
        let (started, receiver) = std::sync::mpsc::channel();
        let released = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker = GatedWorker {
            started,
            released: Arc::clone(&released),
            starts: Arc::clone(&starts),
        };
        (
            HostServices::new(Arc::new(TestTimer), Arc::new(worker))
                .with_completion(host_completion()),
            Gate {
                started: Arc::new(Mutex::new(receiver)),
                released,
                starts,
            },
        )
    }

    /// A host with one worker: a job that submits another and waits for it never finishes.
    ///
    /// This is the conformance fixture for "cleanup never resubmits to the queue it runs on": a
    /// nested submission is queued behind the job that is waiting for it, so a regression hangs
    /// instead of passing.
    pub(crate) fn single_slot() -> HostServices {
        single_slot_on(host_completion())
    }

    /// The same one-worker host, completed by the executor `completion` names.
    ///
    /// A current-thread host hands its own runtime here: the worker must still finish, so cleanup
    /// may neither block that executor nor wait for a job queued behind itself.
    pub(crate) fn single_slot_on(completion: Arc<dyn Completion>) -> HostServices {
        struct OneSlot {
            jobs: std::sync::mpsc::Sender<Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>>,
        }

        impl Blocking for OneSlot {
            fn call(
                &self,
                job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn Any + Send>> {
                let (send, recv) = tokio::sync::oneshot::channel();
                let _ = self.jobs.send(Box::new(move || {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                        .map_err(BlockingJoin::new);
                    let _ = send.send(outcome);
                    Box::new(()) as Box<dyn Any + Send>
                }));
                BlockingOutcome::new(Box::pin(async move {
                    match recv.await {
                        Ok(outcome) => outcome,
                        Err(_) => Err(BlockingJoin::new(Box::new(()))),
                    }
                }))
            }
        }

        let (jobs, queue) =
            std::sync::mpsc::channel::<Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>>();
        std::thread::spawn(move || {
            while let Ok(job) = queue.recv() {
                job();
            }
        });
        HostServices::new(Arc::new(TestTimer), Arc::new(OneSlot { jobs }))
            .with_completion(completion)
    }

    /// The calling runtime as this host's completion executor.
    pub(crate) fn current_completion() -> Arc<dyn Completion> {
        Arc::new(HostCompletion {
            handle: tokio::runtime::Handle::current(),
        })
    }

    /// The same worker with the inline completion driver still installed: a host that runs jobs on
    /// its own threads but supplies no executor of its own.
    pub(crate) fn threaded_inline() -> (HostServices, Arc<Mutex<Vec<std::thread::ThreadId>>>) {
        let ran_on = Arc::new(Mutex::new(Vec::new()));
        let worker = ThreadWorker {
            ran_on: Arc::clone(&ran_on),
        };
        (
            HostServices::new(Arc::new(TestTimer), Arc::new(worker)),
            ran_on,
        )
    }

    /// The composed value and the threads its jobs ran on, in submission order.
    pub(crate) fn threaded() -> (HostServices, Arc<Mutex<Vec<std::thread::ThreadId>>>) {
        let ran_on = Arc::new(Mutex::new(Vec::new()));
        let worker = ThreadWorker {
            ran_on: Arc::clone(&ran_on),
        };
        (
            HostServices::new(Arc::new(TestTimer), Arc::new(worker))
                .with_completion(host_completion()),
            ran_on,
        )
    }

    /// Writes one document metadata row on the tenant's own fence.
    ///
    /// `entry::review::write_document_metadata` still speaks the removed pool and has no production
    /// caller; its owned form is the same transaction a test opens here on the tenant's lease.
    pub(crate) fn write_document_metadata(
        connection: &mindcore_sqlite::ConnectionHandle,
        collection: &str,
        entry: spoke_schemas::KnowledgeEntry,
    ) -> spoke_operations::SpokeResult<()> {
        let mut lease = match mindcore_sqlite::LocalExecutor::run(connection.acquire()) {
            Ok(lease) => lease,
            Err(error) => {
                return spoke_operations::spoke_reject(
                    spoke_operations::SpokeRejectCode::InternalError,
                    format!("the metadata row's lease could not be taken: {error}"),
                    None,
                )
            }
        };
        let written = lease.fenced_until(
            std::time::Instant::now() + std::time::Duration::from_secs(5),
            |fence| {
                mindcore_sqlite::LocalExecutor::run(
                    crate::spoke::entry::review::write_document_metadata_in(
                        fence, collection, entry,
                    ),
                )
            },
            |answer| matches!(answer, spoke_operations::SpokeResult::Ok(_)),
        );
        match written {
            Ok(answer) => answer,
            Err(error) => spoke_operations::spoke_reject(
                spoke_operations::SpokeRejectCode::InternalError,
                format!("the metadata row's fence could not be completed: {error}"),
                None,
            ),
        }
    }
}
