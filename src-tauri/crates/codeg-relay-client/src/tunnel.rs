//! The Device end of a tunnel (§10): frames inside Noise transport messages,
//! Device-opened streams for HTTP exchanges and WebSockets, credit-based
//! flow control, heartbeats and rekeying.
//!
//! One task (the actor) owns the Noise session and every stream; the public
//! handles talk to it through a command channel. A second task writes the
//! encrypted messages to the socket, so that a slow socket never stops the
//! actor from reading. Flow control follows the Host's bookkeeping exactly
//! (the Shell's `tunnel.ts` does the same):
//! - A sender takes `n` from the stream and the connection window when it
//!   queues a `DATA` frame and gets it back through `CREDIT`.
//! - A receiver credits each `DATA` frame once it is consumed: HTTP response
//!   bodies when the caller takes the chunk (backpressure), WebSocket data
//!   on arrival (a message may be larger than the window).
//! - A `RESET` (from either side) ends the stream's accounting at once: the
//!   sender restores whatever was still outstanding, the receiver stops
//!   crediting, and frames racing the reset are dropped (`DATA` is still
//!   credited; the Host ignores that credit).
//! - After a normal release late `CREDIT`s still restore the connection
//!   window, up to what the stream had outstanding.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use codeg_relay_proto::{
    close, consts, reason, Ctrl, Flags, Frame, HttpOpen, NoiseTransport, Op, RespOpen, WsAccept,
    WsClose, WsOpen, WsReject, ALLOWED_WS_PATHS, CONN_WINDOW, MAX_FRAME_PAYLOAD, STREAM_WINDOW,
};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, Stream, StreamExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;

use crate::connect::{close_code, Socket, ABNORMAL};
use crate::error::{CloseReason, Error};
use crate::types::{
    invalid_request, BodyStream, HostInfo, HttpRequest, HttpResponse, RelayRoute, Timings,
    WsMessage,
};

/// DATA frames carry at most this much (the Shell's upload slice).
const DATA_SLICE: usize = consts::SHELL_UPLOAD_SLICE;
/// Released stream ids remembered for frames racing the release.
const MAX_RELEASED: usize = 4096;
/// A WebSocket close reason is at most 123 bytes of UTF-8.
const MAX_CLOSE_REASON: usize = 123;
/// Encrypted messages handed to the socket writer ahead of the socket.
const WRITER_QUEUE: usize = 8;
const NORMAL_CLOSURE: u16 = 1000;
const GOING_AWAY: u16 = 1001;

// ─── Public handles ─────────────────────────────────────────────────────

/// A ready tunnel to one Host. Cheap to clone; when the last clone is
/// dropped the tunnel closes (as with [`Tunnel::close`]).
#[derive(Clone)]
pub struct Tunnel {
    handle: Arc<Handle>,
}

impl std::fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tunnel")
            .field("host", &self.host_info().host_name)
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

struct Handle {
    cmd: mpsc::UnboundedSender<Cmd>,
    core: Arc<Core>,
    closed: watch::Receiver<Option<CloseReason>>,
    relays: watch::Receiver<Vec<RelayRoute>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.cmd.send(Cmd::Close);
    }
}

/// What the actor shares with the handles.
struct Core {
    info: Mutex<HostInfo>,
    ready: AtomicBool,
    next_key: AtomicU64,
}

impl Tunnel {
    /// The Host's version, build and name (from CTRL `ready`).
    pub fn host_info(&self) -> HostInfo {
        self.handle
            .core
            .info
            .lock()
            .map(|info| info.clone())
            .unwrap_or_default()
    }

    /// Sends one HTTP request. Resolves with the response head; the body
    /// follows as a stream. Dropping the future before the head, or the
    /// body before its end, resets the stream.
    pub async fn http(
        &self,
        req: HttpRequest,
        body: Option<BodyStream>,
    ) -> Result<HttpResponse, Error> {
        self.check_ready()?;
        if !req.path.starts_with('/') {
            return Err(invalid_request("the path must start with /"));
        }
        let open = HttpOpen {
            method: req.method,
            path: req.path,
            query: strip_question_mark(req.query),
            headers: req.headers,
        };
        let payload =
            serde_json::to_vec(&open).map_err(|e| Error::InvalidRequest(e.to_string()))?;
        if payload.len() > MAX_FRAME_PAYLOAD {
            return Err(invalid_request("the request head is larger than one frame"));
        }
        let key = self.next_key();
        let (head_tx, head_rx) = oneshot::channel();
        let (body_tx, body_rx) = mpsc::unbounded_channel();
        let cmd = self.handle.cmd.clone();
        let mut pump = None;
        let (started, stop) = match body {
            Some(body) => {
                let (started_tx, started_rx) = oneshot::channel();
                let (stop_tx, stop_rx) = oneshot::channel();
                pump = Some((started_rx, stop_rx, body));
                (Some(started_tx), Some(stop_tx))
            }
            None => (None, None),
        };
        cmd.send(Cmd::OpenHttp(OpenHttp {
            key,
            payload,
            fin: pump.is_none(),
            head: head_tx,
            body: body_tx,
            started,
            stop,
        }))
        .map_err(|_| self.closed_error())?;
        let mut guard = OpenGuard {
            cmd: cmd.clone(),
            key,
            armed: true,
        };
        if let Some((started_rx, stop_rx, body)) = pump {
            tokio::spawn(pump_body(cmd.clone(), key, started_rx, stop_rx, body));
        }
        let head = match head_rx.await {
            Ok(head) => head?,
            Err(_) => return Err(self.closed_error()),
        };
        guard.armed = false;
        Ok(HttpResponse {
            status: head.status,
            headers: head.headers,
            body: Box::pin(Body {
                rx: body_rx,
                cmd,
                stream: head.stream,
                done: head.fin,
            }),
        })
    }

    /// Opens a WebSocket to `path` (`/ws/events` or `/ws/browser-tunnel`).
    /// Resolves on `WS_ACCEPT`; `WS_REJECT` is [`Error::WsRejected`].
    /// Dropping both halves of the socket closes it (1001).
    pub async fn websocket(
        &self,
        path: &str,
        query: &str,
        protocols: Vec<String>,
    ) -> Result<WebSocket, Error> {
        self.check_ready()?;
        if !ALLOWED_WS_PATHS.contains(&path) {
            return Err(Error::WsRejected { status: 404 });
        }
        let open = WsOpen {
            path: path.to_string(),
            query: strip_question_mark(query.to_string()),
            protocols,
        };
        let payload =
            serde_json::to_vec(&open).map_err(|e| Error::InvalidRequest(e.to_string()))?;
        if payload.len() > MAX_FRAME_PAYLOAD {
            return Err(Error::WsRejected { status: 414 });
        }
        let key = self.next_key();
        let (reply_tx, reply_rx) = oneshot::channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let cmd = self.handle.cmd.clone();
        cmd.send(Cmd::OpenWs(OpenWs {
            key,
            payload,
            reply: reply_tx,
            events: events_tx,
        }))
        .map_err(|_| self.closed_error())?;
        let mut guard = OpenGuard {
            cmd: cmd.clone(),
            key,
            armed: true,
        };
        let protocol = match reply_rx.await {
            Ok(reply) => reply?,
            Err(_) => return Err(self.closed_error()),
        };
        guard.armed = false;
        let shared = Arc::new(WsShared {
            cmd: cmd.clone(),
            key,
        });
        Ok(WebSocket {
            protocol,
            sender: WsSender {
                shared: shared.clone(),
            },
            receiver: WsReceiver {
                rx: events_rx,
                _shared: shared,
            },
        })
    }

    /// Whether the app is visible: sends CTRL `presence` (once ready) and
    /// switches the `PING` cadence and idle limit (§10.4).
    pub fn set_presence(&self, visible: bool) {
        let _ = self.handle.cmd.send(Cmd::Presence(visible));
    }

    /// The app came back to the foreground (or the network came back):
    /// sends a `PING` now; if nothing arrives within the probe timeout
    /// (5 s), the tunnel closes ([`CloseReason::Idle`]).
    pub fn ping_now(&self) {
        let _ = self.handle.cmd.send(Cmd::Probe(None));
    }

    /// [`Tunnel::ping_now`], resolving once the Host is heard from:
    /// `true` when anything arrives, `false` when the tunnel ends first.
    pub async fn answers(&self) -> bool {
        let (heard_tx, heard_rx) = oneshot::channel();
        let _ = self.handle.cmd.send(Cmd::Probe(Some(heard_tx)));
        heard_rx.await.is_ok()
    }

    /// Closes the tunnel on purpose: CTRL `bye{shutdown}` when ready, then
    /// the socket. Idempotent; [`Tunnel::closed`] resolves with
    /// [`CloseReason::Local`].
    pub fn close(&self) {
        let _ = self.handle.cmd.send(Cmd::Close);
    }

    /// Resolves once the tunnel has ended, with the reason.
    pub async fn closed(&self) -> CloseReason {
        let mut rx = self.handle.closed.clone();
        loop {
            if let Some(reason) = rx.borrow_and_update().clone() {
                return reason;
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone().unwrap_or(CloseReason::Local);
            }
        }
    }

    /// Whether both are handles of one tunnel.
    pub fn same_as(&self, other: &Tunnel) -> bool {
        Arc::ptr_eq(&self.handle, &other.handle)
    }

    pub fn is_closed(&self) -> bool {
        self.handle.closed.borrow().is_some()
    }

    /// The Host's relay list: the one from `pair.ok` (or the stored
    /// credentials), then every `relays.update`. The caller persists it.
    pub fn relays(&self) -> watch::Receiver<Vec<RelayRoute>> {
        self.handle.relays.clone()
    }

    pub(crate) fn close_reason(&self) -> Option<CloseReason> {
        self.handle.closed.borrow().clone()
    }

    fn next_key(&self) -> u64 {
        self.handle.core.next_key.fetch_add(1, Ordering::Relaxed)
    }

    fn closed_error(&self) -> Error {
        match self.close_reason() {
            Some(reason) => reason.to_error(),
            None => Error::TunnelClosed("the tunnel is gone".into()),
        }
    }

    fn check_ready(&self) -> Result<(), Error> {
        if let Some(reason) = self.close_reason() {
            return Err(reason.to_error());
        }
        if !self.handle.core.ready.load(Ordering::Acquire) {
            return Err(Error::TunnelClosed("the tunnel is not ready".into()));
        }
        Ok(())
    }
}

fn strip_question_mark(query: String) -> String {
    match query.strip_prefix('?') {
        Some(rest) => rest.to_string(),
        None => query,
    }
}

/// Sends `Cancel` when the opening future is dropped before its answer.
struct OpenGuard {
    cmd: mpsc::UnboundedSender<Cmd>,
    key: u64,
    armed: bool,
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.cmd.send(Cmd::Cancel {
                key: self.key,
                error: None,
            });
        }
    }
}

/// Streams a request body as DATA, then an empty DATA with FIN.
async fn pump_body(
    cmd: mpsc::UnboundedSender<Cmd>,
    key: u64,
    started: oneshot::Receiver<()>,
    mut stop: oneshot::Receiver<()>,
    mut body: BodyStream,
) {
    if started.await.is_err() {
        return;
    }
    loop {
        let next = tokio::select! {
            _ = &mut stop => return,
            next = body.next() => next,
        };
        let (bytes, fin) = match next {
            Some(Ok(bytes)) if bytes.is_empty() => continue,
            Some(Ok(bytes)) => (bytes, false),
            Some(Err(error)) => {
                let _ = cmd.send(Cmd::Cancel {
                    key,
                    error: Some(Error::InvalidRequest(format!(
                        "the request body failed: {error}"
                    ))),
                });
                return;
            }
            None => (Bytes::new(), true),
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        let item = SendItem::Data {
            bytes,
            binary: false,
            fin,
        };
        if cmd
            .send(Cmd::Send {
                key,
                item,
                ack: Some(ack_tx),
            })
            .is_err()
        {
            return;
        }
        let acked = tokio::select! {
            _ = &mut stop => return,
            acked = ack_rx => acked,
        };
        if fin || !matches!(acked, Ok(Ok(()))) {
            return;
        }
    }
}

/// A response body: credits each chunk as the caller takes it.
struct Body {
    rx: mpsc::UnboundedReceiver<BodyEvent>,
    cmd: mpsc::UnboundedSender<Cmd>,
    stream: u32,
    done: bool,
}

impl Stream for Body {
    type Item = Result<Bytes, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            if self.done {
                return Poll::Ready(None);
            }
            match self.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Some(BodyEvent::Data(bytes))) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    let _ = self.cmd.send(Cmd::Credit {
                        stream: self.stream,
                        n: bytes.len() as u32,
                    });
                    return Poll::Ready(Some(Ok(bytes)));
                }
                Poll::Ready(Some(BodyEvent::End)) => {
                    self.done = true;
                    return Poll::Ready(None);
                }
                Poll::Ready(Some(BodyEvent::Error(error))) => {
                    self.done = true;
                    return Poll::Ready(Some(Err(error)));
                }
                Poll::Ready(None) => {
                    self.done = true;
                    return Poll::Ready(Some(Err(Error::TunnelClosed(
                        "the tunnel ended during the response".into(),
                    ))));
                }
            }
        }
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.rx.close();
        let mut discarded: u32 = 0;
        while let Ok(event) = self.rx.try_recv() {
            if let BodyEvent::Data(bytes) = event {
                discarded = discarded.saturating_add(bytes.len() as u32);
            }
        }
        let _ = self.cmd.send(Cmd::BodyDropped {
            stream: self.stream,
            discarded,
        });
    }
}

/// A WebSocket bridged through the tunnel.
#[derive(Debug)]
pub struct WebSocket {
    /// The subprotocol the Host's server chose.
    pub protocol: Option<String>,
    pub sender: WsSender,
    pub receiver: WsReceiver,
}

/// Sends WebSocket messages; [`WsMessage::Close`] closes the socket.
#[derive(Clone)]
pub struct WsSender {
    shared: Arc<WsShared>,
}

impl std::fmt::Debug for WsSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsSender").finish_non_exhaustive()
    }
}

impl WsSender {
    /// Queues one message (subject to flow control). Fails once the socket
    /// is closing or gone.
    pub async fn send(&mut self, msg: WsMessage) -> Result<(), Error> {
        let item = match msg {
            WsMessage::Text(text) => SendItem::Data {
                bytes: Bytes::from(text.into_bytes()),
                binary: false,
                fin: true,
            },
            WsMessage::Binary(bytes) => SendItem::Data {
                bytes,
                binary: true,
                fin: true,
            },
            WsMessage::Close { code, reason } => SendItem::WsClose {
                code,
                reason: truncate_reason(&reason),
            },
        };
        if let SendItem::Data { bytes, .. } = &item {
            if bytes.len() > consts::MAX_WS_MESSAGE {
                return Err(invalid_request("the WebSocket message is too large"));
            }
        }
        let (ack_tx, ack_rx) = oneshot::channel();
        self.shared
            .cmd
            .send(Cmd::Send {
                key: self.shared.key,
                item,
                ack: Some(ack_tx),
            })
            .map_err(|_| Error::TunnelClosed("the tunnel is gone".into()))?;
        match ack_rx.await {
            Ok(result) => result,
            Err(_) => Err(Error::TunnelClosed("the tunnel is gone".into())),
        }
    }
}

/// Receives WebSocket messages. A [`WsMessage::Close`] is the Host's close;
/// `None` after it, or without it when the stream or tunnel ended abnormally.
pub struct WsReceiver {
    rx: mpsc::UnboundedReceiver<WsMessage>,
    _shared: Arc<WsShared>,
}

impl std::fmt::Debug for WsReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsReceiver").finish_non_exhaustive()
    }
}

impl WsReceiver {
    pub async fn recv(&mut self) -> Option<WsMessage> {
        self.rx.recv().await
    }
}

impl Stream for WsReceiver {
    type Item = WsMessage;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<WsMessage>> {
        self.rx.poll_recv(cx)
    }
}

/// Dropped with the last half of a WebSocket.
struct WsShared {
    cmd: mpsc::UnboundedSender<Cmd>,
    key: u64,
}

impl Drop for WsShared {
    fn drop(&mut self) {
        let _ = self.cmd.send(Cmd::WsDropped { key: self.key });
    }
}

fn truncate_reason(reason: &str) -> String {
    let mut end = 0;
    for (index, ch) in reason.char_indices() {
        let next = index + ch.len_utf8();
        if next > MAX_CLOSE_REASON {
            break;
        }
        end = next;
    }
    reason[..end].to_string()
}

// ─── Commands ───────────────────────────────────────────────────────────

enum Cmd {
    OpenHttp(OpenHttp),
    OpenWs(OpenWs),
    Send {
        key: u64,
        item: SendItem,
        ack: Option<oneshot::Sender<Result<(), Error>>>,
    },
    /// The opening future was dropped (`error: None`), or the request body
    /// failed: abandon the stream.
    Cancel {
        key: u64,
        error: Option<Error>,
    },
    /// The caller took `n` bytes of a response body.
    Credit {
        stream: u32,
        n: u32,
    },
    /// The caller dropped a response body before its end.
    BodyDropped {
        stream: u32,
        discarded: u32,
    },
    WsDropped {
        key: u64,
    },
    Presence(bool),
    /// Sends a `PING` now; the sender hears of the next frame to arrive.
    Probe(Option<oneshot::Sender<()>>),
    Close,
}

struct OpenHttp {
    key: u64,
    payload: Vec<u8>,
    fin: bool,
    head: oneshot::Sender<Result<HttpHead, Error>>,
    body: mpsc::UnboundedSender<BodyEvent>,
    started: Option<oneshot::Sender<()>>,
    stop: Option<oneshot::Sender<()>>,
}

struct OpenWs {
    key: u64,
    payload: Vec<u8>,
    reply: oneshot::Sender<Result<Option<String>, Error>>,
    events: mpsc::UnboundedSender<WsMessage>,
}

enum QueuedOpen {
    Http(OpenHttp),
    Ws(OpenWs),
}

impl QueuedOpen {
    fn key(&self) -> u64 {
        match self {
            QueuedOpen::Http(open) => open.key,
            QueuedOpen::Ws(open) => open.key,
        }
    }

    fn fail(self, error: Error) {
        match self {
            QueuedOpen::Http(open) => {
                let _ = open.head.send(Err(error));
            }
            QueuedOpen::Ws(open) => {
                let _ = open.reply.send(Err(error));
            }
        }
    }
}

enum SendItem {
    Data {
        bytes: Bytes,
        binary: bool,
        fin: bool,
    },
    WsClose {
        code: u16,
        reason: String,
    },
}

struct HttpHead {
    stream: u32,
    status: u16,
    headers: Vec<(String, String)>,
    /// `RESP_OPEN` carried FIN: no body.
    fin: bool,
}

enum BodyEvent {
    Data(Bytes),
    End,
    Error(Error),
}

// ─── Spawning ───────────────────────────────────────────────────────────

/// Which handshake the tunnel comes from (§10.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Pair,
    Resume,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Pairing: waiting for `pair.pending`.
    PairPending,
    /// Pairing: waiting for the Host user's decision.
    PairDecision,
    /// Pairing: `pair.ok` arrived, waiting for `ready`.
    PairReady,
    /// Resume: the first transport message decides.
    ResumeFirst,
    Ready,
}

/// Starts a tunnel right after the Noise handshake (heartbeats run while
/// the Host user decides). The receiver gets the CTRL messages before and
/// including `ready` (and `auth.fail`).
pub(crate) fn spawn(
    socket: Socket,
    transport: NoiseTransport,
    mode: Mode,
    info: HostInfo,
    relays: Vec<RelayRoute>,
    visible: bool,
    timings: Timings,
) -> (Tunnel, mpsc::UnboundedReceiver<Ctrl>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (setup_tx, setup_rx) = mpsc::unbounded_channel();
    let (closed_tx, closed_rx) = watch::channel(None);
    let (relays_tx, relays_rx) = watch::channel(relays);
    let core = Arc::new(Core {
        info: Mutex::new(info),
        ready: AtomicBool::new(false),
        next_key: AtomicU64::new(1),
    });
    let (sink, stream) = socket.split();
    let (writer_tx, writer_rx) = mpsc::channel(WRITER_QUEUE);
    let (failed_tx, failed_rx) = oneshot::channel();
    tokio::spawn(write_loop(
        sink,
        writer_rx,
        failed_tx,
        timings.write_timeout,
    ));
    let now = Instant::now();
    let ping_every = if visible {
        timings.visible_ping
    } else {
        timings.hidden_ping
    };
    let actor = Actor {
        transport,
        core: core.clone(),
        phase: match mode {
            Mode::Pair => Phase::PairPending,
            Mode::Resume => Phase::ResumeFirst,
        },
        streams: HashMap::new(),
        by_key: HashMap::new(),
        released: HashMap::new(),
        released_order: VecDeque::new(),
        next_stream_id: 1,
        conn_send_window: CONN_WINDOW,
        conn_recv_outstanding: 0,
        reassembly: 0,
        open_queue: VecDeque::new(),
        urgent: VecDeque::new(),
        schedule: VecDeque::new(),
        visible,
        last_recv: now,
        idle_since: now,
        next_ping: now + ping_every,
        probe_deadline: None,
        probed_by: Vec::new(),
        sent_since_rekey: 0,
        last_rekey: now,
        rekey_queued: false,
        setup: Some(setup_tx),
        bye: None,
        revoked: None,
        closed: false,
        closed_tx,
        relays_tx,
        writer: writer_tx,
        t: timings,
    };
    tokio::spawn(actor.run(stream, cmd_rx, failed_rx));
    let tunnel = Tunnel {
        handle: Arc::new(Handle {
            cmd: cmd_tx,
            core,
            closed: closed_rx,
            relays: relays_rx,
        }),
    };
    (tunnel, setup_rx)
}

enum WriterMsg {
    Data(Vec<u8>),
    Close(u16, String),
}

/// Writes encrypted messages in order. A message the socket does not take
/// within `timeout` ends the tunnel (§10.2).
async fn write_loop(
    mut sink: SplitSink<Socket, Message>,
    mut rx: mpsc::Receiver<WriterMsg>,
    failed: oneshot::Sender<()>,
    timeout: Duration,
) {
    while let Some(message) = rx.recv().await {
        match message {
            WriterMsg::Data(bytes) => {
                let sent = tokio::time::timeout(timeout, sink.send(Message::binary(bytes))).await;
                if !matches!(sent, Ok(Ok(()))) {
                    let _ = failed.send(());
                    let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
                    return;
                }
            }
            WriterMsg::Close(code, reason) => {
                let frame = CloseFrame {
                    code: CloseCode::from(code),
                    reason: reason.into(),
                };
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    sink.send(Message::Close(Some(frame))),
                )
                .await;
                let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
                return;
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), sink.close()).await;
}

// ─── The actor ──────────────────────────────────────────────────────────

/// A frame the protocol does not allow: the tunnel closes with `code`.
struct Violation {
    code: u16,
    detail: String,
}

fn violation(detail: impl Into<String>) -> Violation {
    Violation {
        code: close::PROTOCOL,
        detail: detail.into(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Recv {
    Head,
    Body,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WsPhase {
    Opening,
    Open,
    /// Our `WS_CLOSE` is queued or sent.
    Closing,
    Done,
}

struct HttpState {
    fin_queued: bool,
    fin_sent: bool,
    recv: Recv,
    head: Option<oneshot::Sender<Result<HttpHead, Error>>>,
    body: mpsc::UnboundedSender<BodyEvent>,
    /// Dropped with the stream: stops the request body pump.
    _stop: Option<oneshot::Sender<()>>,
}

struct WsState {
    phase: WsPhase,
    close_sent: bool,
    close_received: bool,
    partial: Vec<Bytes>,
    partial_size: usize,
    partial_binary: bool,
    close_deadline: Option<Instant>,
    reply: Option<oneshot::Sender<Result<Option<String>, Error>>>,
    events: Option<mpsc::UnboundedSender<WsMessage>>,
}

enum Kind {
    Http(HttpState),
    Ws(WsState),
}

struct Pending {
    item: SendItem,
    offset: usize,
    ack: Option<oneshot::Sender<Result<(), Error>>>,
}

struct StreamState {
    id: u32,
    key: u64,
    send_window: u32,
    out: VecDeque<Frame>,
    scheduled: bool,
    open_sent: bool,
    recv_outstanding: u32,
    pending: VecDeque<Pending>,
    blocked_since: Option<Instant>,
    kind: Kind,
}

impl StreamState {
    fn fail_pending(&mut self, error: &Error) {
        for pending in self.pending.drain(..) {
            if let Some(ack) = pending.ack {
                let _ = ack.send(Err(error.clone()));
            }
        }
    }
}

/// What is remembered of a released stream.
struct Released {
    /// Our DATA bytes the Host had not credited yet (normal release).
    send_outstanding: u32,
    /// Response bytes the caller had not taken yet (normal release).
    recv_outstanding: u32,
    reset: bool,
}

struct Actor {
    transport: NoiseTransport,
    core: Arc<Core>,
    t: Timings,
    phase: Phase,
    streams: HashMap<u32, StreamState>,
    by_key: HashMap<u64, u32>,
    released: HashMap<u32, Released>,
    released_order: VecDeque<u32>,
    next_stream_id: u64,
    conn_send_window: u32,
    conn_recv_outstanding: u32,
    reassembly: usize,
    open_queue: VecDeque<QueuedOpen>,
    urgent: VecDeque<Frame>,
    schedule: VecDeque<u32>,
    visible: bool,
    last_recv: Instant,
    idle_since: Instant,
    next_ping: Instant,
    probe_deadline: Option<Instant>,
    /// Who waits to hear that the Host answered ([`Tunnel::answers`]).
    probed_by: Vec<oneshot::Sender<()>>,
    sent_since_rekey: u64,
    last_rekey: Instant,
    rekey_queued: bool,
    setup: Option<mpsc::UnboundedSender<Ctrl>>,
    bye: Option<String>,
    revoked: Option<String>,
    closed: bool,
    closed_tx: watch::Sender<Option<CloseReason>>,
    relays_tx: watch::Sender<Vec<RelayRoute>>,
    writer: mpsc::Sender<WriterMsg>,
}

impl Actor {
    async fn run(
        mut self,
        mut reader: SplitStream<Socket>,
        mut cmds: mpsc::UnboundedReceiver<Cmd>,
        mut writer_failed: oneshot::Receiver<()>,
    ) {
        let writer = self.writer.clone();
        while !self.closed {
            let deadline = self.next_deadline();
            let want_write = self.has_outgoing();
            tokio::select! {
                _ = &mut writer_failed => {
                    self.teardown(CloseReason::Network { code: Some(close::TIMEOUT) }, None, false);
                }
                message = reader.next() => self.on_message(message),
                cmd = cmds.recv() => match cmd {
                    Some(cmd) => self.on_cmd(cmd),
                    None => self.teardown(CloseReason::Local, Some(NORMAL_CLOSURE), true),
                },
                permit = writer.reserve(), if want_write => match permit {
                    Ok(permit) => {
                        self.write_one(permit);
                        while !self.closed && self.has_outgoing() {
                            match writer.try_reserve() {
                                Ok(permit) => self.write_one(permit),
                                Err(_) => break,
                            }
                        }
                    }
                    Err(_) => self.teardown(CloseReason::Network { code: None }, None, false),
                },
                _ = tokio::time::sleep_until(deadline) => self.on_timer(),
            }
            if !self.closed {
                self.start_queued_opens();
                self.service_sends();
            }
        }
    }

    // ── Writing ──

    fn has_outgoing(&self) -> bool {
        !self.urgent.is_empty() || !self.schedule.is_empty()
    }

    fn write_one(&mut self, permit: mpsc::Permit<'_, WriterMsg>) {
        let Some(frame) = self.next_frame() else {
            return;
        };
        let ciphertext = match self.transport.encrypt_frame(&frame) {
            Ok(ciphertext) => ciphertext,
            Err(error) => {
                self.teardown(
                    CloseReason::Protocol {
                        detail: format!("encryption failed: {error}"),
                    },
                    Some(close::PROTOCOL),
                    false,
                );
                return;
            }
        };
        let len = ciphertext.len() as u64;
        permit.send(WriterMsg::Data(ciphertext));
        if frame.op == Op::Rekey {
            // Right behind the REKEY frame: nothing can slip in between
            // under the old key (§10.5).
            self.transport.rekey_outgoing();
            self.sent_since_rekey = 0;
            self.last_rekey = Instant::now();
            self.rekey_queued = false;
            tracing::debug!(target: "codeg_lib::relay_client::tunnel", "rekeyed the sending direction");
        } else {
            self.sent_since_rekey += len;
            if !self.rekey_queued
                && (self.sent_since_rekey >= self.t.rekey_after_bytes
                    || self.last_rekey.elapsed() >= self.t.rekey_after)
            {
                self.rekey_queued = true;
                self.urgent.push_front(Frame::rekey());
            }
        }
    }

    /// CTRL/CREDIT/PING/PONG/REKEY/RESET first, then streams round-robin.
    fn next_frame(&mut self) -> Option<Frame> {
        if let Some(frame) = self.urgent.pop_front() {
            return Some(frame);
        }
        while let Some(id) = self.schedule.pop_front() {
            let Some(st) = self.streams.get_mut(&id) else {
                continue;
            };
            let Some(frame) = st.out.pop_front() else {
                st.scheduled = false;
                continue;
            };
            if st.out.is_empty() {
                st.scheduled = false;
            } else {
                self.schedule.push_back(id);
            }
            self.on_dequeued(id, &frame);
            return Some(frame);
        }
        None
    }

    fn on_dequeued(&mut self, id: u32, frame: &Frame) {
        let ws_close_timeout = self.t.ws_close_timeout;
        let Some(st) = self.streams.get_mut(&id) else {
            return;
        };
        if matches!(frame.op, Op::HttpOpen | Op::WsOpen) {
            st.open_sent = true;
        }
        let mut release = false;
        match &mut st.kind {
            Kind::Http(http) => {
                if frame.flags.is_fin() && matches!(frame.op, Op::HttpOpen | Op::Data) {
                    http.fin_sent = true;
                    release = http.recv == Recv::Done;
                }
            }
            Kind::Ws(ws) => {
                if frame.op == Op::WsClose {
                    ws.close_sent = true;
                    if ws.close_received {
                        release = true;
                    } else {
                        ws.close_deadline = Some(Instant::now() + ws_close_timeout);
                    }
                }
            }
        }
        if release {
            self.release(id, false);
        }
    }

    fn enqueue(&mut self, id: u32, frame: Frame) {
        if let Some(st) = self.streams.get_mut(&id) {
            st.out.push_back(frame);
            if !st.scheduled {
                st.scheduled = true;
                self.schedule.push_back(id);
            }
        }
    }

    // ── Streams ──

    fn alloc_stream_id(&mut self) -> Option<u32> {
        let id = u32::try_from(self.next_stream_id).ok()?;
        self.next_stream_id += 2;
        Some(id)
    }

    fn new_stream(&mut self, id: u32, key: u64, kind: Kind) {
        self.streams.insert(
            id,
            StreamState {
                id,
                key,
                send_window: STREAM_WINDOW,
                out: VecDeque::new(),
                scheduled: false,
                open_sent: false,
                recv_outstanding: 0,
                pending: VecDeque::new(),
                blocked_since: None,
                kind,
            },
        );
        self.by_key.insert(key, id);
    }

    fn open_or_queue(&mut self, open: QueuedOpen) {
        if self.phase != Phase::Ready {
            open.fail(Error::TunnelClosed("the tunnel is not ready".into()));
            return;
        }
        if self.open_queue.is_empty() && self.streams.len() < self.t.max_streams {
            self.start_open(open);
        } else {
            self.open_queue.push_back(open);
        }
    }

    fn start_queued_opens(&mut self) {
        while self.phase == Phase::Ready && self.streams.len() < self.t.max_streams {
            let Some(open) = self.open_queue.pop_front() else {
                return;
            };
            self.start_open(open);
        }
    }

    fn start_open(&mut self, open: QueuedOpen) {
        let Some(id) = self.alloc_stream_id() else {
            open.fail(Error::TunnelClosed("stream ids exhausted".into()));
            return;
        };
        match open {
            QueuedOpen::Http(open) => {
                let flags = if open.fin { Flags::FIN } else { Flags::NONE };
                self.new_stream(
                    id,
                    open.key,
                    Kind::Http(HttpState {
                        fin_queued: open.fin,
                        fin_sent: false,
                        recv: Recv::Head,
                        head: Some(open.head),
                        body: open.body,
                        _stop: open.stop,
                    }),
                );
                self.enqueue(id, Frame::new(Op::HttpOpen, flags, id, open.payload));
                if let Some(started) = open.started {
                    let _ = started.send(());
                }
            }
            QueuedOpen::Ws(open) => {
                self.new_stream(
                    id,
                    open.key,
                    Kind::Ws(WsState {
                        phase: WsPhase::Opening,
                        close_sent: false,
                        close_received: false,
                        partial: Vec::new(),
                        partial_size: 0,
                        partial_binary: false,
                        close_deadline: None,
                        reply: Some(open.reply),
                        events: Some(open.events),
                    }),
                );
                self.enqueue(id, Frame::new(Op::WsOpen, Flags::NONE, id, open.payload));
            }
        }
    }

    /// Ends a stream's life on this side. With `reset`, its accounting is
    /// settled at once (§10.2). Returns it for the caller to notify.
    fn release(&mut self, id: u32, reset: bool) -> Option<StreamState> {
        let mut st = self.streams.remove(&id)?;
        self.by_key.remove(&st.key);
        st.out.clear();
        st.fail_pending(&Error::StreamClosed("the stream ended".into()));
        if let Kind::Ws(ws) = &mut st.kind {
            self.reassembly -= ws.partial_size;
            ws.partial.clear();
            ws.partial_size = 0;
            ws.close_deadline = None;
        }
        let send_outstanding = STREAM_WINDOW - st.send_window;
        if reset {
            self.conn_send_window = CONN_WINDOW.min(self.conn_send_window + send_outstanding);
            self.conn_recv_outstanding -= st.recv_outstanding;
            st.recv_outstanding = 0;
            self.remember(
                id,
                Released {
                    send_outstanding: 0,
                    recv_outstanding: 0,
                    reset: true,
                },
            );
        } else if send_outstanding > 0 || st.recv_outstanding > 0 {
            self.remember(
                id,
                Released {
                    send_outstanding,
                    recv_outstanding: st.recv_outstanding,
                    reset: false,
                },
            );
        }
        Some(st)
    }

    fn remember(&mut self, id: u32, info: Released) {
        self.released.insert(id, info);
        self.released_order.push_back(id);
        while self.released_order.len() > MAX_RELEASED {
            if let Some(oldest) = self.released_order.pop_front() {
                if !self.released_order.contains(&oldest) {
                    self.released.remove(&oldest);
                }
            }
        }
    }

    /// Abandons a stream from this side (RESET once the Host knows it).
    fn reset_stream(&mut self, id: u32) -> Option<StreamState> {
        let announce = self.streams.get(&id)?.open_sent;
        let st = self.release(id, true);
        if announce {
            self.urgent.push_back(Frame::reset(id));
        }
        st
    }

    /// Moves queued sends into DATA frames as far as the windows allow.
    fn service_sends(&mut self) {
        let mut ids: Vec<u32> = self
            .streams
            .values()
            .filter(|st| !st.pending.is_empty())
            .map(|st| st.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        ids.sort_unstable();
        let now = Instant::now();
        for id in ids {
            let mut conn = self.conn_send_window;
            let mut newly_scheduled = false;
            let Some(st) = self.streams.get_mut(&id) else {
                continue;
            };
            while let Some(pending) = st.pending.front_mut() {
                match &pending.item {
                    SendItem::WsClose { code, reason } => {
                        let close = WsClose {
                            code: *code,
                            reason: reason.clone(),
                        };
                        if let Ok(frame) = Frame::json(Op::WsClose, Flags::NONE, id, &close) {
                            st.out.push_back(frame);
                        }
                        if let Some(ack) = pending.ack.take() {
                            let _ = ack.send(Ok(()));
                        }
                        st.pending.pop_front();
                    }
                    SendItem::Data { bytes, binary, fin } => {
                        let remaining = bytes.len() - pending.offset;
                        let n = remaining.min(DATA_SLICE);
                        let n32 = n as u32;
                        if n > 0 && (st.send_window < n32 || conn < n32) {
                            st.blocked_since.get_or_insert(now);
                            break;
                        }
                        st.send_window -= n32;
                        conn -= n32;
                        st.blocked_since = None;
                        let last = pending.offset + n >= bytes.len();
                        let mut flags = if *binary { Flags::BINARY } else { Flags::NONE };
                        if last && *fin {
                            flags = flags | Flags::FIN;
                        }
                        let chunk = bytes.slice(pending.offset..pending.offset + n);
                        st.out.push_back(Frame::data(id, flags, chunk.to_vec()));
                        pending.offset += n;
                        if last {
                            if *fin {
                                if let Kind::Http(http) = &mut st.kind {
                                    http.fin_queued = true;
                                }
                            }
                            if let Some(ack) = pending.ack.take() {
                                let _ = ack.send(Ok(()));
                            }
                            st.pending.pop_front();
                        }
                    }
                }
            }
            if st.pending.is_empty() {
                st.blocked_since = None;
            }
            if !st.out.is_empty() && !st.scheduled {
                st.scheduled = true;
                newly_scheduled = true;
            }
            self.conn_send_window = conn;
            if newly_scheduled {
                self.schedule.push_back(id);
            }
        }
    }

    // ── Flow control, receiving side ──

    fn account_recv(&mut self, id: u32, n: u32) -> Result<(), Violation> {
        let Some(st) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        if st.recv_outstanding + n > STREAM_WINDOW || self.conn_recv_outstanding + n > CONN_WINDOW {
            return Err(violation("DATA beyond the flow-control window"));
        }
        st.recv_outstanding += n;
        self.conn_recv_outstanding += n;
        Ok(())
    }

    /// `n` bytes of DATA on stream `id` were consumed.
    fn credit(&mut self, id: u32, n: u32) {
        if n == 0 {
            return;
        }
        if let Some(st) = self.streams.get_mut(&id) {
            let n = n.min(st.recv_outstanding);
            if n == 0 {
                return;
            }
            st.recv_outstanding -= n;
            self.conn_recv_outstanding -= n;
            self.urgent.push_back(Frame::credit(id, n));
            return;
        }
        // Released normally while the caller still held chunks.
        if let Some(released) = self.released.get_mut(&id) {
            if released.reset {
                return;
            }
            let n = n.min(released.recv_outstanding);
            if n == 0 {
                return;
            }
            released.recv_outstanding -= n;
            self.conn_recv_outstanding -= n;
            if released.recv_outstanding == 0 && released.send_outstanding == 0 {
                self.released.remove(&id);
            }
            self.urgent.push_back(Frame::credit(id, n));
        }
    }

    fn apply_credit(&mut self, id: u32, n: u32) -> Result<(), Violation> {
        let Some(st) = self.streams.get_mut(&id) else {
            return Ok(());
        };
        if st.send_window as u64 + n as u64 > STREAM_WINDOW as u64 {
            return Err(violation("CREDIT beyond the stream window"));
        }
        if self.conn_send_window as u64 + n as u64 > CONN_WINDOW as u64 {
            return Err(violation("CREDIT beyond the connection window"));
        }
        st.send_window += n;
        self.conn_send_window += n;
        Ok(())
    }

    // ── Reading ──

    fn on_message(
        &mut self,
        message: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
    ) {
        match message {
            Some(Ok(Message::Binary(bytes))) => self.on_wire(&bytes),
            Some(Ok(Message::Text(_))) => self.fail(violation("text frame on the tunnel")),
            Some(Ok(Message::Close(frame))) => self.on_link_closed(Some(close_code(frame))),
            Some(Ok(_)) => {}
            Some(Err(error)) => {
                tracing::debug!(target: "codeg_lib::relay_client::tunnel", %error, "tunnel socket failed");
                self.on_link_closed(None);
            }
            None => self.on_link_closed(None),
        }
    }

    fn on_wire(&mut self, bytes: &[u8]) {
        self.last_recv = Instant::now();
        // Any frame answers a probe: the link is alive.
        self.probe_deadline = None;
        let frame = match self.transport.decrypt_frame(bytes) {
            Ok(frame) => frame,
            Err(error) => return self.fail(violation(format!("bad tunnel message: {error}"))),
        };
        // Before the next message is decrypted (§10.5).
        if frame.op == Op::Rekey {
            self.transport.rekey_incoming();
        }
        for heard in self.probed_by.drain(..) {
            let _ = heard.send(());
        }
        if let Err(v) = self.handle_frame(frame) {
            self.fail(v);
        }
    }

    fn handle_frame(&mut self, f: Frame) -> Result<(), Violation> {
        match f.op {
            Op::Ping => {
                let data = f.ping_data().map_err(|e| violation(e.to_string()))?;
                self.urgent.push_back(Frame::pong(data));
                return Ok(());
            }
            Op::Pong | Op::Rekey => return Ok(()),
            Op::Ctrl => {
                let msg = f.parse_ctrl().map_err(|e| violation(e.to_string()))?;
                return self.handle_ctrl(msg);
            }
            Op::HttpOpen | Op::WsOpen => return Err(violation("only the Device opens streams")),
            _ => {}
        }
        let id = f.stream;
        let Some(st) = self.streams.get(&id) else {
            return self.handle_stray(f);
        };
        let is_http = matches!(st.kind, Kind::Http(_));
        match f.op {
            Op::Credit => {
                let n = f.credit_amount().map_err(|e| violation(e.to_string()))?;
                self.apply_credit(id, n)
            }
            Op::Reset => {
                if let Some(st) = self.release(id, true) {
                    notify_reset(st);
                }
                Ok(())
            }
            _ if is_http => self.handle_http_frame(id, f),
            _ => self.handle_ws_frame(id, f),
        }
    }

    /// A frame for a stream that is no longer (or never was) open.
    fn handle_stray(&mut self, f: Frame) -> Result<(), Violation> {
        let past = f.stream % 2 == 1 && (f.stream as u64) < self.next_stream_id;
        if !past {
            return Err(violation("frame on an unknown stream"));
        }
        match f.op {
            Op::Credit => {
                let amount = f.credit_amount().map_err(|e| violation(e.to_string()))?;
                if let Some(released) = self.released.get_mut(&f.stream) {
                    // Racing the release: restores the connection window up
                    // to what the stream still had outstanding.
                    if !released.reset {
                        let n = amount.min(released.send_outstanding);
                        released.send_outstanding -= n;
                        self.conn_send_window = CONN_WINDOW.min(self.conn_send_window + n);
                        if released.send_outstanding == 0 && released.recv_outstanding == 0 {
                            self.released.remove(&f.stream);
                        }
                    }
                }
                return Ok(());
            }
            Op::Reset => return Ok(()),
            _ => {}
        }
        let reset = self
            .released
            .get(&f.stream)
            .is_some_and(|released| released.reset);
        if !reset {
            return Err(violation("frame on a released stream"));
        }
        // In flight when the stream was reset: credit DATA (the Host
        // ignores it) and drop it.
        if f.op == Op::Data && !f.payload.is_empty() {
            self.urgent
                .push_back(Frame::credit(f.stream, f.payload.len() as u32));
        }
        Ok(())
    }

    fn handle_http_frame(&mut self, id: u32, f: Frame) -> Result<(), Violation> {
        let fin = f.flags.is_fin();
        match f.op {
            Op::RespOpen => {
                let resp: RespOpen = f.parse_json().map_err(|e| violation(e.to_string()))?;
                let Some(StreamState {
                    kind: Kind::Http(http),
                    ..
                }) = self.streams.get_mut(&id)
                else {
                    return Ok(());
                };
                if http.recv != Recv::Head {
                    return Err(violation("second RESP_OPEN"));
                }
                http.recv = if fin { Recv::Done } else { Recv::Body };
                if let Some(head) = http.head.take() {
                    let _ = head.send(Ok(HttpHead {
                        stream: id,
                        status: resp.status,
                        headers: resp.headers,
                        fin,
                    }));
                }
                if fin {
                    self.after_response(id);
                }
                Ok(())
            }
            Op::Data => {
                {
                    let Some(StreamState {
                        kind: Kind::Http(http),
                        ..
                    }) = self.streams.get(&id)
                    else {
                        return Ok(());
                    };
                    if http.recv != Recv::Body {
                        return Err(violation("DATA outside a response body"));
                    }
                }
                let n = f.payload.len() as u32;
                self.account_recv(id, n)?;
                let mut consumed = false;
                if let Some(StreamState {
                    kind: Kind::Http(http),
                    ..
                }) = self.streams.get_mut(&id)
                {
                    if fin {
                        http.recv = Recv::Done;
                    }
                    // A body nobody reads any more counts as consumed.
                    consumed = http
                        .body
                        .send(BodyEvent::Data(Bytes::from(f.payload)))
                        .is_err();
                    if fin {
                        let _ = http.body.send(BodyEvent::End);
                    }
                }
                if consumed {
                    self.credit(id, n);
                }
                if fin {
                    self.after_response(id);
                }
                Ok(())
            }
            _ => Err(violation("WebSocket frame on an HTTP stream")),
        }
    }

    /// The response is complete; the request side decides about release.
    fn after_response(&mut self, id: u32) {
        let Some(StreamState {
            kind: Kind::Http(http),
            ..
        }) = self.streams.get(&id)
        else {
            return;
        };
        if http.fin_sent {
            self.release(id, false);
        } else if !http.fin_queued {
            // A response that ends before its request: stop sending the rest.
            self.reset_stream(id);
        }
    }

    fn handle_ws_frame(&mut self, id: u32, f: Frame) -> Result<(), Violation> {
        let Some(StreamState {
            kind: Kind::Ws(ws), ..
        }) = self.streams.get_mut(&id)
        else {
            return Ok(());
        };
        match f.op {
            Op::WsAccept => {
                if ws.phase != WsPhase::Opening {
                    return Err(violation("unexpected WS_ACCEPT"));
                }
                let accept: WsAccept = f.parse_json().map_err(|e| violation(e.to_string()))?;
                ws.phase = WsPhase::Open;
                if let Some(reply) = ws.reply.take() {
                    let _ = reply.send(Ok(accept.protocol));
                }
                Ok(())
            }
            Op::WsReject => {
                if ws.phase != WsPhase::Opening {
                    return Err(violation("unexpected WS_REJECT"));
                }
                let reject: WsReject = f.parse_json().map_err(|e| violation(e.to_string()))?;
                ws.phase = WsPhase::Done;
                if let Some(reply) = ws.reply.take() {
                    let _ = reply.send(Err(Error::WsRejected {
                        status: reject.status,
                    }));
                }
                self.release(id, false);
                Ok(())
            }
            Op::Data => self.handle_ws_data(id, f),
            Op::WsClose => {
                if ws.phase == WsPhase::Opening || ws.close_received {
                    return Err(violation("unexpected WS_CLOSE"));
                }
                let close: WsClose = f.parse_json().map_err(|e| violation(e.to_string()))?;
                ws.close_received = true;
                self.reassembly -= ws.partial_size;
                ws.partial.clear();
                ws.partial_size = 0;
                let echo = ws.phase == WsPhase::Open;
                ws.phase = WsPhase::Done;
                ws.close_deadline = None;
                if let Some(events) = ws.events.take() {
                    let _ = events.send(WsMessage::Close {
                        code: close.code,
                        reason: close.reason.clone(),
                    });
                }
                let close_sent = ws.close_sent;
                if echo {
                    // Closed by the Host: answer with the same code, after
                    // any message already queued.
                    if let Some(st) = self.streams.get_mut(&id) {
                        st.pending.push_back(Pending {
                            item: SendItem::WsClose {
                                code: close.code,
                                reason: truncate_reason(&close.reason),
                            },
                            offset: 0,
                            ack: None,
                        });
                    }
                } else if close_sent {
                    self.release(id, false);
                }
                Ok(())
            }
            _ => Err(violation("HTTP frame on a WebSocket stream")),
        }
    }

    fn handle_ws_data(&mut self, id: u32, f: Frame) -> Result<(), Violation> {
        let n = f.payload.len();
        let binary = f.flags.is_binary();
        let fin = f.flags.is_fin();
        {
            let Some(StreamState {
                kind: Kind::Ws(ws), ..
            }) = self.streams.get(&id)
            else {
                return Ok(());
            };
            if ws.phase == WsPhase::Opening || ws.close_received {
                return Err(violation("DATA on a WebSocket that is not open"));
            }
        }
        self.account_recv(id, n as u32)?;
        let reassembly = self.reassembly;
        let Some(StreamState {
            kind: Kind::Ws(ws), ..
        }) = self.streams.get_mut(&id)
        else {
            return Ok(());
        };
        if ws.partial_size == 0 && ws.partial.is_empty() {
            ws.partial_binary = binary;
        } else if ws.partial_binary != binary {
            return Err(violation("text and binary DATA in one message"));
        }
        if ws.partial_size + n > consts::MAX_WS_MESSAGE {
            return Err(Violation {
                code: close::OVER_LIMIT,
                detail: "WebSocket message too large".into(),
            });
        }
        if reassembly + n > consts::MAX_TUNNEL_REASSEMBLY {
            return Err(Violation {
                code: close::OVER_LIMIT,
                detail: "too much WebSocket data".into(),
            });
        }
        // An empty first frame still opens the message.
        ws.partial.push(Bytes::from(f.payload));
        ws.partial_size += n;
        let mut message = None;
        if fin {
            let parts = std::mem::take(&mut ws.partial);
            let size = ws.partial_size;
            ws.partial_size = 0;
            // Messages after our own close are not delivered (as a browser
            // WebSocket in the CLOSING state).
            if ws.phase == WsPhase::Open {
                let bytes = if parts.len() == 1 {
                    parts.into_iter().next().unwrap_or_default()
                } else {
                    let mut joined = Vec::with_capacity(size);
                    for part in parts {
                        joined.extend_from_slice(&part);
                    }
                    Bytes::from(joined)
                };
                message = Some(if binary {
                    WsMessage::Binary(bytes)
                } else {
                    WsMessage::Text(String::from_utf8_lossy(&bytes).into_owned())
                });
            }
            self.reassembly = reassembly + n - size;
            if let (Some(message), Some(events)) = (message, ws.events.as_ref()) {
                let _ = events.send(message);
            }
        } else {
            self.reassembly = reassembly + n;
        }
        // Credited on arrival: a message larger than the window must not
        // wait for its own end.
        self.credit(id, n as u32);
        Ok(())
    }

    // ── CTRL ──

    fn handle_ctrl(&mut self, msg: Ctrl) -> Result<(), Violation> {
        if let Ctrl::Bye { reason: why } = &msg {
            tracing::debug!(target: "codeg_lib::relay_client::tunnel", reason = %why, "the host said bye");
            if why == reason::REVOKED {
                self.revoked = Some(why.clone());
            }
            self.bye = Some(why.clone());
            return Ok(());
        }
        let allowed = match (self.phase, &msg) {
            (Phase::Ready, Ctrl::RelaysUpdate { relays }) => {
                let relays: Vec<RelayRoute> =
                    relays.iter().cloned().map(RelayRoute::from).collect();
                self.relays_tx.send_replace(relays);
                return Ok(());
            }
            (Phase::ResumeFirst, Ctrl::Ready { .. }) | (Phase::PairReady, Ctrl::Ready { .. }) => {
                if let Ctrl::Ready {
                    host_version,
                    build_id,
                    host_name,
                } = &msg
                {
                    self.become_ready(HostInfo {
                        host_version: host_version.clone(),
                        build_id: build_id.clone(),
                        host_name: host_name.clone(),
                    });
                }
                true
            }
            (Phase::ResumeFirst, Ctrl::AuthFail { reason }) => {
                self.revoked = Some(reason.clone());
                true
            }
            (Phase::PairPending, Ctrl::PairPending) => {
                self.phase = Phase::PairDecision;
                true
            }
            (Phase::PairPending | Phase::PairDecision, Ctrl::PairDenied { .. }) => true,
            (Phase::PairDecision, Ctrl::PairOk { relays, .. }) => {
                self.phase = Phase::PairReady;
                if !relays.is_empty() {
                    let relays: Vec<RelayRoute> =
                        relays.iter().cloned().map(RelayRoute::from).collect();
                    self.relays_tx.send_replace(relays);
                }
                true
            }
            _ => false,
        };
        if !allowed {
            return Err(violation(format!("unexpected CTRL {}", ctrl_name(&msg))));
        }
        if let Some(setup) = &self.setup {
            let _ = setup.send(msg);
        }
        if self.phase == Phase::Ready {
            self.setup = None;
        }
        Ok(())
    }

    fn become_ready(&mut self, info: HostInfo) {
        self.phase = Phase::Ready;
        if let Ok(mut current) = self.core.info.lock() {
            *current = info;
        }
        self.core.ready.store(true, Ordering::Release);
        // The Host skips push notifications for a device that is looking.
        self.send_presence();
    }

    fn send_presence(&mut self) {
        if let Ok(frame) = Frame::ctrl(&Ctrl::Presence {
            visible: self.visible,
        }) {
            self.urgent.push_back(frame);
        }
    }

    // ── Commands ──

    fn on_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::OpenHttp(open) => self.open_or_queue(QueuedOpen::Http(open)),
            Cmd::OpenWs(open) => self.open_or_queue(QueuedOpen::Ws(open)),
            Cmd::Send { key, item, ack } => self.on_send(key, item, ack),
            Cmd::Cancel { key, error } => self.on_cancel(key, error),
            Cmd::Credit { stream, n } => self.credit(stream, n),
            Cmd::BodyDropped { stream, discarded } => self.on_body_dropped(stream, discarded),
            Cmd::WsDropped { key } => self.on_ws_dropped(key),
            Cmd::Presence(visible) => self.on_presence(visible),
            Cmd::Probe(heard) => {
                if self.phase == Phase::Ready {
                    if self.probe_deadline.is_none() {
                        self.urgent.push_back(Frame::ping(rand::random()));
                        self.probe_deadline = Some(Instant::now() + self.t.probe_timeout);
                    }
                    self.probed_by.extend(heard);
                }
            }
            Cmd::Close => {
                let bye = self.phase == Phase::Ready;
                self.teardown(CloseReason::Local, Some(NORMAL_CLOSURE), bye);
            }
        }
    }

    fn on_send(
        &mut self,
        key: u64,
        item: SendItem,
        ack: Option<oneshot::Sender<Result<(), Error>>>,
    ) {
        let refuse = |ack: Option<oneshot::Sender<Result<(), Error>>>, why: &str| {
            if let Some(ack) = ack {
                let _ = ack.send(Err(Error::StreamClosed(why.to_string())));
            }
        };
        let Some(id) = self.by_key.get(&key).copied() else {
            return refuse(ack, "the stream ended");
        };
        let Some(st) = self.streams.get_mut(&id) else {
            return refuse(ack, "the stream ended");
        };
        if let Kind::Ws(ws) = &mut st.kind {
            match (&item, ws.phase) {
                (_, WsPhase::Open) => {
                    if matches!(item, SendItem::WsClose { .. }) {
                        ws.phase = WsPhase::Closing;
                    }
                }
                (SendItem::WsClose { .. }, WsPhase::Closing | WsPhase::Done) => {
                    // Already closing: idempotent.
                    if let Some(ack) = ack {
                        let _ = ack.send(Ok(()));
                    }
                    return;
                }
                _ => return refuse(ack, "the WebSocket is not open"),
            }
        }
        st.pending.push_back(Pending {
            item,
            offset: 0,
            ack,
        });
    }

    fn on_cancel(&mut self, key: u64, error: Option<Error>) {
        if let Some(index) = self.open_queue.iter().position(|open| open.key() == key) {
            if let Some(open) = self.open_queue.remove(index) {
                open.fail(error.unwrap_or_else(|| Error::StreamClosed("cancelled".into())));
            }
            return;
        }
        let Some(id) = self.by_key.get(&key).copied() else {
            return;
        };
        let ws_open = matches!(
            self.streams.get(&id).map(|st| &st.kind),
            Some(Kind::Ws(WsState {
                phase: WsPhase::Open,
                ..
            }))
        );
        if ws_open {
            // Accepted while the caller was giving up: close it properly.
            self.on_ws_dropped(key);
            return;
        }
        let error = error.unwrap_or_else(|| Error::StreamClosed("cancelled".into()));
        if let Some(st) = self.reset_stream(id) {
            fail_stream(st, &error);
        }
    }

    fn on_body_dropped(&mut self, id: u32, discarded: u32) {
        let complete = match self.streams.get(&id) {
            None => true,
            Some(StreamState {
                kind: Kind::Http(http),
                ..
            }) => http.recv == Recv::Done && http.fin_queued,
            Some(_) => return,
        };
        if complete {
            // The response is complete and its accounting stays normal:
            // credit what was never read (a no-op after a reset).
            self.credit(id, discarded);
        } else {
            self.reset_stream(id);
        }
    }

    fn on_ws_dropped(&mut self, key: u64) {
        let Some(id) = self.by_key.get(&key).copied() else {
            return;
        };
        let Some(st) = self.streams.get_mut(&id) else {
            return;
        };
        let Kind::Ws(ws) = &mut st.kind else {
            return;
        };
        ws.events = None;
        match ws.phase {
            WsPhase::Open => {
                ws.phase = WsPhase::Closing;
                st.pending.push_back(Pending {
                    item: SendItem::WsClose {
                        code: GOING_AWAY,
                        reason: String::new(),
                    },
                    offset: 0,
                    ack: None,
                });
            }
            WsPhase::Opening => {
                self.reset_stream(id);
            }
            WsPhase::Closing | WsPhase::Done => {}
        }
    }

    fn on_presence(&mut self, visible: bool) {
        if visible == self.visible {
            return;
        }
        self.visible = visible;
        let now = Instant::now();
        // A hidden app's timers are unreliable, so silence measured while
        // it was hidden says little: the new limit counts from now.
        self.idle_since = now;
        self.next_ping = now + self.ping_interval();
        if !visible {
            self.probe_deadline = None;
        }
        if self.phase == Phase::Ready {
            self.send_presence();
        }
    }

    // ── Timers ──

    fn ping_interval(&self) -> Duration {
        if self.visible {
            self.t.visible_ping
        } else {
            self.t.hidden_ping
        }
    }

    fn idle_limit(&self) -> Duration {
        if self.visible {
            self.t.visible_idle
        } else {
            self.t.hidden_idle
        }
    }

    fn idle_deadline(&self) -> Instant {
        self.last_recv.max(self.idle_since) + self.idle_limit()
    }

    fn next_deadline(&self) -> Instant {
        let mut deadline = self.next_ping.min(self.idle_deadline());
        if let Some(probe) = self.probe_deadline {
            deadline = deadline.min(probe);
        }
        for st in self.streams.values() {
            if let Some(blocked) = st.blocked_since {
                deadline = deadline.min(blocked + self.t.credit_stall);
            }
            if let Kind::Ws(WsState {
                close_deadline: Some(close),
                ..
            }) = &st.kind
            {
                deadline = deadline.min(*close);
            }
        }
        deadline
    }

    fn on_timer(&mut self) {
        let now = Instant::now();
        if now >= self.idle_deadline() {
            tracing::debug!(target: "codeg_lib::relay_client::tunnel", "the host stopped answering");
            return self.teardown(CloseReason::Idle, Some(close::TIMEOUT), false);
        }
        if self.probe_deadline.is_some_and(|probe| now >= probe) {
            tracing::debug!(target: "codeg_lib::relay_client::tunnel", "the host did not answer a probe");
            return self.teardown(CloseReason::Idle, Some(close::TIMEOUT), false);
        }
        let stalled = self.streams.values().any(|st| {
            st.blocked_since
                .is_some_and(|blocked| now >= blocked + self.t.credit_stall)
        });
        if stalled {
            tracing::debug!(target: "codeg_lib::relay_client::tunnel", "a flow-control window stalled");
            return self.teardown(
                CloseReason::Network {
                    code: Some(close::TIMEOUT),
                },
                Some(close::TIMEOUT),
                false,
            );
        }
        if now >= self.next_ping {
            self.urgent.push_back(Frame::ping(rand::random()));
            self.next_ping = now + self.ping_interval();
        }
        let expired: Vec<u32> = self
            .streams
            .values()
            .filter(|st| {
                matches!(&st.kind, Kind::Ws(WsState { close_deadline: Some(close), .. }) if now >= *close)
            })
            .map(|st| st.id)
            .collect();
        for id in expired {
            // The Host never answered our WS_CLOSE.
            self.reset_stream(id);
        }
    }

    // ── Ending ──

    fn on_link_closed(&mut self, code: Option<u16>) {
        let reason = if let Some(why) = self.revoked.clone() {
            CloseReason::Revoked { reason: why }
        } else if let Some(why) = self.bye.clone() {
            CloseReason::Bye { reason: why }
        } else if code == Some(close::PROTOCOL) {
            CloseReason::Protocol {
                detail: "closed by the peer with 4400".into(),
            }
        } else {
            CloseReason::Network {
                code: code.filter(|code| *code != ABNORMAL),
            }
        };
        tracing::debug!(target: "codeg_lib::relay_client::tunnel", ?code, "the tunnel connection closed");
        self.teardown(reason, None, false);
    }

    fn fail(&mut self, v: Violation) {
        tracing::debug!(target: "codeg_lib::relay_client::tunnel", detail = %v.detail, code = v.code, "closing the tunnel");
        let reason = if v.code == close::PROTOCOL {
            CloseReason::Protocol { detail: v.detail }
        } else {
            CloseReason::Network { code: Some(v.code) }
        };
        self.teardown(reason, Some(v.code), false);
    }

    /// Ends everything once: open requests fail, WebSockets end, the socket
    /// closes with `close` (after `bye{shutdown}` when `bye`).
    fn teardown(&mut self, reason: CloseReason, close: Option<u16>, bye: bool) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.core.ready.store(false, Ordering::Release);
        let error = reason.to_error();
        self.probed_by.clear();
        self.urgent.clear();
        self.schedule.clear();
        for (_, st) in self.streams.drain() {
            fail_stream(st, &error);
        }
        self.by_key.clear();
        for open in self.open_queue.drain(..) {
            open.fail(error.clone());
        }
        self.setup = None;
        if let Some(code) = close {
            let mut messages = Vec::new();
            if bye {
                let frame = Frame::ctrl(&Ctrl::Bye {
                    reason: reason::SHUTDOWN.to_string(),
                });
                if let Ok(ciphertext) = frame
                    .map_err(|_| ())
                    .and_then(|frame| self.transport.encrypt_frame(&frame).map_err(|_| ()))
                {
                    messages.push(WriterMsg::Data(ciphertext));
                }
            }
            messages.push(WriterMsg::Close(code, String::new()));
            let writer = self.writer.clone();
            tokio::spawn(async move {
                for message in messages {
                    if writer.send(message).await.is_err() {
                        return;
                    }
                }
            });
        }
        self.closed_tx.send_replace(Some(reason));
    }
}

fn ctrl_name(msg: &Ctrl) -> &'static str {
    match msg {
        Ctrl::Ready { .. } => "ready",
        Ctrl::PairPending => "pair.pending",
        Ctrl::PairOk { .. } => "pair.ok",
        Ctrl::PairDenied { .. } => "pair.denied",
        Ctrl::AuthFail { .. } => "auth.fail",
        Ctrl::RelaysUpdate { .. } => "relays.update",
        Ctrl::Bye { .. } => "bye",
        Ctrl::Presence { .. } => "presence",
    }
}

/// The Host reset the stream.
fn notify_reset(st: StreamState) {
    fail_stream(st, &Error::StreamClosed("the host reset the stream".into()));
}

/// Tells whoever waits on a stream that it ended with `error`. WebSockets
/// just end (no close message).
fn fail_stream(mut st: StreamState, error: &Error) {
    st.fail_pending(error);
    match st.kind {
        Kind::Http(mut http) => match http.head.take() {
            Some(head) => {
                let _ = head.send(Err(error.clone()));
            }
            None => {
                if http.recv != Recv::Done {
                    let _ = http.body.send(BodyEvent::Error(error.clone()));
                }
            }
        },
        Kind::Ws(mut ws) => {
            if let Some(reply) = ws.reply.take() {
                let _ = reply.send(Err(error.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_reasons_are_truncated_on_a_char_boundary() {
        assert_eq!(truncate_reason("bye"), "bye");
        let long = "é".repeat(100);
        let cut = truncate_reason(&long);
        assert!(cut.len() <= MAX_CLOSE_REASON);
        assert_eq!(cut.len(), 122);
    }

    #[test]
    fn question_marks_are_stripped() {
        assert_eq!(strip_question_mark("?a=1".into()), "a=1");
        assert_eq!(strip_question_mark("a=1".into()), "a=1");
    }
}
