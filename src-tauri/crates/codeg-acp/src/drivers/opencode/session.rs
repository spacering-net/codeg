//! opencode driver: `session`. What is known of the connection's session, and
//! the actor that learns it.
//!
//! [`run_actor`] takes what the server says in order. For an event it changes
//! the [`State`] under its lock: the turn first, then the items, then what is
//! the session's own. What came of that ([`Effect`]) is delivered once the lock
//! is released, a turn's end last. The driver's calls change the state the same
//! way ([`Shared::update`]), so what is delivered has one order.
//!
//! A call never takes the answer of OpenCode for what it leads to: it waits for
//! the state to say so ([`Shared::wait_until`]), which it is woken for after
//! every change.
//!
//! What the events leave open is asked for:
//!
//! - An execution whose end isn't seen, and a prompt that no execution takes up,
//!   are over when the session turns out to be idle ([`Shared::settle_idle`]).
//!   But the events may be late: of a prompt the inbox and the messages say
//!   whether the agent got it, and of an execution how it ended.
//! - After a break in the stream, what was missed of the turns is read from the
//!   messages they left, one execution after the other
//!   ([`Shared::caught_up`]). The events that follow may tell some of it again:
//!   a message is counted once, by its id, and so is an execution's end, which
//!   is a message, too.
//! - The folder says that its models, modes or commands changed, not how: they
//!   are read again, once for several changes in a row.
//! - No event has what a running command writes: it is read now and then, as
//!   long as one runs ([`Shared::read_output`]).
//! - Where the calls of a sub-agent from before belong, its messages say
//!   ([`Shared::read_sub_agents`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::Utc;
use codeg_history::item_ids::opencode::{history_id, HistoryRef};
use codeg_protocol::agent::{
    AgentEvent, ContextUsage, CredentialBinding, Failure, FailureClass, Item, ItemBody, ItemId,
    ItemStatus, NoticeSeverity, RetryStatus, SessionPatch, StopReason, TurnId, UserMessageSource,
};
use serde::de::DeserializeOwned;
use serde_json::Map;
use tokio::sync::{mpsc, watch, Notify};

use super::client::{ApiResult, OpenCodeApi};
use super::commands;
use super::events::{Inbound, Standing};
use super::goal::{self, GoalCards};
use super::items::{Claim, Out, Projector};
use super::limits::{classify, FailureCx};
use super::options::{options, Catalog, Selection};
use super::rewind;
use super::server::{ExitReport, ServerHandle};
use super::turn::{self, Op, OpKind, Turns};
use super::types::{
    row_id_of, CommandInfo, Event, EventBody, ExecutionInterrupted, FinishReason, GoalState,
    InboxInfo, InboxItem, InboxKind, InterruptReason, LocationRef, MessageQuery, Millis, ModelRef,
    Revert, RevertStaged, SessionError, SessionInfo, SessionMessage, SkillInfo, TokenUsage,
};
use crate::driver::{DriverContext, Fence};
use crate::drivers::unknown::Unknowns;

/// How long an event may take to follow what OpenCode answered.
pub const EVENT_WAIT: Duration = Duration::from_secs(2);
/// How long a stopped execution may take to end before OpenCode is asked
/// whether it still runs.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// How long an execution may take to pick up what waits in the inbox.
const START_WAIT: Duration = Duration::from_secs(1);
/// The folder says several things in a row when its configuration changes.
const RELOAD_WAIT: Duration = Duration::from_millis(200);
/// How often what a running command wrote is read.
const OUTPUT_WAIT: Duration = Duration::from_secs(1);

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What comes of a change, delivered in order.
#[derive(Debug)]
pub enum Effect {
    Event(AgentEvent),
    Out(Out),
    Turn(turn::Effect),
    /// Whether the goal runs, when that changed.
    GoalRuns(bool),
    /// A turn on this model went well: the limits it covers are over.
    LimitsOver(ModelRef),
    /// The session works in this folder now.
    Follow(LocationRef),
    /// Ask OpenCode, beside the actor.
    Task(Task),
}

/// What the events leave open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    /// Whether the goal still runs.
    ReadGoal,
    /// What the folder offers now.
    Reload,
    /// What the session is like now, after events were missed.
    Refresh,
    /// The messages, after some went.
    Reread,
    /// Whether the session is idle, though it isn't what it seems, and whether
    /// what the user stopped is out of the inbox.
    LookAgain,
    /// What the commands that run write.
    ReadOutput,
    /// The messages of sub-agents whose calls have no places yet.
    ReadSubAgents,
}

pub fn events(events: impl IntoIterator<Item = AgentEvent>) -> impl Iterator<Item = Effect> {
    events.into_iter().map(Effect::Event)
}

pub fn outs(outs: Vec<Out>) -> impl Iterator<Item = Effect> {
    outs.into_iter().map(Effect::Out)
}

pub fn turn_effects(effects: Vec<turn::Effect>) -> impl Iterator<Item = Effect> {
    effects.into_iter().map(Effect::Turn)
}

pub fn patch(patch: SessionPatch) -> Effect {
    Effect::Event(AgentEvent::SessionPatch {
        patch: Box::new(patch),
    })
}

/// The latest request to the model.
#[derive(Debug, Clone, Default, PartialEq)]
struct Step {
    model: Option<ModelRef>,
    finish: Option<FinishReason>,
    /// What it took up of the context.
    used: Option<u64>,
}

/// What of the folder changed and wasn't read yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Stale {
    /// Models and modes.
    catalog: bool,
    /// Commands and skills.
    menu: bool,
}

/// What is known of the session.
pub struct State {
    /// Its id.
    pub session: String,
    /// The folder it works in.
    pub at: LocationRef,
    pub projector: Projector,
    pub turns: Turns,
    pub goal: GoalCards,
    /// Counts what was told of the goal: an answer asked for before is older.
    goal_news: u64,
    pub catalog: Catalog,
    pub selection: Selection,
    pub commands: Vec<CommandInfo>,
    pub skills: Vec<SkillInfo>,
    pub title: Option<String>,
    /// What waits in the inbox, by the id of the message it becomes.
    pub inbox: HashMap<String, InboxItem>,
    /// Why the execution failed that left these prompts in the inbox.
    left: HashMap<String, Failure>,
    /// The messages that were taken back and may be in the inbox all the same,
    /// where the next execution would take them up.
    unwanted: Vec<String>,
    /// The session's messages, by their ids.
    seen: HashSet<String>,
    /// When the latest execution ended that messages told of. One that started
    /// before is over.
    over_at: Option<Millis>,
    /// The place of the latest event seen.
    pub seq: u64,
    /// How many executions were seen to start.
    runs: u64,
    step: Step,
    retrying: bool,
    /// A rewind that is staged, Codeg's or another client's.
    revert: Option<Revert>,
    /// A rewind of Codeg's that nobody knows the outcome of: the message it
    /// goes back to before.
    pub rewinding: Option<String>,
    /// The first message of those that went last.
    cut: Option<String>,
    /// No session of OpenCode's: one text of a model.
    pub one_shot: bool,
    /// Codeg made it, and nobody has said anything to it yet.
    pub fresh: bool,
    /// The MCP servers may be gone from the folder.
    pub unmounted: bool,
    stale: Stale,
    reloading: bool,
    /// What the commands that run write is being read.
    reading_output: bool,
    /// The messages of sub-agents are being read.
    reading_sub_agents: bool,
    /// Codeg closes the connection: an exit now is no crash.
    pub closing: bool,
    /// Everything was settled: nothing follows.
    gone: bool,
}

/// Which session a [`State`] is about.
pub struct Subject {
    pub session: String,
    pub at: LocationRef,
    pub projector: Projector,
    pub catalog: Catalog,
    pub selection: Selection,
}

impl State {
    pub fn new(subject: Subject) -> Self {
        let Subject {
            session,
            at,
            projector,
            catalog,
            selection,
        } = subject;
        Self {
            goal: GoalCards::new(&projector.cx().segment, &session),
            session,
            at,
            projector,
            turns: Turns::default(),
            goal_news: 0,
            catalog,
            selection,
            commands: Vec::new(),
            skills: Vec::new(),
            title: None,
            inbox: HashMap::new(),
            left: HashMap::new(),
            unwanted: Vec::new(),
            seen: HashSet::new(),
            over_at: None,
            seq: 0,
            runs: 0,
            step: Step::default(),
            retrying: false,
            revert: None,
            rewinding: None,
            cut: None,
            one_shot: false,
            fresh: false,
            unmounted: false,
            stale: Stale::default(),
            reloading: false,
            reading_output: false,
            reading_sub_agents: false,
            closing: false,
            gone: false,
        }
    }

    /// The turn what comes now belongs to.
    fn turn_id(&self) -> Option<TurnId> {
        self.turns.current().map(|turn| turn.turn_id.clone())
    }

    /// `next` takes this session's place, on the same server and with what its
    /// folder offers.
    pub fn replace(&mut self, mut next: State) -> Vec<Effect> {
        self.projector.set_turn(None);
        let effects = outs(self.projector.settle(ItemStatus::Cancelled)).collect();
        next.commands = std::mem::take(&mut self.commands);
        next.skills = std::mem::take(&mut self.skills);
        next.unmounted = self.unmounted;
        next.stale = self.stale;
        next.reloading = self.reloading;
        next.reading_output = self.reading_output;
        next.reading_sub_agents = self.reading_sub_agents;
        next.closing = self.closing;
        next.gone = self.gone;
        *self = next;
        effects
    }

    // -- events

    /// What `event` changes, and what there is to deliver for it.
    fn event(&mut self, event: &Event) -> Vec<Effect> {
        let own = event.is_of(&self.session);
        let mut effects = Vec::new();
        if own {
            let durable = event.durable.as_ref();
            if let Some(durable) = durable.filter(|durable| durable.aggregate_id == self.session) {
                self.seq = self.seq.max(durable.seq);
            }
            match &event.body {
                EventBody::InboxEnqueued(news) => self.enqueued(&news.inbox_id, &news.item),
                EventBody::InboxDelivered(item) if !self.seen.contains(&item.inbox_id) => {
                    effects.extend(turn_effects(self.turns.delivered(&item.inbox_id)));
                }
                _ => {}
            }
        }
        let turn = self.turn_id();
        self.projector.set_turn(turn.clone());
        effects.extend(outs(self.projector.apply(event)));
        if own {
            self.own(event, turn.as_ref(), &mut effects);
            effects.extend(self.command_output());
        } else {
            self.folder(event, &mut effects);
        }
        effects.extend(self.sub_agents());
        effects
    }

    /// A command runs, and nobody reads what it writes yet.
    fn command_output(&mut self) -> Option<Effect> {
        if self.reading_output || self.projector.running_shells().is_empty() {
            return None;
        }
        self.reading_output = true;
        Some(Effect::Task(Task::ReadOutput))
    }

    /// The messages of a sub-agent are needed, and nobody reads them yet.
    fn sub_agents(&mut self) -> Option<Effect> {
        if self.reading_sub_agents || self.projector.unread_sub_agents().is_empty() {
            return None;
        }
        self.reading_sub_agents = true;
        Some(Effect::Task(Task::ReadSubAgents))
    }

    /// The execution that started at `at` is news.
    fn starts(&self, at: Option<Millis>) -> bool {
        !matches!((at, self.over_at), (Some(at), Some(over_at)) if at < over_at)
    }

    /// The session's execution started.
    fn started(&mut self) {
        if !self.turns.is_running() {
            self.runs += 1;
            self.step.finish = None;
        }
        self.turns.started();
    }

    /// `item` is in the inbox. What nobody sent may be what a command sent.
    fn enqueued(&mut self, id: &str, item: &InboxItem) {
        let is_users = item.kind == InboxKind::User;
        let is_unwanted = self.unwanted.iter().any(|unwanted| unwanted == id);
        let by_command = !is_unwanted && (is_users || goal::is_notice(&item.payload));
        self.inbox.insert(id.to_owned(), item.clone());
        if let Some(op) = self.turns.enqueued(id, by_command) {
            if is_users {
                self.projector.claim(id, claim_of(op));
            }
        }
    }

    /// The message `row` was sent to the session. What nobody sent may be what a
    /// command sent.
    fn written(&mut self, row: &SessionMessage) {
        let is_notice = row.data.as_object().is_some_and(goal::is_notice);
        if let Some(op) = self.turns.enqueued(&row.id, row.is_user() || is_notice) {
            if row.is_user() {
                self.projector.claim(&row.id, claim_of(op));
            }
        }
    }

    /// What was sent to the session, of which the events are late: its inbox and
    /// its messages have it.
    pub fn sent(&mut self, inbox: &[InboxInfo], rows: &[SessionMessage]) {
        for row in rows {
            if !self.seen.contains(&row.id) {
                self.written(row);
            }
        }
        for waiting in inbox {
            if !self.inbox.contains_key(&waiting.id) {
                self.enqueued(&waiting.id, &waiting.item);
            }
        }
    }

    /// The messages the user stopped that may be in the inbox.
    fn to_take_out(&self) -> Vec<String> {
        let mut ids = self.turns.stopped();
        ids.extend(self.unwanted.iter().cloned());
        ids
    }

    /// Whether there is nothing to [look again](Task::LookAgain) for.
    fn is_settled(&self) -> bool {
        let turns = &self.turns;
        let is_open = turns.is_running() || turns.is_stopping() || !turns.left().is_empty();
        self.gone || (!is_open && self.unwanted.is_empty())
    }

    /// What `event` says about the session itself, in the turn `turn`.
    fn own(&mut self, event: &Event, turn: Option<&TurnId>, effects: &mut Vec<Effect>) {
        let writes = match &event.body {
            EventBody::InboxDelivered(item) => Some(item.inbox_id.clone()),
            EventBody::ExecutionSucceeded
            | EventBody::ExecutionFailed(_)
            | EventBody::ExecutionInterrupted(_) => Some(row_id_of(&event.id)),
            _ => None,
        };
        if writes.is_some_and(|row| !self.seen.insert(row)) {
            return;
        }
        match &event.body {
            EventBody::InboxDelivered(item) => {
                self.fresh = false;
                self.cut = None;
                self.left.remove(&item.inbox_id);
                self.unwanted.retain(|id| *id != item.inbox_id);
                if let Some(item) = self.inbox.remove(&item.inbox_id) {
                    let is_users = item.kind == InboxKind::User;
                    effects.extend(events(self.goal.message(is_users, &item.payload, turn)));
                }
            }
            EventBody::InboxCancelled(item) => effects.extend(self.withdrawn(&item.inbox_id)),
            EventBody::ExecutionSucceeded => {
                if self.step.finish.is_some() {
                    effects.extend(self.step.model.clone().map(Effect::LimitsOver));
                }
                effects.extend(self.ended(self.finished(), None));
            }
            EventBody::ExecutionFailed(failed) => {
                let failure = self.failure(&failed.error);
                effects.extend(self.ended(StopReason::Error, Some(failure)));
            }
            EventBody::ExecutionInterrupted(interrupted) => match interrupted.reason {
                // Not the user's doing, and there is no row of it.
                InterruptReason::Shutdown => {
                    let failure = transport_failure("OpenCode's server is shutting down");
                    effects.extend(self.ended(StopReason::Error, Some(failure)));
                }
                _ => effects.extend(self.ended(StopReason::Cancelled, None)),
            },
            EventBody::StepStarted(step) => {
                self.seen.insert(step.message_id.clone());
                self.step.model = Some(step.model.clone());
                self.step.finish = None;
                effects.extend(self.retry(None));
            }
            EventBody::StepEnded(step) => {
                self.step.finish = Some(step.finish);
                self.step.used = Some(step.tokens.total()).filter(|used| *used > 0);
                effects.extend(self.context());
            }
            EventBody::StepFailed(step) => {
                self.step.finish = step.finish;
            }
            EventBody::RetryScheduled(retry) => {
                let message = retry.error.message.trim();
                effects.extend(self.retry(Some(RetryStatus {
                    attempt: Some(retry.attempt),
                    max_attempts: None,
                    next_at: retry.at.at(),
                    message: Some(message.to_owned()).filter(|message| !message.is_empty()),
                    limit: None,
                })));
            }
            EventBody::CompactionStarted(started) => {
                let row = started.input_id.clone();
                self.seen.insert(row.unwrap_or_else(|| row_id_of(&event.id)));
            }
            EventBody::CompactionEnded(_) => self.step.used = None,
            EventBody::SessionShellStarted(_) => {
                // The user's own command, like a message of theirs.
                if self.seen.insert(row_id_of(&event.id)) {
                    self.goal.message(true, &Map::new(), turn);
                }
            }
            EventBody::AgentSelected(news) => {
                let agent = Some(news.agent.clone());
                effects.extend(self.select(Selection {
                    agent,
                    ..self.selection.clone()
                }));
            }
            EventBody::ModelSelected(news) => {
                let model = Some(news.model.clone());
                effects.extend(self.select(Selection {
                    model,
                    ..self.selection.clone()
                }));
            }
            EventBody::Moved(news) => effects.extend(self.moved(&news.location)),
            EventBody::Renamed(news) => effects.extend(self.renamed(&news.title)),
            EventBody::RevertStaged(RevertStaged { revert }) => {
                effects.extend(self.staged(Some(revert)));
            }
            EventBody::RevertCleared => effects.extend(self.staged(None)),
            EventBody::RevertCommitted(news) => {
                let ours = rewind::is_ours(&self.session, &news.to);
                let cut = self.cut_at(&news.to);
                if cut.is_some() && !ours {
                    effects.push(Effect::Task(Task::Reread));
                }
                effects.extend(cut);
            }
            EventBody::GoalChanged(news) => {
                self.goal_news += 1;
                effects.extend(self.goal_told(news.goal.as_ref(), turn));
            }
            EventBody::Deleted => {
                let gone = "The session was deleted in OpenCode";
                let failure = Failure::new(FailureClass::Request, gone);
                let ends = self.turns.settle(StopReason::Error, Some(failure));
                effects.extend(turn_effects(ends));
            }
            _ => {}
        }
    }

    /// What `event` says about the session's folder.
    fn folder(&mut self, event: &Event, effects: &mut Vec<Effect>) {
        if event.location.as_ref().is_some_and(|at| *at != self.at) {
            return;
        }
        match &event.body {
            EventBody::ProviderUpdated | EventBody::ModelUpdated | EventBody::AgentUpdated => {
                self.stale.catalog = true;
            }
            EventBody::CommandUpdated | EventBody::SkillUpdated => self.stale.menu = true,
            EventBody::LocationShutdown => {
                self.unmounted = true;
                return;
            }
            _ => return,
        }
        effects.push(Effect::Task(Task::Reload));
    }

    // -- turns

    /// The execution is over, and its turns with it.
    pub fn ended(&mut self, stop_reason: StopReason, failure: Option<Failure>) -> Vec<Effect> {
        let mut effects: Vec<Effect> = self.retry(None).into_iter().collect();
        effects.extend(turn_effects(self.turns.ended(stop_reason, failure.clone())));
        let left = self.turns.left();
        // The next execution would take up a steer that was stopped, too.
        if !left.is_empty() || !self.turns.stopped().is_empty() {
            effects.push(Effect::Task(Task::LookAgain));
        }
        if let Some(failure) = failure {
            self.left.extend(left.into_iter().map(|id| (id, failure.clone())));
        }
        if self.goal.is_active() {
            effects.push(Effect::Task(Task::ReadGoal));
        }
        effects
    }

    /// The message `id` is out of the inbox, and the agent never got it. The
    /// turn of a prompt that a failed execution left there ends as that did.
    fn withdrawn(&mut self, id: &str) -> Vec<Effect> {
        self.inbox.remove(id);
        self.unwanted.retain(|unwanted| unwanted != id);
        let failure = self.left.remove(id);
        let stop_reason = match failure {
            Some(_) => StopReason::Error,
            None => StopReason::Cancelled,
        };
        turn_effects(self.turns.withdrawn(id, stop_reason, failure)).collect()
    }

    /// How an execution that went well ended: as its last step did.
    fn finished(&self) -> StopReason {
        match self.step.finish {
            Some(FinishReason::Length) => StopReason::MaxTokens,
            Some(FinishReason::ContentFilter) => StopReason::Refusal,
            _ => StopReason::EndTurn,
        }
    }

    fn failure(&self, error: &SessionError) -> Failure {
        let cx = FailureCx {
            model: self.step.model.as_ref().or(self.selection.model.as_ref()),
            binding: &self.projector.cx().binding,
        };
        classify(error, &cx)
    }

    // -- how things stand

    /// How things stand as the session opens, with its messages `rows` and its
    /// goal. The messages are shown when `standing` has them, too.
    pub fn opened(
        &mut self,
        standing: &Standing,
        rows: &[SessionMessage],
        goal: Option<GoalState>,
    ) -> Vec<Effect> {
        let cards = self.read(rows, goal);
        self.projector.set_turn(None);
        let mut effects: Vec<Effect> = outs(self.projector.caught_up(standing)).collect();
        if !standing.messages.is_empty() {
            effects.extend(events(cards));
        }
        for waiting in &standing.inbox {
            self.inbox.insert(waiting.id.clone(), waiting.item.clone());
        }
        if self.is_run(standing, rows) {
            self.started();
        }
        effects.extend(self.context());
        effects.push(self.menu());
        effects.extend(self.goal.news().map(Effect::GoalRuns));
        effects.extend(self.sub_agents());
        effects
    }

    /// Start over from the session's messages `rows` and its goal, whose cards
    /// come back.
    pub fn read(&mut self, rows: &[SessionMessage], goal: Option<GoalState>) -> Vec<AgentEvent> {
        self.seen = rows.iter().map(|row| row.id.clone()).collect();
        self.step = Step::default();
        for row in rows {
            self.step_of(row);
        }
        self.over_at = over_at(rows).or(self.over_at);
        self.goal.read(rows, goal)
    }

    /// Whether `standing` has the session run on after its messages `rows`. When
    /// those end with an execution's end, it was read before that, or the next
    /// one has yet to say anything: its first message tells.
    fn is_run(&self, standing: &Standing, rows: &[SessionMessage]) -> bool {
        let is_over = rows.last().is_some_and(|row| row.kind == "idle");
        standing.running.contains(&self.session) && !is_over
    }

    /// Codeg's rewind to before the message `to` is done, and leaves the
    /// messages `rows`.
    pub fn rewound(&mut self, rows: &[SessionMessage], to: &str) -> Vec<Effect> {
        self.rewinding = None;
        let goal = self.goal.state().cloned();
        // What stays of the goal's cards is shown already.
        self.read(rows, goal);
        self.cut_at(to).into_iter().chain(self.context()).collect()
    }

    /// The messages `rows`, which events were missed of, are one execution's:
    /// what the agent got in it. It runs in the books until [`Self::missed`].
    fn taken_up(&mut self, rows: &[SessionMessage]) -> Vec<Effect> {
        let is_its = |row: &&SessionMessage| {
            let kinds = ["user", "synthetic", "compaction", "assistant", "idle"];
            kinds.contains(&row.kind.as_str())
        };
        // The start of any other was seen, and it may have been settled since.
        let first = rows.iter().find(is_its);
        if first.is_some_and(|row| !self.seen.contains(&row.id)) {
            self.started();
        }
        let mut effects = Vec::new();
        for row in rows {
            let is_sent = matches!(row.kind.as_str(), "user" | "synthetic" | "compaction");
            if !is_sent || self.seen.contains(&row.id) {
                continue;
            }
            self.written(row);
            effects.extend(turn_effects(self.turns.delivered(&row.id)));
            self.left.remove(&row.id);
            self.unwanted.retain(|id| *id != row.id);
        }
        effects
    }

    /// What else the messages `rows` of an execution say, now that it has its
    /// turn: the items, and its end last.
    fn missed(&mut self, rows: &[SessionMessage]) -> Vec<Effect> {
        let turn = self.turn_id();
        self.projector.set_turn(turn.clone());
        let mut effects: Vec<Effect> = outs(self.projector.missed(rows)).collect();
        let mut ends = Vec::new();
        for row in rows {
            // Of one that is known, too: the step that ran may have ended since.
            self.step_of(row);
            if !self.seen.insert(row.id.clone()) {
                continue;
            }
            effects.extend(events(self.goal.row(row, turn.as_ref())));
            self.fresh = false;
            if row.kind == "idle" {
                let (stop_reason, failure) = self.end_of(row);
                ends.extend(self.ended(stop_reason, failure));
            }
        }
        effects.extend(ends);
        effects
    }

    /// The stream runs again, and what the session's messages `rows` say of the
    /// executions is told: how everything else stands.
    fn caught_up(&mut self, standing: &Standing, rows: &[SessionMessage]) -> Vec<Effect> {
        if self.one_shot {
            return Vec::new();
        }
        self.over_at = over_at(rows).or(self.over_at);
        self.projector.set_turn(self.turn_id());
        let mut effects: Vec<Effect> = outs(self.projector.caught_up(standing)).collect();
        effects.extend(self.retry(None));
        effects.extend(self.context());

        self.inbox.clear();
        for waiting in &standing.inbox {
            self.enqueued(&waiting.id, &waiting.item);
        }
        if self.is_run(standing, rows) {
            self.started();
        } else if self.turns.is_running() || !self.turns.left().is_empty() {
            effects.push(Effect::Task(Task::LookAgain));
        }
        self.unmounted = true;
        self.stale = Stale {
            catalog: true,
            menu: true,
        };
        effects.push(Effect::Task(Task::Refresh));
        effects.push(Effect::Task(Task::Reload));
        effects.extend(self.sub_agents());
        effects
    }

    /// How an `idle` row says an execution ended.
    fn end_of(&self, row: &SessionMessage) -> (StopReason, Option<Failure>) {
        match row.data.get("outcome").and_then(|outcome| outcome.as_str()) {
            Some("failed") => {
                let failure = match field::<SessionError>(row, "error") {
                    Some(error) => self.failure(&error),
                    None => Failure::new(FailureClass::Other, "The turn failed"),
                };
                (StopReason::Error, Some(failure))
            }
            Some("interrupted") => (StopReason::Cancelled, None),
            _ => (self.finished(), None),
        }
    }

    /// What `row` says of the latest request to the model.
    fn step_of(&mut self, row: &SessionMessage) {
        match row.kind.as_str() {
            "assistant" => {
                let used = field::<TokenUsage>(row, "tokens").map(|tokens| tokens.total());
                self.step = Step {
                    model: field(row, "model").or(self.step.model.take()),
                    finish: field(row, "finish"),
                    used: used.filter(|used| *used > 0),
                };
            }
            "compaction" => self.step.used = None,
            _ => {}
        }
    }

    /// The server is gone, by itself with `failure`: whatever is still open is
    /// over. Nothing when that was settled already.
    pub fn settle(&mut self, failure: Option<Failure>) -> Vec<Effect> {
        if std::mem::replace(&mut self.gone, true) {
            return Vec::new();
        }
        let (status, stop_reason) = match failure {
            Some(_) => (ItemStatus::Failed, StopReason::Error),
            None => (ItemStatus::Cancelled, StopReason::Cancelled),
        };
        self.projector.set_turn(self.turn_id());
        let mut effects: Vec<Effect> = outs(self.projector.settle(status)).collect();
        effects.extend(self.retry(None));
        effects.extend(turn_effects(self.turns.settle(stop_reason, failure)));
        effects
    }

    // -- what the session shows

    /// The session runs on `selection` now.
    pub fn select(&mut self, selection: Selection) -> Vec<Effect> {
        if selection == self.selection {
            return Vec::new();
        }
        let same_model = selection.model == self.selection.model;
        self.selection = selection;
        let mut effects = vec![self.options()];
        if !same_model {
            effects.extend(self.context());
        }
        effects
    }

    pub fn options(&self) -> Effect {
        patch(SessionPatch {
            options: Some(options(&self.catalog, &self.selection)),
            ..SessionPatch::default()
        })
    }

    /// What there is to type.
    fn menu(&self) -> Effect {
        patch(SessionPatch {
            commands: Some(commands::menu(&self.commands, &self.skills)),
            ..SessionPatch::default()
        })
    }

    /// How full the context is, when that is known.
    fn context(&self) -> Option<Effect> {
        let model = self.selection.model.as_ref().or(self.step.model.as_ref())?;
        let usage = ContextUsage {
            used: self.step.used?,
            size: self.catalog.context_window(model)?,
        };
        Some(patch(SessionPatch {
            context_usage: Some(usage),
            ..SessionPatch::default()
        }))
    }

    /// The agent waits to try again, or doesn't any more.
    fn retry(&mut self, status: Option<RetryStatus>) -> Option<Effect> {
        let was = std::mem::replace(&mut self.retrying, status.is_some());
        (was || status.is_some()).then(|| {
            patch(SessionPatch {
                retry: Some(status),
                ..SessionPatch::default()
            })
        })
    }

    fn renamed(&mut self, title: &str) -> Option<Effect> {
        if self.title.as_deref() == Some(title) {
            return None;
        }
        self.title = Some(title.to_owned());
        Some(patch(SessionPatch {
            title: Some(title.to_owned()),
            ..SessionPatch::default()
        }))
    }

    /// The session works in the folder `at` now, where nothing of Codeg's is
    /// yet.
    fn moved(&mut self, at: &LocationRef) -> Vec<Effect> {
        self.at = at.clone();
        self.unmounted = true;
        self.stale = Stale {
            catalog: true,
            menu: true,
        };
        vec![Effect::Follow(at.clone()), Effect::Task(Task::Reload)]
    }

    fn goal_told(&mut self, goal: Option<&GoalState>, turn: Option<&TurnId>) -> Vec<Effect> {
        let mut effects: Vec<Effect> = events(self.goal.told(goal, turn)).collect();
        effects.extend(self.goal.news().map(Effect::GoalRuns));
        effects
    }

    /// The rewind `revert` is staged, or none. One of Codeg's is finished or
    /// cleared by it; another client's is that one's to finish, and the user's
    /// to know of.
    pub fn staged(&mut self, revert: Option<&Revert>) -> Option<Effect> {
        let known = std::mem::replace(&mut self.revert, revert.cloned());
        let revert = revert?;
        let is_news = known.is_none_or(|known| known.message_id != revert.message_id);
        if !is_news || rewind::is_ours(&self.session, &revert.message_id) {
            return None;
        }
        Some(self.notice(NoticeSeverity::Warning, rewind::ELSEWHERE.to_owned()))
    }

    /// The message `to` is gone, and everything after it.
    pub fn cut_at(&mut self, to: &str) -> Option<Effect> {
        self.revert = None;
        if self.cut.as_deref() == Some(to) {
            return None;
        }
        self.cut = Some(to.to_owned());
        let segment = &self.projector.cx().segment;
        let message = HistoryRef::Message { message_id: to };
        Some(Effect::Event(AgentEvent::ThreadTruncate {
            item_id: history_id(segment, &self.session, message),
        }))
    }

    /// What the session's record says, for what no event told.
    fn refreshed(&mut self, info: &SessionInfo) -> Vec<Effect> {
        if info.id != self.session {
            return Vec::new();
        }
        let mut effects = Vec::new();
        if info.location != self.at {
            effects.extend(self.moved(&info.location));
        }
        let now = self.selection.clone();
        effects.extend(self.select(Selection {
            // One without a model has one that isn't offered.
            model: now.model.map(|now| info.model.clone().unwrap_or(now)),
            agent: info.agent.clone().or(now.agent),
        }));
        if let Some(title) = &info.title {
            effects.extend(self.renamed(title));
        }
        effects.extend(self.staged(info.revert.as_ref()));
        effects
    }

    /// A notice of Codeg's in the conversation.
    pub fn notice(&self, severity: NoticeSeverity, text: String) -> Effect {
        let body = ItemBody::Notice {
            severity,
            text,
            detail: None,
            code: None,
            params: BTreeMap::new(),
        };
        self.item("notice", self.turn_id(), body)
    }

    /// What Codeg answers in the agent's place, in the turn `turn_id`.
    pub fn reply(&self, turn_id: TurnId, text: String) -> Effect {
        self.item("reply", Some(turn_id), ItemBody::AssistantText { text })
    }

    /// An item of Codeg's own, a `what`, which no message of OpenCode's has.
    fn item(&self, what: &str, turn_id: Option<TurnId>, body: ItemBody) -> Effect {
        let segment = &self.projector.cx().segment;
        let id = format!("{segment}:opencode:{}:~{what}@{}", self.session, uuid::Uuid::new_v4());
        Effect::Event(AgentEvent::ItemUpsert {
            item: Item {
                id: ItemId::new(id),
                turn_id,
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body,
            },
        })
    }
}

/// When the last execution ended that `rows` tell of.
fn over_at(rows: &[SessionMessage]) -> Option<Millis> {
    let last = rows.iter().rfind(|row| row.kind == "idle")?;
    last.created()
}

/// What the message of `op` is to the projector.
pub fn claim_of(op: &Op) -> Claim {
    Claim {
        op_id: op.op_id.clone(),
        source: match op.kind {
            OpKind::Prompt => UserMessageSource::Prompt,
            OpKind::Steer | OpKind::Resume => UserMessageSource::Steer,
        },
    }
}

fn field<T: DeserializeOwned>(row: &SessionMessage, name: &str) -> Option<T> {
    serde_json::from_value(row.data.get(name)?.clone()).ok()
}

/// A failure of the connection to the server.
pub fn transport_failure(message: impl Into<String>) -> Failure {
    let mut failure = Failure::new(FailureClass::Transport, message);
    failure.retryable = true;
    failure
}

/// All messages of `session`, the oldest first.
pub async fn read_rows(api: &dyn OpenCodeApi, session: &str) -> ApiResult<Vec<SessionMessage>> {
    let mut query = MessageQuery::default();
    let mut rows = Vec::new();
    loop {
        let page = api.messages(session, &query).await?;
        rows.extend(page.messages);
        match page.next {
            Some(next) => query.cursor = Some(next),
            None => return Ok(rows),
        }
    }
}

/// How a connection's server ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Ended {
    /// Codeg closed the connection.
    Closed,
    /// By itself.
    ByItself(Failure),
}

/// What the actor and the driver's calls share.
pub struct Shared {
    pub fence: Fence,
    pub ctx: DriverContext,
    pub binding: CredentialBinding,
    pub api: Arc<dyn OpenCodeApi>,
    pub server: Arc<dyn ServerHandle>,
    state: Mutex<State>,
    /// Held from a change of the state until what came of it is delivered.
    delivery: Mutex<()>,
    /// Notified after every delivery.
    changed: Notify,
    /// Once the connection is closed nothing more is delivered.
    silent: AtomicBool,
    /// OpenCode answered the last stop.
    stop_answered: AtomicBool,
    unknown: Unknowns,
}

/// What a [`Shared`] is made with.
pub struct Connection {
    pub fence: Fence,
    pub ctx: DriverContext,
    pub binding: CredentialBinding,
    pub api: Arc<dyn OpenCodeApi>,
    pub server: Arc<dyn ServerHandle>,
    pub instance: String,
}

impl Shared {
    pub fn new(connection: Connection, state: State) -> Arc<Self> {
        Arc::new(Self {
            fence: connection.fence,
            ctx: connection.ctx,
            binding: connection.binding,
            api: connection.api,
            server: connection.server,
            state: Mutex::new(state),
            delivery: Mutex::default(),
            changed: Notify::new(),
            silent: AtomicBool::new(false),
            stop_answered: AtomicBool::new(false),
            unknown: Unknowns::new(connection.instance),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// The session's id.
    pub fn session(&self) -> String {
        self.lock().session.clone()
    }

    /// Change the state and deliver what comes of it. Never called with the
    /// state locked.
    pub fn update(self: &Arc<Self>, change: impl FnOnce(&mut State) -> Vec<Effect>) {
        let _in_order = lock(&self.delivery);
        let effects = change(&mut self.lock());
        self.deliver(effects);
    }

    fn deliver(self: &Arc<Self>, effects: Vec<Effect>) {
        for effect in effects {
            if self.silent.load(Ordering::Acquire) {
                break;
            }
            match effect {
                Effect::Event(event) => {
                    self.ctx.events.emit(self.fence, event);
                }
                Effect::Out(out) => self.deliver_out(out),
                Effect::Turn(turn::Effect::TurnEnded(end)) => {
                    self.ctx.turns.turn_ended(self.fence, end);
                }
                Effect::Turn(turn::Effect::DispatchUpdate(update)) => {
                    self.ctx.turns.dispatch_update(self.fence, update);
                }
                Effect::Turn(turn::Effect::SteerConsumed(op_id)) => {
                    self.ctx.turns.steer_consumed(self.fence, &op_id);
                }
                Effect::GoalRuns(runs) => self.ctx.events.goal_runs(self.fence, runs),
                Effect::LimitsOver(model) => crate::usage_limits::clear_on_success(
                    &self.binding,
                    &model.provider_id,
                    Some(&model.id),
                ),
                Effect::Follow(at) => self.server.follow(&self.session(), &at),
                Effect::Task(task) => {
                    tokio::spawn(Arc::clone(self).run_task(task));
                }
            }
        }
        self.changed.notify_waiters();
    }

    fn deliver_out(self: &Arc<Self>, out: Out) {
        match out {
            Out::Event(event) => {
                self.ctx.events.emit(self.fence, event);
            }
            Out::Open(request) => {
                self.ctx.requests.open(self.fence, request);
            }
            Out::Withdraw { request_id, cause } => {
                self.ctx.requests.withdraw(self.fence, &request_id, cause);
            }
            Out::Reply(reply) => {
                let api = Arc::clone(&self.api);
                tokio::spawn(async move {
                    if let Err(error) = reply.send(api.as_ref()).await {
                        tracing::debug!(
                            target: "codeg_lib::drivers::opencode",
                            tag = ?error.tag(),
                            "OpenCode didn't take the answer to a request Codeg can't show"
                        );
                    }
                });
            }
            Out::Declined { name } => {
                let turn_id = self.lock().turn_id();
                if let Some(notice) = self.unknown.declined(&name, turn_id) {
                    self.ctx.events.emit(self.fence, notice);
                }
            }
            Out::Unattended { session, what } => {
                let shared = Arc::clone(self);
                tokio::spawn(async move {
                    let info = shared.api.session(&session).await.ok();
                    let title = info.and_then(|info| info.title).unwrap_or(session);
                    let text = format!(
                        "Another OpenCode conversation, \"{title}\", ran here in the \
                         background, as automations do, and asked for something ({what}). \
                         Nobody could be asked, so it was declined, and so is anything else it \
                         asks for."
                    );
                    shared.update(|state| vec![state.notice(NoticeSeverity::Warning, text)]);
                });
            }
        }
    }

    /// Wait until `done` holds, looking again after every change, or until
    /// `deadline`: whether it held.
    pub async fn wait_until(&self, deadline: Duration, done: impl Fn(&State) -> bool) -> bool {
        let wait = async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                // Before looking: a change in between isn't missed.
                changed.as_mut().enable();
                if done(&self.lock()) {
                    return;
                }
                changed.await;
            }
        };
        tokio::time::timeout(deadline, wait).await.is_ok()
    }

    /// Wait until everything that has happened in the session so far is known.
    /// `false` when OpenCode doesn't say what that is, or it takes too long.
    pub async fn read_so_far(&self) -> bool {
        match self.api.last_seq(&self.session()).await {
            Ok(Some(last)) => self.wait_until(EVENT_WAIT, |state| state.seq >= last).await,
            Ok(None) => true,
            Err(_) => false,
        }
    }

    /// Nothing more is delivered.
    pub fn silence(&self) {
        let _in_order = lock(&self.delivery);
        self.silent.store(true, Ordering::Release);
    }

    // -- what the actor is told

    fn event(self: &Arc<Self>, event: &Event) {
        if let EventBody::Unknown { kind, .. } = &event.body {
            self.unknown.frame(kind);
        }
        let _in_order = lock(&self.delivery);
        if event.body == EventBody::ExecutionStarted {
            let mut state = self.lock();
            if event.is_of(&state.session) && state.starts(event.created) {
                state.started();
            }
        }
        self.adopt();
        let effects = self.lock().event(event);
        self.deliver(effects);
    }

    /// An execution none of Codeg's prompts started is a turn of the agent's.
    fn adopt(&self) {
        if self.silent.load(Ordering::Acquire) || !self.lock().turns.needs_turn() {
            return;
        }
        // None while another turn is open: the execution may be that one's.
        if let Some(turn) = self.ctx.turns.agent_turn_started(self.fence) {
            self.lock().turns.adopt(turn);
        }
    }

    /// The stream runs again after a break. An execution that began or ended
    /// meanwhile has its turn before its items, and its end behind them.
    fn caught_up(self: &Arc<Self>, standing: &Standing) {
        let session = self.session();
        let own = standing.messages.iter().find(|(id, _)| *id == session);
        let rows = own.map(|(_, rows)| rows.as_slice()).unwrap_or_default();
        let _in_order = lock(&self.delivery);
        for execution in rows.split_inclusive(|row| row.kind == "idle") {
            self.take_in(execution);
        }
        let effects = self.lock().caught_up(standing, rows);
        self.deliver(effects);
        self.adopt();
    }

    /// Tell what the messages `rows` of one execution say that no event has. The
    /// caller holds the delivery.
    fn take_in(self: &Arc<Self>, rows: &[SessionMessage]) {
        let effects = self.lock().taken_up(rows);
        self.deliver(effects);
        self.adopt();
        let effects = self.lock().missed(rows);
        self.deliver(effects);
    }

    /// Tell of the executions whose end is among the messages `rows` of
    /// `session`, and that no event has told of so far.
    fn ended_unseen(self: &Arc<Self>, session: &str, rows: &[SessionMessage]) {
        let _in_order = lock(&self.delivery);
        if self.lock().session != session {
            return;
        }
        for execution in rows.split_inclusive(|row| row.kind == "idle") {
            let end = execution.last().filter(|row| row.kind == "idle");
            if end.is_some_and(|end| !self.lock().seen.contains(&end.id)) {
                self.take_in(execution);
            }
        }
        let mut state = self.lock();
        state.over_at = over_at(rows).or(state.over_at);
    }

    /// How things stand as the session opens ([`State::opened`]).
    pub fn opened(
        self: &Arc<Self>,
        standing: &Standing,
        rows: &[SessionMessage],
        goal: Option<GoalState>,
    ) {
        self.update(|state| state.opened(standing, rows, goal));
        let _in_order = lock(&self.delivery);
        self.adopt();
    }

    /// The server is gone: everything is settled. How it ended.
    pub fn gone(self: &Arc<Self>, report: &ExitReport) -> Ended {
        let mut failure = transport_failure(report.describe());
        failure.native_code = Some(Failure::PROCESS_EXITED.to_owned());
        let failure = (!self.lock().closing).then_some(failure);
        self.update(|state| state.settle(failure.clone()));
        failure.map_or(Ended::Closed, Ended::ByItself)
    }

    // -- what is asked for

    async fn run_task(self: Arc<Self>, task: Task) {
        match task {
            Task::ReadGoal => self.read_goal().await,
            Task::Reload => self.reload().await,
            Task::Refresh => self.refresh().await,
            Task::Reread => self.reread().await,
            Task::ReadOutput => self.read_output().await,
            Task::ReadSubAgents => self.read_sub_agents().await,
            Task::LookAgain => self.look_again().await,
        }
    }

    /// Ask until everything is over that no event may tell the end of, and what
    /// the user stopped is out of the inbox.
    async fn look_again(self: &Arc<Self>) {
        let mut runs = None;
        loop {
            // An execution that starts by itself takes up what is in the inbox:
            // that is tried at once, and again with each that starts.
            let is_due = |state: &State| {
                let is_news = runs != Some(state.runs) && !state.to_take_out().is_empty();
                is_news || state.is_settled()
            };
            self.wait_until(START_WAIT, is_due).await;
            let is_settled = {
                let state = self.lock();
                runs = Some(state.runs);
                state.is_settled()
            };
            if is_settled {
                return;
            }
            let is_known = self.settle_idle().await;
            if self.is_rid_of_stopped().await && is_known {
                return;
            }
        }
    }

    async fn read_goal(self: &Arc<Self>) {
        let (at, session, news) = {
            let state = self.lock();
            (state.at.clone(), state.session.clone(), state.goal_news)
        };
        let Ok(goal) = self.api.goal(&at, &session).await else {
            return;
        };
        self.update(|state| {
            if state.session != session || state.goal_news != news {
                return Vec::new();
            }
            let turn = state.turn_id();
            state.goal_told(goal.as_ref(), turn.as_ref())
        });
    }

    /// Read what the folder offers, as long as it goes on changing.
    async fn reload(self: &Arc<Self>) {
        if std::mem::replace(&mut self.lock().reloading, true) {
            return;
        }
        loop {
            tokio::time::sleep(RELOAD_WAIT).await;
            let (at, stale) = {
                let mut state = self.lock();
                let stale = std::mem::take(&mut state.stale);
                if stale == Stale::default() {
                    state.reloading = false;
                    return;
                }
                (state.at.clone(), stale)
            };
            if stale.catalog {
                if let Ok(catalog) = Catalog::read(self.api.as_ref(), &at).await {
                    self.update(|state| {
                        if catalog == state.catalog {
                            return Vec::new();
                        }
                        state.catalog = catalog;
                        let mut effects = vec![state.options()];
                        effects.extend(state.context());
                        effects
                    });
                }
            }
            if stale.menu {
                let read = tokio::join!(self.api.commands(&at), self.api.skills(&at));
                if let (Ok(commands), Ok(skills)) = read {
                    self.update(|state| {
                        (state.commands, state.skills) = (commands, skills);
                        vec![state.menu()]
                    });
                }
            }
        }
    }

    /// Read what the commands that run write, a page of each at a time, until
    /// none runs any more. How one ended, and what is kept of its output, the
    /// events tell.
    async fn read_output(self: &Arc<Self>) {
        loop {
            tokio::time::sleep(OUTPUT_WAIT).await;
            let (at, shells) = {
                let mut state = self.lock();
                let shells = state.projector.running_shells();
                if shells.is_empty() {
                    state.reading_output = false;
                    return;
                }
                (state.at.clone(), shells)
            };
            for (shell, cursor) in shells {
                if let Ok(page) = self.api.shell_output(&at, &shell, cursor).await {
                    self.update(|state| {
                        outs(state.projector.shell_output(&shell, &page)).collect()
                    });
                }
            }
        }
    }

    /// Read the messages of the sub-agents whose calls have no places yet. One
    /// whose messages can't be read is tried again with a later event.
    async fn read_sub_agents(self: &Arc<Self>) {
        let mut tried: Vec<String> = Vec::new();
        loop {
            let next = {
                let mut state = self.lock();
                let mut unread = state.projector.unread_sub_agents();
                unread.retain(|child| !tried.contains(child));
                state.reading_sub_agents = !unread.is_empty();
                unread.pop()
            };
            let Some(child) = next else {
                return;
            };
            if let Ok(rows) = read_rows(self.api.as_ref(), &child).await {
                self.update(|state| {
                    outs(state.projector.sub_agent_messages(&child, &rows)).collect()
                });
            }
            tried.push(child);
        }
    }

    async fn refresh(self: &Arc<Self>) {
        let session = self.session();
        if let Ok(info) = self.api.session(&session).await {
            self.update(|state| state.refreshed(&info));
        }
        self.read_goal().await;
    }

    async fn reread(self: &Arc<Self>) {
        let session = self.session();
        if let Ok(rows) = read_rows(self.api.as_ref(), &session).await {
            self.update(|state| {
                // What was said since is counted already.
                if state.session == session && state.cut.is_some() {
                    let goal = state.goal.state().cloned();
                    state.read(&rows, goal);
                }
                state.context().into_iter().collect()
            });
        }
    }

    // -- stopping

    /// Stop the turn, and take back what the agent hasn't got. Nothing is sent
    /// again after it.
    pub async fn halt(self: &Arc<Self>) -> ApiResult<()> {
        self.stop_answered.store(false, Ordering::Release);
        self.update(|state| turn_effects(state.turns.stop()).collect());
        if self.lock().one_shot {
            self.stop_answered.store(true, Ordering::Release);
            return Ok(());
        }
        let session = self.session();
        let answer = self.api.interrupt(&session).await;
        self.stop_answered.store(answer.is_ok(), Ordering::Release);
        let waiting = self.lock().turns.stopped();
        self.take_back(&waiting).await;
        answer.map(|_| ())
    }

    /// Whether OpenCode answered the last stop.
    pub fn answered_stop(&self) -> bool {
        self.stop_answered.load(Ordering::Acquire)
    }

    /// Take the messages `ids`, which the user stopped, out of the inbox, and
    /// wait for the end of what the user stopped. An execution that one of them
    /// started all the same is stopped, since the first stop came too early for
    /// that; any other that began since goes on.
    pub async fn take_back(self: &Arc<Self>, ids: &[String]) {
        let session = self.session();
        self.cancel_inbox(&session, ids).await;
        if !ids.is_empty() {
            self.read_so_far().await;
            let out = |state: &State| !state.turns.stopped().iter().any(|id| ids.contains(id));
            self.wait_until(EVENT_WAIT, out).await;
            let began = {
                let state = self.lock();
                ids.iter().any(|id| state.turns.began_stopped(id))
            };
            if began {
                // Its answer says nothing that its end doesn't.
                let _ = self.api.interrupt(&session).await;
            }
        }
        let is_over = |state: &State| !state.turns.is_stopping();
        if !self.wait_until(STOP_WAIT, is_over).await {
            self.settle_idle().await;
            // Until it is over, and nothing of it is left in the inbox.
            self.update(|_| vec![Effect::Task(Task::LookAgain)]);
        }
    }

    /// Take the messages `ids` out of the inbox. Nothing happens for one the
    /// agent has, and OpenCode's answer doesn't tell.
    async fn cancel_inbox(&self, session: &str, ids: &[String]) {
        for id in ids {
            if let Err(error) = self.api.cancel_inbox(session, id).await {
                tracing::debug!(
                    target: "codeg_lib::drivers::opencode",
                    %error,
                    "OpenCode didn't take a message out of the inbox"
                );
            }
        }
    }

    /// Whether nothing the user stopped is left in the inbox, where the next
    /// execution would take it up: what may be is taken out once more. `false`,
    /// too, when OpenCode doesn't say.
    pub async fn is_rid_of_stopped(&self) -> bool {
        let (session, ids) = {
            let state = self.lock();
            (state.session.clone(), state.to_take_out())
        };
        if ids.is_empty() {
            return true;
        }
        self.cancel_inbox(&session, &ids).await;
        let Ok(inbox) = self.api.inbox(&session).await else {
            return false;
        };
        let waits = |id: &String| inbox.iter().any(|waiting| waiting.id == *id);
        self.lock().unwanted.retain(|id| waits(id) || !ids.contains(id));
        !ids.iter().any(waits)
    }

    /// What waits in the inbox, and the messages: all that was sent to the
    /// session, however late the events are.
    pub async fn sent_so_far(&self) -> ApiResult<(Vec<InboxInfo>, Vec<SessionMessage>)> {
        let session = self.session();
        // In this order: what leaves the inbox meanwhile is among the messages.
        let inbox = self.api.inbox(&session).await?;
        Ok((inbox, read_rows(self.api.as_ref(), &session).await?))
    }

    /// Ask whether the session is idle. Then what the books have running is
    /// over, as its messages say unless the user stopped it, and so is what the
    /// user stopped; a prompt that waits is taken out of the inbox, where
    /// nothing would take it up, and its turn is over.
    ///
    /// `false` when that isn't known yet, and is to be asked for again.
    pub async fn settle_idle(self: &Arc<Self>) -> bool {
        let (session, runs) = {
            let state = self.lock();
            (state.session.clone(), state.runs)
        };
        match self.api.active_sessions().await {
            Ok(active) if !active.contains(&session) => {}
            // Its end will say so. Only a stop is waited for here.
            Ok(_) => return !self.lock().turns.is_stopping(),
            Err(_) => return false,
        }
        let is_unstopped = {
            let state = self.lock();
            state.turns.is_running() && !state.turns.is_stopped()
        };
        if is_unstopped {
            let Ok(rows) = read_rows(self.api.as_ref(), &session).await else {
                return false;
            };
            self.ended_unseen(&session, &rows);
        }
        let mut left = Vec::new();
        self.update(|state| {
            // One that started meanwhile isn't what was asked for.
            if state.session != session || state.runs != runs {
                return Vec::new();
            }
            let mut effects = Vec::new();
            if state.turns.is_running() {
                // Nothing tells its end, nor that of what it had open.
                let end = EventBody::ExecutionInterrupted(ExecutionInterrupted {
                    reason: InterruptReason::Unknown,
                });
                let end = Event::told(session.as_str(), end);
                effects.extend(outs(state.projector.apply(&end)));
            }
            // No event has said that they are out of the inbox.
            state.unwanted.extend(state.turns.stopped());
            effects.extend(turn_effects(state.turns.stop_over()));
            if state.turns.is_running() {
                effects.extend(state.ended(StopReason::Cancelled, None));
            }
            left = state.turns.left();
            effects
        });
        left.is_empty() || self.take_out(&session, &left).await
    }

    /// Take the prompts `ids`, which nothing takes up, out of the inbox: their
    /// turns are over with that. `false` when it isn't known what became of them.
    async fn take_out(self: &Arc<Self>, session: &str, ids: &[String]) -> bool {
        self.cancel_inbox(session, ids).await;
        let out = |state: &State| !state.turns.left().iter().any(|id| ids.contains(id));
        if self.wait_until(EVENT_WAIT, out).await {
            return true;
        }
        let Ok((inbox, rows)) = self.sent_so_far().await else {
            return false;
        };
        self.update(|state| {
            let mut effects = Vec::new();
            for id in ids {
                if rows.iter().any(|row| row.id == *id) {
                    // The agent got it. The events that say so, and how it went,
                    // are still to come.
                    continue;
                }
                effects.extend(state.withdrawn(id));
                if inbox.iter().any(|waiting| waiting.id == *id) {
                    state.unwanted.push(id.clone());
                }
            }
            effects
        });
        true
    }
}

/// Read what the server says until it is gone.
pub async fn run_actor(
    shared: Arc<Shared>,
    mut inbound: mpsc::UnboundedReceiver<Inbound>,
    ended: watch::Sender<Option<Ended>>,
) {
    let mut report = ExitReport::default();
    while let Some(message) = inbound.recv().await {
        match message {
            Inbound::Event(event) => shared.event(&event),
            Inbound::Lost { reason } => tracing::warn!(
                target: "codeg_lib::drivers::opencode",
                %reason,
                "OpenCode's event stream broke; it is being opened again"
            ),
            Inbound::CaughtUp(standing) => shared.caught_up(&standing),
            Inbound::Exited(exited) => {
                report = exited;
                break;
            }
        }
    }
    let how = shared.gone(&report);
    tracing::debug!(
        target: "codeg_lib::drivers::opencode",
        status = ?report.status,
        "OpenCode's server exited"
    );
    // Told only once everything it settled is delivered.
    ended.send_replace(Some(how));
}
