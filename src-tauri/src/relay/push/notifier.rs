//! The `PushNotifier`: agent events off the ACP bus, turned into Web Push
//! messages for the relay devices that asked for them and are not looking
//! at Codeg right now. Nothing goes out while relay access is off.
//!
//! Which events notify follows the Codeg page's own notifications
//! (`desktop-notification.ts` and the ACP event handlers): a turn that ended
//! (`turn_complete`, or `error` when the adapter reported a terminal
//! failure during it), a permission request or plan approval, a question,
//! and an error that broke the session. Questions and plan approvals the
//! dispatching assistant answers for the owner wait until it forwards them.
//! A turn's end or error is pushed only for a conversation the person
//! drives; one of Codeg's own engines (a loop, the personal assistant, a
//! check, a delegated sub-session, a scheduled automation's run, a board
//! task) pushes only what waits on the person.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, Statement};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::Receiver;

use super::sender::{self, HttpTransport, PushOptions, RetryPolicy};
use super::{build_payload, subject, wants, PushKind};
use crate::acp::types::{AcpEvent, AskDelegate, ConnectionStatus, EventEnvelope, PlanPermission};
use crate::db::entities::{conversation, relay_push_subscription};
use crate::db::service::relay_service;
use crate::models::agent::AgentType;
use crate::relay::runtime::RelayRuntime;

/// One push per device, kind and conversation in this window.
pub const PER_KIND_GAP: Duration = Duration::from_secs(3);
/// And a turn's end or error no closer than this to the device's previous
/// push, whatever kind. A permission or question request is not held back
/// by it.
pub const ANY_GAP: Duration = Duration::from_millis(400);
/// A held push whose subscriptions could not be read is tried again this
/// much later, doubling, at most [`RELEASE_TRIES`] times in all.
const RELEASE_RETRY: Duration = Duration::from_secs(2);
const RELEASE_TRIES: u32 = 3;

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
        let next = throttle.next_due();
        let received = tokio::select! {
            received = events.recv() => Some(received),
            () = until(next) => None,
        };
        if runtime.strong_count() == 0 {
            return;
        }
        let envelope = match received {
            Some(Ok(envelope)) => envelope,
            // Missed some; a missed link is looked up live below.
            Some(Err(RecvError::Lagged(_))) => continue,
            Some(Err(RecvError::Closed)) => return,
            None => {
                release(&runtime, &db, &mut throttle).await;
                continue;
            }
        };
        let Some(trigger) = tracker.observe(&envelope) else {
            continue;
        };
        dispatch(&runtime, &db, &mut tracker, &mut throttle, trigger).await;
    }
}

/// Resolves at `deadline`; never without one.
async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

async fn dispatch(
    runtime: &Weak<RelayRuntime>,
    db: &DatabaseConnection,
    tracker: &mut Tracker,
    throttle: &mut Throttle<Push>,
    trigger: Trigger,
) {
    let kind = trigger.kind;
    // Relay access is off: the devices cannot open what they would be told
    // about.
    if !runtime
        .upgrade()
        .is_some_and(|runtime| runtime.relay_enabled())
    {
        return;
    }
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
    let page_origin = runtime.page_origin();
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
    if !notifies(kind, row.as_ref().map(|row| &row.kind)) {
        return;
    }
    if !kind.urgent() {
        match codeg_driven(db, conversation_id).await {
            Ok(false) => {}
            Ok(true) => return,
            // Unknown: as a conversation the person drives.
            Err(error) => tracing::warn!("[relay] push: conversation origin not read: {error}"),
        }
    }
    let subject = subject(db, page_origin).await;
    let title = row.as_ref().and_then(|row| row.title.clone());
    let agent = row.as_ref().map(|row| agent_name(&row.agent_type));
    let now = Instant::now();
    let at = chrono::Utc::now().timestamp();

    for subscription in targets {
        let device_id = subscription.device_id;
        let push = Push {
            subscription,
            host_id: host_id.clone(),
            subject: subject.clone(),
            kind,
            conversation_id,
            title: title.clone(),
            agent: agent.clone(),
            at,
            release_tries: 0,
        };
        if let Some(push) = throttle.offer(device_id, kind, Some(conversation_id), push, now) {
            spawn_send(db, push);
        }
    }
}

/// Sends the held pushes whose gap has passed, to the subscription each was
/// meant for as it stands now: not one replaced, expired or narrowed
/// meanwhile, nor to a device now looking at Codeg, nor with relay access
/// switched off.
async fn release(
    runtime: &Weak<RelayRuntime>,
    db: &DatabaseConnection,
    throttle: &mut Throttle<Push>,
) {
    let due = throttle.take_due(Instant::now());
    if due.is_empty() {
        return;
    }
    let subscriptions = match relay_service::list_push_subscriptions(db).await {
        Ok(subscriptions) => subscriptions,
        Err(error) => {
            tracing::warn!("[relay] push subscriptions not read: {error}");
            // Hold them a little longer rather than lose them.
            let now = Instant::now();
            for mut push in due {
                push.release_tries += 1;
                if push.release_tries >= RELEASE_TRIES {
                    continue;
                }
                let later = now + RELEASE_RETRY * (1 << push.release_tries);
                let key = (push.subscription.device_id, push.kind, Some(push.conversation_id));
                throttle.hold(key, push, later);
            }
            return;
        }
    };
    let Some(runtime) = runtime.upgrade() else {
        return;
    };
    if !runtime.relay_enabled() {
        return;
    }
    for push in due {
        let held = &push.subscription;
        let Some(current) = subscriptions.iter().find(|sub| {
            sub.device_id == held.device_id && sub.created_at == held.created_at
        }) else {
            continue;
        };
        if current.expired_at.is_some()
            || !wants(&current.events, push.kind)
            || runtime.device_visible(current.device_id)
        {
            continue;
        }
        let push = Push {
            subscription: current.clone(),
            ..push
        };
        spawn_send(db, push);
    }
}

/// Builds the payload for the subscription's settings and posts it in the
/// background.
fn spawn_send(db: &DatabaseConnection, push: Push) {
    let payload = build_payload(
        &push.host_id,
        push.kind,
        Some(push.conversation_id),
        push.title.as_deref(),
        push.agent.as_deref(),
        push.subscription.hide_content,
        push.at,
    );
    let options = PushOptions::event(&push.host_id, push.kind, push.conversation_id);
    let db = db.clone();
    tokio::spawn(async move {
        sender::send_with(
            &HttpTransport,
            &db,
            &push.subscription,
            &payload,
            &options,
            &push.subject,
            RetryPolicy::EVENT,
        )
        .await;
    });
}

/// One push to one device, as decided when its event came.
#[derive(Debug, Clone)]
struct Push {
    subscription: relay_push_subscription::Model,
    host_id: String,
    subject: String,
    kind: PushKind,
    conversation_id: i32,
    title: Option<String>,
    agent: Option<String>,
    /// When the event came, Unix seconds.
    at: i64,
    /// How often its release found the subscriptions unreadable.
    release_tries: u32,
}

/// Whether a push of `kind` about a conversation of `conversation_kind`
/// (`None`: unknown) goes out. A permission or question request always:
/// someone is waited on. A turn's end or error only in a conversation the
/// person drives (regular, chat, or an ask); one run by Codeg's own engines
/// (a loop's iterations, the personal assistant's segments, a check, a
/// delegated sub-session, whose parent reports the outcome) ends its turns
/// with nobody waiting.
fn notifies(kind: PushKind, conversation_kind: Option<&conversation::ConversationKind>) -> bool {
    use crate::db::entities::conversation::ConversationKind as Kind;
    kind.urgent() || matches!(conversation_kind, Some(Kind::Regular | Kind::Chat | Kind::Ask))
}

/// Whether a scheduled automation's run (`automation_run`) or a board task
/// (`work_task`) made `conversation_id`: a `regular` row, but Codeg drives
/// its turns. One query.
async fn codeg_driven(db: &DatabaseConnection, conversation_id: i32) -> Result<bool, DbErr> {
    let statement = Statement::from_sql_and_values(
        db.get_database_backend(),
        "SELECT (EXISTS (SELECT 1 FROM automation_run WHERE conversation_id = ?) \
         OR EXISTS (SELECT 1 FROM work_task WHERE conversation_id = ?)) AS driven",
        [conversation_id.into(), conversation_id.into()],
    );
    let Some(row) = db.query_one_raw(statement).await? else {
        return Ok(false);
    };
    Ok(row.try_get::<i64>("", "driven")? != 0)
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

/// Which pushes a gap is kept between.
type GapKey = (i32, PushKind, Option<i32>);

/// A push held until its gap has passed.
#[derive(Debug)]
struct Held<T> {
    due: Instant,
    push: T,
}

/// The send gaps, per device: one push per kind and conversation in
/// [`PER_KIND_GAP`], and a turn's end or error not within [`ANY_GAP`] of
/// the previous push. A push that does not fit is held, not dropped, and
/// goes out when the gap has passed; a newer one for the same device, kind
/// and conversation replaces it (it says the same, later).
#[derive(Debug)]
pub(super) struct Throttle<T> {
    last: HashMap<GapKey, Instant>,
    any: HashMap<i32, Instant>,
    held: HashMap<GapKey, Held<T>>,
}

impl<T> Default for Throttle<T> {
    fn default() -> Self {
        Self {
            last: HashMap::new(),
            any: HashMap::new(),
            held: HashMap::new(),
        }
    }
}

impl<T> Throttle<T> {
    /// A push of `kind` about `conversation_id` to `device_id`: given back
    /// when it may go now (its slot claimed), otherwise held.
    pub(super) fn offer(
        &mut self,
        device_id: i32,
        kind: PushKind,
        conversation_id: Option<i32>,
        push: T,
        now: Instant,
    ) -> Option<T> {
        let key = (device_id, kind, conversation_id);
        if let Some(held) = self.held.get_mut(&key) {
            held.push = push;
            return None;
        }
        match self.free_at(key, now) {
            None => {
                self.claim(key, now);
                Some(push)
            }
            Some(due) => {
                self.held.insert(key, Held { due, push });
                None
            }
        }
    }

    /// Holds `push` under `key` until `due`, unless a newer push already
    /// waits there (it says the same, later).
    pub(super) fn hold(&mut self, key: GapKey, push: T, due: Instant) {
        self.held.entry(key).or_insert(Held { due, push });
    }

    /// When the next held push is due.
    pub(super) fn next_due(&self) -> Option<Instant> {
        self.held.values().map(|held| held.due).min()
    }

    /// The held pushes due by `now`, their slots claimed, in the order they
    /// fell due (a permission or question first). One that a push released
    /// just before it now holds back waits on.
    pub(super) fn take_due(&mut self, now: Instant) -> Vec<T> {
        let mut due: Vec<(Instant, bool, GapKey)> = self
            .held
            .iter()
            .filter(|(_, held)| held.due <= now)
            .map(|(key, held)| (held.due, !key.1.urgent(), *key))
            .collect();
        due.sort_by_key(|(at, routine, (device_id, _, conversation_id))| {
            (*at, *routine, *device_id, *conversation_id)
        });
        let mut released = Vec::new();
        for (_, _, key) in due {
            match self.free_at(key, now) {
                Some(later) => {
                    if let Some(held) = self.held.get_mut(&key) {
                        held.due = later;
                    }
                }
                None => {
                    if let Some(held) = self.held.remove(&key) {
                        self.claim(key, now);
                        released.push(held.push);
                    }
                }
            }
        }
        released
    }

    /// When a push under `key` may go; `None` for now.
    fn free_at(&self, key: GapKey, now: Instant) -> Option<Instant> {
        let (device_id, kind, _) = key;
        let mut due = self.last.get(&key).map(|last| *last + PER_KIND_GAP);
        if !kind.urgent() {
            due = due.max(self.any.get(&device_id).map(|last| *last + ANY_GAP));
        }
        due.filter(|due| *due > now)
    }

    fn claim(&mut self, key: GapKey, now: Instant) {
        // Forget what can no longer hold anything back.
        if self.last.len() > 256 {
            self.last
                .retain(|_, last| now.saturating_duration_since(*last) < PER_KIND_GAP);
            self.any
                .retain(|_, last| now.saturating_duration_since(*last) < ANY_GAP);
        }
        self.last.insert(key, now);
        self.any.insert(key.0, now);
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

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    #[test]
    fn the_throttle_keeps_its_gaps_per_device_kind_and_conversation() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        let done = PushKind::TurnComplete;
        assert_eq!(throttle.offer(1, done, Some(7), "a", at(t0, 0)), Some("a"));
        // Another device is not held back.
        assert_eq!(throttle.offer(2, done, Some(7), "b", at(t0, 0)), Some("b"));
        // Same device, any kind or conversation: 0.4 s apart.
        assert_eq!(
            throttle.offer(1, PushKind::Error, Some(7), "c", at(t0, 100)),
            None
        );
        assert_eq!(throttle.next_due(), Some(at(t0, 400)));
        // Same device, kind and conversation: 3 s apart.
        assert_eq!(throttle.offer(1, done, Some(7), "d", at(t0, 200)), None);
        assert_eq!(throttle.take_due(at(t0, 399)), Vec::<&str>::new());
        assert_eq!(throttle.take_due(at(t0, 400)), vec!["c"]);
        // Another conversation is not.
        assert_eq!(
            throttle.offer(1, done, Some(8), "e", at(t0, 800)),
            Some("e")
        );
        assert_eq!(throttle.next_due(), Some(at(t0, 3_000)));
        assert_eq!(throttle.take_due(at(t0, 3_000)), vec!["d"]);
        assert_eq!(throttle.next_due(), None);
    }

    #[test]
    fn a_held_push_is_replaced_by_the_latest_and_not_dropped() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        let done = PushKind::TurnComplete;
        assert_eq!(throttle.offer(1, done, Some(7), 1, at(t0, 0)), Some(1));
        assert_eq!(throttle.offer(1, done, Some(7), 2, at(t0, 1_000)), None);
        assert_eq!(throttle.offer(1, done, Some(7), 3, at(t0, 2_000)), None);
        assert_eq!(throttle.take_due(at(t0, 3_000)), vec![3]);
        // The released one restarts the gap.
        assert_eq!(throttle.offer(1, done, Some(7), 4, at(t0, 3_100)), None);
        assert_eq!(throttle.next_due(), Some(at(t0, 6_000)));
    }

    #[test]
    fn permissions_and_questions_skip_the_short_gap_and_are_never_dropped() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        let ask = PushKind::PermissionRequest;
        assert_eq!(
            throttle.offer(1, PushKind::TurnComplete, Some(7), "done", at(t0, 0)),
            Some("done")
        );
        // Not held back by the 0.4 s gap.
        assert_eq!(
            throttle.offer(1, ask, Some(7), "ask", at(t0, 10)),
            Some("ask")
        );
        assert_eq!(
            throttle.offer(1, PushKind::QuestionRequest, Some(7), "q", at(t0, 20)),
            Some("q")
        );
        assert_eq!(
            throttle.offer(1, ask, Some(8), "other", at(t0, 30)),
            Some("other")
        );
        // Another request in the same conversation within 3 s waits, the
        // latest one standing for both.
        assert_eq!(throttle.offer(1, ask, Some(7), "again", at(t0, 500)), None);
        assert_eq!(throttle.offer(1, ask, Some(7), "latest", at(t0, 600)), None);
        assert_eq!(throttle.next_due(), Some(at(t0, 3_010)));
        assert_eq!(
            throttle.offer(1, PushKind::Error, Some(9), "error", at(t0, 2_900)),
            Some("error")
        );
        // The error just before does not hold the request back...
        assert_eq!(throttle.take_due(at(t0, 3_010)), vec!["latest"]);
        // ...but the request holds the next turn's end back 0.4 s.
        assert_eq!(
            throttle.offer(1, PushKind::Error, Some(10), "later", at(t0, 3_100)),
            None
        );
        assert_eq!(throttle.next_due(), Some(at(t0, 3_410)));
        assert_eq!(throttle.take_due(at(t0, 3_410)), vec!["later"]);
    }

    #[test]
    fn a_push_held_again_yields_to_a_newer_one() {
        let mut throttle = Throttle::default();
        let t0 = Instant::now();
        let done = PushKind::TurnComplete;
        let key = (1, done, Some(7));
        throttle.hold(key, "retry", at(t0, 2_000));
        assert_eq!(throttle.next_due(), Some(at(t0, 2_000)));
        assert_eq!(throttle.take_due(at(t0, 2_000)), vec!["retry"]);

        assert_eq!(throttle.offer(1, done, Some(7), "newer", at(t0, 2_100)), None);
        throttle.hold(key, "retry", at(t0, 9_000));
        assert_eq!(throttle.take_due(at(t0, 9_000)), vec!["newer"]);
    }

    #[test]
    fn turns_notify_only_in_conversations_the_person_drives() {
        use conversation::ConversationKind as Kind;
        for (kind, turns) in [
            (Kind::Regular, true),
            (Kind::Chat, true),
            (Kind::Ask, true),
            (Kind::Loop, false),
            (Kind::Personal, false),
            (Kind::Check, false),
            (Kind::Delegate, false),
        ] {
            let of = Some(&kind);
            assert_eq!(notifies(PushKind::TurnComplete, of), turns, "{kind:?}");
            assert_eq!(notifies(PushKind::Error, of), turns, "{kind:?}");
            assert!(notifies(PushKind::PermissionRequest, of), "{kind:?}");
            assert!(notifies(PushKind::QuestionRequest, of), "{kind:?}");
        }
        // No row to tell what it is: only a request.
        assert!(!notifies(PushKind::TurnComplete, None));
        assert!(notifies(PushKind::QuestionRequest, None));
    }

    #[tokio::test]
    async fn runs_of_automations_and_board_tasks_are_codeg_driven() {
        use sea_orm::sea_query::Expr;
        use sea_orm::{ActiveModelTrait, ColumnTrait, DbBackend, NotSet, QueryFilter, Set};

        use crate::db::entities::{automation_run, work_task};
        use crate::db::service::work_task_service;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use crate::models::WorkTaskDraft;

        let db = fresh_in_memory_db().await;
        let folder_id = seed_folder(&db, "/tmp/push-codeg-driven").await;
        let plain = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        let scheduled = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        let tasked = seed_conversation(&db, folder_id, AgentType::ClaudeCode).await;
        let conn = &db.conn;
        // The run's automation is beside the point.
        conn.execute_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA foreign_keys=OFF;".to_owned(),
        ))
        .await
        .unwrap();
        let now = chrono::Utc::now();
        automation_run::ActiveModel {
            id: NotSet,
            automation_id: Set(1),
            status: Set(automation_run::AutomationRunStatus::Succeeded),
            trigger: Set("schedule".into()),
            scheduled_for: Set(Some(now)),
            started_at: Set(Some(now)),
            ended_at: Set(Some(now)),
            conversation_id: Set(Some(scheduled)),
            connection_id: Set(None),
            worktree_folder_id: Set(None),
            stop_reason: Set(Some("end_turn".into())),
            error: Set(None),
            summary: Set(None),
            created_at: Set(now),
        }
        .insert(conn)
        .await
        .unwrap();
        let task = work_task_service::create(
            conn,
            WorkTaskDraft {
                folder_id,
                title: "Nightly".into(),
                config: json!({
                    "display_text": "do the thing",
                    "prompt_blocks": [{"type": "text", "text": "do the thing"}],
                }),
            },
        )
        .await
        .unwrap();
        work_task::Entity::update_many()
            .col_expr(work_task::Column::ConversationId, Expr::value(tasked))
            .filter(work_task::Column::Id.eq(task.id))
            .exec(conn)
            .await
            .unwrap();

        assert!(!codeg_driven(conn, plain).await.unwrap());
        assert!(codeg_driven(conn, scheduled).await.unwrap());
        assert!(codeg_driven(conn, tasked).await.unwrap());
        assert!(!codeg_driven(conn, 9_999).await.unwrap());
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
