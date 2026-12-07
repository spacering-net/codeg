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

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::ActivationRef;
use codeg_extension::runtime::{
    InboundDispatcher, PendingCall, RequestOptions, RunMode, RuntimeHandle,
};
use codeg_extension::ExtError;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};

use super::process::LogSink;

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

/// One live connection, bound to one activation; the `RuntimeHandle` the
/// rest of the host uses.
pub struct RpcConnection {
    activation: ActivationRef,
    mode: RunMode,
    // Skeleton (R2): read once the connection is implemented.
    #[allow(dead_code)]
    deps: RpcDeps,
}

impl RpcConnection {
    /// Starts the reader and writer tasks over `io` for `activation` running
    /// in `mode`. Must run inside a Tokio runtime. The handshake is not part
    /// of this ([`super::transport::handshake`]).
    ///
    /// Errors: none expected beyond `not_implemented` in the skeleton.
    pub fn open(
        activation: ActivationRef,
        mode: RunMode,
        io: RpcIo,
        deps: RpcDeps,
    ) -> Result<Arc<Self>, ExtError> {
        // NOT_IMPLEMENTED(R2)
        let _ = (activation, mode, io, deps);
        Err(ExtError::not_implemented("R2"))
    }

    /// The process's mode.
    pub fn mode(&self) -> RunMode {
        self.mode
    }

    /// Whether a `hook/run` request is outstanding (inbound calls are "in a
    /// hook" then).
    pub fn in_hook(&self) -> bool {
        // NOT_IMPLEMENTED(R2)
        false
    }

    /// How many host → extension requests are unanswered.
    pub fn pending_requests(&self) -> usize {
        // NOT_IMPLEMENTED(R2)
        0
    }

    /// How many host API calls from the extension are being served or wait.
    pub fn inbound_calls(&self) -> usize {
        // NOT_IMPLEMENTED(R2)
        0
    }

    /// Closes the connection: no new frames are accepted, every pending
    /// request is settled `unavailable` with `reason`, both tasks end and
    /// stdin is closed. Idempotent; synchronous.
    pub fn close(&self, reason: &str) {
        // NOT_IMPLEMENTED(R2)
        let _ = reason;
    }

    /// Completes when the connection is closed (by [`RpcConnection::close`],
    /// or because stdout reached its end). Cancel safe.
    pub async fn closed(&self) {
        // NOT_IMPLEMENTED(R2)
    }
}

#[async_trait]
impl RuntimeHandle for RpcConnection {
    fn activation(&self) -> &ActivationRef {
        &self.activation
    }

    fn is_open(&self) -> bool {
        // NOT_IMPLEMENTED(R2)
        false
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        options: RequestOptions,
    ) -> Result<Value, ExtError> {
        // NOT_IMPLEMENTED(R2)
        let _ = (method, params, options);
        Err(ExtError::not_implemented("R2"))
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), ExtError> {
        // NOT_IMPLEMENTED(R2)
        let _ = (method, params);
        Err(ExtError::not_implemented("R2"))
    }

    fn reserve_call(&self, method: &str, params: Value) -> Result<PendingCall, ExtError> {
        // NOT_IMPLEMENTED(R2)
        let _ = (method, params);
        Err(ExtError::not_implemented("R2"))
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_request_and_response_over_ndjson() {
        // Over a tokio::io::duplex pair: request("panel/request", …) writes one
        // line with jsonrpc 2.0 and an id; the fake extension's response
        // settles it with the result.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_oversized_and_unparsable_lines_are_logged_and_skipped() {
        // A 5 MB line and a non-JSON line: both are skipped with a log line;
        // the next valid response still settles its request.
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_timeout_sends_cancel_request_and_fails_timeout() {
        // request with a 3 s timeout and no answer: the caller gets timeout and
        // the process receives $/cancelRequest {id} after the request frame.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_cancel_token_sends_cancel_request_and_fails_unavailable() {
        // Cancelling RequestOptions::cancel: $/cancelRequest is written and the
        // caller gets unavailable; a late answer is dropped.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_inbound_cancel_request_cancels_the_dispatch() {
        // The extension calls a host method then sends $/cancelRequest for it:
        // the CallContext::cancel the FakeDispatcher saw is cancelled.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_reader_never_waits_for_the_gateway() {
        // A FakeDispatcher holding every call: responses to host requests and
        // $/cancelRequest still flow while 32 inbound calls are held.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_inbound_backpressure_is_32_in_flight_and_256_queued() {
        // 32 held calls run, 256 more wait, the 289th is answered rate_limited
        // at once without reaching the dispatcher.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_notifications_reach_the_dispatcher_in_order() {
        // ui/panelPost n1, n2, n3: FakeDispatcher::notify sees them in order,
        // one at a time.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_single_writer_keeps_fifo_order() {
        // notify a, request b, notify c from three tasks in that order: the
        // frames appear on stdin in that order.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_writer_commits_started_writing_through_the_gate() {
        // While the writer is between frames, revoke the activation: the
        // queued request is never written and settles unavailable;
        // gate.in_flight(activation) returns to 0.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_revocation_cancels_written_requests_after_their_frame() {
        // A request already written when the activation is revoked: a
        // $/cancelRequest follows it on stdin (never before it) and the caller
        // gets unavailable; the extension's late answer is dropped.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_reserve_call_is_synchronous_and_fails_when_closed() {
        // reserve_call inside a gate effect queues and returns a PendingCall;
        // after close() it fails unavailable and queues nothing; with a full
        // queue it fails rate_limited.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_in_hook_while_hook_run_is_outstanding() {
        // While a hook/run request is unanswered, an inbound call's
        // CallContext has in_hook = true; after the answer, false.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_context_comes_from_the_connection_not_the_params() {
        // An inbound call whose params mention another extension: the
        // CallContext's activation is this connection's, surface Process,
        // mode the connection's mode.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_rpc_stdout_end_closes_and_fails_pending() {
        // Dropping the extension side: closed() completes and every pending
        // request fails unavailable.
    }
}
