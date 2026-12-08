//! The publication fence a host worker completes itself.
//!
//! A fence is the tenant's one `BEGIN IMMEDIATE`, and it is moved into the job that
//! uses it: the worker commits it when the work stands, or rolls it back when the work
//! was refused or its caller was cancelled, before it lets the connection go. Completion
//! is driven with `futures_executor::block_on`, because the worker is a plain thread and
//! sqlx otherwise defers a dropped transaction's rollback to an async runtime that
//! thread never runs.

use futures_executor::block_on;
use sqlx::{Sqlite, Transaction};

/// One held transaction, completed by the thread that owns it.
pub struct Fence(Option<Transaction<'static, Sqlite>>);

impl Fence {
    /// Own `transaction` as this job's fence.
    pub fn new(transaction: Transaction<'static, Sqlite>) -> Self {
        Self(Some(transaction))
    }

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

impl Drop for Fence {
    fn drop(&mut self) {
        // A panic or an early return still rolls back here: the worker owns the
        // connection, and a plain drop would defer the rollback to a runtime it lacks.
        let _ = self.complete(false);
    }
}
