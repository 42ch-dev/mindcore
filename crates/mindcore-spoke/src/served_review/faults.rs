//! One-shot parks for the re-anchor interleavings, scoped to the fixture that drives them.
//!
//! A park is keyed by its kind **and** the tenant's own repository root, so two tests running in
//! parallel can never trigger each other's hook: the identity comes from the store the call is
//! already using, never from a process-wide "current test".
//!
//! Release is on drop: the park consumes its entry and waits on the release channel, so a test that
//! panics while a call is parked drops the sender end and the call continues instead of holding the
//! process. Arming a key that already holds one replaces it, which drops the old receiver the same
//! way.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// What one armed park holds: the test's "arrived" sender and its release receiver.
type Park = (UnboundedSender<()>, UnboundedReceiver<()>);

/// Every armed park, keyed by `kind:root`.
static PARKS: LazyLock<Mutex<BTreeMap<String, Park>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// The write itself: between the head check and the boundary write.
pub(crate) const WRITE: &str = "write";
/// Between the admission transaction and the probe.
pub(crate) const AFTER_ADMISSION: &str = "after-admission";
/// The guard's entry: after the probe and before the boundary's transaction opens.
pub(crate) const BEFORE_GUARD: &str = "before-guard";
/// The finish: after the record is written and before the boundary commits.
pub(crate) const AFTER_FINISH: &str = "after-finish";
/// The post-write head check.
pub(crate) const POST_WRITE: &str = "post-write";

fn entry(kind: &str, root: &str) -> String {
    format!("{kind}:{root}")
}

/// Arm one park for `kind` at `root`; `arrived` fires when it is parked, `release` lets it go.
pub(crate) fn arm(
    kind: &str,
    root: &str,
    arrived: UnboundedSender<()>,
    release: UnboundedReceiver<()>,
) {
    PARKS
        .lock()
        .expect("the re-anchor parks")
        .insert(entry(kind, root), (arrived, release));
}

/// Park the calling call at `kind` for `root` when armed, once.
pub(crate) async fn park(kind: &str, root: &str) {
    let taken = PARKS
        .lock()
        .expect("the re-anchor parks")
        .remove(&entry(kind, root));
    let Some((arrived, mut release)) = taken else {
        return;
    };
    let _ = arrived.send(());
    let _ = release.recv().await;
}

/// Drop an armed park without waiting for it.
///
/// A test whose call never reached its park must not leave the arm standing: the next call on
/// this root would take it and wait for a release nobody sends.
pub(crate) fn disarm(kind: &str, root: &str) {
    PARKS
        .lock()
        .expect("the re-anchor parks")
        .remove(&entry(kind, root));
}
