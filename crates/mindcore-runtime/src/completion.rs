//! The runtime's own completion seam: the async executor a pooled host hands its fences to.
//!
//! A pooled SQLite transaction returns its connection through the runtime that owns the pool, so
//! the worker that owns the fence must not complete it on a bare thread. The host captures its
//! handle at composition and this value drives the task there; the library never looks a runtime
//! up.

use std::future::Future;
use std::pin::Pin;

use mindcore_spi::{BlockingJoin, Completion};

/// The async executor of a Tokio host, captured once at composition.
pub struct TokioCompletion {
    handle: tokio::runtime::Handle,
}

impl TokioCompletion {
    /// Compose the executor of the runtime this call runs on: the host's own start-up.
    pub fn current() -> Self {
        Self {
            handle: tokio::runtime::Handle::current(),
        }
    }

    /// Compose an explicit handle a host kept from its start-up.
    pub fn new(handle: tokio::runtime::Handle) -> Self {
        Self { handle }
    }
}

impl Completion for TokioCompletion {
    fn complete(
        &self,
        task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
    ) -> Result<(), BlockingJoin> {
        // The task is spawned on the host's runtime and this worker thread waits for its join: the
        // runtime owns the connection return, the worker only owns the decision.
        let (send, recv) = std::sync::mpsc::channel();
        self.handle.spawn(async move {
            let joined = tokio::spawn(task);
            let _ = send.send(joined.await.is_ok());
        });
        match recv.recv() {
            Ok(true) => Ok(()),
            Ok(false) => Err(BlockingJoin::new(Box::new("the completion task panicked"))),
            Err(_) => Err(BlockingJoin::new(Box::new(
                "the completion executor vanished before the task finished",
            ))),
        }
    }

    fn complete_erased(
        &self,
        task: std::pin::Pin<
            Box<dyn std::future::Future<Output = Box<dyn std::any::Any + Send>> + Send + 'static>,
        >,
    ) -> Result<Box<dyn std::any::Any + Send>, BlockingJoin> {
        let (send, recv) = std::sync::mpsc::channel();
        self.handle.spawn(async move {
            let joined = tokio::spawn(task);
            let _ = send.send(joined.await);
        });
        match recv.recv() {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => Err(BlockingJoin::new(Box::new("the completion task panicked"))),
            Err(_) => Err(BlockingJoin::new(Box::new(
                "the completion executor vanished before the task finished",
            ))),
        }
    }

    fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
        // Scheduled on the host's blocking pool: it carries the runtime context a pooled
        // transaction's connection return needs, and this call never waits for it.
        self.handle.spawn_blocking(cleanup);
    }
}
