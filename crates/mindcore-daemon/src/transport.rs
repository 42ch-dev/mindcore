//! The Unix-socket transport: one Connect envelope per length-prefixed frame.
//!
//! `spoke-connect` owns the [`Transport`] trait and ships only an in-memory loopback; a
//! byte-stream carrier owns its own delimiting, so the framing lives here. One frame is a 4-byte
//! big-endian length followed by exactly that many bytes of body, and one frame is one envelope.
//!
//! Both ends of a session use the same framing: [`UnixSocketTransport::connect`] dials and
//! [`UnixSocketTransport::from_stream`] wraps an accepted stream. `send` and `recv` take `&self`,
//! so the stream is split: the write half behind a mutex (prefix and body written under one lock,
//! so two concurrent sends never interleave) and the read half behind its own.
//!
//! Teardown never waits for either half. `spoke-connect`'s trait hands out `&self`, and on this
//! tokio `&UnixStream` is not `AsyncWrite` — only `UnixStream` and the owned halves are — so a
//! shutdown through a borrow is unavailable and any shutdown routed through a half's mutex would
//! block behind a writer parked on a peer that stopped reading. The socket's own descriptor is
//! captured before the split and `shutdown(2)` is issued on it directly: the call is immediate,
//! needs neither half's mutex, and interrupts both a blocked `write_all` (which then fails) and a
//! blocked read. Teardown is serialized by a lock of its own, never held by `send` or `recv`, so a
//! returning `close` means the shutdown has finished rather than merely started.
//!
//! Framing faults travel in [`TransportError::Io`], because `spoke-connect` has exactly `Closed`
//! and `Io` and the daemon adds no variant. A peer closing at a frame boundary answers `Closed`;
//! one closing inside a prefix or a body answers `Io` (`truncated frame`). Every framing fault is
//! terminal: the transport marks itself closed, wakes [`UnixSocketTransport::closed`] and shuts the
//! socket down, so the bytes after the fault are never read and the fault never reaches the
//! responder as a message. A length of `0` or above [`MAX_FRAME`] is such a fault; `send` refuses
//! one rather than writing a frame the peer must reject.

use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use spoke_connect::remote::{Transport, TransportError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::sync::{watch, Mutex};

/// A transport that withholds the peer's first frame until the host says the session is ready.
///
/// `spoke-connect`'s responder starts its own task before `connect_responder` returns and installs
/// no handlers from the manifest, so a dialer that completes its hello at once can invoke an
/// advertised tool before the host has registered one and be answered `op_unsupported`. Holding the
/// first `recv` until registration is done closes that window from this side: the responder cannot
/// read the hello, so it cannot establish a session, so nothing can be invoked.
///
/// `send` and `close` are never gated. The responder's hello reply is one `send`, and a start that
/// fails must still be able to close the session it opened; only inbound traffic waits.
pub struct GatedTransport {
    inner: Arc<dyn Transport>,
    /// Which of the three states the gate is in. A `watch` rather than a one-shot, so a `recv` that
    /// starts after the gate resolved still sees the answer.
    gate: watch::Sender<GateState>,
}

/// The gate's three answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateState {
    /// The host has not said whether the session may start: a `recv` waits.
    Closed,
    /// Registration succeeded: inbound frames may be read.
    Open,
    /// Registration failed and the session is being closed: a `recv` reports `Closed` at once.
    ///
    /// This is a state, not an `open()`, because opening would release the read task into a
    /// transport that never carries a frame: the host that refused the registration will not serve
    /// the session, so the only honest answer is that it is over.
    Rejected,
}

impl GatedTransport {
    /// Wraps `inner`, with the gate closed.
    #[must_use]
    pub fn new(inner: Arc<dyn Transport>) -> Self {
        let (gate, _) = watch::channel(GateState::Closed);
        Self { inner, gate }
    }

    /// Opens the gate: the next `recv` reads its frame, and every later one does so at once.
    pub fn open(&self) {
        self.gate.send_replace(GateState::Open);
    }

    /// Tells a waiting `recv` that the session is over, so its task can end rather than wait for a
    /// frame this host will never serve.
    pub fn reject(&self) {
        self.gate.send_replace(GateState::Rejected);
    }
}

#[async_trait]
impl Transport for GatedTransport {
    async fn send(&self, envelope: &[u8]) -> Result<(), TransportError> {
        self.inner.send(envelope).await
    }

    async fn recv(&self) -> Result<Vec<u8>, TransportError> {
        let mut gate = self.gate.subscribe();
        let mut state = *gate.borrow_and_update();
        if state == GateState::Closed {
            if let Ok(resolved) = gate.wait_for(|state| *state != GateState::Closed).await {
                state = *resolved;
            }
        }
        if state == GateState::Rejected {
            return Err(TransportError::Closed);
        }
        self.inner.recv().await
    }

    async fn close(&self) -> Result<(), TransportError> {
        self.inner.close().await
    }
}

/// Serializes one session's invokes: from an inbound request until its signed response is sent.
///
/// `spoke-connect` 0.20's responder verifies each inbound invoke inline and then dispatches it on
/// its own task, and it hands the signed response to the transport fire-and-forget. Two knowledge
/// invokes on one session can therefore overlap, and the request-scoped view marker the store seam
/// shares can be reset by the later request between the earlier store answer and its projection
/// (`standard-cohort.md` §3.4). This decorator takes the session's one permit when an invoke is
/// read and releases it only after the matching signed response — a refusal included — has been
/// accepted by the transport; the host's completion hook then clears the finished request's
/// transient state before the next request can begin. Different sessions keep their own permit and
/// stay parallel. The marker remains as defense in depth, never as the correctness boundary.
///
/// Hello, inbound responses to this side's reverse invokes and unsolicited events are not
/// invokes: they pass through without taking or releasing the permit.
///
/// The gate wraps the transport before `connect_responder`, so it also sees the handshake. That is
/// safe: the pinned handshake reads exactly one frame and decodes it as a hello
/// (`spoke-connect-0.20.0/src/remote/responder.rs:1622-1629`), so any other first frame fails that
/// decode and `run()` closes the session (`:1725-1731`); a request-shaped frame read there holds
/// the permit only for a session whose transport is already closing. A frame the responder could
/// never answer still ends the session here.
///
/// Once the session ends — a failed matching response, an unanswerable request frame, or an
/// explicit `close` — the gate is terminal: a request already buffered behind the permit answers
/// `Closed` instead of being dispatched into a closed connection.
///
/// shortcut: a reverse-invoke response that arrives behind an already-read request waiting for the
/// permit cannot be dispatched until that request's response is sent, because the serve loop is
/// the connection's only reader. No served knowledge op awaits a peer round trip today. Upgrade
/// when a served op must await a reverse invoke.
pub struct SessionInvokeGate {
    inner: Arc<dyn Transport>,
    /// The session's one invoke permit, owned so a guard can wait in [`ActiveInvoke`] between the
    /// request read and its response send.
    permit: Arc<Mutex<()>>,
    /// The invoke whose response is still owed, with its permit guard.
    active: std::sync::Mutex<Option<ActiveInvoke>>,
    /// Whether this gate has ended the session. Set before the inner transport is closed on every
    /// terminal path — a failed matching response, an unanswerable request frame, an explicit
    /// `close` — so a request already buffered behind the permit is never dispatched after the
    /// connection is gone. A `watch`, so a `recv` parked on the permit wakes when it is set.
    terminal: watch::Sender<bool>,
    /// The request completion hook: clears the finished request's transient state. Runs before
    /// the permit is released.
    finish: Arc<dyn Fn() + Send + Sync>,
}

/// One in-flight invoke: the correlation its response must echo, and the permit it holds.
struct ActiveInvoke {
    request_id: String,
    /// Dropped only after [`SessionInvokeGate::finish`], which releases the permit.
    _permit: tokio::sync::OwnedMutexGuard<()>,
}

impl SessionInvokeGate {
    /// Wraps `inner` with a fresh session permit and the host's request completion hook.
    #[must_use]
    pub fn new(inner: Arc<dyn Transport>, finish: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            inner,
            permit: Arc::new(Mutex::new(())),
            active: std::sync::Mutex::new(None),
            terminal: watch::channel(false).0,
            finish: Arc::new(finish),
        }
    }

    /// Whether this session has already ended.
    fn is_terminal(&self) -> bool {
        *self.terminal.borrow()
    }

    /// Ends the session: mark it terminal first, so no buffered request can be dispatched, then
    /// close the transport.
    async fn terminate(&self) {
        self.terminal.send_replace(true);
        let _ = self.inner.close().await;
    }
}

/// What the gate must do with one inbound frame.
enum InboundFrame {
    /// An invoke the pinned responder can answer: it echoes this correlation.
    Answerable(String),
    /// A request-shaped frame the responder drops without any reply, so holding the permit for it
    /// would strand every later invoke.
    Unanswerable,
    /// Hello, a response to this side's reverse invoke, or an unsolicited event.
    Other,
}

/// Classifies one inbound frame by the pinned discriminator plus whether the responder can answer.
///
/// The discriminator is the pinned serve loop's own (`spoke-connect-0.20.0/src/remote/
/// remote_adapter.rs` `is_connect_invoke_request`): five fields present, whatever their types, and
/// an inbound envelope carrying `op` is a request, never a response. On a live session the
/// responder answers only a request it can dispatch and echo: `dispatch_invoke` needs a string
/// `session_id`, `request_id` and `op` (it returns `Ok(())` without a reply otherwise), and both
/// response builders read a string `session_id` and `request_id` and silently return when either
/// is absent or non-string (`send_reverse_error_envelope`, `send_ok_response`). Its other silent
/// paths do not strand a live session: `run_gate`'s `Stray` needs no established session (the serve
/// loop starts only after the handshake) or an absent `sequence` (the discriminator already requires
/// it), and a dispatch that finds the responder closed answers nothing because `close_session` has
/// already shut the transport down. A present non-numeric `sequence` is answerable: the deny branch
/// echoes the `-1` sentinel, so it keeps normal refusal handling.
fn classify(frame: &[u8]) -> InboundFrame {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(frame) else {
        return InboundFrame::Other;
    };
    if ["session_id", "sequence", "request_id", "op", "payload"]
        .iter()
        .any(|key| doc.get(key).is_none())
    {
        return InboundFrame::Other;
    }
    if doc["session_id"].is_string() && doc["op"].is_string() {
        if let Some(request_id) = doc["request_id"].as_str() {
            return InboundFrame::Answerable(request_id.to_owned());
        }
    }
    InboundFrame::Unanswerable
}

/// Whether `frame` is the signed response to `request_id`.
///
/// The pinned response discriminator (`remote_adapter.rs` `wire_response_correlation`): no `op`,
/// the correlation echo fields, and one of the response branches.
fn is_response_to(frame: &[u8], request_id: &str) -> bool {
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(frame) else {
        return false;
    };
    doc.get("op").is_none()
        && doc.get("session_id").is_some()
        && doc.get("sequence").is_some()
        && (doc.get("payload").is_some() || doc.get("error").is_some())
        && doc.get("request_id").and_then(serde_json::Value::as_str) == Some(request_id)
}

#[async_trait]
impl Transport for SessionInvokeGate {
    async fn send(&self, envelope: &[u8]) -> Result<(), TransportError> {
        let sent = self.inner.send(envelope).await;
        // Complete the request this frame answers, whichever way the send ended.
        let completed = {
            let mut active = self.active.lock().expect("active invoke lock");
            match active.as_ref() {
                Some(current) if is_response_to(envelope, &current.request_id) => active.take(),
                _ => None,
            }
        };
        if let Some(completed) = completed {
            (self.finish)();
            if sent.is_err() {
                // The peer never received the reply, so this session has no answer left to give:
                // a refused (for example oversized) frame is not written and the pinned responder
                // discards the send result, which would otherwise leave the session established
                // and silently drop the response. End it before the permit goes.
                self.terminate().await;
            }
            // `completed` drops here, after the hook and the session's end, releasing the permit.
            drop(completed);
        }
        sent
    }

    async fn recv(&self) -> Result<Vec<u8>, TransportError> {
        if self.is_terminal() {
            return Err(TransportError::Closed);
        }
        let envelope = self.inner.recv().await?;
        // The session may have ended while this frame was arriving.
        if self.is_terminal() {
            return Err(TransportError::Closed);
        }
        let request_id = match classify(&envelope) {
            InboundFrame::Answerable(request_id) => request_id,
            // The pinned responder drops this frame without a reply, so no response can ever
            // release the permit: end the session instead of stranding every later invoke.
            InboundFrame::Unanswerable => {
                self.terminate().await;
                return Err(TransportError::Closed);
            }
            InboundFrame::Other => return Ok(envelope),
        };
        // Wait for the previous invoke's response to reach the transport before this one is
        // handed to the responder, so no later request can reset the shared request state first.
        // A session that ends while this request waits must not dispatch it.
        let permit = {
            let mut terminal = self.terminal.subscribe();
            tokio::select! {
                permit = Arc::clone(&self.permit).lock_owned() => permit,
                _ = terminal.wait_for(|terminal| *terminal) => {
                    return Err(TransportError::Closed);
                }
            }
        };
        if self.is_terminal() {
            return Err(TransportError::Closed);
        }
        *self.active.lock().expect("active invoke lock") = Some(ActiveInvoke {
            request_id,
            _permit: permit,
        });
        Ok(envelope)
    }

    async fn close(&self) -> Result<(), TransportError> {
        self.terminal.send_replace(true);
        self.inner.close().await
    }
}

/// The largest body one frame may carry: 16 MiB (16,777,216 bytes).
///
/// A prefix of `0` or above this is a protocol fault — the body is not read and the transport
/// closes itself — so `send` refuses such an envelope rather than writing it.
pub const MAX_FRAME: u32 = 16 * 1024 * 1024;

/// One end of a Unix-socket session, framed as length-prefixed envelopes.
#[derive(Debug)]
pub struct UnixSocketTransport {
    /// The socket's descriptor, captured before the split. Both halves share it, and this struct
    /// owns both, so it stays open for the transport's whole life. Teardown uses it precisely
    /// because it is reachable without either half's mutex.
    fd: RawFd,
    /// The read half. Its own mutex, so a pending `recv` and a `send` do not contend.
    reader: Mutex<OwnedReadHalf>,
    /// The write half. Held across the prefix and the body so frames stay whole.
    writer: Mutex<OwnedWriteHalf>,
    /// `true` once the transport is closed. The sender keeps the value, so a late
    /// [`UnixSocketTransport::closed`] still resolves.
    closed: watch::Sender<bool>,
    /// Serializes teardown, so `close` cannot resolve while another caller's `shutdown(2)` is still
    /// in flight. Never held by `send` or `recv`, so a blocked writer cannot delay it.
    shutdown_lock: Mutex<()>,
    /// Whether `shutdown(2)` has run. Separate from `closed`, because a framing fault closes the
    /// transport *and* tears the socket down, and a later `close` must still find the teardown done.
    /// Written only under `shutdown_lock`, so `true` here always means the shutdown completed.
    shutdown_done: AtomicBool,
}

impl UnixSocketTransport {
    /// Dials `path` — the client end of a session.
    pub async fn connect(path: &Path) -> Result<Self, TransportError> {
        let stream = UnixStream::connect(path)
            .await
            .map_err(|error| TransportError::Io(format!("connect {}: {error}", path.display())))?;
        Ok(Self::from_stream(stream))
    }

    /// Wraps an accepted stream — the server end of a session.
    #[must_use]
    pub fn from_stream(stream: UnixStream) -> Self {
        let fd = stream.as_raw_fd();
        let (reader, writer) = stream.into_split();
        Self {
            fd,
            reader: Mutex::new(reader),
            writer: Mutex::new(writer),
            closed: watch::Sender::new(false),
            shutdown_lock: Mutex::new(()),
            shutdown_done: AtomicBool::new(false),
        }
    }

    /// Resolves once this transport is closed.
    ///
    /// The connection task awaits this and then drops its responder: the peer hung up, the
    /// responder ended the session, a framing fault, or the daemon is draining.
    pub async fn closed(&self) {
        let mut closed = self.closed.subscribe();
        let _ = closed.wait_for(|closed| *closed).await;
    }

    fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Marks the transport closed and wakes every waiter.
    fn mark_closed(&self) {
        self.closed.send_replace(true);
    }

    /// Shuts both directions of the socket down, at most once, without taking either half's lock.
    ///
    /// A blocked `write_all` on the write half fails once this runs, and a blocked read on the read
    /// half ends, so no task stays parked on a peer that stopped reading. A peer that already went
    /// away answers `NotConnected`, which is the state this call is asking for anyway.
    ///
    /// Serialized: a caller that returns from here — `close` most of all — knows the shutdown has
    /// completed, never merely that someone else started it.
    async fn shutdown_socket(&self) {
        let _teardown = self.shutdown_lock.lock().await;
        if self.shutdown_done.load(Ordering::SeqCst) {
            return;
        }
        // SAFETY: `fd` is the descriptor of the socket this struct's two halves were split from,
        // and this struct owns both, so it is open here. `shutdown` only signals the socket; it
        // neither closes nor reallocates the descriptor, so the halves and tokio's registration
        // stay valid afterwards.
        //
        // see .agents/adr/implemented/architecture/2026-11-28-shutdown-write-before-read.md
        unsafe {
            let _ = libc::shutdown(self.fd, libc::SHUT_WR);
            let _ = libc::shutdown(self.fd, libc::SHUT_RD);
        }
        self.shutdown_done.store(true, Ordering::SeqCst);
    }

    /// The terminal transition: mark closed, then release the socket.
    async fn terminate(&self) {
        self.mark_closed();
        self.shutdown_socket().await;
    }

    /// Reads one frame: the 4-byte prefix, then exactly that many body bytes.
    ///
    /// Every fault here is terminal — the transport is closed and the socket shut down before the
    /// error returns, so a truncated frame cannot leave a half-usable session behind.
    async fn read_frame(&self, reader: &mut OwnedReadHalf) -> Result<Vec<u8>, TransportError> {
        let mut prefix = [0u8; 4];
        let mut filled = 0;
        while filled < prefix.len() {
            let read = match reader.read(&mut prefix[filled..]).await {
                Ok(read) => read,
                Err(error) => {
                    self.terminate().await;
                    return Err(TransportError::Io(format!("read frame prefix: {error}")));
                }
            };
            if read == 0 {
                return if filled == 0 {
                    self.terminate().await;
                    Err(TransportError::Closed)
                } else {
                    self.terminate().await;
                    Err(TransportError::Io(format!(
                        "truncated frame: {filled} of 4 prefix bytes"
                    )))
                };
            }
            filled += read;
        }

        let len = u32::from_be_bytes(prefix);
        if len == 0 || len > MAX_FRAME {
            self.terminate().await;
            return Err(TransportError::Io(format!(
                "frame length {len} outside 1..={MAX_FRAME}; body not read"
            )));
        }

        let mut body = vec![0u8; len as usize];
        match reader.read_exact(&mut body).await {
            Ok(_) => Ok(body),
            Err(error) => {
                self.terminate().await;
                Err(if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    TransportError::Io(format!("truncated frame: body of {len} bytes cut short"))
                } else {
                    TransportError::Io(format!("read frame body: {error}"))
                })
            }
        }
    }
}

#[async_trait]
impl Transport for UnixSocketTransport {
    async fn send(&self, envelope: &[u8]) -> Result<(), TransportError> {
        if self.is_closed() {
            return Err(TransportError::Closed);
        }
        let len = u32::try_from(envelope.len()).map_err(|_| {
            TransportError::Io(format!(
                "frame length {} does not fit the 4-byte prefix",
                envelope.len()
            ))
        })?;
        if len == 0 || len > MAX_FRAME {
            return Err(TransportError::Io(format!(
                "frame length {len} outside 1..={MAX_FRAME}; nothing sent"
            )));
        }

        let mut writer = self.writer.lock().await;
        if self.is_closed() {
            return Err(TransportError::Closed);
        }
        let written = async {
            writer.write_all(&len.to_be_bytes()).await?;
            writer.write_all(envelope).await
        }
        .await;
        if let Err(error) = written {
            if self.is_closed() {
                return Err(TransportError::Closed);
            }
            self.terminate().await;
            return Err(TransportError::Io(format!("write frame: {error}")));
        }
        if self.is_closed() {
            return Err(TransportError::Closed);
        }
        Ok(())
    }

    async fn recv(&self) -> Result<Vec<u8>, TransportError> {
        if self.is_closed() {
            return Err(TransportError::Closed);
        }
        let mut closed = self.closed.subscribe();
        let mut reader = self.reader.lock().await;
        tokio::select! {
            frame = self.read_frame(&mut reader) => frame,
            _ = closed.wait_for(|closed| *closed) => Err(TransportError::Closed),
        }
    }

    async fn close(&self) -> Result<(), TransportError> {
        self.terminate().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::HashMap;
    use std::future::Future;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use serde_json::json;
    use spoke_connect::remote::loopback_transport_pair;
    use tokio::sync::{mpsc, Semaphore};

    use tokio::io::AsyncReadExt;
    use tokio::net::UnixListener;

    /// A listener bound to a path inside a tempdir that outlives it.
    fn bound() -> (tempfile::TempDir, std::path::PathBuf, UnixListener) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mindcore.sock");
        let listener = UnixListener::bind(&path).expect("bind");
        (dir, path, listener)
    }

    /// A dialed session and its accepted end.
    async fn session() -> (UnixSocketTransport, UnixSocketTransport) {
        let (_dir, path, listener) = bound();
        let accept = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            UnixSocketTransport::from_stream(stream)
        });
        let dialer = UnixSocketTransport::connect(&path).await.expect("connect");
        let accepted = accept.await.expect("accept task");
        (dialer, accepted)
    }

    /// A peer that closes on a frame boundary is an orderly end, but it is still an end: `closed()`
    /// must fire, or the connection task waits forever on a session nobody will use again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_peer_closing_at_a_frame_boundary_fires_the_closed_signal() {
        let (dialer, accepted) = session().await;

        dialer.send(b"last words").await.expect("send a frame");
        assert_eq!(
            accepted.recv().await.expect("the frame arrives"),
            b"last words".to_vec()
        );

        dialer.close().await.expect("close the dialer");

        match accepted.recv().await {
            Err(TransportError::Closed) => {}
            other => panic!("an orderly EOF answers Closed, not {other:?}"),
        }
        assert_closed(&accepted).await;
    }

    /// The transport reports itself closed — the signal the connection task awaits.
    async fn assert_closed(transport: &UnixSocketTransport) {
        tokio::time::timeout(Duration::from_secs(5), transport.closed())
            .await
            .expect("the closed signal fires");
    }

    /// The peer's next read is EOF, i.e. this side really released the socket rather than merely
    /// dropping a reference to it.
    async fn assert_peer_sees_eof(peer: &mut UnixStream) {
        let mut buf = [0u8; 4096];
        let read = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match peer.read(&mut buf).await {
                    Ok(0) => return Ok(()),
                    Ok(_) => continue,
                    Err(error) => return Err(error),
                }
            }
        })
        .await
        .expect("the peer is not left waiting");
        read.expect("the peer reads EOF, not an error");
    }

    #[tokio::test]
    async fn one_byte_one_kib_and_one_mib_envelopes_round_trip() {
        let (dialer, accepted) = session().await;

        for size in [1usize, 1024, 1024 * 1024] {
            let envelope: Vec<u8> = (0..size).map(|offset| (offset % 251) as u8).collect();
            let (sent, received) = tokio::join!(dialer.send(&envelope), accepted.recv());
            sent.expect("send");
            assert_eq!(
                received.expect("recv"),
                envelope,
                "a {size}-byte envelope arrives whole"
            );
        }
    }

    #[tokio::test]
    async fn two_concurrent_sends_arrive_as_two_whole_frames() {
        let (dialer, accepted) = session().await;
        let big = vec![7u8; 64 * 1024];
        let small = vec![9u8; 3];

        let (first, second, (one, two)) =
            tokio::join!(dialer.send(&big), dialer.send(&small), async {
                (accepted.recv().await, accepted.recv().await)
            });
        first.expect("first send");
        second.expect("second send");

        let mut frames = vec![one.expect("first frame"), two.expect("second frame")];
        frames.sort_by_key(Vec::len);
        assert_eq!(frames, vec![small, big], "each send is one intact frame");
    }

    #[tokio::test]
    async fn an_invalid_prefix_releases_the_socket_while_the_transport_is_still_held() {
        let (mut peer, accepted) = UnixStream::pair().expect("pair");
        let transport = UnixSocketTransport::from_stream(accepted);

        peer.write_all(&0u32.to_be_bytes()).await.expect("prefix");
        peer.write_all(b"body that must stay unread")
            .await
            .expect("body");

        let error = transport.recv().await.expect_err("protocol fault");
        assert!(
            matches!(&error, TransportError::Io(message) if message.contains('0')),
            "the fault names the length: {error:?}"
        );

        assert_closed(&transport).await;
        assert_peer_sees_eof(&mut peer).await;
        assert!(
            matches!(transport.send(b"late").await, Err(TransportError::Closed)),
            "nothing is sent after a framing fault"
        );
        assert!(
            matches!(transport.recv().await, Err(TransportError::Closed)),
            "nothing is received after a framing fault"
        );
    }

    #[tokio::test]
    async fn an_oversize_prefix_releases_the_socket_while_the_transport_is_still_held() {
        let (mut peer, accepted) = UnixStream::pair().expect("pair");
        let transport = UnixSocketTransport::from_stream(accepted);
        let oversize = MAX_FRAME + 1;

        peer.write_all(&oversize.to_be_bytes())
            .await
            .expect("prefix");
        peer.write_all(b"body that must stay unread")
            .await
            .expect("body");

        let error = transport.recv().await.expect_err("protocol fault");
        let named = oversize.to_string();
        assert!(
            matches!(&error, TransportError::Io(message) if message.contains(&named)),
            "the fault names the length {oversize}: {error:?}"
        );

        assert_closed(&transport).await;
        assert_peer_sees_eof(&mut peer).await;
    }

    #[tokio::test]
    async fn a_prefix_cut_short_is_terminal() {
        let (mut peer, accepted) = UnixStream::pair().expect("pair");
        let transport = UnixSocketTransport::from_stream(accepted);

        peer.write_all(&[0x00, 0x00]).await.expect("half a prefix");
        peer.shutdown().await.expect("hang up");

        let error = transport.recv().await.expect_err("truncated prefix");
        assert!(
            matches!(&error, TransportError::Io(message) if message.contains("truncated")),
            "half a prefix then EOF is Io: {error:?}"
        );

        assert_closed(&transport).await;
        assert_peer_sees_eof(&mut peer).await;
        assert!(
            matches!(transport.send(b"late").await, Err(TransportError::Closed)),
            "a send after a truncated prefix fails"
        );
        assert!(
            matches!(transport.recv().await, Err(TransportError::Closed)),
            "a recv after a truncated prefix fails"
        );
    }

    #[tokio::test]
    async fn a_body_cut_short_is_terminal() {
        let (mut peer, accepted) = UnixStream::pair().expect("pair");
        let transport = UnixSocketTransport::from_stream(accepted);

        peer.write_all(&10u32.to_be_bytes()).await.expect("prefix");
        peer.write_all(b"abc").await.expect("part of the body");
        peer.shutdown().await.expect("hang up");

        let error = transport.recv().await.expect_err("truncated body");
        assert!(
            matches!(&error, TransportError::Io(message) if message.contains("truncated")),
            "a short body is Io: {error:?}"
        );

        assert_closed(&transport).await;
        assert_peer_sees_eof(&mut peer).await;
        assert!(
            matches!(transport.send(b"late").await, Err(TransportError::Closed)),
            "a send after a truncated body fails"
        );
        assert!(
            matches!(transport.recv().await, Err(TransportError::Closed)),
            "a recv after a truncated body fails"
        );
    }

    #[tokio::test]
    async fn close_interrupts_a_send_blocked_on_a_peer_that_does_not_read() {
        let (mut peer, accepted) = UnixStream::pair().expect("pair");
        let transport = std::sync::Arc::new(UnixSocketTransport::from_stream(accepted));

        let body = vec![7u8; 8 * 1024 * 1024];
        let sending = tokio::spawn({
            let transport = std::sync::Arc::clone(&transport);
            async move { transport.send(&body).await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!sending.is_finished(), "the send is blocked on the peer");

        transport.close().await.expect("close");
        let sent = tokio::time::timeout(Duration::from_secs(5), sending)
            .await
            .expect("the blocked send wakes on close")
            .expect("send task");
        assert!(
            matches!(&sent, Err(TransportError::Closed)),
            "a send interrupted by our own close answers Closed, not Io and not success: {sent:?}"
        );

        assert_closed(&transport).await;
        assert_peer_sees_eof(&mut peer).await;
    }

    #[tokio::test]
    async fn close_is_idempotent_and_later_send_and_recv_fail() {
        let (dialer, accepted) = session().await;

        dialer.close().await.expect("close");
        dialer.close().await.expect("second close");

        assert!(
            matches!(dialer.send(b"late").await, Err(TransportError::Closed)),
            "a closed transport fails send"
        );
        assert!(
            matches!(dialer.recv().await, Err(TransportError::Closed)),
            "a closed transport fails recv"
        );
        assert!(
            matches!(accepted.recv().await, Err(TransportError::Closed)),
            "the peer sees the close as the end of the stream"
        );
    }

    #[tokio::test]
    async fn close_waits_for_teardown_instead_of_returning_early() {
        let (dialer, _accepted) = session().await;
        let dialer = std::sync::Arc::new(dialer);

        let teardown = dialer.shutdown_lock.lock().await;
        let closing = tokio::spawn({
            let dialer = std::sync::Arc::clone(&dialer);
            async move { dialer.close().await }
        });

        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !closing.is_finished(),
            "close must not resolve while the shutdown it owes has not run"
        );
        assert!(
            !dialer.shutdown_done.load(Ordering::SeqCst),
            "the socket is still open here"
        );

        drop(teardown);
        let closed = tokio::time::timeout(Duration::from_secs(5), closing)
            .await
            .expect("close resolves once the teardown runs")
            .expect("close task");
        closed.expect("close");
        assert!(
            dialer.shutdown_done.load(Ordering::SeqCst),
            "close returned only after the socket was shut down"
        );
    }

    #[tokio::test]
    async fn a_second_close_returns_only_after_the_first_teardown_finished() {
        let (dialer, _accepted) = session().await;
        let dialer = std::sync::Arc::new(dialer);

        let teardown = dialer.shutdown_lock.lock().await;
        let first = tokio::spawn({
            let dialer = std::sync::Arc::clone(&dialer);
            async move { dialer.close().await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;

        let second = tokio::spawn({
            let dialer = std::sync::Arc::clone(&dialer);
            async move { dialer.close().await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !first.is_finished() && !second.is_finished(),
            "both closes wait"
        );

        drop(teardown);
        for (name, task) in [("first", first), ("second", second)] {
            let closed = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .unwrap_or_else(|_| panic!("the {name} close resolves"))
                .expect("close task");
            closed.unwrap_or_else(|error| panic!("the {name} close is Ok: {error:?}"));
        }
        assert!(
            dialer.shutdown_done.load(Ordering::SeqCst),
            "the shutdown ran once and both closes saw it done"
        );
    }

    #[tokio::test]
    async fn the_closed_signal_fires_on_close() {
        let (dialer, _accepted) = session().await;
        let dialer = std::sync::Arc::new(dialer);

        let waiting = tokio::spawn({
            let dialer = std::sync::Arc::clone(&dialer);
            async move { dialer.closed().await }
        });
        dialer.close().await.expect("close");

        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the connection task's wait resolves on close")
            .expect("closed signal task");
    }

    /// The gate is load-bearing: with it closed the responder never reads the dialer's hello, so the
    /// session never establishes — the exact window the daemon closes before registering handlers.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_closed_gate_withholds_the_hello() {
        use spoke_connect::remote::{
            connect_responder, loopback_transport_pair, ConnectResponderOptions, RemoteIdentity,
        };

        let pair = loopback_transport_pair();
        let gated = Arc::new(GatedTransport::new(Arc::new(pair.server)));
        let responder = connect_responder(ConnectResponderOptions {
            transport: Arc::clone(&gated) as Arc<dyn Transport>,
            identity: RemoteIdentity { seed: [0x51u8; 32] },
            manifest: serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "host_id": "gate",
                "roles": ["data-store"],
                "capabilities": [],
                "namespaces": [],
                "extensions": {},
            }))
            .expect("manifest"),
            allowlist: Vec::new(),
            peer_keys: HashMap::new(),
            ports: None,
            assemble_view_policy: None,
            invoke_timeout_ms: Some(1_000),
        })
        .await;

        let client = pair.client;
        client
            .send(&serde_json::to_vec(&serde_json::json!({"op": "hello"})).expect("frame"))
            .await
            .expect("send a first frame");

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_ne!(
            responder.state(),
            spoke_connect::remote::ConnectResponderState::Established,
            "a closed gate must keep the session unestablished"
        );

        gated.open();
        let state = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let state = responder.state();
                if state != spoke_connect::remote::ConnectResponderState::Handshaking {
                    break state;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the opened gate lets the responder advance the handshake");
        assert_ne!(
            state,
            spoke_connect::remote::ConnectResponderState::Handshaking,
            "an opened gate lets the responder read"
        );
        responder.close();
    }

    /// A `recv` parked on the closed gate must end when the host rejects the session. This is the
    /// leak the daemon closes on a registration failure: the responder's read task waits here, and
    /// `close` cannot reach a task that never entered the inner transport — so a rejection must
    /// resolve the gate, not leave it closed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_rejected_gate_ends_a_parked_recv() {
        let pair = loopback_transport_pair();
        let gated = Arc::new(GatedTransport::new(Arc::new(pair.server)));
        let waiting = {
            let gated = Arc::clone(&gated);
            tokio::spawn(async move { gated.recv().await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !waiting.is_finished(),
            "the recv is parked on the closed gate"
        );

        gated.reject();
        let answered = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("a rejected gate must resolve a parked recv")
            .expect("the recv task did not panic");
        assert_eq!(
            answered.err(),
            Some(TransportError::Closed),
            "the parked recv answers Closed, so its task can end"
        );
    }

    /// Opening the gate is not a substitute: a parked recv then waits on the inner transport, which
    /// a rejected host never writes to. Pinned so a later simplification cannot swap one for the
    /// other.
    #[tokio::test(flavor = "multi_thread")]
    async fn opening_the_gate_releases_the_recv_into_the_inner_transport() {
        let pair = loopback_transport_pair();
        let gated = Arc::new(GatedTransport::new(Arc::new(pair.server)));
        let waiting = {
            let gated = Arc::clone(&gated);
            tokio::spawn(async move { gated.recv().await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        gated.open();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !waiting.is_finished(),
            "an opened gate hands the recv to the inner transport, which has no frame"
        );
        waiting.abort();
    }

    /// A transport the gate tests drive: queued inbound frames, a send that waits for a permit so a
    /// test can hold one "in flight", a send that can be refused, a close counter and a delivery
    /// signal per frame the gate reads.
    struct StubTransport {
        inbound: Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
        send_permits: Arc<Semaphore>,
        fail_sends: Arc<AtomicBool>,
        close_calls: Arc<AtomicUsize>,
        delivered: mpsc::UnboundedSender<()>,
        frames_read: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Transport for StubTransport {
        async fn send(&self, _envelope: &[u8]) -> Result<(), TransportError> {
            let _permit = Arc::clone(&self.send_permits)
                .acquire_owned()
                .await
                .expect("the send gate stays open");
            if self.fail_sends.load(Ordering::SeqCst) {
                return Err(TransportError::Io("stub refused the frame".to_string()));
            }
            Ok(())
        }

        async fn recv(&self) -> Result<Vec<u8>, TransportError> {
            let frame = self
                .inbound
                .lock()
                .await
                .recv()
                .await
                .ok_or(TransportError::Closed)?;
            let _ = self.delivered.send(());
            self.frames_read.fetch_add(1, Ordering::SeqCst);
            Ok(frame)
        }

        async fn close(&self) -> Result<(), TransportError> {
            self.close_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// A test-only transport over the gate that reports when a `recv` has read its frame and is
    /// parked waiting for the previous invoke's permit. It polls the production future itself, so
    /// the signal means that future returned `Pending` after the frame counter advanced; a `recv`
    /// that returns its frame instead (a request admitted early) never signals.
    struct ObservedGate {
        gate: Arc<SessionInvokeGate>,
        frames_read: Arc<AtomicUsize>,
        armed: std::sync::Mutex<Option<Arc<Semaphore>>>,
    }

    impl ObservedGate {
        /// Arms the park signal for the next `recv` and returns the signal to await.
        fn arm(&self) -> Arc<Semaphore> {
            let parked = Arc::new(Semaphore::new(0));
            *self.armed.lock().expect("armed lock") = Some(Arc::clone(&parked));
            parked
        }

        /// Fires the armed signal at most once.
        fn signal_park(&self) {
            if let Some(parked) = self.armed.lock().expect("armed lock").take() {
                parked.add_permits(1);
            }
        }
    }

    #[async_trait]
    impl Transport for ObservedGate {
        async fn send(&self, envelope: &[u8]) -> Result<(), TransportError> {
            self.gate.send(envelope).await
        }

        async fn recv(&self) -> Result<Vec<u8>, TransportError> {
            let baseline = self.frames_read.load(Ordering::SeqCst);
            let mut inner = Box::pin(self.gate.recv());
            std::future::poll_fn(|cx| {
                let polled = inner.as_mut().poll(cx);
                if polled.is_pending() && self.frames_read.load(Ordering::SeqCst) > baseline {
                    self.signal_park();
                }
                polled
            })
            .await
        }

        async fn close(&self) -> Result<(), TransportError> {
            self.gate.close().await
        }
    }

    /// One gate under test and the handles its assertions read. `close` is inert here, so a test
    /// can still prove the permit was released after a failure the gate ends the session for.
    struct GateHarness {
        gate: Arc<SessionInvokeGate>,
        observed: Arc<ObservedGate>,
        inbound: mpsc::UnboundedSender<Vec<u8>>,
        send_permits: Arc<Semaphore>,
        fail_sends: Arc<AtomicBool>,
        close_calls: Arc<AtomicUsize>,
        delivered: Mutex<mpsc::UnboundedReceiver<()>>,
    }

    impl GateHarness {
        fn with_hook(send_permits: usize, hook: impl Fn() + Send + Sync + 'static) -> Self {
            let (inbound, inbound_rx) = mpsc::unbounded_channel();
            let (delivered, delivered_rx) = mpsc::unbounded_channel();
            let send_permits = Arc::new(Semaphore::new(send_permits));
            let fail_sends = Arc::new(AtomicBool::new(false));
            let close_calls = Arc::new(AtomicUsize::new(0));
            let frames_read = Arc::new(AtomicUsize::new(0));
            let stub: Arc<dyn Transport> = Arc::new(StubTransport {
                inbound: Mutex::new(inbound_rx),
                send_permits: Arc::clone(&send_permits),
                fail_sends: Arc::clone(&fail_sends),
                close_calls: Arc::clone(&close_calls),
                delivered,
                frames_read: Arc::clone(&frames_read),
            });
            let gate = Arc::new(SessionInvokeGate::new(stub, hook));
            let observed = Arc::new(ObservedGate {
                gate: Arc::clone(&gate),
                frames_read,
                armed: std::sync::Mutex::new(None),
            });
            Self {
                gate,
                observed,
                inbound,
                send_permits,
                fail_sends,
                close_calls,
                delivered: Mutex::new(delivered_rx),
            }
        }

        fn enqueue(&self, envelope: Vec<u8>) {
            self.inbound.send(envelope).expect("inbound open");
        }

        /// Waits until the stub has handed one frame to the gate, so a test knows a spawned `recv`
        /// has read its frame before the next step.
        async fn next_delivery(&self) {
            let mut delivered = self.delivered.lock().await;
            tokio::time::timeout(Duration::from_secs(5), delivered.recv())
                .await
                .expect("the gate reads a frame")
                .expect("the delivery signal stays open");
        }
    }

    /// A completion hook that counts its calls, and the counter it increments.
    fn counting_hook() -> (Arc<AtomicUsize>, impl Fn() + Send + Sync + 'static) {
        let finishes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&finishes);
        (finishes, move || {
            counted.fetch_add(1, Ordering::SeqCst);
        })
    }

    fn frame(value: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&value).expect("frame serializes")
    }

    fn invoke(request_id: &str) -> Vec<u8> {
        frame(json!({
            "session_id": "session-1", "sequence": 1, "request_id": request_id,
            "op": "port.knowledge.get", "payload": { "scope_id": "m" },
        }))
    }

    fn response(request_id: &str) -> Vec<u8> {
        frame(json!({
            "session_id": "session-1", "sequence": 1, "request_id": request_id,
            "payload": { "entry_id": "v1:m:doc" },
        }))
    }

    fn refusal(request_id: &str) -> Vec<u8> {
        frame(json!({
            "session_id": "session-1", "sequence": 1, "request_id": request_id,
            "error": { "code": "invalid_input", "message": "refused" },
        }))
    }

    /// The correctness boundary: the next invoke is not handed to the responder until the previous
    /// invoke's response has reached the transport, so no later request can reset the shared
    /// request state first (`standard-cohort.md` §3.4).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_second_invoke_waits_for_the_first_response_send() {
        let (_, hook) = counting_hook();
        let harness = GateHarness::with_hook(64, hook);
        harness.enqueue(invoke("r1"));
        assert_eq!(
            harness.gate.recv().await.expect("first invoke"),
            invoke("r1")
        );

        harness.enqueue(invoke("r2"));
        let parked = harness.observed.arm();
        let waiting = {
            let observed = Arc::clone(&harness.observed);
            tokio::spawn(async move { observed.recv().await })
        };
        // The spawned `recv` read the r2 frame and parked waiting for the permit.
        let _ = tokio::time::timeout(Duration::from_secs(2), parked.acquire())
            .await
            .expect("the second invoke waits on the permit instead of being admitted")
            .expect("the park signal stays open");
        assert!(
            !waiting.is_finished(),
            "the second invoke waits for the first response"
        );

        harness.gate.send(&response("r1")).await.expect("response");
        let read = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("the response send releases the next invoke")
            .expect("recv task");
        assert_eq!(read.expect("second invoke"), invoke("r2"));
    }

    /// The hook runs after the transport accepted the response and before the permit is released.
    ///
    /// Deterministic: the hook signals that it is running and then parks, so while it is parked the
    /// permit is provably still held and the next invoke cannot be admitted; releasing the hook is
    /// the only thing that lets the send return and the next invoke proceed. Its own wait is
    /// bounded, so a broken implementation fails the test instead of hanging the binary.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_completion_hook_runs_after_the_send_and_before_the_permit_is_released() {
        let finishes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&finishes);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = std::sync::Mutex::new(release_rx);
        let harness = GateHarness::with_hook(0, move || {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = entered_tx.send(());
            let released = release_rx.lock().expect("release lock");
            let _ = released.recv_timeout(Duration::from_secs(10));
        });
        harness.enqueue(invoke("r1"));
        harness.gate.recv().await.expect("first invoke");

        harness.enqueue(invoke("r2"));
        let mut waiting = {
            let gate = Arc::clone(&harness.gate);
            tokio::spawn(async move { gate.recv().await })
        };
        let sending = {
            let gate = Arc::clone(&harness.gate);
            tokio::spawn(async move { gate.send(&response("r1")).await })
        };

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            finishes.load(Ordering::SeqCst),
            0,
            "the transport send has not returned, so the request is not complete"
        );
        assert!(!sending.is_finished(), "the send is held in flight");

        // Let the send through: it hands the frame to the transport, then runs the hook.
        harness.send_permits.add_permits(1);
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the hook runs after the send returns");
        assert_eq!(finishes.load(Ordering::SeqCst), 1);
        assert!(!sending.is_finished(), "the send waits for the hook");
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut waiting)
                .await
                .is_err(),
            "the next invoke cannot be admitted while the hook is parked and the permit is held"
        );

        release_tx.send(()).expect("release the hook");
        sending
            .await
            .expect("send task")
            .expect("the response is accepted");
        let next = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the permit is released once the hook returns")
            .expect("recv task");
        assert_eq!(next.expect("second invoke"), invoke("r2"));
        assert_eq!(finishes.load(Ordering::SeqCst), 1, "the hook ran once");
    }

    /// Hello, responses to this side's reverse invokes and unsolicited events never take, hold or
    /// release the permit, and a response to another correlation does not complete this request.
    #[tokio::test(flavor = "multi_thread")]
    async fn hello_reverse_responses_and_events_pass_without_the_permit() {
        let (finishes, hook) = counting_hook();
        let harness = GateHarness::with_hook(64, hook);
        harness.enqueue(invoke("r1"));
        harness.gate.recv().await.expect("first invoke");

        for envelope in [
            json!({ "peer_id": "p", "nonce": "n", "host": {}, "signature": "s" }),
            json!({
                "session_id": "session-1", "sequence": 9, "request_id": "reverse-1",
                "payload": { "ok": true },
            }),
            json!({ "event": "session.closed" }),
        ] {
            let bytes = frame(envelope);
            harness.enqueue(bytes.clone());
            let read = tokio::time::timeout(Duration::from_secs(2), harness.gate.recv())
                .await
                .expect("a non-invoke frame is not serialized")
                .expect("the frame arrives");
            assert_eq!(read, bytes);
        }
        assert_eq!(
            finishes.load(Ordering::SeqCst),
            0,
            "no non-invoke frame completes the request"
        );

        harness.gate.send(&response("other")).await.expect("send");
        harness.enqueue(invoke("r2"));
        let parked = harness.observed.arm();
        let waiting = {
            let observed = Arc::clone(&harness.observed);
            tokio::spawn(async move { observed.recv().await })
        };
        // The spawned `recv` read the r2 frame and parked waiting for the permit.
        let _ = tokio::time::timeout(Duration::from_secs(2), parked.acquire())
            .await
            .expect("the second invoke waits on the permit instead of being admitted")
            .expect("the park signal stays open");
        assert!(
            !waiting.is_finished(),
            "an unrelated response does not release the permit"
        );

        harness.gate.send(&response("r1")).await.expect("response");
        tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("the matching response releases the permit")
            .expect("recv task")
            .expect("second invoke");
    }

    /// A refusal is a matching response: it completes the request and frees the permit.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_refusal_response_completes_the_request_too() {
        let (finishes, hook) = counting_hook();
        let harness = GateHarness::with_hook(64, hook);
        harness.enqueue(invoke("r1"));
        harness.gate.recv().await.expect("invoke");

        harness.gate.send(&refusal("r1")).await.expect("refusal");
        assert_eq!(finishes.load(Ordering::SeqCst), 1);

        harness.enqueue(invoke("r2"));
        let next = tokio::time::timeout(Duration::from_secs(2), harness.gate.recv())
            .await
            .expect("the refusal released the permit")
            .expect("invoke");
        assert_eq!(next, invoke("r2"));
    }

    /// A request-shaped frame the responder can never answer ends the session instead of holding
    /// the permit: `dispatch_invoke` needs string `session_id`, `request_id` and `op`, and both
    /// response builders silently drop a frame whose `session_id` or `request_id` is not a string.
    /// Without the close the next invoke would wait forever for a reply that cannot be sent.
    #[tokio::test(flavor = "multi_thread")]
    async fn unanswerable_request_shapes_end_the_session() {
        for (case, session_id, request_id, op) in [
            (
                "non-string session_id",
                json!(7),
                json!("r1"),
                json!("port.knowledge.get"),
            ),
            (
                "non-string request_id",
                json!("session-1"),
                json!(7),
                json!("port.knowledge.get"),
            ),
            ("non-string op", json!("session-1"), json!("r1"), json!(7)),
        ] {
            let (finishes, hook) = counting_hook();
            let harness = GateHarness::with_hook(64, hook);
            harness.enqueue(frame(json!({
                "session_id": session_id, "sequence": 1, "request_id": request_id,
                "op": op, "payload": {},
            })));
            harness.enqueue(invoke("r2"));

            match harness.gate.recv().await {
                Err(TransportError::Closed) => {}
                other => panic!("{case}: the session must end, not read {other:?}"),
            }
            assert_eq!(
                harness.close_calls.load(Ordering::SeqCst),
                1,
                "{case}: the gate closes the connection"
            );
            assert_eq!(
                finishes.load(Ordering::SeqCst),
                0,
                "{case}: nothing is admitted"
            );
            // The buffered answerable invoke is refused, not dispatched; answering at once (rather
            // than waiting) also shows no permit was left stranded.
            match tokio::time::timeout(Duration::from_secs(2), harness.gate.recv()).await {
                Ok(Err(TransportError::Closed)) => {}
                other => panic!("{case}: the buffered invoke is refused after closure: {other:?}"),
            }
        }
    }

    /// A present non-numeric `sequence` is answerable: the pinned gate denies it and the refusal
    /// echoes the `-1` sentinel, so it keeps normal refusal handling and releases the permit.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_non_numeric_sequence_is_answered_with_a_refusal() {
        let (finishes, hook) = counting_hook();
        let harness = GateHarness::with_hook(64, hook);
        let malformed_sequence = frame(json!({
            "session_id": "session-1", "sequence": "one", "request_id": "r1",
            "op": "port.knowledge.get", "payload": {},
        }));
        harness.enqueue(malformed_sequence.clone());
        assert_eq!(
            harness
                .gate
                .recv()
                .await
                .expect("admitted for the deny branch"),
            malformed_sequence
        );
        assert_eq!(
            harness.close_calls.load(Ordering::SeqCst),
            0,
            "an answerable refusal does not end the session"
        );

        let denial = frame(json!({
            "session_id": "session-1", "sequence": -1, "request_id": "r1",
            "error": { "code": "invalid_sequence", "message": "not the next expected" },
        }));
        harness.gate.send(&denial).await.expect("the refusal send");
        assert_eq!(
            finishes.load(Ordering::SeqCst),
            1,
            "the refusal completes the request"
        );

        harness.enqueue(invoke("r2"));
        let next = tokio::time::timeout(Duration::from_secs(2), harness.gate.recv())
            .await
            .expect("the refusal released the permit")
            .expect("next invoke");
        assert_eq!(next, invoke("r2"));
    }

    /// A matching response the transport refuses is terminal, and a request already waiting on the
    /// permit is not dispatched afterwards: the first request is still completed and its permit
    /// released, but the buffered second request answers `Closed` instead of reaching the responder.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_response_send_does_not_dispatch_a_request_waiting_on_the_permit() {
        let (finishes, hook) = counting_hook();
        let harness = GateHarness::with_hook(64, hook);
        harness.enqueue(invoke("r1"));
        assert_eq!(
            harness.gate.recv().await.expect("first invoke"),
            invoke("r1")
        );
        harness.next_delivery().await;

        // Read the second request before the failure, so it is parked on the first invoke's permit.
        harness.enqueue(invoke("r2"));
        let waiting = {
            let gate = Arc::clone(&harness.gate);
            tokio::spawn(async move { gate.recv().await })
        };
        harness.next_delivery().await;

        harness.fail_sends.store(true, Ordering::SeqCst);
        let error = harness
            .gate
            .send(&response("r1"))
            .await
            .expect_err("the send is refused");
        assert!(matches!(error, TransportError::Io(_)), "{error:?}");
        assert_eq!(
            finishes.load(Ordering::SeqCst),
            1,
            "the first request is completed anyway"
        );
        assert_eq!(
            harness.close_calls.load(Ordering::SeqCst),
            1,
            "the session ends"
        );

        let buffered = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the buffered request does not wait on a stranded permit")
            .expect("recv task");
        match buffered {
            Err(TransportError::Closed) => {}
            other => panic!(
                "a request already waiting on the permit is not dispatched after closure: {other:?}"
            ),
        }
        // The waiter is settled, so nothing can hold the permit transiently: the failed request
        // released it rather than leaking it with the ended session.
        assert!(
            harness.gate.permit.try_lock().is_ok(),
            "the failed request releases the permit"
        );
    }

    /// An explicit close is the same terminal state: a request parked on the permit is woken and
    /// refused instead of being dispatched into a closed session.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_explicit_close_refuses_a_request_parked_on_the_permit() {
        let (finishes, hook) = counting_hook();
        let harness = GateHarness::with_hook(64, hook);
        harness.enqueue(invoke("r1"));
        assert_eq!(
            harness.gate.recv().await.expect("first invoke"),
            invoke("r1")
        );
        harness.next_delivery().await;

        harness.enqueue(invoke("r2"));
        let waiting = {
            let gate = Arc::clone(&harness.gate);
            tokio::spawn(async move { gate.recv().await })
        };
        harness.next_delivery().await;

        harness.gate.close().await.expect("close the session");
        assert_eq!(
            harness.close_calls.load(Ordering::SeqCst),
            1,
            "the transport is closed"
        );
        let buffered = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the parked request wakes on close")
            .expect("recv task");
        match buffered {
            Err(TransportError::Closed) => {}
            other => panic!("a parked request is refused after close: {other:?}"),
        }
        assert_eq!(
            finishes.load(Ordering::SeqCst),
            0,
            "no request completes on close"
        );
    }

    /// The real transport refuses a frame above [`MAX_FRAME`] without closing the socket, so the
    /// gate must be the one that ends the session — otherwise the peer would wait for a response
    /// that was never written.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_oversized_response_ends_the_real_session() {
        let (mut peer, accepted) = UnixStream::pair().expect("pair");
        let transport = Arc::new(UnixSocketTransport::from_stream(accepted));
        let finishes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&finishes);
        let gate = Arc::new(SessionInvokeGate::new(
            Arc::clone(&transport) as Arc<dyn Transport>,
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
            },
        ));

        let request = invoke("r1");
        peer.write_all(&u32::try_from(request.len()).expect("len").to_be_bytes())
            .await
            .expect("prefix");
        peer.write_all(&request).await.expect("body");
        assert_eq!(gate.recv().await.expect("the request arrives"), request);

        let oversized = frame(json!({
            "session_id": "session-1", "sequence": 1, "request_id": "r1",
            "payload": { "text": "x".repeat(MAX_FRAME as usize) },
        }));
        assert!(oversized.len() > MAX_FRAME as usize);
        let error = gate
            .send(&oversized)
            .await
            .expect_err("an oversized frame is refused");
        assert!(
            matches!(&error, TransportError::Io(message) if message.contains("nothing sent")),
            "{error:?}"
        );
        assert_eq!(
            finishes.load(Ordering::SeqCst),
            1,
            "the request is completed anyway"
        );
        assert!(
            gate.permit.try_lock().is_ok(),
            "the failed request releases the permit"
        );
        tokio::time::timeout(Duration::from_secs(5), transport.closed())
            .await
            .expect("the gate ends the session the transport left established");
        assert_peer_sees_eof(&mut peer).await;
    }

    /// Each session owns its permit: one session's in-flight invoke never serializes another's.
    #[tokio::test(flavor = "multi_thread")]
    async fn different_sessions_hold_separate_permits() {
        let (_, first_hook) = counting_hook();
        let (_, second_hook) = counting_hook();
        let first = GateHarness::with_hook(64, first_hook);
        let second = GateHarness::with_hook(64, second_hook);
        first.enqueue(invoke("a1"));
        second.enqueue(invoke("b1"));

        let (a, b) = tokio::join!(first.gate.recv(), second.gate.recv());
        assert_eq!(a.expect("session a"), invoke("a1"));
        assert_eq!(b.expect("session b"), invoke("b1"));
    }
}
