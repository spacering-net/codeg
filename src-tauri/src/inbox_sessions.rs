//! Keeps every client's inbox (the phone UI's first tab, plan §7.2) current:
//! rebuilds the whole [`InboxSummary`] when something that can change it
//! happens, and emits it on `inbox://changed` when it did change.
//!
//! Wakes on the same ACP lifecycle events as the pet panel's aggregator
//! ([`crate::pet_sessions`]) and on every `conversation://changed` but a bare
//! status flip (an upsert carries a turn's end, `read` a turn seen, `deleted`
//! a row gone), and as a conversation stops, or goes on, because of its source.
//! A burst is folded into one rebuild, at most every
//! [`THROTTLE`], trailing — a turn that streams its end, its status and its
//! upsert costs one rebuild, not three.
//!
//! The whole summary each time, not a diff: it is a few dozen rows, a client
//! that missed one keeps nothing stale, and a reconnecting one fetches the
//! same thing with `get_inbox_summary`.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use codeg_acp::sources::CONVERSATION_STOP_CHANGED_EVENT;
use sea_orm::DatabaseConnection;
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::acp::manager::ConnectionManager;
use crate::acp::types::AcpEvent;
use crate::acp::InternalEventBus;
use crate::commands::inbox::get_inbox_summary_core;
use crate::pet_sessions::is_sessions_relevant;
use crate::web::event_bridge::{
    emit_event, EventEmitter, WebEvent, WebEventBroadcaster, CONVERSATION_CHANGED_EVENT,
};

/// Channel the inbox is published on.
pub const INBOX_CHANGED_EVENT: &str = "inbox://changed";

/// The longest a change waits before it is published.
const THROTTLE: Duration = Duration::from_millis(250);

/// The pet panel's lifecycle events; a prompt sent (a turn starting is what
/// moves a row out of "cancelled" / "done" and into "running"); and a
/// permission queued behind the one shown (the row's "+n more").
fn is_acp_event_relevant(payload: &AcpEvent) -> bool {
    is_sessions_relevant(payload)
        || matches!(
            payload,
            AcpEvent::UserMessage { .. } | AcpEvent::PermissionQueueDepth { .. }
        )
}

/// Whether a `conversation://changed` payload can move a row in the inbox.
/// A `status` flip alone cannot: the live session's own lifecycle event says
/// it first, and the turn's end arrives as an upsert.
fn is_conversation_change_relevant(payload: &serde_json::Value) -> bool {
    payload.get("kind").and_then(|v| v.as_str()) != Some("status")
}

/// Something changed (or may have — a missed message counts): a rebuild is
/// due in [`THROTTLE`], unless one is due sooner already.
fn mark(due: &mut Option<Instant>) {
    if due.is_none() {
        *due = Some(Instant::now() + THROTTLE);
    }
}

async fn rebuild_and_emit(
    manager: &ConnectionManager,
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    last_json: &mut Option<String>,
) {
    let summary = match get_inbox_summary_core(manager, db).await {
        Ok(summary) => summary,
        Err(err) => {
            tracing::error!("[Inbox] failed to build the inbox: {err}");
            return;
        }
    };
    let json = match serde_json::to_string(&summary) {
        Ok(json) => json,
        Err(err) => {
            tracing::error!("[Inbox] failed to serialize the inbox: {err}");
            return;
        }
    };
    if last_json.as_deref() == Some(json.as_str()) {
        return;
    }
    *last_json = Some(json);
    emit_event(emitter, INBOX_CHANGED_EVENT, &summary);
}

/// Spawn-friendly: subscribes before it returns, so nothing published
/// between here and the first `recv()` is missed.
pub fn inbox_subscriber_task(
    bus: Arc<InternalEventBus>,
    broadcaster: Arc<WebEventBroadcaster>,
    emitter: EventEmitter,
    manager: ConnectionManager,
    db: DatabaseConnection,
) -> impl Future<Output = ()> + Send + 'static {
    let mut acp_rx = bus.subscribe();
    let mut web_rx = broadcaster.subscribe();
    async move {
        let mut last_json: Option<String> = None;
        // A rebuild is due by then; `None` while nothing has changed.
        let mut due: Option<Instant> = None;
        rebuild_and_emit(&manager, &db, &emitter, &mut last_json).await;

        loop {
            let deadline = due;
            tokio::select! {
                _ = async {
                    match deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    due = None;
                    rebuild_and_emit(&manager, &db, &emitter, &mut last_json).await;
                }
                acp = acp_rx.recv() => match acp {
                    Ok(envelope) => {
                        if is_acp_event_relevant(&envelope.payload) {
                            mark(&mut due);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => mark(&mut due),
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                web = web_rx.recv() => match web {
                    Ok(WebEvent { channel, payload }) => {
                        if channel == CONVERSATION_STOP_CHANGED_EVENT
                            || channel == CONVERSATION_CHANGED_EVENT
                                && is_conversation_change_relevant(&payload)
                        {
                            mark(&mut due);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => mark(&mut due),
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bare_status_flip_is_left_to_the_session_events() {
        for kind in ["upsert", "read", "deleted"] {
            assert!(
                is_conversation_change_relevant(&serde_json::json!({ "kind": kind })),
                "{kind}"
            );
        }
        assert!(!is_conversation_change_relevant(
            &serde_json::json!({ "kind": "status" })
        ));
    }
}
