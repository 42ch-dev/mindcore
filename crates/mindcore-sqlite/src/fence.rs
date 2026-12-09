//! The publication fence a host worker completes itself.
//!
//! A fence is the tenant's one `BEGIN IMMEDIATE`, and it travels into the job that uses
//! it. Completion belongs to the blocking worker that runs the job, because only a worker
//! may block on the database: it takes the fence through [`Fence::owned`], commits it when
//! the work stands and rolls it back otherwise, before it lets the connection go. Completion
//! is driven with `futures_executor::block_on`, because a dropped transaction there would
//! otherwise defer its rollback to an async runtime the worker's own thread may not run.
//!
//! A host that never starts the job leaves the unowned [`Fence`] to the side that submitted
//! it, whose drop is the driver's own: the transaction queues its rollback on the connection
//! and returns it to the pool without blocking the awaiting task.

use futures_executor::block_on;
use sqlx::{Sqlite, Transaction};

/// One held transaction, before the worker that runs the job owns its completion.
pub struct Fence(Option<Transaction<'static, Sqlite>>);

impl Fence {
    /// Own `transaction` as this job's fence, not yet owned by a worker.
    pub fn new(transaction: Transaction<'static, Sqlite>) -> Self {
        Self(Some(transaction))
    }

    /// Hand completion to the blocking worker that runs the job.
    pub fn owned(mut self) -> OwnedFence {
        OwnedFence(self.0.take())
    }
}

/// A fence whose completion belongs to the blocking worker running the job.
pub struct OwnedFence(Option<Transaction<'static, Sqlite>>);

impl OwnedFence {
    /// Commit when the work stands, roll back otherwise, on the calling thread.
    ///
    /// The transaction is consumed either way, so a later drop cannot complete it a
    /// second time. A failure leaves the connection unusable; the caller surfaces it
    /// rather than reporting cleanup that did not happen.
    pub fn complete(&mut self, commit: bool) -> Result<(), sqlx::Error> {
        let Some(transaction) = self.0.take() else {
            return Ok(());
        };
        if commit {
            block_on(transaction.commit())
        } else {
            block_on(transaction.rollback())
        }
    }
}

impl Drop for OwnedFence {
    fn drop(&mut self) {
        // A panic or an early return still rolls back here: the worker owns the
        // connection, and a plain drop would defer the rollback to a runtime it lacks.
        let _ = self.complete(false);
    }
}
