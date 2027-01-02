//! The transcript of a connection no driver hosts.
//!
//! The clients render one thing, the transcript published on
//! `agent://event`. An ACP connection has no driver to publish it: its loop,
//! its [`SessionState`], its permission queue and its answer paths stay the
//! authority, and [`Mirror`] publishes what they say through the connection's
//! shell, as a driver would have said it. It is the inverse of
//! `driver::shell::feed`, which tells the rest of Codeg about a hosted
//! connection as [`AcpEvent`]s.
//!
//! It reads the connection's own events, from the one place that applies and
//! numbers them (`acp::emit`): [`Mirror::hear`] queues an event under the
//! session's lock, so the order is the one everybody else sees, and
//! [`Mirror::publish`] publishes what is queued once the lock is let go. It
//! decides nothing and has no agent branches.
//!
//! - **Items and session state**: [`ItemMapper`].
//! - **Turns**: `Prompting` starts one (the agent's own when the loop says
//!   so), `TurnComplete` ends it, `Disconnected` ends the session.
//! - **Requests**: a permission, a question or a plan approval is opened under
//!   its own id and settled by the event that says how it ended. The
//!   permissions that wait behind the one shown are open too, for the card to
//!   count ([`Mirror::permissions_waiting`]). An answer goes to the manager's
//!   answer paths, never through here (`commands::transcript`).
//! - **Another process** under the same connection: what the one before ran
//!   ends with it ([`Mirror::process_gone`]). A turn whose end a relay holds
//!   back stays open across that ([`Mirror::tell_failure`],
//!   [`Mirror::next_attempt`]).
//! - **History**: a connection opened for a conversation reads what is saved
//!   of it, as a host does ([`HistorySource`]), and so does one that moved to
//!   a fork. What the agent replays itself is outside a turn, where the mapper
//!   makes no items.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agent_client_protocol::schema::v1::ToolCallContent;
use chrono::{DateTime, Utc};
use codeg_protocol::acp::question::QuestionSpec;
use codeg_protocol::agent::{
    AgentEvent, AnswerOrigin, ApprovalOption, ApprovalSubject, CancelCause, DispatchOutcome,
    Failure, FailureClass, IntentAction, IntentScope, Item, ItemBody, ItemId, OptionIntent,
    QuestionReply, Request, RequestAnswer, RequestId, RequestPayload, ResolvedLaunch,
    ResponseRoute, SessionCapabilities, SessionPatch, StopReason, TurnId,
};
use serde_json::Value;
use tokio::task::JoinHandle;

use crate::acp::connection::{
    json_value_to_text, serialize_tool_call_content, synthesize_edit_input_from_diffs,
};
use crate::acp::feedback::FeedbackItem;
use crate::acp::items::ItemMapper;
use crate::acp::kept_questions::open_request;
use crate::acp::manager::session_capabilities;
use crate::acp::plan_approval::{PlanApprovalAnswer, PlanApprovalDecision};
use crate::acp::question::QuestionOutcome;
use crate::acp::session_state::{extract_tool_call_id, SessionState};
use crate::acp::types::{
    AcpEvent, AnswerResolution, ConnectionStatus, EventEnvelope, PermissionOptionInfo,
    PlanPermission, TurnCompletionOrigin, UserMessageBlock,
};
use crate::db::service::pending_question_service;
use crate::driver::broker::{AnswerRoute, Delivery};
use crate::driver::shell::{
    contract_origin, contract_permission_origin, HistoryArrival, HistoryAt, HistorySource,
    LiveSession, Publisher,
};
use crate::driver::turn::SessionEnd;
use crate::driver::{BrokerHandle, TurnEnd, TurnHandle, TurnRef};

/// The one option of a plan approval; the other two answers are declining it,
/// with notes or without.
pub(crate) const APPROVE_PLAN: &str = "approve";

/// See the module docs.
pub(crate) struct Mirror {
    publisher: Publisher,
    history: Option<Arc<dyn HistorySource>>,
    /// What the agent's process runs on now.
    launch: Mutex<ResolvedLaunch>,
    /// Applied to the session and not yet published, in order.
    heard: Mutex<VecDeque<Heard>>,
    script: Mutex<Script>,
    /// The reading of the history the connection opened with.
    reading: Mutex<Option<JoinHandle<()>>>,
}

/// An event, and what the session said of it while it was applied.
struct Heard {
    event: Arc<EventEnvelope>,
    /// The turn it may start is the agent's own.
    by_agent: bool,
    /// Set for an event that can change them.
    capabilities: Option<SessionCapabilities>,
}

struct Script {
    mapper: ItemMapper,
    capabilities: Option<SessionCapabilities>,
    /// The running turn's failure, as its error item tells it.
    failure: Option<Failure>,
    /// Something came of the running attempt's prompt: output, a call that
    /// only started, a question.
    worked: bool,
    /// Why the connection broke, for the turn it takes with it.
    lost: Option<Failure>,
    /// The permission requests opened while they waited, and still waiting.
    waiting: Vec<String>,
}

impl fmt::Debug for Mirror {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mirror").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Mirror {
    /// The mirror of one connection, whose items belong to `segment` of its
    /// conversation.
    pub(crate) fn new(
        publisher: Publisher,
        launch: ResolvedLaunch,
        segment: impl Into<String>,
        history: Option<Arc<dyn HistorySource>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            publisher,
            history,
            heard: Mutex::default(),
            script: Mutex::new(Script {
                mapper: ItemMapper::new(launch.instance.kind(), segment),
                capabilities: None,
                failure: None,
                worked: false,
                lost: None,
                waiting: Vec::new(),
            }),
            launch: Mutex::new(launch),
            reading: Mutex::default(),
        })
    }

    /// `event` was applied to `state`. Called under the session's lock:
    /// nothing is published here.
    pub(crate) fn hear(&self, event: &Arc<EventEnvelope>, state: &SessionState) {
        let negotiates = matches!(
            event.payload,
            AcpEvent::SessionStarted { .. }
                | AcpEvent::PromptCapabilities { .. }
                | AcpEvent::ForkSupported { .. }
                | AcpEvent::RewindSupported { .. }
                | AcpEvent::SelectorsReady
        );
        lock(&self.heard).push_back(Heard {
            event: Arc::clone(event),
            by_agent: state.agent_initiated_turn,
            capabilities: negotiates.then(|| session_capabilities(state)),
        });
    }

    /// Publish what was heard; everything heard before this call is out when
    /// it returns.
    pub(crate) fn publish(&self) {
        let mut script = lock(&self.script);
        loop {
            // In a statement of its own: the queue is not held while events
            // go out.
            let next = lock(&self.heard).pop_front();
            let Some(heard) = next else {
                return;
            };
            self.tell(&mut script, &heard);
        }
    }

    fn tell(&self, script: &mut Script, heard: &Heard) {
        let now = Utc::now();
        let event = &heard.event.payload;
        let fence = self.publisher.fence;
        let turns = &self.publisher.turns;
        if let Some(capabilities) = heard
            .capabilities
            .filter(|now| script.capabilities.as_ref() != Some(now))
        {
            script.capabilities = Some(capabilities);
            self.publisher.emit(AgentEvent::SessionPatch {
                patch: Box::new(SessionPatch {
                    capabilities: Some(capabilities),
                    ..SessionPatch::default()
                }),
            });
        }
        match event {
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Prompting,
            } => {
                script.failure = None;
                script.worked = false;
                if heard.by_agent {
                    turns.agent_turn_started(fence);
                } else {
                    turns.begin_prompt(&format!("acp:{}", heard.event.seq));
                }
            }
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            } => {
                // Closes what the turn left open before the turn goes.
                self.map(script, event, None, now);
                turns.session_ended(SessionEnd::Closed {
                    failure: script.lost.take(),
                });
                self.publisher.requests.end_session(CancelCause::SessionEnded);
                return;
            }
            AcpEvent::Error {
                message,
                terminal: true,
                ..
            } => script.lost = Some(Failure::new(FailureClass::Transport, message.trim())),
            _ => {}
        }
        let turn = turns.current();
        let turn_id = turn.as_ref().map(|turn| &turn.turn_id);
        self.map(script, event, turn_id, now);
        match event {
            AcpEvent::TurnComplete {
                origin,
                stop_reason,
                ..
            } => {
                let (stop_reason, failure) = turn_end(*origin, stop_reason, script.failure.take());
                if let Some(turn) = turn {
                    let end = TurnEnd {
                        turn,
                        stop_reason,
                        failure,
                    };
                    turns.turn_over(fence, end);
                }
                // They went with the turn they were opened in.
                script.waiting.clear();
            }
            AcpEvent::PermissionRequest {
                request_id,
                tool_call,
                options,
                ..
            } => {
                let waited = script.waiting.iter().position(|id| id == request_id);
                match waited {
                    // Open since it was asked.
                    Some(index) => {
                        script.waiting.remove(index);
                    }
                    None => self.ask(script, request_id, tool_call, options, turn_id, now),
                }
            }
            AcpEvent::PermissionResolved {
                request_id,
                option_id,
                origin,
            } => {
                let answer = match option_id.clone() {
                    Some(option_id) => Some(RequestAnswer::Option {
                        option_id,
                        feedback: None,
                    }),
                    // Declined, where the agent offers no option for it.
                    None if origin.is_some() => Some(RequestAnswer::Decline { feedback: None }),
                    None => None,
                };
                let origin = origin.as_ref().map(contract_permission_origin);
                self.settle(request_id, answer, origin);
            }
            AcpEvent::QuestionRequest {
                question_id,
                questions,
            } => {
                let payload = RequestPayload::Question {
                    questions: questions.clone(),
                };
                self.open(script, question_id, turn_id, None, payload);
            }
            AcpEvent::QuestionResolved {
                question_id,
                resolution,
            } => {
                let asked = self.publisher.read(|transcript| {
                    transcript
                        .open_requests()
                        .iter()
                        .find(|request| request.request_id.as_str() == question_id)
                        .map(|request| request.payload.clone())
                });
                let answer = match &asked {
                    Some(RequestPayload::Question { questions }) => {
                        given(resolution.as_ref()).map(|outcome| replies(questions, outcome))
                    }
                    _ => None,
                };
                self.settle(question_id, answer, origin_of(resolution.as_ref()));
            }
            AcpEvent::PlanApprovalRequest {
                approval_id,
                plan_markdown,
                ..
            } => {
                let payload = plan_payload(plan_markdown);
                self.open(script, approval_id, turn_id, None, payload);
            }
            AcpEvent::PlanApprovalResolved {
                approval_id,
                resolution,
            } => {
                let answer = given(resolution.as_ref()).map(plan_answer);
                self.settle(approval_id, answer, origin_of(resolution.as_ref()));
            }
            _ => {}
        }
    }

    /// Publish what `event` adds to the transcript.
    fn map(
        &self,
        script: &mut Script,
        event: &AcpEvent,
        turn: Option<&TurnId>,
        now: DateTime<Utc>,
    ) {
        for event in script.mapper.map(event, turn, now) {
            if let AgentEvent::ItemUpsert {
                item:
                    Item {
                        body: ItemBody::Error { failure },
                        ..
                    },
            } = &event
            {
                script.failure = Some(failure.clone());
            }
            if turn.is_some_and(|turn| is_work_on(turn, &event)) {
                self.note_work(script);
            }
            self.publisher.emit(event);
        }
    }

    /// Something came of the running attempt: the agent has its prompt.
    fn note_work(&self, script: &mut Script) {
        if std::mem::replace(&mut script.worked, true) {
            return;
        }
        let turns = &self.publisher.turns;
        let Some(open) = turns.status().open else {
            return;
        };
        if let Some(dispatch) = open.dispatch {
            turns.record_dispatch(&dispatch.op_id, &open.turn, DispatchOutcome::Accepted);
        }
    }

    // ── Attempts and processes ──────────────────────────────────────────

    /// The running attempt failed on `failure`, and nobody is to hear yet that
    /// its turn is over: `told` says so in the transcript only. The failure as
    /// it is shown there.
    pub(crate) fn tell_failure(&self, told: &[AcpEvent], mut failure: Failure) -> Failure {
        self.publish();
        let mut script = lock(&self.script);
        let turn = self.publisher.turns.current();
        let turn_id = turn.as_ref().map(|turn| &turn.turn_id);
        let now = Utc::now();
        for event in told {
            for mut event in script.mapper.map(event, turn_id, now) {
                if let AgentEvent::ItemUpsert { item } = &mut event {
                    if let ItemBody::Error { failure: shown } = &mut item.body {
                        // In the agent's words, with what Codeg knows of it.
                        failure.message = std::mem::take(&mut shown.message);
                        *shown = failure.clone();
                    }
                }
                self.publisher.emit(event);
            }
        }
        script.failure = None;
        failure
    }

    /// The turn goes on with `attempt`, and with the message `said` when that
    /// is another one than the attempt before it had.
    pub(crate) fn next_attempt(
        &self,
        attempt: &TurnRef,
        said: Option<(&str, &[UserMessageBlock])>,
    ) {
        self.publish();
        let mut script = lock(&self.script);
        script.failure = None;
        script.worked = false;
        script.mapper.next_attempt(&attempt.turn_id, attempt.attempt);
        if let Some((message_id, blocks)) = said {
            let turn_id = Some(&attempt.turn_id);
            for event in script.mapper.message(message_id, blocks, turn_id, Utc::now()) {
                self.publisher.emit(event);
            }
        }
    }

    /// `text`, a message of `acp::collab`'s, went into the running turn as
    /// `delivery_id`. No event tells of it: it is no note of the user's.
    pub(crate) fn delivered(&self, delivery_id: &str, text: String) {
        self.publish();
        let mut script = lock(&self.script);
        let turn = self.publisher.turns.current();
        let now = Utc::now();
        let item = FeedbackItem::new_native(delivery_id.to_owned(), text, now, None, true);
        let said = AcpEvent::FeedbackSubmitted { item };
        self.map(&mut script, &said, turn.as_ref().map(|turn| &turn.turn_id), now);
    }

    /// Whether anything came of the running, or last, attempt's prompt.
    pub(crate) fn worked(&self) -> bool {
        self.publish();
        lock(&self.script).worked
    }

    /// The agent's process is gone, and the connection stays for another.
    pub(crate) fn process_gone(&self) {
        self.publish();
        let mut script = lock(&self.script);
        for event in script.mapper.leave_process() {
            self.publisher.emit(event);
        }
        // The next one's are told whatever they are.
        script.capabilities = None;
    }

    /// Another process starts under `launch`, whose items belong to `segment`.
    pub(crate) fn process_starts(&self, launch: &ResolvedLaunch, segment: &str) {
        self.publish();
        *lock(&self.launch) = launch.clone();
        lock(&self.script).mapper.set_segment(segment);
    }

    /// Its session is open: what it offers is known.
    pub(crate) fn process_ready(&self) {
        self.publish();
        let mut script = lock(&self.script);
        for event in script.mapper.settle_process() {
            self.publisher.emit(event);
        }
    }

    // ── Requests ────────────────────────────────────────────────────────

    /// The permission requests that wait behind the one shown, each as its id,
    /// its tool call and its options: told after every change of the queue,
    /// once the events of that change are out, and under the queue's lock.
    pub(crate) fn permissions_waiting<'a>(
        &self,
        waiting: impl Iterator<Item = (&'a str, &'a Value, &'a [PermissionOptionInfo])>,
    ) {
        // What was heard so far comes first.
        self.publish();
        let mut script = lock(&self.script);
        let now = Utc::now();
        let turn = self.publisher.turns.current();
        let turn_id = turn.as_ref().map(|turn| &turn.turn_id);
        let before = std::mem::take(&mut script.waiting);
        let mut still = Vec::new();
        for (id, tool_call, options) in waiting {
            if !before.iter().any(|known| known == id) {
                self.ask(&mut script, id, tool_call, options, turn_id, now);
            }
            still.push(id.to_owned());
        }
        for gone in before.iter().filter(|id| !still.contains(id)) {
            // Nothing happens to one that was answered.
            self.settle(gone, None, None);
        }
        script.waiting = still;
    }

    /// Open the permission request `id`.
    fn ask(
        &self,
        script: &mut Script,
        id: &str,
        tool_call: &Value,
        options: &[PermissionOptionInfo],
        turn: Option<&TurnId>,
        now: DateTime<Utc>,
    ) {
        let (item_id, payload) = self.approval(script, tool_call, options, turn, now);
        self.open(script, id, turn, item_id, payload);
    }

    fn open(
        &self,
        script: &mut Script,
        id: &str,
        turn_id: Option<&TurnId>,
        item_id: Option<ItemId>,
        payload: RequestPayload,
    ) {
        self.note_work(script);
        if let (true, RequestPayload::Question { questions }) =
            (pending_question_service::is_kept(id), &payload)
        {
            let request = open_request(id, questions.clone());
            self.publisher.requests.open(self.publisher.fence, request);
            return;
        }
        let request = Request {
            request_id: RequestId::new(id),
            turn_id: turn_id.cloned(),
            item_id,
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload,
        };
        self.publisher.requests.open(self.publisher.fence, request);
    }

    /// The request `id` is over: with `answer`, which the agent has, or
    /// without one.
    fn settle(&self, id: &str, answer: Option<RequestAnswer>, origin: Option<AnswerOrigin>) {
        let requests = &self.publisher.requests;
        let fence = self.publisher.fence;
        let id = RequestId::new(id);
        if let Some(answer) = answer {
            let origin = origin.unwrap_or(AnswerOrigin::Other);
            if let Ok(answered) = requests.answer(fence, &id, answer, origin) {
                if let AnswerRoute::Driver { claim, .. } = answered.route {
                    requests.settle_delivery(claim, Delivery::Delivered);
                }
                return;
            }
        }
        // Nothing happens to one that is settled already.
        requests.withdraw(fence, &id, CancelCause::AgentWithdrew);
    }

    /// The card of a permission request, on its tool call where there is one.
    fn approval(
        &self,
        script: &mut Script,
        tool_call: &Value,
        options: &[PermissionOptionInfo],
        turn: Option<&TurnId>,
        now: DateTime<Utc>,
    ) -> (Option<ItemId>, RequestPayload) {
        let call = AskedCall::read(tool_call);
        // A plan is read on the card. The answer is one of the agent's
        // options, which take no notes, so it isn't the plan card.
        let plan = PlanPermission::of(tool_call, options)
            .and_then(|_| call.input?.get("plan")?.as_str())
            .map(str::to_owned);
        let item_id = match plan {
            Some(_) => None,
            None => self.shown_call(script, &call, turn, now),
        };
        let body = match (plan, &item_id) {
            (Some(plan), _) => Some(plan),
            (None, Some(_)) => None,
            (None, None) => call.text(),
        };
        let detail: Vec<String> = [call.reason().map(str::to_owned), body]
            .into_iter()
            .flatten()
            .collect();
        let payload = RequestPayload::Approval {
            subject: ApprovalSubject::Tool,
            title: call.title().unwrap_or_default().to_owned(),
            detail: (!detail.is_empty()).then(|| detail.join("\n\n")),
            path: None,
            entries: Vec::new(),
            options: options.iter().map(approval_option).collect(),
        };
        (item_id, payload)
    }

    /// The item of the call a permission is asked for. What the request says
    /// of it is shown where the agent hasn't said it itself (some ask before
    /// they report the call, or report it without its input).
    fn shown_call(
        &self,
        script: &mut Script,
        call: &AskedCall<'_>,
        turn: Option<&TurnId>,
        now: DateTime<Utc>,
    ) -> Option<ItemId> {
        let native = extract_tool_call_id(call.call);
        if native.is_empty() {
            return None;
        }
        let shows_input = |script: &Script| {
            let item_id = script.mapper.tool_call_item_id(&native);
            let shown = self.publisher.read(|transcript| {
                let item = transcript.item(&item_id)?;
                Some(match &item.body {
                    ItemBody::ToolCall(call) => {
                        call.input.is_some() || call.input_streaming.is_some()
                    }
                    _ => true,
                })
            });
            (item_id, shown)
        };
        let said = match shows_input(script).1 {
            Some(true) => None,
            Some(false) => call.input_text().map(|raw_input| AcpEvent::ToolCallUpdate {
                tool_call_id: native.clone(),
                title: None,
                status: None,
                content: None,
                raw_input: Some(raw_input),
                raw_output: None,
                raw_output_append: None,
                locations: None,
                meta: None,
                images: None,
            }),
            None => Some(call.opening(&native)),
        };
        if let Some(said) = said {
            self.map(script, &said, turn, now);
        }
        let (item_id, shown) = shows_input(script);
        shown.map(|_| item_id)
    }

    // ── History ─────────────────────────────────────────────────────────

    /// Read, off the launch path, what is saved of the conversation the
    /// connection opens for. Then it `arrives`.
    pub(crate) fn read_history(self: &Arc<Self>, at: HistoryAt, arrives: HistoryArrival) {
        if self.history.is_none() {
            arrives.arrived();
            return;
        }
        let mirror = Arc::clone(self);
        let since = self.publisher.read(|transcript| transcript.seq());
        *lock(&self.reading) = Some(tokio::spawn(async move {
            mirror.seed(at, since).await;
            arrives.arrived();
        }));
    }

    /// Wait until [`Self::read_history`] is through: the first turn comes
    /// after the history.
    pub(crate) async fn history_read(&self) {
        let reading = lock(&self.reading).take();
        if let Some(reading) = reading {
            let _ = reading.await;
        }
    }

    /// The connection moved to the fork `session_id`, whose items have ids of
    /// their own.
    pub(crate) async fn reseed(&self, conversation_id: Option<i32>, session_id: String) {
        let since = self.publisher.read(|transcript| transcript.seq());
        let at = HistoryAt {
            conversation_id,
            session: Some(self.live_session(session_id)),
        };
        self.seed(at, since).await;
    }

    pub(crate) fn live_session(&self, session_id: String) -> LiveSession {
        LiveSession {
            session_id,
            launch: lock(&self.launch).clone(),
        }
    }

    /// Put the history at `at` in place of what was published up to `since`.
    /// One that can't be read, or has nothing, leaves the transcript alone.
    async fn seed(&self, at: HistoryAt, since: u64) {
        let Some(history) = &self.history else {
            return;
        };
        match history.read(at).await {
            Ok(history) if history.is_empty() => {}
            Ok(history) => self.publisher.seed(history, since),
            Err(error) => tracing::warn!(target: "codeg_lib::acp::mirror",
                "the conversation's history can't be read, its transcript goes without it: \
                 {error} ({})",
                error.detail.as_deref().unwrap_or("no detail")
            ),
        }
    }

    #[cfg(test)]
    pub(crate) fn read<R>(
        &self,
        read: impl FnOnce(&crate::acp::session_state::Transcript) -> R,
    ) -> R {
        self.publisher.read(read)
    }

    /// The transcript was cut back to before `item_id`.
    pub(crate) fn truncate(&self, item_id: ItemId) {
        self.publisher.emit(AgentEvent::ThreadTruncate { item_id });
    }
}

/// Whether `event` shows that the agent works on `turn`.
fn is_work_on(turn: &TurnId, event: &AgentEvent) -> bool {
    match event {
        AgentEvent::ItemUpsert { item } => {
            item.turn_id.as_ref() == Some(turn) && is_work(&item.body)
        }
        _ => false,
    }
}

/// Whether an item of `body` is an agent's work on a turn, not what a person
/// or Codeg said in it.
pub(crate) fn is_work(body: &ItemBody) -> bool {
    matches!(
        body,
        ItemBody::AssistantText { .. }
            | ItemBody::Reasoning { .. }
            | ItemBody::ToolCall(_)
            | ItemBody::Plan { .. }
            | ItemBody::Todo { .. }
            | ItemBody::ImageGeneration { .. }
            | ItemBody::Subagent { .. }
            | ItemBody::BackgroundTask { .. }
    )
}

/// How the contract says a turn ended with `stop_reason`. An agent that
/// reports a failure on its own ends the turn `end_turn` all the same.
fn turn_end(
    origin: TurnCompletionOrigin,
    stop_reason: &str,
    failure: Option<Failure>,
) -> (StopReason, Option<Failure>) {
    if origin == TurnCompletionOrigin::AgentInitiatedSuperseded {
        return (StopReason::Superseded, None);
    }
    let stop_reason = match stop_reason {
        "cancelled" => return (StopReason::Cancelled, None),
        "max_tokens" => StopReason::MaxTokens,
        "max_turn_requests" => StopReason::MaxTurnRequests,
        "refusal" => StopReason::Refusal,
        "end_turn" if failure.is_none() => StopReason::EndTurn,
        _ => StopReason::Error,
    };
    (stop_reason, failure)
}

/// The answer `resolution` records; `None` when there was none.
fn given<T: serde::de::DeserializeOwned>(resolution: Option<&AnswerResolution>) -> Option<T> {
    serde_json::from_value(resolution?.answer.clone()?).ok()
}

fn origin_of(resolution: Option<&AnswerResolution>) -> Option<AnswerOrigin> {
    resolution?.origin.as_ref().map(contract_origin)
}

/// `outcome` as the answers to `questions`: the record names a question by
/// its words, in the order they were asked, and leaves out one that wasn't
/// answered.
pub(crate) fn replies(questions: &[QuestionSpec], outcome: QuestionOutcome) -> RequestAnswer {
    if outcome.declined {
        return RequestAnswer::Decline { feedback: None };
    }
    let mut asked = questions.iter();
    let answers = outcome
        .answers
        .into_iter()
        .filter_map(|item| {
            let question = asked.find(|question| {
                question.question == item.question && question.header == item.header
            })?;
            Some(QuestionReply {
                question_id: question.id.clone(),
                labels: item.selected,
            })
        })
        .collect();
    RequestAnswer::Answers { answers }
}

fn plan_payload(plan_markdown: &str) -> RequestPayload {
    RequestPayload::Approval {
        subject: ApprovalSubject::Plan,
        title: String::new(),
        detail: Some(plan_markdown.to_owned()),
        path: None,
        entries: Vec::new(),
        options: vec![ApprovalOption {
            option_id: APPROVE_PLAN.to_owned(),
            // The agent has no words for it; the card has its own.
            label: String::new(),
            description: None,
            intent: Some(OptionIntent {
                action: IntentAction::Allow,
                scope: IntentScope::Once,
            }),
            target_mode: None,
            subject: None,
        }],
    }
}

fn plan_answer(answer: PlanApprovalAnswer) -> RequestAnswer {
    match answer.decision {
        PlanApprovalDecision::Approve => RequestAnswer::Option {
            option_id: APPROVE_PLAN.to_owned(),
            feedback: None,
        },
        PlanApprovalDecision::RequestChanges => RequestAnswer::Decline {
            feedback: Some(answer.feedback.unwrap_or_default()),
        },
        PlanApprovalDecision::Abandon => RequestAnswer::Decline { feedback: None },
    }
}

/// [`plan_answer`] the other way: what `answer` is to the agent. `None` for
/// one that doesn't fit a plan approval.
pub(crate) fn plan_decision(answer: &RequestAnswer) -> Option<PlanApprovalAnswer> {
    let (decision, feedback) = match answer {
        RequestAnswer::Option { option_id, .. } if option_id == APPROVE_PLAN => {
            (PlanApprovalDecision::Approve, None)
        }
        RequestAnswer::Decline {
            feedback: Some(feedback),
        } => (PlanApprovalDecision::RequestChanges, Some(feedback.clone())),
        RequestAnswer::Decline { feedback: None } => (PlanApprovalDecision::Abandon, None),
        _ => return None,
    };
    Some(PlanApprovalAnswer { decision, feedback })
}

/// The agent's option, with what picking it grants
/// (`_meta.permission.changes`) and the mode a plan goes on in.
fn approval_option(option: &PermissionOptionInfo) -> ApprovalOption {
    let meta = option.meta.as_ref();
    let permission = meta.and_then(|meta| meta.get("permission"));
    let changes: Vec<&str> = permission
        .and_then(|permission| permission.get("changes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|change| text_at(change, &["description"]))
        .collect();
    let description = if changes.is_empty() {
        permission
            .and_then(|permission| text_at(permission, &["description"]))
            .map(str::to_owned)
    } else {
        Some(changes.join("\n"))
    };
    let intent = |action, scope| Some(OptionIntent { action, scope });
    ApprovalOption {
        option_id: option.option_id.clone(),
        label: option.name.clone(),
        description,
        intent: match option.kind.as_str() {
            "allow_once" => intent(IntentAction::Allow, IntentScope::Once),
            "allow_always" => intent(IntentAction::Allow, IntentScope::Always),
            "reject_once" => intent(IntentAction::Reject, IntentScope::Once),
            "reject_always" => intent(IntentAction::Reject, IntentScope::Always),
            _ => None,
        },
        target_mode: meta
            .and_then(|meta| text_at(meta, &["targetMode"]))
            .map(str::to_owned),
        subject: None,
    }
}

/// The text at `path`, when there is any.
fn text_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter()
        .try_fold(value, |value, key| value.get(key))?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// The tool call a permission request carries: ACP's `ToolCallUpdate` as it
/// came, with the request's own `_meta.permission` on it.
struct AskedCall<'a> {
    call: &'a Value,
    input: Option<&'a Value>,
    content: Vec<ToolCallContent>,
}

impl<'a> AskedCall<'a> {
    fn read(call: &'a Value) -> Self {
        let content = call
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|block| serde_json::from_value(block.clone()).ok())
            .collect();
        Self {
            call,
            input: call.get("rawInput").filter(|input| !input.is_null()),
            content,
        }
    }

    /// What it is to do, in words. A heading that only repeats the command
    /// gives way to the input's own description of it.
    fn title(&self) -> Option<&'a str> {
        let said = [
            text_at(self.call, &["_meta", "claudeCode", "title"]),
            text_at(self.call, &["_meta", "permission", "title"]),
            text_at(self.call, &["title"]),
        ]
        .into_iter()
        .flatten()
        .next();
        let of_input = |key| self.input.and_then(|input| text_at(input, &[key]));
        if said.is_none() || said == of_input("command") {
            of_input("description").or(said)
        } else {
            said
        }
    }

    /// Why it needs an approval, or the agent's own line on it.
    fn reason(&self) -> Option<&'a str> {
        text_at(self.call, &["_meta", "permission", "description"])
            .or_else(|| text_at(self.call, &["_meta", "prompt"]))
    }

    fn input_text(&self) -> Option<String> {
        json_value_to_text(&self.input.cloned())
            .or_else(|| synthesize_edit_input_from_diffs(&self.content))
    }

    /// The whole call as text, for a card without its item.
    fn text(&self) -> Option<String> {
        let input = self
            .input
            .and_then(|input| match text_at(input, &["command"]) {
                Some(command) => Some(format!("```sh\n{command}\n```")),
                None => serde_json::to_string_pretty(input)
                    .ok()
                    .map(|json| format!("```json\n{json}\n```")),
            });
        input.or_else(|| serialize_tool_call_content(&self.content, true))
    }

    /// The call's first frame, when the request is the first word of it.
    fn opening(&self, native: &str) -> AcpEvent {
        // Diffs become the input when there is no other.
        let raw_input = self.input_text();
        let include_diffs = self.input.is_some();
        AcpEvent::ToolCall {
            tool_call_id: native.to_owned(),
            title: text_at(self.call, &["title"]).unwrap_or_default().to_owned(),
            kind: text_at(self.call, &["kind"]).unwrap_or("other").to_owned(),
            status: "pending".to_owned(),
            content: serialize_tool_call_content(&self.content, include_diffs),
            raw_input,
            raw_output: None,
            locations: self.call.get("locations").cloned(),
            meta: self.call.get("_meta").cloned(),
            images: None,
        }
    }
}

#[cfg(test)]
mod tests;
