//! The publication fence a host worker completes itself.
//!
//! A fence is the tenant's one `BEGIN IMMEDIATE`, and it is moved into the job that uses it: the
//! worker asks the host's completion executor to commit it when the work stands, or to roll it
//! back when the work was refused or its caller was cancelled, and only then lets the claim go.
//! Completion runs on the host's executor because a pooled transaction's connection returns
//! through the driver's runtime; a worker thread with no such runtime would strand it. A task that
//! panicked is a host contract failure, never a silent success.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use sqlx::{Sqlite, Transaction};

use mindcore_spi::HostServices;

/// One held transaction, completed by the host's executor on behalf of the worker that owns it.
pub struct Fence {
    transaction: Option<Transaction<'static, Sqlite>>,
    services: HostServices,
}

impl Fence {
    /// Own `transaction` as this job's fence, completed through `services`.
    pub fn new(transaction: Transaction<'static, Sqlite>, services: HostServices) -> Self {
        Self {
            transaction: Some(transaction),
            services,
        }
    }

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

impl Drop for Fence {
    fn drop(&mut self) {
        // A panic or an early return still rolls back on the host's executor: leaving the
        // transaction to a plain drop would defer its rollback to a runtime this thread lacks.
        let _ = self.complete(false);
    }
}
