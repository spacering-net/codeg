//! The tunnel inside one Device connection (`docs/relay-protocol.md` §10,
//! §11): tunnel frames in Noise transport messages, streams with flow
//! control, and the bridge that turns the Device's HTTP and WebSocket streams
//! into requests to the app router.
//!
//! Two tasks own the socket. The reader decrypts, decodes and dispatches
//! every message; the writer picks the next frame (connection-level frames
//! first, then `DATA` as the windows allow), encrypts and sends it, and
//! sends `PING` and `REKEY` on its own schedule. Every stream runs as a task
//! of its own that hands frames to the writer through the shared state.
//!
//! The router a tunnel serves is the relay router
//! (`web::runtime::build_relay_router`), authenticated by an in-process
//! token. [`Tunnel::set_ready`] takes that same token: the bridge puts it in
//! the `Authorization: Bearer` header of every request and WebSocket upgrade
//! it makes, after dropping whatever the Device sent. It also takes the
//! paired device's id, which every request carries as the
//! [`RelayDeviceId`] extension: request extensions never cross the tunnel,
//! so a Device cannot claim another device's id.

mod http;
mod state;
mod ws;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use ::http::HeaderValue;
use codeg_relay_proto::{
    close, encode_frame, Ctrl, Flags, Frame, HttpOpen, NoiseError, NoiseTransport, Op, WsClose,
    WsOpen, ALLOWED_WS_PATHS, CREDIT_STALL_SECS, MAX_TUNNEL_REASSEMBLY, MAX_WS_MESSAGE,
    REKEY_AFTER_BYTES, REKEY_AFTER_SECS, TUNNEL_IDLE_TIMEOUT_SECS, TUNNEL_PING_INTERVAL_SECS,
};
use futures::{Sink, SinkExt, Stream, StreamExt};
use tokio::sync::{mpsc, watch, Notify, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_util::sync::CancellationToken;

use self::state::{CloseInfo, Consumed, Fail, HttpIn, Pick, SharedBudget, State, StreamKind};

/// Payload of one `DATA` frame the Host sends (60 KiB, like the Shell's
/// upload slices; well under `MAX_FRAME_PAYLOAD`).
const DATA_CHUNK: usize = 61_440;
/// How long the last CTRL frames and the close frame may take to go out.
const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a closed tunnel's socket stays open for the other side to answer
/// the close frame ([`linger`]).
const CLOSE_LINGER: Duration = Duration::from_secs(5);
/// The longest close reason a WebSocket close frame carries.
const MAX_CLOSE_REASON: usize = 123;
/// Close code when a tunnel task ended without saying why.
const INTERNAL_ERROR: u16 = 1011;
/// Close code recorded when the socket ended without a close frame.
const ABNORMAL: u16 = 1006;
/// Streams a Device may have open at once in one tunnel. Each holds up to a
/// stream window of response data queued on the Host, so this bounds what a
/// tunnel buffers; a stream opened beyond it is refused, not the tunnel.
const MAX_STREAMS: usize = 128;

/// The paired device a tunnel request came from (`relay_device.id`). The
/// bridge inserts it into every request it hands the app router; handlers
/// that serve only relay devices read `Option<Extension<RelayDeviceId>>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayDeviceId(pub i32);

/// Who the tunnel is for, used in logs.
#[derive(Debug, Clone)]
pub struct TunnelOptions {
    pub conn_id: String,
    pub device_label: String,
}

/// How a tunnel ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelClosed {
    /// The WebSocket close code: the one the Host sent, or the Device's
    /// (1006 when the socket just ended).
    pub code: u16,
    pub reason: String,
    /// The Device or the relay ended it, rather than this Host.
    pub remote: bool,
}

/// Timing and limits; tests shrink them.
#[derive(Debug, Clone)]
struct TunnelConfig {
    ping_interval: Duration,
    idle_timeout: Duration,
    credit_stall: Duration,
    /// How long one socket write may take before the tunnel is given up.
    write_timeout: Duration,
    rekey_after_bytes: u64,
    rekey_after: Duration,
    max_ws_message: usize,
    max_reassembly: usize,
    /// What every tunnel's reassembly is also taken from.
    shared_reassembly: Arc<SharedBudget>,
    max_streams: usize,
}

impl Default for TunnelConfig {
    fn default() -> Self {
        TunnelConfig {
            ping_interval: Duration::from_secs(TUNNEL_PING_INTERVAL_SECS),
            idle_timeout: Duration::from_secs(TUNNEL_IDLE_TIMEOUT_SECS),
            credit_stall: Duration::from_secs(CREDIT_STALL_SECS),
            // A socket that takes nothing for as long as a credit stall
            // lasts is just as stuck.
            write_timeout: Duration::from_secs(CREDIT_STALL_SECS),
            rekey_after_bytes: REKEY_AFTER_BYTES,
            rekey_after: Duration::from_secs(REKEY_AFTER_SECS),
            max_ws_message: MAX_WS_MESSAGE,
            max_reassembly: MAX_TUNNEL_REASSEMBLY,
            shared_reassembly: SharedBudget::process(),
            max_streams: MAX_STREAMS,
        }
    }
}

/// What `set_ready` enables: the router, the header that authenticates
/// every request to it, and the device every request is from.
struct ReadyApp {
    router: axum::Router,
    bearer: HeaderValue,
    device: RelayDeviceId,
}

struct Inner {
    opts: TunnelOptions,
    config: TunnelConfig,
    state: Mutex<State>,
    transport: Mutex<NoiseTransport>,
    /// Wakes the writer when there may be something to send.
    wake: Notify,
    /// Cancelled when the tunnel starts closing; every stream's token is a
    /// child of it.
    cancel: CancellationToken,
    /// CTRL from the Device; dropped when the tunnel ends.
    ctrl_tx: Mutex<Option<mpsc::UnboundedSender<Ctrl>>>,
    app: OnceLock<ReadyApp>,
    /// The last `presence{visible}` the Device sent after ready.
    visible: AtomicBool,
    /// The Device sent a frame that decrypted (see [`Tunnel::proven`]).
    proven: watch::Sender<bool>,
    closed_tx: watch::Sender<Option<TunnelClosed>>,
}

/// One Device's tunnel. Dropping it closes the tunnel (1001).
pub struct Tunnel {
    inner: Arc<Inner>,
}

impl Tunnel {
    /// Starts the loops over a socket whose Noise handshake is done. Before
    /// [`Tunnel::set_ready`] only the transport frames (PING, PONG, CREDIT,
    /// REKEY) and CTRL are handled; any `HTTP_OPEN`/`WS_OPEN` closes the
    /// tunnel with 4400. The receiver yields the CTRL messages the Device
    /// sends (`bye`, and `presence` after ready) and ends with the tunnel.
    /// Needs a Tokio runtime.
    pub fn spawn<S>(
        socket: S,
        transport: NoiseTransport,
        opts: TunnelOptions,
    ) -> (Tunnel, mpsc::UnboundedReceiver<Ctrl>)
    where
        S: Stream<Item = Result<Message, WsError>>
            + Sink<Message, Error = WsError>
            + Send
            + Unpin
            + 'static,
    {
        spawn_with_config(socket, transport, opts, TunnelConfig::default())
    }

    pub fn conn_id(&self) -> &str {
        &self.inner.opts.conn_id
    }

    /// Queues a CTRL message ahead of all DATA. Ignored once closing.
    pub fn send_ctrl(&self, msg: Ctrl) {
        match Frame::ctrl(&msg) {
            Ok(frame) => self.inner.with_state(|state| state.push_priority(frame)),
            Err(err) => tracing::warn!("[RELAY] cannot encode a CTRL message: {err}"),
        }
    }

    /// Enables streams: from now on `HTTP_OPEN` and `WS_OPEN` go to `app`,
    /// each request carrying `Authorization: Bearer <internal_token>` — pass
    /// the token `app` was built with (`build_relay_router`) — and the
    /// extension `RelayDeviceId(device_id)`. Also lets `presence` in. Call
    /// it before sending `ready`. Only the first call counts. Non-blocking.
    pub fn set_ready(&self, app: axum::Router, internal_token: String, device_id: i32) {
        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {internal_token}")).unwrap_or_else(|_| {
                // Such a token can never authenticate; every request then
                // gets the router's 401 rather than reaching a handler.
                tracing::error!("[RELAY] the internal token is not a valid header value");
                HeaderValue::from_static("Bearer")
            });
        bearer.set_sensitive(true);
        if self
            .inner
            .app
            .set(ReadyApp {
                router: app,
                bearer,
                device: RelayDeviceId(device_id),
            })
            .is_err()
        {
            tracing::debug!(
                "[RELAY] tunnel {} was already ready",
                self.inner.opts.conn_id
            );
        }
    }

    /// Whether the Device's page is visible: the last `presence{visible}` it
    /// sent after ready; `false` before.
    pub fn visible(&self) -> bool {
        self.inner.visible.load(Ordering::SeqCst)
    }

    /// Whether the Device has sent a frame that decrypted under this
    /// session's keys. Only a Device that holds its static key and took part
    /// in this handshake can: a replayed msg1 gets a msg2 its sender cannot
    /// read, so it never gets this far.
    pub fn proven(&self) -> bool {
        *self.inner.proven.borrow()
    }

    /// Resolves `true` once the tunnel is [`Tunnel::proven`], `false` if it
    /// ended before.
    pub async fn wait_proven(&self) -> bool {
        let mut proven = self.inner.proven.subscribe();
        let mut closed = self.inner.closed_tx.subscribe();
        tokio::select! {
            result = proven.wait_for(|proven| *proven) => result.is_ok(),
            _ = closed.wait_for(Option::is_some) => self.proven(),
        }
    }

    /// Closes the tunnel with `code`. When `reason` is one of the Host's
    /// `bye` reasons (`revoked`, `update_host`, `update_shell`), CTRL
    /// `bye{reason}` goes out first, after any CTRL already queued (so
    /// `send_ctrl(auth.fail)` then `close(4403, …)` delivers both). A Host
    /// shutting down just closes: the Device reconnects as after any drop.
    pub fn close(&self, code: u16, reason: &str) {
        use codeg_relay_proto::reason::{REVOKED, UPDATE_HOST, UPDATE_SHELL};

        let bye = [REVOKED, UPDATE_HOST, UPDATE_SHELL]
            .contains(&reason)
            .then(|| reason.to_owned());
        self.inner.shutdown(
            CloseInfo {
                code,
                reason: reason.to_owned(),
                remote: false,
            },
            bye,
        );
    }

    /// Resolves once the tunnel ended and every stream was stopped.
    pub async fn closed(&self) -> TunnelClosed {
        let mut rx = self.inner.closed_tx.subscribe();
        let closed = match rx.wait_for(Option::is_some).await {
            Ok(value) => (*value).clone(),
            Err(_) => None,
        };
        closed.unwrap_or(TunnelClosed {
            code: ABNORMAL,
            reason: String::new(),
            remote: false,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed_tx.borrow().is_some()
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.inner.shutdown(
            CloseInfo {
                code: close::GOING_AWAY,
                reason: String::new(),
                remote: false,
            },
            None,
        );
    }
}

fn spawn_with_config<S>(
    socket: S,
    transport: NoiseTransport,
    opts: TunnelOptions,
    config: TunnelConfig,
) -> (Tunnel, mpsc::UnboundedReceiver<Ctrl>)
where
    S: Stream<Item = Result<Message, WsError>>
        + Sink<Message, Error = WsError>
        + Send
        + Unpin
        + 'static,
{
    let (sink, stream) = socket.split();
    let (consumed_tx, consumed_rx) = mpsc::unbounded_channel();
    let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
    let (closed_tx, _) = watch::channel(None);
    let inner = Arc::new(Inner {
        state: Mutex::new(State::new(
            consumed_tx,
            config.max_ws_message,
            config.max_reassembly,
            config.shared_reassembly.clone(),
            config.max_streams,
        )),
        opts,
        config,
        transport: Mutex::new(transport),
        wake: Notify::new(),
        cancel: CancellationToken::new(),
        ctrl_tx: Mutex::new(Some(ctrl_tx)),
        app: OnceLock::new(),
        visible: AtomicBool::new(false),
        proven: watch::channel(false).0,
        closed_tx,
    });
    tracing::debug!(
        "[RELAY] tunnel {} ({}) started",
        inner.opts.conn_id,
        inner.opts.device_label
    );
    let reader = tokio::spawn(read_loop(inner.clone(), stream));
    let writer = tokio::spawn(write_loop(inner.clone(), sink, consumed_rx));
    tokio::spawn(supervise(inner.clone(), reader, writer));
    (Tunnel { inner }, ctrl_rx)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A close reason cut to what a close frame holds, on a character boundary.
fn truncate_reason(reason: &str) -> &str {
    if reason.len() <= MAX_CLOSE_REASON {
        return reason;
    }
    let mut end = MAX_CLOSE_REASON;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    &reason[..end]
}

/// Queues `data` on stream `id` as `DATA` frames of at most [`DATA_CHUNK`]
/// bytes, each flagged `base`, the last one also `FIN` when `fin`. `queue`
/// bounds how far ahead of the window the producer gets. `fin_is_last`
/// marks that `FIN` as the Host's last frame on the stream (HTTP bodies; a
/// WebSocket stream ends with `WS_CLOSE`). `false` when the stream is gone.
async fn push_data(
    inner: &Inner,
    id: u32,
    data: &[u8],
    base: Flags,
    fin: bool,
    fin_is_last: bool,
    queue: &Arc<Semaphore>,
) -> bool {
    if data.is_empty() {
        if !fin {
            return true;
        }
        let frame = Frame::data(id, base | Flags::FIN, Vec::new());
        return inner.with_state(|state| state.push(id, frame, None, fin_is_last));
    }
    let count = data.len().div_ceil(DATA_CHUNK);
    for (index, chunk) in data.chunks(DATA_CHUNK).enumerate() {
        let final_chunk = fin && index + 1 == count;
        let flags = if final_chunk { base | Flags::FIN } else { base };
        let Ok(permit) = queue.clone().acquire_many_owned(chunk.len() as u32).await else {
            return false;
        };
        let frame = Frame::data(id, flags, chunk.to_vec());
        let last = final_chunk && fin_is_last;
        if !inner.with_state(|state| state.push(id, frame, Some(permit), last)) {
            return false;
        }
    }
    true
}

impl Inner {
    /// Runs `f` on the shared state, then wakes the writer.
    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        let result = f(&mut lock(&self.state));
        self.wake.notify_one();
        result
    }

    /// Starts closing, once: records why, queues `bye` if given, and stops
    /// every task. The writer then sends what CTRL is left and the close
    /// frame.
    fn shutdown(&self, info: CloseInfo, bye: Option<String>) {
        {
            let mut state = lock(&self.state);
            if state.closing.is_some() {
                return;
            }
            if let Some(reason) = bye {
                match Frame::ctrl(&Ctrl::Bye { reason }) {
                    Ok(frame) => state.push_priority(frame),
                    Err(err) => tracing::warn!("[RELAY] cannot encode bye: {err}"),
                }
            }
            state.closing = Some(info);
        }
        self.cancel.cancel();
        self.wake.notify_one();
    }

    fn fail(&self, fail: Fail) {
        tracing::info!(
            "[RELAY] tunnel {} ({}): closing with {}: {}",
            self.opts.conn_id,
            self.opts.device_label,
            fail.code,
            fail.reason
        );
        self.shutdown(
            CloseInfo {
                code: fail.code,
                reason: fail.reason.to_owned(),
                remote: false,
            },
            None,
        );
    }

    fn remote_closed(&self, code: u16, reason: String) {
        self.shutdown(
            CloseInfo {
                code,
                reason,
                remote: true,
            },
            None,
        );
    }

    /// Everything stopped: drop the streams and report how it ended. Returns
    /// whether the other side ended it.
    fn finish(&self) -> bool {
        let info = {
            let mut state = lock(&self.state);
            state.clear();
            state.closing.clone()
        };
        lock(&self.ctrl_tx).take();
        let info = info.unwrap_or(CloseInfo {
            code: INTERNAL_ERROR,
            reason: String::new(),
            remote: false,
        });
        tracing::info!(
            "[RELAY] tunnel {} ({}) closed: {} {}{}",
            self.opts.conn_id,
            self.opts.device_label,
            info.code,
            info.reason,
            if info.remote { " (by the device)" } else { "" }
        );
        let remote = info.remote;
        self.closed_tx.send_replace(Some(TunnelClosed {
            code: info.code,
            reason: info.reason,
            remote,
        }));
        remote
    }

    /// Encrypts one plaintext, preceded by `REKEY` (under the old key) when
    /// the sending direction is due for a new one.
    fn seal(&self, plaintext: &[u8], clock: &mut RekeyClock) -> Result<Vec<Vec<u8>>, NoiseError> {
        let mut transport = lock(&self.transport);
        let mut out = Vec::with_capacity(2);
        let now = Instant::now();
        if clock.bytes >= self.config.rekey_after_bytes
            || now.duration_since(clock.since) >= self.config.rekey_after
        {
            let rekey = encode_frame(&Frame::rekey())?;
            out.push(transport.encrypt(&rekey)?);
            transport.rekey_outgoing();
            *clock = RekeyClock {
                bytes: 0,
                since: now,
            };
        }
        let sealed = transport.encrypt(plaintext)?;
        clock.bytes += sealed.len() as u64;
        out.push(sealed);
        Ok(out)
    }

    fn on_frame(self: &Arc<Self>, frame: Frame) -> Result<(), Fail> {
        let result = match frame.op {
            Op::Ping => {
                let data = frame
                    .ping_data()
                    .map_err(|_| Fail::protocol("malformed PING"))?;
                lock(&self.state).push_priority(Frame::pong(data));
                Ok(())
            }
            // `REKEY` was applied right after decryption.
            Op::Pong | Op::Rekey => Ok(()),
            Op::Ctrl => self.on_ctrl(&frame),
            Op::HttpOpen => self.open_http(frame),
            Op::WsOpen => self.open_ws(frame),
            Op::Data => lock(&self.state).on_data(frame.stream, frame.flags, frame.payload),
            Op::WsClose => {
                let close: WsClose = frame
                    .parse_json()
                    .map_err(|_| Fail::protocol("malformed WS_CLOSE"))?;
                lock(&self.state).on_ws_close(frame.stream, close)
            }
            Op::Reset => lock(&self.state).on_reset(frame.stream),
            Op::Credit => {
                let bytes = frame
                    .credit_amount()
                    .map_err(|_| Fail::protocol("malformed CREDIT"))?;
                lock(&self.state).on_credit(frame.stream, bytes)
            }
            Op::RespOpen | Op::WsAccept | Op::WsReject => {
                Err(Fail::protocol("a Host-only frame from the device"))
            }
        };
        self.wake.notify_one();
        result
    }

    fn on_ctrl(&self, frame: &Frame) -> Result<(), Fail> {
        let message = frame
            .parse_ctrl()
            .map_err(|_| Fail::protocol("malformed CTRL"))?;
        match message {
            Ctrl::Bye { .. } => {}
            // Sent after the Host's `ready`, which follows `set_ready`.
            Ctrl::Presence { visible } if self.app.get().is_some() => {
                self.visible.store(visible, Ordering::SeqCst);
            }
            _ => return Err(Fail::protocol("a CTRL message the device may not send")),
        }
        if let Some(tx) = lock(&self.ctrl_tx).as_ref() {
            let _ = tx.send(message);
        }
        Ok(())
    }

    fn open_http(self: &Arc<Self>, frame: Frame) -> Result<(), Fail> {
        let app = self
            .app
            .get()
            .ok_or(Fail::protocol("stream opened before ready"))?;
        let open: HttpOpen = frame
            .parse_json()
            .map_err(|_| Fail::protocol("malformed HTTP_OPEN"))?;
        let id = frame.stream;
        let has_body = !frame.flags.is_fin();
        let prepared = http::prepare(&open, has_body, &app.bearer, app.device);
        let (body_tx, body_rx) = if has_body && prepared.is_ok() {
            let (tx, rx) = mpsc::unbounded_channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let cancel = self.cancel.child_token();
        let admitted = lock(&self.state).open_stream(
            id,
            StreamKind::Http(HttpIn { body: body_tx }),
            cancel.clone(),
            !has_body,
        )?;
        if !admitted {
            return Ok(());
        }
        let head = prepared.as_ref().is_ok_and(|prepared| prepared.head);
        let request = prepared.map(|prepared| prepared.into_request(body_rx));
        tokio::spawn(http::run(
            self.clone(),
            id,
            request,
            head,
            app.router.clone(),
            cancel,
        ));
        Ok(())
    }

    fn open_ws(self: &Arc<Self>, frame: Frame) -> Result<(), Fail> {
        let app = self
            .app
            .get()
            .ok_or(Fail::protocol("stream opened before ready"))?;
        let open: WsOpen = frame
            .parse_json()
            .map_err(|_| Fail::protocol("malformed WS_OPEN"))?;
        let id = frame.stream;
        let cancel = self.cancel.child_token();
        {
            let mut state = lock(&self.state);
            if !state.open_stream(id, StreamKind::ws(), cancel.clone(), false)? {
                return Ok(());
            }
            if !ALLOWED_WS_PATHS.contains(&open.path.as_str()) {
                state.ws_reject(id, 404);
                return Ok(());
            }
        }
        tokio::spawn(ws::run(
            self.clone(),
            id,
            open,
            ws::DeviceRouter {
                router: app.router.clone(),
                device: app.device,
            },
            app.bearer.clone(),
            self.config.max_ws_message,
            cancel,
        ));
        Ok(())
    }
}

/// Bytes and time since the sending direction's last rekey.
struct RekeyClock {
    bytes: u64,
    since: Instant,
}

/// Hands the stream back once the tunnel is closing: dropping it would drop
/// the socket.
async fn read_loop<R>(inner: Arc<Inner>, mut stream: R) -> R
where
    R: Stream<Item = Result<Message, WsError>> + Unpin,
{
    // Whether `Inner::proven` was set already, so it is written once.
    let mut proven = false;
    loop {
        let next = tokio::select! {
            _ = inner.cancel.cancelled() => return stream,
            next = tokio::time::timeout(inner.config.idle_timeout, stream.next()) => next,
        };
        let message = match next {
            Err(_) => {
                inner.fail(Fail {
                    code: close::TIMEOUT,
                    reason: "nothing received",
                });
                return stream;
            }
            Ok(None) => {
                inner.remote_closed(ABNORMAL, String::new());
                return stream;
            }
            Ok(Some(Err(err))) => {
                tracing::debug!(
                    "[RELAY] tunnel {}: socket failed: {err}",
                    inner.opts.conn_id
                );
                inner.remote_closed(ABNORMAL, String::new());
                return stream;
            }
            Ok(Some(Ok(message))) => message,
        };
        match message {
            Message::Binary(bytes) => {
                let frame = {
                    let mut transport = lock(&inner.transport);
                    let frame = transport.decrypt_frame(&bytes);
                    if matches!(&frame, Ok(frame) if frame.op == Op::Rekey) {
                        // Before the next message is decrypted.
                        transport.rekey_incoming();
                    }
                    frame
                };
                let result = match frame {
                    Ok(frame) => {
                        if !proven {
                            proven = true;
                            inner.proven.send_replace(true);
                        }
                        inner.on_frame(frame)
                    }
                    Err(_) => Err(Fail::protocol("undecryptable or malformed frame")),
                };
                if let Err(fail) = result {
                    inner.fail(fail);
                    return stream;
                }
            }
            Message::Close(frame) => {
                let (code, reason) = match frame {
                    Some(frame) => (u16::from(frame.code), frame.reason.as_str().to_owned()),
                    None => (1005, String::new()),
                };
                inner.remote_closed(code, reason);
                return stream;
            }
            Message::Text(_) => {
                inner.fail(Fail::protocol("text message"));
                return stream;
            }
            Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
}

async fn write_loop<W>(
    inner: Arc<Inner>,
    mut sink: W,
    mut consumed: mpsc::UnboundedReceiver<Consumed>,
) where
    W: Sink<Message, Error = WsError> + Unpin,
{
    let config = inner.config.clone();
    let mut next_ping = Instant::now() + config.ping_interval;
    let mut ping_seq: u64 = 0;
    let mut clock = RekeyClock {
        bytes: 0,
        since: Instant::now(),
    };
    // Sealed messages the socket never took because the tunnel started
    // closing first; they go out ahead of the last words.
    let mut held: Vec<Vec<u8>> = Vec::new();
    'run: loop {
        while let Ok(report) = consumed.try_recv() {
            lock(&inner.state).on_consumed(report);
        }
        if inner.cancel.is_cancelled() {
            break;
        }
        let now = Instant::now();
        if now >= next_ping {
            ping_seq = ping_seq.wrapping_add(1);
            lock(&inner.state).push_priority(Frame::ping(ping_seq.to_be_bytes()));
            next_ping = now + config.ping_interval;
        }
        let pick = lock(&inner.state).pick(now, config.credit_stall);
        match pick {
            Pick::Send(frame) => {
                let plaintext = match encode_frame(&frame) {
                    Ok(plaintext) => plaintext,
                    Err(err) => {
                        // Only a stream frame can be this large (a header
                        // JSON); that stream is abandoned, not the tunnel.
                        tracing::warn!(
                            "[RELAY] stream {}: frame not sendable: {err}",
                            frame.stream
                        );
                        if frame.stream != 0 {
                            inner.with_state(|state| state.reset_stream(frame.stream));
                        }
                        continue;
                    }
                };
                let messages = match inner.seal(&plaintext, &mut clock) {
                    Ok(messages) => messages,
                    Err(err) => {
                        tracing::warn!(
                            "[RELAY] tunnel {}: encryption failed: {err}",
                            inner.opts.conn_id
                        );
                        inner.fail(Fail {
                            code: INTERNAL_ERROR,
                            reason: "encryption failed",
                        });
                        break;
                    }
                };
                let mut messages = messages.into_iter();
                while let Some(message) = messages.next() {
                    let sent =
                        send_or_cancel(&inner.cancel, config.write_timeout, &mut sink, message)
                            .await;
                    match sent {
                        Sent::Yes => {}
                        Sent::Closing(unsent) => {
                            held.extend(unsent);
                            held.extend(messages);
                            break 'run;
                        }
                        Sent::Failed(err) => {
                            tracing::debug!(
                                "[RELAY] tunnel {}: send failed: {err}",
                                inner.opts.conn_id
                            );
                            inner.remote_closed(ABNORMAL, String::new());
                            break 'run;
                        }
                        Sent::TimedOut => {
                            inner.fail(Fail {
                                code: close::TIMEOUT,
                                reason: "send timed out",
                            });
                            break 'run;
                        }
                    }
                }
            }
            Pick::Stalled => {
                inner.fail(Fail {
                    code: close::TIMEOUT,
                    reason: "flow control stalled",
                });
                break;
            }
            Pick::Wait(stall_deadline) => {
                let deadline = stall_deadline.map_or(next_ping, |stall| stall.min(next_ping));
                tokio::select! {
                    _ = inner.cancel.cancelled() => break,
                    _ = inner.wake.notified() => {}
                    Some(report) = consumed.recv() => lock(&inner.state).on_consumed(report),
                    _ = tokio::time::sleep_until(deadline) => {}
                }
            }
        }
    }
    close_socket(&inner, &mut sink, &mut clock, held).await;
}

/// How [`send_or_cancel`] ended.
#[derive(Debug, PartialEq)]
enum Sent {
    Yes,
    /// The tunnel started closing first. Carries the message when the
    /// socket never took it: it is sealed already, so it still has to go out
    /// before anything sealed after it (the `bye` it may be) or the Device
    /// cannot read the rest.
    Closing(Option<Vec<u8>>),
    /// The socket failed.
    Failed(String),
    /// The socket did not take it all by the write timeout.
    TimedOut,
}

/// Sends one encrypted message (one padded frame, at most 64 KiB) unless
/// the tunnel starts closing first or the socket has not taken it all by
/// `write_timeout`.
async fn send_or_cancel<W>(
    cancel: &CancellationToken,
    write_timeout: Duration,
    sink: &mut W,
    message: Vec<u8>,
) -> Sent
where
    W: Sink<Message> + Unpin,
    W::Error: std::fmt::Display,
{
    let deadline = tokio::time::sleep(write_timeout);
    tokio::pin!(deadline);
    // Until the socket takes the message it is still ours, and closing keeps
    // it; once taken, the next send or the close flushes it.
    let ready = tokio::select! {
        _ = cancel.cancelled() => return Sent::Closing(Some(message)),
        _ = &mut deadline => return Sent::TimedOut,
        ready = std::future::poll_fn(|cx| sink.poll_ready_unpin(cx)) => ready,
    };
    let taken = ready.and_then(|()| sink.start_send_unpin(Message::Binary(message.into())));
    let result = match taken {
        Ok(()) => tokio::select! {
            _ = cancel.cancelled() => return Sent::Closing(None),
            _ = &mut deadline => return Sent::TimedOut,
            flushed = sink.flush() => flushed,
        },
        Err(err) => Err(err),
    };
    match result {
        Ok(()) => Sent::Yes,
        Err(err) => Sent::Failed(err.to_string()),
    }
}

/// The last words: what the writer had sealed but not sent, any CTRL still
/// queued (`bye`, `auth.fail`, …) unless the other side already left, then
/// the close frame.
async fn close_socket<W>(inner: &Inner, sink: &mut W, clock: &mut RekeyClock, held: Vec<Vec<u8>>)
where
    W: Sink<Message, Error = WsError> + Unpin,
{
    let (info, ctrl) = {
        let mut state = lock(&inner.state);
        let info = state.closing.clone().unwrap_or(CloseInfo {
            code: INTERNAL_ERROR,
            reason: String::new(),
            remote: false,
        });
        let ctrl = if info.remote {
            Vec::new()
        } else {
            state.take_ctrl()
        };
        (info, ctrl)
    };
    let held = if info.remote { Vec::new() } else { held };
    let flush = async {
        for message in held {
            if sink.send(Message::Binary(message.into())).await.is_err() {
                return;
            }
        }
        for frame in ctrl {
            let Ok(plaintext) = encode_frame(&frame) else {
                continue;
            };
            let Ok(messages) = inner.seal(&plaintext, clock) else {
                break;
            };
            for message in messages {
                if sink.send(Message::Binary(message.into())).await.is_err() {
                    return;
                }
            }
        }
        let code = if CloseCode::from(info.code).is_allowed() {
            info.code
        } else {
            INTERNAL_ERROR
        };
        let frame = CloseFrame {
            code: CloseCode::from(code),
            reason: truncate_reason(&info.reason).into(),
        };
        let _ = sink.send(Message::Close(Some(frame))).await;
        let _ = sink.close().await;
    };
    let _ = tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, flush).await;
}

/// Waits for the loops, makes sure the tunnel is closing whichever ended
/// first, reports the end once both are gone, and lets go of the socket.
async fn supervise<R>(inner: Arc<Inner>, mut reader: JoinHandle<R>, mut writer: JoinHandle<()>)
where
    R: Stream<Item = Result<Message, WsError>> + Unpin,
{
    let unexpected = || CloseInfo {
        code: INTERNAL_ERROR,
        reason: String::from("tunnel task ended"),
        remote: false,
    };
    let stream = tokio::select! {
        _ = &mut writer => {
            inner.shutdown(unexpected(), None);
            // Closing stops the reader too.
            reader.await
        }
        stream = &mut reader => {
            inner.shutdown(unexpected(), None);
            let _ = writer.await;
            stream
        }
    };
    let remote = inner.finish();
    if let (Ok(stream), false) = (stream, remote) {
        linger(stream).await;
    }
}

/// Reads on, dropping what comes, until the other side answered the close
/// frame. A socket dropped with frames unread (a `CREDIT` still under way) is
/// reset, and the reset can overtake the last words: the Device would see
/// the connection end without the `bye`.
async fn linger<R>(mut stream: R)
where
    R: Stream<Item = Result<Message, WsError>> + Unpin,
{
    let answered = async {
        while let Some(Ok(message)) = stream.next().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
    };
    let _ = tokio::time::timeout(CLOSE_LINGER, answered).await;
}

#[cfg(test)]
mod tests;
