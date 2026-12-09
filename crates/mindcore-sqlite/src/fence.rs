//! The temporary pooled publication fence, retained for the callers Round B has not migrated.
//!
//! A fence is the tenant's one `BEGIN IMMEDIATE`, and it is moved into the job that uses it: the
//! worker asks the host's completion executor to commit it when the work stands, or to roll it
//! back when the work was refused or its caller was cancelled, and only then lets the claim go.
//! Completion runs on the host's executor because a pooled transaction's connection returns
//! through the driver's runtime; a worker thread with no such runtime would strand it.
//!
//! A submission the host never accepted still owns a live fence, and the thread that made the
//! submission may be the executor's own runtime thread. Such a fence is abandoned through
//! `Completion::abandon`: the transaction is dropped by the host's executor, which queues its
//! rollback on the connection's own runtime, so no thread blocks on the database and no live
//! transaction is handed back to the pool.
//!
//! **Round B removal.** This type is the Q01 pooled-transaction seam, kept only for the two
//! callers that still hold a `Transaction<'static, Sqlite>`: `mindcore-runtime/src/mind.rs`
//! (staged settlement) and the daemon's `the_daemon_composition_releases_a_refused_fences_connection`
//! regression. Once those producers are migrated to a lease-borrowed transaction, this module,
//! its re-export and its tests are deleted. The owned strategy is `ConnectionLease::fenced` in
//! `connection.rs`: it borrows the job's lease, completes through the SQLx connection worker and
//! retires an unproven connection. This type must never be rebuilt on a lease with raw
//! `COMMIT`/`ROLLBACK`; that form drops the lease before the answer is known.
//!
//! An owned fence never needs this type: a borrowed transaction on the job's lease is already the
//! one representation SQLx 0.9.1 supports without a pool.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use mindcore_spi::HostServices;
use sqlx::{Sqlite, Transaction};

/// One held pooled transaction, completed by the host's executor on behalf of the thread that owns
/// it.
///
/// Temporary: only the two unmigrated `Transaction<'static, Sqlite>` callers use it, and Round B
/// deletes it with the module (see the module documentation). New code uses
/// [`crate::ConnectionLease::fenced`] instead.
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

    /// Hand a live fence to the host's executor for rollback, without blocking this thread.
    ///
    /// This is the rejected-submission path: the host refused the job, so the thread that made the
    /// submission must not drive the pooled transaction itself.
    pub fn abandon(self) {
        let mut fence = self;
        fence.hand_off();
    }

    /// The one nonblocking release: the transaction travels to the host's executor and is dropped
    /// there, which queues its rollback on the connection's own runtime. Nothing — the abandoning
    /// worker and an awaiting caller included — blocks on the database, and the transaction is
    /// never returned to the pool live.
    fn hand_off(&mut self) {
        let Some(transaction) = self.transaction.take() else {
            return;
        };
        self.services
            .completion()
            .abandon(Box::new(move || drop(transaction)));
    }

    /// Commit when the work stands, roll back otherwise, and report what the database answered.
    ///
    /// Both outcomes are driven on the host's completion executor and observed here: a rollback
    /// failure is the caller's to surface exactly as a commit failure is, never a silent success.
    /// The executor is where a worker should complete a fence — only a composition with no
    /// executor of its own, whose worker is the thread already holding the pool, completes it
    /// inline. The transaction is consumed either way, so a later drop cannot complete it a second
    /// time. A failure leaves the connection unusable. A fence is never completed by `Drop`: its
    /// owner completes it, and a submission the host refused is released through
    /// [`Completion::abandon`].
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
        // A fence that reaches drop was never completed by its owner: hand the rollback to the
        // host's executor rather than leaving a transaction to a plain drop on this thread.
        self.hand_off();
    }
}
