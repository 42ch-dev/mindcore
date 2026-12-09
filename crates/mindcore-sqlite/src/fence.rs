//! The publication fence a host worker completes itself.
//!
//! A fence is the tenant's one `BEGIN IMMEDIATE`, and it travels into the job that uses
//! it. Completion belongs to the worker that runs the job: it takes the fence through
//! [`Fence::owned`], commits the transaction when the work stands, and rolls it back
//! otherwise — before the connection is let go. The worker asks the host's completion
//! executor to finish it, because a pooled transaction's connection returns through the
//! driver's runtime; a worker thread with no such runtime would strand it. A task that
//! panicked is a host contract failure, never a silent success.
//!
//! A host that never starts the job leaves the unowned [`Fence`] to the side that submitted
//! it, whose drop is the driver's own: the transaction queues its rollback on the connection
//! and returns it to the pool without blocking the awaiting task.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use sqlx::{Sqlite, Transaction};

use mindcore_spi::HostServices;

/// One held transaction, before the worker that runs the job owns its completion.
pub struct Fence {
    transaction: Option<Transaction<'static, Sqlite>>,
    services: HostServices,
}

impl Fence {
    /// Own `transaction` as this job's fence, completed through `services` by the worker.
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
            services: self.services,
        }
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
        // A panic or an early return still rolls back on the host's executor: leaving the
        // transaction to a plain drop would defer its rollback to a runtime this thread lacks.
        let _ = self.complete(false);
    }
}
