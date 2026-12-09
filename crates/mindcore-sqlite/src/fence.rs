//! The publication fence a host worker completes itself.
//!
//! A fence is the tenant's one `BEGIN IMMEDIATE`, and it is moved into the job that uses it. The
//! submitting side holds the unowned [`Fence`]: a host that refuses the job releases it through
//! `Completion::abandon`, and a fence that ends unstarted is handed to the same executor by its
//! drop, so neither path blocks the awaiting task on the pooled connection. The worker that takes
//! the job over calls [`Fence::owned`], and completion belongs to it from then on: it commits the
//! fence when the work stands, rolls it back otherwise, and an early return rolls it back too.
//! Completion runs on the host's executor because a pooled transaction's connection returns
//! through the driver's runtime; a worker thread with no such runtime would strand it. A task that
//! panicked is a host contract failure, never a silent success.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use sqlx::{Sqlite, Transaction};

use mindcore_spi::{HostServices, WorkerRegistration};

/// One held transaction, before the worker that runs the job owns its completion.
pub struct Fence {
    transaction: Option<Transaction<'static, Sqlite>>,
    services: HostServices,
}

impl Fence {
    /// Own `transaction` as this job's fence, not yet owned by a worker.
    pub fn new(transaction: Transaction<'static, Sqlite>, services: HostServices) -> Self {
        Self {
            transaction: Some(transaction),
            services,
        }
    }

    /// Hand completion to the blocking worker that runs the job.
    pub fn owned(mut self) -> OwnedFence {
        OwnedFence {
            transaction: self.transaction.take(),
            services: self.services.clone(),
        }
    }

    /// Hand a live fence to the host's executor for rollback, without blocking this thread.
    ///
    /// This is the rejected-submission path: the host refused the job, so the thread that made the
    /// submission must not drive the pooled transaction itself.
    pub fn abandon(self) {
        self.abandon_with(None);
    }

    /// Hand a live fence and its worker registration to the host's executor for rollback.
    ///
    /// The registration drops only after the cleanup closure finishes, so a drain cannot empty
    /// while an abandoned fence still owns a pooled connection.
    pub fn abandon_with(mut self, registration: Option<WorkerRegistration>) {
        let Some(transaction) = self.transaction.take() else {
            return;
        };
        self.services.completion().abandon(Box::new(move || {
            let _registration = registration;
            let _ = futures_executor::block_on(transaction.rollback());
        }));
    }
}

impl Drop for Fence {
    fn drop(&mut self) {
        // An unstarted fence is the submitting side's: hand the rollback to the host's executor
        // rather than leaving a transaction to a plain drop on this thread.
        hand_off(self.transaction.take(), &self.services);
    }
}

/// A fence whose completion belongs to the blocking worker running the job.
pub struct OwnedFence {
    transaction: Option<Transaction<'static, Sqlite>>,
    services: HostServices,
}

impl OwnedFence {
    /// Commit when the work stands, roll back otherwise, on the host's completion executor.
    ///
    /// The transaction is consumed either way, so a later drop cannot complete it a second time.
    /// A failure leaves the connection unusable; the caller surfaces it rather than reporting
    /// cleanup that did not happen.
    pub fn complete(&mut self, commit: bool) -> Result<(), String> {
        let Some(transaction) = self.transaction.take() else {
            return Ok(());
        };
        let outcome = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&outcome);
        let task: Pin<Box<dyn Future<Output = ()> + Send>> = Box::pin(async move {
            let result = if commit {
                transaction.commit().await
            } else {
                transaction.rollback().await
            };
            *slot.lock().expect("the fence outcome slot") = Some(result);
        });
        match self.services.completion().complete(task) {
            Ok(()) => match outcome.lock().expect("the fence outcome slot").take() {
                Some(Ok(())) => Ok(()),
                Some(Err(error)) => Err(format!("its transaction failed to complete: {error}")),
                None => Err("its transaction did not complete".to_owned()),
            },
            Err(_) => Err("the host completion service failed to finish the fence".to_owned()),
        }
    }
}

impl Drop for OwnedFence {
    fn drop(&mut self) {
        // A fence that reaches drop was never completed by its owner: hand the rollback to the
        // host's executor rather than leaving a transaction to a plain drop on this thread.
        hand_off(self.transaction.take(), &self.services);
    }
}

/// The one nonblocking release: the transaction travels to the host's executor.
fn hand_off(transaction: Option<Transaction<'static, Sqlite>>, services: &HostServices) {
    let Some(transaction) = transaction else {
        return;
    };
    services.completion().abandon(Box::new(move || {
        let _ = futures_executor::block_on(transaction.rollback());
    }));
}
