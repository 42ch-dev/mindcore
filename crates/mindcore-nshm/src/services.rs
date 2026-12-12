//! The host execution seams one client composes: Native Shell's worker pool and timer.
//!
//! The store, the tenant repository cache and every Mind handle opened over them run on this one
//! value, so the composition check at handle open names a single authority and no second runtime
//! is invented beside the engine's.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use mindcore_runtime::{
    Blocking, BlockingJoin, BlockingOutcome, DeadlineTimer, HostServices, Timer,
};
use nsh_core::prelude::{blocking, timer};

/// The runtime-free default a host without its own engine would use, replaced by [`host_services`].
pub(crate) fn host_services() -> HostServices {
    HostServices::new(Arc::new(NativeTimer), Arc::new(NativeWorker))
}

/// Deadline waits on the engine's own timer, which wakes the task on the engine thread.
struct NativeTimer;

impl Timer for NativeTimer {
    fn sleep(&self, duration: Duration) -> DeadlineTimer {
        DeadlineTimer::new(Box::pin(timer(duration)))
    }
}

/// Finite blocking work on the engine's worker threads: submitted now, settled by the returned
/// future, and a job that panicked keeps its payload as the join failure.
struct NativeWorker;

impl Blocking for NativeWorker {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>> {
        let joined = blocking(job);
        BlockingOutcome::new(Box::pin(async move {
            joined
                .await
                .map_err(|error| BlockingJoin::new(error.into_panic()))
        }))
    }
}
