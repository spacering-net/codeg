use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use codeg_acp::sources::{start, stops};
use sea_orm::DatabaseConnection;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use super::i18n::{self, Lang};
use super::message_formatter::format_agent_error;
use super::session_bridge::{ActiveSession, PendingPermission, SessionBridge};
use super::tool_detail::format_tool_call_detail;
use super::types::{ChannelMessageTarget, MessageLevel, RichMessage};
use crate::acp::current_connection::Settled;
use crate::acp::delegation::is_codeg_mcp_tool;
use crate::acp::internal_bus::InternalEventBus;
use crate::acp::lifecycle::turn_complete_status;
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{
    AcpEvent, ConnectionStatus, EventEnvelope, PermissionAnswerOrigin, PermissionOptionInfo,
    PromptInputBlock,
};

use crate::db::entities::conversation::ConversationStatus;
use crate::db::service::conversation_stop_service::{self, StopState};
use crate::db::service::{
    app_metadata_service, conversation_service, sender_context_service, thread_binding_service,
};
use crate::logging::throttle::{LagLogThrottle, LAG_LOG_WINDOW};
use crate::web::event_bridge::EventEmitter;

use super::manager::ChatChannelManager;

const FLUSH_INTERVAL_SECS: u64 = 10;
const BUFFER_FLUSH_THRESHOLD: usize = 500;
const MAX_MESSAGE_LEN: usize = 2000;
const MESSAGE_LANGUAGE_KEY: &str = "chat_message_language";
const COMMAND_PREFIX_KEY: &str = "chat_command_prefix";
const DEFAULT_COMMAND_PREFIX: &str = "/";

/// `emitter` must be the process-wide, long-lived emitter — NOT one looked up
/// per connection. This subscriber consumes `SessionStarted` asynchronously off
/// the broadcast bus, and connection cleanup removes the manager entry right
/// after queuing its terminal events, so a per-`connection_id` lookup can
/// legitimately come back empty by the time an event is handled. That would
/// leave a preserved conversation row created but never broadcast — invisible
/// to the user, which is the very failure being fixed (see
/// `emit_preserved_conversation`).
pub fn spawn_session_event_subscriber(
    bus: Arc<InternalEventBus>,
    bridge: Arc<Mutex<SessionBridge>>,
    manager: ChatChannelManager,
    conn_mgr: ConnectionManager,
    db_conn: DatabaseConnection,
    emitter: EventEmitter,
) -> JoinHandle<()> {
    let mut rx = bus.subscribe();
    let mut stopped = stops::changes();
    let metrics = Arc::clone(bus.metrics());

    tokio::spawn(async move {
        let mut last_heartbeat = Instant::now();
        let mut lag_throttle = LagLogThrottle::new(LAG_LOG_WINDOW);

        loop {
            tokio::select! {
                // In this order: the end of a turn that waited is heard as that.
                biased;
                result = rx.recv() => {
                    let envelope_arc = match result {
                        Ok(e) => e,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            metrics.lagged_count.fetch_add(n, Ordering::Relaxed);
                            if let Some(s) = lag_throttle.record(n) {
                                tracing::warn!(
                                    "[SessionEventSub] lagged: dropped {} events across \
                                     {} occurrence(s) in the last {}s",
                                    s.dropped,
                                    s.occurrences,
                                    LAG_LOG_WINDOW.as_secs()
                                );
                            }
                            continue;
                        }
                        Err(_) => break,
                    };

                    handle_acp_envelope(
                        envelope_arc.as_ref(),
                        &bridge,
                        &manager,
                        &conn_mgr,
                        &db_conn,
                        &emitter,
                    )
                    .await;
                }
                Ok(conversation_id) = stopped.recv() => {
                    on_stop_changed(conversation_id, &bridge, &manager, &conn_mgr, &db_conn).await;
                }
                _ = tokio::time::sleep(Duration::from_secs(FLUSH_INTERVAL_SECS)) => {
                    if last_heartbeat.elapsed() >= Duration::from_secs(FLUSH_INTERVAL_SECS) {
                        flush_progress(&bridge, &manager, &db_conn).await;
                        last_heartbeat = Instant::now();
                    }
                }
            }
        }
    })
}

async fn get_lang(db: &DatabaseConnection) -> Lang {
    app_metadata_service::get_value(db, MESSAGE_LANGUAGE_KEY)
        .await
        .ok()
        .flatten()
        .map(|v| Lang::from_str_lossy(&v))
        .unwrap_or_default()
}

async fn get_prefix(db: &DatabaseConnection) -> String {
    app_metadata_service::get_value(db, COMMAND_PREFIX_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| DEFAULT_COMMAND_PREFIX.to_string())
}

/// Phase 5: typed-envelope dispatcher. Replaces the prior JSON
/// `payload.get("type").as_str()` switch — every accessor we used to need
/// (type / connection_id / event-specific fields) is now a structural
/// match on `AcpEvent`, with no `unwrap_or("")` defensive fallbacks.
async fn handle_acp_envelope(
    envelope: &EventEnvelope,
    bridge: &Arc<Mutex<SessionBridge>>,
    manager: &ChatChannelManager,
    conn_mgr: &ConnectionManager,
    db: &DatabaseConnection,
    emitter: &EventEmitter,
) {
    let connection_id = envelope.connection_id.as_str();

    match &envelope.payload {
        AcpEvent::SessionStarted { session_id } => {
            let mut guard = bridge.lock().await;
            if let Some(session) = guard.get_mut(connection_id) {
                // Guarded bind — the bridge registers `conversation_id` up
                // front, so this writes onto an ALREADY-bound row and would
                // otherwise overwrite the id its history hangs off if the
                // session was re-minted (codeg#500). Whichever of this
                // subscriber and the lifecycle one wins the race, the loser
                // gets `None` and the row is preserved exactly once.
                let (conversation_id, kind) = (session.conversation_id, session.agent_type);
                let bound = conn_mgr
                    .bind_session(db, conversation_id, connection_id, kind, session_id)
                    .await;
                match bound {
                    Ok((_, preserved)) => {
                        crate::commands::conversations::emit_preserved_conversation(
                            emitter, db, preserved,
                        )
                        .await;
                    }
                    // A CONFLICT is permanent and disqualifying: the session
                    // belongs to a different conversation row, so this route
                    // will never be able to hold it. Dispatching the kickoff
                    // would file the task's opening turn into the HOLDER row's
                    // transcript while every event named this one.
                    //
                    // The ROUTE is torn down, not just this one prompt.
                    // Withholding the kickoff alone would be illusory in two
                    // ways: `pending_prompt` is picked up again by the
                    // `TurnComplete` arm below, which re-sends a deferred
                    // kickoff WITHOUT re-checking ownership; and the bridge
                    // entry would survive, so the remote user's NEXT message
                    // finds it and dispatches through `send_prompt` just the
                    // same. Either way the turn lands in the holder row's
                    // transcript.
                    //
                    // So this takes the file's established terminal path,
                    // identical to a terminal `AcpEvent::Error`: drop the
                    // bridge entry, tell the requester, mark the conversation
                    // `Cancelled`, and clear the persisted channel→session
                    // route. The connection itself is deliberately NOT
                    // cancelled — the terminal-error path does not either, and
                    // another surface may legitimately own it.
                    //
                    // Every OTHER error keeps the previous behaviour and falls
                    // through to the send. Those are dominated by transient
                    // SQLite contention, and `pending_prompt` is consumed by
                    // `.take()` below — tearing the route down for one would
                    // kill a session that was about to work.
                    //
                    // GATED ON THE EVENT STILL BEING CURRENT. A `Conflict`
                    // proves the session in THIS envelope belongs elsewhere; it
                    // does NOT prove the route is bad, because the envelope may
                    // be stale. This subscriber and the lifecycle one drain the
                    // bus independently, so after a fork advances the row from
                    // S1 to S2 (leaving a sibling holding S1) a backed-up
                    // `SessionStarted{S1}` still arrives here and conflicts
                    // against that sibling — while the route itself is happily
                    // on S2. Tearing down on that would destroy a healthy
                    // session, which is strictly worse than the misfiling this
                    // arm exists to prevent. Only act when the connection's
                    // live session is still the one that just failed to bind;
                    // anything else (including a connection that has already
                    // gone away, where we cannot tell) falls back to the old
                    // log-and-continue.
                    Err(crate::db::error::DbError::Conflict(detail)) => {
                        let channel_id = session.channel_id;
                        let sender_id = session.sender_id.clone();
                        let target = session.target.clone();
                        let conv_id = session.conversation_id;

                        let is_current = match conn_mgr.get_state(connection_id).await {
                            Some(state) => {
                                state.read().await.external_id.as_deref() == Some(session_id.as_str())
                            }
                            None => false,
                        };
                        if !is_current {
                            tracing::warn!(
                                conversation_id = conv_id,
                                detail,
                                stale_session = %session_id,
                                "[SessionEventSub] stale SessionStarted conflicts; leaving the \
                                 route alone because the connection has moved on"
                            );
                            return;
                        }

                        tracing::warn!(
                            conversation_id = conv_id,
                            detail,
                            "[SessionEventSub] session belongs to another conversation; \
                             tearing down the chat route rather than misfiling into it"
                        );
                        guard.remove(connection_id);
                        drop(guard);

                        // Persisted route cleared BEFORE the notification await.
                        // `leave_conversation` deletes by (channel, sender,
                        // target) with no compare-and-swap, so any await ahead
                        // of it widens a window in which a REPLACEMENT route for
                        // the same chat thread gets created and then wiped by
                        // this handler. Nothing here needs the send to have
                        // happened first.
                        let _ = conversation_service::fail_turn(db, conv_id).await;
                        leave_conversation(db, channel_id, &sender_id, &target).await;

                        let lang = get_lang(db).await;
                        let _ = manager
                            .send_to_target(
                                &target,
                                &RichMessage::error(match lang {
                                    Lang::ZhCn | Lang::ZhTw => {
                                        "无法启动任务：该智能体会话已归属于另一个对话。"
                                            .to_string()
                                    }
                                    _ => "Could not start the task: this agent session \
                                          already belongs to another conversation."
                                        .to_string(),
                                }),
                            )
                            .await;
                        return;
                    }
                    Err(e) => tracing::warn!(
                        conversation_id = session.conversation_id,
                        error = %e,
                        "[SessionEventSub] failed to bind the session id"
                    ),
                }

                if let Some(prompt_text) = session.pending_prompt.take() {
                    // Clone so the prompt can be RESTORED (not dropped) if a turn
                    // is already in flight — see the TurnInProgress arm below.
                    let blocks = vec![PromptInputBlock::Text {
                        text: prompt_text.clone(),
                    }];
                    if let Err(e) = conn_mgr
                        .send_prompt(
                            connection_id,
                            blocks,
                            crate::acp::prompt_admission::PromptSource::chat_channel(),
                        )
                        .await
                        .and_then(crate::acp::types::PromptSendOutcome::into_result)
                    {
                        // A turn is already in flight on this shared connection
                        // (another client raced this kickoff between
                        // SessionStarted and here). Transient, not a failure —
                        // RESTORE the pending prompt so the TurnComplete handler
                        // retries the kickoff once the in-flight turn finishes,
                        // instead of silently dropping the task's initial prompt.
                        if matches!(e, crate::acp::error::AcpError::TurnInProgress) {
                            session.pending_prompt = Some(prompt_text);
                            tracing::warn!(
                                "[SessionEventSub] kickoff deferred; a turn is already in \
                                 progress, will retry on TurnComplete"
                            );
                            let target = session.target.clone();
                            let lang = get_lang(db).await;
                            let msg = RichMessage::info(
                                super::i18n::task_deferred_busy(lang).to_string(),
                            );
                            let _ = manager.send_to_target(&target, &msg).await;
                        } else {
                            tracing::error!("[SessionEventSub] failed to send pending prompt: {e}");
                            let target = session.target.clone();
                            let msg = RichMessage::error(format!("Failed to send task: {e}"));
                            let _ = manager.send_to_target(&target, &msg).await;
                        }
                    }
                }
            }
        }

        AcpEvent::ContentDelta {
            text,
            parent_tool_use_id,
            ..
        } => {
            // Chat channels mirror the MAIN thread only: a Claude subagent's
            // parented transcript chunks belong to the Agent capsule, not the
            // channel message stream.
            if parent_tool_use_id.is_some() {
                return;
            }
            // Collect flush info under the lock, then release before any IO.
            let flush_info: Option<(ChannelMessageTarget, String, Option<String>)> = {
                let mut guard = bridge.lock().await;
                match guard.get_mut(connection_id) {
                    Some(session) => {
                        session.content_buffer.push_str(text);
                        if session.content_buffer.len() >= BUFFER_FLUSH_THRESHOLD
                            && session.last_flushed.elapsed() >= Duration::from_secs(2)
                        {
                            session.last_flushed = Instant::now();
                            Some((
                                session.target.clone(),
                                session.agent_type.to_string(),
                                session.tool_calls.last().cloned(),
                            ))
                        } else {
                            None
                        }
                    }
                    None => None,
                }
            };

            if let Some((target, agent_label, last_tool)) = flush_info {
                let lang = get_lang(db).await;
                let mut status = super::i18n::agent_responding(lang, &agent_label);
                if let Some(tool) = last_tool {
                    status.push_str(&format!(" | {tool}"));
                }
                let msg = RichMessage::info(status);
                let _ = manager.send_to_target(&target, &msg).await;
            }
        }

        AcpEvent::ToolCall {
            tool_call_id,
            title,
            raw_input,
            ..
        } => {
            let mut guard = bridge.lock().await;
            if let Some(session) = guard.get_mut(connection_id) {
                // Store title for progress indicator; store raw_input for later
                session.tool_calls.push(title.clone());
                if let Some(input) = raw_input.as_deref() {
                    session
                        .tool_call_inputs
                        .insert(tool_call_id.clone(), input.to_string());
                }
            }
        }

        AcpEvent::ToolCallUpdate {
            tool_call_id,
            title,
            status,
            raw_input,
            ..
        } => {
            let mut guard = bridge.lock().await;
            if let Some(session) = guard.get_mut(connection_id) {
                // Accumulate raw_input if newly available
                if let Some(input) = raw_input.as_deref() {
                    session
                        .tool_call_inputs
                        .insert(tool_call_id.clone(), input.to_string());
                }

                if status.as_deref() == Some("completed") {
                    let effective_title = title.as_deref().unwrap_or("tool");
                    let stored_input = session.tool_call_inputs.remove(tool_call_id);
                    // What comes of them the chat hears by itself
                    // (`AgentsAtWork`).
                    if is_agent_tool(effective_title) {
                        return;
                    }
                    let target = session.target.clone();
                    let input_ref = stored_input.as_deref().or(raw_input.as_deref());
                    let body =
                        format!(">> {}", format_tool_call_detail(effective_title, input_ref));
                    drop(guard);
                    let msg = RichMessage::info(body);
                    let _ = manager.send_to_target(&target, &msg).await;
                }
            }
        }

        // Told a moment later, those that started close together at once
        // (`flush_progress`), or with the end of the turn.
        AcpEvent::AgentsAtWork { agents, .. } => {
            let mut guard = bridge.lock().await;
            if let Some(session) = guard.get_mut(connection_id) {
                let known = |id: i32| session.agents.iter().any(|(known, _)| *known == id);
                let new = agents.iter().filter(|agent| !known(agent.conversation_id));
                let new: Vec<String> = new.map(|agent| agent.label()).collect();
                session.new_agents.extend(new);
                session.agents =
                    agents.iter().map(|agent| (agent.conversation_id, agent.label())).collect();
            }
        }

        // The agents are through, and nothing of theirs began another turn.
        AcpEvent::BackgroundWorkEnded { agent_type } => {
            let session = {
                let guard = bridge.lock().await;
                guard
                    .get(connection_id)
                    .map(|s| (s.target.clone(), s.conversation_id, s.agent_type))
            };
            let Some((target, conv_id, kind)) = session else {
                return;
            };
            let _ = conn_mgr
                .settle_status(db, conv_id, connection_id, kind, Settled::Completed)
                .await;
            let lang = get_lang(db).await;
            let msg = RichMessage::info(i18n::background_work_ended(lang))
                .with_title(i18n::task_done_title(lang))
                .with_field("Agent", agent_type);
            let _ = manager.send_to_target(&target, &msg).await;
        }

        AcpEvent::PermissionRequest {
            request_id,
            tool_call,
            options,
            // The chat-channel bridge renders one card per event, so the
            // queued-behind count is not part of its message shape.
            queued: _,
        } => {
            let mut guard = bridge.lock().await;
            if let Some(session) = guard.get_mut(connection_id) {
                let channel_id = session.channel_id;
                let sender_id = session.sender_id.clone();
                let target = session.target.clone();

                let auto_approve =
                    sender_context_service::get_or_create(db, channel_id, &sender_id)
                        .await
                        .map(|ctx| ctx.auto_approve)
                        .unwrap_or(false);

                // Auto-approve answers one call at a time, with the allow-once
                // option (see `allow_once_in`). A request without one goes to
                // the chat like any other, for the sender to answer.
                let auto_option = if auto_approve {
                    PermissionOptionInfo::allow_once_in(options).map(|o| o.option_id.clone())
                } else {
                    None
                };
                if let Some(oid) = auto_option {
                    drop(guard);
                    // Hand the answer over without waiting for it to settle:
                    // this loop serves every bridged connection, and the
                    // answering one may be busy awaiting an agent RPC.
                    // Nothing here depends on the outcome.
                    let _ = conn_mgr
                        .submit_permission_answer(
                            connection_id,
                            request_id,
                            &oid,
                            PermissionAnswerOrigin::ChatChannel,
                        )
                        .await;
                    return;
                }

                let tool_title = tool_call
                    .get("title")
                    .and_then(|v| v.as_str())
                    .or_else(|| tool_call.get("tool_name").and_then(|v| v.as_str()))
                    .unwrap_or("Unknown tool");

                // Extract detail from rawInput / raw_input in the tool_call object
                let raw_input_str = tool_call
                    .get("rawInput")
                    .or_else(|| tool_call.get("raw_input"))
                    .and_then(|v| match v {
                        serde_json::Value::String(s) => Some(s.clone()),
                        serde_json::Value::Null => None,
                        other => Some(other.to_string()),
                    });
                let tool_desc = format_tool_call_detail(tool_title, raw_input_str.as_deref());

                session.permission_pending = Some(PendingPermission {
                    request_id: request_id.clone(),
                    tool_description: tool_desc.clone(),
                    options: options.clone(),
                    sent_message_id: None,
                });

                drop(guard);

                let lang = get_lang(db).await;
                let prefix = get_prefix(db).await;
                let mut body = match lang {
                    Lang::ZhCn | Lang::ZhTw => {
                        format!("Agent 请求权限: {tool_desc}\n\n{prefix}approve 批准 | {prefix}deny 拒绝 | {prefix}approve always 自动批准")
                    }
                    _ => {
                        format!("Agent requests permission: {tool_desc}\n\n{prefix}approve | {prefix}deny | {prefix}approve always")
                    }
                };
                // Auto-approve is on, yet this request reached the chat.
                if auto_approve {
                    body.push_str(match lang {
                        Lang::ZhCn | Lang::ZhTw => {
                            "\n\n自动批准跳过了这个请求：它没有「只允许这一次」的选项。"
                        }
                        _ => "\n\nAuto-approve skipped this request: it has no allow-once option.",
                    });
                }

                let msg = RichMessage {
                    title: Some(match lang {
                        Lang::ZhCn | Lang::ZhTw => "权限请求".to_string(),
                        _ => "Permission Request".to_string(),
                    }),
                    body,
                    fields: Vec::new(),
                    level: MessageLevel::Warning,
                };
                let _ = manager.send_to_target(&target, &msg).await;
            }
        }

        AcpEvent::TurnComplete {
            stop_reason,
            failure,
            agent_type,
            agents_at_work,
            ..
        } => {
            let mut guard = bridge.lock().await;
            if let Some(session) = guard.get_mut(connection_id) {
                let target = session.target.clone();
                let (conv_id, kind) = (session.conversation_id, session.agent_type);
                let content = std::mem::take(&mut session.content_buffer);
                let tool_count = session.tool_calls.len();
                session.tool_calls.clear();
                session.last_flushed = Instant::now();
                // A kickoff prompt deferred by `SessionStarted` (the connection
                // was already mid-turn for another client) waits here. Take it
                // BEFORE dropping the guard so a second TurnComplete can't
                // double-send it; retry below once the lock is released.
                let deferred_kickoff = session.pending_prompt.take();
                // Said below.
                session.new_agents.clear();
                let agents: Vec<&str> =
                    session.agents.iter().map(|(_, name)| name.as_str()).collect();
                let agents = agents.join(", ");
                // It gave way to a message, or went with its connection, and the
                // chat knows what it stopped on.
                let told = session.told_stop.is_some() && failure.is_some();
                drop(guard);

                let lang = get_lang(db).await;
                let body = format_completion(&content, tool_count, lang);

                let failed = failure.is_some()
                    || turn_complete_status(stop_reason) == Some(ConversationStatus::Cancelled);
                let msg = if failed {
                    RichMessage::error(body)
                } else {
                    RichMessage::info(body)
                };
                // What it said goes out as ever; the task isn't done before the
                // agents it started are.
                let goes_on = !failed && *agents_at_work;
                let msg = msg
                    .with_title(match (failed, goes_on) {
                        (true, _) => i18n::task_failed_title(lang),
                        (false, true) => i18n::task_goes_on_title(lang),
                        (false, false) => i18n::task_done_title(lang),
                    })
                    .with_field("Agent", agent_type);
                let msg = match goes_on {
                    true if agents.is_empty() => msg,
                    true => msg.with_field(i18n::agents_at_work_label(lang), agents),
                    false => msg.with_field(
                        i18n::stop_reason_label(lang),
                        match failure {
                            Some(failure) => failure.clone(),
                            None => localize_stop_reason(stop_reason, lang),
                        },
                    ),
                };

                // Before the message, whose delivery may take long: the next turn
                // may have begun, or failed, by then.
                if stop_reason == "end_turn" && failure.is_none() && !goes_on {
                    let _ = conn_mgr
                        .settle_status(db, conv_id, connection_id, kind, Settled::Completed)
                        .await;
                }
                if !told {
                    let _ = manager.send_to_target(&target, &msg).await;
                }

                // Retry the deferred kickoff now the turn that blocked it ended.
                // If yet ANOTHER turn slipped in (another client raced this
                // TurnComplete), restore the prompt for the next TurnComplete —
                // never drop it.
                if let Some(prompt_text) = deferred_kickoff {
                    let blocks = vec![PromptInputBlock::Text {
                        text: prompt_text.clone(),
                    }];
                    if let Err(e) = conn_mgr
                        .send_prompt(
                            connection_id,
                            blocks,
                            crate::acp::prompt_admission::PromptSource::chat_channel(),
                        )
                        .await
                        .and_then(crate::acp::types::PromptSendOutcome::into_result)
                    {
                        if matches!(e, crate::acp::error::AcpError::TurnInProgress) {
                            let mut g = bridge.lock().await;
                            if let Some(s) = g.get_mut(connection_id) {
                                s.pending_prompt = Some(prompt_text);
                            }
                            tracing::warn!(
                                "[SessionEventSub] deferred kickoff still blocked; will retry on \
                                 next TurnComplete"
                            );
                        } else {
                            tracing::error!("[SessionEventSub] failed to send deferred kickoff: {e}");
                            let msg = RichMessage::error(format!("Failed to send task: {e}"));
                            let _ = manager.send_to_target(&target, &msg).await;
                        }
                    }
                }
            }
        }

        AcpEvent::Error {
            message,
            agent_type,
            code,
            terminal,
            ..
        } => {
            // Non-terminal Errors (`turn_failure_error_event`,
            // `session/load` fallback, empty-prompt rejection, SetMode /
            // SetConfigOption failures) leave the ACP connection alive —
            // the next prompt on the same session will still work. Posting
            // the error to the channel is useful, but tearing down the
            // bridge session and flipping the conversation row to
            // Cancelled would break remote chat-channel users (their next
            // message would spawn a brand-new session, losing context).
            // The lifecycle worker mirrors this gating; see F2 in the
            // v0.14.3 sub-agent delegation post-mortem.
            let lang = get_lang(db).await;
            let msg = format_agent_error(agent_type, code.as_deref(), message, lang);

            if !*terminal {
                let target = {
                    let guard = bridge.lock().await;
                    guard.get(connection_id).map(|s| s.target.clone())
                };
                if let Some(target) = target {
                    let _ = manager.send_to_target(&target, &msg).await;
                }
                return;
            }

            if let Some(session) = let_go(bridge, connection_id).await {
                let _ = manager.send_to_target(&session.target, &msg).await;

                let (conv_id, kind) = (session.conversation_id, session.agent_type);
                let _ = conn_mgr
                    .settle_status(db, conv_id, connection_id, kind, Settled::Failed)
                    .await;
                move_route(db, &session, connection_id, None).await;
            }
        }

        // The conversation goes on at another connection, maybe with another
        // agent, and the chat with it.
        AcpEvent::ConnectionReplaced {
            by_connection_id,
            instance,
        } => {
            let mut guard = bridge.lock().await;
            if let Some(session) = guard.follow(connection_id, by_connection_id, instance.kind()) {
                move_route(db, session, connection_id, Some(by_connection_id)).await;
            }
        }

        // A conversation that waited while its connection closed goes on on one
        // opened for it, and the chat with it.
        AcpEvent::ConversationLinked { conversation_id, .. } => {
            let mut guard = bridge.lock().await;
            let Some(session) = guard.in_conversation_mut(*conversation_id) else {
                return;
            };
            let left = session.connection_id.clone();
            if left == connection_id || conn_mgr.get_state(&left).await.is_some() {
                return;
            }
            let kind = match conn_mgr.get_state(connection_id).await {
                Some(state) => state.read().await.agent_type,
                None => session.agent_type,
            };
            if let Some(session) = guard.follow(&left, connection_id, kind) {
                move_route(db, session, &left, Some(connection_id)).await;
            }
        }

        AcpEvent::StatusChanged { status } => {
            if matches!(
                status,
                ConnectionStatus::Disconnected | ConnectionStatus::Error
            ) {
                if let Some(session) = let_go(bridge, connection_id).await {
                    move_route(db, &session, connection_id, None).await;
                }
            }
        }

        _ => {}
    }
}

/// The session of `connection_id`, which is gone, taken from its chat. One whose
/// conversation waits stays the chat's, and goes on on another connection.
async fn let_go(
    bridge: &Arc<Mutex<SessionBridge>>,
    connection_id: &str,
) -> Option<ActiveSession> {
    let mut bridge = bridge.lock().await;
    let waits = bridge.get(connection_id)?.told_stop.is_some();
    if waits {
        return None;
    }
    bridge.remove(connection_id)
}

/// The stop of a conversation began, changed or is over. Its chat hears once what
/// it stopped on, until when it waits, and how it goes on.
async fn on_stop_changed(
    conversation_id: i32,
    bridge: &Arc<Mutex<SessionBridge>>,
    manager: &ChatChannelManager,
    conn_mgr: &ConnectionManager,
    db: &DatabaseConnection,
) {
    let Ok(stop) = conversation_stop_service::get(db, conversation_id).await else {
        return;
    };
    let mut guard = bridge.lock().await;
    let Some(session) = guard.in_conversation_mut(conversation_id) else {
        return;
    };
    let Some(stop) = stop else {
        session.told_stop = None;
        // Over, and nothing has it open.
        let left = session.connection_id.clone();
        if conn_mgr.get_state(&left).await.is_none() {
            if let Some(session) = guard.remove(&left) {
                move_route(db, &session, &left, None).await;
            }
        }
        return;
    };
    if stop.state == StopState::Taken {
        session.told_stop = None;
        return;
    }
    let until = stop.until.filter(|_| stop.state == StopState::Waiting);
    let told = Some((stop.attempt_id.clone(), until));
    if session.told_stop == told {
        return;
    }
    session.told_stop = told;
    let target = session.target.clone();
    let agent = session.agent_type.to_string();
    let content = std::mem::take(&mut session.content_buffer);
    let tool_count = std::mem::take(&mut session.tool_calls).len();
    drop(guard);

    let lang = get_lang(db).await;
    let mut body = match until {
        Some(at) => i18n::waits_for_the_limit(lang, &start::clock(at, Utc::now())),
        None => i18n::asks_how_to_go_on(lang).to_string(),
    };
    if !content.is_empty() {
        body = format!("{}\n\n{body}", format_completion(&content, tool_count, lang));
    }
    let mut msg = RichMessage::info(body)
        .with_title(i18n::agent_paused_title(lang))
        .with_field("Agent", agent);
    if let Some(failure) = conversation_stop_service::failure_of(&stop) {
        msg = msg.with_field(i18n::stop_reason_label(lang), failure.message);
    }
    msg.level = MessageLevel::Warning;
    let _ = manager.send_to_target(&target, &msg).await;
}

async fn flush_progress(
    bridge: &Arc<Mutex<SessionBridge>>,
    manager: &ChatChannelManager,
    db: &DatabaseConnection,
) {
    let lang = get_lang(db).await;
    let updates: Vec<(ChannelMessageTarget, String)> = {
        let mut guard = bridge.lock().await;
        let mut out = Vec::new();
        for session in guard.all_sessions_mut() {
            if !session.new_agents.is_empty() {
                let names = std::mem::take(&mut session.new_agents).join(", ");
                out.push((session.target.clone(), i18n::agents_started(lang, &names)));
            }
            if !session.content_buffer.is_empty()
                && session.last_flushed.elapsed() >= Duration::from_secs(FLUSH_INTERVAL_SECS)
            {
                session.last_flushed = Instant::now();
                let last_tool = session.tool_calls.last().cloned();
                let agent_label = session.agent_type.to_string();
                let mut status = super::i18n::agent_responding(lang, &agent_label);
                if let Some(tool) = last_tool {
                    status.push_str(&format!(" | {tool}"));
                }
                out.push((session.target.clone(), status));
            }
        }
        out
    };

    for (target, text) in updates {
        let msg = RichMessage::info(text);
        let _ = manager.send_to_target(&target, &msg).await;
    }
}

/// The conversation of `session`'s chat is open on `to` from now on instead of
/// `from`; `None` leaves it to the chat's next message to open it again. A
/// chat that has gone to another connection since stays there.
pub(super) async fn move_route(
    db: &DatabaseConnection,
    session: &ActiveSession,
    from: &str,
    to: Option<&str>,
) {
    let target = &session.target;
    if !target.is_telegram_forum_topic() {
        let (channel_id, sender_id) = (session.channel_id, &session.sender_id);
        let _ = sender_context_service::move_connection(db, channel_id, sender_id, from, to).await;
        return;
    }
    let _ = thread_binding_service::move_connection(db, target, from, to).await;
}

/// Let go of the connection of a chat whose session turned out to be another
/// conversation's.
async fn leave_conversation(
    db: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    target: &ChannelMessageTarget,
) {
    if target.is_telegram_forum_topic() {
        if let Ok(Some(binding)) = thread_binding_service::get_by_target(db, target).await {
            let _ = thread_binding_service::clear_connection(db, binding.id).await;
        }
    } else {
        let _ = sender_context_service::clear_session(db, channel_id, sender_id).await;
    }
}

fn format_completion(content: &str, tool_count: usize, lang: Lang) -> String {
    if content.is_empty() {
        return match lang {
            Lang::ZhCn | Lang::ZhTw => format!("(无文本输出, {tool_count} 次工具调用)"),
            _ => format!("(No text output, {tool_count} tool calls)"),
        };
    }

    if content.len() <= MAX_MESSAGE_LEN {
        let mut body = content.to_string();
        if tool_count > 0 {
            body.push_str(&format!(
                "\n\n[{} {}]",
                tool_count,
                match lang {
                    Lang::ZhCn | Lang::ZhTw => "次工具调用",
                    _ => "tool calls",
                }
            ));
        }
        return body;
    }

    // Truncate long content (use char boundaries to avoid panic on multi-byte)
    let head_end = content
        .char_indices()
        .nth(500)
        .map(|(i, _)| i)
        .unwrap_or(content.len());
    let head = &content[..head_end];
    let tail_start = content
        .char_indices()
        .rev()
        .nth(499)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let tail = &content[tail_start..];

    match lang {
        Lang::ZhCn | Lang::ZhTw => {
            format!(
                "{head}\n\n...\n\n{tail}\n\n[完整回复: {} 字符, {tool_count} 次工具调用]",
                content.len()
            )
        }
        _ => {
            format!(
                "{head}\n\n...\n\n{tail}\n\n[Full response: {} chars, {tool_count} tool calls]",
                content.len()
            )
        }
    }
}

fn localize_stop_reason(reason: &str, lang: Lang) -> String {
    match lang {
        Lang::ZhCn => match reason {
            "end_turn" => "正常结束",
            "cancelled" => "已取消",
            "max_tokens" => "达到最大长度",
            "stop_sequence" => "遇到停止序列",
            "error" => "错误",
            "timeout" => "超时",
            other => other,
        },
        Lang::ZhTw => match reason {
            "end_turn" => "正常結束",
            "cancelled" => "已取消",
            "max_tokens" => "達到最大長度",
            "stop_sequence" => "遇到停止序列",
            "error" => "錯誤",
            "timeout" => "逾時",
            other => other,
        },
        Lang::Ja => match reason {
            "end_turn" => "正常終了",
            "cancelled" => "キャンセル",
            "max_tokens" => "最大トークン数到達",
            "stop_sequence" => "停止シーケンス",
            "error" => "エラー",
            "timeout" => "タイムアウト",
            other => other,
        },
        Lang::Ko => match reason {
            "end_turn" => "정상 종료",
            "cancelled" => "취소됨",
            "max_tokens" => "최대 길이 도달",
            "stop_sequence" => "정지 시퀀스",
            "error" => "오류",
            "timeout" => "시간 초과",
            other => other,
        },
        Lang::Es => match reason {
            "end_turn" => "Finalizado",
            "cancelled" => "Cancelado",
            "max_tokens" => "Longitud máxima alcanzada",
            "error" => "Error",
            "timeout" => "Tiempo agotado",
            other => other,
        },
        Lang::De => match reason {
            "end_turn" => "Abgeschlossen",
            "cancelled" => "Abgebrochen",
            "max_tokens" => "Maximale Länge erreicht",
            "error" => "Fehler",
            "timeout" => "Zeitüberschreitung",
            other => other,
        },
        Lang::Fr => match reason {
            "end_turn" => "Terminé",
            "cancelled" => "Annulé",
            "max_tokens" => "Longueur maximale atteinte",
            "error" => "Erreur",
            "timeout" => "Délai dépassé",
            other => other,
        },
        Lang::Pt => match reason {
            "end_turn" => "Concluído",
            "cancelled" => "Cancelado",
            "max_tokens" => "Comprimento máximo atingido",
            "error" => "Erro",
            "timeout" => "Tempo esgotado",
            other => other,
        },
        Lang::Ar => match reason {
            "end_turn" => "اكتمل",
            "cancelled" => "ملغى",
            "max_tokens" => "تم بلوغ الحد الأقصى",
            "error" => "خطأ",
            "timeout" => "انتهت المهلة",
            other => other,
        },
        Lang::En => match reason {
            "end_turn" => "Completed",
            "cancelled" => "Cancelled",
            "max_tokens" => "Max length reached",
            "stop_sequence" => "Stop sequence",
            "error" => "Error",
            "timeout" => "Timeout",
            other => other,
        },
    }
    .to_string()
}

/// Whether a call's title is one of codeg's own tools an agent starts, tells
/// and looks after others with.
fn is_agent_tool(title: &str) -> bool {
    ["start_agent", "tell_agent", "list_agents", "stop_agent"]
        .iter()
        .any(|tool| is_codeg_mcp_tool(title, tool))
}

/// What the chat reads, through the real `handle_acp_envelope` and a backend
/// that records it.
#[cfg(test)]
mod relay_tests {
    use super::*;
    use crate::acp::manager::ConnectionManager;
    use crate::chat_channel::error::ChatChannelError;
    use crate::chat_channel::manager::ChatChannelManager;
    use crate::chat_channel::session_bridge::{ActiveSession, SessionBridge};
    use crate::chat_channel::traits::ChatChannelBackend;
    use crate::chat_channel::types::{
        ChannelConnectionStatus, ChannelType, IncomingCommand, RichMessage, SentMessageId,
    };
    use crate::db::test_helpers;
    use crate::models::agent::AgentType;
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::{mpsc, Mutex};

    type Head = (String, Vec<String>);

    /// Channel backend that records every message body sent to it, so tests can
    /// assert the EXACT number/content of channel lines (token consumption alone
    /// can't catch a duplicate that re-creates the token).
    #[derive(Clone, Default)]
    pub(super) struct Recorder {
        msgs: Arc<Mutex<Vec<String>>>,
        /// The title and the fields' values of each.
        heads: Arc<Mutex<Vec<Head>>>,
    }
    struct RecordingBackend {
        rec: Recorder,
    }

    #[async_trait]
    impl ChatChannelBackend for RecordingBackend {
        fn channel_type(&self) -> ChannelType {
            ChannelType::Telegram
        }
        async fn start(
            &self,
            _command_tx: mpsc::Sender<IncomingCommand>,
        ) -> Result<(), ChatChannelError> {
            Ok(())
        }
        async fn stop(&self) -> Result<(), ChatChannelError> {
            Ok(())
        }
        async fn status(&self) -> ChannelConnectionStatus {
            ChannelConnectionStatus::Connected
        }
        async fn send_message(&self, text: &str) -> Result<SentMessageId, ChatChannelError> {
            self.rec.msgs.lock().await.push(text.to_string());
            Ok(SentMessageId("1".into()))
        }
        async fn send_rich_message(
            &self,
            message: &RichMessage,
        ) -> Result<SentMessageId, ChatChannelError> {
            self.rec.msgs.lock().await.push(message.body.clone());
            let fields = message.fields.iter().map(|(_, value)| value.clone());
            let title = message.title.clone().unwrap_or_default();
            self.rec.heads.lock().await.push((title, fields.collect()));
            Ok(SentMessageId("1".into()))
        }
        async fn test_connection(&self) -> Result<(), ChatChannelError> {
            Ok(())
        }
    }

    /// Build a bridge seeded with one session + a manager wired to a
    /// recording backend on channel 7. Returns the message recorder.
    pub(super) async fn harness() -> (Arc<Mutex<SessionBridge>>, ChatChannelManager, Recorder) {
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));
        bridge.lock().await.register(
            "conn".into(),
            ActiveSession {
                channel_id: 7,
                sender_id: "u".into(),
                target: crate::chat_channel::types::ChannelMessageTarget::channel(7),
                conversation_id: 1,
                connection_id: "conn".into(),
                agent_type: AgentType::ClaudeCode,
                content_buffer: String::new(),
                tool_calls: Vec::new(),
                tool_call_inputs: HashMap::new(),
                agents: Vec::new(),
                new_agents: Vec::new(),
                last_flushed: Instant::now(),
                pending_prompt: None,
                told_stop: None,
                permission_pending: None,
            },
        );
        let chat = ChatChannelManager::new();
        let rec = Recorder::default();
        chat.add_channel(
            7,
            "test".into(),
            ChannelType::Telegram,
            Box::new(RecordingBackend { rec: rec.clone() }),
        )
        .await
        .unwrap();
        (bridge, chat, rec)
    }

    async fn hears(
        payload: AcpEvent,
        (bridge, chat): (&Arc<Mutex<SessionBridge>>, &ChatChannelManager),
        db: &crate::db::AppDatabase,
    ) {
        let envelope = EventEnvelope {
            seq: 1,
            connection_id: "conn".into(),
            payload,
        };
        let conn = ConnectionManager::new();
        handle_acp_envelope(&envelope, bridge, chat, &conn, &db.conn, &EventEmitter::Noop).await;
    }

    fn at_work(names: &[&str]) -> AcpEvent {
        let agents = names.iter().map(|name| crate::acp::types::AgentAtWork {
            conversation_id: name.bytes().map(i32::from).sum(),
            title: (*name).to_owned(),
        });
        AcpEvent::AgentsAtWork {
            agents: agents.collect(),
            mail: false,
            asks: false,
        }
    }

    fn turn_ends(agents_at_work: bool) -> AcpEvent {
        AcpEvent::TurnComplete {
            origin: Default::default(),
            agents_at_work,
            failure: None,
            session_id: "s".into(),
            stop_reason: "end_turn".into(),
            agent_type: "claude_code".into(),
        }
    }

    fn says(text: &str) -> AcpEvent {
        AcpEvent::ContentDelta {
            text: text.into(),
            parent_tool_use_id: None,
            message_id: None,
        }
    }

    pub(super) async fn sent(rec: &Recorder) -> Vec<String> {
        rec.msgs.lock().await.clone()
    }

    /// Agents that started close together are told at once, and once each.
    #[tokio::test]
    async fn agents_that_start_are_told_in_one_line() {
        let (bridge, chat, rec) = harness().await;
        let db = test_helpers::fresh_in_memory_db().await;
        let on = (&bridge, &chat);
        hears(at_work(&["ui"]), on, &db).await;
        hears(at_work(&["ui", "backend"]), on, &db).await;
        assert!(sent(&rec).await.is_empty());
        flush_progress(&bridge, &chat, &db.conn).await;
        // One is through, and nothing is new.
        hears(at_work(&["backend"]), on, &db).await;
        flush_progress(&bridge, &chat, &db.conn).await;
        assert_eq!(sent(&rec).await, [i18n::agents_started(Lang::En, "ui, backend")]);
    }

    /// Every turn's reply goes out; the task is done when nothing is left to
    /// its agents.
    #[tokio::test]
    async fn the_task_is_done_when_its_agents_are() {
        let (bridge, chat, rec) = harness().await;
        let db = test_helpers::fresh_in_memory_db().await;
        let on = (&bridge, &chat);
        hears(at_work(&["ui"]), on, &db).await;
        hears(says("I wait for ui."), on, &db).await;
        hears(turn_ends(true), on, &db).await;
        flush_progress(&bridge, &chat, &db.conn).await;
        hears(at_work(&[]), on, &db).await;
        hears(says("All of it is in."), on, &db).await;
        hears(turn_ends(false), on, &db).await;

        assert_eq!(sent(&rec).await, ["I wait for ui.", "All of it is in."]);
        let heads = rec.heads.lock().await;
        assert_eq!(heads[0].0, i18n::task_goes_on_title(Lang::En));
        assert_eq!(heads[0].1, ["claude_code", "ui"]);
        assert_eq!(heads[1].0, i18n::task_done_title(Lang::En));
        assert_eq!(heads[1].1, ["claude_code", "Completed"]);
    }

    /// They ended, and nothing of theirs began another turn.
    #[tokio::test]
    async fn a_task_whose_agents_said_nothing_is_done_with_them() {
        let (bridge, chat, rec) = harness().await;
        let db = test_helpers::fresh_in_memory_db().await;
        let agent_type = "claude_code".into();
        hears(AcpEvent::BackgroundWorkEnded { agent_type }, (&bridge, &chat), &db).await;
        assert_eq!(rec.heads.lock().await[0].0, i18n::task_done_title(Lang::En));
    }

    /// The calls it runs its agents with are no news; any other is.
    #[tokio::test]
    async fn calls_of_the_agent_tools_are_not_told() {
        let (bridge, chat, rec) = harness().await;
        let db = test_helpers::fresh_in_memory_db().await;
        for title in ["mcp__codeg-mcp__start_agent", "codeg-mcp/list_agents", "Read notes.md"] {
            let done = AcpEvent::ToolCallUpdate {
                tool_call_id: "tc-1".into(),
                title: Some(title.into()),
                status: Some("completed".into()),
                content: None,
                raw_input: None,
                raw_output: None,
                raw_output_append: None,
                locations: None,
                meta: None,
                images: None,
            };
            hears(done, (&bridge, &chat), &db).await;
        }
        let msgs = sent(&rec).await;
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(msgs[0].contains("Read notes.md"), "{msgs:?}");
    }

    /// Chat kickoff DEFERS (does not drop) when a turn is already in flight on a
    /// shared connection: SessionStarted bounces with `TurnInProgress` → the
    /// pending prompt is RESTORED and an info line is posted; `TurnComplete`
    /// then retries it successfully. Regression for the silent kickoff-drop.
    #[tokio::test]
    async fn kickoff_defers_on_turn_in_progress_then_retries_on_turn_complete() {
        use crate::acp::connection::ConnectionCommand;
        use crate::web::event_bridge::EventEmitter;

        let (bridge, chat, rec) = harness().await;
        let db = test_helpers::fresh_in_memory_db().await;

        // A LIVE connection (receiver kept) so `send_prompt` reaches the gate —
        // a dropped receiver would fail `reserve()` with ProcessExited before it.
        let conn = ConnectionManager::new();
        let mut cmd_rx = conn
            .insert_test_connection_live("conn", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        // Seed the kickoff prompt + simulate another client's turn in flight.
        bridge.lock().await.get_mut("conn").unwrap().pending_prompt = Some("do the task".into());
        conn.get_state("conn")
            .await
            .unwrap()
            .write()
            .await
            .turn_in_flight = true;

        // SessionStarted → kickoff bounces (turn in flight) and is DEFERRED.
        let started = EventEnvelope {
            seq: 1,
            connection_id: "conn".into(),
            payload: AcpEvent::SessionStarted {
                session_id: "S1".into(),
            },
        };
        handle_acp_envelope(&started, &bridge, &chat, &conn, &db.conn, &EventEmitter::Noop).await;

        assert_eq!(
            bridge
                .lock()
                .await
                .get("conn")
                .unwrap()
                .pending_prompt
                .as_deref(),
            Some("do the task"),
            "a deferred kickoff must be RESTORED, not dropped"
        );
        assert!(
            cmd_rx.try_recv().is_err(),
            "no Prompt should be enqueued while the turn is in flight"
        );
        assert!(
            sent(&rec)
                .await
                .iter()
                .any(|m| m.contains("start automatically")),
            "the user should be told the task is deferred"
        );

        // Turn ends → kickoff retried and now succeeds.
        conn.get_state("conn")
            .await
            .unwrap()
            .write()
            .await
            .turn_in_flight = false;
        let complete = EventEnvelope {
            seq: 2,
            connection_id: "conn".into(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "S1".into(),
                stop_reason: "end_turn".into(),
                agent_type: "claude".into(),
            },
        };
        handle_acp_envelope(&complete, &bridge, &chat, &conn, &db.conn, &EventEmitter::Noop).await;

        assert!(
            bridge
                .lock()
                .await
                .get("conn")
                .unwrap()
                .pending_prompt
                .is_none(),
            "a retried kickoff must clear the pending prompt"
        );
        // The retried prompt landed on the connection's command channel.
        let mut got_prompt = None;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if let ConnectionCommand::Prompt { blocks, .. } = cmd {
                got_prompt = Some(blocks);
            }
        }
        let blocks = got_prompt.expect("a Prompt command must be enqueued by the retry");
        assert!(
            matches!(blocks.as_slice(), [PromptInputBlock::Text { text }] if text == "do the task"),
            "the retried prompt must carry the deferred text, got {blocks:?}"
        );
    }
}

#[cfg(test)]
mod error_terminal_gate_tests {
    //! Regression coverage for the F2-aligned `AcpEvent::Error` gating —
    //! non-terminal Errors must leave the chat-channel session and the
    //! conversation row untouched, so a recoverable failure (turn refusal,
    //! `session/load` fallback, idle SetMode failure) doesn't kill the
    //! remote user's bridge session. Terminal Errors continue to tear the
    //! session down as before. (P2 follow-up to the v0.14.3 sub-agent
    //! delegation post-mortem.)
    use super::*;
    use crate::acp::manager::ConnectionManager;
    use crate::acp::types::{AcpEvent, EventEnvelope};
    use crate::chat_channel::manager::ChatChannelManager;
    use crate::chat_channel::session_bridge::{ActiveSession, SessionBridge};
    use crate::db::entities::conversation::ConversationStatus;
    use crate::db::test_helpers;
    use crate::models::agent::AgentType;
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::Mutex;

    async fn read_row_status(db: &crate::db::AppDatabase, id: i32) -> ConversationStatus {
        use crate::db::entities::conversation;
        use sea_orm::EntityTrait;
        conversation::Entity::find_by_id(id)
            .one(&db.conn)
            .await
            .unwrap()
            .expect("conversation row exists")
            .status
    }

    async fn seed_session(
        db: &crate::db::AppDatabase,
        connection_id: &str,
    ) -> (Arc<Mutex<SessionBridge>>, i32) {
        let folder_id = test_helpers::seed_folder(db, "/tmp/chat-error-gate").await;
        let conv_id = test_helpers::seed_conversation(db, folder_id, AgentType::ClaudeCode).await;
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));
        bridge.lock().await.register(
            connection_id.to_string(),
            ActiveSession {
                channel_id: 7,
                sender_id: "u1".into(),
                target: crate::chat_channel::types::ChannelMessageTarget::channel(7),
                conversation_id: conv_id,
                connection_id: connection_id.to_string(),
                agent_type: AgentType::ClaudeCode,
                content_buffer: String::new(),
                tool_calls: Vec::new(),
                tool_call_inputs: std::collections::HashMap::new(),
                agents: Vec::new(),
                new_agents: Vec::new(),
                last_flushed: Instant::now(),
                pending_prompt: None,
                told_stop: None,
                permission_pending: None,
            },
        );
        (bridge, conv_id)
    }

    #[tokio::test]
    async fn session_started_preserves_history_and_broadcasts_it_without_a_manager_entry() {
        // Two things at once, because they are the same bug seen from two
        // angles (codeg#500).
        //
        // 1. This subscriber writes onto an ALREADY-bound `conversation_id`
        //    (the bridge registers it up front), so a re-minted session would
        //    silently overwrite the id the row's history hangs off. The guarded
        //    bind must split that history onto its own row instead.
        //
        // 2. Creating that row is only half the fix: the sidebar inserts a
        //    conversation it has never seen ONLY on a `conversation://changed`
        //    upsert. A preserved row that is never broadcast still looks, to
        //    the user, exactly like the conversation vanishing.
        //
        // The manager entry is deliberately ABSENT here. That is a REACHABLE
        // state, not a contrivance: this subscriber consumes `SessionStarted`
        // asynchronously off the broadcast bus, while connection cleanup
        // removes the entry right after queuing its terminal events. So an
        // emitter resolved per-`connection_id` would come back empty exactly
        // here and drop the broadcast — which is why the emitter is injected
        // for the subscriber's whole lifetime instead. Reverting to a lookup
        // must fail this test.
        use crate::acp::internal_bus::InternalEventBus;
        use crate::db::entities::conversation;
        use crate::web::event_bridge::{WebEventBroadcaster, CONVERSATION_CHANGED_EVENT};
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

        let db = test_helpers::fresh_in_memory_db().await;
        let (bridge, conv_id) = seed_session(&db, "c-reminted").await;
        conversation_service::bind_external_id(&db.conn, conv_id, "S1", &[])
            .await
            .expect("seed the original session");

        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::web_only(
            broadcaster,
            Arc::new(InternalEventBus::new(Default::default())),
        );

        let chat_mgr = ChatChannelManager::new();
        // Empty on purpose — see above.
        let conn_mgr = ConnectionManager::new();
        let envelope = EventEnvelope {
            seq: 1,
            connection_id: "c-reminted".to_string(),
            payload: AcpEvent::SessionStarted {
                session_id: "S2".to_string(),
            },
        };
        handle_acp_envelope(&envelope, &bridge, &chat_mgr, &conn_mgr, &db.conn, &emitter).await;

        // The bound row advanced; the old session kept a row of its own.
        let rows = conversation::Entity::find()
            .filter(conversation::Column::DeletedAt.is_null())
            .all(&db.conn)
            .await
            .expect("list rows");
        assert_eq!(rows.len(), 2, "the old session must keep a row, got {rows:?}");
        let preserved = rows
            .iter()
            .find(|r| r.external_id.as_deref() == Some("S1"))
            .expect("S1 must still be indexed");
        assert_ne!(preserved.id, conv_id);
        assert_eq!(
            rows.iter()
                .find(|r| r.id == conv_id)
                .and_then(|r| r.external_id.as_deref()),
            Some("S2")
        );

        // ...and the sidebar was actually told about it.
        let mut saw_preserved = false;
        while let Ok(event) = rx.try_recv() {
            let payload = serde_json::to_string(&event).unwrap_or_default();
            if payload.contains(CONVERSATION_CHANGED_EVENT)
                && payload.contains(&format!("\"id\":{}", preserved.id))
            {
                saw_preserved = true;
            }
        }
        assert!(
            saw_preserved,
            "the preserved conversation must be broadcast — a row the sidebar \
             never hears about is indistinguishable from the bug being fixed"
        );
    }

    #[tokio::test]
    async fn session_started_tears_down_the_route_when_the_session_belongs_elsewhere() {
        // A `Conflict` means the session is owned by a DIFFERENT conversation
        // row, permanently — no retry changes that. Anything dispatched through
        // this route lands in the HOLDER row's transcript while every event
        // names this session's row.
        //
        // The teardown is asserted as hard as the not-sending, because two
        // weaker remedies both fail. Leaving `pending_prompt` in place: the
        // `TurnComplete` arm re-sends a deferred kickoff with no ownership
        // re-check. Clearing the prompt but keeping the bridge entry: the
        // remote user's next message finds the route and dispatches through it
        // anyway. The second half of this test drives the first of those.
        //
        // The bail-out is narrowed to `Conflict` on purpose — every other bind
        // error is dominated by transient SQLite contention, where tearing the
        // route down would kill a session that was about to work.
        use crate::acp::connection::ConnectionCommand;

        let db = test_helpers::fresh_in_memory_db().await;
        let (bridge, conv_id) = seed_session(&db, "conn-owned-elsewhere").await;

        // Another row already owns the session this connection is about to
        // announce. Same agent_type as the seeded session — that is what the
        // unique index, and the guard, key on.
        let other_folder = test_helpers::seed_folder(&db, "/tmp/chat-conflict-holder").await;
        let holder = conversation_service::create(
            &db.conn,
            other_folder,
            AgentType::ClaudeCode,
            Some("owns S_SHARED".into()),
            None,
        )
        .await
        .expect("holder");
        conversation_service::bind_external_id(&db.conn, holder.id, "S_SHARED", &[])
            .await
            .expect("seed holder");

        let conn_mgr = ConnectionManager::new();
        // LIVE (receiver kept) so a send would actually reach the gate — a
        // dropped receiver would fail earlier for the wrong reason and the test
        // would pass without proving anything.
        let mut cmd_rx = conn_mgr
            .insert_test_connection_live(
                "conn-owned-elsewhere",
                AgentType::ClaudeCode,
                None,
                EventEmitter::Noop,
            )
            .await;
        // The connection's LIVE session is the one that is about to fail to
        // bind — i.e. this envelope is current, not a straggler. The teardown is
        // gated on exactly this.
        conn_mgr
            .get_state("conn-owned-elsewhere")
            .await
            .unwrap()
            .write()
            .await
            .external_id = Some("S_SHARED".into());
        bridge
            .lock()
            .await
            .get_mut("conn-owned-elsewhere")
            .unwrap()
            .pending_prompt = Some("do the task".into());

        let envelope = EventEnvelope {
            seq: 1,
            connection_id: "conn-owned-elsewhere".to_string(),
            payload: AcpEvent::SessionStarted {
                session_id: "S_SHARED".to_string(),
            },
        };
        handle_acp_envelope(
            &envelope,
            &bridge,
            &ChatChannelManager::new(),
            &conn_mgr,
            &db.conn,
            &EventEmitter::Noop,
        )
        .await;

        assert!(
            !matches!(cmd_rx.try_recv(), Ok(ConnectionCommand::Prompt { .. })),
            "a kickoff must not be dispatched into a session this row does not own"
        );
        assert!(
            bridge.lock().await.get("conn-owned-elsewhere").is_none(),
            "the bridge route must be GONE — a surviving entry is what the \
             remote user's next message would dispatch through"
        );
        assert_eq!(
            read_row_status(&db, conv_id).await,
            ConversationStatus::Cancelled,
            "the conversation the route pointed at must settle, not sit InProgress"
        );

        // The follow-up that makes the teardown load-bearing: a TurnComplete
        // for another client's turn on the same connection picks up any
        // deferred kickoff and sends it blind, and flips the row to Completed.
        // With the route gone it must find nothing at all.
        handle_acp_envelope(
            &EventEnvelope {
                seq: 2,
                connection_id: "conn-owned-elsewhere".to_string(),
                payload: AcpEvent::TurnComplete {
                    origin: Default::default(),
                    agents_at_work: false,
                    failure: None,
                    session_id: "S_SHARED".to_string(),
                    stop_reason: "end_turn".to_string(),
                    agent_type: "claude_code".to_string(),
                },
            },
            &bridge,
            &ChatChannelManager::new(),
            &conn_mgr,
            &db.conn,
            &EventEmitter::Noop,
        )
        .await;
        assert!(
            !matches!(cmd_rx.try_recv(), Ok(ConnectionCommand::Prompt { .. })),
            "TurnComplete must have no abandoned kickoff left to dispatch"
        );
        assert_eq!(
            read_row_status(&db, conv_id).await,
            ConversationStatus::Cancelled,
            "a foreign TurnComplete must not mutate a row whose route is gone"
        );

        // Neither row moved.
        assert_eq!(
            conversation_service::get_by_id(&db.conn, conv_id)
                .await
                .expect("session row")
                .external_id,
            None
        );
        assert_eq!(
            conversation_service::get_by_id(&db.conn, holder.id)
                .await
                .expect("holder")
                .external_id
                .as_deref(),
            Some("S_SHARED")
        );
    }

    #[tokio::test]
    async fn a_stale_conflicting_session_started_leaves_a_healthy_route_alone() {
        // The counterweight to the teardown above, and the reason it is gated.
        //
        // A `Conflict` proves the session in THIS envelope belongs to another
        // row. It does NOT prove the route is bad. This subscriber and the
        // lifecycle one drain the bus independently, so a fork that advanced
        // the connection S1 → S2 (leaving a sibling row holding S1) can be
        // followed by a backed-up `SessionStarted{S1}` landing here. That binds
        // S1 onto a row that has moved on, hits the sibling, and returns
        // Conflict — while the route is perfectly healthy on S2.
        //
        // Tearing down there would kill a working session to prevent a
        // misfiling that cannot happen, which is a worse outcome than the bug.
        let db = test_helpers::fresh_in_memory_db().await;
        let (bridge, conv_id) = seed_session(&db, "conn-moved-on").await;

        // The sibling left behind by the fork, holding the OLD session.
        let sibling_folder = test_helpers::seed_folder(&db, "/tmp/chat-stale-sibling").await;
        let sibling = conversation_service::create(
            &db.conn,
            sibling_folder,
            AgentType::ClaudeCode,
            Some("preserved S1".into()),
            None,
        )
        .await
        .expect("sibling");
        conversation_service::bind_external_id(&db.conn, sibling.id, "S1", &[])
            .await
            .expect("seed sibling");
        // The route's own row already advanced to S2.
        conversation_service::bind_external_id(&db.conn, conv_id, "S2", &[])
            .await
            .expect("advance to S2");

        let conn_mgr = ConnectionManager::new();
        let _cmd_rx = conn_mgr
            .insert_test_connection_live("conn-moved-on", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        // The LIVE session is S2 — S1 is a straggler.
        conn_mgr
            .get_state("conn-moved-on")
            .await
            .unwrap()
            .write()
            .await
            .external_id = Some("S2".into());

        handle_acp_envelope(
            &EventEnvelope {
                seq: 1,
                connection_id: "conn-moved-on".to_string(),
                payload: AcpEvent::SessionStarted {
                    session_id: "S1".to_string(),
                },
            },
            &bridge,
            &ChatChannelManager::new(),
            &conn_mgr,
            &db.conn,
            &EventEmitter::Noop,
        )
        .await;

        assert!(
            bridge.lock().await.get("conn-moved-on").is_some(),
            "a stale conflicting event must NOT tear down a healthy route"
        );
        assert_ne!(
            read_row_status(&db, conv_id).await,
            ConversationStatus::Cancelled,
            "a stale conflicting event must not cancel a live conversation"
        );
        assert_eq!(
            conversation_service::get_by_id(&db.conn, conv_id)
                .await
                .expect("route row")
                .external_id
                .as_deref(),
            Some("S2"),
            "the route's row keeps the session it actually moved to"
        );
    }

    /// A failed turn is no completed conversation, though its agent ended it
    /// `end_turn`; the next one that answers completes it.
    #[tokio::test]
    async fn a_failed_turn_does_not_complete_the_conversation() {
        let db = test_helpers::fresh_in_memory_db().await;
        let (bridge, conv_id) = seed_session(&db, "c-failed").await;
        let failure = Some("You've hit your limit".to_string());
        for (failure, status) in [
            (failure, ConversationStatus::InProgress),
            (None, ConversationStatus::Completed),
        ] {
            let envelope = EventEnvelope {
                seq: 1,
                connection_id: "c-failed".to_string(),
                payload: AcpEvent::TurnComplete {
                    origin: Default::default(),
                    agents_at_work: false,
                    failure,
                    session_id: "s".to_string(),
                    stop_reason: "end_turn".to_string(),
                    agent_type: "claude_code".to_string(),
                },
            };
            handle_acp_envelope(
                &envelope,
                &bridge,
                &ChatChannelManager::new(),
                &ConnectionManager::new(),
                &db.conn,
                &EventEmitter::Noop,
            )
            .await;
            assert_eq!(read_row_status(&db, conv_id).await, status);
        }
    }

    #[tokio::test]
    async fn non_terminal_error_keeps_session_and_conversation_intact() {
        let db = test_helpers::fresh_in_memory_db().await;
        let (bridge, conv_id) = seed_session(&db, "c-nonterm").await;
        let chat_mgr = ChatChannelManager::new();
        let conn_mgr = ConnectionManager::new();

        let envelope = EventEnvelope {
            seq: 1,
            connection_id: "c-nonterm".to_string(),
            payload: AcpEvent::Error {
                message: "Failed to set mode: bad id".into(),
                agent_type: "claude_code".into(),
                code: None,
                details: None,
                terminal: false,
            },
        };
        handle_acp_envelope(&envelope, &bridge, &chat_mgr, &conn_mgr, &db.conn, &EventEmitter::Noop).await;

        // Session bridge entry is preserved — the next user message on the
        // same connection can still flow through it.
        assert!(
            bridge.lock().await.get("c-nonterm").is_some(),
            "non-terminal Error must leave the bridge session in place"
        );
        assert_eq!(
            read_row_status(&db, conv_id).await,
            ConversationStatus::InProgress,
            "non-terminal Error must not flip the conversation to Cancelled"
        );
    }

    #[tokio::test]
    async fn terminal_error_tears_down_session_and_writes_cancelled() {
        let db = test_helpers::fresh_in_memory_db().await;
        let (bridge, conv_id) = seed_session(&db, "c-term").await;
        let chat_mgr = ChatChannelManager::new();
        let conn_mgr = ConnectionManager::new();

        let envelope = EventEnvelope {
            seq: 1,
            connection_id: "c-term".to_string(),
            payload: AcpEvent::Error {
                message: "transport closed".into(),
                agent_type: "claude_code".into(),
                code: None,
                details: None,
                terminal: true,
            },
        };
        handle_acp_envelope(&envelope, &bridge, &chat_mgr, &conn_mgr, &db.conn, &EventEmitter::Noop).await;

        assert!(
            bridge.lock().await.get("c-term").is_none(),
            "terminal Error must remove the bridge session so the next message starts fresh"
        );
        let row = conversation_service::get_by_id(&db.conn, conv_id).await;
        let row = row.expect("its row");
        assert_eq!((row.status.as_str(), row.turn_failed), ("cancelled", true));
    }
}

#[cfg(test)]
mod auto_approve_tests {
    //! A sender who turned on auto-approve (`/approve always`) has codeg answer
    //! each permission request for them. The answer is the allow-once option,
    //! found by its kind — never the first option, which an adapter may well
    //! have made the rejection, and never one that leaves a rule behind in the
    //! agent's settings.
    use super::*;
    use crate::acp::connection::ConnectionCommand;
    use crate::chat_channel::session_bridge::ActiveSession;
    use crate::db::service::chat_channel_service;
    use crate::db::test_helpers;
    use crate::models::agent::AgentType;

    fn permission_option(option_id: &str, name: &str, kind: &str) -> PermissionOptionInfo {
        PermissionOptionInfo {
            option_id: option_id.into(),
            name: name.into(),
            kind: kind.into(),
            meta: None,
        }
    }

    /// A sender with auto-approve on and a live session. Returns the receiving
    /// end of the session's commands.
    async fn auto_approving_session(
        db: &crate::db::AppDatabase,
    ) -> (
        Arc<Mutex<SessionBridge>>,
        ConnectionManager,
        tokio::sync::mpsc::Receiver<ConnectionCommand>,
    ) {
        let channel_id = chat_channel_service::create(
            &db.conn,
            "Telegram test".to_string(),
            "telegram".to_string(),
            serde_json::json!({ "chat_id": "-100123" }).to_string(),
            true,
            false,
            None,
        )
        .await
        .expect("seed chat channel")
        .id;
        sender_context_service::update_auto_approve(&db.conn, channel_id, "u1", true)
            .await
            .expect("auto-approve on");
        let folder_id = test_helpers::seed_folder(db, "/tmp/chat-auto-approve").await;
        let conv_id = test_helpers::seed_conversation(db, folder_id, AgentType::ClaudeCode).await;
        let conn_mgr = ConnectionManager::new();
        let rx = conn_mgr
            .insert_test_connection_live(
                "conn-auto",
                AgentType::ClaudeCode,
                None,
                EventEmitter::Noop,
            )
            .await;
        let bridge = Arc::new(Mutex::new(SessionBridge::new()));
        bridge.lock().await.register(
            "conn-auto".to_string(),
            ActiveSession {
                channel_id,
                sender_id: "u1".into(),
                target: ChannelMessageTarget::channel(channel_id),
                conversation_id: conv_id,
                connection_id: "conn-auto".to_string(),
                agent_type: AgentType::ClaudeCode,
                content_buffer: String::new(),
                tool_calls: Vec::new(),
                tool_call_inputs: std::collections::HashMap::new(),
                agents: Vec::new(),
                new_agents: Vec::new(),
                last_flushed: Instant::now(),
                pending_prompt: None,
                told_stop: None,
                permission_pending: None,
            },
        );
        (bridge, conn_mgr, rx)
    }

    async fn request_permission(
        db: &crate::db::AppDatabase,
        bridge: &Arc<Mutex<SessionBridge>>,
        conn_mgr: &ConnectionManager,
        options: Vec<PermissionOptionInfo>,
    ) {
        let envelope = EventEnvelope {
            seq: 1,
            connection_id: "conn-auto".to_string(),
            payload: AcpEvent::PermissionRequest {
                request_id: "req-1".to_string(),
                tool_call: serde_json::json!({ "title": "Bash" }),
                options,
                queued: 0,
            },
        };
        handle_acp_envelope(
            &envelope,
            bridge,
            &ChatChannelManager::new(),
            conn_mgr,
            &db.conn,
            &EventEmitter::Noop,
        )
        .await;
    }

    fn answered_option(rx: &mut tokio::sync::mpsc::Receiver<ConnectionCommand>) -> Option<String> {
        match rx.try_recv() {
            Ok(ConnectionCommand::RespondPermission {
                request_id,
                option_id,
                origin,
                reply: _,
            }) => {
                assert_eq!(origin, PermissionAnswerOrigin::ChatChannel);
                assert_eq!(request_id, "req-1");
                Some(option_id)
            }
            Ok(_) => panic!("expected a permission response"),
            Err(_) => None,
        }
    }

    async fn pending_request_id(bridge: &Arc<Mutex<SessionBridge>>) -> Option<String> {
        bridge
            .lock()
            .await
            .get("conn-auto")
            .and_then(|s| s.permission_pending.as_ref())
            .map(|p| p.request_id.clone())
    }

    #[tokio::test]
    async fn auto_approve_allows_once_when_the_rejection_leads() {
        // claude-agent-acp 0.91.0 leads with the rejection for a call the
        // Claude CLI marks `defaultToNo`; picked by position, auto-approve
        // turned down exactly the calls it was there to let through.
        let db = test_helpers::fresh_in_memory_db().await;
        let (bridge, conn_mgr, mut rx) = auto_approving_session(&db).await;

        // The auto-approve hands its answer over without waiting for a
        // settlement, so nothing has to play the connection here.
        request_permission(
            &db,
            &bridge,
            &conn_mgr,
            vec![
                permission_option("reject", "No", "reject_once"),
                permission_option("allow-once", "Yes", "allow_once"),
                permission_option(
                    "allow-with-updates",
                    "Yes, and don't ask again",
                    "allow_always",
                ),
            ],
        )
        .await;

        assert_eq!(answered_option(&mut rx).as_deref(), Some("allow-once"));
        assert_eq!(pending_request_id(&bridge).await, None);
    }

    #[tokio::test]
    async fn auto_approve_leaves_a_request_without_an_allow_once_option_to_the_sender() {
        // Auto-approve answers for the sender one call at a time; a standing
        // allow in the agent's own settings is not its to grant. The request
        // goes to the chat like any other, for the sender to answer.
        let db = test_helpers::fresh_in_memory_db().await;
        let (bridge, conn_mgr, mut rx) = auto_approving_session(&db).await;

        request_permission(
            &db,
            &bridge,
            &conn_mgr,
            vec![
                permission_option(
                    "allow-with-updates",
                    "Yes, and don't ask again",
                    "allow_always",
                ),
                permission_option("reject", "No", "reject_once"),
            ],
        )
        .await;

        assert_eq!(answered_option(&mut rx), None);
        assert_eq!(pending_request_id(&bridge).await.as_deref(), Some("req-1"));
    }
}

#[cfg(test)]
mod gone_elsewhere_tests {
    //! A conversation the user took to another agent, or that waited while its
    //! connection closed: its chat goes along, and the connection it left has
    //! nothing to say about it any more.
    use super::relay_tests::{harness, sent};
    use super::*;
    use crate::db::entities::conversation;
    use crate::db::service::chat_channel_service;
    use crate::db::test_helpers;
    use crate::db::AppDatabase;
    use crate::models::agent::AgentType;
    use codeg_protocol::agent::AgentInstanceId;
    use sea_orm::sea_query::Expr;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    struct Chat {
        db: AppDatabase,
        bridge: Arc<Mutex<SessionBridge>>,
        channel_id: i32,
        conversation_id: i32,
    }

    impl Chat {
        /// A sender in a Claude Code conversation that is open on "a".
        async fn new() -> Self {
            let db = test_helpers::fresh_in_memory_db().await;
            let channel_id = chat_channel_service::create(
                &db.conn,
                "Telegram test".to_string(),
                "telegram".to_string(),
                serde_json::json!({ "chat_id": "-100123" }).to_string(),
                true,
                false,
                None,
            )
            .await
            .expect("seed chat channel")
            .id;
            let folder_id = test_helpers::seed_folder(&db, "/tmp/chat-gone-elsewhere").await;
            let conversation_id =
                test_helpers::seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
            sender_context_service::update_session(
                &db.conn,
                channel_id,
                "u1",
                Some(conversation_id),
                Some("a".to_string()),
            )
            .await
            .expect("sender session");
            let bridge = Arc::new(Mutex::new(SessionBridge::new()));
            let session = ActiveSession::new(
                channel_id,
                "u1".to_string(),
                ChannelMessageTarget::channel(channel_id),
                conversation_id,
                "a".to_string(),
                AgentType::ClaudeCode,
            );
            bridge.lock().await.register("a".to_string(), session);
            Self {
                db,
                bridge,
                channel_id,
                conversation_id,
            }
        }

        /// The conversation runs on Codex now, in the session "s-b".
        async fn goes_to_codex(&self) {
            let codex = AgentType::Codex.as_wire().into_owned();
            conversation::Entity::update_many()
                .col_expr(conversation::Column::AgentType, Expr::value(codex))
                .col_expr(conversation::Column::ExternalId, Expr::value("s-b"))
                .filter(conversation::Column::Id.eq(self.conversation_id))
                .exec(&self.db.conn)
                .await
                .expect("written");
        }

        async fn says(&self, connection_id: &str, payload: AcpEvent) {
            let envelope = EventEnvelope {
                seq: 1,
                connection_id: connection_id.to_string(),
                payload,
            };
            handle_acp_envelope(
                &envelope,
                &self.bridge,
                &ChatChannelManager::new(),
                &ConnectionManager::new(),
                &self.db.conn,
                &EventEmitter::Noop,
            )
            .await;
        }

        async fn row(&self) -> conversation::Model {
            conversation::Entity::find_by_id(self.conversation_id)
                .one(&self.db.conn)
                .await
                .expect("read")
                .expect("its row")
        }

        /// The sender's conversation, and the connection it is on.
        async fn sender_is_on(&self) -> (Option<i32>, Option<String>) {
            let ctx = sender_context_service::get_or_create(&self.db.conn, self.channel_id, "u1")
                .await
                .expect("the sender");
            (ctx.current_conversation_id, ctx.current_connection_id)
        }
    }

    fn turn_complete() -> AcpEvent {
        AcpEvent::TurnComplete {
            origin: Default::default(),
            agents_at_work: false,
            failure: None,
            session_id: "s-a".to_string(),
            stop_reason: "end_turn".to_string(),
            agent_type: "Claude Code".to_string(),
        }
    }

    fn died() -> AcpEvent {
        AcpEvent::Error {
            message: "exit status 1".to_string(),
            agent_type: "Claude Code".to_string(),
            code: Some("process_exited".to_string()),
            details: None,
            terminal: true,
        }
    }

    #[tokio::test]
    async fn the_chat_goes_along_to_the_connection_that_replaces_its_own() {
        let chat = Chat::new().await;
        let replaced = AcpEvent::ConnectionReplaced {
            by_connection_id: "b".to_string(),
            instance: AgentInstanceId::default_for(AgentType::Codex),
        };
        chat.says("a", replaced).await;
        {
            let bridge = chat.bridge.lock().await;
            assert!(bridge.get("a").is_none());
            let session = bridge.get("b").expect("the chat hears the new one");
            assert_eq!(session.conversation_id, chat.conversation_id);
            assert_eq!(session.agent_type, AgentType::Codex);
        }
        let there = (Some(chat.conversation_id), Some("b".to_string()));
        assert_eq!(chat.sender_is_on().await, there);

        // What the old one says after that changes nothing.
        chat.says("a", died()).await;
        assert_eq!(chat.sender_is_on().await, there);
        assert_eq!(chat.row().await.status, ConversationStatus::InProgress);
        assert!(chat.bridge.lock().await.get("b").is_some());
    }

    /// A topic keeps its conversation the same way, and a connection it isn't
    /// on any more doesn't take the one it is on from it.
    #[tokio::test]
    async fn a_topics_binding_follows_the_connection() {
        let chat = Chat::new().await;
        let conn = &chat.db.conn;
        let topic = ChannelMessageTarget::telegram_forum_topic(chat.channel_id, "-100123", "2");
        thread_binding_service::upsert_for_target(
            conn,
            &topic,
            "telegram",
            chat.conversation_id,
            Some("a".to_string()),
            "u1",
            Some("Topic".to_string()),
        )
        .await
        .expect("bound");
        let session = ActiveSession::new(
            chat.channel_id,
            "u2".to_string(),
            topic.clone(),
            chat.conversation_id,
            "a".to_string(),
            AgentType::ClaudeCode,
        );
        for (from, to, ends_on) in [
            ("a", Some("b"), Some("b")),
            ("a", None, Some("b")),
            ("b", None, None),
        ] {
            move_route(conn, &session, from, to).await;
            let binding = thread_binding_service::get_by_target(conn, &topic).await;
            let binding = binding.expect("read").expect("still bound");
            assert_eq!(binding.connection_id.as_deref(), ends_on);
            assert_eq!(binding.conversation_id, chat.conversation_id);
            assert_eq!(binding.created_by_sender_id, "u1");
        }
    }

    /// This subscriber can hear the old connection's last events after the
    /// conversation went over.
    #[tokio::test]
    async fn a_left_connection_writes_nothing_to_the_conversation() {
        let chat = Chat::new().await;
        chat.goes_to_codex().await;
        let started = AcpEvent::SessionStarted {
            session_id: "s-a2".to_string(),
        };
        for event in [started, turn_complete(), died()] {
            chat.says("a", event).await;
            let row = chat.row().await;
            assert_eq!(row.external_id.as_deref(), Some("s-b"));
            assert_eq!(row.status, ConversationStatus::InProgress);
        }
        let rows = conversation::Entity::find().all(&chat.db.conn).await;
        assert_eq!(rows.expect("read").len(), 1, "no session was split off");
    }

    /// The agent is gone, the conversation isn't: the sender's next message
    /// goes on in it.
    #[tokio::test]
    async fn the_sender_stays_in_the_conversation_when_its_connection_ends() {
        for event in [
            died(),
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            },
        ] {
            let chat = Chat::new().await;
            chat.says("a", event).await;
            assert!(chat.bridge.lock().await.get("a").is_none());
            let still_there = (Some(chat.conversation_id), None);
            assert_eq!(chat.sender_is_on().await, still_there);
        }
    }

    const LIMIT: &str = "You've hit your limit";

    /// The conversation stops at its limit, and waits for the reset.
    async fn waits(db: &AppDatabase, conversation_id: i32, until: chrono::DateTime<Utc>) {
        let stop = conversation_stop_service::NewStop {
            conversation_id,
            attempt_id: "turn/1".into(),
            instance: AgentInstanceId::default_for(AgentType::ClaudeCode),
            reason: codeg_protocol::agent::OutReason::UsageLimit,
            until: Some(until),
            state: StopState::Waiting,
            failure: None,
            input: None,
            evidence: None,
            owner: None,
            unattended: false,
        };
        conversation_stop_service::put(&db.conn, stop)
            .await
            .expect("stop");
    }

    async fn is_over(db: &AppDatabase, conversation_id: i32) {
        conversation_stop_service::clear(&db.conn, conversation_id, None)
            .await
            .expect("cleared");
    }

    /// A chat hears once that its conversation waits, with what was said before
    /// that. Then there is nothing to say: nobody is responding, and the turn
    /// that gives way to a message didn't fail just then. The next one is told
    /// as ever.
    #[tokio::test]
    async fn a_chat_hears_once_that_its_conversation_waits() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder = test_helpers::seed_folder(&db, "/tmp/chat-waits").await;
        let id = test_helpers::seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let (bridge, chat, rec) = harness().await;
        let conn_mgr = ConnectionManager::new();
        let _live = conn_mgr
            .insert_test_connection_live("conn", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        {
            let mut bridge = bridge.lock().await;
            let session = bridge.get_mut("conn").expect("the chat's");
            session.conversation_id = id;
            session.content_buffer = "Half of it is done.".into();
            session.last_flushed = Instant::now() - Duration::from_secs(FLUSH_INTERVAL_SECS);
        }
        let changed = || on_stop_changed(id, &bridge, &chat, &conn_mgr, &db.conn);
        let ends = |failure: &str| {
            let mut payload = turn_complete();
            if let AcpEvent::TurnComplete { failure: of, .. } = &mut payload {
                *of = Some(failure.to_string());
            }
            EventEnvelope {
                seq: 1,
                connection_id: "conn".to_string(),
                payload,
            }
        };
        let noop = EventEmitter::Noop;

        let until = Utc::now() + chrono::Duration::hours(2);
        waits(&db, id, until).await;
        changed().await;
        changed().await;
        flush_progress(&bridge, &chat, &db.conn).await;
        let released = ends(LIMIT);
        handle_acp_envelope(&released, &bridge, &chat, &conn_mgr, &db.conn, &noop).await;
        let told = sent(&rec).await;
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].starts_with("Half of it is done."), "{told:?}");
        assert!(told[0].contains(&start::clock(until, Utc::now())), "{told:?}");

        is_over(&db, id).await;
        changed().await;
        let failed = ends("overloaded");
        handle_acp_envelope(&failed, &bridge, &chat, &conn_mgr, &db.conn, &noop).await;
        assert_eq!(sent(&rec).await.len(), 2);
    }

    /// The connection of a conversation that waits closes: the chat stays in it,
    /// and hears it go on on the next one, or lets go when it is over.
    #[tokio::test]
    async fn a_chat_stays_in_a_conversation_that_waits() {
        for goes_on in [true, false] {
            for event in [
                died(),
                AcpEvent::StatusChanged {
                    status: ConnectionStatus::Disconnected,
                },
            ] {
                let chat = Chat::new().await;
                let id = chat.conversation_id;
                let (manager, conn_mgr) = (ChatChannelManager::new(), ConnectionManager::new());
                let changed =
                    || on_stop_changed(id, &chat.bridge, &manager, &conn_mgr, &chat.db.conn);
                waits(&chat.db, id, Utc::now()).await;
                changed().await;
                chat.says("a", event).await;
                assert!(chat.bridge.lock().await.get("a").is_some());

                if goes_on {
                    let linked = AcpEvent::ConversationLinked {
                        conversation_id: id,
                        folder_id: 1,
                        parent_conversation_id: None,
                    };
                    chat.says("b", linked).await;
                    assert!(chat.bridge.lock().await.get("b").is_some());
                    let there = (Some(id), Some("b".to_string()));
                    assert_eq!(chat.sender_is_on().await, there);
                } else {
                    is_over(&chat.db, id).await;
                    changed().await;
                    assert!(chat.bridge.lock().await.get("a").is_none());
                    assert_eq!(chat.sender_is_on().await, (Some(id), None));
                }
            }
        }
    }
}
