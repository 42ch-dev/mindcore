/// A one-shot park between the head check and the boundary write.
///
/// The test that proves the fence publishes a version while the call is parked, so it exercises a
/// real publication inside the window rather than the refusal the pre-write check already covers.
use std::sync::Mutex;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

static PARK: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> = Mutex::new(None);
static PARK_POST_WRITE: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
    Mutex::new(None);
static PARK_BEFORE_GUARD: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
    Mutex::new(None);
static PARK_AFTER_ADMISSION: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
    Mutex::new(None);
static PARK_AFTER_FINISH: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
    Mutex::new(None);

/// Arm the next re-anchor's write: `arrived` fires when it is parked, `release` lets it go.
pub(crate) fn arm(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
    *PARK.lock().expect("the re-anchor park") = Some((arrived, release));
}

/// Park the calling write when armed, once.
pub(crate) async fn park() {
    let taken = PARK.lock().expect("the re-anchor park").take();
    let Some((arrived, mut release)) = taken else {
        return;
    };
    let _ = arrived.send(());
    let _ = release.recv().await;
}

/// Arm the next re-anchor between its admission transaction and its probe: `arrived` fires
/// there, `release` lets it go.
pub(crate) fn arm_after_admission(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
    *PARK_AFTER_ADMISSION.lock().expect("the admission park") = Some((arrived, release));
}

/// Park the calling re-anchor after admission when armed, once.
pub(crate) async fn park_after_admission() {
    let taken = PARK_AFTER_ADMISSION
        .lock()
        .expect("the admission park")
        .take();
    let Some((arrived, mut release)) = taken else {
        return;
    };
    let _ = arrived.send(());
    let _ = release.recv().await;
}

/// Arm the next re-anchor's guard entry: `arrived` fires after its probe and before the
/// transaction opens, `release` lets it go.
pub(crate) fn arm_before_guard(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
    *PARK_BEFORE_GUARD.lock().expect("the guard park") = Some((arrived, release));
}

/// Park the calling guard entry when armed, once.
pub(crate) async fn park_before_guard() {
    let taken = PARK_BEFORE_GUARD.lock().expect("the guard park").take();
    let Some((arrived, mut release)) = taken else {
        return;
    };
    let _ = arrived.send(());
    let _ = release.recv().await;
}

/// Arm the next re-anchor's finish: `arrived` fires after its record is written and before the
/// boundary commits, `release` lets it go.
pub(crate) fn arm_after_finish(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
    *PARK_AFTER_FINISH.lock().expect("the after-finish park") = Some((arrived, release));
}

/// Park the calling finish when armed, once.
pub(crate) async fn park_after_finish() {
    let taken = PARK_AFTER_FINISH
        .lock()
        .expect("the after-finish park")
        .take();
    let Some((arrived, mut release)) = taken else {
        return;
    };
    let _ = arrived.send(());
    let _ = release.recv().await;
}

/// Arm the next re-anchor's post-write head check: `arrived` fires after its put, `release` lets
/// it go.
pub(crate) fn arm_post_write(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
    *PARK_POST_WRITE.lock().expect("the post-write park") = Some((arrived, release));
}

/// Park the calling post-write check when armed, once.
pub(crate) async fn park_post_write() {
    let taken = PARK_POST_WRITE.lock().expect("the post-write park").take();
    let Some((arrived, mut release)) = taken else {
        return;
    };
    let _ = arrived.send(());
    let _ = release.recv().await;
}
