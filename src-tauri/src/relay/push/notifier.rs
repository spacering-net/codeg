//! The `PushNotifier`: agent events off the ACP bus, turned into Web Push
//! messages for the relay devices that asked for them and are not looking
//! at Codeg right now.
//!
//! Which events notify follows the Codeg page's own notifications
//! (`desktop-notification.ts` and the ACP event handlers): a turn that ended
//! (`turn_complete`, or `error` when the adapter reported a terminal
//! failure during it), a permission request or plan approval, a question,
//! and an error that broke the session. Questions and plan approvals the
//! dispatching assistant answers for the owner wait until it forwards them.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use sea_orm::{DatabaseConnection, EntityTrait};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::Receiver;

use super::sender::{self, HttpTransport, RetryPolicy};
use super::{build_payload, subject_of, wants, PushKind};
use crate::acp::types::{AcpEvent, AskDelegate, ConnectionStatus, EventEnvelope, PlanPermission};
use crate::db::entities::conversation;
use crate::db::service::relay_service;
use crate::models::agent::AgentType;
use crate::relay::runtime::RelayRuntime;

/// One push per device and kind in this window.
pub const PER_KIND_GAP: Duration = Duration::from_secs(3);
/// And none closer than this to the device's previous one, whatever kind.
pub const ANY_GAP: Duration = Duration::from_millis(400);

/// Error codes the Codeg page does not notify for (`acp-error-presentation.ts`):
/// warnings, answers to something the person just clicked, and errors a
/// transcript card already shows.
const QUIET_ERROR_CODES: &[&str] = &[
    "session_load_fallback",
    "set_mode_failed",
    "set_config_option_failed",
    "grok_model_switch_incompatible_agent",
    "goal_control_failed",
    "image_dropped",
    "compaction_failed",
];

/// Runs until the bus closes or the runtime is gone.
pub(super) async fn run(
    runtime: Weak<RelayRuntime>,
    db: DatabaseConnection,
    mut events: Receiver<Arc<EventEnvelope>>,
) {
    let mut tracker = Tracker::default();
    let mut throttle = Throttle::default();
    loop {
        let envelope = match events.recv().await {
            Ok(envelope) => envelope,
            // Missed some; a missed link is looked up live below.
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
        };
        if runtime.strong_count() == 0 {
            return;
        }
        let Some(trigger) = tracker.observe(&envelope) else {
            continue;
        };
        dispatch(&runtime, &db, &mut tracker, &mut throttle, trigger).await;
    }
}

async fn dispatch(
    runtime: &Weak<RelayRuntime>,
    db: &DatabaseConnection,
    tracker: &mut Tracker,
    throttle: &mut Throttle,
    trigger: Trigger,
) {
    let kind = trigger.kind;
    let subscriptions = match relay_service::list_push_subscriptions(db).await {
        Ok(subscriptions) => subscriptions,
        Err(error) => {
            tracing::warn!("[relay] push subscriptions not read: {error}");
            return;
        }
    };
    let Some(runtime) = runtime.upgrade() else {
        return;
    };
    let targets: Vec<_> = subscriptions
        .into_iter()
        .filter(|sub| sub.expired_at.is_none() && wants(&sub.events, kind))
        .filter(|sub| !runtime.device_visible(sub.device_id))
        .collect();
    if targets.is_empty() {
        return;
    }
    let Some(host_id) = runtime.host_id() else {
        return;
    };
    let subject = subject_of(runtime.page_origin());
    drop(runtime);

    let conversation_id = match trigger.conversation_id {
        Some(id) => id,
        None => match live_conversation_id(&trigger.connection_id).await {
            Some(id) => {
                tracker.linked(&trigger.connection_id, id);
                id
            }
            // Nothing to open: the connection never got a conversation.
            None => return,
        },
    };
    let row = conversation::Entity::find_by_id(conversation_id)
        .one(db)
        .await
        .ok()
        .flatten();
    if matches!(kind, PushKind::TurnComplete | PushKind::Error)
        && row.as_ref().is_some_and(is_delegation)
    {
        // The parent agent is still working and reports the outcome.
        return;
    }
    let title = row.as_ref().and_then(|row| row.title.clone());
    let agent = row.as_ref().map(|row| agent_name(&row.agent_type));
    let now = Instant::now();
    let at = chrono::Utc::now().timestamp();

    for subscription in targets {
        if !throttle.admit(subscription.device_id, kind, now) {
            continue;
        }
        let payload = build_payload(
            &host_id,
            kind,
            Some(conversation_id),
            title.as_deref(),
            agent.as_deref(),
            subscription.hide_content,
            at,
        );
        let db = db.clone();
        let subject = subject.clone();
        tokio::spawn(async move {
            sender::send(
                &HttpTransport,
                &db,
                &subscription,
                &payload,
                kind.urgent(),
                &subject,
                RetryPolicy::EVENT,
            )
            .await;
        });
    }
}

/// A delegated sub-session (not an ask conversation, which the person
/// drives like any other).
fn is_delegation(row: &conversation::Model) -> bool {
    row.kind == conversation::ConversationKind::Delegate && row.parent_id.is_some()
}

/// The agent's display name, from its stored id.
fn agent_name(agent_type: &str) -> String {
    serde_json::from_value::<AgentType>(serde_json::Value::String(agent_type.to_string()))
        .map(|agent| agent.to_string())
        .unwrap_or_else(|_| agent_type.to_string())
}

/// The conversation of a live connection, for one whose link this receiver
/// did not see.
async fn live_conversation_id(connection_id: &str) -> Option<i32> {
    let web = crate::web::runtime::shared_web_runtime()?;
    let state = web
        .state
        .connection_manager
        .get_state(connection_id)
        .await?;
    let id = state.read().await.conversation_id;
    id
}

/// A push to consider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Trigger {
    pub connection_id: String,
    pub kind: PushKind,
    pub conversation_id: Option<i32>,
}

#[derive(Debug, Default)]
struct Connection {
    conversation_id: Option<i32>,
    delegate: Option<AskDelegate>,
    /// The adapter reported a terminal failure during the current turn.
    failed_turn: bool,
}

/// What the notifier remembers per connection.
#[derive(Debug, Default)]
pub(super) struct Tracker {
    connections: HashMap<String, Connection>,
}

impl Tracker {
    fn linked(&mut self, connection_id: &str, conversation_id: i32) {
        self.connections
            .entry(connection_id.to_string())
            .or_default()
            .conversation_id = Some(conversation_id);
    }

    /// Takes in one event; the push it asks for, if any.
    pub(super) fn observe(&mut self, envelope: &EventEnvelope) -> Option<Trigger> {
        let id = envelope.connection_id.as_str();
        if let AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected,
        } = &envelope.payload
        {
            self.connections.remove(id);
            return None;
        }
        let kind = {
            let connection = self.connections.entry(id.to_string()).or_default();
            event_kind(connection, &envelope.payload)?
        };
        Some(Trigger {
            connection_id: id.to_string(),
            kind,
            conversation_id: self.connections.get(id).and_then(|c| c.conversation_id),
        })
    }
}

/// Updates `connection` with `event` and names the push it calls for.
fn event_kind(connection: &mut Connection, event: &AcpEvent) -> Option<PushKind> {
    let delegate = connection.delegate;
    match event {
        AcpEvent::ConversationLinked {
            conversation_id, ..
        } => {
            connection.conversation_id = Some(*conversation_id);
            None
        }
        AcpEvent::AskDelegate { delegate } => {
            connection.delegate = *delegate;
            None
        }
        AcpEvent::UserPromptSent { .. } => {
            connection.failed_turn = false;
            None
        }
        AcpEvent::SessionFailure { record } => {
            if !record.resolved && record.severity != "warning" {
                connection.failed_turn = true;
            }
            None
        }
        AcpEvent::TurnComplete { stop_reason, .. } => {
            let failed = std::mem::take(&mut connection.failed_turn);
            match stop_reason.as_str() {
                "end_turn" if failed => Some(PushKind::Error),
                "end_turn" => Some(PushKind::TurnComplete),
                // A rejected prompt without a failure record raised its
                // own `Error` already.
                "rejected" if failed => Some(PushKind::Error),
                // Cancelled by the person, or ended early: the page says
                // nothing either.
                _ => None,
            }
        }
        AcpEvent::Error { code, .. } => {
            let quiet = code
                .as_deref()
                .is_some_and(|code| QUIET_ERROR_CODES.contains(&code));
            (!quiet).then_some(PushKind::Error)
        }
        AcpEvent::PermissionRequest {
            tool_call, options, ..
        } => {
            let to_assistant = delegate.is_some_and(|d| d.plans)
                && PlanPermission::of(tool_call, options).is_some();
            (!to_assistant).then_some(PushKind::PermissionRequest)
        }
        AcpEvent::PlanApprovalRequest { .. } => {
            let to_assistant = delegate.is_some_and(|d| d.plans);
            (!to_assistant).then_some(PushKind::PermissionRequest)
        }
        AcpEvent::QuestionRequest { questions, .. } => {
            let to_assistant =
                delegate.is_some_and(|d| d.questions) && !questions.iter().any(|q| q.is_secret);
            (!to_assistant).then_some(PushKind::QuestionRequest)
        }
        // The assistant handed one back: now the owner has to answer.
        AcpEvent::AskForwarded { kind, .. } => Some(if kind == "question" {
            PushKind::QuestionRequest
        } else {
            PushKind::PermissionRequest
        }),
        _ => None,
    }
}

/// The send gaps: per device, one push per kind in [`PER_KIND_GAP`] and
/// none within [`ANY_GAP`] of its previous push. A push that does not fit
/// is dropped, not delayed: the one that went out already called the
/// person back.
#[derive(Debug, Default)]
pub(super) struct Throttle {
    per_kind: HashMap<(i32, PushKind), Instant>,
    any: HashMap<i32, Instant>,
}

impl Throttle {
    /// Whether a push of `kind` to `device_id` may go now; claims the slot
    /// when it may.
    pub(super) fn admit(&mut self, device_id: i32, kind: PushKind, now: Instant) -> bool {
        let recent = |last: Option<&Instant>, gap: Duration| {
            last.is_some_and(|last| now.saturating_duration_since(*last) < gap)
        };
        if recent(self.per_kind.get(&(device_id, kind)), PER_KIND_GAP)
            || recent(self.any.get(&device_id), ANY_GAP)
        {
            return false;
        }
        // Forget what can no longer hold anything back.
        if self.per_kind.len() > 256 {
            self.per_kind
                .retain(|_, last| now.saturating_duration_since(*last) < PER_KIND_GAP);
            self.any
                .retain(|_, last| now.saturating_duration_since(*last) < ANY_GAP);
        }
        self.per_kind.insert((device_id, kind), now);
        self.any.insert(device_id, now);
        true
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn envelope(connection_id: &str, payload: serde_json::Value) -> EventEnvelope {
        let mut value = payload;
        value["seq"] = json!(1);
        value["connection_id"] = json!(connection_id);
        serde_json::from_value(value).unwrap()
    }

    fn linked(conversation_id: i32) -> serde_json::Value {
        json!({"type": "conversation_linked", "conversation_id": conversation_id, "folder_id": 1})
    }

    fn turn(stop_reason: &str) -> serde_json::Value {
        json!({"type": "turn_complete", "session_id": "s", "stop_reason": stop_reason,
               "agent_type": "claude_code"})
    }

    fn error(code: Option<&str>) -> serde_json::Value {
        json!({"type": "error", "message": "m", "agent_type": "claude_code", "code": code})
    }

    fn permission(option_id: &str) -> serde_json::Value {
        json!({"type": "permission_request", "request_id": "r", "tool_call": {},
               "options": [{"option_id": option_id, "name": "n", "kind": "allow_once"}]})
    }

    fn question(is_secret: bool) -> serde_json::Value {
        json!({"type": "question_request", "question_id": "q", "questions": [
            {"id": "a", "question": "?", "header": "h", "multi_select": false,
             "options": [], "is_secret": is_secret}]})
    }

    fn delegate(questions: bool, plans: bool) -> serde_json::Value {
        json!({"type": "ask_delegate",
               "delegate": {"bot_id": 1, "questions": questions, "plans": plans}})
    }

    fn failure(severity: &str) -> serde_json::Value {
        json!({"type": "session_failure", "record": {"id": "f", "revision": 1,
               "category": "quota", "severity": severity, "title": "t"}})
    }

    fn kinds(tracker: &mut Tracker, events: Vec<serde_json::Value>) -> Vec<Option<PushKind>> {
        events
            .into_iter()
            .map(|event| tracker.observe(&envelope("c", event)).map(|t| t.kind))
            .collect()
    }

    #[test]
    fn events_map_to_the_page_notification_kinds() {
        let mut tracker = Tracker::default();
        assert_eq!(
            kinds(
                &mut tracker,
                vec![
                    turn("end_turn"),
                    turn("cancelled"),
                    turn("max_tokens"),
                    turn("rejected"),
                    error(None),
                    error(Some("turn_failed_empty")),
                    error(Some("set_mode_failed")),
                    error(Some("compaction_failed")),
                    permission("allow"),
                    question(false),
                    json!({"type": "content_delta", "text": "x"}),
                ]
            ),
            vec![
                Some(PushKind::TurnComplete),
                None,
                None,
                None,
                Some(PushKind::Error),
                Some(PushKind::Error),
                None,
                None,
                Some(PushKind::PermissionRequest),
                Some(PushKind::QuestionRequest),
                None,
            ]
        );
    }

    #[test]
    fn a_turn_with_a_terminal_failure_ends_as_an_error() {
        let mut tracker = Tracker::default();
        assert_eq!(
            kinds(
                &mut tracker,
                vec![
                    failure("warning"),
                    turn("end_turn"),
                    failure("error"),
                    turn("end_turn"),
                    // The next turn starts clean.
                    turn("end_turn"),
                    failure("error"),
                    json!({"type": "user_prompt_sent", "text_preview": "p"}),
                    turn("end_turn"),
                    failure("error"),
                    turn("rejected"),
                ]
            ),
            vec![
                None,
                Some(PushKind::TurnComplete),
                None,
                Some(PushKind::Error),
                Some(PushKind::TurnComplete),
                None,
                None,
                Some(PushKind::TurnComplete),
                None,
                Some(PushKind::Error),
            ]
        );
    }

    #[test]
    fn what_the_assistant_answers_waits_until_forwarded() {
        let mut tracker = Tracker::default();
        assert_eq!(
            kinds(
                &mut tracker,
                vec![
                    delegate(true, true),
                    question(false),
                    question(true),
                    permission("exit-plan-yes"),
                    permission("allow"),
                    json!({"type": "plan_approval_request", "approval_id": "a",
                           "tool_call_id": "t", "plan_markdown": "p"}),
                    json!({"type": "ask_forwarded", "request_id": "q", "kind": "question"}),
                    json!({"type": "ask_forwarded", "request_id": "p", "kind": "plan"}),
                    delegate(false, false),
                    question(false),
                    permission("exit-plan-yes"),
                ]
            ),
            vec![
                None,
                None,
                Some(PushKind::QuestionRequest),
                None,
                Some(PushKind::PermissionRequest),
                None,
                Some(PushKind::QuestionRequest),
                Some(PushKind::PermissionRequest),
                None,
                Some(PushKind::QuestionRequest),
                Some(PushKind::PermissionRequest),
            ]
        );
    }

    #[test]
    fn triggers_carry_the_linked_conversation_until_disconnect() {
        let mut tracker = Tracker::default();
        assert_eq!(
            tracker.observe(&envelope("c", turn("end_turn"))),
            Some(Trigger {
                connection_id: "c".into(),
                kind: PushKind::TurnComplete,
                conversation_id: None,
            })
        );
        assert_eq!(tracker.observe(&envelope("c", linked(41))), None);
        assert_eq!(
            tracker
                .observe(&envelope("c", turn("end_turn")))
                .and_then(|t| t.conversation_id),
            Some(41)
        );
        assert_eq!(
            tracker
                .observe(&envelope("other", turn("end_turn")))
                .and_then(|t| t.conversation_id),
            None
        );
        tracker.observe(&envelope(
            "c",
            json!({"type": "status_changed", "status": "disconnected"}),
        ));
        assert!(!tracker.connections.contains_key("c"));
    }

    #[test]
    fn the_throttle_keeps_its_gaps_per_device() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert!(throttle.admit(1, PushKind::TurnComplete, at(0)));
        // Another device is not held back.
        assert!(throttle.admit(2, PushKind::TurnComplete, at(0)));
        // Same device, any kind: 0.4 s apart.
        assert!(!throttle.admit(1, PushKind::Error, at(399)));
        assert!(throttle.admit(1, PushKind::Error, at(400)));
        // Same device and kind: 3 s apart.
        assert!(!throttle.admit(1, PushKind::TurnComplete, at(2_999)));
        assert!(throttle.admit(1, PushKind::TurnComplete, at(3_000)));
        assert!(!throttle.admit(1, PushKind::Error, at(3_300)));
        assert!(throttle.admit(1, PushKind::Error, at(3_400)));
    }

    #[test]
    fn agent_names_are_display_names() {
        assert_eq!(agent_name("not-an-agent"), "not-an-agent");
        let id = serde_json::to_value(AgentType::ClaudeCode).unwrap();
        assert_eq!(
            agent_name(id.as_str().unwrap()),
            AgentType::ClaudeCode.to_string()
        );
    }
}
