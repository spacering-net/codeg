//! zcode driver: `session`. What is known of the connection's conversation, and
//! the actor that learns it.
//!
//! [`run_actor`] takes what ZCode says in order. A frame changes the [`Rows`] of
//! its conversation under the lock of the state, and each of the news that come
//! of it then changes the [`Conversation`]: the turn first, then the items, then
//! what is the session's own. What came of that ([`Effect`]) is delivered once the
//! lock is released, a turn's end last. The driver's calls change the state in the
//! same way ([`Shared::update`]), so what is delivered has one order.
//!
//! A call never takes ZCode's answer for what it leads to: it waits for the state
//! to say so ([`Shared::wait_until`]), and is woken for that after every change.
//!
//! What a frame leaves open is asked for beside the actor: the frames that are
//! missing, the older rows, a sub-agent's conversation, and what became of a
//! message that no row tells of ([`Shared::look_again`]). When the
//! conversation can't be told any more, since ZCode doesn't give its rows, or
//! doesn't say what became of a rewind, or somebody else rewound it to before all
//! that is known of it, the connection is [over](Shared::lose) as when the process
//! is gone.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::Utc;
use codeg_protocol::agent::{
    AgentEvent, ContextUsage, CredentialBinding, Failure, FailureClass, Item, ItemBody, ItemId,
    ItemStatus, RequestId, RetryStatus, SessionPatch, StopReason, TurnId, UserMessageSource,
};
use tokio::sync::{mpsc, watch, Notify};

use super::background;
use super::commands::is_command;
use super::goal;
use super::items::{Claim, Out, Projector};
use super::limits::{api_failure, classify, unexplained};
use super::options::{options, Catalog};
use super::pool::ExitReport;
use super::rows::{Applied, News, Rows, Turn, PAGE_ROWS};
use super::stop::STATE_WAIT;
use super::transport::{ApiError, ApiResult, Inbound, ZCodeApi};
use super::turn::{self, Op, OpKind, Turns};
use super::types::{
    ApiRetry, Command, CommandInfo, Frame, Lifecycle, LifecycleState, ModelSelection, Row,
    RowBody, RowId, SessionError, State, TurnOrigin, TurnState,
};
use crate::driver::{DriverContext, DriverError, Fence, TurnRef};
use crate::drivers::unknown::Unknowns;

/// How often what ZCode doesn't give is asked for before it is given up.
const TRIES: usize = 5;
/// How long to wait before each time but the first.
const RETRY_PAUSE: Duration = Duration::from_millis(500);
/// How long ZCode may take from the end of the turn a new goal is told in to the
/// goal itself.
const GOAL_WAIT: Duration = Duration::from_secs(10);

/// The rows Codeg has no use for.
const UNUSED: [&str; 2] = ["hookInvocation", "artifact"];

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
    LimitsOver(ModelSelection),
    /// A row of a kind Codeg doesn't know.
    Unknown(String),
    /// Ask ZCode, beside the actor.
    Task(Task),
}

/// What the frames leave open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Task {
    /// Hear of the conversation `session`, from where it was read to.
    Follow { session: String },
    /// Hear of the sub-agent's conversation `session` no more.
    Unfollow { session: String },
    /// What the user stopped began all the same: stop that, too.
    StopAgain,
    /// The same for a goal.
    PauseGoal,
    /// What became of the messages no row tells of ([`Shared::look_again`]).
    LookAgain,
    /// The goal that was set is to be there soon.
    AwaitGoal,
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

/// A sub-agent's conversation.
#[derive(Debug)]
struct Agent {
    rows: Rows,
    is_followed: bool,
}

/// Codeg rewinds the conversation. ZCode does that in a turn of its own, which goes
/// with the messages it takes away. So nobody is told of it, unless it stays.
#[derive(Debug, Default)]
pub struct Rewinding {
    turn: Option<String>,
    /// The news of that turn.
    untold: Vec<News>,
}

impl Rewinding {
    /// ZCode's name for that turn, once it is seen.
    pub fn turn(&self) -> Option<&str> {
        self.turn.as_deref()
    }

    /// Whether that turn is over: ZCode is done with it, then, or never will be.
    pub fn is_over(&self) -> bool {
        self.untold.iter().any(|news| matches!(news, News::TurnEnded { .. }))
    }

    /// Why it failed, when it says so.
    pub fn error(&self) -> Option<&SessionError> {
        self.untold.iter().find_map(|news| match news {
            News::TurnEnded { error, .. } => error.as_deref(),
            _ => None,
        })
    }
}

/// What is known of the conversation.
pub struct Conversation {
    pub rows: Rows,
    /// Of its sub-agents, by their sessions.
    agents: HashMap<String, Agent>,
    pub projector: Projector,
    pub turns: Turns,
    pub catalog: Catalog,
    /// ZCode's own commands.
    pub commands: Vec<CommandInfo>,
    /// Codeg's instructions, until a message has them.
    pub instructions: Vec<String>,
    /// The title that was told, or given, last.
    pub title: Option<String>,
    /// Its state was told once.
    has_opened: bool,
    retrying: bool,
    /// What the turn that runs is on.
    runs_on: Option<ModelSelection>,
    /// A goal was set, or is to go on, and ZCode hasn't begun with it.
    goal_starts: bool,
    /// The user stopped that one: it is to be paused as soon as it is there.
    goal_stopped: bool,
    /// Whether it was told last that a goal runs.
    goal_runs: bool,
    /// The user stopped everything: what the agent is told of that in a turn of
    /// its own is stopped, too, until there is a message again.
    pub hushed: bool,
    /// It is there for its models only: one text is written, and no session
    /// (`one_shot`).
    pub one_shot: bool,
    /// Somebody [looks](Shared::look_again).
    pub looking: bool,
    pub rewinding: Option<Rewinding>,
    /// Why the conversation can't be told any more.
    broken: Option<String>,
    /// Codeg closes the connection: an exit now is no crash.
    pub closing: bool,
    /// Everything was settled: nothing follows.
    gone: bool,
}

impl Conversation {
    pub fn new(projector: Projector, catalog: Catalog, commands: Vec<CommandInfo>) -> Self {
        Self {
            rows: Rows::of_conversation(projector.cx().session.as_str()),
            agents: HashMap::new(),
            projector,
            turns: Turns::default(),
            catalog,
            commands,
            instructions: Vec::new(),
            title: None,
            has_opened: false,
            retrying: false,
            runs_on: None,
            goal_starts: false,
            goal_stopped: false,
            goal_runs: false,
            hushed: false,
            one_shot: false,
            looking: false,
            rewinding: None,
            broken: None,
            closing: false,
            gone: false,
        }
    }

    pub fn state(&self) -> &State {
        self.rows.state()
    }

    /// The rows of the conversation `session`, its own or a sub-agent's.
    fn rows_of(&mut self, session: &str) -> Option<&mut Rows> {
        if session == self.rows.session() {
            return Some(&mut self.rows);
        }
        self.agents.get_mut(session).map(|agent| &mut agent.rows)
    }

    /// Whether ZCode does nothing, whatever the rows say: they may have a turn
    /// that was cut off and never ends.
    pub fn is_at_rest(&self) -> bool {
        self.rows.is_caught_up() && self.state().control.active_works.is_empty()
    }

    /// Whether nothing has the next message wait.
    pub fn is_idle(&self) -> bool {
        self.is_at_rest() && !self.turns.is_running()
    }

    /// Whether a goal runs, or is about to.
    pub fn has_goal(&self) -> bool {
        (self.goal_starts && !self.goal_stopped) || goal::runs(self.state())
    }

    /// Whether there is nothing to follow any more.
    pub fn is_gone(&self) -> bool {
        self.gone
    }

    /// Whether the dispatch `op_id` waits for nothing any more: the agent has it,
    /// or the user stopped it.
    pub fn is_settled(&self, op_id: &str) -> bool {
        self.turns.op(op_id).is_none_or(|op| op.stopped || !op.is_open())
    }

    // -- news

    /// What `news` of the conversation `session` changes, and what there is to
    /// deliver for it. `turn` is which of Codeg's turns began.
    fn told(&mut self, session: &str, news: &News, turn: Option<TurnRef>) -> Vec<Effect> {
        let is_own = session == self.rows.session();
        let mut effects = Vec::new();
        if is_own {
            effects.extend(self.own(news, turn));
        }
        let rows = match self.agents.get(session) {
            _ if is_own => &self.rows,
            Some(agent) => &agent.rows,
            None => return effects,
        };
        if let News::Rows(changed) = news {
            let changed = changed.iter().filter_map(|changed| rows.get(changed.row_id));
            effects.extend(changed.filter_map(unknown));
        }
        effects.extend(outs(self.projector.apply(news, rows)));
        match news {
            News::TurnEnded { turn, error } if is_own => {
                effects.extend(self.ended(turn, error.as_deref()));
            }
            News::Subagent { session } => effects.extend(self.agent_began(session)),
            _ => {}
        }
        effects
    }

    /// Whether `news` of the conversation itself is of the turn that rewinds it. It
    /// is kept then.
    fn keeps(&mut self, news: &News) -> bool {
        let Some(rewinding) = &mut self.rewinding else {
            return false;
        };
        let is_it = |turn: &str| rewinding.turn.as_deref() == Some(turn);
        let is_of_it = match news {
            News::TurnBegan(turn) => {
                let header = &turn.header;
                let begins = rewinding.turn.is_none()
                    && header.origin == TurnOrigin::UserInput
                    && header.source_command_id.is_none();
                if begins {
                    rewinding.turn = Some(turn.id.clone());
                }
                begins
            }
            News::Rows(changed) => {
                let row = changed.first().and_then(|changed| self.rows.get(changed.row_id));
                row.is_some_and(|row| is_it(&row.turn_id))
            }
            News::TurnEnded { turn, .. } => is_it(&turn.id),
            _ => false,
        };
        if is_of_it {
            rewinding.untold.push(news.clone());
        }
        is_of_it
    }

    /// What `news` of the conversation itself changes that is no turn's begin.
    pub fn told_of(&mut self, news: &News) -> Vec<Effect> {
        let session = self.rows.session().to_owned();
        self.told(&session, news, None)
    }

    /// What `news` of the conversation itself says, but for the end of a turn,
    /// which comes after its items.
    fn own(&mut self, news: &News, turn: Option<TurnRef>) -> Vec<Effect> {
        let mut effects = Vec::new();
        match news {
            News::TurnBegan(began) => {
                let config = &self.rows.state().config;
                self.runs_on = Some(ModelSelection {
                    provider_id: config.provider.clone(),
                    model_id: config.model.clone(),
                    options: None,
                });
                let command = began.header.source_command_id.as_deref();
                if let Some(command) = command {
                    effects.extend(self.agent_has(command));
                }
                effects.extend(turn_effects(self.turns.began(began, turn)));
                if self.hushed && began.header.origin == TurnOrigin::BackgroundResult {
                    effects.extend(turn_effects(self.turns.stop()));
                }
                if self.turns.is_stopped() {
                    effects.push(Effect::Task(Task::StopAgain));
                }
            }
            News::Taken { command_id, .. } => {
                effects.extend(self.agent_has(command_id));
                effects.extend(turn_effects(self.turns.taken(command_id)));
            }
            News::State(before) => effects.extend(self.changed(before)),
            News::CutOutOfSight => {
                let why = "This ZCode session was rewound to an earlier message elsewhere. Open \
                           it again to see it as it is now";
                self.broken.get_or_insert_with(|| why.to_owned());
            }
            _ => {}
        }
        self.name_turn();
        effects
    }

    /// What belongs to the turn that runs goes to Codeg's turn from now on.
    pub fn name_turn(&mut self) {
        if let (Some(zcode_turn), Some(turn)) = (self.turns.zcode_turn(), self.turns.current()) {
            self.projector.set_turn(zcode_turn, turn.turn_id.clone());
        }
    }

    /// The agent has what was sent as the command `command_id`.
    pub fn agent_has(&mut self, command_id: &str) -> Vec<Effect> {
        let Some(op) = self.turns.waiting().find(|op| op.command_id == command_id) else {
            return Vec::new();
        };
        let was_stopped = op.stopped;
        match &op.command {
            Some(Command::SendText(sent)) if !is_command(&sent.text, &self.commands) => {
                self.instructions.clear();
                Vec::new()
            }
            Some(Command::SendGoalCommand(_)) => {
                self.goal_stopped = was_stopped;
                self.goal_starts = true;
                let mut effects = vec![Effect::Task(Task::AwaitGoal)];
                effects.extend(self.goal_news());
                effects
            }
            _ => Vec::new(),
        }
    }

    /// ZCode is asked to go on with a goal that is paused.
    pub fn goal_goes_on(&mut self) -> Vec<Effect> {
        self.hushed = false;
        self.goal_stopped = false;
        self.goal_starts = true;
        self.goal_news().into_iter().collect()
    }

    /// The goal that was set, or that is to go on, never begins.
    pub fn goal_settled(&mut self) -> Option<Effect> {
        self.goal_starts = false;
        self.goal_stopped = false;
        self.goal_news()
    }

    fn goal_news(&mut self) -> Option<Effect> {
        let runs = !self.gone && self.has_goal();
        let was = std::mem::replace(&mut self.goal_runs, runs);
        (was != runs).then_some(Effect::GoalRuns(runs))
    }

    /// The state was `before`: what the session shows of it.
    fn changed(&mut self, before: &State) -> Vec<Effect> {
        let now = self.rows.state();
        let mut effects = Vec::new();
        if now.config != before.config {
            effects.push(self.options());
        }
        let usage = context_usage(now);
        if usage.is_some() && usage != context_usage(before) {
            effects.push(patch(SessionPatch {
                context_usage: usage,
                ..SessionPatch::default()
            }));
        }
        let is_named = now.meta.title_source != "default" && !now.meta.title.is_empty();
        let title = is_named.then(|| now.meta.title.clone());
        let has_opened = std::mem::replace(&mut self.has_opened, true);
        if is_named && self.title != title {
            self.title.clone_from(&title);
            // The one it opens with is no news.
            effects.extend(has_opened.then(|| {
                patch(SessionPatch {
                    title,
                    ..SessionPatch::default()
                })
            }));
        }
        let now = self.rows.state();
        if now.control.api_retry != before.control.api_retry {
            let status = now.control.api_retry.as_ref().map(retry_status);
            effects.extend(self.retry(status));
        }
        if self.rows.state().goal != before.goal {
            self.goal_starts = false;
            if std::mem::take(&mut self.goal_stopped) && goal::runs(self.state()) {
                effects.push(Effect::Task(Task::PauseGoal));
            }
        }
        effects.extend(self.goal_news());
        effects.extend(self.look());
        effects
    }

    pub fn options(&self) -> Effect {
        patch(SessionPatch {
            options: Some(options(&self.catalog, &self.state().config)),
            ..SessionPatch::default()
        })
    }

    /// The model is asked again, or isn't any more.
    fn retry(&mut self, status: Option<RetryStatus>) -> Option<Effect> {
        let was = std::mem::replace(&mut self.retrying, status.is_some());
        (was || status.is_some()).then(|| {
            patch(SessionPatch {
                retry: Some(status),
                ..SessionPatch::default()
            })
        })
    }

    /// The turn `turn` is over, with `error` when it failed with one.
    fn ended(&mut self, turn: &Turn, error: Option<&SessionError>) -> Vec<Effect> {
        let stop_reason = turn::stop_reason(turn.header.state);
        let failure = (stop_reason == StopReason::Error).then(|| {
            let binding = &self.projector.cx().binding;
            error.map_or_else(unexplained, |error| classify(error, binding))
        });
        let mut effects: Vec<Effect> = self.retry(None).into_iter().collect();
        let model = self.runs_on.take();
        let is_answered = turn.header.output_tokens.is_some_and(|tokens| tokens > 0);
        if turn.header.state == TurnState::CompletedSuccess && is_answered {
            effects.extend(model.map(Effect::LimitsOver));
        } else if stop_reason != StopReason::EndTurn {
            // No goal comes of a turn that didn't get to its end.
            effects.extend(self.goal_settled());
        }
        effects.extend(turn_effects(self.turns.ended(&turn.id, stop_reason, failure)));
        effects.extend(self.look());
        effects
    }

    /// Have somebody look, when no row may ever tell the rest.
    pub fn look(&mut self) -> Option<Effect> {
        if !self.has_left() || std::mem::replace(&mut self.looking, true) {
            return None;
        }
        Some(Effect::Task(Task::LookAgain))
    }

    /// The user stops: what runs, and what waits.
    pub fn stop(&mut self) -> Vec<Effect> {
        let mut effects: Vec<Effect> = turn_effects(self.turns.stop()).collect();
        self.goal_stopped = self.goal_starts;
        effects.extend(self.goal_news());
        effects.extend(self.look());
        effects
    }

    // -- sub-agents

    /// A sub-agent began, or goes on, in the conversation `session`.
    fn agent_began(&mut self, session: &str) -> Option<Effect> {
        if session == self.rows.session() {
            return None;
        }
        let agent = self.agents.entry(session.to_owned()).or_insert_with(|| Agent {
            rows: Rows::of_subagent(session),
            is_followed: false,
        });
        if std::mem::replace(&mut agent.is_followed, true) {
            return None;
        }
        Some(Effect::Task(Task::Follow {
            session: session.to_owned(),
        }))
    }

    /// The conversations of sub-agents that nothing more comes of for now: they
    /// are at nothing, and no conversation says that they run.
    fn agents_ended(&mut self) -> Vec<Effect> {
        let states = self.agents.values().filter(|agent| agent.is_followed);
        let states = states.map(|agent| agent.rows.state()).chain([self.rows.state()]);
        let running = states.flat_map(|state| &state.subagents.running);
        let running: Vec<String> = running.map(|child| child.child_session_id.clone()).collect();
        let mut effects = Vec::new();
        for (session, agent) in &mut self.agents {
            let state = agent.rows.state();
            let is_over = agent.rows.is_caught_up()
                && agent.rows.running_turn().is_none()
                && state.subagents.running.is_empty()
                && background::stop(state, None).is_empty()
                && !running.contains(session);
            if agent.is_followed && is_over {
                agent.is_followed = false;
                effects.push(Effect::Task(Task::Unfollow {
                    session: session.clone(),
                }));
            }
        }
        effects
    }

    /// The commands that end what runs in the background, all of it or only
    /// `task_id`, each with the conversation it is for.
    pub fn stops(&self, task_id: Option<&str>) -> Vec<(String, Command)> {
        let agents = self.agents.values().filter(|agent| agent.is_followed);
        let all = std::iter::once(&self.rows).chain(agents.map(|agent| &agent.rows));
        let stops = all.flat_map(|rows| {
            let commands = background::stop(rows.state(), task_id).into_iter();
            commands.map(move |command| (rows.session().to_owned(), command))
        });
        stops.collect()
    }

    // -- the end

    /// The connection is over: nothing more comes. `failure` says why when Codeg
    /// didn't close it. Whatever is open ends with it.
    pub fn settle(&mut self, failure: Option<Failure>) -> Vec<Effect> {
        if std::mem::replace(&mut self.gone, true) {
            return Vec::new();
        }
        let (status, stop_reason) = match failure {
            Some(_) => (ItemStatus::Failed, StopReason::Error),
            None => (ItemStatus::Cancelled, StopReason::Cancelled),
        };
        let mut effects: Vec<Effect> = outs(self.projector.settle(status)).collect();
        effects.extend(self.retry(None));
        effects.extend(self.goal_settled());
        effects.extend(turn_effects(self.turns.settle(stop_reason, failure)));
        effects
    }

    /// What Codeg answers in the agent's place, in the turn `turn_id`: an item of
    /// its own, which no row has.
    pub fn reply(&self, turn_id: TurnId, text: String) -> Effect {
        let cx = self.projector.cx();
        let id = format!("{}:zcode:{}:~reply@{}", cx.segment, cx.session, uuid::Uuid::new_v4());
        Effect::Event(AgentEvent::ItemUpsert {
            item: Item {
                id: ItemId::new(id),
                turn_id: Some(turn_id),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: ItemBody::AssistantText { text },
            },
        })
    }
}

/// `row`, when it is of a kind Codeg doesn't know.
fn unknown(row: &Row) -> Option<Effect> {
    match &row.body {
        RowBody::Unknown { kind, .. } if !UNUSED.contains(&kind.as_str()) => {
            Some(Effect::Unknown(kind.clone()))
        }
        _ => None,
    }
}

/// How full the context is, when that is known.
fn context_usage(state: &State) -> Option<ContextUsage> {
    let window = state.usage.context_window.as_ref()?;
    (window.max_tokens > 0).then_some(ContextUsage {
        used: window.used_tokens,
        size: window.max_tokens,
    })
}

fn retry_status(retry: &ApiRetry) -> RetryStatus {
    RetryStatus {
        attempt: u32::try_from(retry.attempt).ok(),
        max_attempts: u32::try_from(retry.max_attempts).ok(),
        next_at: retry.next_retry_at.at(),
        message: None,
        limit: None,
    }
}

/// What the message of `op` is to the projector.
pub fn claim_of(op: &Op) -> Claim {
    Claim {
        op_id: op.op_id.clone(),
        source: match op.kind {
            OpKind::Prompt => UserMessageSource::Prompt,
            OpKind::Steer => UserMessageSource::Steer,
        },
    }
}

pub fn failed(error: ApiError) -> DriverError {
    DriverError::failed(api_failure(&error))
}

pub fn request_failure(message: impl Into<String>) -> DriverError {
    DriverError::failed(Failure::new(FailureClass::Request, message))
}

/// `error` as the failure of a message that wasn't sent.
pub fn failure_of(error: DriverError) -> Failure {
    match error {
        DriverError::Failed(failure) => *failure,
        error => Failure::new(FailureClass::Transport, error.to_string()),
    }
}

/// A failure of the connection to the server.
pub fn transport_failure(message: impl Into<String>) -> Failure {
    let mut failure = Failure::new(FailureClass::Transport, message);
    failure.retryable = true;
    failure
}

/// How a connection ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Ended {
    /// Codeg closed it.
    Closed,
    /// By itself.
    ByItself(Failure),
}

/// What the actor and the driver's calls share.
pub struct Shared {
    pub fence: Fence,
    pub ctx: DriverContext,
    pub binding: CredentialBinding,
    pub api: Arc<dyn ZCodeApi>,
    /// The conversation's id.
    pub session: String,
    state: Mutex<Conversation>,
    /// Held from a change of the state until what came of it is delivered.
    delivery: Mutex<()>,
    /// Notified after every delivery.
    changed: Notify,
    /// Once the connection is closed nothing more is delivered.
    silent: AtomicBool,
    /// ZCode answered the last stop.
    pub stop_answered: AtomicBool,
    /// Notified when the conversation [is lost](Self::lose).
    lost: Notify,
    unknown: Unknowns,
}

/// What a [`Shared`] is made with.
pub struct Connection {
    pub fence: Fence,
    pub ctx: DriverContext,
    pub binding: CredentialBinding,
    pub api: Arc<dyn ZCodeApi>,
    pub instance: String,
}

impl Shared {
    pub fn new(connection: Connection, state: Conversation) -> Arc<Self> {
        Arc::new(Self {
            fence: connection.fence,
            ctx: connection.ctx,
            binding: connection.binding,
            api: connection.api,
            session: state.rows.session().to_owned(),
            state: Mutex::new(state),
            delivery: Mutex::default(),
            changed: Notify::new(),
            silent: AtomicBool::new(false),
            stop_answered: AtomicBool::new(false),
            lost: Notify::new(),
            unknown: Unknowns::new(connection.instance),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, Conversation> {
        lock(&self.state)
    }

    /// Change the state and deliver what comes of it. Never called with the
    /// state locked.
    pub fn update(self: &Arc<Self>, change: impl FnOnce(&mut Conversation) -> Vec<Effect>) {
        let _in_order = lock(&self.delivery);
        let effects = change(&mut self.lock());
        self.deliver(effects);
    }

    fn is_silent(&self) -> bool {
        self.silent.load(Ordering::Acquire)
    }

    fn deliver(self: &Arc<Self>, effects: Vec<Effect>) {
        for effect in effects {
            if self.is_silent() {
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
                    Some(&model.model_id),
                ),
                Effect::Unknown(kind) => self.unknown.frame(&kind),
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
                let shared = Arc::clone(self);
                tokio::spawn(async move {
                    let request_id = RequestId::new(reply.interaction_id.as_str());
                    match reply.send(shared.api.as_ref(), &shared.session).await {
                        Ok(()) => shared.answered(&request_id).await,
                        Err(error) => {
                            tracing::warn!(
                                target: "codeg_lib::drivers::zcode::session",
                                %error,
                                "ZCode didn't take an answer Codeg gave by itself"
                            );
                            shared.update(|state| {
                                outs(state.projector.undelivered(&request_id)).collect()
                            });
                        }
                    }
                });
            }
            Out::Declined { name } => {
                let turn_id = self.lock().turns.current().map(|turn| turn.turn_id.clone());
                if let Some(notice) = self.unknown.declined(&name, turn_id) {
                    self.ctx.events.emit(self.fence, notice);
                }
            }
        }
    }

    /// ZCode accepted the answer to `request_id`, and drops the request a moment
    /// later. One that is still there then it did nothing with: it is asked again.
    pub async fn answered(self: &Arc<Self>, request_id: &RequestId) {
        let is_over = |state: &Conversation| !state.projector.is_answered(request_id);
        if !self.wait_until(STATE_WAIT, is_over).await {
            self.update(|state| outs(state.projector.undelivered(request_id)).collect());
        }
    }

    /// Wait until `done` holds, looking again after every change, or until
    /// `deadline`: whether it held.
    pub async fn wait_until(
        &self,
        deadline: Duration,
        done: impl Fn(&Conversation) -> bool,
    ) -> bool {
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

    /// Nothing more is delivered.
    pub fn silence(&self) {
        let _in_order = lock(&self.delivery);
        self.silent.store(true, Ordering::Release);
    }

    // -- what the actor is told

    /// The rows of the conversation `session` change by `change`: tell what is new
    /// then. The row before which older ones are needed for that, when some are.
    pub fn hear(
        self: &Arc<Self>,
        session: &str,
        change: impl FnOnce(&mut Rows) -> Applied,
    ) -> Option<RowId> {
        let _in_order = lock(&self.delivery);
        let applied = self.lock().rows_of(session).map(change);
        let news = match applied? {
            Applied::News(news) => self.lock().projector.explained(session, news),
            Applied::Gap => {
                let session = session.to_owned();
                self.deliver(vec![Effect::Task(Task::Follow { session })]);
                return None;
            }
            Applied::Hole { before } => return Some(before),
        };
        for news in &news {
            let is_kept = session == self.session && self.lock().keeps(news);
            if !is_kept {
                self.tell(session, news);
            }
        }
        self.adopt();
        let effects = self.lock().agents_ended();
        self.deliver(effects);
        if self.lock().broken.is_some() {
            self.lost.notify_one();
        }
        None
    }

    fn tell(self: &Arc<Self>, session: &str, news: &News) {
        let turn = match news {
            News::TurnBegan(began) if session == self.session => self.turn_of(began),
            _ => None,
        };
        let effects = self.lock().told(session, news, turn);
        self.deliver(effects);
    }

    /// Codeg's rewind is over. When it isn't `done`, the turn ZCode tried it in
    /// stays in the conversation, and is told of now.
    pub fn rewound(self: &Arc<Self>, is_done: bool) {
        let _in_order = lock(&self.delivery);
        let rewinding = self.lock().rewinding.take();
        let untold = rewinding.map_or_else(Vec::new, |rewinding| rewinding.untold);
        if is_done || self.lock().is_gone() {
            return;
        }
        for news in &untold {
            self.tell(&self.session, news);
        }
        self.adopt();
    }

    /// Which of Codeg's turns `began` is: a prompt's, or one the agent began.
    fn turn_of(&self, began: &Turn) -> Option<TurnRef> {
        let own = self.lock().turns.turn_of(began);
        // None while another turn is open: this may be that one's.
        own.or_else(|| self.agent_turn())
    }

    fn agent_turn(&self) -> Option<TurnRef> {
        match self.is_silent() {
            true => None,
            false => self.ctx.turns.agent_turn_started(self.fence),
        }
    }

    /// A turn that turns out to be none of Codeg's prompts' is the agent's.
    fn adopt(&self) {
        if !self.lock().turns.needs_turn() {
            return;
        }
        if let Some(turn) = self.agent_turn() {
            let mut state = self.lock();
            state.turns.adopt(turn);
            state.name_turn();
        }
    }

    fn lifecycle(&self, news: &Lifecycle) {
        let is_over = matches!(news.state, LifecycleState::Unloaded | LifecycleState::Faulted);
        if is_over && news.session_id == self.session {
            self.lose("ZCode closed this session. Open it again to go on");
        }
    }

    /// The conversation can't be told any more: the connection is over.
    pub fn lose(&self, why: &str) {
        self.lock().broken.get_or_insert_with(|| why.to_owned());
        self.lost.notify_one();
    }

    /// Everything is over, since `why`: it is settled. How it ended.
    fn over(self: &Arc<Self>, why: String) -> Ended {
        let mut failure = transport_failure(why);
        failure.native_code = Some(Failure::PROCESS_EXITED.to_owned());
        let failure = (!self.lock().closing).then_some(failure);
        self.update(|state| state.settle(failure.clone()));
        failure.map_or(Ended::Closed, Ended::ByItself)
    }

    // -- what is asked for

    async fn run_task(self: Arc<Self>, task: Task) {
        match task {
            Task::Follow { session } => self.follow(&session).await,
            Task::Unfollow { session } => {
                // What still comes of it changes nothing.
                let _ = self.api.unfollow(&session).await;
            }
            Task::StopAgain => self.stop_again().await,
            Task::PauseGoal => {
                if let Err(error) = self.pause_goal().await {
                    tracing::warn!(
                        target: "codeg_lib::drivers::zcode::session",
                        %error,
                        "ZCode didn't pause a goal the user stopped"
                    );
                }
            }
            Task::LookAgain => self.look_again().await,
            Task::AwaitGoal => {
                let is_there = |state: &Conversation| !state.goal_starts;
                if !self.wait_until(GOAL_WAIT, is_there).await {
                    self.update(|state| state.goal_settled().into_iter().collect());
                }
            }
        }
    }

    /// Hear of `session`, from where it was read to. Without that there is no
    /// telling what becomes of it.
    async fn follow(self: &Arc<Self>, session: &str) {
        let mut tries = 0;
        while tries < TRIES && !self.lock().is_gone() {
            let since = {
                let mut state = self.lock();
                state.rows_of(session).and_then(|rows| rows.goes_on_from().cloned())
            };
            match self.api.follow(session, since.as_ref()).await {
                // The process is gone, and the actor hears of that.
                Ok(()) | Err(ApiError::NotSent(_)) => return,
                Err(error) => not_told(&error),
            }
            tries += 1;
            tokio::time::sleep(RETRY_PAUSE).await;
        }
        self.give_up(session);
    }

    /// Read the rows of `session` before `before`, and older ones for as long as
    /// they are needed.
    async fn read_pages(self: Arc<Self>, session: String, mut before: RowId) {
        let mut tries = 0;
        while tries < TRIES && !self.lock().is_gone() {
            let next = match self.api.rows_page(&session, before, PAGE_ROWS).await {
                Ok(page) => self.hear(&session, |rows| rows.fill(before, page)),
                Err(ApiError::NotSent(_)) => return,
                Err(error) => {
                    not_told(&error);
                    Some(before)
                }
            };
            match next {
                None => return,
                Some(next) if next != before => {
                    before = next;
                    tries = 0;
                }
                // It doesn't fit yet: the frames are behind, or are new ones.
                Some(_) => {
                    tries += 1;
                    tokio::time::sleep(RETRY_PAUSE).await;
                }
            }
        }
        self.give_up(&session);
    }

    /// What `found` finds in the conversation. For as long as that is nothing,
    /// older rows are read, until there are none.
    pub async fn find<T>(
        self: &Arc<Self>,
        found: impl Fn(&Conversation) -> Option<T>,
    ) -> ApiResult<Option<T>> {
        let mut tries = 0;
        loop {
            let before = {
                let state = self.lock();
                if let Some(found) = found(&state) {
                    return Ok(Some(found));
                }
                if state.rows.is_caught_up() && state.rows.older_before().is_none() {
                    return Ok(None);
                }
                state.rows.older_before()
            };
            let mut error = None;
            if let Some(before) = before {
                match self.api.rows_page(&self.session, before, PAGE_ROWS).await {
                    Ok(page) => {
                        self.hear(&self.session, |rows| rows.fill(before, page));
                        if self.lock().rows.older_before() != Some(before) {
                            tries = 0;
                            continue;
                        }
                    }
                    Err(failed) => error = Some(failed),
                }
            }
            tries += 1;
            if tries == TRIES || self.lock().is_gone() {
                let why = "ZCode didn't give the older messages of this session";
                return Err(error.unwrap_or_else(|| ApiError::Unclear(why.to_owned())));
            }
            tokio::time::sleep(RETRY_PAUSE).await;
        }
    }

    /// ZCode doesn't give what is missing of `session`.
    fn give_up(self: &Arc<Self>, session: &str) {
        if session == self.session {
            self.lose("ZCode didn't say what happened in this session. Open it again to go on");
            return;
        }
        self.update(|state| {
            let agent = state.agents.remove(session);
            let session = session.to_owned();
            agent.map(|_| Effect::Task(Task::Unfollow { session })).into_iter().collect()
        });
    }

    /// The next frame of `session` can't be read. It is asked for again at once,
    /// and not for ever.
    fn missed(self: &Arc<Self>, session: &str) {
        let misses = self.lock().rows_of(session).map_or(0, |rows| rows.misses());
        if misses < TRIES {
            self.hear(session, Rows::miss);
        } else {
            self.give_up(session);
        }
    }

    fn frame(self: &Arc<Self>, frame: Frame) {
        let session = frame.session.clone();
        if let Some(before) = self.hear(&session, |rows| rows.apply(frame)) {
            tokio::spawn(Arc::clone(self).read_pages(session, before));
        }
    }
}

fn not_told(error: &ApiError) {
    tracing::warn!(
        target: "codeg_lib::drivers::zcode::session",
        %error,
        "ZCode didn't tell what is missing of a conversation; it is asked again"
    );
}

/// Read what ZCode says until there is nothing more to hear.
pub async fn run_actor(
    shared: Arc<Shared>,
    mut inbound: mpsc::UnboundedReceiver<Inbound>,
    ended: watch::Sender<Option<Ended>>,
) {
    let why = loop {
        let message = tokio::select! {
            biased;
            () = shared.lost.notified() => {
                let why = shared.lock().broken.clone();
                break why.unwrap_or_default();
            }
            message = inbound.recv() => message,
        };
        match message {
            Some(Inbound::Frame(frame)) => shared.frame(frame),
            Some(Inbound::Missed { session }) => shared.missed(&session),
            Some(Inbound::Lifecycle(news)) => shared.lifecycle(&news),
            Some(Inbound::Exited(report)) => break report.describe(),
            // Codeg let go of the server.
            None => break ExitReport::default().describe(),
        }
    };
    let how = shared.over(why);
    tracing::debug!(target: "codeg_lib::drivers::zcode::session", ?how, "the connection is over");
    // Told only once everything it settled is delivered.
    ended.send_replace(Some(how));
}
