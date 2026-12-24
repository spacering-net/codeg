//! ACP event emission: apply an event to its connection's [`SessionState`],
//! sequence it, and fan it out to every consumer. The emitter itself (and the
//! global side channels) live in `web::event_bridge`; this half needs the
//! session state and `agent_turn_files`, so it sits with the ACP runtime.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::sync::RwLock;

use crate::acp::{AcpEvent, EventEnvelope, SessionState};
use crate::web::event_bridge::{
    emit_event, ConversationChange, EventEmitter, ACTIVITY_ASKS_EVENT,
    CONVERSATION_CHANGED_EVENT, SESSION_REPLY_PROMPTS_CHANGED_EVENT,
};

/// 统一 ACP 事件发射入口。
///
/// 流程：
/// 1. 写锁拿到 `SessionState`
/// 2. `apply_event` 把事件应用到 state（也更新 `last_activity_at`）
/// 3. `event_seq += 1`
/// 4. 用新 seq 构造 `EventEnvelope`，推入 ring buffer，记录淘汰计数
/// 5. 释放写锁
/// 6. 分发到三条路径：
///    - 每连接 `ConnectionEventStream`（WS attach 协议主路径）
///    - 进程内 `InternalEventBus`（lifecycle / pet / chat-channel 订阅者）
///    - Tauri 模式下额外 `app.emit("acp://event", ...)` 给 webview
///
/// 不再向 `WebEventBroadcaster` 上的 `acp://event` 频道广播——所有 ACP
/// 事件消费者要么走 per-connection stream（WS 客户端），要么走
/// InternalEventBus（进程内订阅者），要么走 Tauri `app.emit`（桌面 webview）。
/// 删除该全局广播是 Phase 5 架构清理的核心：它消除了 WS 客户端 receiver-side
/// 去重 (`attachManagedConnectionIdsRef`) 的必要性。
#[codeg_macros::boxed_async]
pub async fn emit_with_state(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    payload: AcpEvent,
) {
    emit_with_state_gated(state, emitter, payload, |_| true).await;
}

/// Like [`emit_with_state`], but a `gate` predicate — evaluated under the SAME
/// write lock, BEFORE `apply_event` — can veto the emit: returning `false`
/// aborts with no mutation, no seq bump, no broadcast, and returns `false`.
///
/// The point is atomicity: the gate, the state mutation, and the seq assignment
/// all happen in one critical section, so no other event can interleave between
/// "decide to accept" and "apply + sequence". Used by feedback submit to gate on
/// `turn_in_flight` together with the append (a `TurnComplete`/`UserMessage`
/// can't slip in between to strand or re-add the note), and to assign the
/// `FeedbackSubmitted` seq atomically with the append.
pub async fn emit_with_state_gated<F>(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    payload: AcpEvent,
    gate: F,
) -> bool
where
    F: FnOnce(&SessionState) -> bool,
{
    emit_with_state_built(state, emitter, |s| gate(&*s).then_some(payload)).await
}

/// Like [`emit_with_state_gated`], but the payload itself is BUILT under the
/// same write lock, from the state it is about to be applied to: `None` aborts
/// with no event, no seq bump and no broadcast, and returns `false`.
///
/// For a read-modify-emit that another task can write in the middle of. Built
/// from a copy read under an earlier lock, the event would re-emit whatever it
/// read and undo the other writer's change. A Grok model picker is the case:
/// Grok's model catalog broadcast refreshes it from the connection's dispatch
/// task while the conversation loop applies the user's own picks to it.
///
/// `build` may also update backend-internal fields the event's reducer does not
/// own, and those updates stand even when it returns `None`.
pub async fn emit_with_state_built<F>(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    build: F,
) -> bool
where
    F: FnOnce(&mut SessionState) -> Option<AcpEvent>,
{
    let (envelope_arc, stream, evicted, turn_file_jobs, reply_prompt_change) = {
        let mut s = state.write().await;
        let Some(payload) = build(&mut s) else {
            return false;
        };
        let can_change_prompt = matches!(
            payload,
            AcpEvent::PermissionRequest { .. }
                | AcpEvent::PermissionResolved { .. }
                | AcpEvent::QuestionRequest { .. }
                | AcpEvent::QuestionResolved { .. }
                | AcpEvent::PlanApprovalRequest { .. }
                | AcpEvent::PlanApprovalResolved { .. }
                | AcpEvent::StatusChanged { .. }
                | AcpEvent::TurnComplete { .. }
        );
        let previous_prompt = can_change_prompt.then(|| s.active_turn_prompt()).flatten();
        s.apply_event(&payload);
        let reply_prompt_change = if can_change_prompt && previous_prompt != s.active_turn_prompt()
        {
            s.conversation_id
        } else {
            None
        };
        s.event_seq += 1;
        let envelope = Arc::new(EventEnvelope {
            seq: s.event_seq,
            connection_id: s.connection_id.clone(),
            payload,
        });
        let evicted = s.push_recent_event(Arc::clone(&envelope));
        let turn_file_jobs = std::mem::take(&mut s.turn_file_jobs);
        (
            envelope,
            s.event_stream(),
            evicted,
            turn_file_jobs,
            reply_prompt_change,
        )
    };

    // Office auto-preview: confirm the files this turn's tool calls named.
    // Filesystem work, so off the session lock and off the async workers.
    if !turn_file_jobs.is_empty() {
        let emitter = emitter.clone();
        let run = move || {
            for job in turn_file_jobs {
                crate::agent_turn_files::run_job(job, &emitter);
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(run);
            }
            // Not reachable from the async callers today; never drop the work.
            Err(_) => run(),
        }
    }

    // Per-connection broadcaster — primary delivery path for web/remote-
    // desktop transports (they use Subscribe-with-Snapshot attach for ACP
    // events).
    stream.send(Arc::clone(&envelope_arc));

    // In-process consumers (lifecycle, pet, chat-channel). Typed envelope —
    // no JSON parse on the receiver side. Plus surface ring-buffer pressure
    // and bus emit-rate via metrics so operators can see when things drift.
    match emitter {
        #[cfg(feature = "tauri-runtime")]
        EventEmitter::Tauri(app) => {
            use tauri::{Emitter, Manager};
            // Tauri webview listener is the desktop frontend's only ACP path
            // (it subscribes via `app.listen`, not the WS attach protocol).
            let _ = app.emit("acp://event", envelope_arc.as_ref());
            if let Some(bus) = app.try_state::<Arc<crate::acp::InternalEventBus>>() {
                bus.send(Arc::clone(&envelope_arc));
                if evicted > 0 {
                    bus.metrics()
                        .ring_buffer_evict_count
                        .fetch_add(evicted as u64, Ordering::Relaxed);
                }
            }
        }
        EventEmitter::WebOnly { bus, .. } => {
            bus.send(Arc::clone(&envelope_arc));
            if evicted > 0 {
                bus.metrics()
                    .ring_buffer_evict_count
                    .fetch_add(evicted as u64, Ordering::Relaxed);
            }
        }
        EventEmitter::Noop => {}
    }

    if let Some(conversation_id) = reply_prompt_change {
        emit_event(
            emitter,
            SESSION_REPLY_PROMPTS_CHANGED_EVENT,
            conversation_id,
        );
    }

    // Bridge conversation status transitions onto the global
    // `conversation://changed` side-channel so clients NOT attached to this
    // connection (only showing the sidebar, or a different browser entirely)
    // still observe running-state changes live — the per-connection delivery
    // above only reaches attached clients. One central hook here covers every
    // `ConversationStatusChanged` emit site (manager + lifecycle). `status`
    // serializes to the same snake_case string the DB stores (e.g.
    // "in_progress"), matching `DbConversationSummary.status`.
    if let AcpEvent::ConversationStatusChanged {
        conversation_id,
        status,
    } = &envelope_arc.payload
    {
        if let Ok(serde_json::Value::String(status_str)) = serde_json::to_value(status) {
            emit_event(
                emitter,
                CONVERSATION_CHANGED_EVENT,
                ConversationChange::Status {
                    id: *conversation_id,
                    status: status_str,
                },
            );
        }
    }
    // A session's request raised or answered: every client's activity panel
    // reads its rows again (7.5) — the per-connection stream above reaches
    // only clients attached to this one.
    if matches!(
        &envelope_arc.payload,
        AcpEvent::PermissionRequest { .. }
            | AcpEvent::PermissionResolved { .. }
            | AcpEvent::QuestionRequest { .. }
            | AcpEvent::QuestionResolved { .. }
            | AcpEvent::PlanApprovalRequest { .. }
            | AcpEvent::PlanApprovalResolved { .. }
    ) {
        emit_event(
            emitter,
            ACTIVITY_ASKS_EVENT,
            serde_json::json!({ "connection_id": envelope_arc.connection_id }),
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::entities::conversation::ConversationStatus;
    use crate::models::AgentType;
    use crate::web::event_bridge::WebEventBroadcaster;

    fn fresh_state() -> Arc<RwLock<SessionState>> {
        Arc::new(RwLock::new(SessionState::new(
            "conn-test".to_string(),
            AgentType::ClaudeCode,
            None,
            "win-test".to_string(),
            None,
        )))
    }

    #[tokio::test]
    async fn emit_with_state_bridges_status_change_to_global_channel() {
        // A ConversationStatusChanged ACP event must ALSO surface on the global
        // `conversation://changed` channel so clients NOT attached to this
        // connection (e.g. only viewing the sidebar) still observe the flip.
        let state = fresh_state();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster.clone());

        emit_with_state(
            &state,
            &emitter,
            AcpEvent::ConversationStatusChanged {
                conversation_id: 7,
                status: ConversationStatus::PendingReview,
            },
        )
        .await;

        let evt = rx
            .try_recv()
            .expect("status change should bridge to the global channel");
        let p = &*evt.payload;
        assert_eq!(evt.channel, CONVERSATION_CHANGED_EVENT);
        assert_eq!(p["kind"], "status");
        assert_eq!(p["id"], 7);
        assert_eq!(p["status"], "pending_review");
    }

    #[tokio::test]
    async fn emit_with_state_non_status_event_does_not_touch_global_channel() {
        // High-frequency stream events (deltas, etc.) must NOT spam the global
        // sidebar channel — only status transitions bridge.
        let state = fresh_state();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster.clone());

        emit_with_state(
            &state,
            &emitter,
            AcpEvent::ContentDelta {
                text: "hello".to_string(),
                parent_tool_use_id: None,
            },
        )
        .await;

        assert!(
            rx.try_recv().is_err(),
            "non-status ACP events must not emit on conversation://changed"
        );
    }

    #[tokio::test]
    async fn reply_prompt_lifecycle_reaches_clients_not_attached_to_the_recipient() {
        let state = fresh_state();
        {
            let mut session = state.write().await;
            session.conversation_id = Some(7);
            session.active_turn_id = Some("reply-turn".to_string());
        }
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);

        emit_with_state(
            &state,
            &emitter,
            AcpEvent::PermissionRequest {
                request_id: "permission-1".into(),
                tool_call: serde_json::json!({}),
                options: vec![],
                queued: 0,
            },
        )
        .await;

        let raised = events.try_recv().expect("show the active request");
        assert_eq!(raised.channel, "session-reply-prompts://changed");
        assert_eq!(*raised.payload, serde_json::json!(7));
        // The activity panel's invalidation rides the same raise (upstream
        // asks fan-out) — it must not crowd out the reply-prompt event.
        let asks = events.try_recv().expect("activity asks invalidation");
        assert_eq!(asks.channel, "activity://asks");
        assert!(events.try_recv().is_err());

        emit_with_state(
            &state,
            &emitter,
            AcpEvent::StatusChanged {
                status: crate::acp::types::ConnectionStatus::Disconnected,
            },
        )
        .await;

        let cleared = events.try_recv().expect("clear the inactive request");
        assert_eq!(cleared.channel, "session-reply-prompts://changed");
        assert_eq!(*cleared.payload, serde_json::json!(7));
        assert!(events.try_recv().is_err());
    }
}
