//! One JSON-RPC 2.0 connection to an extension process over its stdio
//! (extensions plan §4, §5 "并发与背压", §7.7 "写入和撤销的交接").
//!
//! Owner after wave 0: R2.
//!
//! # Shape
//!
//! - **One reader task** reads NDJSON lines from the process's stdout
//!   (`codeg_extension::protocol::LineDecoder`, 4 MB per message). It only
//!   parses and routes; it never waits for the gateway:
//!   - a response settles the matching pending host → extension request
//!     (a late answer for a cancelled or revoked request is dropped);
//!   - a request from the extension (a host API call) gets its own task that
//!     calls `InboundDispatcher::dispatch` with a `CallContext` built from
//!     this connection (never from the request's params), then queues the
//!     response; at most [`RpcLimits::max_in_flight_inbound`] such tasks run
//!     at once and [`RpcLimits::max_queued_inbound`] wait, the rest are
//!     answered `rate_limited` at once;
//!   - a notification goes, in arrival order, to `InboundDispatcher::notify`
//!     (one at a time: panel state patches depend on the order);
//!   - `$/cancelRequest` from the extension cancels the matching inbound
//!     call's `CallContext::cancel`.
//! - **One writer task** takes frames from one FIFO queue. Before it writes a
//!   *request* frame it commits "started writing" through the revocation gate
//!   (`RevocationGate::commit(&[activation], InFlightKind::FrameWrite, …)`);
//!   when that fails the request is dropped and settled `unavailable`. It
//!   holds no gate lock while writing to the pipe.
//! - **Revocation**: the gate cancels every in-flight item of the activation.
//!   Requests not yet started are dropped and settled `unavailable`; for one
//!   already started a `$/cancelRequest` is queued on the same FIFO, so it
//!   reaches the process after the request; the caller gets `unavailable`
//!   ("the extension was disabled") and a late answer is dropped.
//! - **In a hook**: while a `hook/run` request this connection wrote is
//!   unanswered, inbound calls carry `CallContext::in_hook = true` (plan §6.3).
//! - **Timeouts and cancellation** of host → extension requests: on either,
//!   `$/cancelRequest` is queued and the caller gets `timeout` or
//!   `unavailable`.
//!
//! # Which frames go through the gate
//!
//! Only host → extension *requests* of a [`RunMode::Normal`] connection that
//! serve a published activation commit "started writing": `hook/run`,
//! `command/invoke`, `panel/request`, `tool/call`, `contrib/request` and any
//! other request a caller sends. The lifecycle frames do not, because their
//! activation is not (or no longer) current when they are written: a
//! resident extension's handshake runs before it is published, a migration
//! run is never published, and draining follows the revocation. So
//! `initialize`, `settings/migrate`, `shutdown`, every notification
//! (`initialized`, `exit`, `$/cancelRequest`, `event/deliver`, …) and every
//! response are written without a commit, and nothing on a
//! [`RunMode::Migrate`] connection commits.
//!
//! # In-flight items
//!
//! A written request keeps its `FrameWrite` guard until it settles (answer,
//! timeout, cancellation, revocation, close): revocation finds written
//! requests through it. Every inbound call being served registers an
//! `Other("inbound-call")` item whose cancellation fires the call's
//! `CallContext::cancel`. An idle connection therefore registers nothing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use codeg_extension::api::logging::LogLevel;
use codeg_extension::cli_wire::LogSource;
use codeg_extension::gate::{CommitError, InFlightGuard, InFlightKind, RevocationGate};
use codeg_extension::ids::ActivationRef;
use codeg_extension::protocol::{
    encode_line_with_limit, CancelParams, FrameError, JsonRpcVersion, LineDecoder, Message,
    Notification, Request, RequestId, Response, CANCEL_REQUEST, EXIT, HOOK_RUN, INITIALIZE,
    SETTINGS_MIGRATE, SHUTDOWN,
};
use codeg_extension::runtime::{
    CallCompleter, CallContext, CallSurface, InboundDispatcher, PendingCall, RequestOptions,
    RunMode, RuntimeHandle,
};
use codeg_extension::ExtError;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore, TryAcquireError};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::process::LogSink;

/// Bytes read from stdout at a time.
const READ_CHUNK: usize = 64 * 1024;

/// Notifications from the extension waiting for the dispatcher. The reader
/// never waits: beyond this they are dropped (and a log line written).
const NOTIFICATION_QUEUE: usize = 1024;

/// How long closing stdin may take once the writer stops.
const STDIN_CLOSE_LIMIT: Duration = Duration::from_secs(1);

/// The limits of one connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RpcLimits {
    /// Host API calls from the extension served at once (32).
    pub max_in_flight_inbound: usize,
    /// Host API calls from the extension waiting for a slot (256); beyond
    /// that they are answered `rate_limited`.
    pub max_queued_inbound: usize,
    /// Frames waiting for the writer (256); beyond that `notify` and
    /// `reserve_call` fail `rate_limited` and `request` waits.
    pub max_queued_outbound: usize,
    /// The longest message in either direction (4 MB).
    pub max_message_bytes: usize,
}

impl Default for RpcLimits {
    fn default() -> Self {
        Self {
            max_in_flight_inbound: codeg_extension::protocol::MAX_IN_FLIGHT_CALLS,
            max_queued_inbound: codeg_extension::protocol::MAX_QUEUED_CALLS,
            max_queued_outbound: codeg_extension::protocol::MAX_QUEUED_CALLS,
            max_message_bytes: codeg_extension::protocol::MAX_MESSAGE_BYTES,
        }
    }
}

/// The process's pipes, as `ProcessAttachment` hands them over.
pub struct RpcIo {
    /// The process's stdin: frames out.
    pub stdin: Box<dyn AsyncWrite + Send + Unpin>,
    /// The process's stdout: frames in.
    pub stdout: Box<dyn AsyncRead + Send + Unpin>,
}

impl std::fmt::Debug for RpcIo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcIo").finish_non_exhaustive()
    }
}

/// What a connection needs.
pub struct RpcDeps {
    /// The host's revocation gate ("started writing" commits).
    pub gate: Arc<RevocationGate>,
    /// Where host API calls from the extension go (the gateway).
    pub dispatcher: Arc<dyn InboundDispatcher>,
    /// Where protocol trouble is logged for the extension's log view
    /// (unparsable lines, oversized messages).
    pub logs: Arc<dyn LogSink>,
    /// The limits.
    pub limits: RpcLimits,
}

// ---------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------

/// One frame on its way to stdin.
struct Frame {
    /// The encoded line, `\n` included (empty for [`FrameKind::Finish`]).
    bytes: Vec<u8>,
    kind: FrameKind,
    /// The outbound queue slot the frame holds until the writer takes it;
    /// `None` for frames that must never be refused (responses,
    /// `$/cancelRequest`, `exit`).
    slot: Option<OwnedSemaphorePermit>,
}

enum FrameKind {
    /// A host → extension request: settled, and maybe committed, by the
    /// writer before it is written.
    Request {
        id: RequestId,
        /// Whether "started writing" is committed through the gate.
        gated: bool,
    },
    /// A notification or a response.
    Other,
    /// Everything queued before has been written: close stdin, then the
    /// connection (draining).
    Finish { reason: String },
}

/// A host → extension request that has not settled yet.
struct Outbound {
    method: String,
    completer: CallCompleter,
    /// Whether the writer has started writing it (then a cancellation is
    /// followed by `$/cancelRequest`).
    written: bool,
    /// The `FrameWrite` item, from the commit until the request settles.
    guard: Option<InFlightGuard>,
    /// Fired when the request settles; ends its watcher.
    done: CancellationToken,
}

/// The tokens the watcher of a written request needs.
struct Marked {
    call_cancel: CancellationToken,
    done: CancellationToken,
}

/// Why the writer skips a request frame.
enum Skip {
    /// Already settled (answered early, failed by draining or closing).
    Gone,
    /// The caller cancelled it before it was written.
    Cancelled,
}

#[derive(Default)]
struct State {
    closed: bool,
    close_reason: Option<String>,
    pending: HashMap<RequestId, Outbound>,
    /// Calls from the extension being served or waiting, by their id: the
    /// cancellation token of each one's `CallContext`.
    inbound: HashMap<RequestId, CancellationToken>,
}

/// A notification from the extension on its way to the dispatcher.
struct InboundNote {
    ctx: CallContext,
    method: String,
    params: Value,
}

/// What the connection's tasks share with the handle.
struct Shared {
    activation: ActivationRef,
    mode: RunMode,
    gate: Arc<RevocationGate>,
    dispatcher: Arc<dyn InboundDispatcher>,
    logs: Arc<dyn LogSink>,
    limits: RpcLimits,
    /// The single FIFO the writer drains.
    frames: mpsc::UnboundedSender<Frame>,
    /// Bounds the frames callers queue (`max_queued_outbound`).
    outbound_slots: Arc<Semaphore>,
    /// Bounds the inbound calls served at once (`max_in_flight_inbound`).
    inbound_slots: Arc<Semaphore>,
    /// Inbound calls served or waiting for a slot.
    inbound_count: AtomicUsize,
    next_id: AtomicI64,
    state: Mutex<State>,
    /// Fired once the connection is closed.
    closed: CancellationToken,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every critical section leaves the maps consistent, so a poisoned lock
    // is recovered rather than propagated.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `params` member for `params`: left out when there are none.
fn params_member(params: Value) -> Option<Value> {
    if params.is_null() {
        None
    } else {
        Some(params)
    }
}

fn deadline_after(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout)
        .unwrap_or_else(|| now + Duration::from_secs(60 * 60 * 24 * 365))
}

async fn cancelled(token: Option<&CancellationToken>) {
    match token {
        Some(token) => token.cancelled().await,
        None => std::future::pending::<()>().await,
    }
}

fn timeout_error(method: &str, timeout: Duration) -> ExtError {
    ExtError::timeout(format!(
        "the extension did not answer {method} within {} ms",
        timeout.as_millis()
    ))
}

fn cancelled_error(method: &str) -> ExtError {
    ExtError::unavailable(format!("{method} was cancelled"))
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn log(&self, level: LogLevel, message: &str) {
        self.logs
            .append(&self.activation.instance, level, LogSource::Host, message);
    }

    /// The error for anything asked of a closed connection.
    fn closed_error(&self) -> ExtError {
        let reason = self.lock().close_reason.clone();
        match reason {
            Some(reason) => ExtError::unavailable(format!(
                "extension {} is not running: {reason}",
                self.activation.instance
            )),
            None => ExtError::unavailable(format!(
                "extension {} is not running",
                self.activation.instance
            )),
        }
    }

    /// The error for requests of a revoked activation ("the extension was
    /// disabled").
    fn disabled_error(&self) -> ExtError {
        ExtError::unavailable(format!(
            "extension {} was disabled or reloaded (activation {} is no longer active)",
            self.activation.instance, self.activation.activation
        ))
    }

    /// Whether a request for `method` commits "started writing" (see the
    /// module docs).
    fn is_gated(&self, method: &str) -> bool {
        self.mode == RunMode::Normal
            && method != INITIALIZE
            && method != SETTINGS_MIGRATE
            && method != SHUTDOWN
    }

    fn encode(&self, message: &Message) -> Result<Vec<u8>, ExtError> {
        encode_line_with_limit(message, self.limits.max_message_bytes).map_err(ExtError::from)
    }

    /// A queue slot for a frame that may be refused when the queue is full.
    fn try_slot(&self) -> Result<OwnedSemaphorePermit, ExtError> {
        Arc::clone(&self.outbound_slots)
            .try_acquire_owned()
            .map_err(|error| match error {
                TryAcquireError::NoPermits => ExtError::rate_limited(format!(
                    "too many messages are queued for extension {} (at most {})",
                    self.activation.instance, self.limits.max_queued_outbound
                )),
                TryAcquireError::Closed => self.closed_error(),
            })
    }

    /// Queues `frame` unless the connection is closed.
    fn push(&self, frame: Frame) -> Result<(), ExtError> {
        let state = self.lock();
        if state.closed {
            drop(state);
            return Err(self.closed_error());
        }
        let sent = self.frames.send(frame).is_ok();
        drop(state);
        if sent {
            Ok(())
        } else {
            Err(self.closed_error())
        }
    }

    /// Queues a frame that holds no slot (responses, `$/cancelRequest`,
    /// `exit`).
    fn push_control(&self, message: &Message) -> Result<(), ExtError> {
        let bytes = self.encode(message)?;
        self.push(Frame {
            bytes,
            kind: FrameKind::Other,
            slot: None,
        })
    }

    /// Queues a request and registers it as pending. Synchronous; never
    /// calls the gate (it runs inside gate effects).
    fn enqueue_request(
        &self,
        method: &str,
        params: Value,
        slot: Option<OwnedSemaphorePermit>,
    ) -> Result<PendingCall, ExtError> {
        let id = RequestId::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let message = Message::Request(Request {
            jsonrpc: JsonRpcVersion,
            id: id.clone(),
            method: method.to_owned(),
            params: params_member(params),
        });
        let bytes = self.encode(&message)?;
        let (pending, completer) = PendingCall::new(CancellationToken::new());
        let frame = Frame {
            bytes,
            kind: FrameKind::Request {
                id: id.clone(),
                gated: self.is_gated(method),
            },
            slot,
        };
        let mut state = self.lock();
        if state.closed {
            drop(state);
            return Err(self.closed_error());
        }
        // Registered before the writer can see the frame: it looks the
        // request up under this same lock.
        state.pending.insert(
            id.clone(),
            Outbound {
                method: method.to_owned(),
                completer,
                written: false,
                guard: None,
                done: CancellationToken::new(),
            },
        );
        if self.frames.send(frame).is_err() {
            state.pending.remove(&id);
            drop(state);
            return Err(self.closed_error());
        }
        Ok(pending)
    }

    fn take_pending(&self, id: &RequestId) -> Option<Outbound> {
        self.lock().pending.remove(id)
    }

    /// Settles a pending request. `false` when it is not pending (a late or
    /// unknown answer).
    fn settle(&self, id: &RequestId, result: Result<Value, ExtError>) -> bool {
        let Some(entry) = self.take_pending(id) else {
            return false;
        };
        entry.done.cancel();
        let _ = entry.completer.complete(result);
        drop(entry.guard);
        true
    }

    /// Gives up on a pending request: a written one is followed by
    /// `$/cancelRequest` on the same FIFO; the caller gets `error`; a late
    /// answer is dropped.
    fn abandon(&self, id: &RequestId, error: ExtError) {
        let Some(entry) = self.take_pending(id) else {
            return;
        };
        entry.done.cancel();
        if entry.written {
            self.send_cancel(id);
        }
        let _ = entry.completer.complete(Err(error));
        drop(entry.guard);
    }

    fn send_cancel(&self, id: &RequestId) {
        let message = match Notification::new(CANCEL_REQUEST, CancelParams { id: id.clone() }) {
            Ok(notification) => Message::Notification(notification),
            Err(_) => return,
        };
        // Fails only when the connection is closed, and then the process no
        // longer reads anything.
        let _ = self.push_control(&message);
    }

    /// Settles every request the writer has not started writing yet with
    /// `unavailable` (draining). Their frames are skipped when reached.
    fn fail_queued(&self, reason: &str) {
        let mut unwritten: Vec<Outbound> = Vec::new();
        {
            let mut state = self.lock();
            let ids: Vec<RequestId> = state
                .pending
                .iter()
                .filter(|(_, entry)| !entry.written)
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                if let Some(entry) = state.pending.remove(&id) {
                    unwritten.push(entry);
                }
            }
        }
        for entry in unwritten {
            entry.done.cancel();
            let _ = entry
                .completer
                .complete(Err(ExtError::unavailable(reason.to_owned())));
            drop(entry.guard);
        }
    }

    /// Whether a `hook/run` this connection wrote is unanswered.
    fn in_hook(&self) -> bool {
        self.lock()
            .pending
            .values()
            .any(|entry| entry.written && entry.method == HOOK_RUN)
    }

    fn close(&self, reason: &str) {
        let (pending, inbound) = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            state.closed = true;
            state.close_reason = Some(reason.to_owned());
            (
                std::mem::take(&mut state.pending),
                std::mem::take(&mut state.inbound),
            )
        };
        self.closed.cancel();
        self.outbound_slots.close();
        self.inbound_slots.close();
        for (_, entry) in pending {
            entry.done.cancel();
            let _ = entry
                .completer
                .complete(Err(ExtError::unavailable(reason.to_owned())));
            drop(entry.guard);
        }
        for (_, cancel) in inbound {
            cancel.cancel();
        }
    }

    // -- the writer's side of a request ------------------------------------

    /// Marks a queued request "started writing" (under the gate's read lock
    /// when gated: this is the effect).
    fn mark_written(&self, id: &RequestId) -> Result<Marked, Skip> {
        let mut state = self.lock();
        match state.pending.get_mut(id) {
            None => Err(Skip::Gone),
            Some(entry) if entry.completer.is_cancelled() => Err(Skip::Cancelled),
            Some(entry) => {
                entry.written = true;
                Ok(Marked {
                    call_cancel: entry.completer.cancellation().clone(),
                    done: entry.done.clone(),
                })
            }
        }
    }

    fn keep_guard(&self, id: &RequestId, guard: InFlightGuard) {
        let leftover = {
            let mut state = self.lock();
            match state.pending.get_mut(id) {
                Some(entry) => {
                    entry.guard = Some(guard);
                    None
                }
                None => Some(guard),
            }
        };
        // Settled meanwhile (closed): the item ends here, outside the lock.
        drop(leftover);
    }

    /// A request frame the writer skips: settles it when the caller
    /// cancelled it; a request already settled needs nothing.
    fn drop_unwritten(&self, id: &RequestId, skip: Skip) {
        if matches!(skip, Skip::Cancelled) {
            self.settle(
                id,
                Err(ExtError::unavailable(
                    "the call was cancelled before it was sent",
                )),
            );
        }
    }

    /// Decides, right before writing a request frame, whether it is written:
    /// commits "started writing" through the gate when the request is gated
    /// (the effect only marks it; nothing waits under the gate). Returns
    /// `false` when the frame is to be dropped; the request is then settled.
    /// Never called while holding `state`.
    fn start_writing(self: &Arc<Self>, id: &RequestId, gated: bool) -> bool {
        if !gated {
            return match self.mark_written(id) {
                Ok(marked) => {
                    self.watch_written(id.clone(), marked, None);
                    true
                }
                Err(skip) => {
                    self.drop_unwritten(id, skip);
                    false
                }
            };
        }
        let committed = self.gate.commit(
            std::slice::from_ref(&self.activation),
            InFlightKind::FrameWrite,
            |ticket| {
                self.mark_written(id)
                    .map(|marked| (marked, ticket.cancellation().clone()))
            },
        );
        match committed {
            Ok(committed) => {
                let ((marked, revoked), guard) = committed.into_parts();
                self.keep_guard(id, guard);
                self.watch_written(id.clone(), marked, Some(revoked));
                true
            }
            Err(CommitError::Revoked { .. }) => {
                self.settle(id, Err(self.disabled_error()));
                false
            }
            Err(CommitError::Effect(skip)) => {
                self.drop_unwritten(id, skip);
                false
            }
        }
    }

    /// Watches a written request until it settles: the caller's
    /// cancellation (timeout, `RequestOptions::cancel`, a dropped
    /// `PendingCall`) and the activation's revocation both abandon it,
    /// which queues `$/cancelRequest` behind the request's own frame.
    fn watch_written(
        self: &Arc<Self>,
        id: RequestId,
        marked: Marked,
        revoked: Option<CancellationToken>,
    ) {
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            let revocation = async move {
                match revoked {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                biased;
                _ = marked.done.cancelled() => {}
                _ = shared.closed.cancelled() => {}
                _ = marked.call_cancel.cancelled() => {
                    shared.abandon(&id, ExtError::unavailable("the call was cancelled"));
                }
                _ = revocation => {
                    let error = shared.disabled_error();
                    shared.abandon(&id, error);
                }
            }
        });
    }

    // -- the reader's side -------------------------------------------------

    fn handle_line(
        self: &Arc<Self>,
        line: Result<Vec<u8>, FrameError>,
        notes: &mpsc::Sender<InboundNote>,
    ) {
        let bytes = match line {
            Ok(bytes) => bytes,
            Err(error) => {
                self.log(
                    LogLevel::Warn,
                    &format!("skipped a line on stdout: {error}"),
                );
                return;
            }
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(error) => {
                self.log(
                    LogLevel::Warn,
                    &format!(
                        "skipped a line on stdout that is not JSON ({error}); stdout carries \
                         protocol messages only, write logs to stderr"
                    ),
                );
                return;
            }
        };
        let message = match Message::from_value(value) {
            Ok(message) => message,
            Err(error) => {
                self.log(
                    LogLevel::Warn,
                    &format!("skipped a line on stdout that is not a protocol message: {error}"),
                );
                return;
            }
        };
        match message {
            Message::Response(response) => self.on_response(response),
            Message::Request(request) => self.on_request(request),
            Message::Notification(notification) => self.on_notification(notification, notes),
        }
    }

    fn on_response(&self, response: Response) {
        let Response { id, outcome } = response;
        match id {
            Some(id) => {
                if !self.settle(&id, outcome) {
                    self.log(
                        LogLevel::Debug,
                        &format!("dropped a late answer to request {id} (cancelled, timed out or unknown)"),
                    );
                }
            }
            None => {
                let detail = match outcome {
                    Err(error) => error.to_string(),
                    Ok(_) => "a result".to_owned(),
                };
                self.log(
                    LogLevel::Warn,
                    &format!("the extension answered without a request id: {detail}"),
                );
            }
        }
    }

    fn on_request(self: &Arc<Self>, request: Request) {
        let Request {
            id, method, params, ..
        } = request;
        let limit = self
            .limits
            .max_in_flight_inbound
            .saturating_add(self.limits.max_queued_inbound);
        // Only this (the reader) adds to the count, so checking and adding
        // need no lock.
        if self.inbound_count.load(Ordering::Acquire) >= limit {
            self.respond(
                id,
                Err(ExtError::rate_limited(format!(
                    "too many host calls in flight (at most {} running and {} waiting)",
                    self.limits.max_in_flight_inbound, self.limits.max_queued_inbound
                ))),
            );
            return;
        }
        // The context is fixed when the call arrives: whether a hook is
        // outstanding now, never what the params claim.
        let in_hook = self.in_hook();
        let cancel = CancellationToken::new();
        let registered = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            if state.inbound.contains_key(&id) {
                false
            } else {
                state.inbound.insert(id.clone(), cancel.clone());
                true
            }
        };
        if !registered {
            self.respond(
                id.clone(),
                Err(ExtError::invalid_request(format!(
                    "request id {id} is already in use by a call in flight"
                ))),
            );
            return;
        }
        let ctx = CallContext {
            activation: self.activation.clone(),
            surface: CallSurface::Process,
            frame: None,
            in_hook,
            mode: self.mode,
            cancel,
        };
        self.inbound_count.fetch_add(1, Ordering::AcqRel);
        tokio::spawn(Arc::clone(self).serve_inbound(
            id,
            method,
            params.unwrap_or(Value::Null),
            ctx,
        ));
    }

    async fn serve_inbound(
        self: Arc<Self>,
        id: RequestId,
        method: String,
        params: Value,
        ctx: CallContext,
    ) {
        let result = self.run_inbound(&method, params, ctx).await;
        self.lock().inbound.remove(&id);
        self.inbound_count.fetch_sub(1, Ordering::AcqRel);
        self.respond(id, result);
    }

    async fn run_inbound(
        &self,
        method: &str,
        params: Value,
        ctx: CallContext,
    ) -> Result<Value, ExtError> {
        let cancel = ctx.cancel.clone();
        let _slot = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled_error(method)),
            slot = Arc::clone(&self.inbound_slots).acquire_owned() => match slot {
                Ok(slot) => slot,
                Err(_) => return Err(self.closed_error()),
            },
        };
        // Registered while it runs, so a revocation cancels it and waits for
        // it; not on a migration run, whose activation is never published.
        let (revoked, _guard) = if self.mode == RunMode::Normal {
            let committed = self.gate.commit(
                std::slice::from_ref(&self.activation),
                InFlightKind::Other("inbound-call"),
                |ticket| Ok::<_, ExtError>(ticket.cancellation().clone()),
            );
            match committed {
                Ok(committed) => {
                    let (revoked, guard) = committed.into_parts();
                    (revoked, Some(guard))
                }
                Err(_) => return Err(self.disabled_error()),
            }
        } else {
            (CancellationToken::new(), None)
        };
        let mut dispatch = self.dispatcher.dispatch(ctx, method, params);
        let mut forwarded = false;
        loop {
            tokio::select! {
                result = &mut dispatch => return result,
                _ = revoked.cancelled(), if !forwarded => {
                    // The call winds down and answers; the item ends then.
                    forwarded = true;
                    cancel.cancel();
                }
            }
        }
    }

    /// Queues the answer to an inbound call (no commit, no slot).
    fn respond(&self, id: RequestId, result: Result<Value, ExtError>) {
        let reply_id = id.clone();
        let response = match result {
            Ok(value) => Response::success(id, value).unwrap_or_else(|error| {
                Response::failure(
                    Some(reply_id.clone()),
                    ExtError::internal(format!("the result could not be serialized: {error}")),
                )
            }),
            Err(error) => Response::failure(Some(id), error),
        };
        match self.encode(&Message::Response(response)) {
            Ok(bytes) => {
                let _ = self.push(Frame {
                    bytes,
                    kind: FrameKind::Other,
                    slot: None,
                });
            }
            Err(error) => {
                // Too large: answer with the error instead.
                let _ =
                    self.push_control(&Message::Response(Response::failure(Some(reply_id), error)));
            }
        }
    }

    fn on_notification(&self, notification: Notification, notes: &mpsc::Sender<InboundNote>) {
        let Notification { method, params, .. } = notification;
        if method == CANCEL_REQUEST {
            let target = params
                .and_then(|params| serde_json::from_value::<CancelParams>(params).ok())
                .map(|params| params.id);
            match target {
                Some(id) => {
                    let token = self.lock().inbound.get(&id).cloned();
                    if let Some(token) = token {
                        token.cancel();
                    }
                }
                None => self.log(
                    LogLevel::Warn,
                    "ignored a $/cancelRequest without a readable id",
                ),
            }
            return;
        }
        let note = InboundNote {
            ctx: CallContext {
                activation: self.activation.clone(),
                surface: CallSurface::Process,
                frame: None,
                in_hook: self.in_hook(),
                mode: self.mode,
                cancel: CancellationToken::new(),
            },
            method,
            params: params.unwrap_or(Value::Null),
        };
        match notes.try_send(note) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(note)) => self.log(
                LogLevel::Warn,
                &format!(
                    "dropped the notification {}: {NOTIFICATION_QUEUE} are already waiting",
                    note.method
                ),
            ),
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

async fn write_frame<W: AsyncWrite + Unpin + ?Sized>(
    stdin: &mut W,
    bytes: &[u8],
) -> std::io::Result<()> {
    stdin.write_all(bytes).await?;
    stdin.flush().await
}

/// The single writer: takes frames in FIFO order; before a request frame it
/// decides (and for gated requests commits) "started writing"; writes with
/// no lock held.
async fn write_frames(
    shared: Arc<Shared>,
    mut frames: mpsc::UnboundedReceiver<Frame>,
    mut stdin: Box<dyn AsyncWrite + Send + Unpin>,
) {
    let mut finish: Option<String> = None;
    loop {
        let frame = tokio::select! {
            biased;
            _ = shared.closed.cancelled() => break,
            frame = frames.recv() => match frame {
                Some(frame) => frame,
                None => break,
            },
        };
        let Frame { bytes, kind, slot } = frame;
        // The frame left the queue: its slot is free again.
        drop(slot);
        match kind {
            FrameKind::Finish { reason } => {
                finish = Some(reason);
                break;
            }
            FrameKind::Request { id, gated } => {
                if !shared.start_writing(&id, gated) {
                    continue;
                }
            }
            FrameKind::Other => {}
        }
        let written = tokio::select! {
            biased;
            _ = shared.closed.cancelled() => break,
            written = write_frame(&mut stdin, &bytes) => written,
        };
        if let Err(error) = written {
            tracing::debug!(
                target: "codeg_lib::extensions::runtime",
                instance = %shared.activation.instance,
                "[extensions] could not write to an extension's stdin: {error}"
            );
            shared.close(&format!("could not write to the extension: {error}"));
            break;
        }
    }
    // Closing stdin tells the process the host is gone.
    let _ = tokio::time::timeout(STDIN_CLOSE_LIMIT, stdin.shutdown()).await;
    drop(stdin);
    if let Some(reason) = finish {
        shared.close(&reason);
    }
}

/// The single reader: splits stdout into lines and routes each message
/// without ever waiting for the dispatcher. Closes the connection when
/// stdout ends.
async fn read_frames(
    shared: Arc<Shared>,
    mut stdout: Box<dyn AsyncRead + Send + Unpin>,
    notes: mpsc::Sender<InboundNote>,
) {
    let limit = shared.limits.max_message_bytes;
    let mut decoder = LineDecoder::with_limit(limit);
    let mut buffer = vec![0_u8; READ_CHUNK];
    let reason = loop {
        let read = tokio::select! {
            biased;
            _ = shared.closed.cancelled() => return,
            read = stdout.read(&mut buffer) => read,
        };
        match read {
            Ok(0) => {
                let decoder = std::mem::replace(&mut decoder, LineDecoder::with_limit(limit));
                if let Some(line) = decoder.finish() {
                    shared.handle_line(line, &notes);
                }
                break "the extension's stdout ended".to_owned();
            }
            Ok(read) => {
                for line in decoder.push(&buffer[..read]) {
                    shared.handle_line(line, &notes);
                }
            }
            Err(error) => break format!("could not read the extension's stdout: {error}"),
        }
    };
    shared.close(&reason);
}

/// Hands notifications to the dispatcher one at a time, in arrival order.
/// Ends once the reader is gone and the queue is empty.
async fn deliver_notifications(shared: Arc<Shared>, mut notes: mpsc::Receiver<InboundNote>) {
    while let Some(note) = notes.recv().await {
        shared
            .dispatcher
            .notify(note.ctx, &note.method, note.params)
            .await;
    }
}

// ---------------------------------------------------------------------------
// The connection
// ---------------------------------------------------------------------------

/// One live connection, bound to one activation; the `RuntimeHandle` the
/// rest of the host uses. Dropping the last handle closes it.
pub struct RpcConnection {
    activation: ActivationRef,
    mode: RunMode,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for RpcConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcConnection")
            .field("activation", &self.activation)
            .field("mode", &self.mode)
            .field("open", &!self.shared.closed.is_cancelled())
            .finish()
    }
}

impl RpcConnection {
    /// Starts the reader and writer tasks over `io` for `activation` running
    /// in `mode`. Must run inside a Tokio runtime. The handshake is not part
    /// of this ([`super::transport::handshake`]).
    ///
    /// Errors: `internal` outside a Tokio runtime.
    pub fn open(
        activation: ActivationRef,
        mode: RunMode,
        io: RpcIo,
        deps: RpcDeps,
    ) -> Result<Arc<Self>, ExtError> {
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| ExtError::internal("the extension transport needs a Tokio runtime"))?;
        let RpcIo { stdin, stdout } = io;
        let RpcDeps {
            gate,
            dispatcher,
            logs,
            limits,
        } = deps;
        let (frames, frame_rx) = mpsc::unbounded_channel();
        let (notes, notes_rx) = mpsc::channel(NOTIFICATION_QUEUE);
        let shared = Arc::new(Shared {
            activation: activation.clone(),
            mode,
            gate,
            dispatcher,
            logs,
            limits,
            frames,
            outbound_slots: Arc::new(Semaphore::new(limits.max_queued_outbound.max(1))),
            inbound_slots: Arc::new(Semaphore::new(limits.max_in_flight_inbound.max(1))),
            inbound_count: AtomicUsize::new(0),
            next_id: AtomicI64::new(1),
            state: Mutex::new(State::default()),
            closed: CancellationToken::new(),
        });
        runtime.spawn(write_frames(Arc::clone(&shared), frame_rx, stdin));
        runtime.spawn(read_frames(Arc::clone(&shared), stdout, notes));
        runtime.spawn(deliver_notifications(Arc::clone(&shared), notes_rx));
        Ok(Arc::new(Self {
            activation,
            mode,
            shared,
        }))
    }

    /// The process's mode.
    pub fn mode(&self) -> RunMode {
        self.mode
    }

    /// Whether a `hook/run` request is outstanding (inbound calls are "in a
    /// hook" then).
    pub fn in_hook(&self) -> bool {
        self.shared.in_hook()
    }

    /// How many host → extension requests are unanswered.
    pub fn pending_requests(&self) -> usize {
        self.shared.lock().pending.len()
    }

    /// How many host API calls from the extension are being served or wait.
    pub fn inbound_calls(&self) -> usize {
        self.shared.inbound_count.load(Ordering::Acquire)
    }

    /// Closes the connection: no new frames are accepted, every pending
    /// request is settled `unavailable` with `reason`, both tasks end and
    /// stdin is closed. Idempotent; synchronous.
    pub fn close(&self, reason: &str) {
        self.shared.close(reason);
    }

    /// Completes when the connection is closed (by [`RpcConnection::close`],
    /// or because stdout reached its end). Cancel safe.
    pub async fn closed(&self) {
        self.shared.closed.cancelled().await;
    }

    /// Draining, step 1: settles every request not yet being written with
    /// `unavailable` (`reason`); their frames are never written.
    pub(super) fn fail_queued(&self, reason: &str) {
        self.shared.fail_queued(reason);
    }

    /// Draining: queues `exit`, which is never refused for a full queue.
    pub(super) fn send_exit(&self) -> Result<(), ExtError> {
        self.shared
            .push_control(&Message::Notification(Notification {
                jsonrpc: JsonRpcVersion,
                method: EXIT.to_owned(),
                params: None,
            }))
    }

    /// Draining, last step: once everything queued so far is written, the
    /// writer closes stdin and then the connection (with `reason`).
    pub(super) fn finish(&self, reason: &str) {
        let _ = self.shared.push(Frame {
            bytes: Vec::new(),
            kind: FrameKind::Finish {
                reason: reason.to_owned(),
            },
            slot: None,
        });
    }
}

impl Drop for RpcConnection {
    fn drop(&mut self) {
        self.shared.close("the connection was dropped");
    }
}

#[async_trait]
impl RuntimeHandle for RpcConnection {
    fn activation(&self) -> &ActivationRef {
        &self.activation
    }

    fn is_open(&self) -> bool {
        !self.shared.closed.is_cancelled()
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        options: RequestOptions,
    ) -> Result<Value, ExtError> {
        let RequestOptions { timeout, cancel } = options;
        let deadline = deadline_after(timeout);
        // `RpcLimits`: a full queue makes `request` wait (within its time).
        let slot = tokio::select! {
            biased;
            slot = Arc::clone(&self.shared.outbound_slots).acquire_owned() => match slot {
                Ok(slot) => slot,
                Err(_) => return Err(self.shared.closed_error()),
            },
            _ = cancelled(cancel.as_ref()) => return Err(cancelled_error(method)),
            _ = tokio::time::sleep_until(deadline) => return Err(timeout_error(method, timeout)),
        };
        let mut pending = self.shared.enqueue_request(method, params, Some(slot))?;
        let call = pending.cancellation().clone();
        tokio::select! {
            biased;
            result = &mut pending => result,
            _ = cancelled(cancel.as_ref()) => {
                // The watcher of a written request sends `$/cancelRequest`;
                // an unwritten one is dropped by the writer.
                call.cancel();
                Err(cancelled_error(method))
            }
            _ = tokio::time::sleep_until(deadline) => {
                call.cancel();
                Err(timeout_error(method, timeout))
            }
        }
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), ExtError> {
        let slot = self.shared.try_slot()?;
        let message = Message::Notification(Notification {
            jsonrpc: JsonRpcVersion,
            method: method.to_owned(),
            params: params_member(params),
        });
        let bytes = self.shared.encode(&message)?;
        self.shared.push(Frame {
            bytes,
            kind: FrameKind::Other,
            slot: Some(slot),
        })
    }

    fn reserve_call(&self, method: &str, params: Value) -> Result<PendingCall, ExtError> {
        // Synchronous and gate-free: P2 calls it inside a gate effect.
        let slot = self.shared.try_slot()?;
        self.shared.enqueue_request(method, params, Some(slot))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use codeg_extension::api::logging::LogLevel;
    use codeg_extension::cli_wire::LogSource;
    use codeg_extension::gate::{ExpectedActivation, InFlightKind, RevocationGate};
    use codeg_extension::ids::{ActivationRef, InstanceId};
    use codeg_extension::protocol::{CANCEL_REQUEST, HOOK_RUN, INITIALIZE, INITIALIZED};
    use codeg_extension::runtime::{CallSurface, RequestOptions, RunMode, RuntimeHandle};
    use codeg_extension::testing::{activation, FakeDispatcher, Reply};
    use codeg_extension::{ExtError, ExtErrorCode};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
    use tokio_util::sync::CancellationToken;

    use super::{RpcConnection, RpcDeps, RpcIo, RpcLimits};
    use crate::extensions::runtime::process::LogSink;

    #[derive(Default)]
    struct RecordingLogs {
        lines: Mutex<Vec<(LogLevel, String)>>,
    }

    impl RecordingLogs {
        fn lines(&self) -> Vec<(LogLevel, String)> {
            self.lines.lock().expect("logs").clone()
        }

        fn mentions(&self, text: &str) -> bool {
            self.lines().iter().any(|(_, line)| line.contains(text))
        }
    }

    impl LogSink for RecordingLogs {
        fn append(
            &self,
            _instance: &InstanceId,
            level: LogLevel,
            _source: LogSource,
            message: &str,
        ) {
            self.lines
                .lock()
                .expect("logs")
                .push((level, message.to_owned()));
        }
    }

    /// The extension's end of the pipes: reads what the host writes to
    /// stdin, writes what the host reads from stdout.
    struct FakeExtension {
        stdin: BufReader<DuplexStream>,
        stdout: DuplexStream,
    }

    impl FakeExtension {
        async fn next(&mut self) -> Value {
            let mut line = String::new();
            let read = self.stdin.read_line(&mut line).await.expect("read stdin");
            assert!(read > 0, "the host closed stdin");
            serde_json::from_str(&line).expect("a JSON line")
        }

        async fn at_eof(&mut self) -> bool {
            let mut line = String::new();
            matches!(self.stdin.read_line(&mut line).await, Ok(0))
        }

        async fn send_raw(&mut self, bytes: &[u8]) {
            self.stdout.write_all(bytes).await.expect("write stdout");
        }

        async fn send(&mut self, message: Value) {
            let mut bytes = serde_json::to_vec(&message).expect("encode");
            bytes.push(b'\n');
            self.send_raw(&bytes).await;
        }

        async fn answer(&mut self, id: &Value, result: Value) {
            self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                .await;
        }
    }

    struct Setup {
        connection: Arc<RpcConnection>,
        ext: FakeExtension,
        logs: Arc<RecordingLogs>,
        gate: Arc<RevocationGate>,
        dispatcher: Arc<FakeDispatcher>,
        activation: ActivationRef,
    }

    fn setup(mode: RunMode, publish: bool, stdin_buffer: usize, limits: RpcLimits) -> Setup {
        let activation = activation("acme.board", "a1");
        let gate = Arc::new(RevocationGate::new());
        if publish {
            gate.publish(activation.clone(), || Ok::<(), ExtError>(()))
                .expect("publish");
        }
        let dispatcher = FakeDispatcher::new();
        let logs = Arc::new(RecordingLogs::default());
        let (host_stdin, ext_stdin) = tokio::io::duplex(stdin_buffer);
        let (ext_stdout, host_stdout) = tokio::io::duplex(64 * 1024);
        let connection = RpcConnection::open(
            activation.clone(),
            mode,
            RpcIo {
                stdin: Box::new(host_stdin),
                stdout: Box::new(host_stdout),
            },
            RpcDeps {
                gate: Arc::clone(&gate),
                dispatcher: dispatcher.clone(),
                logs: logs.clone(),
                limits,
            },
        )
        .expect("open");
        Setup {
            connection,
            ext: FakeExtension {
                stdin: BufReader::new(ext_stdin),
                stdout: ext_stdout,
            },
            logs,
            gate,
            dispatcher,
            activation,
        }
    }

    fn normal() -> Setup {
        setup(RunMode::Normal, true, 64 * 1024, RpcLimits::default())
    }

    fn spawn_request(
        connection: &Arc<RpcConnection>,
        method: &'static str,
        params: Value,
        options: RequestOptions,
    ) -> tokio::task::JoinHandle<Result<Value, ExtError>> {
        let connection = Arc::clone(connection);
        tokio::spawn(async move { connection.request(method, params, options).await })
    }

    /// Lets the other tasks run until `condition` holds (no sleeping).
    async fn until(mut condition: impl FnMut() -> bool) {
        for _ in 0..100_000 {
            if condition() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the condition never held");
    }

    fn error_code(response: &Value) -> i64 {
        response["error"]["code"].as_i64().expect("an error code")
    }

    fn thirty_seconds() -> RequestOptions {
        RequestOptions::with_timeout(Duration::from_secs(30))
    }

    #[tokio::test]
    async fn runtime_rpc_request_and_response_over_ndjson() {
        let mut s = normal();
        let task = spawn_request(
            &s.connection,
            "panel/request",
            json!({ "name": "rows" }),
            thirty_seconds(),
        );
        let request = s.ext.next().await;
        assert_eq!(request["jsonrpc"], "2.0");
        assert!(request["id"].is_i64());
        assert_eq!(request["method"], "panel/request");
        assert_eq!(request["params"], json!({ "name": "rows" }));
        // Written: its "started writing" item lives until it settles.
        assert_eq!(s.gate.in_flight(&s.activation), 1);
        assert_eq!(s.connection.pending_requests(), 1);

        s.ext.answer(&request["id"], json!({ "rows": 2 })).await;
        let answer = task.await.expect("join");
        assert_eq!(answer, Ok(json!({ "rows": 2 })));
        assert_eq!(s.connection.pending_requests(), 0);
        until(|| s.gate.in_flight(&s.activation) == 0).await;
    }

    #[tokio::test]
    async fn runtime_rpc_oversized_and_unparsable_lines_are_logged_and_skipped() {
        let mut s = normal();
        let pending = s
            .connection
            .reserve_call("panel/request", json!({}))
            .expect("queued");
        let request = s.ext.next().await;

        let mut oversized = vec![b'x'; 5 * 1024 * 1024];
        oversized.push(b'\n');
        s.ext.send_raw(&oversized).await;
        s.ext.send_raw(b"this is not json\n").await;
        s.ext.answer(&request["id"], json!("ok")).await;

        assert_eq!(pending.await, Ok(json!("ok")));
        let warnings = s
            .logs
            .lines()
            .into_iter()
            .filter(|(level, _)| *level == LogLevel::Warn)
            .count();
        assert_eq!(warnings, 2, "{:?}", s.logs.lines());
        assert!(s.connection.is_open());
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_rpc_timeout_sends_cancel_request_and_fails_timeout() {
        let mut s = normal();
        let started = tokio::time::Instant::now();
        let task = spawn_request(
            &s.connection,
            HOOK_RUN,
            json!({}),
            RequestOptions::with_timeout(Duration::from_secs(3)),
        );
        let request = s.ext.next().await;
        assert_eq!(request["method"], HOOK_RUN);

        let error = task.await.expect("join").expect_err("times out");
        assert!(error.is(ExtErrorCode::Timeout), "{error}");
        assert!(started.elapsed() >= Duration::from_secs(3));

        let cancel = s.ext.next().await;
        assert_eq!(cancel["method"], CANCEL_REQUEST);
        assert_eq!(cancel["params"]["id"], request["id"]);
        assert!(cancel.get("id").is_none(), "a notification");
        until(|| s.connection.pending_requests() == 0).await;
        assert_eq!(s.gate.in_flight(&s.activation), 0);
    }

    #[tokio::test]
    async fn runtime_rpc_cancel_token_sends_cancel_request_and_fails_unavailable() {
        let mut s = normal();
        let token = CancellationToken::new();
        let task = spawn_request(
            &s.connection,
            "panel/request",
            json!({}),
            thirty_seconds().cancelled_by(token.clone()),
        );
        let request = s.ext.next().await;
        token.cancel();

        let error = task.await.expect("join").expect_err("cancelled");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
        let cancel = s.ext.next().await;
        assert_eq!(cancel["method"], CANCEL_REQUEST);
        assert_eq!(cancel["params"]["id"], request["id"]);

        // The answer comes anyway, late: dropped.
        s.ext.answer(&request["id"], json!("late")).await;
        until(|| s.logs.mentions("late answer")).await;
        assert_eq!(s.connection.pending_requests(), 0);
        assert_eq!(s.gate.in_flight(&s.activation), 0);
    }

    #[tokio::test]
    async fn runtime_rpc_inbound_cancel_request_cancels_the_dispatch() {
        let mut s = normal();
        s.dispatcher.set_reply("conversations/list", Reply::Hold);
        s.ext
            .send(
                json!({ "jsonrpc": "2.0", "id": 7, "method": "conversations/list", "params": {} }),
            )
            .await;
        until(|| s.dispatcher.calls().len() == 1).await;
        assert_eq!(s.connection.inbound_calls(), 1);
        // Registered with the gate while it is served.
        assert_eq!(s.gate.in_flight(&s.activation), 1);
        assert!(!s.dispatcher.calls()[0].context.cancel.is_cancelled());

        s.ext
            .send(json!({ "jsonrpc": "2.0", "method": "$/cancelRequest", "params": { "id": 7 } }))
            .await;
        let response = s.ext.next().await;
        assert_eq!(response["id"], 7);
        assert_eq!(error_code(&response), ExtErrorCode::Unavailable.code());
        assert!(s.dispatcher.calls()[0].context.cancel.is_cancelled());
        until(|| s.connection.inbound_calls() == 0).await;
        assert_eq!(s.gate.in_flight(&s.activation), 0);
    }

    #[tokio::test]
    async fn runtime_rpc_reader_never_waits_for_the_gateway() {
        let mut s = normal();
        s.dispatcher.set_reply("conversations/list", Reply::Hold);
        for id in 1..=32 {
            s.ext
                .send(json!({ "jsonrpc": "2.0", "id": id, "method": "conversations/list" }))
                .await;
        }
        until(|| s.dispatcher.calls().len() == 32).await;

        // A host request is still answered while all 32 calls are held.
        let pending = s
            .connection
            .reserve_call("panel/request", json!({}))
            .expect("queued");
        let request = s.ext.next().await;
        assert_eq!(request["method"], "panel/request");
        s.ext.answer(&request["id"], json!("served")).await;
        assert_eq!(pending.await, Ok(json!("served")));

        // And so is a cancellation.
        s.ext
            .send(json!({ "jsonrpc": "2.0", "method": "$/cancelRequest", "params": { "id": 1 } }))
            .await;
        let response = s.ext.next().await;
        assert_eq!(response["id"], 1);
        assert_eq!(error_code(&response), ExtErrorCode::Unavailable.code());
        s.connection.close("test over");
    }

    #[tokio::test]
    async fn runtime_rpc_inbound_backpressure_is_32_in_flight_and_256_queued() {
        let mut s = normal();
        s.dispatcher.set_reply("conversations/list", Reply::Hold);
        for id in 1..=289 {
            s.ext
                .send(json!({ "jsonrpc": "2.0", "id": id, "method": "conversations/list" }))
                .await;
        }
        // The 289th is refused at once; the held ones never answer.
        let response = s.ext.next().await;
        assert_eq!(response["id"], 289);
        assert_eq!(error_code(&response), ExtErrorCode::RateLimited.code());

        until(|| s.dispatcher.calls().len() == 32).await;
        assert_eq!(s.connection.inbound_calls(), 288);
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert_eq!(s.dispatcher.calls().len(), 32, "only 32 run at once");

        // Ending one lets one waiting call in.
        s.ext
            .send(json!({ "jsonrpc": "2.0", "method": "$/cancelRequest", "params": { "id": 1 } }))
            .await;
        let response = s.ext.next().await;
        assert_eq!(response["id"], 1);
        until(|| s.dispatcher.calls().len() == 33).await;
        assert_eq!(s.connection.inbound_calls(), 287);
        s.connection.close("test over");
    }

    #[tokio::test]
    async fn runtime_rpc_notifications_reach_the_dispatcher_in_order() {
        let mut s = normal();
        for n in 1..=3 {
            s.ext
                .send(json!({ "jsonrpc": "2.0", "method": "ui/panelPost", "params": { "n": n } }))
                .await;
        }
        until(|| s.dispatcher.notifications().len() == 3).await;
        let notifications = s.dispatcher.notifications();
        let params: Vec<Value> = notifications
            .iter()
            .map(|call| call.params.clone())
            .collect();
        assert_eq!(
            params,
            vec![json!({ "n": 1 }), json!({ "n": 2 }), json!({ "n": 3 })]
        );
        assert!(notifications
            .iter()
            .all(|call| call.method == "ui/panelPost" && call.context.activation == s.activation));
        assert!(s.dispatcher.calls().is_empty());
    }

    #[tokio::test]
    async fn runtime_rpc_single_writer_keeps_fifo_order() {
        let mut s = normal();
        s.connection
            .notify("event/deliver", json!({ "n": "a" }))
            .expect("a");
        let task = spawn_request(
            &s.connection,
            "panel/request",
            json!({ "n": "b" }),
            thirty_seconds(),
        );
        until(|| s.connection.pending_requests() == 1).await;
        let other = Arc::clone(&s.connection);
        tokio::spawn(async move { other.notify("event/deliver", json!({ "n": "c" })) })
            .await
            .expect("join")
            .expect("c");

        let a = s.ext.next().await;
        let b = s.ext.next().await;
        let c = s.ext.next().await;
        assert_eq!(a["params"]["n"], "a");
        assert_eq!(b["params"]["n"], "b");
        assert_eq!(b["method"], "panel/request");
        assert_eq!(c["params"]["n"], "c");

        s.ext.answer(&b["id"], Value::Null).await;
        assert_eq!(task.await.expect("join"), Ok(Value::Null));
    }

    #[tokio::test]
    async fn runtime_rpc_writer_commits_started_writing_through_the_gate() {
        // A 16-byte pipe the extension does not read yet: the writer gets
        // stuck in the middle of the first frame.
        let mut s = setup(RunMode::Normal, true, 16, RpcLimits::default());
        let slots = RpcLimits::default().max_queued_outbound;
        s.connection
            .notify("event/deliver", json!({ "payload": "x".repeat(256) }))
            .expect("notified");
        until(|| s.connection.shared.outbound_slots.available_permits() == slots).await;

        let pending = s
            .connection
            .reserve_call("panel/request", json!({}))
            .expect("queued");
        let revocation = s
            .gate
            .revoke(&s.activation.instance, &ExpectedActivation::Current)
            .expect("revoke");
        assert!(revocation.is_empty(), "nothing had started writing");

        let first = s.ext.next().await;
        assert_eq!(first["method"], "event/deliver");
        let error = pending.await.expect_err("never written");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
        assert_eq!(s.gate.in_flight(&s.activation), 0);
        drop(revocation);

        s.connection.close("test over");
        assert!(s.ext.at_eof().await, "the request was never written");
    }

    #[tokio::test]
    async fn runtime_rpc_revocation_cancels_written_requests_after_their_frame() {
        let mut s = normal();
        let pending = s
            .connection
            .reserve_call(HOOK_RUN, json!({ "event": "prompt.before" }))
            .expect("queued");
        let request = s.ext.next().await;
        assert_eq!(s.gate.in_flight(&s.activation), 1);

        let revocation = s
            .gate
            .revoke(&s.activation.instance, &ExpectedActivation::Current)
            .expect("revoke");
        assert_eq!(revocation.kinds(), vec![InFlightKind::FrameWrite]);
        let report = revocation.drain().await;
        assert_eq!(report.drained, 1);

        let error = pending.await.expect_err("revoked");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
        let cancel = s.ext.next().await;
        assert_eq!(cancel["method"], CANCEL_REQUEST);
        assert_eq!(cancel["params"]["id"], request["id"]);

        s.ext.answer(&request["id"], json!({})).await;
        until(|| s.logs.mentions("late answer")).await;
        assert_eq!(s.connection.pending_requests(), 0);
        assert_eq!(s.gate.in_flight(&s.activation), 0);
    }

    #[tokio::test]
    async fn runtime_rpc_reserve_call_is_synchronous_and_fails_when_closed() {
        let limits = RpcLimits {
            max_queued_outbound: 1,
            ..RpcLimits::default()
        };
        let mut s = setup(RunMode::Normal, true, 16, limits);

        // Inside a gate effect, as P2 does it.
        let connection = Arc::clone(&s.connection);
        let (pending, guard) = s
            .gate
            .commit(
                std::slice::from_ref(&s.activation),
                InFlightKind::ToolCall,
                |_| connection.reserve_call("tool/call", json!({ "tool": "search" })),
            )
            .expect("committed")
            .into_parts();
        let request = s.ext.next().await;
        assert_eq!(request["method"], "tool/call");
        s.ext.answer(&request["id"], json!("found")).await;
        assert_eq!(pending.await, Ok(json!("found")));
        drop(guard);

        // A full queue: the writer is stuck on the first frame, the second
        // waits; a third is refused and nothing is queued.
        s.connection
            .notify("event/deliver", json!({ "payload": "x".repeat(256) }))
            .expect("first");
        until(|| s.connection.shared.outbound_slots.available_permits() == 1).await;
        s.connection
            .notify("event/deliver", json!({ "n": 2 }))
            .expect("second waits in the queue");
        let error = s
            .connection
            .reserve_call("tool/call", json!({}))
            .expect_err("queue full");
        assert!(error.is(ExtErrorCode::RateLimited), "{error}");
        assert_eq!(s.connection.pending_requests(), 0);

        s.connection.close("stopped");
        let error = s
            .connection
            .reserve_call("tool/call", json!({}))
            .expect_err("closed");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
        assert_eq!(s.connection.pending_requests(), 0);
        let error = s
            .connection
            .notify("event/deliver", Value::Null)
            .expect_err("closed");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
    }

    #[tokio::test]
    async fn runtime_rpc_in_hook_while_hook_run_is_outstanding() {
        let mut s = normal();
        s.dispatcher
            .reply("conversations/list", json!({ "items": [] }));
        let pending = s
            .connection
            .reserve_call(HOOK_RUN, json!({}))
            .expect("queued");
        let hook = s.ext.next().await;
        assert!(s.connection.in_hook());

        s.ext
            .send(json!({ "jsonrpc": "2.0", "id": 1, "method": "conversations/list" }))
            .await;
        let first = s.ext.next().await;
        assert_eq!(first["id"], 1);
        assert_eq!(first["result"], json!({ "items": [] }));

        s.ext.answer(&hook["id"], json!({})).await;
        assert_eq!(pending.await, Ok(json!({})));
        assert!(!s.connection.in_hook());

        s.ext
            .send(json!({ "jsonrpc": "2.0", "id": 2, "method": "conversations/list" }))
            .await;
        let second = s.ext.next().await;
        assert_eq!(second["id"], 2);

        let calls = s.dispatcher.calls();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].context.in_hook);
        assert!(!calls[1].context.in_hook);
    }

    #[tokio::test]
    async fn runtime_rpc_context_comes_from_the_connection_not_the_params() {
        // A migration run: never published, nothing goes through the gate.
        let mut s = setup(RunMode::Migrate, false, 64 * 1024, RpcLimits::default());
        s.dispatcher.reply("settings/get", json!({ "values": {} }));
        s.ext
            .send(json!({
                "jsonrpc": "2.0",
                "id": "x1",
                "method": "settings/get",
                "params": {
                    "instance": "evil.ext",
                    "activation": { "instance": "evil.ext", "activation": "zz" },
                    "inHook": true,
                    "mode": "normal"
                }
            }))
            .await;
        let response = s.ext.next().await;
        assert_eq!(response["id"], "x1");
        assert_eq!(response["result"], json!({ "values": {} }));

        let calls = s.dispatcher.calls();
        assert_eq!(calls.len(), 1);
        let ctx = &calls[0].context;
        assert_eq!(ctx.activation, s.activation);
        assert_eq!(ctx.surface, CallSurface::Process);
        assert_eq!(ctx.frame, None);
        assert!(!ctx.in_hook);
        assert_eq!(ctx.mode, RunMode::Migrate);
        assert_eq!(calls[0].params["instance"], "evil.ext");
        assert_eq!(s.gate.in_flight(&s.activation), 0);
    }

    #[tokio::test]
    async fn runtime_rpc_stdout_end_closes_and_fails_pending() {
        let Setup {
            connection,
            mut ext,
            ..
        } = normal();
        let pending = connection
            .reserve_call("panel/request", json!({}))
            .expect("queued");
        let _request = ext.next().await;

        drop(ext);
        connection.closed().await;
        assert!(!connection.is_open());
        let error = pending.await.expect_err("failed");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
        assert_eq!(connection.pending_requests(), 0);
        let error = connection
            .reserve_call("panel/request", json!({}))
            .expect_err("closed");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
    }

    #[tokio::test]
    async fn runtime_rpc_lifecycle_frames_are_written_without_the_gate() {
        // Not published yet, as during a resident extension's handshake.
        let mut s = setup(RunMode::Normal, false, 64 * 1024, RpcLimits::default());
        let task = spawn_request(
            &s.connection,
            INITIALIZE,
            json!({ "locale": "en" }),
            RequestOptions::with_timeout(Duration::from_secs(10)),
        );
        let initialize = s.ext.next().await;
        assert_eq!(initialize["method"], INITIALIZE);
        s.ext
            .answer(&initialize["id"], json!({ "handlers": {} }))
            .await;
        assert_eq!(task.await.expect("join"), Ok(json!({ "handlers": {} })));

        s.connection
            .notify(INITIALIZED, Value::Null)
            .expect("initialized");
        let pending = s
            .connection
            .reserve_call(HOOK_RUN, json!({}))
            .expect("queued");
        s.connection
            .notify("event/deliver", json!({ "n": 1 }))
            .expect("queued");
        let error = pending.await.expect_err("never written");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");

        let initialized = s.ext.next().await;
        assert_eq!(initialized["method"], INITIALIZED);
        assert!(initialized.get("params").is_none());
        assert!(initialized.get("id").is_none());
        // Right after `initialized` comes the event: `hook/run` was dropped.
        let next = s.ext.next().await;
        assert_eq!(next["method"], "event/deliver");
        assert_eq!(s.gate.in_flight(&s.activation), 0);
    }
}
