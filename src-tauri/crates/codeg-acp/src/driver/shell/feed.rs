//! What the rest of Codeg reads about a hosted connection (task A36).
//!
//! A native driver publishes the contract's events, and the clients read those
//! ([`super::AGENT_EVENT_CHANNEL`]). Everything else in Codeg (the lifecycle
//! worker, delegation, the work board, automations, the personal agent,
//! chat channels, `codeg-cli`, extensions, push, the pet) reads what an ACP
//! connection gives: [`SessionState`] and the `AcpEvent`s on the
//! `InternalEventBus`. The [`Feed`] tells them the same session in those
//! terms: it hears each published event, in order, and applies what it means
//! as `AcpEvent`s. What a turn says and asks its clients read from the
//! published stream, and of these events they get the rest: the session's
//! state, turns starting and ending, failures, notices
//! ([`crate::acp::session_state::only_in_process`]).
//!
//! - **Turns.** A logical turn is one `StatusChanged{Prompting}` and one
//!   `TurnComplete`, however many attempts and moves it took; what it
//!   said comes before its end, its failure right before it.
//! - **Items** are told while their turn runs, as the differences to what was
//!   told already. Background tasks, notices and compactions are told
//!   whenever they come. The history a connection starts with is seeded, not
//!   published, so none of it is told.
//! - **Requests** keep their published ids, which is what an answer names.
//!   Approvals show one at a time, as on ACP.
//! - **The goal** is on no session patch: the clients show its steps, which
//!   are items, and its driver says apart from them whether it runs
//!   (`EventSink::goal_runs`), since a goal the session was opened with has
//!   its items in the history already.
//! - **Scheduled jobs** are on no session patch either: until when the agent
//!   waits for one is only told here (`EventSink::waits_until`).
//!
//! Not told: a retry parked on a usage limit, which the clients show from the
//! published session.

mod asks;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use codeg_history::history_events::native_call_id;
use codeg_protocol::agent::{
    AgentEvent, AnswerOrigin, ApprovalSubject, BackgroundTaskKind, Failure, FailureClass,
    ForkSupport, Image, IntentAction, Item, ItemBody, ItemId, ItemStatus, Location,
    NoticeSeverity, Request, RequestAnswer, RequestId, RequestPayload, RewindSupport,
    SessionPatch, SessionView, SteeringMode, StopReason, TextChannel, TodoEntry, TodoStatus,
    ToolCall, ToolCanonical, ToolKind, TurnId, TurnOrigin,
};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, RwLock};

use self::asks::permission_origin;
pub(crate) use self::asks::{
    contract_origin, contract_permission_origin, question_answer, question_origin, question_specs,
    request_answer,
};
use crate::acp::connection::hosted::{permission_option, probe_snapshot};
use crate::acp::connection::{
    turn_failure_error_event, CONTEXT_COMPACTION_TITLE, PARENT_TOOL_CALL_META_KEY,
};
use crate::acp::emit::{emit_with_state, emit_with_state_built};
use crate::acp::ext_permission::answered_label;
use crate::acp::feedback::NativeSteering;
use crate::acp::question::redacted_outcome;
use crate::acp::session_state::{SessionState, Transcript};
use crate::acp::session_title::publish_native_title;
use crate::acp::types::{
    AcpEvent, AnswerResolution, AsyncTaskDelta, ConnectionStatus, PermissionAnswerOrigin,
    PlanEntryInfo, RemoteControlInfo, SessionFailureRecord, SessionNotice, ToolApprovalInfo,
    ToolCallImageInfo, TurnCompletionOrigin,
};
use crate::db::service::pending_question_service;
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

/// The frame a compaction is.
const COMPACTION: &str = "context_compaction";
/// What the goal card offers, where the driver takes a goal.
const GOAL_ACTIONS: [&str; 3] = ["pause", "resume", "clear"];

/// Where a connection's published events go for the readers inside Codeg.
/// The events are told on a task of their own, in order.
pub(super) struct Feed {
    tx: mpsc::UnboundedSender<Fed>,
}

enum Fed {
    Event(Box<AgentEvent>),
    /// Whether the session's goal runs. Between turns too: Codex goes on with
    /// a goal by itself.
    Goal(bool),
    /// Until when the agent's process has to stay for a job the session
    /// scheduled.
    WaitsUntil(Option<DateTime<Utc>>),
    /// The approval that opens next under this id is answered already: nobody
    /// was asked.
    Unasked(RequestId),
    /// The agent went by itself: the turn that ends now never got its end.
    Exited,
    /// Everything before it is told.
    Settled(oneshot::Sender<()>),
}

impl Feed {
    /// Tell the readers of `state` and `emitter` about `agent`'s session.
    /// Ends once the feed is dropped.
    pub(super) fn start(
        state: Arc<RwLock<SessionState>>,
        emitter: EventEmitter,
        agent: AgentType,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut teller = Teller::new(state, emitter, agent);
        tokio::spawn(async move {
            while let Some(fed) = rx.recv().await {
                match fed {
                    Fed::Event(event) => teller.on_event(&event).await,
                    Fed::Goal(runs) => teller.state.write().await.goal_active = runs,
                    Fed::WaitsUntil(until) => teller.state.write().await.waits_until = until,
                    Fed::Unasked(request_id) => {
                        teller.unasked.insert(request_id);
                    }
                    Fed::Exited => teller.exited = true,
                    Fed::Settled(done) => {
                        let _ = done.send(());
                    }
                }
            }
        });
        Self { tx }
    }

    /// The next published event.
    pub(super) fn event(&self, event: &AgentEvent) {
        let _ = self.tx.send(Fed::Event(Box::new(event.clone())));
    }

    /// See [`Fed::Goal`].
    pub(super) fn goal(&self, runs: bool) {
        let _ = self.tx.send(Fed::Goal(runs));
    }

    /// See [`Fed::WaitsUntil`].
    pub(super) fn waits_until(&self, until: Option<DateTime<Utc>>) {
        let _ = self.tx.send(Fed::WaitsUntil(until));
    }

    /// See [`Fed::Unasked`].
    pub(super) fn unasked(&self, request_id: RequestId) {
        let _ = self.tx.send(Fed::Unasked(request_id));
    }

    /// See [`Fed::Exited`].
    pub(super) fn exited(&self) {
        let _ = self.tx.send(Fed::Exited);
    }

    /// Wait until everything published so far is told.
    pub(super) async fn settled(&self) {
        let (done, told) = oneshot::channel();
        if self.tx.send(Fed::Settled(done)).is_ok() {
            let _ = told.await;
        }
    }
}

/// The logical turn that runs.
struct OpenTurn {
    turn_id: TurnId,
    origin: TurnOrigin,
}

/// Which run of words a piece of text belongs to: whose, and whether it is
/// reasoning.
type Voice = (Option<String>, bool);

/// What was told of an item.
#[derive(Default)]
struct Told {
    /// Counts up in the order the items were first told.
    order: u64,
    /// The words of a message, a plan or reasoning.
    text: Option<String>,
    /// Those words are the turn's reply: a retraction takes them back.
    reply: bool,
    call: Option<CallView>,
    output: String,
    task: Option<AsyncTaskDelta>,
    noticed: bool,
}

/// A tool call as an ACP one, its output aside.
#[derive(Clone, PartialEq)]
struct CallView {
    title: String,
    kind: &'static str,
    status: &'static str,
    input: Option<String>,
    locations: Option<Value>,
    meta: Option<Value>,
    images: Vec<Image>,
}

impl CallView {
    fn is_over(&self) -> bool {
        matches!(self.status, "completed" | "failed")
    }
}

/// Turns published events into what the readers inside Codeg are told.
struct Teller {
    state: Arc<RwLock<SessionState>>,
    emitter: EventEmitter,
    agent: AgentType,
    /// The items of the turn, the running background tasks and the session,
    /// reduced as the clients' copy is.
    items: Transcript,
    told: HashMap<ItemId, Told>,
    /// Told items so far.
    count: u64,
    /// The tool call id each item goes by, from the first time it was named.
    calls: HashMap<ItemId, String>,
    /// The last turn's items: what still comes of them is not this turn's.
    past: HashSet<ItemId>,
    turn: Option<OpenTurn>,
    /// Turns ended, as the shell counts them.
    completed: u64,
    /// The item whose words were told last, while nothing came between.
    last: Option<(ItemId, Voice)>,
    /// Failures the turn's items named, until its end tells them.
    errors: Vec<Failure>,
    /// The approvals waiting for an answer; the first one is showing.
    approvals: VecDeque<Request>,
    /// The approvals that were answered before anyone was asked
    /// ([`Fed::Unasked`]): nobody is told that they wait.
    unasked: HashSet<RequestId>,
    answered: Vec<Request>,
    /// The questions waiting for an answer; the last one is showing.
    questions: Vec<Request>,
    /// The agent's name for the session, until the conversation can take it.
    title: Option<String>,
    exited: bool,
}

impl Teller {
    fn new(state: Arc<RwLock<SessionState>>, emitter: EventEmitter, agent: AgentType) -> Self {
        Self {
            state,
            emitter,
            agent,
            items: Transcript::new(),
            told: HashMap::new(),
            count: 0,
            calls: HashMap::new(),
            past: HashSet::new(),
            turn: None,
            completed: 0,
            last: None,
            errors: Vec::new(),
            approvals: VecDeque::new(),
            unasked: HashSet::new(),
            answered: Vec::new(),
            questions: Vec::new(),
            title: None,
            exited: false,
        }
    }

    async fn tell(&self, event: AcpEvent) {
        emit_with_state(&self.state, &self.emitter, event).await;
    }

    async fn tell_all(&self, events: Vec<AcpEvent>) {
        for event in events {
            self.tell(event).await;
        }
    }

    fn reduce(&mut self, event: &AgentEvent) {
        let seq = self.items.seq() + 1;
        self.items.apply_event(seq, event, Utc::now());
    }

    async fn on_event(&mut self, event: &AgentEvent) {
        if let AgentEvent::SessionPatch { patch } = event {
            let before = self.items.session().clone();
            self.reduce(event);
            self.on_session(patch, before).await;
            return;
        }
        self.reduce(event);
        let events = match event {
            AgentEvent::ItemUpsert { item } if item.status == ItemStatus::Retracted => {
                self.gone_events()
            }
            AgentEvent::ItemUpsert { item } => {
                let mut events = self.item_events(&item.id);
                events.extend(self.review_event(item));
                events
            }
            // Told once it is complete.
            AgentEvent::ItemAppendText {
                channel: TextChannel::Input,
                ..
            } => Vec::new(),
            AgentEvent::ItemAppendText { item_id, .. } => self.item_events(item_id),
            AgentEvent::ItemAppendOutput {
                item_id,
                text,
                replace,
            } => self.output_events(item_id, (!*replace).then_some(text.as_str())),
            AgentEvent::ItemClose {
                status: ItemStatus::Retracted,
                ..
            } => self.gone_events(),
            AgentEvent::ItemClose { item_id, .. } => self.item_events(item_id),
            AgentEvent::ItemRebind { from, to } => {
                self.rebind(from, to);
                self.item_events(to)
            }
            AgentEvent::ThreadReset | AgentEvent::ThreadTruncate { .. } => {
                let items = &self.items;
                self.told.retain(|id, _| items.item(id).is_some());
                // It was to follow what is gone.
                if self.state.read().await.prompt_suggestion.is_some() {
                    self.tell(AcpEvent::PromptSuggestion { text: None }).await;
                }
                Vec::new()
            }
            AgentEvent::TurnStarted {
                turn_id, origin, ..
            } => return self.on_turn_started(turn_id, *origin).await,
            AgentEvent::TurnCompleted {
                turn_id,
                origin,
                stop_reason,
                failure,
                ..
            } => {
                return self
                    .on_turn_completed(turn_id, *origin, *stop_reason, failure.as_ref())
                    .await;
            }
            AgentEvent::RequestOpen { request } => return self.on_request(request).await,
            AgentEvent::RequestResolved {
                request_id,
                answer,
                origin,
            } => {
                return self
                    .on_settled(request_id, Some((answer, origin.as_ref())))
                    .await;
            }
            AgentEvent::RequestWithdrawn { request_id, .. } => {
                return self.on_settled(request_id, None).await;
            }
            _ => Vec::new(),
        };
        self.tell_all(events).await;
    }

    // ── The session ─────────────────────────────────────────────────────

    /// `patch` came on top of `before`.
    async fn on_session(&mut self, patch: &SessionPatch, before: SessionView) {
        let now = self.items.session().clone();
        // Before it is open, its driver may already name it.
        let started = patch.session_id.is_some()
            && now.capabilities.is_some()
            && (now.session_id != before.session_id
                || (patch.capabilities.is_some() && self.turn.is_none()));
        if before.session_id.is_some() && now.session_id != before.session_id {
            // A fork starts without its parent's goal.
            self.state.write().await.goal_active = false;
        }
        if let Some(session_id) = now.session_id.clone().filter(|_| started) {
            self.tell(AcpEvent::SessionStarted { session_id }).await;
            if self.turn.is_some() {
                // Its turn goes on. Written, not told: a new `Prompting`
                // would start the turn's content over.
                self.state.write().await.status = ConnectionStatus::Prompting;
            }
        }
        let changed = started
            || now.options != before.options
            || now.commands != before.commands
            || now.capabilities != before.capabilities;
        if let Some(capabilities) = now.capabilities.as_ref().filter(|_| changed) {
            let snapshot = probe_snapshot(
                now.options.clone().unwrap_or_default(),
                now.commands.clone().unwrap_or_default(),
                capabilities,
            );
            if started || now.options != before.options {
                if let Some(modes) = snapshot.modes {
                    self.tell(AcpEvent::SessionModes { modes }).await;
                }
                let config_options = snapshot.config_options;
                self.tell(AcpEvent::SessionConfigOptions { config_options })
                    .await;
            }
            if started || now.capabilities != before.capabilities {
                {
                    let mut state = self.state.write().await;
                    state.native_steering = (capabilities.steering == SteeringMode::Inject)
                        .then_some(NativeSteering::SessionSteering);
                    // What the goal card offers.
                    state.goal_actions = Some(if capabilities.goal {
                        Vec::from(GOAL_ACTIONS.map(str::to_owned))
                    } else {
                        Vec::new()
                    });
                }
                if let Some(prompt_capabilities) = snapshot.prompt_capabilities {
                    self.tell(AcpEvent::PromptCapabilities {
                        prompt_capabilities,
                    })
                    .await;
                }
                let supported = capabilities.fork != ForkSupport::None;
                self.tell(AcpEvent::ForkSupported { supported }).await;
                let supported = capabilities.rewind != RewindSupport::None;
                let files = capabilities.rewind == RewindSupport::Files;
                self.tell(AcpEvent::RewindSupported { supported, files })
                    .await;
            }
            if started || now.commands != before.commands {
                let commands = snapshot.available_commands;
                self.tell(AcpEvent::AvailableCommands { commands }).await;
            }
        }
        if started {
            self.tell(AcpEvent::SelectorsReady).await;
        }
        if let Some(usage) = now.context_usage.filter(|_| now.context_usage != before.context_usage)
        {
            self.tell(AcpEvent::UsageUpdate {
                used: usage.used,
                size: usage.size,
            })
            .await;
        }
        if let Some(text) = &patch.prompt_suggestion {
            self.tell(AcpEvent::PromptSuggestion { text: text.clone() })
                .await;
        }
        if let Some(remote) = &patch.remote_control {
            let remote_control = remote.as_ref().map(|remote| RemoteControlInfo {
                session_url: remote.session_url.clone(),
                at_startup: remote.at_startup,
            });
            self.tell(AcpEvent::RemoteControl { remote_control }).await;
        }
        let retrying = patch.retry.iter().flatten().find(|retry| retry.limit.is_none());
        if let Some(retry) = retrying {
            let delay = retry.next_at.map(|at| (at - Utc::now()).num_milliseconds());
            self.tell(AcpEvent::TurnRetrying {
                message: retry.message.clone().unwrap_or_default(),
                error_status: None,
                attempt: retry.attempt,
                max_retries: retry.max_attempts,
                retry_delay_ms: delay.and_then(|ms| u64::try_from(ms).ok()),
                echoed_in_reply: false,
                echoed_text: None,
            })
            .await;
        }
        if patch.title.is_some() {
            self.title.clone_from(&patch.title);
            self.offer_title().await;
        }
    }

    /// Give the conversation the agent's name for it, once it has a row.
    async fn offer_title(&mut self) {
        if self.title.is_none() || self.state.read().await.conversation_id.is_none() {
            return;
        }
        let title = self.title.take();
        let shown = crate::acp::session_title::wire_title(self.agent, title.as_deref());
        if let Some(title) = shown {
            publish_native_title(&self.state, &self.emitter, title).await;
        }
    }

    // ── Turns ───────────────────────────────────────────────────────────

    async fn on_turn_started(&mut self, turn_id: &TurnId, origin: TurnOrigin) {
        // Its next attempt.
        if self.turn.as_ref().is_some_and(|open| open.turn_id == *turn_id) {
            return;
        }
        self.turn = Some(OpenTurn {
            turn_id: turn_id.clone(),
            origin,
        });
        self.offer_title().await;
        emit_with_state_built(&self.state, &self.emitter, |s| {
            if origin == TurnOrigin::Prompt {
                s.turn_in_flight = true;
            } else if !s.begin_agent_initiated_turn() {
                // A prompt was admitted meanwhile, and waits for its own turn.
                s.agent_initiated_turn = true;
            }
            Some(AcpEvent::StatusChanged {
                status: ConnectionStatus::Prompting,
            })
        })
        .await;
    }

    async fn on_turn_completed(
        &mut self,
        turn_id: &TurnId,
        origin: TurnOrigin,
        stop_reason: StopReason,
        failure: Option<&Failure>,
    ) {
        self.completed += 1;
        let ends = self.completed;
        self.offer_title().await;
        // What waited on the turn goes with it; the broker says so only after
        // the turn's end.
        let asked: Vec<RequestId> = self
            .approvals
            .iter()
            .chain(&self.questions)
            .filter(|request| !request.outlives_turn && request.turn_id.as_ref() == Some(turn_id))
            .map(|request| request.request_id.clone())
            .collect();
        for request_id in asked {
            self.on_settled(&request_id, None).await;
        }

        let failure = failure.filter(|_| stop_reason != StopReason::Cancelled);
        let errors = std::mem::take(&mut self.errors);
        // A reply the token limit cut off says so in an item too; its reason
        // tells it below.
        if stop_reason != StopReason::MaxTokens {
            for error in errors {
                if failure.is_none_or(|failure| failure.message != error.message) {
                    self.tell(notice("error", error.message, None)).await;
                }
            }
        }
        if let Some(failure) = failure {
            let record = failure_record(turn_id, failure, self.agent);
            self.tell(AcpEvent::SessionFailure { record }).await;
        }
        // The agent went in the middle of it. A driver ends its turn on that
        // before the connection hears of it.
        let exited = self.exited || failure.is_some_and(Failure::is_process_exit);
        let reason = match stop_reason {
            StopReason::EndTurn => "end_turn",
            StopReason::Cancelled | StopReason::Superseded => "cancelled",
            StopReason::MaxTokens => "max_tokens",
            StopReason::MaxTurnRequests => "max_turn_requests",
            StopReason::Refusal => "refusal",
            StopReason::Error if exited => "rejected",
            StopReason::Error if failure.is_some_and(|f| f.class == FailureClass::Auth) => {
                "auth_required"
            }
            // As the adapters end a turn whose failure they tell.
            StopReason::Error if failure.is_some() => "end_turn",
            _ => "unknown",
        };
        if let Some(error) = turn_failure_error_event(reason, self.agent, None) {
            self.tell(error).await;
        }

        let by_agent = origin == TurnOrigin::Agent
            || self.turn.as_ref().is_some_and(|open| open.origin == TurnOrigin::Agent);
        let origin = match (by_agent, stop_reason) {
            (false, _) => TurnCompletionOrigin::Prompt,
            (true, StopReason::Superseded) => TurnCompletionOrigin::AgentInitiatedSuperseded,
            (true, _) => TurnCompletionOrigin::AgentInitiated,
        };
        let session_id = self.items.session().session_id.clone().unwrap_or_default();
        let agent_type = self.agent.to_string();
        emit_with_state_built(&self.state, &self.emitter, |s| {
            // A prompt admitted since the shell ended the turn holds the gate
            // for its own turn (`ConnectionManager` stamps the count with it),
            // as one admitted during a turn of the agent's does.
            let admitted = s.turn_in_flight && s.turns_completed >= ends;
            s.agent_initiated_turn = by_agent || admitted;
            s.turns_completed = ends - 1;
            if exited {
                // The connection's own `Error`, told next, says it.
                s.turn_failure = None;
            }
            Some(AcpEvent::TurnComplete {
                origin,
                agents_at_work: false,
                failure: None,
                session_id,
                stop_reason: reason.to_owned(),
                agent_type,
            })
        })
        .await;
        // The turn's end cleared the state's cards; these still wait.
        let waiting: Vec<AcpEvent> = [self.approval_event(), self.question_event()]
            .into_iter()
            .flatten()
            .collect();
        self.forget_turn();
        if !waiting.is_empty() {
            let mut s = self.state.write().await;
            for event in &waiting {
                s.apply_event(event);
            }
        }
    }

    /// Keep only what outlives the turn: the background tasks still running.
    fn forget_turn(&mut self) {
        self.turn = None;
        self.last = None;
        let running: Vec<Item> = self
            .items
            .items()
            .filter(|item| {
                matches!(item.body, ItemBody::BackgroundTask { .. })
                    && matches!(item.status, ItemStatus::Pending | ItemStatus::InProgress)
            })
            .cloned()
            .collect();
        self.past = self.items.items().map(|item| item.id.clone()).collect();
        self.reduce(&AgentEvent::ThreadReset);
        // Calls still named by what stays.
        let mut named: HashSet<ItemId> = self
            .approvals
            .iter()
            .filter_map(|request| request.item_id.clone())
            .collect();
        for item in running {
            self.past.remove(&item.id);
            if let ItemBody::BackgroundTask {
                tool_call: Some(call),
                ..
            } = &item.body
            {
                named.insert(call.clone());
            }
            self.reduce(&AgentEvent::ItemUpsert { item });
        }
        let items = &self.items;
        self.told.retain(|id, _| items.item(id).is_some());
        self.calls.retain(|id, _| named.contains(id));
    }

    // ── Items ───────────────────────────────────────────────────────────

    /// What is new about the item `id`.
    fn item_events(&mut self, id: &ItemId) -> Vec<AcpEvent> {
        let Some(item) = self.items.item(id) else {
            return Vec::new();
        };
        if self.past.contains(id) {
            return Vec::new();
        }
        let in_turn = self.turn.as_ref().is_some_and(|open| {
            item.turn_id
                .as_ref()
                .is_none_or(|turn_id| *turn_id == open.turn_id)
        });
        let parent = item
            .parent_id
            .as_ref()
            .map(|parent| call_id(&self.items, &mut self.calls, parent));
        let count = &mut self.count;
        let told = self.told.entry(id.clone()).or_insert_with(|| {
            *count += 1;
            Told {
                order: *count,
                ..Told::default()
            }
        });
        if let Some(view) = call_view(item, parent.as_deref(), in_turn) {
            // What is said after a call starts anew.
            if told.call.is_none() {
                self.last = None;
            }
            let call_id = call_id(&self.items, &mut self.calls, id);
            return call_events(told, view, output_of(item), call_id);
        }
        match &item.body {
            ItemBody::AssistantText { text } if in_turn => {
                text_events(told, &mut self.last, id, text, (parent, false))
            }
            ItemBody::Plan { text } if in_turn && parent.is_none() => {
                text_events(told, &mut self.last, id, text, (None, false))
            }
            ItemBody::Reasoning { text } if in_turn => {
                text_events(told, &mut self.last, id, text, (parent, true))
            }
            ItemBody::Todo { entries } if in_turn && parent.is_none() => {
                vec![AcpEvent::PlanUpdate {
                    entries: entries.iter().map(plan_entry).collect(),
                }]
            }
            ItemBody::BackgroundTask {
                tool_call, kind, ..
            } if *kind != BackgroundTaskKind::Turn => {
                let started_by = tool_call
                    .as_ref()
                    .map(|call| call_id(&self.items, &mut self.calls, call));
                let Some(delta) = task_delta(item, started_by) else {
                    return Vec::new();
                };
                if told.task.as_ref() == Some(&delta) {
                    return Vec::new();
                }
                told.task = Some(delta.clone());
                vec![AcpEvent::AsyncTask { delta }]
            }
            ItemBody::Notice {
                severity,
                text,
                detail,
                ..
            } if !told.noticed && !text.trim().is_empty() => {
                told.noticed = true;
                let severity = match severity {
                    NoticeSeverity::Info => "info",
                    NoticeSeverity::Warning => "warning",
                    NoticeSeverity::Error => "error",
                };
                vec![notice(severity, text.clone(), detail.clone())]
            }
            ItemBody::Error { failure } if !told.noticed && parent.is_none() => {
                told.noticed = true;
                if in_turn {
                    // The turn's own end may tell it.
                    self.errors.push(failure.clone());
                    return Vec::new();
                }
                vec![notice("error", failure.message.clone(), None)]
            }
            // The user's own words; a delegation of older history; and
            // what no reader inside Codeg has a use for.
            _ => Vec::new(),
        }
    }

    /// `item` came with what the agent's own reviewer decided about it: no
    /// request was asked, so nothing else tells it. Also once the turn is
    /// over, as a sub-agent may work on; a driver sends a decision once.
    fn review_event(&mut self, item: &Item) -> Option<AcpEvent> {
        let ItemBody::ToolCall(call) = &item.body else {
            return None;
        };
        let review = call.approval.as_ref()?;
        if review.origin != Some(AnswerOrigin::AutoReview) {
            return None;
        }
        let kind = match review.intent?.action {
            IntentAction::Allow => "allow_once",
            IntentAction::Reject => "reject_once",
        };
        Some(AcpEvent::ToolApproval {
            approval: ToolApprovalInfo {
                tool_call_id: call_id(&self.items, &mut self.calls, &item.id),
                option_kind: kind.to_owned(),
                option_name: review.label.clone().unwrap_or_default(),
                origin: "auto_review".to_owned(),
                decided_at: review.at.unwrap_or_else(Utc::now),
            },
        })
    }

    /// The output of the call `id` grew by `added`, or was replaced.
    fn output_events(&mut self, id: &ItemId, added: Option<&str>) -> Vec<AcpEvent> {
        let Some(told) = self.told.get_mut(id).filter(|told| told.call.is_some()) else {
            return self.item_events(id);
        };
        let Some(output) = self.items.item(id).and_then(output_of) else {
            return Vec::new();
        };
        // A command may print a lot, a little at a time: where all there was
        // before is told, only what came with this is looked at.
        let next = added.filter(|added| told.output.len() + added.len() == output.len());
        let news = match next {
            Some(added) => {
                let append = !told.output.is_empty();
                told.output.push_str(added);
                (!added.is_empty()).then(|| (added.to_owned(), append))
            }
            None => {
                let news = new_output(&told.output, output);
                told.output = output.to_owned();
                news
            }
        };
        let Some((raw_output, append)) = news else {
            return Vec::new();
        };
        vec![AcpEvent::ToolCallUpdate {
            tool_call_id: call_id(&self.items, &mut self.calls, id),
            title: None,
            status: None,
            content: None,
            raw_input: None,
            raw_output: Some(raw_output),
            raw_output_append: append.then_some(true),
            locations: None,
            meta: None,
            images: None,
        }]
    }

    /// Items were retracted: take back what was told of them, the last first.
    fn gone_events(&mut self) -> Vec<AcpEvent> {
        let mut gone: Vec<ItemId> = self
            .told
            .keys()
            .filter(|id| self.items.item(id).is_none())
            .cloned()
            .collect();
        gone.sort_by_key(|id| std::cmp::Reverse(self.told[id].order));
        let mut events = Vec::new();
        for id in gone {
            let Some(told) = self.told.remove(&id) else {
                continue;
            };
            if self.last.as_ref().is_some_and(|(last, _)| *last == id) {
                self.last = None;
            }
            if let Some(text) = told.text.filter(|_| told.reply) {
                events.extend(taken_back(text));
            }
            if let Some(view) = told.call.filter(|view| !view.is_over()) {
                let failed = CallView {
                    status: "failed",
                    ..view.clone()
                };
                let mut told = Told {
                    call: Some(view),
                    output: told.output.clone(),
                    ..Told::default()
                };
                let call_id = call_id(&self.items, &mut self.calls, &id);
                events.extend(call_events(&mut told, failed, None, call_id));
            }
            let running = told
                .task
                .filter(|task| task.state.as_deref() == Some("running"));
            if let Some(mut delta) = running {
                delta.state = Some("stopped".to_owned());
                events.push(AcpEvent::AsyncTask { delta });
            }
        }
        events
    }

    /// `from` goes by `to` now; what was told of it stands.
    fn rebind(&mut self, from: &ItemId, to: &ItemId) {
        if let Some(told) = self.told.remove(from) {
            self.told.entry(to.clone()).or_insert(told);
        }
        if let Some(call) = self.calls.remove(from) {
            self.calls.entry(to.clone()).or_insert(call);
        }
        if self.past.remove(from) {
            self.past.insert(to.clone());
        }
        if let Some((last, _)) = self.last.as_mut().filter(|(last, _)| last == from) {
            *last = to.clone();
        }
    }

    // ── Requests ────────────────────────────────────────────────────────

    async fn on_request(&mut self, request: &Request) {
        if self.unasked.remove(&request.request_id) {
            self.answered.push(request.clone());
        } else if matches!(request.payload, RequestPayload::Approval { .. }) {
            self.approvals.push_back(request.clone());
            let event = match self.approvals.len() {
                1 => self.approval_event(),
                _ => Some(self.queue_depth()),
            };
            self.tell_all(event.into_iter().collect()).await;
        } else if question_specs(&request.payload).is_some() {
            self.questions.push(request.clone());
            let event = self.question_event();
            self.tell_all(event.into_iter().collect()).await;
        }
    }

    /// `request_id` got the answer `answered`, or (`None`) was withdrawn.
    async fn on_settled(
        &mut self,
        request_id: &RequestId,
        answered: Option<(&RequestAnswer, Option<&AnswerOrigin>)>,
    ) {
        if let Some(at) = position(&self.questions, request_id) {
            let request = self.questions.remove(at);
            let resolution = match answered {
                Some((answer, origin)) => question_resolution(&request, answer, origin),
                None => AnswerResolution::withdrawn(),
            };
            let resolved = AcpEvent::QuestionResolved {
                question_id: request_id.to_string(),
                resolution: Some(resolution),
            };
            // One Codeg keeps outlives its card, which went with the session:
            // `acp::kept_questions` tells when it is settled itself.
            if answered.is_none() && pending_question_service::is_kept(request_id.as_str()) {
                self.state.write().await.apply_event(&resolved);
            } else {
                self.tell(resolved).await;
            }
            // The one before it shows again. It was told when it opened.
            if let Some(event) = self.question_event() {
                self.state.write().await.apply_event(&event);
            }
            return;
        }
        let picked = answered.and_then(|(answer, _)| match answer {
            RequestAnswer::Option { option_id, .. } => Some(option_id.clone()),
            _ => None,
        });
        let origin = answered.and_then(|(_, origin)| permission_origin(origin));
        if let Some(at) = position(&self.answered, request_id) {
            let request = self.answered.remove(at);
            // As on ACP, for whoever heard that it was being decided.
            self.tell(AcpEvent::PermissionResolved {
                request_id: request_id.to_string(),
                option_id: picked,
                origin,
            })
            .await;
            if let Some(approval) = self.tool_approval(&request, answered) {
                self.tell(AcpEvent::ToolApproval { approval }).await;
            }
            return;
        }
        let Some(at) = position(&self.approvals, request_id) else {
            return;
        };
        let Some(request) = self.approvals.remove(at) else {
            return;
        };
        if at > 0 {
            // Never shown: one fewer waits behind the one that is.
            self.tell(self.queue_depth()).await;
        } else {
            // As on ACP, the next card takes its place first.
            let next = self.approval_event();
            self.tell_all(next.into_iter().collect()).await;
        }
        if at == 0 {
            self.tell(AcpEvent::PermissionResolved {
                request_id: request_id.to_string(),
                option_id: picked,
                origin,
            })
            .await;
        }
        if let Some(approval) = self.tool_approval(&request, answered) {
            self.tell(AcpEvent::ToolApproval { approval }).await;
        }
    }

    /// The approval that shows now.
    fn approval_event(&mut self) -> Option<AcpEvent> {
        let queued = self.approvals.len().saturating_sub(1);
        let request = self.approvals.front()?;
        let RequestPayload::Approval { options, .. } = &request.payload else {
            return None;
        };
        let options = options.iter().map(permission_option).collect();
        let tool_call_id = match &request.item_id {
            Some(item_id) => call_id(&self.items, &mut self.calls, item_id),
            None => request.request_id.to_string(),
        };
        let item = request.item_id.as_ref().and_then(|id| self.items.item(id));
        Some(AcpEvent::PermissionRequest {
            request_id: request.request_id.to_string(),
            tool_call: approval_call(&request.payload, item, tool_call_id),
            options,
            queued: u32::try_from(queued).unwrap_or(u32::MAX),
        })
    }

    fn queue_depth(&self) -> AcpEvent {
        let depth = self.approvals.len().saturating_sub(1);
        AcpEvent::PermissionQueueDepth {
            depth: u32::try_from(depth).unwrap_or(u32::MAX),
        }
    }

    /// The question that shows now.
    fn question_event(&self) -> Option<AcpEvent> {
        let request = self.questions.last()?;
        Some(AcpEvent::QuestionRequest {
            question_id: request.request_id.to_string(),
            questions: question_specs(&request.payload)?,
        })
    }

    /// The record of an answered approval, for the call it was about.
    fn tool_approval(
        &mut self,
        request: &Request,
        answered: Option<(&RequestAnswer, Option<&AnswerOrigin>)>,
    ) -> Option<ToolApprovalInfo> {
        let RequestPayload::Approval { options, .. } = &request.payload else {
            return None;
        };
        let (answer, origin) = answered?;
        let origin = permission_origin(origin)?;
        let picked = match answer {
            RequestAnswer::Option { option_id, .. } => {
                Some(options.iter().find(|option| option.option_id == *option_id)?)
            }
            _ if origin == PermissionAnswerOrigin::Unattended => None,
            _ => return None,
        };
        let tool_call_id = call_id(&self.items, &mut self.calls, request.item_id.as_ref()?);
        let Some(option) = picked else {
            return Some(ToolApprovalInfo::unattended(tool_call_id));
        };
        let shown = permission_option(option);
        let option_name = match (&origin, answer) {
            (
                PermissionAnswerOrigin::Extension { instance },
                RequestAnswer::Option { feedback, .. },
            ) => answered_label(&shown.name, instance, feedback.as_deref()),
            _ => shown.name,
        };
        Some(ToolApprovalInfo {
            tool_call_id,
            option_kind: shown.kind,
            option_name,
            origin: origin.kind().to_owned(),
            decided_at: Utc::now(),
        })
    }
}

/// The tool call id `item_id` goes by: the agent's own when the driver
/// says it, so that what is saved by it is found again after a reload.
fn call_id(items: &Transcript, calls: &mut HashMap<ItemId, String>, item_id: &ItemId) -> String {
    if let Some(known) = calls.get(item_id) {
        return known.clone();
    }
    let native = match items.item(item_id).map(|item| &item.body) {
        Some(ItemBody::ToolCall(call)) => native_call_id(call),
        _ => None,
    };
    let id = native.unwrap_or(item_id.as_str()).to_owned();
    calls.insert(item_id.clone(), id.clone());
    id
}

fn position<'a>(
    requests: impl IntoIterator<Item = &'a Request>,
    request_id: &RequestId,
) -> Option<usize> {
    requests
        .into_iter()
        .position(|request| request.request_id == *request_id)
}

/// The words of `id` that are new. A run of words of one voice that starts
/// another item starts a new paragraph.
fn text_events(
    told: &mut Told,
    last: &mut Option<(ItemId, Voice)>,
    id: &ItemId,
    text: &str,
    voice: Voice,
) -> Vec<AcpEvent> {
    let (parent, reasoning) = &voice;
    let mut events = Vec::new();
    let before = told.text.take();
    let new = match before.as_deref() {
        // An empty thought says that the agent thinks.
        None if text.is_empty() && !reasoning => return events,
        None => text,
        Some(before) => match text.strip_prefix(before) {
            Some("") => {
                told.text = Some(text.to_owned());
                return events;
            }
            Some(new) => new,
            None => {
                let same = before.trim() == text.trim();
                told.text = Some(text.to_owned());
                // Said differently: only the reply can be told again.
                if same || !told.reply {
                    return events;
                }
                events.extend(taken_back(before.to_owned()));
                *last = None;
                text
            }
        },
    };
    let paragraph = before.as_deref().is_none_or(str::is_empty)
        && last
            .as_ref()
            .is_some_and(|(other, spoken)| other != id && *spoken == voice);
    let new = if paragraph && !new.is_empty() {
        format!("\n\n{new}")
    } else {
        new.to_owned()
    };
    told.text = Some(text.to_owned());
    told.reply = !reasoning && parent.is_none();
    events.push(if *reasoning {
        AcpEvent::Thinking {
            text: new,
            parent_tool_use_id: parent.clone(),
            message_id: None,
        }
    } else {
        AcpEvent::ContentDelta {
            text: new,
            parent_tool_use_id: parent.clone(),
            message_id: None,
        }
    });
    if !text.is_empty() {
        *last = Some((id.clone(), voice));
    }
    events
}

/// Words of the reply that no longer stand. Without a message it is no retry
/// to show, and the clients don't get it
/// ([`crate::acp::session_state::only_in_process`]).
fn taken_back(text: String) -> Option<AcpEvent> {
    (!text.trim().is_empty()).then(|| AcpEvent::TurnRetrying {
        message: String::new(),
        error_status: None,
        attempt: None,
        max_retries: None,
        retry_delay_ms: None,
        echoed_in_reply: true,
        echoed_text: Some(text),
    })
}

/// What `view` and `output` say that `told` didn't.
fn call_events(
    told: &mut Told,
    view: CallView,
    output: Option<&str>,
    tool_call_id: String,
) -> Vec<AcpEvent> {
    let output = output.unwrap_or(&told.output).to_owned();
    let Some(before) = told.call.replace(view.clone()) else {
        told.output.clone_from(&output);
        return vec![AcpEvent::ToolCall {
            tool_call_id,
            title: view.title,
            kind: view.kind.to_owned(),
            status: view.status.to_owned(),
            content: None,
            raw_input: view.input,
            raw_output: (!output.is_empty()).then_some(output),
            locations: view.locations,
            meta: view.meta,
            images: images(&view.images),
        }];
    };
    // Its end says the whole of it: the title and the output too.
    let ends = view.is_over() && !before.is_over();
    let (raw_output, append) = if ends {
        ((!output.is_empty()).then(|| output.clone()), false)
    } else {
        new_output(&told.output, &output)
            .map_or((None, false), |(output, append)| (Some(output), append))
    };
    told.output = output;
    if before == view && raw_output.is_none() {
        return Vec::new();
    }
    let images = images(&view.images).filter(|_| view.images != before.images);
    vec![AcpEvent::ToolCallUpdate {
        tool_call_id,
        title: (ends || view.title != before.title).then_some(view.title),
        status: (view.status != before.status).then(|| view.status.to_owned()),
        content: None,
        raw_input: view.input.filter(|input| Some(input) != before.input.as_ref()),
        raw_output,
        raw_output_append: append.then_some(true),
        locations: view
            .locations
            .filter(|locations| Some(locations) != before.locations.as_ref()),
        meta: view.meta.filter(|meta| Some(meta) != before.meta.as_ref()),
        images,
    }]
}

/// What `output` adds to `told`, and whether it goes after it; `None` when
/// they are the same.
fn new_output(told: &str, output: &str) -> Option<(String, bool)> {
    match output.strip_prefix(told) {
        Some("") => None,
        Some(new) => Some((new.to_owned(), !told.is_empty())),
        None => Some((output.to_owned(), false)),
    }
}

fn images(images: &[Image]) -> Option<Vec<ToolCallImageInfo>> {
    let images: Vec<_> = images
        .iter()
        .map(|image| ToolCallImageInfo {
            data: image.data.clone().unwrap_or_default(),
            mime_type: image.mime_type.clone(),
            uri: image.uri.clone(),
        })
        .collect();
    (!images.is_empty()).then_some(images)
}

/// The tool call `item` is on ACP, when it is one: a call, an image being
/// made, a compaction. Only a compaction is told between turns too.
fn call_view(item: &Item, parent: Option<&str>, in_turn: bool) -> Option<CallView> {
    let status = match item.status {
        ItemStatus::Pending => "pending",
        ItemStatus::InProgress => "in_progress",
        ItemStatus::Completed => "completed",
        ItemStatus::Failed | ItemStatus::Cancelled | ItemStatus::Retracted => "failed",
    };
    if let Some(compaction) = compaction_of(item) {
        return Some(CallView {
            title: CONTEXT_COMPACTION_TITLE.to_owned(),
            kind: "other",
            status,
            input: None,
            locations: None,
            meta: Some(json!({ "contextCompaction": compaction })),
            images: Vec::new(),
        });
    }
    if !in_turn {
        return None;
    }
    let meta = parent.map(|parent| json!({ (PARENT_TOOL_CALL_META_KEY): parent }));
    match &item.body {
        ItemBody::ToolCall(call) => Some(CallView {
            title: title_of(call),
            kind: kind_of(call),
            status,
            input: call.input.as_ref().map(Value::to_string),
            locations: locations_of(call),
            meta,
            images: call.images.clone(),
        }),
        ItemBody::ImageGeneration { prompt, images } => Some(CallView {
            title: "Image generation".to_owned(),
            kind: "other",
            status,
            input: prompt
                .as_ref()
                .map(|prompt| json!({ "prompt": prompt }).to_string()),
            locations: None,
            meta,
            images: images.clone(),
        }),
        _ => None,
    }
}

fn output_of(item: &Item) -> Option<&str> {
    match &item.body {
        ItemBody::ToolCall(call) => call.output.as_deref(),
        _ => None,
    }
}

/// What the readers find under `contextCompaction` when `item` is the
/// compaction of the session's context.
fn compaction_of(item: &Item) -> Option<Value> {
    match &item.body {
        ItemBody::Unmodelled { frame, payload, .. } if frame == COMPACTION => Some(
            payload
                .as_ref()
                .and_then(|payload| payload.pointer("/meta/contextCompaction"))
                .cloned()
                .unwrap_or_else(|| json!({ "version": 1 })),
        ),
        _ => None,
    }
}

fn title_of(call: &ToolCall) -> String {
    // An MCP tool is recognised by its full name (`mcp__codeg-mcp__…`).
    let named = matches!(call.canonical, ToolCanonical::Codeg | ToolCanonical::Mcp);
    call.title
        .as_ref()
        .filter(|title| !named && !title.trim().is_empty())
        .unwrap_or(&call.name)
        .clone()
}

fn kind_of(call: &ToolCall) -> &'static str {
    match call.kind {
        Some(ToolKind::Read) => return "read",
        Some(ToolKind::Edit) => return "edit",
        Some(ToolKind::Delete) => return "delete",
        Some(ToolKind::Move) => return "move",
        Some(ToolKind::Search) => return "search",
        Some(ToolKind::Execute) => return "execute",
        Some(ToolKind::Think) => return "think",
        Some(ToolKind::Fetch) => return "fetch",
        Some(ToolKind::SwitchMode) => return "switch_mode",
        _ => {}
    }
    match call.canonical {
        ToolCanonical::Shell | ToolCanonical::Background | ToolCanonical::Monitor => "execute",
        ToolCanonical::Read | ToolCanonical::ImageView => "read",
        ToolCanonical::Write | ToolCanonical::Edit => "edit",
        ToolCanonical::Search | ToolCanonical::Glob => "search",
        ToolCanonical::WebFetch | ToolCanonical::WebSearch => "fetch",
        ToolCanonical::Todo | ToolCanonical::Subagent => "think",
        ToolCanonical::PlanMode => "switch_mode",
        _ => "other",
    }
}

/// The files the call names, those it changed included.
fn locations_of(call: &ToolCall) -> Option<Value> {
    let mut locations: Vec<Location> = call.locations.clone();
    for change in &call.changes {
        if !locations.iter().any(|known| known.path == change.path) {
            locations.push(Location {
                path: change.path.clone(),
                line: None,
            });
        }
    }
    (!locations.is_empty()).then(|| json!(locations))
}

fn plan_entry(entry: &TodoEntry) -> PlanEntryInfo {
    let status = match entry.status {
        TodoStatus::Pending => "pending",
        TodoStatus::InProgress => "in_progress",
        TodoStatus::Completed => "completed",
    };
    PlanEntryInfo {
        content: entry.content.clone(),
        priority: "medium".to_owned(),
        status: status.to_owned(),
    }
}

/// The whole of a background task: each change restates it.
fn task_delta(item: &Item, tool_call_id: Option<String>) -> Option<AsyncTaskDelta> {
    let ItemBody::BackgroundTask {
        task_id,
        kind,
        name,
        description,
        can_stop,
        summary,
        output_path,
        phase,
        current_agent,
        last_tool,
        ..
    } = &item.body
    else {
        return None;
    };
    let task_type = match kind {
        BackgroundTaskKind::Shell => "shell",
        BackgroundTaskKind::Monitor => "monitor",
        BackgroundTaskKind::Workflow => "workflow",
        BackgroundTaskKind::Agent => "agent",
        BackgroundTaskKind::Turn => "turn",
        _ => "task",
    };
    let state = match item.status {
        ItemStatus::Pending | ItemStatus::InProgress => "running",
        ItemStatus::Completed => "completed",
        ItemStatus::Failed => "failed",
        ItemStatus::Cancelled | ItemStatus::Retracted => "stopped",
    };
    Some(AsyncTaskDelta {
        task_id: task_id.clone(),
        spawned: true,
        name: Some(name.clone()),
        task_type: Some(task_type.to_owned()),
        description: description.clone(),
        show_in_transcript: None,
        can_stop: Some(*can_stop),
        state: Some(state.to_owned()),
        summary: summary.clone(),
        last_tool_name: last_tool.clone(),
        usage: None,
        output_file_path: output_path.clone(),
        tool_call_id,
        phase: phase.clone(),
        current_agent: current_agent.clone(),
    })
}

fn notice(severity: &str, title: String, description: Option<String>) -> AcpEvent {
    AcpEvent::SessionNotice {
        notice: SessionNotice {
            severity: severity.to_owned(),
            title,
            description,
        },
    }
}

/// What ended the turn, as an adapter's typed failure record.
fn failure_record(turn_id: &TurnId, failure: &Failure, agent: AgentType) -> SessionFailureRecord {
    let category = match failure.class {
        FailureClass::UsageLimit => "limit",
        FailureClass::Auth => "access",
        FailureClass::Transport => "connection",
        FailureClass::Context | FailureClass::Request | FailureClass::Policy => "request",
        _ => "service",
    };
    let actions = match failure.class {
        FailureClass::Auth => vec!["login".to_owned()],
        _ => Vec::new(),
    };
    let message = failure.message.trim();
    SessionFailureRecord {
        id: format!("turn:{turn_id}"),
        revision: 1,
        category: category.to_owned(),
        severity: "error".to_owned(),
        title: if message.is_empty() {
            format!("{agent} failed this turn.")
        } else {
            message.to_owned()
        },
        details: None,
        actions,
        resolved: false,
        // The readers take a turn that ends `end_turn` for a failed one by it.
        echoed_in_reply: true,
        echoed_text: None,
    }
}

/// The call `request` is about, which is `item`, as [`approval_call`] says it.
pub(super) fn asked_call(request: &Request, item: Option<&Item>) -> Value {
    let native = item.and_then(|item| match &item.body {
        ItemBody::ToolCall(call) => native_call_id(call),
        _ => None,
    });
    let named = native.or(request.item_id.as_ref().map(ItemId::as_str));
    let id = named.unwrap_or(request.request_id.as_str());
    approval_call(&request.payload, item, id.to_owned())
}

/// The call an approval is about, as an ACP permission request names it.
fn approval_call(payload: &RequestPayload, item: Option<&Item>, tool_call_id: String) -> Value {
    let RequestPayload::Approval {
        subject,
        title,
        detail,
        path,
        entries,
        ..
    } = payload
    else {
        return Value::Null;
    };
    let call = item.and_then(|item| match &item.body {
        ItemBody::ToolCall(call) => Some(call),
        _ => None,
    });
    let is_plan = *subject == ApprovalSubject::Plan;
    let mut input = call.and_then(|call| call.input.clone()).unwrap_or_else(|| {
        let mut input = serde_json::Map::new();
        if let Some(detail) = detail {
            input.insert("description".to_owned(), json!(detail));
        }
        if let Some(path) = path {
            input.insert("path".to_owned(), json!(path));
        }
        if !entries.is_empty() {
            input.insert("entries".to_owned(), json!(entries));
        }
        Value::Object(input)
    });
    if let (true, Some(plan), Some(input)) = (is_plan, detail, input.as_object_mut()) {
        input.entry("plan").or_insert_with(|| json!(plan));
    }
    let title = match call {
        Some(call) if title.trim().is_empty() => title_of(call),
        _ => title.clone(),
    };
    let kind = match call {
        Some(call) => kind_of(call),
        None if is_plan => "switch_mode",
        None => "other",
    };
    let mut shown = json!({
        "toolCallId": tool_call_id,
        "title": title,
        "tool_name": call.map(|call| call.name.as_str()),
        "kind": kind,
        "rawInput": input,
        "locations": call.and_then(|call| locations_of(call)),
    });
    if is_plan {
        // What `PlanPermission::of` knows it by.
        shown["subject"] = json!("plan");
    }
    shown
}

/// How the question `request` was settled, as its card's record keeps it: a
/// secret answer is the agent's alone.
fn question_resolution(
    request: &Request,
    answer: &RequestAnswer,
    origin: Option<&AnswerOrigin>,
) -> AnswerResolution {
    let specs = question_specs(&request.payload).unwrap_or_default();
    let outcome = redacted_outcome(&specs, &question_answer(&request.payload, answer));
    AnswerResolution {
        answer: serde_json::to_value(outcome).ok(),
        origin: question_origin(origin),
        at: Utc::now(),
    }
}

#[cfg(test)]
mod tests;
