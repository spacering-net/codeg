//! Extension seams of the host tools Codeg runs for an agent (extensions plan
//! §7.5; plan deltas D68): writing a file (`fs/write_text_file`) and opening a
//! terminal (`terminal/create`). Owner after wave 0: X1.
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
//!    `RevocationGate::commit`; a result that depended on an extension
//!    revoked meanwhile is asked again, and dropped when it is stale twice.
//! 4. The call waits for its turn: calls run in the order they arrived on
//!    the connection, whatever order their chains answer in.
//! 5. The write carries a cancellation into the I/O worker
//!    (`FileSystemRuntime::write_text_file`), which checks it first and then
//!    does the containment check and the write in one blocking step: no wait
//!    is inserted between the final check and the write. The cancellation
//!    fires when the session's turn is cancelled or the connection ends
//!    ([`HostToolQueue::cancel_pending`], [`HostToolQueue::close`]).
//!
//! While extensions are off, [`hooks_host_tools`] is `false` and the request
//! handlers in `connection.rs` answer inline exactly as before.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agent_client_protocol::schema::v1::{
    CreateTerminalRequest, CreateTerminalResponse, WriteTextFileRequest, WriteTextFileResponse,
};
use agent_client_protocol::{Agent, ConnectionTo, Responder};
use tokio::sync::{Notify, RwLock};
use tokio_util::sync::CancellationToken;

use codeg_extension::capability::HookEvent;
use codeg_extension::gate::{CommitError, InFlightKind};
use codeg_extension::hooks::{HostToolBeforeInput, HostToolCall, HostToolHookResult};

use crate::acp::emit::emit_with_state;
use crate::acp::ext_bridge::ExtensionBridge;
use crate::acp::file_system_runtime::{FileSystemRuntime, FileSystemRuntimeError};
use crate::acp::session_state::SessionState;
use crate::acp::terminal_runtime::{TerminalRuntime, TerminalRuntimeError};
use crate::acp::types::AcpEvent;
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

/// The order host-tool calls run in on one connection, and their
/// cancellation (plan deltas D68).
///
/// With a `hostTool.before` hook active a call is answered from a connection
/// task, so the order calls arrived in would be lost. Each call therefore
/// takes a [`HostToolTicket`] on arrival — on the dispatch loop, before
/// anything is spawned — its chain may run concurrently with other calls',
/// and its execution waits until every earlier ticket of the connection has
/// finished. Without a hook nothing takes a ticket and nothing changes.
///
/// One per connection, kept in its `SessionState` (`ext_host_tools`) so the
/// conversation loop's cancel paths reach it; cheap to clone into the
/// handlers.
#[derive(Clone, Default)]
pub struct HostToolQueue {
    inner: Arc<QueueInner>,
}

#[derive(Default)]
struct QueueInner {
    next: AtomicU64,
    /// Tickets taken and not yet finished (dropped). Read without a lock.
    outstanding: AtomicU64,
    /// A ticket was taken since the last cancel: its cancellation (held
    /// also by an I/O worker that outlived its ticket, after a timeout) is a
    /// child of the current turn's. Read without a lock.
    armed: AtomicBool,
    order: Mutex<Order>,
    /// Woken whenever a ticket finishes.
    advanced: Notify,
}

#[derive(Default)]
struct Order {
    /// Every ticket below this place has finished.
    done_below: u64,
    /// Finished tickets at or above `done_below` (they finished out of
    /// order: cancelled or refused while an earlier one still ran).
    finished: BTreeSet<u64>,
    /// The cancellation of the calls admitted since the last cancel.
    turn: CancellationToken,
    /// The connection has ended: every ticket from now on is born cancelled.
    closed: bool,
}

impl QueueInner {
    fn lock(&self) -> MutexGuard<'_, Order> {
        self.order.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for HostToolQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let order = self.inner.lock();
        f.debug_struct("HostToolQueue")
            .field("next", &self.inner.next.load(Ordering::SeqCst))
            .field("done_below", &order.done_below)
            .field("closed", &order.closed)
            .finish()
    }
}

impl HostToolQueue {
    /// The next place in the queue, with the cancellation of the current
    /// turn. Synchronous and never waits (one short `std` lock): take it in
    /// the request handler itself, in arrival order.
    pub fn ticket(&self) -> HostToolTicket {
        self.inner.outstanding.fetch_add(1, Ordering::SeqCst);
        let place = self.inner.next.fetch_add(1, Ordering::SeqCst);
        let cancel = {
            let order = self.inner.lock();
            let cancel = order.turn.child_token();
            // Armed after the token is taken: a cancel that finds it unset
            // has not yet left a turn whose token this ticket holds.
            self.inner.armed.store(true, Ordering::SeqCst);
            cancel
        };
        HostToolTicket {
            place,
            inner: Arc::clone(&self.inner),
            cancel,
        }
    }

    /// Whether a call holds a ticket that has not finished. Lock-free: the
    /// request handlers ask it while no hook is active, so a call arriving
    /// then still waits behind the calls admitted while one was.
    pub fn has_outstanding(&self) -> bool {
        self.inner.outstanding.load(Ordering::SeqCst) > 0
    }

    /// The session's turn was cancelled: every call admitted so far that has
    /// not started its I/O is cancelled — a write whose worker outlived its
    /// ticket (a timeout) included; later calls are not. Lock-free and a
    /// no-op while no ticket was taken since the last cancel (no
    /// cancellation of this turn is held by anything then).
    pub fn cancel_pending(&self) {
        if !self.inner.armed.swap(false, Ordering::SeqCst) {
            return;
        }
        let fired = {
            let mut order = self.inner.lock();
            if order.closed {
                return;
            }
            std::mem::take(&mut order.turn)
        };
        fired.cancel();
    }

    /// The connection ended: every call admitted, and any still to come, is
    /// cancelled.
    pub fn close(&self) {
        let fired = {
            let mut order = self.inner.lock();
            order.closed = true;
            order.turn.clone()
        };
        fired.cancel();
    }
}

/// One call's place in its connection's [`HostToolQueue`], and its
/// cancellation. Finished when dropped: the next place may then run.
pub struct HostToolTicket {
    place: u64,
    inner: Arc<QueueInner>,
    cancel: CancellationToken,
}

impl std::fmt::Debug for HostToolTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostToolTicket")
            .field("place", &self.place)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

impl HostToolTicket {
    /// The place, from 0 in arrival order.
    pub fn place(&self) -> u64 {
        self.place
    }

    /// Waits until every earlier ticket of the same queue has finished
    /// (dropped), in whatever order they did. Cancel-safe; holds no lock
    /// while waiting.
    pub async fn wait_turn(&self) {
        loop {
            let notified = self.inner.advanced.notified();
            tokio::pin!(notified);
            // Registered before the check, so a ticket finishing in between
            // still wakes this one.
            notified.as_mut().enable();
            let reached = self.inner.lock().done_below >= self.place;
            if reached {
                return;
            }
            notified.await;
        }
    }

    /// The token the I/O worker checks before it starts: fires when the
    /// session's turn is cancelled or the connection ends.
    pub fn cancellation(&self) -> CancellationToken {
        self.cancel.clone()
    }

    /// Whether the call was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

impl Drop for HostToolTicket {
    fn drop(&mut self) {
        {
            let mut guard = self.inner.lock();
            let order = &mut *guard;
            if self.place == order.done_below {
                order.done_below += 1;
                while order.finished.remove(&order.done_below) {
                    order.done_below += 1;
                }
            } else if self.place > order.done_below {
                order.finished.insert(self.place);
            }
        }
        self.inner.outstanding.fetch_sub(1, Ordering::SeqCst);
        self.inner.advanced.notify_waiters();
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
    bridge_hooks_host_tools(crate::acp::ext_bridge::current())
}

/// [`hooks_host_tools`] for `bridge`.
fn bridge_hooks_host_tools(bridge: &ExtensionBridge) -> bool {
    bridge.hooks.enabled() && bridge.hooks.handles(HookEvent::HostToolBefore)
}

/// Seam, the `fs/write_text_file` and `terminal/create` handlers: whether
/// the call goes through [`dispatch_write`] / [`dispatch_terminal`] — while
/// a `hostTool.before` hook is active ([`hooks_host_tools`]), and also while
/// calls admitted when one was are still unfinished, so a call arriving just
/// after the last hook went away waits behind them instead of overtaking
/// them inline (D68). Its chain is then skipped.
///
/// Synchronous, lock-free and await-free; `false` while no bridge is
/// installed (asked first).
pub fn dispatches_host_tool(queue: &HostToolQueue) -> bool {
    if !crate::acp::ext_bridge::is_installed() {
        return false;
    }
    hooks_host_tools() || queue.has_outstanding()
}

/// Seam, the `fs/write_text_file` handler: takes the call's ticket in
/// `queue` (here, on the dispatch loop), then answers from a connection task:
/// Codeg's own checks first (`FileSystemRuntime::precheck_write`; a refusal
/// never reaches the hook), the chain, the turn in `queue`, and
/// `FileSystemRuntime::write_text_file` with the ticket's cancellation —
/// checked by the worker before it writes, never after it started.
///
/// Synchronous (it only spawns); returns what `cx.spawn` returns. Called
/// after the `HostToolsPolicy::Agent` refusal, which stays first.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_write(
    cx: &ConnectionTo<Agent>,
    queue: &HostToolQueue,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    runtime: Arc<FileSystemRuntime>,
    request: WriteTextFileRequest,
    responder: Responder<WriteTextFileResponse>,
) -> Result<(), agent_client_protocol::Error> {
    let ticket = queue.ticket();
    let state = Arc::clone(state);
    let emitter = emitter.clone();
    cx.spawn(async move {
        let result = write_after_hooks(
            crate::acp::ext_bridge::current(),
            ticket,
            &state,
            &emitter,
            agent_type,
            &runtime,
            request,
        )
        .await;
        if let Err(error) = responder.respond_with_result(result) {
            // Propagating it would tear the connection down; a failed send
            // only means the peer is gone already.
            tracing::warn!(target: "codeg_lib::extensions::hooks",
                "[ACP] failed to answer fs/write_text_file: {error}"
            );
        }
        Ok(())
    })
}

/// Seam, the `terminal/create` handler: as [`dispatch_write`] — ticket on
/// arrival, then on a connection task Codeg's own checks (an absolute `cwd`,
/// a command, an output limit), the chain, the turn in `queue`, and
/// `TerminalRuntime::create_terminal` unless the cancellation fired
/// meanwhile.
///
/// Synchronous (it only spawns); returns what `cx.spawn` returns.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_terminal(
    cx: &ConnectionTo<Agent>,
    queue: &HostToolQueue,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    runtime: Arc<TerminalRuntime>,
    request: CreateTerminalRequest,
    responder: Responder<CreateTerminalResponse>,
) -> Result<(), agent_client_protocol::Error> {
    let ticket = queue.ticket();
    let state = Arc::clone(state);
    let emitter = emitter.clone();
    cx.spawn(async move {
        let result = terminal_after_hooks(
            crate::acp::ext_bridge::current(),
            ticket,
            &state,
            &emitter,
            agent_type,
            &runtime,
            request,
        )
        .await;
        if let Err(error) = responder.respond_with_result(result) {
            tracing::warn!(target: "codeg_lib::extensions::hooks",
                "[ACP] failed to answer terminal/create: {error}"
            );
        }
        Ok(())
    })
}

/// The `hostTool.before` input for a call on this connection: the session's
/// conversation and folder (decimal strings), the agent, and what is about
/// to happen.
pub async fn host_tool_input(
    state: &Arc<RwLock<SessionState>>,
    agent_type: AgentType,
    tool: HostToolCall,
) -> HostToolBeforeInput {
    let (conversation_id, folder_id) = {
        let s = state.read().await;
        (s.conversation_id, s.folder_id)
    };
    HostToolBeforeInput {
        conversation_id: conversation_id.map(|id| id.to_string()),
        folder_id: folder_id.map(|id| id.to_string()),
        agent: agent_type.as_wire().into_owned(),
        tool,
    }
}

/// Runs the `hostTool.before` chain (up to 10 s) on the calling connection
/// task, holding no lock. Proposed only: use it inside
/// `RevocationGate::commit` with `result.deps`.
pub async fn run_host_tool_chain(input: HostToolBeforeInput) -> HostToolHookResult {
    run_host_tool_chain_with(crate::acp::ext_bridge::current(), input).await
}

async fn run_host_tool_chain_with(
    bridge: &ExtensionBridge,
    input: HostToolBeforeInput,
) -> HostToolHookResult {
    bridge.hooks.host_tool_before(input).await
}

/// The error an agent gets when an extension denied its host-tool call:
/// names the extension and carries its reason (`invalid_params`, the way
/// Codeg's own path refusals are answered).
pub fn denied_error(result: &HostToolHookResult) -> Option<agent_client_protocol::Error> {
    let denial = result.deny.as_ref()?;
    let reason = denial.reason.trim();
    let text = if reason.is_empty() {
        format!("extension {} refused this", denial.instance)
    } else {
        format!("extension {} refused this: {reason}", denial.instance)
    };
    Some(agent_client_protocol::Error::invalid_params().data(text))
}

/// A write, after Codeg's own checks and the extensions'.
async fn write_after_hooks(
    bridge: &ExtensionBridge,
    ticket: HostToolTicket,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    runtime: &FileSystemRuntime,
    request: WriteTextFileRequest,
) -> Result<WriteTextFileResponse, agent_client_protocol::Error> {
    runtime
        .precheck_write(&request)
        .await
        .map_err(FileSystemRuntimeError::into_rpc_error)?;
    let tool = HostToolCall::WriteFile {
        path: request.path.to_string_lossy().into_owned(),
    };
    // No hook any more (turned off since the call came in): only its place
    // in the order is kept.
    if bridge_hooks_host_tools(bridge) {
        let input = host_tool_input(state, agent_type, tool).await;
        if let Some(refusal) = hook_refusal(bridge, state, emitter, input).await {
            return Err(refusal);
        }
    }
    ticket.wait_turn().await;
    let result = runtime
        .write_text_file(request, Some(ticket.cancellation()))
        .await
        .map_err(FileSystemRuntimeError::into_rpc_error);
    // Only now may the next call run.
    drop(ticket);
    result
}

/// A terminal, after Codeg's own checks and the extensions'.
async fn terminal_after_hooks(
    bridge: &ExtensionBridge,
    ticket: HostToolTicket,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    agent_type: AgentType,
    runtime: &TerminalRuntime,
    request: CreateTerminalRequest,
) -> Result<CreateTerminalResponse, agent_client_protocol::Error> {
    precheck_terminal(&request).map_err(TerminalRuntimeError::into_rpc_error)?;
    let tool = HostToolCall::Terminal {
        command: request.command.clone(),
        args: request.args.clone(),
        cwd: request
            .cwd
            .as_ref()
            .map(|cwd| cwd.to_string_lossy().into_owned()),
    };
    // As for a write: no hook any more, only the order is kept.
    if bridge_hooks_host_tools(bridge) {
        let input = host_tool_input(state, agent_type, tool).await;
        if let Some(refusal) = hook_refusal(bridge, state, emitter, input).await {
            return Err(refusal);
        }
    }
    ticket.wait_turn().await;
    if ticket.is_cancelled() {
        return Err(
            TerminalRuntimeError::Internal("terminal/create was cancelled".to_owned())
                .into_rpc_error(),
        );
    }
    let result = runtime
        .create_terminal(request)
        .await
        .map_err(TerminalRuntimeError::into_rpc_error);
    drop(ticket);
    result
}

/// Codeg's own refusals of a `terminal/create`, with the texts
/// `TerminalRuntime::create_terminal` gives: run before any hook sees it.
fn precheck_terminal(request: &CreateTerminalRequest) -> Result<(), TerminalRuntimeError> {
    if let Some(cwd) = request.cwd.as_ref() {
        if !cwd.is_absolute() {
            return Err(TerminalRuntimeError::InvalidParams(
                "terminal/create requires an absolute cwd when provided".to_string(),
            ));
        }
    }
    if request.command.trim().is_empty() {
        return Err(TerminalRuntimeError::InvalidParams(
            "terminal/create requires a non-empty command".to_string(),
        ));
    }
    if request.output_byte_limit == Some(0) {
        return Err(TerminalRuntimeError::InvalidParams(
            "terminal/create outputByteLimit must be greater than 0".to_string(),
        ));
    }
    Ok(())
}

/// The extensions' refusal of a call, if any: the chain's result used
/// through the gate. A result that depended on a revoked activation is not
/// used: the chain is asked once more, and after a second stale result the
/// call goes on as Codeg's own checks decided.
async fn hook_refusal(
    bridge: &ExtensionBridge,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    input: HostToolBeforeInput,
) -> Option<agent_client_protocol::Error> {
    for attempt in 1..=2u8 {
        let result = run_host_tool_chain_with(bridge, input.clone()).await;
        let committed =
            bridge
                .gate
                .commit(result.deps.as_slice(), InFlightKind::HookResult, |_| {
                    Ok::<_, Infallible>(denied_error(&result))
                });
        match committed {
            Ok(committed) => {
                let refusal = committed.into_value();
                if let Some(denial) = &result.deny {
                    tracing::info!(target: "codeg_lib::extensions::hooks",
                        "[ext] {} refused a host tool call: {}",
                        denial.instance,
                        denial.reason
                    );
                    let reason = denial.reason.trim();
                    emit_with_state(
                        state,
                        emitter,
                        AcpEvent::SessionNotice {
                            notice: crate::acp::ext_launch::session_notice(
                                "warning",
                                format!(
                                    "Extension {} refused what the agent asked Codeg to do",
                                    denial.instance
                                ),
                                (!reason.is_empty()).then(|| reason.to_owned()),
                            ),
                        },
                    )
                    .await;
                }
                return refusal;
            }
            Err(CommitError::Revoked { activation }) => {
                tracing::info!(target: "codeg_lib::extensions::hooks",
                    "[ext] hostTool.before depended on {activation}, which is no longer active \
                     (attempt {attempt})"
                );
            }
            Err(CommitError::Effect(never)) => match never {},
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::file_system_runtime::FsAccessPolicy;
    use agent_client_protocol::schema::v1::SessionId;
    use codeg_extension::hooks::ExtensionHooks;
    use codeg_extension::testing::hooks::host_tool_denied;
    use codeg_extension::testing::{activation, FakeHooks};
    use std::path::PathBuf;
    use std::time::Duration;

    fn state() -> Arc<RwLock<SessionState>> {
        Arc::new(RwLock::new(SessionState::new(
            "conn".to_owned(),
            AgentType::Codex,
            None,
            "main".to_owned(),
            None,
        )))
    }

    /// A bridge the spawned tasks can hold for the rest of the test binary.
    fn leaked_bridge(hooks: &Arc<FakeHooks>) -> &'static ExtensionBridge {
        Box::leak(Box::new(ExtensionBridge {
            hooks: hooks.clone() as Arc<dyn ExtensionHooks>,
            ..ExtensionBridge::noop()
        }))
    }

    fn write(path: &std::path::Path, content: &str) -> WriteTextFileRequest {
        WriteTextFileRequest::new(SessionId::new("s"), path.to_path_buf(), content)
    }

    fn data_text(error: &agent_client_protocol::Error) -> String {
        error
            .data
            .as_ref()
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    async fn notices(state: &Arc<RwLock<SessionState>>) -> Vec<String> {
        state
            .read()
            .await
            .in_process_events_after(0)
            .unwrap_or_default()
            .iter()
            .filter_map(|envelope| match &envelope.payload {
                AcpEvent::SessionNotice { notice } => Some(notice.title.clone()),
                _ => None,
            })
            .collect()
    }

    async fn settle_until(hooks: &FakeHooks, calls: usize) {
        for _ in 0..1000 {
            if hooks.call_count(HookEvent::HostToolBefore) >= calls {
                break;
            }
            tokio::task::yield_now().await;
        }
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    #[test]
    fn ext_host_tool_seam_is_off_without_extensions() {
        assert!(!hooks_host_tools());
    }

    #[tokio::test]
    async fn ext_host_tool_policy_refusals_never_reach_the_hook() {
        let hooks = FakeHooks::new();
        let bridge = leaked_bridge(&hooks);
        let root = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let runtime = FileSystemRuntime::with_policy(FsAccessPolicy::strict(root.path()));
        let queue = HostToolQueue::default();
        let state = state();

        let outside = elsewhere.path().join("a.txt");
        let refused = write_after_hooks(
            bridge,
            queue.ticket(),
            &state,
            &EventEmitter::Noop,
            AgentType::Codex,
            &runtime,
            write(&outside, "x"),
        )
        .await
        .expect_err("outside the write roots");
        assert!(data_text(&refused).contains("outside the allowed write roots"));
        let relative = write_after_hooks(
            bridge,
            queue.ticket(),
            &state,
            &EventEmitter::Noop,
            AgentType::Codex,
            &runtime,
            write(std::path::Path::new("relative.txt"), "x"),
        )
        .await
        .expect_err("a relative path");
        assert!(data_text(&relative).contains("absolute path"));

        let terminals = TerminalRuntime::with_base_env(Default::default());
        let mut request = CreateTerminalRequest::new(SessionId::new("s"), "ls");
        request.cwd = Some(PathBuf::from("relative/dir"));
        terminal_after_hooks(
            bridge,
            queue.ticket(),
            &state,
            &EventEmitter::Noop,
            AgentType::Codex,
            &terminals,
            request,
        )
        .await
        .expect_err("a relative cwd");

        assert_eq!(hooks.call_count(HookEvent::HostToolBefore), 0);
        assert!(!outside.exists());
    }

    #[tokio::test]
    async fn ext_host_tool_hook_deny_refuses_the_write() {
        let hooks = FakeHooks::new();
        let bridge = leaked_bridge(&hooks);
        let by = activation("acme.guard", "a1");
        bridge
            .gate
            .publish(by.clone(), || Ok::<(), ()>(()))
            .expect("publish");
        hooks.on_host_tool(host_tool_denied(&by, "outside the repo"));
        let root = tempfile::tempdir().expect("tempdir");
        let target = root.path().join("a.txt");
        let runtime = FileSystemRuntime::with_policy(FsAccessPolicy::unrestricted());
        let state = state();

        let refused = write_after_hooks(
            bridge,
            HostToolQueue::default().ticket(),
            &state,
            &EventEmitter::Noop,
            AgentType::Codex,
            &runtime,
            write(&target, "x"),
        )
        .await
        .expect_err("denied");
        let text = data_text(&refused);
        assert!(text.contains("acme.guard"), "{text}");
        assert!(text.contains("outside the repo"), "{text}");
        assert!(!target.exists());
        let calls = hooks.calls();
        let codeg_extension::testing::HookCall::HostTool(input) = &calls[0] else {
            panic!("hostTool.before");
        };
        assert_eq!(
            input.tool,
            HostToolCall::WriteFile {
                path: target.to_string_lossy().into_owned()
            }
        );
        assert!(notices(&state)
            .await
            .iter()
            .any(|title| title.contains("acme.guard")));
    }

    #[tokio::test]
    async fn ext_host_tool_hook_deny_refuses_the_terminal() {
        let hooks = FakeHooks::new();
        let bridge = leaked_bridge(&hooks);
        let by = activation("acme.guard", "a1");
        bridge
            .gate
            .publish(by.clone(), || Ok::<(), ()>(()))
            .expect("publish");
        hooks.on_host_tool(host_tool_denied(&by, "no rm -rf"));
        let terminals = TerminalRuntime::with_base_env(Default::default());
        let mut request = CreateTerminalRequest::new(SessionId::new("s"), "rm");
        request.args = vec!["-rf".to_owned(), "/".to_owned()];
        let refused = terminal_after_hooks(
            bridge,
            HostToolQueue::default().ticket(),
            &state(),
            &EventEmitter::Noop,
            AgentType::Codex,
            &terminals,
            request,
        )
        .await
        .expect_err("denied");
        assert!(data_text(&refused).contains("no rm -rf"));
        let calls = hooks.calls();
        let codeg_extension::testing::HookCall::HostTool(input) = &calls[0] else {
            panic!("hostTool.before");
        };
        assert_eq!(
            input.tool,
            HostToolCall::Terminal {
                command: "rm".to_owned(),
                args: vec!["-rf".to_owned(), "/".to_owned()],
                cwd: None,
            }
        );
    }

    #[tokio::test]
    async fn ext_host_tool_hook_cannot_allow_what_policy_refused() {
        // The chain says "proceed" (the neutral result) — for a path Codeg's
        // policy refuses, that changes nothing, and it is never asked.
        let hooks = FakeHooks::new();
        let bridge = leaked_bridge(&hooks);
        let root = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let runtime = FileSystemRuntime::with_policy(FsAccessPolicy::strict(root.path()));
        let target = elsewhere.path().join("b.txt");
        let refused = write_after_hooks(
            bridge,
            HostToolQueue::default().ticket(),
            &state(),
            &EventEmitter::Noop,
            AgentType::Codex,
            &runtime,
            write(&target, "x"),
        )
        .await
        .expect_err("still refused");
        assert!(data_text(&refused).contains("outside the allowed write roots"));
        assert!(!target.exists());
        assert_eq!(hooks.call_count(HookEvent::HostToolBefore), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn ext_host_tool_slow_hook_runs_off_the_dispatch_loop() {
        // Two calls whose chains each take 5 s: both chains run at once on
        // their own tasks — nothing waits for one chain before starting the
        // next, which is what keeps the connection's dispatch loop free.
        let hooks = FakeHooks::new();
        hooks.delay(HookEvent::HostToolBefore, Duration::from_secs(5));
        let bridge = leaked_bridge(&hooks);
        let state = state();
        let input = HostToolBeforeInput {
            conversation_id: None,
            folder_id: None,
            agent: "codex".to_owned(),
            tool: HostToolCall::WriteFile {
                path: "/tmp/x".to_owned(),
            },
        };
        let first = tokio::spawn({
            let (state, input) = (Arc::clone(&state), input.clone());
            async move { hook_refusal(bridge, &state, &EventEmitter::Noop, input).await }
        });
        let second = tokio::spawn({
            let (state, input) = (Arc::clone(&state), input.clone());
            async move { hook_refusal(bridge, &state, &EventEmitter::Noop, input).await }
        });
        settle_until(&hooks, 2).await;
        assert_eq!(hooks.call_count(HookEvent::HostToolBefore), 2);
        assert!(!first.is_finished() && !second.is_finished());
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(first.await.expect("join").is_none());
        assert!(second.await.expect("join").is_none());
    }

    #[tokio::test]
    async fn ext_host_tool_cancel_between_chain_and_write_writes_nothing() {
        let hooks = FakeHooks::new();
        let bridge = leaked_bridge(&hooks);
        let root = tempfile::tempdir().expect("tempdir");
        let target = root.path().join("c.txt");
        let runtime = Arc::new(FileSystemRuntime::with_policy(
            FsAccessPolicy::unrestricted(),
        ));
        let queue = HostToolQueue::default();
        let state = state();
        // An earlier call holds the turn, so this one waits after its chain.
        let earlier = queue.ticket();
        let call = tokio::spawn({
            let (runtime, state, ticket, request) = (
                Arc::clone(&runtime),
                Arc::clone(&state),
                queue.ticket(),
                write(&target, "x"),
            );
            async move {
                write_after_hooks(
                    bridge,
                    ticket,
                    &state,
                    &EventEmitter::Noop,
                    AgentType::Codex,
                    &runtime,
                    request,
                )
                .await
            }
        });
        settle_until(&hooks, 1).await;
        assert!(!call.is_finished(), "waiting for its turn");
        // The turn is cancelled while the call waits: chain over, I/O not
        // started.
        queue.cancel_pending();
        drop(earlier);
        let refused = call.await.expect("join").expect_err("cancelled");
        assert!(data_text(&refused).contains("cancelled") || refused.message.contains("cancelled"));
        assert!(!target.exists());

        // A call admitted after the cancel is not affected.
        let ticket = queue.ticket();
        assert!(!ticket.is_cancelled());
        drop(ticket);
        // After the connection ends every ticket is born cancelled.
        queue.close();
        assert!(queue.ticket().is_cancelled());
    }

    #[tokio::test]
    async fn ext_host_tool_calls_run_in_arrival_order_while_chains_overlap() {
        let root = tempfile::tempdir().expect("tempdir");
        let target = root.path().join("d.txt");
        let runtime = Arc::new(FileSystemRuntime::with_policy(
            FsAccessPolicy::unrestricted(),
        ));
        let queue = HostToolQueue::default();
        let first = queue.ticket();
        let second = queue.ticket();
        assert_eq!((first.place(), second.place()), (0, 1));
        let release_first = Arc::new(Notify::new());

        // B's chain answers first: B is ready at once and waits for A.
        let b = tokio::spawn({
            let (runtime, request) = (Arc::clone(&runtime), write(&target, "B"));
            async move {
                second.wait_turn().await;
                let written = runtime
                    .write_text_file(request, Some(second.cancellation()))
                    .await;
                drop(second);
                written
            }
        });
        // A's chain answers later.
        let a = tokio::spawn({
            let (runtime, request, release) = (
                Arc::clone(&runtime),
                write(&target, "A"),
                Arc::clone(&release_first),
            );
            async move {
                release.notified().await;
                first.wait_turn().await;
                let written = runtime
                    .write_text_file(request, Some(first.cancellation()))
                    .await;
                drop(first);
                written
            }
        });
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(!b.is_finished(), "B waits for A");
        assert!(!target.exists());
        release_first.notify_one();
        a.await.expect("join").expect("A written");
        b.await.expect("join").expect("B written");
        assert_eq!(std::fs::read_to_string(&target).expect("read"), "B");

        // Out-of-order finishing still advances the queue.
        let (one, two, three) = (queue.ticket(), queue.ticket(), queue.ticket());
        drop(two);
        drop(one);
        tokio::time::timeout(Duration::from_secs(5), three.wait_turn())
            .await
            .expect("the third call's turn comes");
    }

    #[tokio::test]
    async fn ext_host_tool_revoked_result_is_not_used() {
        let hooks = FakeHooks::new();
        let bridge = leaked_bridge(&hooks);
        // The denying extension is not active (disabled while its hook ran):
        // its result is never used, the chain is asked again, and the call
        // goes on as Codeg's own checks decided.
        let gone = activation("acme.gone", "g1");
        hooks.on_host_tool(host_tool_denied(&gone, "stale"));
        let root = tempfile::tempdir().expect("tempdir");
        let target = root.path().join("e.txt");
        let runtime = FileSystemRuntime::with_policy(FsAccessPolicy::unrestricted());
        write_after_hooks(
            bridge,
            HostToolQueue::default().ticket(),
            &state(),
            &EventEmitter::Noop,
            AgentType::Codex,
            &runtime,
            write(&target, "kept"),
        )
        .await
        .expect("written");
        assert_eq!(hooks.call_count(HookEvent::HostToolBefore), 2);
        assert_eq!(std::fs::read_to_string(&target).expect("read"), "kept");
    }
}
