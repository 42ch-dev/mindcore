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
