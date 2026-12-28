//! What the conversation loop sends the agent and waits on (§16.8's dispatch
//! lane): the setters, a goal control, a native steer, a rewind and a fork.
//! Each is built here as the loop's one outstanding dispatch and answers its
//! own reply. While one is out the loop takes control commands only (see
//! `ConnectionShell::next_command`) and reads no updates, as when these were
//! awaited inline — so a Stop, a permission answer, a stop_task or a close
//! never waits behind one.

use super::*;
use crate::acp::dialect::{dialect_for, SessionFork};
use agent_client_protocol::schema::v1::{ErrorCode, ForkSessionResponse};

/// The dispatch the loop has outstanding. Resolves once the agent answered
/// and the reply went out; only a fork that succeeded resolves to `Some`,
/// and the loop then restarts on the forked session.
pub(super) type Dispatching<'a> = futures::future::BoxFuture<'a, Option<ForkExitInfo>>;

/// `session/set_mode`.
pub(super) fn set_mode<'a>(
    cx: ConnectionTo<Agent>,
    sid: SessionId,
    mode_id: String,
    reply: Option<SetterReply>,
    state: &'a Arc<RwLock<SessionState>>,
    emitter: &'a EventEmitter,
    agent_type: AgentType,
) -> Dispatching<'a> {
    Box::pin(async move {
        let req = SetSessionModeRequest::new(sid, mode_id.clone());
        let outcome = match cx.send_request_to(Agent, req).block_task().await {
            Ok(_) => {
                sync_synthesized_mode_option(state, emitter, &mode_id).await;
                emit_with_state(
                    state,
                    emitter,
                    AcpEvent::ModeChanged {
                        mode_id: mode_id.clone(),
                    },
                )
                .await;
                Ok(SetterOutcome::Confirmed { current: mode_id })
            }
            Err(e) => {
                emit_with_state(
                    state,
                    emitter,
                    AcpEvent::Error {
                        message: format!("Failed to set mode: {e}"),
                        agent_type: agent_type.to_string(),
                        code: Some(SET_MODE_FAILED_ERROR_CODE.to_string()),
                        details: None,
                        // Recoverable: a failed mode toggle leaves the
                        // connection alive.
                        terminal: false,
                    },
                )
                .await;
                Err(e.to_string())
            }
        };
        send_setter_reply(reply, outcome);
        None
    })
}

/// A config option, through the agent's own channel for it.
#[allow(clippy::too_many_arguments)]
pub(super) fn set_config_option<'a>(
    cx: ConnectionTo<Agent>,
    sid: SessionId,
    config_id: String,
    value_id: String,
    reply: Option<SetterReply>,
    state: &'a Arc<RwLock<SessionState>>,
    emitter: &'a EventEmitter,
    agent_type: AgentType,
) -> Dispatching<'a> {
    Box::pin(async move {
        let set_result = set_config_option_for_agent(
            agent_type, &cx, &sid, state, emitter, config_id, value_id,
        )
        .await;
        let outcome = match set_result {
            Ok(outcome) => Ok(outcome),
            Err(e) => {
                emit_with_state(
                    state,
                    emitter,
                    AcpEvent::Error {
                        message: format!("Failed to set config option: {e}"),
                        agent_type: agent_type.to_string(),
                        code: Some(SET_CONFIG_OPTION_FAILED_ERROR_CODE.to_string()),
                        details: None,
                        // Recoverable: a failed config-option toggle leaves
                        // the connection alive.
                        terminal: false,
                    },
                )
                .await;
                Err(e.to_string())
            }
        };
        send_setter_reply(reply, outcome);
        None
    })
}

/// A goal pause / clear (`goal_control_method`).
pub(super) fn goal_control<'a>(
    cx: ConnectionTo<Agent>,
    sid: SessionId,
    action: GoalControlAction,
    reply: Option<oneshot::Sender<bool>>,
    state: &'a Arc<RwLock<SessionState>>,
    emitter: &'a EventEmitter,
    agent_type: AgentType,
) -> Dispatching<'a> {
    Box::pin(async move {
        let method = state.read().await.goal_control_method.clone();
        let landed = match send_goal_control(&cx, &sid, action, &method).await {
            Ok(()) => true,
            Err(e) => {
                emit_with_state(
                    state,
                    emitter,
                    AcpEvent::Error {
                        message: format!("Failed to control goal: {e}"),
                        agent_type: agent_type.to_string(),
                        code: Some(GOAL_CONTROL_FAILED_ERROR_CODE.to_string()),
                        details: None,
                        // Recoverable: the goal is unchanged and the session
                        // is untouched.
                        terminal: false,
                    },
                )
                .await;
                false
            }
        };
        if let Some(reply) = reply {
            // Reply — never drop: the manager awaits this oneshot to decide
            // whether to follow up with an interrupt. A dead receiver is fine
            // — that caller went away, and the control itself already
            // happened. (Between turns there is no turn for the interrupt to
            // stop anyway.)
            let _ = reply.send(landed);
        }
        None
    })
}

/// A live-feedback message by the dialect's own way or `_session/steering`,
/// once the loop has checked it is aimed at the running turn. An agent that
/// knows no such method consumed nothing: the caller is told to send it as a
/// prompt, and the session steers no more.
///
/// Protocol round-trip only — the manager's cancellation-shielded task
/// records the note + broadcasts `FeedbackSubmitted` once this outcome
/// arrives (Fork's protocol/persistence split). The runtime pumps I/O on its
/// own task, so while this is out only the loop's own handling waits: other
/// dispatch commands and the session's updates, not control commands. A dead
/// receiver is fine — the reply is then moot (teardown), nothing to unwind.
/// The loop reads no update until `recorded` is released: the steer's user
/// turn is published before the reply that follows its echo.
#[allow(clippy::too_many_arguments)]
pub(super) fn steer<'a>(
    cx: ConnectionTo<Agent>,
    sid: SessionId,
    blocks: Vec<PromptInputBlock>,
    extension_frames: Vec<PromptInputBlock>,
    reply: oneshot::Sender<Result<SteerOutcome, AcpError>>,
    recorded: oneshot::Receiver<String>,
    state: &'a Arc<RwLock<SessionState>>,
    emitter: &'a EventEmitter,
    agent_type: AgentType,
) -> Dispatching<'a> {
    Box::pin(async move {
        let wire_blocks =
            crate::acp::prompt_admission::steer_wire_blocks(&blocks, extension_frames);
        let host = ConnectionHost {
            cx: &cx,
            state,
            emitter,
        };
        let answer = match dialect_for(agent_type).steer(&host, &sid.0, &wire_blocks) {
            Some(steer) => steer.await.map(Ok),
            None => send_steer_request(&cx, &sid, &wire_blocks)
                .await
                .map(|raw| parse_steer_outcome(&raw)),
        };
        let outcome = match answer {
            Ok(outcome) => outcome,
            Err(e) if e.code == ErrorCode::MethodNotFound => {
                tracing::warn!(target: "codeg_lib::acp::connection",
                    "[ACP] this agent takes no message during a turn: {e}"
                );
                state.write().await.native_steering = None;
                Ok(SteerOutcome::PromptRequired)
            }
            Err(e) => Err(AcpError::protocol(format!("Steering request failed: {e}"))),
        };
        if matches!(outcome, Ok(SteerOutcome::Injected)) {
            // A custom agent's history is codeg's own transcript, and only
            // codeg knows the steer happened (see `record_steer`). Recorded in
            // the encoding it went out in, and before the reply, so every
            // frame this loop takes in from here on lands after it.
            record_steer(
                agent_type,
                &sid.0,
                &map_prompt_blocks(wire_blocks.to_vec()),
            )
            .await;
        }
        let _ = reply.send(outcome);
        let _ = recorded.await;
        None
    })
}

/// A rewind by the dialect's own way or `_session/rewind`, once the loop has
/// checked the agent supports it. One that turns out to know no such method
/// stops offering it.
pub(super) fn rewind<'a>(
    cx: ConnectionTo<Agent>,
    sid: SessionId,
    cursor_id: String,
    reply: oneshot::Sender<Result<crate::acp::rewind::RewindOutcome, AcpError>>,
    state: &'a Arc<RwLock<SessionState>>,
    emitter: &'a EventEmitter,
    agent_type: AgentType,
) -> Dispatching<'a> {
    use crate::acp::rewind::{
        cursor_message, failed_rewind, parse_rewind_outcome, send_rewind_request,
    };
    Box::pin(async move {
        let host = ConnectionHost {
            cx: &cx,
            state,
            emitter,
        };
        let message_id = cursor_message(&cursor_id);
        let answer = match dialect_for(agent_type).rewind(&host, &sid.0, message_id) {
            Some(rewind) => rewind.await.map(Ok),
            None => send_rewind_request(&cx, &sid, &cursor_id)
                .await
                .map(|raw| parse_rewind_outcome(&raw)),
        };
        let outcome = match answer {
            Ok(outcome) => outcome,
            Err(e) => {
                if e.code == ErrorCode::MethodNotFound {
                    emit_with_state(
                        state,
                        emitter,
                        AcpEvent::RewindSupported { supported: false },
                    )
                    .await;
                }
                failed_rewind(&e)
            }
        };
        let _ = reply.send(outcome);
        None
    })
}

/// A fork by the dialect's own way or `session/fork`, once the loop has
/// checked the session may fork. Resolves to the forked session to restart on;
/// a failed fork answers `reply` here, and an agent that turns out to know no
/// such method stops offering it.
#[allow(clippy::too_many_arguments)]
pub(super) fn fork<'a>(
    cx: ConnectionTo<Agent>,
    sid: SessionId,
    fork_point: Option<crate::acp::fork::ForkPoint>,
    extensions: crate::acp::ext_launch::LaunchExtensions,
    reply: oneshot::Sender<Result<crate::acp::types::ForkProtocolResult, AcpError>>,
    inherited_mode_id: Option<String>,
    agent_type: AgentType,
    conn_id: &'a str,
    cwd: &'a str,
    mcp_servers: &'a [McpServer],
    state: &'a Arc<RwLock<SessionState>>,
    emitter: &'a EventEmitter,
) -> Dispatching<'a> {
    Box::pin(async move {
        // The fork's establishment starts here. A Grok catalog broadcast that
        // landed before it is already on this session's picker, and the
        // forked session's handshake is answered from the catalog it brought;
        // only one landing from now on can be newer than that handshake (see
        // `SessionState::grok_catalog_broadcast`).
        state.write().await.grok_catalog_broadcast = None;
        // Extension seam (§7.2, D17, D69): the fork's own result adjusts the
        // servers the resume after its `session/fork` carries — only
        // where the agent takes MCP entries over the wire at all — and its
        // instructions go the way the launch's went. Unchanged, and nothing
        // awaited, while extensions had no part in the fork.
        let fork_mcp_servers =
            crate::acp::ext_launch::fork_mcp_servers(mcp_servers, &extensions, || {
                agent_takes_codeg_mcp(agent_type)
            });
        let fork_instructions = if extensions.has_instructions() {
            crate::acp::ext_launch::plan_fork_instructions(state, &extensions).await
        } else {
            crate::acp::ext_launch::InstructionsDelivery::default()
        };
        let host = ConnectionHost {
            cx: &cx,
            state,
            emitter,
        };
        let own = SessionFork {
            session_id: &sid.0,
            cwd,
            point: fork_point.as_ref(),
        };
        let result = match dialect_for(agent_type).fork(&host, own) {
            Some(fork) => fork
                .await
                .map(|session_id| (ForkSessionResponse::new(session_id), None)),
            None => {
                crate::acp::fork::fork_session(
                    &cx,
                    &sid,
                    cwd,
                    fork_point.as_ref(),
                    fork_instructions.system_prompt.as_ref(),
                )
                .await
            }
        };
        match result {
            Ok((fork_response, fork_models_raw)) => {
                tracing::info!(target: "codeg_lib::acp::connection",
                    "[ACP] Fork succeeded: new_session_id={}",
                    fork_response.session_id.0
                );
                let fork_system_prompt = fork_instructions.system_prompt.clone();
                if extensions.needs_delivery() {
                    crate::acp::ext_launch::stash_fork_instructions(
                        state,
                        emitter,
                        &extensions,
                        fork_instructions,
                    )
                    .await;
                }
                // The forked session carries the fork's servers from now on:
                // their credentials stay until the connection is torn down (a
                // failed fork's go now).
                crate::acp::ext_launch::keep_fork_credentials(conn_id, extensions);
                Some(ForkExitInfo {
                    fork_response,
                    fork_models_raw,
                    inherited_mode_id,
                    original_session_id: sid.0.to_string(),
                    reply,
                    connection: cx,
                    mcp_servers: match fork_mcp_servers {
                        std::borrow::Cow::Owned(list) => Some(list),
                        std::borrow::Cow::Borrowed(_) => None,
                    },
                    system_prompt: fork_system_prompt,
                })
            }
            Err(e) => {
                if e.code == ErrorCode::MethodNotFound {
                    emit_with_state(state, emitter, AcpEvent::ForkSupported { supported: false })
                        .await;
                }
                let e =
                    AcpError::protocol(format!("session/fork failed: {}", agent_error_text(&e)));
                tracing::error!(target: "codeg_lib::acp::connection", "[ACP] Fork failed: {e}");
                let _ = reply.send(Err(e));
                None
            }
        }
    })
}

/// `_session/async_task/stop`, on a task of the connection's own (`cx.spawn`,
/// torn down with it, so no stale stop goes out after a disconnect, fork or
/// teardown): a control command, it waits behind no dispatch and holds none
/// up. Handled in both loops on purpose — background work is normally
/// launched by, and outlives, a turn. A connection already going down admits
/// no task: the reply is dropped and the caller sees the channel closed, as
/// for a command still queued at teardown.
pub(super) fn stop_async_task(
    cx: ConnectionTo<Agent>,
    sid: SessionId,
    task_id: String,
    reply: oneshot::Sender<Result<bool, AcpError>>,
) {
    let task_cx = cx.clone();
    let stop = async move {
        let _ = reply.send(send_stop_async_task_request(&task_cx, &sid, &task_id).await);
        // Never an error: a spawned task that fails takes the connection down.
        Ok(())
    };
    if let Err(e) = cx.spawn(stop) {
        tracing::debug!(target: "codeg_lib::acp::connection", "[ACP] async task stop not sent, the connection is going down: {e}");
    }
}
