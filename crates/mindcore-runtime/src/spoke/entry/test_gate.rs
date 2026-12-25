//! Test-only, per-repository-root park registry.
//!
//! Every hook is keyed by the canonical repository root and a test key. A [`RootGuard`] owns one
//! root for a test: dropping it releases every parked worker and removes the root's entry, so a
//! failing test cannot leave a global gate behind. No public production parameter carries this
//! state; the worker closures capture their store's repository path before submission.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct State {
    armed: BTreeSet<String>,
    parked: BTreeSet<String>,
    released: BTreeSet<String>,
    fence_attempted: BTreeSet<String>,
    closed: bool,
}

struct GateState {
    state: Mutex<State>,
    changed: Condvar,
    releases: tokio::sync::watch::Sender<u64>,
}

static GATES: LazyLock<Mutex<BTreeMap<PathBuf, Arc<GateState>>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn state(root: &Path) -> Arc<GateState> {
    let mut gates = GATES.lock().expect("the test gate registry");
    gates
        .entry(root.to_path_buf())
        .or_insert_with(|| {
            Arc::new(GateState {
                state: Mutex::new(State::default()),
                changed: Condvar::new(),
                releases: tokio::sync::watch::channel(0).0,
            })
        })
        .clone()
}

fn lookup(root: &Path) -> Option<Arc<GateState>> {
    GATES
        .lock()
        .expect("the test gate registry")
        .get(root)
        .cloned()
}

/// Arm one key under a repository root.
pub(crate) fn arm(root: &Path, key: &str) {
    state(root)
        .state
        .lock()
        .expect("the test gate")
        .armed
        .insert(key.to_owned());
}

/// Let a parked worker continue.
pub(crate) fn release(root: &Path, key: &str) {
    let Some(gate) = lookup(root) else {
        return;
    };
    {
        let mut state = gate.state.lock().expect("the test gate");
        state.released.insert(key.to_owned());
        gate.changed.notify_all();
    }
    gate.releases.send_modify(|generation| *generation += 1);
}

/// Park the calling worker only when `(root, key)` was armed.
pub(crate) fn park_armed(root: &Path, key: &str) {
    let Some(gate) = lookup(root) else {
        return;
    };
    let mut state = gate.state.lock().expect("the test gate");
    if !state.armed.contains(key) {
        return;
    }
    state.parked.insert(key.to_owned());
    gate.changed.notify_all();
    while !state.released.contains(key) && !state.closed {
        state = gate.changed.wait(state).expect("the test gate");
    }
}

/// Async park for the sweeper: it runs on the caller's driver, not a worker thread.
pub(crate) async fn park(root: &Path, key: &str) {
    let Some(gate) = lookup(root) else {
        return;
    };
    let mut wakes = gate.releases.subscribe();
    {
        let mut state = gate.state.lock().expect("the test gate");
        if !state.armed.contains(key) {
            return;
        }
        state.parked.insert(key.to_owned());
        gate.changed.notify_all();
    }
    loop {
        {
            let state = gate.state.lock().expect("the test gate");
            if state.released.contains(key) || state.closed {
                return;
            }
        }
        if wakes.changed().await.is_err() {
            return;
        }
    }
}

/// Block until a worker is parked at `(root, key)`.
pub(crate) fn wait_until_parked(root: &Path, key: &str) {
    let gate = lookup(root).expect("the test gate root is armed");
    let mut state = gate.state.lock().expect("the test gate");
    while !state.parked.contains(key) && !state.closed {
        state = gate.changed.wait(state).expect("the test gate");
    }
}

/// Block until parked, failing after `timeout`.
pub(crate) fn wait_until_parked_timeout(
    root: &Path,
    key: &str,
    timeout: Duration,
) -> Result<(), String> {
    let gate = lookup(root).ok_or_else(|| format!("no test gate for {key}"))?;
    let deadline = Instant::now() + timeout;
    let mut state = gate.state.lock().expect("the test gate");
    while !state.parked.contains(key) && !state.closed {
        let now = Instant::now();
        if now >= deadline {
            return Err(format!("no worker reached {key} within {timeout:?}"));
        }
        let (next, waited) = gate
            .changed
            .wait_timeout(state, deadline - now)
            .expect("the test gate");
        state = next;
        if waited.timed_out() && !state.parked.contains(key) && !state.closed {
            return Err(format!("no worker reached {key} within {timeout:?}"));
        }
    }
    Ok(())
}

/// Record that a pass reached the settlement fence attempt for `(root, key)`.
pub(crate) fn fence_attempted(root: &Path, key: &str) {
    state(root)
        .state
        .lock()
        .expect("the test gate")
        .fence_attempted
        .insert(key.to_owned());
}

/// Whether a pass reported the settlement fence attempt for `(root, key)`.
pub(crate) fn fence_attempted_at(root: &Path, key: &str) -> bool {
    lookup(root).is_some_and(|gate| {
        gate.state
            .lock()
            .expect("the test gate")
            .fence_attempted
            .contains(key)
    })
}

/// One test's ownership of a repository root's gate entries.
///
/// Dropping the guard releases every armed/parked entry for the root and removes the registry
/// entry, including while unwinding a failed test.
pub(crate) struct RootGuard {
    root: PathBuf,
}

impl RootGuard {
    /// Own the gate entries for one canonical repository root.
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
        }
    }

    pub(crate) fn arm(&self, key: &str) {
        arm(&self.root, key);
    }

    pub(crate) fn release(&self, key: &str) {
        release(&self.root, key);
    }

    pub(crate) fn wait_until_parked(&self, key: &str) {
        wait_until_parked(&self.root, key);
    }

    pub(crate) fn wait_until_parked_timeout(
        &self,
        key: &str,
        timeout: Duration,
    ) -> Result<(), String> {
        wait_until_parked_timeout(&self.root, key, timeout)
    }
}

impl Drop for RootGuard {
    fn drop(&mut self) {
        let Some(gate) = GATES
            .lock()
            .expect("the test gate registry")
            .remove(&self.root)
        else {
            return;
        };
        {
            let mut state = gate.state.lock().expect("the test gate");
            state.closed = true;
            state.armed.clear();
            state.parked.clear();
            state.released.clear();
            state.fence_attempted.clear();
            gate.changed.notify_all();
        }
        gate.releases.send_modify(|generation| *generation += 1);
    }
}
