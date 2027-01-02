//! The `PushNotifier`: agent events off the ACP bus, turned into push
//! messages for the devices that asked for them and are not looking at
//! Codeg right now: Web Push to relay Shells, native pushes to the Codeg
//! app. Nothing goes to a device whose way in is closed (`ways`): Web Push
//! needs relay access on, a native subscription one of its phone's ways in.
//!
//! Which events notify follows the Codeg page's own notifications
//! (`desktop-notification.ts` and the ACP event handlers): a turn that ended
//! (`turn_complete`, or `error` when it failed), a permission request or plan
//! approval, a question, and an error that broke the session. Questions and
//! plan approvals the dispatching assistant answers for the owner wait until
//! it forwards them. A
//! conversation whose source stopped working and that asks what to go on with
//! (`sources::stops`) is a question too.
//! A turn's end or error is pushed only for a conversation the person
//! drives; one of Codeg's own engines (a loop, the personal assistant, a
//! check, a delegated sub-session, a scheduled automation's run, a board
//! task) pushes only what waits on the person.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use std::hash::Hash;

use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, Statement};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::broadcast::Receiver;

use super::sender::{self, PushOptions, RetryPolicy};
use super::ways::{OpenWays, PushEnv, Snapshot, SubKey, Subscription};
use super::{build_payload, subject, About, PushKind, Stopped};
use crate::acp::types::{AcpEvent, AskDelegate, ConnectionStatus, EventEnvelope, PlanPermission};
use crate::db::entities::conversation;
use crate::db::service::agent_instance_service;
use crate::db::service::conversation_stop_service::{self, StopState};
use crate::db::service::pending_question_service::is_kept;
use crate::models::agent::AgentType;

/// One push per subscription, kind and conversation in this window.
pub const PER_KIND_GAP: Duration = Duration::from_secs(3);
/// And a turn's end or error no closer than this to the subscription's
/// previous push, whatever kind. A permission or question request is not
/// held back by it.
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

/// Runs until the bus closes or the runtime is gone. `asks`: the conversations
/// that stop and begin to ask (`stops::asks`).
pub(super) async fn run(
    env: PushEnv,
    db: DatabaseConnection,
    mut events: Receiver<Arc<EventEnvelope>>,
    mut asks: Receiver<i32>,
) {
    let mut tracker = Tracker::default();
    let mut throttle = Throttle::default();
    loop {
        let next = throttle.next_due();
        let trigger = tokio::select! {
            received = events.recv() => match received {
                Ok(envelope) => tracker.observe(&envelope),
                // Missed some; a missed link is looked up live below.
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => return,
            },
            Ok(id) = asks.recv() => stopped(&db, id).await,
            () = until(next) => {
                release(&env, &db, &mut throttle).await;
                None
            }
        };
        if !env.ways.alive() {
            return;
        }
        if let Some(trigger) = trigger {
            dispatch(&env, &db, &mut tracker, &mut throttle, trigger).await;
        }
    }
}

/// The push for a conversation that stopped, unless it is answered already.
async fn stopped(db: &DatabaseConnection, conversation_id: i32) -> Option<Trigger> {
    let row = conversation_stop_service::get(db, conversation_id)
        .await
        .inspect_err(|error| tracing::warn!("[relay] push: a stop not read: {error}"))
        .ok()??;
    if row.state != StopState::Asking {
        return None;
    }
    let source = match conversation_stop_service::instance_of(&row) {
        Some(id) => agent_instance_service::get(db, &id).await.ok().flatten(),
        None => None,
    };
    // Only a name: never the account's address, the endpoint or a key.
    let names = source.into_iter().flat_map(|source| {
        let provider = source.provider.map(|provider| provider.name);
        [Some(source.name), provider, source.native_provider]
    });
    Some(Trigger {
        connection_id: String::new(),
        kind: PushKind::QuestionRequest,
        conversation_id: Some(conversation_id),
        stopped: Some(Stopped {
            reason: conversation_stop_service::reason_of(&row),
            source: names.flatten().find(|name| !name.trim().is_empty()),
        }),
    })
}

/// Resolves at `deadline`; never without one.
async fn until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

async fn dispatch(
    env: &PushEnv,
    db: &DatabaseConnection,
    tracker: &mut Tracker,
    throttle: &mut Throttle<SubKey, Push>,
    trigger: Trigger,
) {
    let kind = trigger.kind;
    // Every way in is closed: no device could open what it would be told
    // about.
    let open = OpenWays::of(env.ways.as_ref());
    if !open.any() {
        return;
    }
    let snapshot = match Snapshot::read(db).await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            tracing::warn!("[relay] push subscriptions not read: {error}");
            return;
        }
    };
    // Web Push names this Host by its relay identity; a native push does
    // without one.
    let host_id = env.ways.host_id();
    let visible = |id: i32| env.ways.relay_device_visible(id);
    let targets: Vec<Subscription> = snapshot
        .subscriptions
        .iter()
        .filter(|sub| sub.is_native() || host_id.is_some())
        .filter(|sub| snapshot.takes(sub, kind, open, &visible))
        .cloned()
        .collect();
    if targets.is_empty() {
        return;
    }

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
    // The VAPID contact, which only Web Push uses.
    let vapid_subject = if targets.iter().any(|sub| !sub.is_native()) {
        subject(db, env.ways.page_origin()).await
    } else {
        String::new()
    };
    let about = About {
        title: row.as_ref().and_then(|row| row.title.clone()),
        agent: row.as_ref().map(|row| agent_name(&row.agent_type)),
        stopped: trigger.stopped,
    };
    let now = Instant::now();
    let at = chrono::Utc::now().timestamp();

    for subscription in targets {
        let key = subscription.key();
        let push = Push {
            subscription,
            host_id: host_id.clone(),
            subject: vapid_subject.clone(),
            kind,
            conversation_id,
            about: about.clone(),
            at,
            release_tries: 0,
        };
        if let Some(push) = throttle.offer(key, kind, Some(conversation_id), push, now) {
            spawn_send(env, db, push);
        }
    }
}

/// Sends the held pushes whose gap has passed, to the subscription each was
/// meant for as it stands now: not one replaced, expired or narrowed
/// meanwhile, nor to a phone now looking at Codeg, nor once the way to it
/// closed.
async fn release(env: &PushEnv, db: &DatabaseConnection, throttle: &mut Throttle<SubKey, Push>) {
    let due = throttle.take_due(Instant::now());
    if due.is_empty() {
        return;
    }
    let snapshot = match Snapshot::read(db).await {
        Ok(snapshot) => snapshot,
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
                let key = (push.subscription.key(), push.kind, Some(push.conversation_id));
                throttle.hold(key, push, later);
            }
            return;
        }
    };
    let open = OpenWays::of(env.ways.as_ref());
    if !env.ways.alive() || !open.any() {
        return;
    }
    let visible = |id: i32| env.ways.relay_device_visible(id);
    for push in due {
        let Some(current) = snapshot.current(&push.subscription) else {
            continue;
        };
        if !snapshot.takes(current, push.kind, open, &visible) {
            continue;
        }
        let push = Push {
            subscription: current.clone(),
            ..push
        };
        spawn_send(env, db, push);
    }
}

/// The options of `push`: its urgency, and a topic per kind and
/// conversation, keyed by this Host for Web Push and by the subscription's
/// own secret for a native push (`sender::topic`).
fn options_of(push: &Push) -> PushOptions {
    let topic_key = match &push.subscription {
        Subscription::Web(_) => push.host_id.as_deref().unwrap_or_default(),
        Subscription::Native(row) => row.auth.as_str(),
    };
    PushOptions::event(topic_key, push.kind, push.conversation_id)
}

/// Builds the payload for the subscription's settings and posts it in the
/// background.
fn spawn_send(env: &PushEnv, db: &DatabaseConnection, push: Push) {
    let payload = build_payload(
        push.host_id.as_deref(),
        push.kind,
        Some(push.conversation_id),
        &push.about,
        push.subscription.hide_content(),
        push.at,
    );
    let options = options_of(&push);
    let env = env.clone();
    let db = db.clone();
    tokio::spawn(async move {
        sender::send_with(
            &env,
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

/// One push to one subscription, as decided when its event came.
#[derive(Debug, Clone)]
struct Push {
    subscription: Subscription,
    /// This Host's relay identity, if it had one: always for Web Push.
    host_id: Option<String>,
    /// The VAPID contact (Web Push only).
    subject: String,
    kind: PushKind,
    conversation_id: i32,
    about: About,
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
    /// What it asks about, for a conversation that stopped.
    pub stopped: Option<Stopped>,
}

#[derive(Debug, Default)]
struct Connection {
    conversation_id: Option<i32>,
    delegate: Option<AskDelegate>,
}

/// What the notifier remembers per connection.
#[derive(Debug, Default)]
pub(super) struct Tracker {
    connections: HashMap<String, Connection>,
    /// The kept questions (`pending_question_service`) told of that nobody has
    /// settled: one outlives its connection, and is asked again on the next.
    asked: HashSet<String>,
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
        }
        | AcpEvent::ConnectionReplaced { .. } = &envelope.payload
        {
            self.connections.remove(id);
            return None;
        }
        let kind = {
            let connection = self.connections.entry(id.to_string()).or_default();
            event_kind(connection, &envelope.payload)
        };
        match &envelope.payload {
            AcpEvent::QuestionResolved { question_id, .. } => {
                self.asked.remove(question_id);
            }
            AcpEvent::QuestionRequest { question_id, .. }
                if kind.is_some()
                    && is_kept(question_id)
                    && !self.asked.insert(question_id.clone()) =>
            {
                return None;
            }
            AcpEvent::AskForwarded { request_id, .. } if is_kept(request_id) => {
                self.asked.insert(request_id.clone());
            }
            _ => {}
        }
        let kind = kind?;
        Some(Trigger {
            connection_id: id.to_string(),
            kind,
            conversation_id: self.connections.get(id).and_then(|c| c.conversation_id),
            stopped: None,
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
        AcpEvent::TurnComplete {
            failure: Some(_), ..
        } => Some(PushKind::Error),
        AcpEvent::TurnComplete {
            stop_reason,
            agents_at_work,
            ..
        } => match stop_reason.as_str() {
            // Told when they have ended.
            "end_turn" if *agents_at_work => None,
            "end_turn" => Some(PushKind::TurnComplete),
            // Cancelled by the person, or told by an `Error` of its own.
            _ => None,
        },
        AcpEvent::BackgroundWorkEnded { .. } => Some(PushKind::TurnComplete),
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

/// Which pushes a gap is kept between: per subscription (`K`), kind and
/// conversation.
type GapKey<K> = (K, PushKind, Option<i32>);

/// A push held until its gap has passed.
#[derive(Debug)]
struct Held<T> {
    due: Instant,
    push: T,
}

/// The send gaps, per subscription: one push per kind and conversation in
/// [`PER_KIND_GAP`], and a turn's end or error not within [`ANY_GAP`] of
/// the previous push. A push that does not fit is held, not dropped, and
/// goes out when the gap has passed; a newer one for the same subscription,
/// kind and conversation replaces it (it says the same, later).
#[derive(Debug)]
pub(super) struct Throttle<K, T> {
    last: HashMap<GapKey<K>, Instant>,
    any: HashMap<K, Instant>,
    held: HashMap<GapKey<K>, Held<T>>,
}

impl<K, T> Default for Throttle<K, T> {
    fn default() -> Self {
        Self {
            last: HashMap::new(),
            any: HashMap::new(),
            held: HashMap::new(),
        }
    }
}

impl<K: Copy + Eq + Hash + Ord, T> Throttle<K, T> {
    /// A push of `kind` about `conversation_id` to `sub`: given back when it
    /// may go now (its slot claimed), otherwise held.
    pub(super) fn offer(
        &mut self,
        sub: K,
        kind: PushKind,
        conversation_id: Option<i32>,
        push: T,
        now: Instant,
    ) -> Option<T> {
        let key = (sub, kind, conversation_id);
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
    pub(super) fn hold(&mut self, key: GapKey<K>, push: T, due: Instant) {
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
        let mut due: Vec<(Instant, bool, GapKey<K>)> = self
            .held
            .iter()
            .filter(|(_, held)| held.due <= now)
            .map(|(key, held)| (held.due, !key.1.urgent(), *key))
            .collect();
        due.sort_by_key(|(at, routine, (sub, _, conversation_id))| {
            (*at, *routine, *sub, *conversation_id)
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
    fn free_at(&self, key: GapKey<K>, now: Instant) -> Option<Instant> {
        let (sub, kind, _) = key;
        let mut due = self.last.get(&key).map(|last| *last + PER_KIND_GAP);
        if !kind.urgent() {
            due = due.max(self.any.get(&sub).map(|last| *last + ANY_GAP));
        }
        due.filter(|due| *due > now)
    }

    fn claim(&mut self, key: GapKey<K>, now: Instant) {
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

    fn failed(stop_reason: &str) -> serde_json::Value {
        let mut turn = turn(stop_reason);
        turn["failure"] = json!("You've hit your limit");
        turn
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
    fn a_failed_turn_ends_as_an_error() {
        let mut tracker = Tracker::default();
        assert_eq!(
            kinds(
                &mut tracker,
                vec![failed("end_turn"), turn("end_turn"), failed("rejected")]
            ),
            vec![
                Some(PushKind::Error),
                Some(PushKind::TurnComplete),
                Some(PushKind::Error),
            ]
        );
    }

    /// Told once, when the sub-agents it left at work have ended.
    #[test]
    fn a_turn_that_leaves_sub_agents_at_work_is_told_with_their_end() {
        let mut held = turn("end_turn");
        held["agents_at_work"] = json!(true);
        let mut tracker = Tracker::default();
        assert_eq!(
            kinds(
                &mut tracker,
                vec![
                    held,
                    json!({"type": "background_work_ended", "agent_type": "claude_code"}),
                ]
            ),
            vec![None, Some(PushKind::TurnComplete)]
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

    /// It is asked again on each connection its conversation is opened on, and
    /// told once until it is settled; also when the assistant handed it back.
    #[test]
    fn a_kept_question_is_told_once() {
        let asks = |id: &str| {
            let mut asks = question(false);
            asks["question_id"] = json!(id);
            asks
        };
        let mut tracker = Tracker::default();
        let forwarded = json!({"type": "ask_forwarded", "request_id": "cq-2", "kind": "question"});
        let told = kinds(
            &mut tracker,
            vec![asks("cq-1"), asks("cq-1"), forwarded, asks("cq-2")],
        );
        let question = Some(PushKind::QuestionRequest);
        assert_eq!(told, vec![question, None, question, None]);
        kinds(
            &mut tracker,
            vec![json!({"type": "question_resolved", "question_id": "cq-1"})],
        );
        assert!(tracker.asked.contains("cq-2") && tracker.asked.len() == 1);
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
                stopped: None,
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

    /// A connection a native driver hosts is told as one on ACP: a request
    /// once, and each turn once, by how it ended.
    #[tokio::test]
    async fn a_hosted_connection_pushes_its_requests_and_each_turn_once() {
        use codeg_protocol::agent::{
            CancelCause, Failure, FailureClass, Request, RequestId, StopReason,
        };

        use crate::acp::manager::ConnectionManager;
        use crate::acp::prompt_admission::PromptSource;
        use crate::acp::types::PromptInputBlock;
        use crate::driver::fake::FakeStep;
        use crate::driver::shell::on_fake::HostedOnFake;
        use crate::web::event_bridge::EventEmitter;

        let manager = ConnectionManager::new();
        let commands = manager
            .insert_test_connection_live("hosted", AgentType::Codex, None, EventEmitter::Noop)
            .await;
        let state = manager.get_state("hosted").await.expect("it is live");
        let hosted = HostedOnFake::start(commands, state, EventEmitter::Noop).await;
        let send = |text: &str| {
            let text = text.to_string();
            manager.send_prompt(
                "hosted",
                vec![PromptInputBlock::Text { text }],
                PromptSource::user(),
            )
        };

        send("first").await.expect("admitted");
        hosted.turn().await;
        let card: Request = serde_json::from_value(json!({
            "request_id": "req-1", "response_route": "live", "type": "approval",
            "subject": "tool", "title": "Run `ls`?",
            "options": [{"option_id": "allow", "label": "Allow"}],
        }))
        .unwrap();
        let withdraws = async {
            while hosted.driver.waiting_requests().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let id = RequestId::new("req-1");
            let step = FakeStep::Withdraw(id, CancelCause::AgentWithdrew);
            hosted.driver.play(vec![step]).await;
        };
        tokio::join!(
            hosted.driver.play(vec![FakeStep::OpenRequest(card)]),
            withdraws
        );
        hosted.finish_turn("Done.", StopReason::EndTurn, None).await;
        // The state is ready for the next prompt once the end is told.
        hosted.told().await;
        send("second").await.expect("admitted");
        let failure = Failure::new(FailureClass::Request, "the model is gone");
        hosted
            .finish_turn("", StopReason::Error, Some(failure))
            .await;

        let mut tracker = Tracker::default();
        let kinds: Vec<PushKind> = hosted
            .told()
            .await
            .iter()
            .filter_map(|event| tracker.observe(event))
            .map(|trigger| trigger.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![
                PushKind::PermissionRequest,
                PushKind::TurnComplete,
                PushKind::Error
            ]
        );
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
            waits_until: Set(None),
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

    /// A stop is pushed while it asks, by the name of what it stopped on and
    /// nothing else that tells who signs in there.
    #[tokio::test]
    async fn a_stop_that_asks_is_a_question_about_its_source() {
        use codeg_acp::sources::testing;
        use codeg_protocol::agent::{AgentInstanceId, OutReason};

        use crate::db::service::conversation_stop_service::NewStop;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/push-stops").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        let work = testing::add(&db, AgentType::Codex, "work").await;
        let own = testing::own(&db, AgentType::Codex).await;
        let stop = |instance: &AgentInstanceId, state| NewStop {
            conversation_id: id,
            attempt_id: "turn/1".to_owned(),
            instance: instance.clone(),
            reason: OutReason::KeyRefused,
            until: None,
            state,
            failure: None,
            input: None,
            evidence: None,
            owner: None,
            unattended: false,
        };
        let conn = &db.conn;
        assert_eq!(stopped(conn, id).await, None);
        for (instance, source) in [(&work, Some("work")), (&own, None)] {
            let asks = stop(instance, StopState::Asking);
            conversation_stop_service::put(conn, asks).await.unwrap();
            let trigger = stopped(conn, id).await.expect("it asks");
            assert_eq!(trigger.kind, PushKind::QuestionRequest);
            assert_eq!(trigger.conversation_id, Some(id));
            let expected = Stopped {
                reason: OutReason::KeyRefused,
                source: source.map(str::to_owned),
            };
            assert_eq!(trigger.stopped, Some(expected));
        }
        // Answered already.
        let taken = stop(&work, StopState::Taken);
        conversation_stop_service::put(conn, taken).await.unwrap();
        assert_eq!(stopped(conn, id).await, None);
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

    // ─── Gating per kind of subscription ────────────────────────────────

    mod gating {
        use std::sync::Mutex;

        use async_trait::async_trait;

        use super::*;
        use crate::db::entities::native_push_subscription;
        use crate::db::service::direct_device_service::{self, NewDirectDevice};
        use crate::db::service::push_service::{self, NewNativeSubscription, PushDevice};
        use crate::db::service::relay_service::{self, NewPushSubscription, NewRelayDevice};
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use crate::relay::push::sender::{
            may_post_to, topic, PushRequest, PushResponse, PushTarget, PushTransport,
        };
        use crate::relay::push::ways::Ways;

        const P256DH: &str = "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
        const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";

        /// The ways in, as a test sets them.
        #[derive(Default)]
        struct TestWays {
            relay: bool,
            direct: bool,
            host_id: Option<String>,
            visible: Vec<i32>,
        }

        impl Ways for TestWays {
            fn relay_on(&self) -> bool {
                self.relay
            }
            fn direct_on(&self) -> bool {
                self.direct
            }
            fn relay_device_visible(&self, device_id: i32) -> bool {
                self.visible.contains(&device_id)
            }
            fn host_id(&self) -> Option<String> {
                self.host_id.clone()
            }
            fn page_origin(&self) -> Option<String> {
                None
            }
        }

        /// Accepts every request, keeping it.
        #[derive(Default)]
        struct Recording {
            requests: Mutex<Vec<PushRequest>>,
        }

        impl Recording {
            fn handles(&self) -> Vec<String> {
                self.requests
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|request| match &request.target {
                        PushTarget::Gateway { handle } => handle.clone(),
                        PushTarget::WebPush { endpoint, .. } => endpoint.clone(),
                    })
                    .collect()
            }
        }

        #[async_trait]
        impl PushTransport for Recording {
            async fn post(&self, request: &PushRequest) -> Result<PushResponse, String> {
                self.requests.lock().unwrap().push(request.clone());
                Ok(PushResponse::from(201))
            }
        }

        struct World {
            db: crate::db::AppDatabase,
            web: Arc<Recording>,
            gateway: Arc<Recording>,
            conversation_id: i32,
            /// A phone reached only directly, subscribed natively.
            direct_native: native_push_subscription::Model,
            /// A phone reached only through a relay, subscribed natively.
            relay_native: native_push_subscription::Model,
        }

        impl World {
            async fn new(web_push: bool) -> Self {
                let db = fresh_in_memory_db().await;
                let conn = &db.conn;
                let folder = seed_folder(&db, "/tmp/push-gating").await;
                let conversation_id = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
                let direct = direct_device_service::insert_direct_device(
                    conn,
                    NewDirectDevice {
                        name: "Direct phone".into(),
                        user_agent: "CodegMobile".into(),
                        token_hash: "hash-direct".into(),
                        device_group: None,
                    },
                )
                .await
                .unwrap()
                .id;
                let relay = |n: u8| NewRelayDevice {
                    name: format!("Relay phone {n}"),
                    user_agent: "CodegMobile".into(),
                    noise_pk: format!("pk-{n}"),
                    tag: format!("tag-{n}"),
                    token_hash: format!("hash-{n}"),
                    device_group: None,
                };
                let relay_app = relay_service::insert_relay_device(conn, relay(1))
                    .await
                    .unwrap()
                    .id;
                let subscribe = |device, handle: &str| NewNativeSubscription {
                    device,
                    platform: "apns".into(),
                    handle: handle.into(),
                    p256dh: P256DH.into(),
                    auth: AUTH.into(),
                    events: vec!["turn_complete".into(), "permission_request".into()],
                    hide_content: false,
                };
                let direct_native = push_service::upsert_subscription(
                    conn,
                    subscribe(PushDevice::Direct(direct), "h1.direct"),
                )
                .await
                .unwrap();
                let relay_native = push_service::upsert_subscription(
                    conn,
                    subscribe(PushDevice::Relay(relay_app), "h1.relay"),
                )
                .await
                .unwrap();
                if web_push {
                    let shell = relay_service::insert_relay_device(conn, relay(2))
                        .await
                        .unwrap()
                        .id;
                    relay_service::upsert_push_subscription(
                        conn,
                        NewPushSubscription {
                            device_id: shell,
                            endpoint: "https://fcm.googleapis.com/fcm/send/shell".into(),
                            p256dh: P256DH.into(),
                            auth: AUTH.into(),
                            events: vec!["turn_complete".into()],
                            hide_content: false,
                        },
                    )
                    .await
                    .unwrap();
                }
                Self {
                    db,
                    web: Arc::default(),
                    gateway: Arc::default(),
                    conversation_id,
                    direct_native,
                    relay_native,
                }
            }

            fn env(&self, ways: TestWays) -> PushEnv {
                PushEnv {
                    ways: Arc::new(ways),
                    web: self.web.clone(),
                    gateway: self.gateway.clone(),
                }
            }

            fn trigger(&self, kind: PushKind) -> Trigger {
                Trigger {
                    connection_id: "c".into(),
                    kind,
                    conversation_id: Some(self.conversation_id),
                    stopped: None,
                }
            }

            async fn dispatch(&self, env: &PushEnv, kind: PushKind) {
                let mut throttle = Throttle::default();
                dispatch(
                    env,
                    &self.db.conn,
                    &mut Tracker::default(),
                    &mut throttle,
                    self.trigger(kind),
                )
                .await;
            }

            /// The gateway's handles once `count` arrived (sends run in the
            /// background), and nothing more came for a moment.
            async fn sent(&self, count: usize) -> (Vec<String>, Vec<String>) {
                let deadline = Instant::now() + Duration::from_secs(10);
                while self.gateway.handles().len() + self.web.handles().len() < count
                    && Instant::now() < deadline
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                let mut gateway = self.gateway.handles();
                gateway.sort();
                (gateway, self.web.handles())
            }
        }

        fn direct_only() -> TestWays {
            TestWays {
                direct: true,
                ..TestWays::default()
            }
        }

        /// Direct access only, relay access off, no relay identity at all:
        /// the phone reached directly is pushed, through the gateway; the
        /// relay phone and the Shell's Web Push are not.
        #[tokio::test]
        async fn direct_access_alone_pushes_the_direct_phone_natively() {
            let world = World::new(true).await;
            let env = world.env(direct_only());
            world.dispatch(&env, PushKind::TurnComplete).await;
            let (gateway, web) = world.sent(1).await;
            assert_eq!(gateway, ["h1.direct"]);
            assert!(web.is_empty());

            // What was sent is the event's, keyed by the subscription's secret.
            let request = world.gateway.requests.lock().unwrap()[0].clone();
            assert_eq!(
                request.options.topic.as_deref(),
                Some(topic(AUTH, PushKind::TurnComplete, world.conversation_id).as_str())
            );
            assert!(request.options.urgent);
            // And the outcome was recorded on its row.
            let row = push_service::get_subscription(&world.db.conn, world.direct_native.id)
                .await
                .unwrap()
                .unwrap();
            assert!(row.last_ok_at.is_some());
        }

        /// Relay access only: the phones with a relay device are pushed, the
        /// one reached only directly is not.
        #[tokio::test]
        async fn relay_access_alone_leaves_the_direct_phone_out() {
            let world = World::new(false).await;
            let env = world.env(TestWays {
                relay: true,
                host_id: Some("h0st".into()),
                ..TestWays::default()
            });
            world.dispatch(&env, PushKind::PermissionRequest).await;
            let (gateway, web) = world.sent(1).await;
            assert_eq!(gateway, ["h1.relay"]);
            assert!(web.is_empty());
            assert!(world.gateway.requests.lock().unwrap()[0].options.urgent);
        }

        /// Both ways closed: nothing at all.
        #[tokio::test]
        async fn nothing_goes_out_with_every_way_closed() {
            let world = World::new(true).await;
            let env = world.env(TestWays {
                host_id: Some("h0st".into()),
                ..TestWays::default()
            });
            world.dispatch(&env, PushKind::TurnComplete).await;
            assert_eq!(world.sent(0).await, (vec![], vec![]));
        }

        /// The relay phone's page shows Codeg: its push waits, the other
        /// phone's goes.
        #[tokio::test]
        async fn a_phone_looking_at_codeg_is_not_pushed() {
            let world = World::new(false).await;
            let relay_device = world.relay_native.relay_device_id.unwrap();
            let env = world.env(TestWays {
                relay: true,
                direct: true,
                visible: vec![relay_device],
                ..TestWays::default()
            });
            world.dispatch(&env, PushKind::TurnComplete).await;
            let (gateway, _) = world.sent(1).await;
            assert_eq!(gateway, ["h1.direct"]);
        }

        fn held(world: &World, row: &native_push_subscription::Model) -> Push {
            Push {
                subscription: Subscription::Native(row.clone()),
                host_id: None,
                subject: String::new(),
                kind: PushKind::TurnComplete,
                conversation_id: world.conversation_id,
                about: About::default(),
                at: 1,
                release_tries: 0,
            }
        }

        /// A held push goes out on release under the same rule: with only
        /// direct access, to the direct phone and not the relay one.
        #[tokio::test]
        async fn release_sends_held_pushes_by_their_own_way() {
            let world = World::new(false).await;
            let env = world.env(direct_only());
            let mut throttle = Throttle::default();
            let now = Instant::now();
            for row in [&world.direct_native, &world.relay_native] {
                let push = held(&world, row);
                let key = (push.subscription.key(), push.kind, Some(push.conversation_id));
                throttle.hold(key, push, now);
            }
            release(&env, &world.db.conn, &mut throttle).await;
            let (gateway, web) = world.sent(1).await;
            assert_eq!(gateway, ["h1.direct"]);
            assert!(web.is_empty());
            assert_eq!(throttle.next_due(), None);
        }

        /// The check before every try follows the same rule, and refuses a
        /// subscription replaced or expired since.
        #[tokio::test]
        async fn every_try_checks_the_way_and_the_subscription() {
            let world = World::new(false).await;
            let conn = &world.db.conn;
            let direct = Subscription::Native(world.direct_native.clone());
            let relay = Subscription::Native(world.relay_native.clone());

            let env = world.env(direct_only());
            assert!(may_post_to(&env, conn, &direct).await);
            assert!(!may_post_to(&env, conn, &relay).await);
            let env = world.env(TestWays {
                relay: true,
                ..TestWays::default()
            });
            assert!(!may_post_to(&env, conn, &direct).await);
            assert!(may_post_to(&env, conn, &relay).await);

            // Expired, or replaced by a new subscription: no more tries.
            let env = world.env(direct_only());
            let row = &world.direct_native;
            push_service::record_error(conn, row.id, row.created_at, "HTTP 410 Gone", true)
                .await
                .unwrap();
            assert!(!may_post_to(&env, conn, &direct).await);
            let device = PushDevice::Direct(row.direct_device_id.unwrap());
            push_service::upsert_subscription(
                conn,
                NewNativeSubscription {
                    device,
                    platform: "apns".into(),
                    handle: "h1.direct2".into(),
                    p256dh: P256DH.into(),
                    auth: AUTH.into(),
                    events: vec![],
                    hide_content: false,
                },
            )
            .await
            .unwrap();
            assert!(!may_post_to(&env, conn, &direct).await);
        }
    }
}
