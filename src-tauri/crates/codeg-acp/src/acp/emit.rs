//! ACP event emission: apply an event to its connection's [`SessionState`],
//! sequence it, and fan it out to every consumer. The emitter itself (and the
//! global side channels) live in `web::event_bridge`; this half needs the
//! session state and `agent_turn_files`, so it sits with the ACP runtime.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::sync::RwLock;

use crate::acp::session_state::Numbered;
use crate::acp::{AcpEvent, SessionState};
use crate::web::event_bridge::{
    emit_event, ConversationChange, EventEmitter, ACTIVITY_ASKS_EVENT, CONVERSATION_CHANGED_EVENT,
};

/// 统一 ACP 事件发射入口。
///
/// 流程：
/// 1. 写锁拿到 `SessionState`
/// 2. `apply_event` 把事件应用到 state（也更新 `last_activity_at`）
/// 3. `event_seq += 1`
/// 4. 用新 seq 构造 `EventEnvelope`，推入 ring buffer，记录淘汰计数
///    （内容类事件客户端从转写里读，只给进程内读者，故两边编号可以不同，
///    见 `session_state::only_in_process`、`SessionState::number_event`）
/// 5. 释放写锁
/// 6. ACP 连接把事件写进它的转写（`acp::mirror`，走 `agent://event`）
/// 7. 分发到三条路径：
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
    let (event, stream, own_stream, turn_file_jobs, mirror, is_standby) = {
        let mut s = state.write().await;
        let Some(mut payload) = build(&mut s) else {
            return false;
        };
        if let AcpEvent::TurnComplete {
            stop_reason,
            agents_at_work,
            failure,
            agent_type,
            ..
        } = &mut payload
        {
            // The other failed ends come with an `Error` of their own, and a
            // cancelled turn is the user's doing.
            let untold = matches!(stop_reason.as_str(), "end_turn" | "rejected");
            *failure = s.turn_failure.take().filter(|_| untold).map(|words| {
                if words.is_empty() {
                    format!("{agent_type} failed this turn.")
                } else {
                    words
                }
            });
            // A failed turn is told as such, not as finished later.
            *agents_at_work =
                stop_reason == "end_turn" && failure.is_none() && s.agents_at_work();
        }
        s.apply_event(&payload);
        let event = s.number_event(payload);
        let turn_file_jobs = std::mem::take(&mut s.turn_file_jobs);
        let mirror = s.mirror.clone();
        if let Some(mirror) = &mirror {
            if !s.standby {
                mirror.hear(&event.in_process, &s);
            }
        }
        (
            event,
            s.event_stream(),
            s.in_process_stream(),
            turn_file_jobs,
            mirror,
            s.standby,
        )
    };
    let Numbered {
        in_process: envelope_arc,
        client,
        evicted,
    } = event;

    // Standby pre-warm connections populate `SessionState` silently so the
    // snapshot is ready the instant a tab claims them, without leaking events,
    // toasts, or lifecycle writes to unattached consumers.
    if is_standby {
        return true;
    }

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

    // An ACP connection's transcript, which the clients render: it has the
    // event before anyone below hears of it.
    if let Some(mirror) = mirror {
        mirror.publish();
    }

    // Per-connection broadcaster — primary delivery path for web/remote-
    // desktop transports (they use Subscribe-with-Snapshot attach for ACP
    // events).
    if let Some(client) = &client {
        stream.send(Arc::clone(client));
    }
    own_stream.send(Arc::clone(&envelope_arc));

    // In-process consumers (lifecycle, pet, chat-channel). Typed envelope —
    // no JSON parse on the receiver side. Plus surface ring-buffer pressure
    // and bus emit-rate via metrics so operators can see when things drift.
    match emitter {
        #[cfg(feature = "tauri-runtime")]
        EventEmitter::Tauri(app) => {
            use tauri::{Emitter, Manager};
            // Tauri webview listener is the desktop frontend's only ACP path
            // (it subscribes via `app.listen`, not the WS attach protocol).
            if let Some(client) = &client {
                let _ = app.emit("acp://event", client.as_ref());
            }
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
    use crate::acp::types::ConnectionStatus;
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
                message_id: None,
            },
        )
        .await;

        assert!(
            rx.try_recv().is_err(),
            "non-status ACP events must not emit on conversation://changed"
        );
    }

    #[tokio::test]
    async fn emit_with_state_suppresses_external_broadcasts_while_standby() {
        let state = fresh_state();
        state.write().await.standby = true;
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster.clone());
        let mut bus_rx = emitter.acp_event_bus().unwrap().subscribe();

        emit_with_state(&state, &emitter, AcpEvent::SelectorsReady).await;

        assert!(
            state.read().await.selectors_ready,
            "standby connections must still apply events to SessionState"
        );
        assert!(
            rx.try_recv().is_err(),
            "standby connections must not emit on global broadcaster"
        );
        assert!(
            bus_rx.try_recv().is_err(),
            "standby connections must not emit on internal event bus"
        );
    }

    #[tokio::test]
    async fn a_turns_end_says_what_it_failed_on() {
        let state = fresh_state();
        let mut told = state.read().await.in_process_stream().subscribe();
        let said = Some("The model is overloaded");
        // The severity and title of a record told during the turn, how the
        // turn ends, what its end says.
        let cases = [
            (Some(("error", "The model is overloaded")), "end_turn", said),
            (Some(("error", "The model is overloaded")), "rejected", said),
            (Some(("error", "")), "end_turn", Some("Claude Code failed this turn.")),
            // The user's doing, and one with an `Error` of its own.
            (Some(("error", "The model is overloaded")), "cancelled", None),
            (Some(("error", "The model is overloaded")), "max_tokens", None),
            // A retry that went through, and a turn after a failed one.
            (Some(("warning", "Reconnecting")), "end_turn", None),
            (None, "end_turn", None),
        ];
        for (turn, (record, stop_reason, says)) in cases.into_iter().enumerate() {
            state.write().await.turn_in_flight = true;
            if let Some((severity, title)) = record {
                let failure = serde_json::json!({ "type": "session_failure", "record": {
                    "id": format!("f{turn}"), "revision": 1, "category": "service",
                    "severity": severity, "title": title,
                }});
                let failure = serde_json::from_value(failure).expect("a failure");
                emit_with_state(&state, &EventEmitter::Noop, failure).await;
            }
            let end = AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "s".into(),
                stop_reason: stop_reason.into(),
                agent_type: "Claude Code".into(),
            };
            emit_with_state(&state, &EventEmitter::Noop, end).await;
            let mut last = None;
            while let Ok(envelope) = told.try_recv() {
                last = Some(envelope);
            }
            let last = last.expect("the turn's end");
            let AcpEvent::TurnComplete { failure, .. } = &last.payload else {
                panic!("not the turn's end: {:?}", last.payload);
            };
            assert_eq!(failure.as_deref(), says, "{record:?} {stop_reason}");
        }
    }

    #[tokio::test]
    async fn an_in_process_event_leaves_the_clients_no_gap() {
        let state = fresh_state();
        let bus = Arc::new(crate::acp::InternalEventBus::new(Arc::new(
            crate::acp::EventBusMetrics::default(),
        )));
        let mut heard = bus.subscribe();
        let emitter = EventEmitter::WebOnly {
            broadcaster: Arc::new(WebEventBroadcaster::new()),
            bus,
        };
        let (mut clients, mut own) = {
            let s = state.read().await;
            (
                s.event_stream().subscribe(),
                s.in_process_stream().subscribe(),
            )
        };
        let status = |status| AcpEvent::StatusChanged { status };

        emit_with_state(&state, &emitter, status(ConnectionStatus::Connected)).await;
        emit_with_state(
            &state,
            &emitter,
            AcpEvent::ContentDelta {
                text: "hello".to_string(),
                parent_tool_use_id: None,
                message_id: None,
            },
        )
        .await;
        let question = AcpEvent::QuestionRequest {
            question_id: "g1:q".to_string(),
            questions: Vec::new(),
        };
        emit_with_state(&state, &emitter, question).await;
        emit_with_state(
            &state,
            &emitter,
            AcpEvent::UsageLimitsReport {
                report_id: "r".to_string(),
            },
        )
        .await;

        let s = state.read().await;
        assert_eq!((s.event_seq, s.client_seq()), (4, 2));
        for seq in 1..=4 {
            assert_eq!(own.try_recv().expect("an in-process event").seq, seq);
            assert_eq!(heard.try_recv().expect("a bus event").seq, seq);
        }
        for seq in 1..=2 {
            assert_eq!(clients.try_recv().expect("a client event").seq, seq);
        }
        assert!(clients.try_recv().is_err());
        let replayed = |events: Vec<Arc<crate::acp::EventEnvelope>>| -> Vec<u64> {
            events.iter().map(|event| event.seq).collect()
        };
        assert_eq!(replayed(s.recent_events_after(0).expect("no gap")), [1, 2]);
        assert_eq!(
            replayed(s.in_process_events_after(1).expect("no gap")),
            [2, 3, 4]
        );
        assert_eq!(replayed(s.in_process_events_retained_after(3)), [4]);

        assert_eq!(s.to_snapshot().event_seq, 2);
        assert!(s.pending_question.is_some());
    }
}
