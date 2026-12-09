//! The host-owned registry of detached state-mutating tenant workers.
//!
//! A worker registers before it is submitted and stays registered through its Git work, fence
//! completion, SQL unwind and claim/pool cleanup. The host drains the registry to empty before it
//! releases the tenant root. A registration is shared by the job and its rejection path, so the
//! last owner — not the caller's dropped future — ends it.

use std::sync::{Arc, Mutex};

/// A host's registry of detached mutating workers.
pub trait MutatingWorkRegistry: Send + Sync {
    /// Register one worker; the returned guard unregisters when its last clone is dropped.
    fn register(&self) -> WorkerRegistration;
}

/// One worker's registration, shared by every path that must outlive the submission.
#[derive(Clone)]
pub struct WorkerRegistration(#[allow(dead_code)] Arc<Registration>);

struct Registration {
    release: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl WorkerRegistration {
    /// Wrap the host's unregister operation.
    pub fn new(release: Box<dyn FnOnce() + Send>) -> Self {
        Self(Arc::new(Registration {
            release: Mutex::new(Some(release)),
        }))
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let release = self
            .release
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(release) = release {
            release();
        }
    }
}
