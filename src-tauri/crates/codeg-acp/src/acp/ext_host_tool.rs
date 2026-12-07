//! Extension seams of the host tools Codeg runs for an agent (extensions plan
//! §7.5): writing a file (`fs/write_text_file`) and opening a terminal
//! (`terminal/create`). Owner after wave 0: X1.
//!
//! # Order (plan §7.5)
//!
//! 1. Codeg's own host-tool policy and path checks run first; what they
//!    refuse is refused without asking any extension.
//! 2. The `hostTool.before` chain runs, on a connection task: the ACP
//!    dispatch loop awaits request handlers one at a time, so a hook must
//!    never be awaited on it (the same reason `terminal/wait_for_exit` is
//!    answered from `cx.spawn`).
//! 3. The chain can only deny further. Its result is used inside
//!    `RevocationGate::commit`.
//! 4. The write carries a cancellation into the I/O worker
//!    (`FileSystemRuntime::write_text_file`), which checks it first and then
//!    does the containment check and the write in one blocking step: no wait
//!    is inserted between the final check and the write.
//!
//! While extensions are off, [`hooks_host_tools`] is `false` and the request
//! handlers in `connection.rs` answer inline exactly as before.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use agent_client_protocol::schema::v1::{
    CreateTerminalRequest, CreateTerminalResponse, WriteTextFileRequest, WriteTextFileResponse,
};
use agent_client_protocol::{Agent, ConnectionTo, Responder};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use codeg_extension::hooks::{HostToolBeforeInput, HostToolCall, HostToolHookResult};

use crate::acp::file_system_runtime::{FileSystemRuntime, FileSystemRuntimeError};
use crate::acp::session_state::SessionState;
use crate::acp::terminal_runtime::{TerminalRuntime, TerminalRuntimeError};
use crate::models::agent::AgentType;

/// The order host-tool calls run in on one connection (plan deltas D68).
///
/// With a `hostTool.before` hook active a call is answered from a connection
/// task, so the order calls arrived in would be lost. Each call therefore
/// takes a [`HostToolTicket`] on arrival — on the dispatch loop, before
/// anything is spawned — its chain may run concurrently with other calls',
/// and its execution waits until every earlier ticket of the connection has
/// finished. Without a hook nothing takes a ticket and nothing changes.
///
/// One per connection, created with it; cheap to clone into the handlers.
#[derive(Clone, Default)]
pub struct HostToolQueue {
    next: Arc<AtomicU64>,
}

impl HostToolQueue {
    /// The next place in the queue. Synchronous and lock-free: take it in the
    /// request handler itself, in arrival order.
    pub fn ticket(&self) -> HostToolTicket {
        HostToolTicket {
            place: self.next.fetch_add(1, Ordering::Relaxed),
        }
    }
}

/// One call's place in its connection's [`HostToolQueue`]. Finished when
/// dropped: the next place may then run.
#[derive(Debug)]
pub struct HostToolTicket {
    place: u64,
}

impl HostToolTicket {
    /// The place, from 0 in arrival order.
    pub fn place(&self) -> u64 {
        self.place
    }

    /// Waits until every earlier ticket of the same queue has finished
    /// (dropped). Cancel-safe; holds no lock while waiting.
    pub async fn wait_turn(&self) {
        // NOT_IMPLEMENTED(X1)
    }
}

/// Seam, the `fs/write_text_file` and `terminal/create` handlers
/// (`connection.rs`): whether a `hostTool.before` hook is to see the call, in
/// which case the handler hands it to [`dispatch_write`] or
/// [`dispatch_terminal`].
///
/// Synchronous, lock-free and await-free; `false` while no bridge is
/// installed (`ext_bridge::is_installed()`, asked first) and whenever
/// `ext_bridge::current().hooks` does not handle `hostTool.before`.
pub fn hooks_host_tools() -> bool {
    if !crate::acp::ext_bridge::is_installed() {
        return false;
    }
    // NOT_IMPLEMENTED(X1)
    false
}

/// Seam, the `fs/write_text_file` handler: takes the call's ticket in
/// `queue` (here, on the dispatch loop), then answers from a connection task:
/// Codeg's own checks first (`FileSystemRuntime::precheck_write`; a refusal
/// never reaches the hook), the chain, the turn in `queue`, and
/// `FileSystemRuntime::write_text_file` with a cancellation that fires when
/// the session's turn is cancelled or the connection ends — checked by the
/// worker before it writes, never after it started.
///
/// Synchronous (it only spawns); returns what `cx.spawn` returns. Called
/// after the `HostToolsPolicy::Agent` refusal, which stays first.
pub fn dispatch_write(
    cx: &ConnectionTo<Agent>,
    queue: &HostToolQueue,
    state: &Arc<RwLock<SessionState>>,
    agent_type: AgentType,
    runtime: Arc<FileSystemRuntime>,
    request: WriteTextFileRequest,
    responder: Responder<WriteTextFileResponse>,
) -> Result<(), agent_client_protocol::Error> {
    // NOT_IMPLEMENTED(X1): no chain yet; the write as the handler does it.
    // Only this path builds a cancellation token: the inline write passes
    // `None` and checks nothing extra.
    let _ = (queue, state, agent_type);
    cx.spawn(async move {
        let result = runtime
            .write_text_file(request, Some(CancellationToken::new()))
            .await;
        respond_file_system(responder, result)
    })
}

/// Seam, the `terminal/create` handler: as [`dispatch_write`] — ticket on
/// arrival, then on a connection task Codeg's own checks (an absolute `cwd`),
/// the chain, the turn in `queue`, and `TerminalRuntime::create_terminal`
/// unless the cancellation fired meanwhile.
///
/// Synchronous (it only spawns); returns what `cx.spawn` returns.
pub fn dispatch_terminal(
    cx: &ConnectionTo<Agent>,
    queue: &HostToolQueue,
    state: &Arc<RwLock<SessionState>>,
    agent_type: AgentType,
    runtime: Arc<TerminalRuntime>,
    request: CreateTerminalRequest,
    responder: Responder<CreateTerminalResponse>,
) -> Result<(), agent_client_protocol::Error> {
    // NOT_IMPLEMENTED(X1): no chain yet; the terminal as the handler opens it.
    let _ = (queue, state, agent_type);
    cx.spawn(async move {
        let result = runtime.create_terminal(request).await;
        respond_terminal(responder, result)
    })
}

/// The `hostTool.before` input for a call on this connection: the session's
/// conversation and folder, the agent, and what is about to happen.
pub async fn host_tool_input(
    state: &Arc<RwLock<SessionState>>,
    agent_type: AgentType,
    tool: HostToolCall,
) -> HostToolBeforeInput {
    // NOT_IMPLEMENTED(X1)
    let _ = state;
    HostToolBeforeInput {
        conversation_id: None,
        folder_id: None,
        agent: agent_type.as_wire().into_owned(),
        tool,
    }
}

/// Runs the `hostTool.before` chain (up to 10 s) on the calling connection
/// task, holding no lock. Proposed only: use it inside
/// `RevocationGate::commit` with `result.deps`.
pub async fn run_host_tool_chain(input: HostToolBeforeInput) -> HostToolHookResult {
    // NOT_IMPLEMENTED(X1)
    drop(input);
    HostToolHookResult::default()
}

/// The error an agent gets when an extension denied its host-tool call:
/// names the extension and carries its reason.
pub fn denied_error(result: &HostToolHookResult) -> Option<agent_client_protocol::Error> {
    // NOT_IMPLEMENTED(X1)
    let _ = result;
    None
}

fn respond_file_system(
    responder: Responder<WriteTextFileResponse>,
    result: Result<WriteTextFileResponse, FileSystemRuntimeError>,
) -> Result<(), agent_client_protocol::Error> {
    match result {
        Ok(response) => responder.respond(response),
        Err(error) => responder.respond_with_error(error.into_rpc_error()),
    }
}

fn respond_terminal(
    responder: Responder<CreateTerminalResponse>,
    result: Result<CreateTerminalResponse, TerminalRuntimeError>,
) -> Result<(), agent_client_protocol::Error> {
    match result {
        Ok(response) => responder.respond(response),
        Err(error) => responder.respond_with_error(error.into_rpc_error()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_host_tool_seam_is_off_without_extensions() {
        assert!(!hooks_host_tools());
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_host_tool_policy_refusals_never_reach_the_hook() {
        // A write outside the write roots and a relative path: refused by
        // Codeg's own checks with the existing errors; host_tool_before is
        // never called.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_host_tool_hook_deny_refuses_the_write() {
        // An extension denies a write: the agent gets an error naming the
        // extension and its reason; the file is untouched; the session shows
        // the denial.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_host_tool_hook_deny_refuses_the_terminal() {
        // An extension denies `rm -rf /`: no process starts, the agent gets
        // the error.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_host_tool_hook_cannot_allow_what_policy_refused() {
        // The chain answers "proceed" for a path the policy refused: still
        // refused.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_host_tool_slow_hook_runs_off_the_dispatch_loop() {
        // A 5 s hook: other requests and session/update notifications on the
        // connection are processed meanwhile.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_host_tool_cancel_between_chain_and_write_writes_nothing() {
        // The turn is cancelled after the chain allowed and before the worker
        // runs: the worker sees the cancellation first and writes nothing.
    }

    #[test]
    fn ext_host_tool_tickets_follow_arrival_order() {
        let queue = HostToolQueue::default();
        let first = queue.ticket();
        let second = queue.clone().ticket();
        assert_eq!((first.place(), second.place()), (0, 1));
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_host_tool_calls_run_in_arrival_order_while_chains_overlap() {
        // Two writes to the same file arrive A then B; B's chain answers
        // first. B's write still waits for A's, so the file ends with B's
        // content, and each answer goes to its own request.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_host_tool_revoked_result_is_not_used() {
        // The extension that allowed is disabled before the result is used:
        // the gate commit fails and the call is decided again without it.
    }
}
