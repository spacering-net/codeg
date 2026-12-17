//! The bookkeeping the reader, the writer and the stream tasks share: the
//! open streams, both directions of flow control, the reassembly budget and
//! the queues the writer picks frames from.
//!
//! Everything here is synchronous and runs under one mutex that is never
//! held across an `.await`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use axum::body::Bytes;
use codeg_relay_proto::{
    close, Flags, Frame, Op, WsAccept, WsClose, WsReject, CONN_WINDOW, STREAM_WINDOW,
};
use tokio::sync::{mpsc, OwnedSemaphorePermit};
use tokio::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use super::http::BodyChunk;
use super::truncate_reason;

/// Reset streams remembered so that `DATA` or `WS_CLOSE` racing the reset is
/// told apart from a frame on a stream that never existed.
const MAX_RELEASED: usize = 4096;
/// The status a WebSocket over the concurrent-stream limit is rejected with.
const SERVICE_UNAVAILABLE: u16 = 503;
/// Bytes of WebSocket reassembly all the tunnels of this process hold at
/// most together. Each tunnel may hold up to `MAX_TUNNEL_REASSEMBLY` on its
/// own; many tunnels at once must not add up to more than this.
pub(super) const MAX_PROCESS_REASSEMBLY: usize = 512 * 1024 * 1024;

/// A reassembly budget several tunnels draw from: the process's
/// ([`SharedBudget::process`]), or a test's own.
#[derive(Debug)]
pub(super) struct SharedBudget {
    used: AtomicUsize,
    max: usize,
}

impl SharedBudget {
    pub fn new(max: usize) -> SharedBudget {
        SharedBudget {
            used: AtomicUsize::new(0),
            max,
        }
    }

    /// The budget every tunnel of this process shares.
    pub fn process() -> Arc<SharedBudget> {
        static PROCESS: LazyLock<Arc<SharedBudget>> =
            LazyLock::new(|| Arc::new(SharedBudget::new(MAX_PROCESS_REASSEMBLY)));
        PROCESS.clone()
    }

    /// Takes `n` bytes; `false` (nothing taken) when they do not fit.
    fn take(&self, n: usize) -> bool {
        let mut used = self.used.load(Ordering::SeqCst);
        loop {
            let Some(total) = used.checked_add(n).filter(|total| *total <= self.max) else {
                return false;
            };
            match self
                .used
                .compare_exchange_weak(used, total, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(now) => used = now,
            }
        }
    }

    /// Gives back `n` bytes taken earlier.
    fn give(&self, n: usize) {
        if n > 0 {
            self.used.fetch_sub(n, Ordering::SeqCst);
        }
    }

    #[cfg(test)]
    pub fn used(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }
}

/// Gives `n` bytes of a tunnel's reassembly back (no more than it holds), to
/// the tunnel's count and the shared budget. A free function so that it can
/// run while a stream entry of the state is borrowed.
fn unreserve(reassembly: &mut usize, shared: &SharedBudget, n: usize) {
    let n = n.min(*reassembly);
    *reassembly -= n;
    shared.give(n);
}

/// Why the tunnel has to close: the WebSocket close code and a short reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Fail {
    pub code: u16,
    pub reason: &'static str,
}

impl Fail {
    pub fn protocol(reason: &'static str) -> Fail {
        Fail {
            code: close::PROTOCOL,
            reason,
        }
    }

    pub fn over_limit(reason: &'static str) -> Fail {
        Fail {
            code: close::OVER_LIMIT,
            reason,
        }
    }
}

/// How the tunnel ends, recorded once by whoever ends it first.
#[derive(Debug, Clone)]
pub(super) struct CloseInfo {
    pub code: u16,
    pub reason: String,
    /// The Device (or the socket) ended it, so nothing more is sent but the
    /// close frame.
    pub remote: bool,
}

/// What a consumer reports back once it has used a `DATA` frame: the bytes to
/// credit on `stream` and the reassembly budget it held.
#[derive(Debug, Clone, Copy)]
pub(super) struct Consumed {
    pub stream: u32,
    pub bytes: u32,
    pub budget: usize,
}

/// Travels with received data to whoever consumes it, and reports it consumed
/// when dropped: after the router read a body chunk, after a WebSocket
/// message reached the router's socket, or when either was thrown away. The
/// report goes through a channel to the writer, so dropping one never takes
/// the state lock (it may well be dropped while that lock is held).
pub(super) struct Consume {
    tx: mpsc::UnboundedSender<Consumed>,
    consumed: Consumed,
}

impl Consume {
    pub fn new(
        tx: &mpsc::UnboundedSender<Consumed>,
        stream: u32,
        bytes: u32,
        budget: usize,
    ) -> Consume {
        Consume {
            tx: tx.clone(),
            consumed: Consumed {
                stream,
                bytes,
                budget,
            },
        }
    }
}

impl Drop for Consume {
    fn drop(&mut self) {
        if self.consumed.bytes > 0 || self.consumed.budget > 0 {
            // A closed channel means the tunnel is gone; nothing to credit.
            let _ = self.tx.send(self.consumed);
        }
    }
}

/// What the reader hands a WebSocket stream's task.
pub(super) enum WsInbound {
    /// A complete message from the Device.
    Message(Message, Consume),
    /// The Device's `WS_CLOSE`.
    Close(WsClose),
}

/// A frame waiting in a stream's queue. The permit bounds how much the
/// stream's producer may queue ahead of the flow-control window.
struct Queued {
    frame: Frame,
    _permit: Option<OwnedSemaphorePermit>,
    /// The Host's last frame on this stream (`RESP_OPEN`/`DATA` with `FIN`,
    /// `WS_CLOSE`, `WS_REJECT`).
    last: bool,
}

pub(super) struct HttpIn {
    /// Where request `DATA` goes while the router still reads the body;
    /// `None` once it ended or the router let go of it (later `DATA` is
    /// credited and dropped).
    pub body: Option<mpsc::UnboundedSender<BodyChunk>>,
}

#[derive(Default)]
pub(super) struct WsIn {
    /// `WS_ACCEPT` was queued: the Device may send messages from now on.
    accepted: bool,
    tx: Option<mpsc::UnboundedSender<WsInbound>>,
    partial: Option<Partial>,
    /// The Host's `WS_CLOSE` is queued (or was sent).
    close_queued: bool,
}

struct Partial {
    binary: bool,
    data: Vec<u8>,
}

pub(super) enum StreamKind {
    Http(HttpIn),
    Ws(WsIn),
}

impl StreamKind {
    pub fn ws() -> StreamKind {
        StreamKind::Ws(WsIn::default())
    }
}

struct StreamEntry {
    kind: StreamKind,
    /// Host → Device send window.
    window: u32,
    /// Device → Host bytes received and not credited yet.
    recv_outstanding: u32,
    queue: VecDeque<Queued>,
    /// The Host's last frame was sent.
    local_done: bool,
    /// The Device finished its direction.
    remote_done: bool,
    cancel: CancellationToken,
    /// Since when the `DATA` at the front of the queue has been waiting for
    /// window; only this stream sending `DATA` clears it.
    stalled_since: Option<Instant>,
}

impl StreamEntry {
    /// The frame at the front of the queue is `DATA` that one of the windows
    /// does not hold.
    fn front_blocked(&self, conn_window: u32) -> bool {
        self.queue.front().is_some_and(|front| {
            front.frame.op == Op::Data && {
                let n = front.frame.payload.len() as u32;
                n > self.window || n > conn_window
            }
        })
    }
}

/// The writer's next step.
pub(super) enum Pick {
    Send(Frame),
    /// Nothing can be sent now; `Some` is when the oldest flow-control stall
    /// becomes fatal.
    Wait(Option<Instant>),
    /// DATA has been pending without window for the whole stall limit.
    Stalled,
}

pub(super) struct State {
    pub closing: Option<CloseInfo>,
    /// Frames sent ahead of every stream's queue: CTRL, CREDIT, PING, PONG,
    /// RESET and the `WS_REJECT` of a stream refused at the limit.
    priority: VecDeque<Frame>,
    streams: BTreeMap<u32, StreamEntry>,
    /// The most recent streams released by a `RESET` (from either side, or
    /// refused at the limit): the window was restored on the spot, `DATA`
    /// still in flight is credited and dropped, `CREDIT` ignored.
    reset_released: BTreeSet<u32>,
    /// Streams released normally whose `DATA` the Device has not credited in
    /// full: the bytes a racing `CREDIT` still restores to the connection
    /// window. Never evicted; every entry holds at least one byte of the
    /// connection window, which bounds the map.
    owed: BTreeMap<u32, u32>,
    /// Highest stream id the Device opened.
    max_opened: u32,
    /// Host → Device connection window.
    conn_window: u32,
    /// Device → Host bytes received on all streams and not credited yet.
    recv_outstanding: u32,
    /// Bytes of WebSocket messages held for reassembly or delivery; all of
    /// it is also taken from `shared`.
    reassembly: usize,
    shared: Arc<SharedBudget>,
    /// Last stream served, for round-robin between streams.
    cursor: u32,
    consumed_tx: mpsc::UnboundedSender<Consumed>,
    max_ws_message: usize,
    max_reassembly: usize,
    /// Streams open at once; the Device's next one is refused.
    max_streams: usize,
}

impl State {
    pub fn new(
        consumed_tx: mpsc::UnboundedSender<Consumed>,
        max_ws_message: usize,
        max_reassembly: usize,
        shared: Arc<SharedBudget>,
        max_streams: usize,
    ) -> State {
        State {
            closing: None,
            priority: VecDeque::new(),
            streams: BTreeMap::new(),
            reset_released: BTreeSet::new(),
            owed: BTreeMap::new(),
            max_opened: 0,
            conn_window: CONN_WINDOW,
            recv_outstanding: 0,
            reassembly: 0,
            shared,
            cursor: 0,
            consumed_tx,
            max_ws_message,
            max_reassembly,
            max_streams,
        }
    }

    /// Queues a connection-level frame (or a `RESET`) ahead of all DATA.
    pub fn push_priority(&mut self, frame: Frame) {
        if self.closing.is_none() {
            self.priority.push_back(frame);
        }
    }

    /// The CTRL frames still queued, for the last flush before the close.
    pub fn take_ctrl(&mut self) -> Vec<Frame> {
        self.priority
            .drain(..)
            .filter(|frame| frame.op == Op::Ctrl)
            .collect()
    }

    /// Ends every stream: their tasks stop and their queues are dropped,
    /// and the shared reassembly budget gets back what the tunnel held.
    pub fn clear(&mut self) {
        self.priority.clear();
        for (_, entry) in std::mem::take(&mut self.streams) {
            entry.cancel.cancel();
        }
        let held = self.reassembly;
        unreserve(&mut self.reassembly, &self.shared, held);
    }

    /// A Device stream id: odd, and above every id opened before.
    fn is_past(&self, id: u32) -> bool {
        id % 2 == 1 && id <= self.max_opened
    }

    /// Admits a stream the Device opened. `Ok(false)` when as many streams
    /// as allowed are open already: this one is refused on the spot (`RESET`,
    /// or `WS_REJECT 503` for a WebSocket) and the tunnel goes on.
    pub fn open_stream(
        &mut self,
        id: u32,
        kind: StreamKind,
        cancel: CancellationToken,
        remote_done: bool,
    ) -> Result<bool, Fail> {
        if id.is_multiple_of(2) || id <= self.max_opened {
            return Err(Fail::protocol("bad stream id"));
        }
        self.max_opened = id;
        if self.streams.len() >= self.max_streams {
            // A Device that keeps the limit never gets here more than a
            // race allows; one that does not would grow the refusals
            // without bound.
            if self.priority.len() >= self.max_streams {
                return Err(Fail::protocol("too many streams"));
            }
            let reject = match kind {
                StreamKind::Ws(_) => Frame::json(
                    Op::WsReject,
                    Flags::NONE,
                    id,
                    &WsReject {
                        status: SERVICE_UNAVAILABLE,
                    },
                )
                .ok(),
                StreamKind::Http(_) => None,
            };
            match reject {
                Some(frame) => self.push_priority(frame),
                None => {
                    // Request `DATA` already in flight is credited and
                    // dropped.
                    self.remember_reset(id);
                    self.push_priority(Frame::reset(id));
                }
            }
            return Ok(false);
        }
        self.streams.insert(
            id,
            StreamEntry {
                kind,
                window: STREAM_WINDOW,
                recv_outstanding: 0,
                queue: VecDeque::new(),
                local_done: false,
                remote_done,
                cancel,
                stalled_since: None,
            },
        );
        Ok(true)
    }

    fn remember_reset(&mut self, id: u32) {
        self.reset_released.insert(id);
        while self.reset_released.len() > MAX_RELEASED {
            self.reset_released.pop_first();
        }
    }

    /// Ends a stream. A reset restores the connection window by whatever the
    /// Device had not credited yet, and later credits for it are ignored.
    fn release(&mut self, id: u32, reset: bool) -> bool {
        let Some(entry) = self.streams.remove(&id) else {
            return false;
        };
        entry.cancel.cancel();
        if let StreamKind::Ws(WsIn {
            partial: Some(partial),
            ..
        }) = &entry.kind
        {
            unreserve(&mut self.reassembly, &self.shared, partial.data.len());
        }
        let outstanding = STREAM_WINDOW.saturating_sub(entry.window);
        if reset {
            self.conn_window = self
                .conn_window
                .saturating_add(outstanding)
                .min(CONN_WINDOW);
            self.remember_reset(id);
        } else if outstanding > 0 {
            self.owed.insert(id, outstanding);
        }
        true
    }

    /// Queues `CREDIT` for `n` bytes the Host consumed on `id`.
    fn queue_credit(&mut self, id: u32, n: u32) {
        if self.closing.is_some() || n == 0 {
            return;
        }
        self.priority.push_back(Frame::credit(id, n));
        if let Some(entry) = self.streams.get_mut(&id) {
            entry.recv_outstanding = entry.recv_outstanding.saturating_sub(n);
        }
        self.recv_outstanding = self.recv_outstanding.saturating_sub(n);
    }

    pub fn on_consumed(&mut self, consumed: Consumed) {
        unreserve(&mut self.reassembly, &self.shared, consumed.budget);
        self.queue_credit(consumed.stream, consumed.bytes);
    }

    pub fn on_data(&mut self, id: u32, flags: Flags, payload: Vec<u8>) -> Result<(), Fail> {
        // `decode_frame` caps a payload at 65509 bytes.
        let n = u32::try_from(payload.len()).map_err(|_| Fail::protocol("oversized DATA"))?;
        let fin = flags.is_fin();
        let Some(entry) = self.streams.get_mut(&id) else {
            if self.reset_released.contains(&id) {
                // In flight when the stream was reset: credit it so the
                // Device's connection window stays whole, and drop it.
                if n > 0 && self.closing.is_none() {
                    self.priority.push_back(Frame::credit(id, n));
                }
                return Ok(());
            }
            return Err(Fail::protocol("DATA on an unknown or released stream"));
        };
        if entry.recv_outstanding + n > STREAM_WINDOW || self.recv_outstanding + n > CONN_WINDOW {
            return Err(Fail::protocol("DATA beyond the flow-control window"));
        }
        let mut credit_now = 0;
        match &mut entry.kind {
            StreamKind::Http(http) => {
                if entry.remote_done {
                    return Err(Fail::protocol("DATA after the request body ended"));
                }
                let mut detach = false;
                match http.body.as_ref() {
                    None => credit_now = n,
                    Some(_) if n == 0 => {}
                    Some(tx) => {
                        let chunk = BodyChunk::Data(
                            Bytes::from(payload),
                            Consume::new(&self.consumed_tx, id, n, 0),
                        );
                        // The router let go of the body: the chunk comes
                        // back and is dropped here, which credits it.
                        detach = tx.send(chunk).is_err();
                    }
                }
                if detach {
                    http.body = None;
                }
                if fin {
                    entry.remote_done = true;
                    if let Some(tx) = http.body.take() {
                        let _ = tx.send(BodyChunk::End);
                    }
                }
            }
            StreamKind::Ws(ws) => {
                if !ws.accepted || entry.remote_done {
                    return Err(Fail::protocol("DATA on a WebSocket that is not open"));
                }
                let binary = flags.is_binary();
                let partial = ws.partial.get_or_insert_with(|| Partial {
                    binary,
                    data: Vec::new(),
                });
                if partial.binary != binary {
                    return Err(Fail::protocol("text and binary DATA in one message"));
                }
                if partial.data.len() + payload.len() > self.max_ws_message {
                    return Err(Fail::over_limit("WebSocket message too large"));
                }
                if self.reassembly + payload.len() > self.max_reassembly {
                    return Err(Fail::over_limit("too much WebSocket data in reassembly"));
                }
                // All the tunnels together: the one that finds the budget
                // used up closes, the others go on.
                if !self.shared.take(payload.len()) {
                    return Err(Fail::over_limit("relay memory for WebSocket data used up"));
                }
                partial.data.extend_from_slice(&payload);
                self.reassembly += payload.len();
                if fin {
                    if let Some(Partial { binary, data }) = ws.partial.take() {
                        let budget = data.len();
                        let message = if binary {
                            Message::Binary(data.into())
                        } else {
                            let text = String::from_utf8(data)
                                .map_err(|_| Fail::protocol("text message is not UTF-8"))?;
                            Message::Text(text.into())
                        };
                        // The last frame is credited once the message reached
                        // the router's socket, which paces a Device that
                        // sends faster than the route reads.
                        let consume = Consume::new(&self.consumed_tx, id, n, budget);
                        if let Some(tx) = &ws.tx {
                            let _ = tx.send(WsInbound::Message(message, consume));
                        }
                    }
                } else {
                    // Credited at once: waiting for the whole message would
                    // deadlock a message larger than the window.
                    credit_now = n;
                }
            }
        }
        entry.recv_outstanding += n;
        self.recv_outstanding += n;
        let done = entry.local_done && entry.remote_done;
        self.queue_credit(id, credit_now);
        if done {
            self.release(id, false);
        }
        Ok(())
    }

    pub fn on_ws_close(&mut self, id: u32, close: WsClose) -> Result<(), Fail> {
        let Some(entry) = self.streams.get_mut(&id) else {
            if self.reset_released.contains(&id) {
                return Ok(());
            }
            return Err(Fail::protocol("WS_CLOSE on an unknown or released stream"));
        };
        let StreamKind::Ws(ws) = &mut entry.kind else {
            return Err(Fail::protocol("WS_CLOSE on an HTTP stream"));
        };
        if !ws.accepted || entry.remote_done {
            return Err(Fail::protocol("unexpected WS_CLOSE"));
        }
        entry.remote_done = true;
        if let Some(partial) = ws.partial.take() {
            unreserve(&mut self.reassembly, &self.shared, partial.data.len());
        }
        if let Some(tx) = ws.tx.take() {
            let _ = tx.send(WsInbound::Close(close));
        }
        if entry.local_done {
            self.release(id, false);
        }
        Ok(())
    }

    pub fn on_reset(&mut self, id: u32) -> Result<(), Fail> {
        if self.release(id, true) || self.is_past(id) {
            Ok(())
        } else {
            Err(Fail::protocol("RESET on an unknown stream"))
        }
    }

    pub fn on_credit(&mut self, id: u32, n: u32) -> Result<(), Fail> {
        if let Some(entry) = self.streams.get_mut(&id) {
            let window = entry
                .window
                .checked_add(n)
                .filter(|window| *window <= STREAM_WINDOW)
                .ok_or(Fail::protocol("CREDIT beyond the stream window"))?;
            let conn = self
                .conn_window
                .checked_add(n)
                .filter(|window| *window <= CONN_WINDOW)
                .ok_or(Fail::protocol("CREDIT beyond the connection window"))?;
            entry.window = window;
            self.conn_window = conn;
            return Ok(());
        }
        if !self.is_past(id) {
            return Err(Fail::protocol("CREDIT on an unknown stream"));
        }
        // A credit racing the release: it still restores the connection
        // window, up to what the stream had outstanding.
        if let Some(outstanding) = self.owed.get_mut(&id) {
            let restored = n.min(*outstanding);
            *outstanding -= restored;
            self.conn_window = self.conn_window.saturating_add(restored).min(CONN_WINDOW);
            if *outstanding == 0 {
                self.owed.remove(&id);
            }
        }
        Ok(())
    }

    /// Queues a frame on an open stream; `false` if the stream or the tunnel
    /// is gone (the producer should stop).
    pub fn push(
        &mut self,
        id: u32,
        frame: Frame,
        permit: Option<OwnedSemaphorePermit>,
        last: bool,
    ) -> bool {
        if self.closing.is_some() {
            return false;
        }
        match self.streams.get_mut(&id) {
            Some(entry) => {
                entry.queue.push_back(Queued {
                    frame,
                    _permit: permit,
                    last,
                });
                true
            }
            None => false,
        }
    }

    /// The Host abandons a stream: `RESET` goes out ahead of anything queued
    /// for it, which is dropped.
    pub fn reset_stream(&mut self, id: u32) -> bool {
        if self.closing.is_some() || !self.release(id, true) {
            return false;
        }
        self.priority.push_back(Frame::reset(id));
        true
    }

    pub fn ws_accept(
        &mut self,
        id: u32,
        protocol: Option<String>,
        tx: mpsc::UnboundedSender<WsInbound>,
    ) -> bool {
        if self.closing.is_some() {
            return false;
        }
        let Some(entry) = self.streams.get_mut(&id) else {
            return false;
        };
        let StreamKind::Ws(ws) = &mut entry.kind else {
            return false;
        };
        if ws.accepted {
            return false;
        }
        let Ok(frame) = Frame::json(Op::WsAccept, Flags::NONE, id, &WsAccept { protocol }) else {
            return false;
        };
        ws.accepted = true;
        ws.tx = Some(tx);
        entry.queue.push_back(Queued {
            frame,
            _permit: None,
            last: false,
        });
        true
    }

    /// `WS_REJECT`: the stream is released once it is sent.
    pub fn ws_reject(&mut self, id: u32, status: u16) {
        if self.closing.is_some() {
            return;
        }
        let Some(entry) = self.streams.get_mut(&id) else {
            return;
        };
        let StreamKind::Ws(ws) = &entry.kind else {
            return;
        };
        if ws.accepted {
            return;
        }
        let Ok(frame) = Frame::json(Op::WsReject, Flags::NONE, id, &WsReject { status }) else {
            return;
        };
        entry.remote_done = true;
        entry.queue.push_back(Queued {
            frame,
            _permit: None,
            last: true,
        });
    }

    /// Queues the Host's `WS_CLOSE` once; `false` if it already was.
    pub fn ws_close_local(&mut self, id: u32, code: u16, reason: &str) -> bool {
        if self.closing.is_some() {
            return false;
        }
        let Some(entry) = self.streams.get_mut(&id) else {
            return false;
        };
        let StreamKind::Ws(ws) = &mut entry.kind else {
            return false;
        };
        if !ws.accepted || ws.close_queued {
            return false;
        }
        let close = WsClose {
            code,
            reason: truncate_reason(reason).to_owned(),
        };
        let Ok(frame) = Frame::json(Op::WsClose, Flags::NONE, id, &close) else {
            return false;
        };
        ws.close_queued = true;
        entry.queue.push_back(Queued {
            frame,
            _permit: None,
            last: true,
        });
        true
    }

    /// Whether the Host already closed its side of a WebSocket stream (or the
    /// stream is gone).
    pub fn ws_closed_locally(&self, id: u32) -> bool {
        match self.streams.get(&id) {
            Some(StreamEntry {
                kind: StreamKind::Ws(ws),
                ..
            }) => ws.close_queued,
            _ => true,
        }
    }

    /// The next frame to send: connection-level frames first, then the
    /// streams in turn, a `DATA` frame only when both windows hold it.
    pub fn pick(&mut self, now: Instant, stall_limit: Duration) -> Pick {
        let conn_window = self.conn_window;
        // A stream blocked for the whole limit ends the tunnel even while
        // other streams, or frames ahead of DATA, keep sending. Its clock
        // starts here too, so frames ahead of DATA cannot keep it from
        // starting.
        let mut overdue = false;
        for entry in self.streams.values_mut() {
            if entry.front_blocked(conn_window) {
                let since = *entry.stalled_since.get_or_insert(now);
                overdue |= now.duration_since(since) >= stall_limit;
            }
        }
        if overdue {
            return Pick::Stalled;
        }
        if let Some(frame) = self.priority.pop_front() {
            return Pick::Send(frame);
        }
        let cursor = self.cursor;
        let pending: Vec<u32> = self
            .streams
            .range(cursor.saturating_add(1)..)
            .chain(self.streams.range(..=cursor))
            .filter(|(_, entry)| !entry.queue.is_empty())
            .map(|(id, _)| *id)
            .collect();
        let mut oldest_stall: Option<Instant> = None;
        let mut chosen = None;
        for id in pending {
            let Some(entry) = self.streams.get_mut(&id) else {
                continue;
            };
            if entry.front_blocked(conn_window) {
                let since = *entry.stalled_since.get_or_insert(now);
                oldest_stall = Some(oldest_stall.map_or(since, |oldest| oldest.min(since)));
                continue;
            }
            chosen = Some(id);
            break;
        }
        if let Some(id) = chosen {
            self.cursor = id;
            let mut release = false;
            let mut frame = None;
            if let Some(entry) = self.streams.get_mut(&id) {
                if let Some(queued) = entry.queue.pop_front() {
                    if queued.frame.op == Op::Data {
                        let n = queued.frame.payload.len() as u32;
                        entry.window -= n;
                        self.conn_window -= n;
                        entry.stalled_since = None;
                    }
                    if queued.last {
                        entry.local_done = true;
                        release = entry.remote_done;
                    }
                    frame = Some(queued.frame);
                }
            }
            if release {
                self.release(id, false);
            }
            if let Some(frame) = frame {
                return Pick::Send(frame);
            }
        }
        let Some(since) = oldest_stall else {
            return Pick::Wait(None);
        };
        if now.duration_since(since) >= stall_limit {
            Pick::Stalled
        } else {
            Pick::Wait(Some(since + stall_limit))
        }
    }

    /// The Host → Device connection window.
    #[cfg(test)]
    pub fn conn_window(&self) -> u32 {
        self.conn_window
    }
}

impl Drop for State {
    fn drop(&mut self) {
        self.shared.give(self.reassembly);
    }
}
