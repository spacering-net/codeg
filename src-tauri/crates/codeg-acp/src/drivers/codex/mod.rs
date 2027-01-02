//! Codex `app-server` driver (DESIGN §3.1, §16.3).
//!
//! Codeg speaks Codex's own app-server protocol (JSON-RPC over JSONL stdio,
//! no `jsonrpc` field), not ACP:
//!
//! - [`types`]: the wire types, hand-written from the 0.177.4-exp schema and
//!   checked against the 0.179.0 recordings. Open enums and unions keep
//!   what this build doesn't know as `Unknown`.
//! - [`transport`]: one process, its resident reader, request correlation,
//!   per-thread routing and child buffering.
//! - [`pool`]: one process per key, generations and drain, the `-c`
//!   whitelist.
//! - [`session`], [`turn`], [`items`]: threads, turns and items (task D2).
//! - [`goal`]: the thread's goal, as the items history shows for it.
//! - [`commands`]: the slash commands, which the app-server leaves to its
//!   client (task G1).
//! - [`requests`], [`options`], [`limits`], [`auth`], [`trust`]: approvals,
//!   options, failures, sign-in and folder trust (task D3).
//!
//! # The driver
//!
//! [`CodexDriver`] holds a pool lease for its launch and one Codex thread,
//! the session's root: `thread/start` (new) or `thread/resume` (resume,
//! load). It claims the root thread's frames on the lease's transport, and
//! each sub-agent thread's as the root announces it; a task per thread reads
//! them in order. Under the session lock a frame becomes what to deliver
//! (item events, turn facts, requests to open); that is delivered after the
//! lock is released, in order, one delivery at a time, and never once
//! `close` returned.
//!
//! `close` refuses what is still pending natively (the broker withdraws it
//! on Codeg's side), stops what still runs as [`AgentDriver::cancel_all`] does
//! (Codex works on in a thread nobody is subscribed to, and only an idle one is
//! unloaded), unsubscribes the root thread and waits for its `thread/closed`,
//! releases the lease and closes the pool's idle servers. Each wait is bounded.
//! A child's `thread/closed` only means Codex unloaded it.
//!
//! **Stop.** `turn/interrupt` ends the turn but not the command it waits on:
//! Codex 0.179.0 keeps a started process as a background terminal. So the
//! processes of the stopped turn's commands are terminated right after it,
//! and end `cancelled`. A command already in the background runs on
//! ([`items`]), unless the user stops everything
//! ([`AgentDriver::cancel_all`]). Codex leaves the sub-agents of an
//! interrupted turn working too, so each one's running turn is stopped the
//! same way, and one that starts for a stopped turn (`rootTurnId`) as it
//! starts. A command whose start left its process out is looked up in the
//! thread's running ones.
//! When Codex doesn't answer the interrupt, or the start of the turn, and the
//! process is this session's alone, the process is ended with the session
//! ([`ServerLease::reserve`]) and the host opens the thread on a new one. On a
//! shared process the turn stays open: either it still ends, or the process
//! hangs and every session on it hears that ([`pool`], "Hang").
//!
//! **What a sub-agent asks** waits for its answer whatever becomes of the
//! root's turn. Only Codex's word that the sub-agent's own turn is over, or
//! that its thread rests, takes it away.
//!
//! **Background.** A command the root's turn leaves running shows as a
//! background task, by which the user stops it ([`items`], "Background").
//! Codex says nothing about it until it ends, so its running commands are
//! listed when a turn leaves one, when a thread is reopened (the server may
//! still run some), and every [`LOOK_UP_AGAIN`] while one runs. A sub-agent's
//! are not shown. Once one ends by itself, the agent is told and goes on
//! (`ended`).
//!
//! **A turn whose end went missing.** The thread goes idle as a turn ends. One
//! still open [`turn::IDLE_GRACE`] later may have ended in a frame Codeg
//! couldn't read, so Codex is asked about that turn ([`Inner::look_up_end`]),
//! a sub-agent's as well.
//! Only its own word that the turn is over ends it: not a failed read, and
//! nothing about any other turn.
//!
//! **Next prompt** ([`suggestions`]). Once the user's turn has ended well,
//! Codex is asked what they are likely to say next, unless they turned that off.
//!
//! **Fork.** On success the root thread is the fork, opened with what the
//! parent ran with; items, turns and requests start over, as on a resume.
//! The parent's tasks end before the switch, so nothing of it is read as the
//! fork's, and it is unsubscribed. Until the fork is there, and when it
//! fails, the parent stays as it is. A fork or rewind may name any item
//! history has of the thread, a fork's inherited ones included: Codex keeps
//! their turn ids.
//!
//! **Exit** ([`AgentDriver::exited`]). The app-server process ending by
//! itself, or because it hangs (pooled: every session on it), settles the
//! root's open turns and requests, delivers that, then reports the
//! transport's close as the session's failure. A process that ends before a
//! thread is open is reported from a watch on the transport. Only the
//! transport ending counts: never a `thread/closed`, which may be the late
//! echo of the driver's own unsubscribe (Codex unloads a thread Codeg
//! subscribed to only when asked).

pub mod auth;
pub mod commands;
mod ended;
pub mod goal;
pub mod items;
pub mod limits;
pub mod options;
pub mod pool;
pub mod requests;
pub mod session;
pub mod suggestions;
pub mod transport;
pub mod trust;
pub mod turn;
pub mod types;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use codeg_history::acp::agent_mentions::EndedCommand;
use codeg_protocol::agent::{
    AgentEvent, CancelCause, ConfigOption, ContextUsage, DispatchOutcome, Failure, FailureClass,
    GoalAction, InitialOptionOutcome, InitialOptionResult, ItemId, ItemStatus, NoticeSeverity,
    OptionValue, Request, RequestAnswer, RequestId, ResolvedLaunch, RetryStatus, RewindSupport,
    SessionCapabilities, SessionPatch, SetterOutcome, SteerOutcome, StopReason, TurnId,
    UserMessageSource,
};
use codeg_protocol::models::agent::AgentType;
use futures::future::join_all;
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use self::auth::InEffect;
use self::ended::EndedCommands;
use self::goal::GoalCards;
use self::items::{ChildRun, ItemCx, Items, StoppedCommands, Terminal};
use self::limits::LimitCx;
use self::options::{Effective, OptionApply as NativeApply, OptionSources, Overrides};
use self::pool::{CodexPool, PoolConfig, ServerLease};
use self::requests::{Opened, Refusal, RequestCx};
use self::session::{Settings, SplitLaunch, ThreadDefaults};
use self::suggestions::Suggestions;
use self::transport::{
    CodexTransport, EventKind, InboundRequest, RequestError, ThreadSubscription, TransportClosed,
};
use self::turn::{Dispatching, Echo, NativeTurn, Owner, Turns};
use self::types::{
    AgentMessageItem, CollabAgentTool, CollaborationModeList, ConfigOverrides, ConfigRead,
    ConfigReadParams, ConfigReadResponse, ConfigRequirementsRead, Empty,
    GetAccountRateLimitsResponse, McpServerStartupState, Model, ModelList, ModelListParams,
    PlanItem, RequestId as RpcId, ServerNotification, ThreadCompactStart, ThreadFork,
    ThreadForkParams, ThreadGoal, ThreadGoalClear, ThreadGoalClearParams, ThreadGoalGet,
    ThreadGoalSet, ThreadGoalSetParams, ThreadGoalStatus, ThreadIdParams, ThreadItem, ThreadRead,
    ThreadReadParams, ThreadResume, ThreadResumeParams, ThreadRevert, ThreadRevertParams,
    ThreadSample, ThreadSetName, ThreadSetNameParams, ThreadSettingsUpdate,
    ThreadSettingsUpdateParams, ThreadStart, ThreadStartParams, ThreadStatus, ThreadTokenUsage,
    ThreadUnsubscribe, ThreadUnsubscribeStatus, TurnError, TurnInterrupt, TurnInterruptParams,
    TurnStart, TurnStartParams, TurnStatus, TurnSteer, TurnSteerParams, UserInput, UserMessageItem,
};
use crate::acp::error::SOURCE_NOT_IN_EFFECT;
use crate::agents::catalog;
use crate::agents::resolver::codex_runs_on;
use crate::driver::{
    AgentDriver, Compacting, Dispatch, DispatchUpdate, DriverContext, DriverError, DriverFactory,
    Fence, Forked, Forking, Goals, Initialized, OpenSession, ResumeSession, Rewinding,
    SessionOpened, Steering, StopVerdict, TaskControl, TrustDecision, TurnEnd,
};
use crate::drivers::unknown::Unknowns;
use crate::drivers::{error_output, safety_checks};

/// How long `close` waits for what it stopped to end, and how often it looks.
const STOP_WAIT: Duration = Duration::from_secs(2);
const STOP_POLL: Duration = Duration::from_millis(100);
/// How long `close` waits for `thread/unsubscribe`'s answer, then for the
/// root's `thread/closed`. Both are bounded: close must return promptly.
const UNSUBSCRIBE_WAIT: Duration = Duration::from_secs(2);
const THREAD_CLOSED_WAIT: Duration = Duration::from_secs(2);
/// How long `close` waits for an app-server that is being ended: longer than
/// its shutdown policy takes ([`transport::SHUTDOWN_POLICY`]).
const SERVER_GONE_WAIT: Duration = Duration::from_secs(10);
/// How long each option source (`model/list`, `config/read`, …) may take.
const QUERY_WAIT: Duration = Duration::from_secs(10);
/// `thread/backgroundTerminals/list` pages read at most.
const TERMINAL_PAGES: usize = 20;
/// How often a command in the background is looked up again: before the hour
/// without news after which it no longer keeps its session open
/// (`background_keepalive_max_age`).
const LOOK_UP_AGAIN: Duration = Duration::from_secs(50 * 60);
/// `model/list` pages read at most.
const MODEL_PAGES: usize = 20;
/// Stops a running command by its process, a turn's or a background one (no
/// typed marker in D1's types).
pub const TERMINATE_BACKGROUND: &str = "thread/backgroundTerminals/terminate";
/// The thread's running commands, with their processes.
pub const LIST_BACKGROUND: &str = "thread/backgroundTerminals/list";

/// The capabilities this driver declares: the catalog's, with `rewind`
/// narrowed to the conversation (`thread/revert` restores no files).
pub fn declared_caps() -> SessionCapabilities {
    let mut caps = catalog::static_caps(AgentType::Codex);
    if caps.rewind == RewindSupport::Files {
        caps.rewind = RewindSupport::Conversation;
    }
    caps
}

/// The Codex driver kind, over one shared [`CodexPool`].
#[derive(Debug, Clone)]
pub struct CodexFactory {
    pool: CodexPool,
}

impl CodexFactory {
    pub fn new(pool: CodexPool) -> Self {
        Self { pool }
    }

    /// The pool its drivers lease servers from.
    pub fn pool(&self) -> &CodexPool {
        &self.pool
    }
}

#[async_trait]
impl DriverFactory for CodexFactory {
    fn declared(&self) -> SessionCapabilities {
        declared_caps()
    }

    async fn create(
        &self,
        fence: Fence,
        launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        let split = session::split_launch(&launch);
        let lease = self
            .pool
            .acquire(&split.launch)
            .await
            .map_err(|error| DriverError::failed(limits::pool_failure(&error)))?;
        Ok(Arc::new(CodexDriver::new(
            fence,
            ctx,
            self.pool.clone(),
            lease,
            split,
        )))
    }
}

/// The Codex driver factory, with a shared pool ([`PoolConfig::default`]).
pub fn factory() -> Arc<dyn DriverFactory> {
    Arc::new(CodexFactory::new(CodexPool::new(PoolConfig::default())))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// State.
// ---------------------------------------------------------------------------

/// Something to deliver once the session lock is released.
#[derive(Debug)]
enum Out {
    Emit(AgentEvent),
    /// Whether the root's goal runs.
    GoalRuns(bool),
    Ended(TurnEnd),
    Update(DispatchUpdate),
    SteerConsumed(String),
    Open(Request),
    Withdraw(RequestId, CancelCause),
}

/// The root thread, once open.
#[derive(Debug, Clone)]
struct ThreadInfo {
    id: String,
    cwd: String,
    /// The per-thread `config` it was opened with (forks send it again).
    config: ConfigOverrides,
    /// Codeg's additions to its system prompt (forks send them again).
    instructions: Option<String>,
}

/// A sub-agent thread: the card its items hang under.
#[derive(Debug, Clone)]
struct Child {
    parent_item: ItemId,
    turn_id: Option<TurnId>,
    /// Whether it runs everything unasked. It keeps the policy of the turn
    /// that loaded it, whatever is chosen for the root later; `None` while it
    /// is unloaded.
    full_access: Option<bool>,
    /// Its native turn that runs now: what a stop interrupts.
    running: Option<String>,
    /// Its turns whose failure is told, and whether with Codex's reason; one
    /// can end again in a resync, which may be the first to have it.
    failed: HashMap<String, bool>,
    /// How long each of its ended turns took.
    took_ms: HashMap<String, u64>,
    /// The task that stands for it since the root's turn ended without it.
    task: Option<ItemId>,
    /// The newest stop of one of its turns, unless Codex refused it.
    stop: Option<ChildStop>,
}

/// The one interrupt of a sub-agent's turn: every stop of the turn waits for
/// its answer.
#[derive(Debug, Clone)]
struct ChildStop {
    native: String,
    /// Whether Codex did it, once it said so.
    answer: watch::Receiver<Option<bool>>,
    /// The thread was unloaded before that: the answer says what it means.
    unloaded: bool,
}

/// A stop of a turn, to be carried out ([`Inner::interrupt`]).
struct TurnStop {
    thread: String,
    native: String,
    commands: StoppedCommands,
    interrupt: Interrupt,
}

enum Interrupt {
    /// To be sent, and its answer told to the stops that come meanwhile.
    Send(watch::Sender<Option<bool>>),
    /// An earlier stop sent it: its answer is this one's as well.
    Sent(watch::Receiver<Option<bool>>),
}

/// A request open in the broker.
struct OpenRequest {
    pending: requests::Pending,
    thread: String,
    turn_id: Option<TurnId>,
    outlives_turn: bool,
    /// The sub-agent's native turn that waits on it, and takes it along when
    /// it ends.
    child_turn: Option<String>,
}

struct State {
    /// `close` returned (or is returning): nothing more is delivered.
    closed: bool,
    /// `close` began: new server requests are refused.
    closing: bool,
    /// The root thread's id, from the moment it is claimed.
    root: Option<String>,
    thread: Option<ThreadInfo>,
    items: Items,
    goal: GoalCards,
    turns: Turns,
    children: HashMap<String, Child>,
    requests: HashMap<RequestId, OpenRequest>,
    overrides: Overrides,
    sources: OptionSources,
    context_window: Option<u64>,
    /// The thread's tokens as Codex last reported them (`/status`).
    usage: Option<ThreadTokenUsage>,
    /// The plan the native turn (the first) proposed, reviewed once it ends.
    plan: Option<(String, PlanItem)>,
    /// A resume is in flight: renames wait for it.
    resuming: bool,
    deferred_name: Option<String>,
    /// Turns being listed for their provisional message ids.
    listing: HashSet<(String, String)>,
    /// Commands were left running: Codex has to be asked about them.
    look_up: bool,
    /// How often that was begun: the newest goes on asking.
    look_ups: u64,
    ended: EndedCommands,
    suggestions: Suggestions,
    /// The session ended by itself: reported once what is in `out` was
    /// delivered ([`Inner::on_event`]).
    exit: Option<Failure>,
    out: Vec<Out>,
}

impl State {
    fn emit(&mut self, event: AgentEvent) {
        self.out.push(Out::Emit(event));
    }

    fn emit_all(&mut self, events: Vec<AgentEvent>) {
        self.out.extend(events.into_iter().map(Out::Emit));
    }

    fn patch(&mut self, patch: SessionPatch) {
        self.emit(AgentEvent::SessionPatch {
            patch: Box::new(patch),
        });
    }

    fn is_root(&self, thread: &str) -> bool {
        self.root.as_deref() == Some(thread)
    }

    /// Whether `thread` is the session's: its root or a sub-agent's. Not a
    /// fork's parent, once the fork took its place.
    fn follows(&self, thread: &str) -> bool {
        self.is_root(thread) || self.children.contains_key(thread)
    }

    /// The fork `thread` takes the root's place: what the parent left is
    /// forgotten. Returns the requests it had open.
    fn replace_root(&mut self, thread: ThreadInfo, effective: Effective) -> Vec<OpenRequest> {
        self.items = Items::new(self.items.segment());
        self.items.set_cwd(thread.cwd.clone());
        self.goal = GoalCards::default();
        self.turns = Turns::default();
        self.children.clear();
        self.listing.clear();
        self.context_window = None;
        self.usage = None;
        self.plan = None;
        self.ended.clear();
        self.out.clear();
        self.went_on();
        self.root = Some(thread.id.clone());
        self.thread = Some(thread);
        self.sources.effective = Some(effective);
        // It was opened with the chosen mode.
        self.overrides.settings_sent();
        self.reconcile();
        self.requests.drain().map(|(_, open)| open).collect()
    }

    /// The turn of `thread` that holds `item`, sent by the driver or only in
    /// history.
    fn native_turn(&self, thread: &str, item: &ItemId) -> Result<String, DriverError> {
        let Some(turn) = self.items.native_turn_of(thread, item) else {
            return Err(requests::invalid_input(format!(
                "no turn of this Codex thread holds {item}"
            )));
        };
        if items::is_counted_turn(&turn) {
            return Err(requests::invalid_input(
                "this turn was saved by an old Codex version without an id, so Codex can't go \
                 back to it",
            ));
        }
        Ok(turn)
    }

    fn settings(&self) -> Settings {
        Settings::of(&self.overrides, &self.sources)
    }

    fn options(&self) -> Vec<ConfigOption> {
        options::catalog(&self.sources, &self.overrides)
    }

    /// Drop stored choices the sources no longer allow (D3's
    /// `Overrides::reconcile`).
    fn reconcile(&mut self) {
        let _ = self.overrides.reconcile(&self.sources);
    }

    /// The model a native turn runs (a model-scoped limit names it).
    fn model_of(&self, native: Option<&str>) -> Option<String> {
        native
            .and_then(|native| self.turns.get(native))
            .and_then(|turn| turn.settings.model.clone())
            .or_else(|| {
                self.sources
                    .effective
                    .as_ref()
                    .and_then(|effective| effective.model.clone())
            })
    }

    /// The model the thread runs now: the one chosen for the next turn,
    /// else the newest turn's, else what Codex reported when it opened.
    fn current_model(&self) -> Option<String> {
        self.settings()
            .model
            .or_else(|| self.turns.latest_model())
            .or_else(|| self.model_of(None))
    }

    /// The root's turn `native` runs in a context of `window` tokens: its
    /// model's choice says so. A turn that didn't run here (a resume repeats
    /// the last usage) may have had another model.
    fn window_reported(&mut self, native: Option<&str>, window: u64) {
        let Some(native) = native.filter(|native| self.turns.get(native).is_some()) else {
            return;
        };
        let Some(model) = self.model_of(Some(native)) else {
            return;
        };
        if window == 0 || self.sources.windows.get(&model) == Some(&window) {
            return;
        }
        let shown = self.options();
        self.sources.windows.insert(model, window);
        let options = self.options();
        if options != shown {
            self.patch(SessionPatch {
                options: Some(options),
                ..SessionPatch::default()
            });
        }
    }

    /// The root's goal is `goal` now, as its turn `native` (else the one
    /// that runs) goes.
    fn goal_told(&mut self, native: Option<&str>, goal: Option<&ThreadGoal>) {
        let Some(thread) = self.root.clone() else {
            return;
        };
        let turn = match native {
            Some(native) => self.turns.turn_ref(native),
            None => self.turns.active().and_then(|turn| turn.turn.clone()),
        };
        let turn_id = turn.map(|turn| turn.turn_id);
        let segment = self.items.segment();
        let told = self.goal.told(segment, &thread, turn_id, goal);
        self.emit_all(told.into_iter().collect());
        self.out.extend(self.goal.news().map(Out::GoalRuns));
    }

    /// The contract turn that runs now.
    fn active_turn_id(&self) -> Option<TurnId> {
        let turn = self.turns.active()?.turn.as_ref()?;
        Some(turn.turn_id.clone())
    }

    /// Where a frame of `thread`'s turn `native` belongs.
    fn cx<'a>(&self, thread: &'a str, native: &'a str) -> ItemCx<'a> {
        let mut cx = ItemCx::new(thread, native, None);
        if self.is_root(thread) {
            cx.turn_id = self.turns.turn_ref(native).map(|turn| turn.turn_id);
        } else if let Some(child) = self.children.get(thread) {
            cx.turn_id = child.turn_id.clone();
            cx.parent_id = Some(child.parent_item.clone());
        }
        cx
    }

    /// End the root's native turn `native` with `stop`: settle its items,
    /// clear a retry status, and report the end once.
    fn finish_turn(&mut self, native: &str, stop: StopReason, failure: Option<Failure>) {
        let Some(thread) = self.root.clone() else {
            return;
        };
        // `close` ends what runs in the background itself.
        if !self.closing {
            let left = self.items.leave_running(&thread, native);
            self.look_up |= !left.is_empty();
            self.emit_all(left);
            self.leave_children();
        }
        let settled = self
            .items
            .settle_turn(&thread, native, turn::settle_status(stop));
        self.emit_all(settled);
        let retrying = self.turns.get(native).is_some_and(|turn| turn.retrying);
        let Some(ended) = self.turns.end(native) else {
            return;
        };
        if retrying {
            self.patch(SessionPatch {
                retry: Some(None),
                ..SessionPatch::default()
            });
        }
        self.turns.keep_end(native, stop, failure.clone());
        if let Some(turn) = ended {
            // The broker withdraws the turn's turn-scoped requests itself.
            self.requests.retain(|_, open| {
                open.outlives_turn || open.turn_id.as_ref() != Some(&turn.turn_id)
            });
            self.out.push(Out::Ended(TurnEnd {
                turn,
                stop_reason: stop,
                failure,
            }));
        }
    }

    /// A `turn/completed` (or a listed terminal turn) of the root; `error`
    /// is its error, classified.
    fn complete_turn(&mut self, native: &str, status: &TurnStatus, error: Option<Failure>) {
        let (stop, failure) = turn::stop_of(status, error, self.turns.get(native));
        // Its reply shows no trace of the failure (one cut off at the output
        // token limit just stops), so the transcript says it.
        let open = self.turns.get(native).is_some_and(|turn| !turn.ended);
        let sent = self.turns.get(native).is_some_and(|turn| turn.op_id.is_some());
        let well = stop == StopReason::EndTurn && failure.is_none();
        if let (TurnStatus::Failed, true, Some(failure)) = (status, open, &failure) {
            if let Some(thread) = self.root.clone() {
                let event = self.items.turn_failed(&self.cx(&thread, native), failure.clone());
                self.emit(event);
            }
        }
        self.finish_turn(native, stop, failure);
        if open && well && !self.root_asks() {
            let at_work = self.children.values().any(|child| child.running.is_some());
            self.suggestions.turn_ended(native, sent, at_work);
        }
    }

    /// The thread goes on, or goes back: a next prompt offered so far is
    /// taken back, and an answer still to come is late.
    fn went_on(&mut self) {
        if self.suggestions.went_on() {
            self.patch(SessionPatch {
                prompt_suggestion: Some(None),
                ..SessionPatch::default()
            });
        }
    }

    /// A sub-agent's turn began. Whether the user already stopped the root's
    /// turn it works for, so that it has to stop too.
    fn child_turn_started(&mut self, thread: &str, turn: &types::Turn) -> bool {
        if let Some(child) = self.children.get_mut(thread) {
            child.running = Some(turn.id.clone());
            let working = self.items.child_run(&child.parent_item, ChildRun::WORKING);
            self.emit_all(working);
        }
        let stopped = match (&self.root, &turn.root_turn_id) {
            (Some(root), Some(root_turn)) => self.items.is_stopped(root, root_turn),
            _ => false,
        };
        if !stopped && self.turns.open().is_empty() {
            self.leave_children();
        }
        stopped
    }

    /// The root's turn ends, or none runs: each sub-agent at work, and not
    /// being stopped, gets a task that says so and by which it is stopped.
    fn leave_children(&mut self) {
        let mut tasks = Vec::new();
        for (thread, child) in &mut self.children {
            let Some(native) = child.running.as_deref().filter(|_| child.task.is_none()) else {
                continue;
            };
            if !self.items.is_stopped(thread, native) {
                let task = self.items.child_task(thread, native, &child.parent_item);
                child.task = Some(task.id.clone());
                tasks.push(task);
            }
        }
        tasks.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        for item in tasks {
            self.emit(AgentEvent::ItemUpsert { item });
        }
    }

    /// The sub-agents at work: thread and native turn.
    fn running_children(&self) -> Vec<(String, String)> {
        self.children
            .iter()
            .filter_map(|(thread, child)| Some((thread.clone(), child.running.clone()?)))
            .collect()
    }

    /// Whether `thread`, the root or a sub-agent's, runs everything unasked.
    fn full_access(&self, thread: &str) -> bool {
        if self.is_root(thread) {
            return options::full_access(&self.sources, &self.overrides);
        }
        let child = self.children.get(thread);
        child.is_some_and(|child| child.full_access == Some(true))
    }

    /// The native turn the sub-agent `thread` runs now.
    fn running_child(&self, thread: &str) -> Option<String> {
        self.children.get(thread)?.running.clone()
    }

    /// Whether a turn runs or is about to, the root's or a sub-agent's.
    fn works(&self) -> bool {
        let unnamed = |dispatch: &Dispatching| dispatch.native.is_none();
        !self.turns.open().is_empty()
            || self.turns.dispatching.iter().any(unnamed)
            || self.children.values().any(|child| child.running.is_some())
    }

    /// A `turn/completed` (or a listed terminal turn) of a sub-agent, which
    /// has no contract turn; `error` is its error, classified.
    fn complete_child_turn(&mut self, thread: &str, turn: &types::Turn, error: Option<Failure>) {
        let native = turn.id.as_str();
        self.withdraw(CancelCause::TurnEnded, |open| {
            open.thread == thread && open.child_turn.as_deref() == Some(native)
        });
        if turn.status == TurnStatus::Completed {
            // It was done before a stop got to it.
            self.items.not_stopped(thread, native);
        }
        let explained = error.is_some();
        let (stop, failure) = turn::stop_of(&turn.status, error, None);
        let took = turn.duration_ms.and_then(|ms| u64::try_from(ms).ok());
        if let (Some(child), Some(took)) = (self.children.get_mut(thread), took) {
            child.took_ms.insert(native.to_owned(), took);
        }
        let untold = failure.is_some()
            && self.children.get_mut(thread).is_some_and(|child| {
                let told = child.failed.get(native).copied();
                let news = told.is_none() || (explained && told == Some(false));
                if news {
                    child.failed.insert(native.to_owned(), explained);
                }
                news
            });
        if let (true, Some(failure)) = (untold, failure) {
            let event = self.items.turn_failed(&self.cx(thread, native), failure);
            self.emit(event);
        }
        self.settle_child_turn(thread, native, stop);
    }

    /// Settle the items of a sub-agent's turn that ended with `stop`, and,
    /// when no other runs, its card and task.
    fn settle_child_turn(&mut self, thread: &str, native: &str, stop: StopReason) {
        let settled = self
            .items
            .settle_turn(thread, native, turn::settle_status(stop));
        self.emit_all(settled);
        let Some(child) = self.children.get_mut(thread) else {
            return;
        };
        let ran = child.running.as_deref() == Some(native);
        if ran {
            child.running = None;
        }
        let known = stop != StopReason::Other;
        if child.running.is_some() || !(ran || known) {
            return;
        }
        let run = ChildRun {
            status: if known {
                turn::settle_status(stop)
            } else {
                ItemStatus::Completed
            },
            took_ms: (!child.took_ms.is_empty()).then(|| child.took_ms.values().sum()),
        };
        let mut over = self.items.child_run(&child.parent_item, run);
        over.extend(child.task.take().map(|task| AgentEvent::ItemClose {
            item_id: task,
            status: run.status,
        }));
        self.emit_all(over);
    }

    /// The sub-agent's `thread` was unloaded: nobody can answer what it asked.
    /// Only a thread at rest is, so the end of a turn that still runs was lost.
    /// Whether the user stopped it, Codex may be about to say.
    fn child_closed(&mut self, thread: &str) {
        self.withdraw(CancelCause::TurnEnded, |open| open.thread == thread);
        let Some(child) = self.children.get_mut(thread) else {
            return;
        };
        child.full_access = None;
        let Some(native) = child.running.clone() else {
            return;
        };
        let stop = child.stop.as_mut().filter(|stop| stop.native == native);
        match stop.filter(|stop| stop.answer.borrow().is_none()) {
            Some(unanswered) => unanswered.unloaded = true,
            None => self.child_unloaded(thread, &native),
        }
    }

    /// The sub-agent's turn `native` ended with its thread.
    fn child_unloaded(&mut self, thread: &str, native: &str) {
        let stop = if self.items.is_stopped(thread, native) {
            StopReason::Cancelled
        } else {
            StopReason::Other
        };
        self.settle_child_turn(thread, native, stop);
    }

    /// The user stops `thread`'s turn `native`: it counts as stopped at once,
    /// with `all` what it left running too ([`Items::stop_turn`]).
    fn stop_turn(&mut self, thread: String, native: String, all: bool) -> TurnStop {
        let commands = self.items.stop_turn(&thread, &native, all);
        let interrupt = match self.children.get_mut(&thread) {
            None => Interrupt::Send(watch::channel(None).0),
            Some(child) => match child.stop.as_ref().filter(|stop| stop.native == native) {
                Some(stop) => Interrupt::Sent(stop.answer.clone()),
                None => {
                    let (tell, answer) = watch::channel(None);
                    child.stop = Some(ChildStop {
                        native: native.clone(),
                        answer,
                        unloaded: false,
                    });
                    Interrupt::Send(tell)
                }
            },
        };
        TurnStop {
            thread,
            native,
            commands,
            interrupt,
        }
    }

    /// Whether Codex `did` interrupt `thread`'s turn `native`; `None` when it
    /// is gone.
    fn stop_answered(&mut self, thread: &str, native: &str, did: Option<bool>) {
        if let (Some(turn), Some(_)) = (self.turns.get_mut(native), did) {
            turn.interrupting = false;
        }
        let Some(child) = self.children.get_mut(thread) else {
            return;
        };
        let Some(stop) = child.stop.as_ref().filter(|stop| stop.native == native) else {
            return;
        };
        let unloaded = stop.unloaded && child.running.as_deref() == Some(native);
        if did != Some(true) {
            child.stop = None;
        }
        if did == Some(false) {
            // Another stop may have counted it as stopped again.
            self.items.not_stopped(thread, native);
        }
        if unloaded {
            self.child_unloaded(thread, native);
        }
    }

    /// The sub-agents still at work end with the session.
    fn end_children(&mut self, stop: StopReason) {
        for (thread, native) in self.running_children() {
            self.settle_child_turn(&thread, &native, stop);
        }
    }

    /// End every open turn of the root.
    fn finish_open_turns(&mut self, stop: StopReason, failure: Option<Failure>) {
        for native in self.turns.open() {
            self.finish_turn(&native, stop, failure.clone());
        }
    }

    /// The root is gone (the process went, the thread was unloaded): its open
    /// turns fail with `failure`, and its sub-agents and commands end.
    fn root_gone(&mut self, failure: Failure) {
        self.end_children(StopReason::Error);
        self.finish_open_turns(StopReason::Error, Some(failure));
        let ended = self.items.end_background();
        self.emit_all(ended);
        self.ended.clear();
        self.look_up = false;
    }

    /// The user goes on without answering a plan review: it goes.
    fn withdraw_plan_review(&mut self) {
        self.withdraw(CancelCause::AgentWithdrew, |open| open.pending.is_plan_review());
    }

    /// Withdraw the open requests that are `over`.
    fn withdraw(&mut self, cause: CancelCause, over: impl Fn(&OpenRequest) -> bool) {
        let ids: Vec<RequestId> = self
            .requests
            .iter()
            .filter(|(_, open)| over(open))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.requests.remove(&id);
            self.out.push(Out::Withdraw(id, cause));
        }
    }

    /// Whether the user is asked something the root goes on with: not what a
    /// sub-agent asks.
    fn root_asks(&self) -> bool {
        self.requests.values().any(|open| open.child_turn.is_none())
    }

    /// Whether a server request of the contract turn `turn_id` waits on the
    /// user.
    fn turn_has_request(&self, turn_id: &TurnId) -> bool {
        self.requests.values().any(|open| {
            open.pending.rpc_id().is_some() && open.turn_id.as_ref() == Some(turn_id)
        })
    }
}

// ---------------------------------------------------------------------------
// The driver.
// ---------------------------------------------------------------------------

/// One Codex session (see the module docs).
pub struct CodexDriver {
    inner: Arc<Inner>,
}

struct Inner {
    fence: Fence,
    ctx: DriverContext,
    pool: CodexPool,
    lease: Mutex<Option<ServerLease>>,
    transport: CodexTransport,
    /// The lease's app-server generation (request ids are keyed by it).
    generation: u64,
    version: Option<String>,
    /// Whether `thread/start` sends `disableImplicitProjectTrust` (the
    /// server takes it): Codeg's trust card decides the folder (§16.9).
    disable_implicit_trust: bool,
    /// The launch as the pool got it, and the thread-level `-c` pairs.
    split: SplitLaunch,
    /// Whether the user has Codeg allow the commands Codex asks about in Full
    /// Access.
    skips_safety_checks: bool,
    /// The launch's provider (D3's `limits::provider_of`).
    provider: String,
    /// Set once Codex has said it runs on the login ([`Inner::signed_out`]).
    signed_in: AtomicBool,
    unknown: Unknowns,
    connection_env: BTreeMap<String, String>,
    state: Mutex<State>,
    /// Held while delivering, so deliveries keep their order and `close`
    /// can wait for the last one.
    delivery: Mutex<()>,
    /// Cancelled by `close`: releases calls in flight and ends the thread
    /// tasks.
    shutdown: CancellationToken,
    /// Bumped on every prompt echo and turn bound to a dispatch, so `prompt`
    /// can wait for its own.
    echoes: watch::Sender<u64>,
    /// Set when the root thread's `thread/closed` came.
    root_closed: watch::Sender<bool>,
    /// The failure the session ended with by itself ([`AgentDriver::exited`]).
    exited: watch::Sender<Option<Failure>>,
    loops: Mutex<Vec<JoinHandle<()>>>,
}

impl CodexDriver {
    fn new(
        fence: Fence,
        ctx: DriverContext,
        pool: CodexPool,
        lease: ServerLease,
        split: SplitLaunch,
    ) -> Self {
        let transport = lease.transport().clone();
        error_output::share(&ctx.events, transport.stderr());
        let generation = lease.generation().id;
        let version = lease.handshake().version.as_ref().map(ToString::to_string);
        let disable_implicit_trust =
            trust::disable_implicit_trust(lease.handshake().version.as_ref());
        let connection_env = lease.connection_env().clone();
        let provider = limits::provider_of(&split.launch).to_owned();
        let unknown = Unknowns::new(&split.launch.instance);
        let skips_safety_checks = safety_checks::skipped(&split.launch);
        let state = State {
            closed: false,
            closing: false,
            root: None,
            thread: None,
            items: Items::new("s0"),
            goal: GoalCards::default(),
            turns: Turns::default(),
            children: HashMap::new(),
            requests: HashMap::new(),
            overrides: Overrides::default(),
            sources: OptionSources::default(),
            context_window: None,
            usage: None,
            plan: None,
            resuming: false,
            deferred_name: None,
            listing: HashSet::new(),
            look_up: false,
            look_ups: 0,
            ended: EndedCommands::default(),
            suggestions: Suggestions::default(),
            exit: None,
            out: Vec::new(),
        };
        let driver = Self {
            inner: Arc::new(Inner {
                fence,
                ctx,
                pool,
                lease: Mutex::new(Some(lease)),
                transport,
                generation,
                version,
                disable_implicit_trust,
                split,
                skips_safety_checks,
                provider,
                signed_in: AtomicBool::new(false),
                unknown,
                connection_env,
                state: Mutex::new(state),
                delivery: Mutex::new(()),
                shutdown: CancellationToken::new(),
                echoes: watch::channel(0).0,
                root_closed: watch::channel(false).0,
                exited: watch::channel(None).0,
                loops: Mutex::new(Vec::new()),
            }),
        };
        driver.inner.watch_process();
        driver
    }

    /// Rename the thread (`thread/name/set`); held back while a resume is
    /// in flight (or before a thread is open) and sent once it is done.
    pub async fn set_thread_name(&self, fence: Fence, name: &str) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let thread = {
            let mut state = inner.state();
            match (&state.thread, state.resuming) {
                (Some(thread), false) => thread.id.clone(),
                _ => {
                    state.deferred_name = Some(name.to_owned());
                    return Ok(());
                }
            }
        };
        inner.set_name(&thread, name).await
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    fn check(&self, fence: Fence) -> Result<(), DriverError> {
        if fence != self.fence {
            return Err(DriverError::StaleFence {
                current: self.fence,
                got: fence,
            });
        }
        if self.state().closed {
            return Err(DriverError::Closed);
        }
        Ok(())
    }

    fn root_thread(&self) -> Result<ThreadInfo, DriverError> {
        self.state()
            .thread
            .clone()
            .ok_or_else(|| requests::invalid_input("no Codex thread is open"))
    }

    /// What D3's `limits` classify a failure against: `rate_limits` are the
    /// transport's.
    fn limit_cx<'a>(
        &'a self,
        model: Option<&'a str>,
        rate_limits: Option<&'a GetAccountRateLimitsResponse>,
    ) -> LimitCx<'a> {
        LimitCx {
            binding: &self.split.launch.credential_binding,
            provider: &self.provider,
            model,
            rate_limits,
            now: Utc::now(),
        }
    }

    /// A turn's error, classified.
    fn classify_turn(
        &self,
        state: &State,
        native: &str,
        error: Option<&TurnError>,
    ) -> Option<Failure> {
        let error = error?;
        let model = state.model_of(Some(native));
        let rate_limits = self.transport.rate_limits();
        Some(limits::classify_turn_error(
            &self.limit_cx(model.as_deref(), rate_limits.as_ref()),
            error,
        ))
    }

    /// Run `future` unless `close` comes first (`None`).
    async fn guarded<F: Future>(&self, future: F) -> Option<F::Output> {
        tokio::select! {
            output = future => Some(output),
            () = self.shutdown.cancelled() => None,
        }
    }

    /// A call's result, a refusal as D3's `limits::request_failure` reads
    /// it.
    async fn call_ok<T, F>(&self, call: F) -> Result<T, DriverError>
    where
        F: Future<Output = Result<T, RequestError>>,
    {
        match self.guarded(call).await {
            None => Err(DriverError::Closed),
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(DriverError::failed(limits::request_failure(&error))),
        }
    }

    /// Why nothing may be sent: a login the user added isn't there, and Codex
    /// would send the message without one. Asked until it is, before a message
    /// starts a turn. When Codex can't say, the turn will.
    async fn signed_out(&self) -> Option<Failure> {
        if !auth::is_login(&self.split.launch) || self.signed_in.load(Ordering::Relaxed) {
            return None;
        }
        let asked = tokio::time::timeout(QUERY_WAIT, auth::in_effect(&self.transport));
        match self.guarded(asked).await? {
            Ok(Ok(InEffect::Key | InEffect::Nothing)) => Some(Failure::new(
                FailureClass::Auth,
                "Codex is not signed in to ChatGPT here. Sign in, then send the message again.",
            )),
            Ok(Ok(InEffect::Login(_) | InEffect::Other)) => {
                self.signed_in.store(true, Ordering::Relaxed);
                None
            }
            Ok(Err(_)) | Err(_) => None,
        }
    }

    /// Refuse a thread Codex opened on `provider` when that isn't what the
    /// launch runs on: its messages would go to another service, with that
    /// one's key. The thread is claimed by then, so `close` lets it go.
    fn check_provider(&self, provider: Option<&str>) -> Result<(), DriverError> {
        if codex_runs_on(&self.split.launch, provider) {
            return Ok(());
        }
        let mut failure = Failure::new(
            FailureClass::Request,
            format!(
                "Codex opened this conversation on the model provider {:?}, not on the one this \
                 connection runs on. Start a new conversation on this connection.",
                provider.unwrap_or_default()
            ),
        );
        failure.native_code = Some(SOURCE_NOT_IN_EFFECT.to_owned());
        Err(DriverError::failed(failure))
    }

    // -- delivery -------------------------------------------------------

    /// Deliver what the frames produced, in order. Never called with the
    /// session lock held.
    fn flush(&self) {
        let _delivery = lock(&self.delivery);
        loop {
            let batch = {
                let mut state = self.state();
                if state.closed {
                    state.out.clear();
                    return;
                }
                std::mem::take(&mut state.out)
            };
            if batch.is_empty() {
                return;
            }
            for out in batch {
                self.deliver(out);
            }
        }
    }

    fn deliver(&self, out: Out) {
        let fence = self.fence;
        match out {
            Out::Emit(event) => {
                self.ctx.events.emit(fence, event);
            }
            Out::GoalRuns(runs) => self.ctx.events.goal_runs(fence, runs),
            Out::Ended(end) => self.ctx.turns.turn_ended(fence, end),
            Out::Update(update) => self.ctx.turns.dispatch_update(fence, update),
            Out::SteerConsumed(op_id) => self.ctx.turns.steer_consumed(fence, &op_id),
            Out::Open(request) => {
                let request_id = request.request_id.clone();
                if !self.ctx.requests.open(fence, request) {
                    // Refused (stale, or open already): answer Codex now.
                    let open = self.state().requests.remove(&request_id);
                    if let Some(open) = open {
                        self.refuse(&open.pending);
                    }
                }
            }
            Out::Withdraw(request_id, cause) => {
                self.ctx.requests.withdraw(fence, &request_id, cause)
            }
        }
    }

    /// The native decline of a request nobody will answer.
    fn refuse(&self, pending: &requests::Pending) {
        let Some(rpc) = pending.rpc_id() else {
            return;
        };
        self.send_refusal(rpc, requests::refusal(pending));
    }

    /// Send `refusal` as the answer to the server request `rpc`.
    fn send_refusal(&self, rpc: &RpcId, refusal: Refusal) {
        let sent = match &refusal {
            Refusal::Respond(result) => self.transport.respond(rpc, result),
            Refusal::Error(error) => self.transport.respond_error(rpc, error),
            Refusal::Nothing => return,
        };
        if let Err(error) = sent {
            tracing::debug!(
                target: "codeg_lib::drivers::codex",
                "[codex] could not decline request {rpc}: {error}"
            );
        }
    }

    // -- threads --------------------------------------------------------

    /// Read `thread`'s frames on a task of its own.
    fn claim(self: &Arc<Self>, thread: &str) -> Result<(), DriverError> {
        let subscription = self.subscribe(thread)?;
        self.read_frames(subscription);
        Ok(())
    }

    fn subscribe(&self, thread: &str) -> Result<ThreadSubscription, DriverError> {
        self.transport
            .claim_thread(thread)
            .map_err(|error| requests::invalid_input(error.to_string()))
    }

    fn read_frames(self: &Arc<Self>, subscription: ThreadSubscription) {
        let task = tokio::spawn(run_thread(
            Arc::downgrade(self),
            subscription,
            self.shutdown.clone(),
        ));
        lock(&self.loops).push(task);
    }

    /// End the tasks that read the session's threads, and wait until they
    /// did: each lets its thread go, and handles no frame any more.
    async fn stop_reading(&self) {
        loop {
            // Again: one of them may have been about to follow a sub-agent.
            let tasks: Vec<JoinHandle<()>> = lock(&self.loops).drain(..).collect();
            if tasks.is_empty() {
                return;
            }
            for task in &tasks {
                task.abort();
            }
            join_all(tasks).await;
        }
    }

    /// Let a thread go; Codex unloads it by itself. Bounded, and best effort.
    async fn unsubscribe(&self, thread: &str) {
        let params = ThreadIdParams::new(thread);
        let unsubscribe = self.transport.call::<ThreadUnsubscribe>(&params);
        let _ = tokio::time::timeout(UNSUBSCRIBE_WAIT, unsubscribe).await;
    }

    /// Follow a sub-agent thread the root announced.
    fn claim_child(
        self: &Arc<Self>,
        thread: &str,
        parent: &str,
        parent_item: ItemId,
        turn_id: Option<TurnId>,
    ) {
        {
            let mut state = self.state();
            if state.closed || state.is_root(thread) {
                return;
            }
            let full_access = Some(state.full_access(parent));
            if let Some(child) = state.children.get_mut(thread) {
                child.full_access = child.full_access.or(full_access);
                return;
            }
            state.children.insert(
                thread.to_owned(),
                Child {
                    parent_item,
                    turn_id,
                    full_access,
                    running: None,
                    failed: HashMap::new(),
                    took_ms: HashMap::new(),
                    task: None,
                    stop: None,
                },
            );
        }
        if let Err(error) = self.claim(thread) {
            tracing::debug!(
                target: "codeg_lib::drivers::codex",
                "[codex] sub-agent thread {thread}: {error}"
            );
        }
    }

    async fn on_event(self: &Arc<Self>, thread: &str, kind: EventKind) {
        match kind {
            EventKind::Notification(notification) => self.on_notification(thread, notification),
            EventKind::Request(request) => self.on_request(thread, request),
            EventKind::EventsLost(_) => self.resync(thread).await,
            EventKind::Closed(closed) => self.on_closed(thread, &closed),
        }
        self.flush_end();
        // Settled and delivered: now the session may say it is gone.
        let exit = self.state().exit.take();
        if let Some(failure) = exit {
            self.report_exit(failure);
        }
    }

    /// [`Self::flush`], and ask Codex about what a turn left running, or tell
    /// it what of that has ended.
    fn flush_end(self: &Arc<Self>) {
        self.flush();
        let look_up = std::mem::take(&mut self.state().look_up);
        if look_up {
            self.spawn_look_up(false);
        }
        self.tell_ended();
        self.ask_next_prompt();
    }

    /// The session can say nothing more ([`AgentDriver::exited`]); never
    /// during or after `close`, and only the first time.
    fn report_exit(&self, failure: Failure) {
        {
            let state = self.state();
            if state.closing || state.closed {
                return;
            }
        }
        self.exited.send_if_modified(|exited| {
            if exited.is_some() {
                return false;
            }
            *exited = Some(failure);
            true
        });
    }

    /// Report a process that ends while no thread is open: with a root, its
    /// thread's loop reports it, after settling the turns.
    fn watch_process(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let transport = self.transport.clone();
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            let closed = tokio::select! {
                () = shutdown.cancelled() => return,
                closed = transport.closed() => closed,
            };
            let Some(inner) = weak.upgrade() else {
                return;
            };
            if inner.state().root.is_none() {
                inner.report_exit(exit_failure(&closed));
            }
        });
    }

    /// Make sure the root knows the native turn `native`: bind it to a
    /// dispatch in flight, or, when it `starts` work nobody dispatched, ask
    /// the controller for an agent turn. One Codex `woke` up for is no
    /// dispatch's.
    fn own_turn(self: &Arc<Self>, native: &str, starts: bool, woke: bool) {
        let (owner, interrupt) = {
            let mut state = self.state();
            if state.closed {
                return;
            }
            let unknown = state.turns.get(native).is_none();
            if unknown && !starts && state.turns.dispatching.is_empty() {
                return;
            }
            let owner = state.turns.owner(native, woke);
            // A `cancel` waited for the dispatch's turn to be named.
            let interrupt = match owner {
                Owner::Bound => state.turns.take_cancel().zip(state.root.clone()),
                _ => None,
            };
            (owner, interrupt)
        };
        if let Some((native, thread)) = interrupt {
            self.spawn_interrupt(thread, native, false);
        }
        if owner == Owner::Bound {
            self.echoes.send_modify(|seq| *seq += 1);
        }
        if owner != Owner::Agent {
            return;
        }
        // What came before goes first; the controller is called unlocked.
        self.flush();
        let turn = self.ctx.turns.agent_turn_started(self.fence);
        let mut state = self.state();
        let settings = state.settings();
        state.turns.agent_turn(native, turn, settings);
    }

    fn on_notification(self: &Arc<Self>, thread: &str, notification: ServerNotification) {
        use ServerNotification as N;
        if notification.is_news() {
            self.unknown.frame(notification.method());
        }
        let root = self.state().is_root(thread);
        if root {
            if let Some((native, starts)) = turn_of(&notification) {
                let woke = match &notification {
                    N::TurnStarted(started) => woken(&started.turn),
                    N::TurnCompleted(completed) => woken(&completed.turn),
                    _ => false,
                };
                self.own_turn(&native, starts, woke);
            }
        }
        match notification {
            N::Error(error) if root => {
                let mut state = self.state();
                let native = error
                    .turn_id
                    .clone()
                    .or_else(|| state.turns.active().map(|turn| turn.id.clone()));
                let Some(native) = native else {
                    return;
                };
                if error.will_retry {
                    // The attempt's half-streamed drafts go; the retry
                    // shows as progress.
                    let retracted = state.items.retract_drafts(thread, &native);
                    state.emit_all(retracted);
                    if let Some(turn) = state.turns.get_mut(&native) {
                        turn.retrying = true;
                    }
                    state.patch(SessionPatch {
                        retry: Some(Some(RetryStatus {
                            attempt: None,
                            max_attempts: None,
                            next_at: None,
                            message: Some(error.error.message.clone()),
                            limit: None,
                        })),
                        ..SessionPatch::default()
                    });
                    return;
                }
                let model = state.model_of(Some(&native));
                let rate_limits = self.transport.rate_limits();
                let cx = self.limit_cx(model.as_deref(), rate_limits.as_ref());
                if let Some(failure) = limits::classify_error_notification(&cx, &error) {
                    if let Some(turn) = state.turns.get_mut(&native) {
                        turn.failure = Some(failure.clone());
                    }
                    if state.turns.fail_review(&native, &error.error.message) {
                        state.finish_turn(&native, StopReason::Error, Some(failure));
                    }
                }
            }
            N::ThreadStatusChanged(changed) if root => self.on_status(changed.status),
            N::ThreadStatusChanged(changed) => {
                if matches!(changed.status, ThreadStatus::Idle | ThreadStatus::SystemError) {
                    let running = self.state().running_child(thread);
                    self.look_up_ends(thread.to_owned(), running.into_iter().collect());
                }
            }
            N::ThreadClosed(_) if root => {
                self.root_closed.send_replace(true);
                let mut state = self.state();
                if !state.closing {
                    // Unloaded under the session: its turns are over.
                    state.root_gone(Failure::new(
                        FailureClass::Transport,
                        "codex app-server closed the thread",
                    ));
                }
            }
            N::ThreadClosed(_) => self.state().child_closed(thread),
            N::ThreadNameUpdated(named) if root => {
                if let Some(title) = named.thread_name {
                    self.state().patch(SessionPatch {
                        title: Some(title),
                        ..SessionPatch::default()
                    });
                }
            }
            N::ThreadSettingsUpdated(updated) if root => {
                let mut state = self.state();
                state
                    .sources
                    .effective
                    .get_or_insert_with(Effective::default)
                    .update(&updated.thread_settings);
                let options = state.options();
                state.patch(SessionPatch {
                    options: Some(options),
                    ..SessionPatch::default()
                });
            }
            N::ThreadTokenUsageUpdated(usage) => {
                let mut state = self.state();
                if let Some(native) = &usage.turn_id {
                    state.items.commands_returned(thread, native);
                }
                // A sub-agent's tokens aren't in the session's context.
                if !root {
                    return;
                }
                if let Some(window) = usage
                    .token_usage
                    .model_context_window
                    .and_then(|window| u64::try_from(window).ok())
                {
                    state.context_window = Some(window);
                    state.window_reported(usage.turn_id.as_deref(), window);
                }
                let used = u64::try_from(usage.token_usage.last.total_tokens).unwrap_or(0);
                if let Some(size) = state.context_window {
                    state.patch(SessionPatch {
                        context_usage: Some(ContextUsage { used, size }),
                        ..SessionPatch::default()
                    });
                }
                state.usage = Some(usage.token_usage);
            }
            N::ThreadGoalUpdated(updated) if root => {
                let native = updated.turn_id.as_deref();
                self.state().goal_told(native, Some(&updated.goal));
            }
            N::ThreadGoalCleared(_) if root => self.state().goal_told(None, None),
            N::TurnStarted(started) => {
                let native = &started.turn.id;
                let stopped = {
                    let mut state = self.state();
                    state.items.turn_started(thread, native);
                    if root {
                        state.went_on();
                    }
                    !root && state.child_turn_started(thread, &started.turn)
                };
                if stopped {
                    self.spawn_interrupt(thread.to_owned(), native.clone(), false);
                }
            }
            N::TurnCompleted(completed) => {
                let mut state = self.state();
                if root {
                    self.root_turn_over(&mut state, thread, &completed.turn);
                } else {
                    let turn = &completed.turn;
                    let failure = self.classify_turn(&state, &turn.id, turn.error.as_ref());
                    state.complete_child_turn(thread, turn, failure);
                }
            }
            N::TurnPlanUpdated(plan) => self.with_items(thread, &plan.turn_id, |items, cx| {
                items.plan_updated(cx, &plan.plan)
            }),
            N::ItemStarted(started) => self.on_item(
                thread,
                &started.turn_id,
                &started.item,
                false,
                started.started_at_ms,
            ),
            N::ItemCompleted(completed) => self.on_item(
                thread,
                &completed.turn_id,
                &completed.item,
                true,
                completed.completed_at_ms,
            ),
            N::AgentMessageDelta(delta) => self.with_items(thread, &delta.turn_id, |items, cx| {
                items.text_delta(cx, "agentMessage", &delta.item_id, &delta.delta)
            }),
            N::PlanDelta(delta) => self.with_items(thread, &delta.turn_id, |items, cx| {
                items.text_delta(cx, "plan", &delta.item_id, &delta.delta)
            }),
            N::ReasoningSummaryTextDelta(delta) => {
                self.with_items(thread, &delta.turn_id, |items, cx| {
                    items.summary_delta(cx, &delta.item_id, delta.summary_index, &delta.delta)
                })
            }
            N::ReasoningSummaryPartAdded(part) => {
                self.with_items(thread, &part.turn_id, |items, cx| {
                    items.summary_part(cx, &part.item_id, part.summary_index)
                })
            }
            N::ReasoningTextDelta(delta) => self.with_items(thread, &delta.turn_id, |items, cx| {
                items.reasoning_text_delta(cx, &delta.item_id, &delta.delta)
            }),
            N::CommandExecutionOutputDelta(delta) => {
                self.with_items(thread, &delta.turn_id, |items, cx| {
                    items.output_delta(cx, "commandExecution", &delta.item_id, &delta.delta)
                })
            }
            N::FileChangeOutputDelta(delta) => {
                self.with_items(thread, &delta.turn_id, |items, cx| {
                    items.output_delta(cx, "fileChange", &delta.item_id, &delta.delta)
                })
            }
            N::FileChangePatchUpdated(patch) => {
                self.with_items(thread, &patch.turn_id, |items, cx| {
                    items.patch_updated(cx, &patch.item_id, &patch.changes)
                })
            }
            N::McpToolCallProgress(progress) => {
                self.with_items(thread, &progress.turn_id, |items, cx| {
                    let line = format!("{}\n", progress.message);
                    items.output_delta(cx, "mcpToolCall", &progress.item_id, &line)
                })
            }
            N::ServerRequestResolved(resolved) => {
                let mut state = self.state();
                let found = state
                    .requests
                    .iter()
                    .find(|(_, open)| {
                        open.thread == thread
                            && open.pending.rpc_id() == Some(&resolved.request_id)
                    })
                    .map(|(id, _)| id.clone());
                if let Some(request_id) = found {
                    state.requests.remove(&request_id);
                    state
                        .out
                        .push(Out::Withdraw(request_id, CancelCause::AgentWithdrew));
                }
            }
            N::McpServerStartupStatusUpdated(status) if root => {
                if status.status == McpServerStartupState::Failed {
                    self.notice(
                        thread,
                        NoticeSeverity::Warning,
                        format!("MCP server {} failed to start", status.name),
                        status.error,
                    );
                }
            }
            N::ModelRerouted(rerouted) if root => self.notice(
                thread,
                NoticeSeverity::Info,
                format!(
                    "Codex switched the model from {} to {}",
                    rerouted.from_model, rerouted.to_model
                ),
                rerouted.reason.as_str().map(str::to_owned),
            ),
            N::HookCompleted(hook) if root => {
                if let Some((text, detail)) = commands::hook_notice(&hook.run) {
                    self.notice(thread, NoticeSeverity::Warning, text, detail);
                }
            }
            N::Warning(warning) if root => {
                self.notice(thread, NoticeSeverity::Warning, warning.message, None)
            }
            N::Unknown { method, params } if method == commands::REVIEW_COMPLETED => {
                if let Some(review) = commands::review(&params) {
                    self.reviewed(thread, root, review);
                }
            }
            // Nothing to show: a sub-agent's, or one that changes nothing here.
            _ => {}
        }
    }

    /// Codex says the root's `turn` is over.
    fn root_turn_over(&self, state: &mut State, thread: &str, turn: &types::Turn) {
        let native = &turn.id;
        let message = turn.error.as_ref().map(|error| error.message.as_str());
        let failure = self.classify_turn(state, native, turn.error.as_ref());
        if state.turns.take_review_error(native, message) {
            state.complete_turn(native, &TurnStatus::Completed, None);
            return;
        }
        if turn.status == TurnStatus::Completed {
            if failure.is_none() {
                crate::usage_limits::clear_on_success(
                    &self.split.launch.credential_binding,
                    &self.provider,
                    state.model_of(Some(native)).as_deref(),
                );
            }
            self.review_plan(state, thread, native);
        }
        state.complete_turn(native, &turn.status, failure);
    }

    /// Ask Codex for the user's next message, if a turn of theirs has just
    /// ended.
    fn ask_next_prompt(self: &Arc<Self>) {
        let (thread, native, round) = {
            let mut state = self.state();
            let Some((native, round)) = state.suggestions.take() else {
                return;
            };
            let Some(thread) = state.root.clone() else {
                return;
            };
            (thread, native, round)
        };
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let question = suggestions::question(thread, native);
            let sample = inner.transport.call::<ThreadSample>(&question);
            let answer = match inner
                .guarded(tokio::time::timeout(suggestions::SAMPLE_WAIT, sample))
                .await
            {
                Some(Ok(Ok(sampled))) => sampled.text,
                Some(Ok(Err(error))) => {
                    tracing::debug!(
                        target: "codeg_lib::drivers::codex",
                        "[codex] no next prompt: {error}"
                    );
                    None
                }
                Some(Err(_)) | None => None,
            };
            let Some(text) = answer.as_deref().and_then(suggestions::suggestion_of) else {
                return;
            };
            {
                let mut state = inner.state();
                if state.closing || !state.suggestions.offer(round) {
                    return;
                }
                state.patch(SessionPatch {
                    prompt_suggestion: Some(Some(text)),
                    ..SessionPatch::default()
                });
            }
            inner.flush();
        });
    }

    /// Codex's reviewer decided about an action in the user's place: the call
    /// it was about carries that, as it does the user's own answer. Only a
    /// refusal no call can carry (network access, more permissions, input to a
    /// running command) is told in words: nothing else would say why the agent
    /// was held back.
    fn reviewed(&self, thread: &str, root: bool, review: commands::Review) {
        if let Some((native, call)) = &review.call {
            let mut state = self.state();
            if state.closed {
                return;
            }
            let event = state
                .items
                .reviewed(thread, native, call, review.approved, review.why);
            state.emit_all(event.into_iter().collect());
        } else if root && !review.approved {
            let text = match review.action {
                Some(action) => format!("Codex's auto-review declined: {action}"),
                None => "Codex's auto-review declined an action".to_owned(),
            };
            self.notice(thread, NoticeSeverity::Warning, text, review.why);
        }
    }

    fn notice(&self, thread: &str, severity: NoticeSeverity, text: String, detail: Option<String>) {
        let mut state = self.state();
        let turn_id = state.active_turn_id();
        let event = state.items.notice(thread, turn_id, severity, text, detail);
        state.emit(event);
    }

    /// Run an item-tracker step for a frame of `thread`'s turn `native`.
    fn with_items(
        &self,
        thread: &str,
        native: &str,
        step: impl FnOnce(&mut Items, &ItemCx<'_>) -> Vec<AgentEvent>,
    ) {
        let mut state = self.state();
        if state.closed {
            return;
        }
        let cx = state.cx(thread, native);
        let events = step(&mut state.items, &cx);
        state.emit_all(events);
    }

    /// `item/started` / `item/completed`.
    fn on_item(
        self: &Arc<Self>,
        thread: &str,
        native: &str,
        item: &ThreadItem,
        completed: bool,
        at_ms: Option<i64>,
    ) {
        if item.is_news() {
            let tag = item.tag().unwrap_or("without a type");
            self.unknown.frame(&format!("item {tag}"));
        }
        let at = at_ms.and_then(|ms| Utc.timestamp_millis_opt(ms).single());
        let (children, turn_id, list, stopped) = {
            let mut guard = self.state();
            let state = &mut *guard;
            if state.closed {
                return;
            }
            let mut cx = state.cx(thread, native);
            let reply = items::reply_of(item);
            if let (ThreadItem::UserMessage(message), None) = (item, &reply) {
                let (source, op_id) = self.user_message(state, thread, native, message);
                cx.user_source = source;
                cx.op_id = op_id;
            }
            let ended = match item {
                ThreadItem::CommandExecution(command) if completed && state.is_root(thread) => {
                    Some(command)
                }
                _ => None,
            };
            // A command from before the thread was opened here: only history
            // has its call.
            let earlier = ended.is_some_and(|command| {
                state.turns.get(native).is_none()
                    && !state.items.is_shown(thread, native, &command.id)
            });
            let events = state
                .items
                .observe_with_reply(&cx, item, completed, at, reply);
            if !earlier {
                state.emit_all(events);
            }
            if let Some(command) = ended {
                if let Some(end) = state.items.command_ended(thread, native, command) {
                    state.emit(end.closed);
                    if let Some(line) = end.by_itself {
                        state.ended.push(EndedCommand {
                            command: line,
                            exit_code: command.exit_code,
                            output: command.aggregated_output.clone().unwrap_or_default(),
                        });
                    }
                }
            }

            if state.is_root(thread) {
                match item {
                    ThreadItem::EnteredReviewMode(_) => {
                        if let Some(turn) = state.turns.get_mut(native) {
                            turn.review = false;
                        }
                    }
                    ThreadItem::Plan(plan) if completed => {
                        state.plan = Some((native.to_owned(), plan.clone()));
                    }
                    _ => {}
                }
            }

            // A command that began while its turn was being stopped.
            let command = matches!(item, ThreadItem::CommandExecution(_));
            let stopped = if command && !completed && state.items.is_stopped(thread, native) {
                state.items.stop_turn(thread, native, false)
            } else {
                StoppedCommands::default()
            };

            // Sub-agent threads hang under this item's card.
            let mut children = Vec::new();
            match item {
                ThreadItem::SubAgentActivity(activity) => {
                    children.push(activity.agent_thread_id.clone())
                }
                ThreadItem::CollabAgentToolCall(call)
                    if call.tool == CollabAgentTool::SpawnAgent =>
                {
                    children.extend(call.receiver_thread_ids.iter().cloned())
                }
                ThreadItem::AgentMessage(message) if completed => {
                    self.open_async_question(state, thread, &cx, message)
                }
                _ => {}
            }
            let children: Vec<(String, ItemId)> = match (item.tag(), item.id()) {
                (Some(tag), Some(id)) if !children.is_empty() => {
                    let card = state.items.live_id(thread, native, tag, id);
                    children
                        .into_iter()
                        .map(|child| (child, card.clone()))
                        .collect()
                }
                _ => Vec::new(),
            };
            let key = (thread.to_owned(), native.to_owned());
            let list = state.items.awaits_list(thread, native) && state.listing.insert(key);
            (children, cx.turn_id.clone(), list, stopped)
        };
        if !stopped.is_empty() {
            let inner = Arc::clone(self);
            let thread = thread.to_owned();
            tokio::spawn(async move { inner.terminate(&thread, stopped).await });
        }
        for (child, card) in children {
            self.claim_child(&child, thread, card, turn_id.clone());
        }
        if list {
            self.spawn_listing(thread, native);
        }
    }

    /// Who sent a user message of `thread`'s turn `native`, and the op it
    /// echoes: the prompt (`Accepted`), a steer (consumed), or the agent.
    fn user_message(
        &self,
        state: &mut State,
        thread: &str,
        native: &str,
        message: &UserMessageItem,
    ) -> (UserMessageSource, Option<String>) {
        if !state.is_root(thread) {
            return (UserMessageSource::Agent, None);
        }
        let echo = state
            .turns
            .user_message(native, &message.id, message.client_id.as_deref());
        match echo {
            Some(Echo::Prompt { op_id, turn, late }) => {
                if late {
                    state.out.push(Out::Update(DispatchUpdate {
                        op_id: op_id.clone(),
                        turn,
                        outcome: DispatchOutcome::Accepted,
                    }));
                }
                self.echoes.send_modify(|seq| *seq += 1);
                (UserMessageSource::Prompt, Some(op_id))
            }
            Some(Echo::Steer(op_id)) => {
                state.out.push(Out::SteerConsumed(op_id.clone()));
                (UserMessageSource::Steer, Some(op_id))
            }
            Some(Echo::None) => {
                let prompted = state
                    .turns
                    .get(native)
                    .is_some_and(|turn| turn.op_id.is_some());
                let source = if prompted {
                    UserMessageSource::Steer
                } else {
                    UserMessageSource::Agent
                };
                (source, None)
            }
            // Seen before (its started frame): what it was then stays.
            None => (UserMessageSource::Unknown, None),
        }
    }

    /// An async `agentMessage.questions[]` (D3's
    /// `requests::open_async_questions`): a question that outlives the turn,
    /// on the message's card.
    fn open_async_question(
        &self,
        state: &mut State,
        thread: &str,
        cx: &ItemCx<'_>,
        message: &AgentMessageItem,
    ) {
        let Some(card) = state.items.open_question(thread, &message.id) else {
            return;
        };
        let segment = state.items.segment().to_owned();
        let request_cx = RequestCx {
            rpc_id: None,
            generation: self.generation,
            segment: &segment,
            thread_id: thread,
            turn_id: cx.turn_id.clone(),
        };
        let Some(Opened { request, pending }) =
            requests::open_async_questions(&request_cx, card, message)
        else {
            return;
        };
        state.requests.insert(
            request.request_id.clone(),
            OpenRequest {
                pending,
                thread: thread.to_owned(),
                turn_id: request.turn_id.clone(),
                outlives_turn: true,
                child_turn: None,
            },
        );
        state.out.push(Out::Open(request));
    }

    /// The root's turn `native` completed: if it proposed a plan in plan
    /// mode, ask whether to carry it out.
    fn review_plan(&self, state: &mut State, thread: &str, native: &str) {
        let Some((_, plan)) = state.plan.take().filter(|(turn, _)| turn == native) else {
            return;
        };
        let ending = state
            .turns
            .get(native)
            .is_some_and(|turn| !turn.ended && !turn.system_error);
        if !ending || !state.plans() || plan.text.trim().is_empty() {
            return;
        }
        let card = state.items.live_id(thread, native, "plan", &plan.id);
        let segment = state.items.segment().to_owned();
        let request_cx = RequestCx {
            rpc_id: None,
            generation: self.generation,
            segment: &segment,
            thread_id: thread,
            turn_id: state.turns.turn_ref(native).map(|turn| turn.turn_id),
        };
        let Opened { request, pending } =
            requests::open_plan_review(&request_cx, card, &plan.id, &plan.text);
        state.requests.insert(
            request.request_id.clone(),
            OpenRequest {
                pending,
                thread: thread.to_owned(),
                turn_id: request.turn_id.clone(),
                outlives_turn: true,
                child_turn: None,
            },
        );
        state.out.push(Out::Open(request));
    }

    /// List a joined turn in full, so its provisional message ids rebind.
    fn spawn_listing(self: &Arc<Self>, thread: &str, native: &str) {
        let weak = Arc::downgrade(self);
        let thread = thread.to_owned();
        let native = native.to_owned();
        tokio::spawn(async move {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let listed = inner
                .guarded(session::list_turn_items(&inner.transport, &thread, &native))
                .await;
            {
                let mut state = inner.state();
                state.listing.remove(&(thread.clone(), native.clone()));
                let followed = state.follows(&thread);
                if let Some(Ok(items)) = listed.filter(|_| followed) {
                    let rebinds = state.items.turn_listed(&thread, &native, &items);
                    state.emit_all(rebinds);
                    let cx = state.cx(&thread, &native);
                    let restored = state.items.restore_questions(&cx, &items);
                    state.emit_all(restored);
                }
            }
            inner.flush();
        });
    }

    fn on_status(self: &Arc<Self>, status: ThreadStatus) {
        let mut state = self.state();
        match status {
            ThreadStatus::SystemError => {
                let Some(native) = state.turns.active().map(|turn| turn.id.clone()) else {
                    return;
                };
                if let Some(turn) = state.turns.get_mut(&native) {
                    turn.system_error = true;
                }
                drop(state);
                // Stopped: the turn ends even if no `turn/completed` comes.
                let weak = Arc::downgrade(self);
                tokio::spawn(async move {
                    tokio::time::sleep(turn::SYSTEM_ERROR_GRACE).await;
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    {
                        let mut state = inner.state();
                        let failure = state
                            .turns
                            .get(&native)
                            .and_then(|turn| turn.failure.clone())
                            .unwrap_or_else(turn::system_error_failure);
                        state.finish_turn(&native, StopReason::Error, Some(failure));
                    }
                    inner.flush_end();
                });
            }
            ThreadStatus::NotLoaded if !state.closing => state.root_gone(Failure::new(
                FailureClass::Transport,
                "codex app-server unloaded the thread",
            )),
            ThreadStatus::Idle => {
                let Some(thread) = state.root.clone() else {
                    return;
                };
                // Not only the newest: another turn may have begun after one
                // whose end got lost.
                let open = state.turns.awaiting_end();
                drop(state);
                self.look_up_ends(thread, open);
            }
            _ => {}
        }
    }

    /// `thread` went idle with its turns `open`: [`Self::look_up_end`] of each
    /// in a while.
    fn look_up_ends(self: &Arc<Self>, thread: String, open: Vec<String>) {
        if open.is_empty() {
            return;
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(turn::IDLE_GRACE).await;
            for native in open {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                inner.look_up_end(&thread, &native).await;
            }
        });
    }

    /// `thread`, the root or a sub-agent's, went idle a while ago. Ask about
    /// its turn `native`, if that is still open, and end it when Codex says it
    /// is over (module docs, "A turn whose end went missing").
    async fn look_up_end(self: &Arc<Self>, thread: &str, native: &str) {
        let waits = |state: &State| {
            if state.closing {
                return false;
            }
            if state.is_root(thread) {
                return state.turns.get(native).is_some_and(NativeTurn::awaits_end);
            }
            state.running_child(thread).as_deref() == Some(native)
        };
        if !waits(&self.state()) {
            return;
        }
        let found = self
            .guarded(session::find_turn(&self.transport, thread, native))
            .await;
        let turn = match found {
            Some(Ok(Some(turn))) => turn,
            Some(Err(error)) => {
                tracing::debug!(
                    target: "codeg_lib::drivers::codex",
                    "[codex] the end of turn {native}: {error}"
                );
                return;
            }
            Some(Ok(None)) | None => return,
        };
        let over = matches!(
            turn.status,
            TurnStatus::Completed | TurnStatus::Interrupted | TurnStatus::Failed
        );
        {
            let mut state = self.state();
            // It may have ended, or been stopped, meanwhile.
            if !over || !waits(&state) {
                return;
            }
            tracing::warn!(
                target: "codeg_lib::drivers::codex",
                "[codex] turn {native} is over, but its end never came"
            );
            if state.is_root(thread) {
                self.root_turn_over(&mut state, thread, &turn);
            } else {
                let failure = self.classify_turn(&state, native, turn.error.as_ref());
                state.complete_child_turn(thread, &turn, failure);
            }
        }
        self.flush_end();
    }

    fn on_request(self: &Arc<Self>, thread: &str, inbound: InboundRequest) {
        let method = inbound.request.method().to_owned();
        let params = inbound.request.params().unwrap_or(Value::Null);
        let native = params
            .get("turnId")
            .and_then(Value::as_str)
            .filter(|native| !native.is_empty())
            .map(str::to_owned);
        if let Some(native) = native.as_deref() {
            if self.state().is_root(thread) {
                self.own_turn(native, true, false);
            }
        }
        let mut state = self.state();
        let turn_id = match native.as_deref() {
            Some(native) => state.cx(thread, native).turn_id,
            None => None,
        };
        let segment = state.items.segment().to_owned();
        let request_cx = RequestCx {
            rpc_id: Some(&inbound.id),
            generation: self.generation,
            segment: &segment,
            thread_id: thread,
            turn_id,
        };
        let Some(Opened {
            mut request,
            pending,
        }) = requests::open(&request_cx, &method, &params)
        else {
            // Not one Codeg shows: the method's own decline, else an error.
            if !state.closing {
                let turn_id = request_cx.turn_id.or_else(|| state.active_turn_id());
                let told = self.unknown.declined(&method, turn_id);
                state.emit_all(told.into_iter().collect());
            }
            drop(state);
            self.send_refusal(&inbound.id, requests::refusal_for(&method, &params));
            return;
        };
        // Codex leaves a sub-agent working when the root's turn ends: what it
        // asks ends with its own turn.
        let child_turn = native.filter(|_| !request.outlives_turn && !state.is_root(thread));
        // Nor can a request outside any turn end with one.
        if child_turn.is_some() || request.turn_id.is_none() {
            request.outlives_turn = true;
        }
        if state.closing || state.closed {
            drop(state);
            self.refuse(&pending);
            return;
        }
        // Full Access asks nobody before a tool runs. Codex does for an MCP
        // tool, as the policy that lets the servers' own questions through
        // (`options::full_access_policy`) stands for both. The only commands
        // it asks about there are those it finds dangerous, which the user may
        // have Codeg allow.
        if state.full_access(thread) {
            let skips = self.skips_safety_checks;
            let allowed = requests::tool_call_allowance(&pending)
                .cloned()
                .or_else(|| requests::command_allowance(&pending).filter(|_| skips));
            if let Some(allowed) = allowed {
                drop(state);
                if let Err(error) = self.transport.respond(&inbound.id, &allowed) {
                    tracing::debug!(
                        target: "codeg_lib::drivers::codex",
                        "[codex] could not allow {method} {}: {error}", inbound.id
                    );
                }
                return;
            }
        }
        state.requests.insert(
            request.request_id.clone(),
            OpenRequest {
                pending,
                thread: thread.to_owned(),
                turn_id: request.turn_id.clone(),
                outlives_turn: request.outlives_turn,
                child_turn,
            },
        );
        state.out.push(Out::Open(request));
    }

    fn on_closed(&self, thread: &str, closed: &TransportClosed) {
        let mut state = self.state();
        if !state.is_root(thread) || state.closing {
            return;
        }
        let failure = exit_failure(closed);
        state.root_gone(failure.clone());
        // The process is gone; the broker withdraws what was open.
        state.requests.clear();
        state.exit = Some(failure);
    }

    /// Frames of `thread` were lost: read it again and say what changed.
    async fn resync(self: &Arc<Self>, thread: &str) {
        let read_params = ThreadReadParams {
            thread_id: thread.to_owned(),
            include_turns: Some(false),
        };
        let read = self
            .guarded(self.transport.call::<ThreadRead>(&read_params))
            .await;
        let status = match read {
            Some(Ok(read)) => read.thread.status,
            Some(Err(_)) => None,
            None => return,
        };
        let listed = self
            .guarded(session::list_turns(&self.transport, thread))
            .await;
        let turns = match listed {
            Some(Ok(turns)) => turns,
            Some(Err(error)) => {
                tracing::debug!(
                    target: "codeg_lib::drivers::codex",
                    "[codex] resync of {thread}: {error}"
                );
                Vec::new()
            }
            None => return,
        };
        let root = self.state().is_root(thread);
        if root {
            // A running turn whose start was lost is still the agent's.
            let running = turns
                .iter()
                .filter(|turn| turn.status == TurnStatus::InProgress);
            for turn in running {
                self.own_turn(&turn.id, true, woken(turn));
            }
        }
        // Its end may be among what was lost, and is never repeated.
        let goal = if root {
            let params = ThreadIdParams::new(thread);
            let read = self
                .guarded(self.transport.call::<ThreadGoalGet>(&params))
                .await;
            match read {
                Some(Ok(read)) => Some(read.goal),
                Some(Err(_)) => None,
                None => return,
            }
        } else {
            None
        };
        let mut state = self.state();
        if state.closed {
            return;
        }
        if let Some(goal) = goal {
            state.goal_told(None, goal.as_ref());
        }
        // So may the end of a command in the background.
        if root {
            state.look_up |= state.items.has_background();
        }
        // Sub-agent turns at work for a turn the user stopped.
        let mut stopped = Vec::new();
        for listed in &turns {
            let running = listed.status == TurnStatus::InProgress;
            let ended = state.turns.get(&listed.id).is_some_and(|turn| turn.ended);
            if ended || !running && !state.items.knows_turn(thread, &listed.id) {
                continue;
            }
            let rebinds = state.items.turn_listed(thread, &listed.id, &listed.items);
            state.emit_all(rebinds);
            for item in &listed.items {
                let cx = state.cx(thread, &listed.id);
                let events = state.items.observe(&cx, item, !running, None);
                state.emit_all(events);
            }
            if running {
                if !root && state.child_turn_started(thread, listed) {
                    stopped.push(listed.id.clone());
                }
                continue;
            }
            let failure = self.classify_turn(&state, &listed.id, listed.error.as_ref());
            if root {
                state.complete_turn(&listed.id, &listed.status, failure);
            } else {
                state.complete_child_turn(thread, listed, failure);
            }
        }
        if !stopped.is_empty() {
            drop(state);
            for native in stopped {
                self.spawn_interrupt(thread.to_owned(), native, false);
            }
            return;
        }
        if matches!(status, Some(ThreadStatus::Active { .. })) {
            return;
        }
        // Nothing runs: no turn may stay open.
        if root {
            let (stop, failure) = if status == Some(ThreadStatus::SystemError) {
                (StopReason::Error, Some(turn::system_error_failure()))
            } else {
                (StopReason::Other, None)
            };
            state.finish_open_turns(stop, failure);
        } else if matches!(
            status,
            Some(ThreadStatus::Idle | ThreadStatus::SystemError | ThreadStatus::NotLoaded)
        ) {
            // Unless Codex says so, a sub-agent may still work, or wait for an
            // answer.
            state.withdraw(CancelCause::TurnEnded, |open| {
                open.thread == thread && open.child_turn.is_some()
            });
            // How they ended isn't known, so no failure is told, as for the root.
            let mut over = state.items.open_turns(thread);
            over.extend(state.running_child(thread));
            for native in over {
                state.settle_child_turn(thread, &native, StopReason::Other);
            }
        }
    }

    // -- calls ------------------------------------------------------------

    async fn set_name(&self, thread: &str, name: &str) -> Result<(), DriverError> {
        let params = ThreadSetNameParams {
            thread_id: thread.to_owned(),
            name: name.to_owned(),
        };
        self.call_ok(self.transport.call::<ThreadSetName>(&params))
            .await
            .map(|_| ())
    }

    /// Stop everything running: every open native turn, the agent's own
    /// included, and a prompt whose `turn/start` hasn't named its turn yet,
    /// interrupted once it is. Codex leaves the sub-agents of an interrupted
    /// turn working, so theirs are stopped as well, after the root's: one that
    /// starts in between finds it stopped. With `all`, also the commands left
    /// running in the background, by those turns or earlier ones. The tasks
    /// that do it end once Codex answered.
    fn stop(self: &Arc<Self>, all: bool) -> Vec<JoinHandle<()>> {
        let mut stopping = Vec::new();
        let (thread, natives) = {
            let mut state = self.state();
            let thread = state.thread.as_ref().map(|thread| thread.id.clone());
            state.turns.cancel_unbound();
            (thread, state.turns.open())
        };
        for native in natives {
            if let Some(thread) = &thread {
                stopping.push(self.spawn_interrupt(thread.clone(), native, all));
            }
        }
        let children = self.state().running_children();
        for (child, native) in children {
            stopping.push(self.spawn_interrupt(child, native, all));
        }
        if let (true, Some(thread)) = (all, thread) {
            // After the turns: one that ended just now left its commands here.
            let stopped = self.state().items.stop_background();
            let weak = Arc::downgrade(self);
            stopping.push(tokio::spawn(async move {
                if let Some(inner) = weak.upgrade() {
                    inner.terminate(&thread, stopped).await;
                }
            }));
        }
        self.transport.urge();
        stopping
    }

    /// For `close`: stop everything the session still runs, and wait until it
    /// ended, [`STOP_WAIT`] at most.
    async fn stop_work(self: &Arc<Self>) {
        {
            let state = self.state();
            if !state.works() && !state.items.has_background() {
                return;
            }
        }
        let over = async {
            join_all(self.stop(true)).await;
            // A turn's end is told right after its interrupt is answered. One
            // that began by itself meanwhile is stopped like the others.
            while self.state().works() {
                tokio::time::sleep(STOP_POLL).await;
                join_all(self.stop(true)).await;
            }
        };
        tokio::select! {
            _ = tokio::time::timeout(STOP_WAIT, over) => {}
            _ = self.transport.closed() => {}
        }
    }

    /// [`Self::interrupt`] on a task of its own; the turn counts as stopped
    /// at once, with `all` what it left running too ([`Items::stop_turn`]).
    fn spawn_interrupt(
        self: &Arc<Self>,
        thread: String,
        native: String,
        all: bool,
    ) -> JoinHandle<()> {
        let stop = {
            let mut state = self.state();
            if let Some(turn) = state.turns.get_mut(&native) {
                turn.interrupting = true;
            }
            state.stop_turn(thread, native, all)
        };
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            if let Some(inner) = weak.upgrade() {
                inner.interrupt(stop).await;
            }
        })
    }

    /// Carry out `stop`. The interrupt is written first, so the model never
    /// goes on with a killed command's result; Codex answers it only once the
    /// turn ended, so the rest doesn't wait for that. Whether Codex did it;
    /// `None` when it is gone. A sub-agent's must run to its end: other stops
    /// wait for the answer.
    async fn interrupt(self: &Arc<Self>, stop: TurnStop) -> Option<bool> {
        let TurnStop {
            thread,
            native,
            commands,
            interrupt,
        } = stop;
        let interrupt = async {
            match interrupt {
                Interrupt::Send(tell) => self.send_interrupt(&thread, &native, tell).await,
                Interrupt::Sent(mut answer) => {
                    let answer = answer.wait_for(Option::is_some).await;
                    answer.ok().and_then(|did| *did)
                }
            }
        };
        tokio::join!(interrupt, self.terminate(&thread, commands)).0
    }

    /// Interrupt `thread`'s turn `native`, and `tell` whether Codex did it. A
    /// sub-agent's turn it refused to stop had most likely ended by itself:
    /// Codex is asked how.
    async fn send_interrupt(
        self: &Arc<Self>,
        thread: &str,
        native: &str,
        tell: watch::Sender<Option<bool>>,
    ) -> Option<bool> {
        let params = TurnInterruptParams {
            thread_id: thread.to_owned(),
            turn_id: native.to_owned(),
        };
        let answer = self
            .guarded(self.transport.call::<TurnInterrupt>(&params))
            .await;
        if let Some(Err(error)) = &answer {
            tracing::debug!(
                target: "codeg_lib::drivers::codex",
                "[codex] turn/interrupt: {error}"
            );
        }
        // A refusal is an answer too.
        let did = match answer {
            Some(Ok(_)) => Some(true),
            Some(Err(RequestError::Rpc { .. })) => Some(false),
            _ => None,
        };
        let refused = {
            let mut state = self.state();
            let refused = did == Some(false) && !state.is_root(thread);
            if refused {
                state.items.not_stopped(thread, native);
            }
            refused
        };
        if refused {
            self.look_up_end(thread, native).await;
        }
        {
            let mut state = self.state();
            state.stop_answered(thread, native, did);
            tell.send_replace(did);
        }
        self.flush_end();
        did
    }

    /// End `stopped`, commands of `thread`. One that ended by itself
    /// meanwhile is no error.
    async fn terminate(&self, thread: &str, stopped: StoppedCommands) {
        let StoppedCommands { processes, unnamed } = stopped;
        let look_up = async {
            if !unnamed.is_empty() {
                let found = self.processes_of(thread, &unnamed).await;
                self.terminate_processes(thread, found).await;
            }
        };
        tokio::join!(self.terminate_processes(thread, processes), look_up);
    }

    /// The processes of `thread`'s running commands `items` (native ids), as
    /// Codex lists them.
    async fn processes_of(&self, thread: &str, items: &[String]) -> Vec<String> {
        let (listed, _) = self.terminals(thread).await;
        listed
            .into_iter()
            .filter(|terminal| items.contains(&terminal.item))
            .filter_map(|terminal| terminal.process)
            .collect()
    }

    /// `thread`'s running commands, as Codex lists them, and whether that is
    /// all of them.
    async fn terminals(&self, thread: &str) -> (Vec<Terminal>, bool) {
        let mut listed = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..TERMINAL_PAGES {
            let params = json!({ "threadId": thread, "cursor": cursor });
            let page = match self
                .guarded(self.transport.request(LIST_BACKGROUND, params))
                .await
            {
                Some(Ok(answer)) => answer.value,
                Some(Err(error)) => {
                    tracing::debug!(
                        target: "codeg_lib::drivers::codex",
                        "[codex] could not list the running commands of {thread}: {error}"
                    );
                    return (listed, false);
                }
                None => return (listed, false),
            };
            for terminal in page["data"].as_array().into_iter().flatten() {
                let text = |key: &str| terminal[key].as_str().map(str::to_owned);
                if let (Some(item), Some(process)) = (text("itemId"), text("processId")) {
                    listed.push(Terminal {
                        command: text("command").unwrap_or_else(|| item.clone()),
                        item,
                        process: Some(process),
                    });
                }
            }
            cursor = page["nextCursor"].clone();
            if !cursor.is_string() {
                return (listed, true);
            }
        }
        (listed, false)
    }

    /// Ask Codex about the commands in the background, now and every
    /// [`LOOK_UP_AGAIN`] while one runs. With `adopt`, about those from before
    /// the session was opened here too.
    fn spawn_look_up(self: &Arc<Self>, adopt: bool) {
        let nth = {
            let mut state = self.state();
            state.look_ups += 1;
            state.look_ups
        };
        let weak = Arc::downgrade(self);
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            let mut adopt = adopt;
            loop {
                {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    inner.look_up(adopt).await;
                    let state = inner.state();
                    if state.look_ups != nth || !state.items.has_background() {
                        return;
                    }
                }
                adopt = false;
                tokio::select! {
                    () = shutdown.cancelled() => return,
                    () = tokio::time::sleep(LOOK_UP_AGAIN) => {}
                }
            }
        });
    }

    async fn look_up(self: &Arc<Self>, adopt: bool) {
        let (thread, asked) = {
            let state = self.state();
            let Some(thread) = state.root.clone() else {
                return;
            };
            (thread, state.items.background_cards())
        };
        let listed = tokio::time::timeout(QUERY_WAIT, self.terminals(&thread)).await;
        let (listed, complete) = listed.unwrap_or_default();
        {
            let mut state = self.state();
            if state.closing || !state.is_root(&thread) {
                return;
            }
            let listed = state
                .items
                .terminals_listed(&thread, &asked, &listed, complete, adopt);
            state.emit_all(listed.events);
            for command in listed.ended {
                // How it ended, nobody said.
                state.ended.push(EndedCommand {
                    command,
                    exit_code: None,
                    output: String::new(),
                });
            }
        }
        self.flush();
        self.tell_ended();
    }

    async fn terminate_processes(&self, thread: &str, processes: Vec<String>) {
        let calls = processes.into_iter().map(|process| async move {
            if let Some(Err(error)) = self.terminate_process(thread, &process).await {
                tracing::debug!(
                    target: "codeg_lib::drivers::codex",
                    "[codex] could not stop process {process}: {error}"
                );
            }
        });
        join_all(calls).await;
    }

    /// End the command that runs as `process`, and its card in the background,
    /// if it has one: whether there was such a command.
    async fn terminate_process(
        &self,
        thread: &str,
        process: &str,
    ) -> Option<Result<bool, RequestError>> {
        let params = json!({ "threadId": thread, "processId": process });
        let answer = self
            .guarded(self.transport.request(TERMINATE_BACKGROUND, params))
            .await?;
        Some(answer.map(|answer| {
            let terminated = answer.value["terminated"].as_bool().unwrap_or(false);
            if terminated {
                {
                    let mut state = self.state();
                    let ended = state.items.background_stopped(process);
                    state.emit_all(ended);
                }
                self.flush();
            }
            terminated
        }))
    }

    /// The option sources (D3's `options::catalog` input); each one that
    /// fails or takes too long is left out.
    async fn option_sources(&self) -> OptionSources {
        let models = self.list_models();
        let config = self.read_config(ConfigReadParams::default());
        let requirements = tokio::time::timeout(
            QUERY_WAIT,
            self.transport.call::<ConfigRequirementsRead>(&()),
        );
        let modes = tokio::time::timeout(
            QUERY_WAIT,
            self.transport.call::<CollaborationModeList>(&Empty),
        );
        let (models, config, requirements, modes) =
            tokio::join!(models, config, requirements, modes);
        let catalog = match &config {
            Some(config) => options::read_catalog(config).await,
            None => Vec::new(),
        };
        OptionSources {
            models,
            config,
            requirements: requirements
                .ok()
                .and_then(Result::ok)
                .and_then(|read| read.requirements),
            collaboration_modes: modes
                .ok()
                .and_then(Result::ok)
                .map(|list| list.data)
                .unwrap_or_default(),
            effective: None,
            catalog,
            windows: BTreeMap::new(),
        }
    }

    async fn read_config(&self, params: ConfigReadParams) -> Option<ConfigReadResponse> {
        let read = self.transport.call::<ConfigRead>(&params);
        tokio::time::timeout(QUERY_WAIT, read).await.ok()?.ok()
    }

    /// Read the configuration again as it is in `cwd`, now that the folder is
    /// known and its trust decided: a trusted project has settings of its own,
    /// and what is said there of approvals is sent with the thread. When this
    /// fails the one read before stays, but for its approvals: that the user
    /// wants to be asked nothing elsewhere doesn't hold here.
    async fn read_config_in(&self, cwd: &Path) -> Result<(), DriverError> {
        let params = ConfigReadParams {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            ..ConfigReadParams::default()
        };
        let read = self.guarded(self.read_config(params)).await;
        let read = read.ok_or(DriverError::Closed)?;
        let mut state = self.state();
        if read.is_some() {
            state.sources.config = read;
        } else if let Some(before) = &mut state.sources.config {
            before.config.remove("approval_policy");
        }
        Ok(())
    }

    /// `model/list`, every page, hidden models included; `None` when the
    /// first page couldn't be read.
    async fn list_models(&self) -> Option<Vec<Model>> {
        let mut models: Option<Vec<Model>> = None;
        let mut cursor = None;
        for _ in 0..MODEL_PAGES {
            let params = ModelListParams {
                cursor: cursor.clone(),
                include_hidden: Some(true),
                ..ModelListParams::default()
            };
            let page =
                tokio::time::timeout(QUERY_WAIT, self.transport.call::<ModelList>(&params)).await;
            let Ok(Ok(page)) = page else {
                break;
            };
            models.get_or_insert_with(Vec::new).extend(page.data);
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => break,
            }
        }
        models
    }

    /// Set a session up for `open`: its segment and initial options; the
    /// thread config and what the overrides put on a thread.
    fn prepare(
        &self,
        open: &OpenSession,
    ) -> (Vec<InitialOptionResult>, ConfigOverrides, ThreadDefaults) {
        let mut guard = self.state();
        let state = &mut *guard;
        state.suggestions.wanted =
            open.suggest_prompts && suggestions::turned_on(&self.split.launch);
        state.ended.wanted = open.one_shot.is_none();
        state.items = Items::new(open.segment.clone());
        state.items.set_cwd(open.cwd.to_string_lossy());
        let initial = open
            .initial_options
            .iter()
            .map(|option| {
                let applied = options::apply(&mut state.overrides, &option.id, &option.value);
                // The thread isn't opened on a model that is gone.
                let gone = option.id == options::MODEL
                    && state.overrides.forget_unknown_model(&state.sources);
                let outcome = match applied {
                    Ok(_) if !gone => InitialOptionOutcome::Confirmed,
                    _ => InitialOptionOutcome::NotExecuted,
                };
                InitialOptionResult {
                    id: option.id.clone(),
                    outcome,
                }
            })
            .collect();
        let trust = trust::thread_trust_config(&open.trust, &open.cwd);
        let mut config = session::thread_config(
            &self.split.config,
            &self.connection_env,
            &open.mcp_servers,
            trust,
        );
        if open.one_shot.is_none() {
            let user = state.sources.config.as_ref().map(|read| &read.config);
            session::wake_when_agents_end(&mut config, user);
        }
        let defaults = ThreadDefaults::of(&state.overrides, &state.sources);
        (initial, config, defaults)
    }

    /// The thread is open: record it and what Codex says it runs with.
    fn opened(
        &self,
        thread: ThreadInfo,
        effective: Effective,
        initial: Vec<InitialOptionResult>,
    ) -> SessionOpened {
        let mut state = self.state();
        let session_id = thread.id.clone();
        state.thread = Some(thread);
        state.sources.effective = Some(effective);
        // The thread was opened with the chosen mode.
        state.overrides.settings_sent();
        state.reconcile();
        SessionOpened {
            session_id,
            capabilities: declared_caps(),
            options: state.options(),
            initial_options: initial,
        }
    }

    async fn open_existing(
        self: &Arc<Self>,
        fence: Fence,
        resume: ResumeSession,
        replay: bool,
    ) -> Result<SessionOpened, DriverError> {
        self.check(fence)?;
        let ResumeSession {
            session_id,
            store,
            open,
        } = resume;
        self.read_config_in(&open.cwd).await?;
        let (initial, config, defaults) = self.prepare(&open);
        {
            let mut state = self.state();
            state.resuming = true;
            if !replay {
                state.goal.resumed();
            }
        }
        if open.instructions.is_some() {
            // A loaded thread keeps the instructions it was loaded with:
            // unload it first (the resume below waits out "is closing").
            self.unsubscribe(&session_id).await;
        }
        self.state().root = Some(session_id.clone());
        if let Err(error) = self.claim(&session_id) {
            self.abandon_resume();
            return Err(error);
        }
        let cwd = open.cwd.to_string_lossy().into_owned();
        // Never a per-thread `modelProvider`: the launch defines providers
        // (`config` repeats the definitions), and the one a thread was saved
        // with may be gone.
        let params = ThreadResumeParams {
            thread_id: session_id.clone(),
            path: store.map(|path| path.to_string_lossy().into_owned()),
            model: defaults.model.clone(),
            cwd: Some(cwd.clone()),
            approval_policy: defaults.approval_policy.clone(),
            approvals_reviewer: defaults.approvals_reviewer.clone(),
            sandbox: defaults.sandbox.clone(),
            permissions: defaults.permissions.clone(),
            config: (!config.is_empty()).then(|| config.clone()),
            developer_instructions: open.instructions.clone(),
            exclude_turns: Some(true),
            ..ThreadResumeParams::default()
        };
        let resumed = self
            .call_ok(session::with_unarchive(&self.transport, &session_id, || {
                self.transport.call::<ThreadResume>(&params)
            }))
            .await;
        let resumed = match resumed {
            Ok(resumed) => resumed,
            Err(error) => {
                self.abandon_resume();
                return Err(error);
            }
        };
        if resumed.thread.id != session_id {
            // What is sent would go to a thread nobody asked for.
            self.unsubscribe(&resumed.thread.id).await;
            self.abandon_resume();
            let message = format!("Codex opened {} for {session_id}", resumed.thread.id);
            let failure = Failure::new(FailureClass::Request, message);
            return Err(DriverError::failed(failure));
        }
        self.check_provider(resumed.model_provider.as_deref())?;
        let thread = ThreadInfo {
            id: session_id.clone(),
            cwd: cwd.clone(),
            config,
            instructions: open.instructions,
        };
        let opened = self.opened(thread, Effective::from_resume(&resumed), initial);
        let deferred = {
            let mut state = self.state();
            state.resuming = false;
            state.deferred_name.take()
        };
        if let Some(name) = deferred {
            if let Err(error) = self.set_name(&session_id, &name).await {
                tracing::debug!(
                    target: "codeg_lib::drivers::codex",
                    "[codex] deferred rename of {session_id}: {error}"
                );
            }
        }
        if replay {
            let turns = self
                .call_ok(session::list_turns(&self.transport, &session_id))
                .await?;
            {
                let mut state = self.state();
                let events = state.items.replay_turns(&session_id, &turns, |turn| {
                    Some(TurnId::new(turn.id.clone()))
                });
                state.emit_all(events);
            }
            self.flush();
        }
        self.watch_commands(cwd);
        self.spawn_look_up(true);
        Ok(opened)
    }

    /// A resume that failed: release the thread it claimed.
    fn abandon_resume(&self) {
        {
            let mut state = self.state();
            state.resuming = false;
            state.root = None;
            state.goal = GoalCards::default();
        }
        for task in lock(&self.loops).drain(..) {
            task.abort();
        }
    }

    /// Codex named the turn `native` it runs the dispatch `op_id` in.
    fn bind_turn(self: &Arc<Self>, op_id: &str, thread: &str, native: &str) {
        let cancel = {
            let mut state = self.state();
            state.turns.bind_response(op_id, native);
            if let Some(end) = state.turns.take_end(native) {
                state.out.push(Out::Ended(end));
            }
            state.items.turn_started(thread, native);
            // A frame may have named it first, and interrupted it then.
            state.turns.take_cancel()
        };
        if let Some(bound) = cancel {
            self.spawn_interrupt(thread.to_owned(), bound, false);
        }
        self.flush();
    }

    async fn pause_goal(&self, thread: &str) -> Result<(), DriverError> {
        let params = ThreadGoalSetParams {
            thread_id: thread.to_owned(),
            status: Some(ThreadGoalStatus::Paused),
            ..ThreadGoalSetParams::default()
        };
        self.call_ok(self.transport.call::<ThreadGoalSet>(&params))
            .await
            .map(|_| ())
    }

    async fn clear_goal(&self, thread: &str) -> Result<(), DriverError> {
        let params = ThreadGoalClearParams {
            thread_id: thread.to_owned(),
            origin: None,
        };
        self.call_ok(self.transport.call::<ThreadGoalClear>(&params))
            .await
            .map(|_| ())
    }

    fn end_dispatch(&self, op_id: &str) {
        let mut state = self.state();
        state
            .turns
            .dispatching
            .retain(|dispatching| dispatching.op_id != op_id);
    }

    /// A mode change not sent yet (D3's `Overrides::settings_update`):
    /// send it now.
    async fn send_settings(&self, thread: &str) -> Result<(), DriverError> {
        let update = {
            let state = self.state();
            state.overrides.settings_update(&state.sources, thread)
        };
        let Some(update) = update else {
            return Ok(());
        };
        self.call_ok(self.transport.call::<ThreadSettingsUpdate>(&update))
            .await?;
        self.state().overrides.settings_sent();
        Ok(())
    }

    /// The answer to an async question or a plan review, as the user's next
    /// message: a steer while a turn runs, a turn of its own otherwise.
    fn send_answer(self: &Arc<Self>, thread: &str, text: String) {
        let thread = thread.to_owned();
        let (active, settings) = {
            let state = self.state();
            let active = state.turns.active().map(|turn| turn.id.clone());
            (active, state.settings())
        };
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            if let Some(inner) = weak.upgrade() {
                inner.deliver_answer(thread, text, active, settings).await;
            }
        });
    }

    async fn deliver_answer(
        &self,
        thread: String,
        text: String,
        active: Option<String>,
        settings: Settings,
    ) {
        let input = vec![UserInput::text(text)];
        if let Some(native) = active {
            let params = TurnSteerParams {
                thread_id: thread.clone(),
                input: input.clone(),
                expected_turn_id: native,
                ..TurnSteerParams::default()
            };
            let steered = self
                .guarded(self.transport.call::<TurnSteer>(&params))
                .await;
            match steered {
                Some(Ok(_)) | None => return,
                // The turn settled first, or won't take a steer: a turn of
                // its own then.
                Some(Err(RequestError::Rpc { .. })) => {}
                Some(Err(error)) => {
                    self.answer_lost(&thread, &error);
                    return;
                }
            }
        }
        let mut params = TurnStartParams {
            thread_id: thread.clone(),
            input,
            ..TurnStartParams::default()
        };
        settings.turn_start(&mut params);
        // This turn belongs to the answer, even if an ordinary dispatch
        // races its turn/started notification (as for an ended command).
        let own = {
            let mut state = self.state();
            let own = state.is_root(&thread);
            if own {
                state.turns.starts_own();
            }
            own
        };
        let started = self
            .guarded(self.transport.call::<TurnStart>(&params))
            .await;
        if own {
            let native = started
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .map(|started| started.turn.id.as_str());
            self.state().turns.own_started(native);
        }
        if let Some(Err(error)) = started {
            self.answer_lost(&thread, &error);
        }
    }

    /// An answer Codex didn't take: its card is gone, so say so.
    fn answer_lost(&self, thread: &str, error: &RequestError) {
        // The process went: the session's end says it, and is its last word.
        if matches!(error, RequestError::Closed { .. }) {
            return;
        }
        self.notice(
            thread,
            NoticeSeverity::Error,
            "Codex did not take your answer".to_owned(),
            Some(error.to_string()),
        );
        self.flush();
    }
}

/// The root turn a notification names, and whether it is work in that turn
/// (so an unknown one is a turn the agent started).
fn turn_of(notification: &ServerNotification) -> Option<(String, bool)> {
    use ServerNotification as N;
    let (turn, starts) = match notification {
        N::TurnStarted(started) => (&started.turn.id, true),
        N::TurnCompleted(completed) => (&completed.turn.id, false),
        N::TurnPlanUpdated(plan) => (&plan.turn_id, true),
        N::ItemStarted(started) => (&started.turn_id, true),
        // A command in the background writes and ends after its turn.
        N::CommandExecutionOutputDelta(_) => return None,
        N::ItemCompleted(completed)
            if matches!(completed.item, ThreadItem::CommandExecution(_)) =>
        {
            return None
        }
        N::ItemCompleted(completed) => (&completed.turn_id, true),
        N::AgentMessageDelta(delta)
        | N::PlanDelta(delta)
        | N::FileChangeOutputDelta(delta) => (&delta.turn_id, true),
        N::ReasoningSummaryTextDelta(delta) => (&delta.turn_id, true),
        N::ReasoningSummaryPartAdded(part) => (&part.turn_id, true),
        N::ReasoningTextDelta(delta) => (&delta.turn_id, true),
        N::FileChangePatchUpdated(patch) => (&patch.turn_id, true),
        N::McpToolCallProgress(progress) => (&progress.turn_id, true),
        N::Error(error) => (error.turn_id.as_ref()?, false),
        _ => return None,
    };
    (!turn.is_empty()).then(|| (turn.clone(), starts))
}

/// Whether Codex started `turn` of the root by itself, to go on with what an
/// earlier turn began. (It says so of a sub-agent's turns as well.)
fn woken(turn: &types::Turn) -> bool {
    turn.root_turn_id
        .as_ref()
        .is_some_and(|root| *root != turn.id)
}

/// What a session reports when its app-server is gone: the transport's
/// close (cause, exit status, last stderr line, sanitized), retryable.
fn exit_failure(closed: &TransportClosed) -> Failure {
    let mut failure = Failure::new(FailureClass::Transport, closed.to_string());
    failure.native_code = Some(Failure::PROCESS_EXITED.to_owned());
    failure.retryable = true;
    failure
}

/// One thread's frames, in order, until the transport closes or `close`.
async fn run_thread(
    weak: Weak<Inner>,
    mut subscription: ThreadSubscription,
    shutdown: CancellationToken,
) {
    let thread = subscription.thread_id().to_owned();
    loop {
        let event = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            event = subscription.next() => event,
        };
        let Some(event) = event else {
            break;
        };
        let Some(inner) = weak.upgrade() else {
            break;
        };
        let last = matches!(event.kind, EventKind::Closed(_));
        inner.on_event(&thread, event.kind).await;
        if last {
            break;
        }
    }
}

/// `thread/settings/update` carrying the session's per-turn settings too,
/// so a compaction runs with them.
fn compact_settings(
    overrides: &Overrides,
    sources: &OptionSources,
    thread: &str,
) -> ThreadSettingsUpdateParams {
    let mut update = overrides
        .settings_update(sources, thread)
        .unwrap_or_else(|| ThreadSettingsUpdateParams {
            thread_id: thread.to_owned(),
            ..ThreadSettingsUpdateParams::default()
        });
    let settings = Settings::of(overrides, sources);
    update.model = settings.model;
    update.effort = settings.effort;
    update.service_tier = settings.service_tier;
    update.collaboration_mode = settings.collaboration_mode;
    update
}

// ---------------------------------------------------------------------------
// AgentDriver.
// ---------------------------------------------------------------------------

#[async_trait]
impl AgentDriver for CodexDriver {
    async fn initialize(&self, fence: Fence) -> Result<Initialized, DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let sources = inner
            .guarded(inner.option_sources())
            .await
            .ok_or(DriverError::Closed)?;
        let options = {
            let mut state = inner.state();
            state.sources = sources;
            state.reconcile();
            state.options()
        };
        Ok(Initialized {
            capabilities: declared_caps(),
            options,
            version: inner.version.clone(),
        })
    }

    async fn new_session(
        &self,
        fence: Fence,
        mut open: OpenSession,
    ) -> Result<SessionOpened, DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let one_shot = open.one_shot.is_some();
        if one_shot {
            // Its folder is Codeg's own: named untrusted for the thread, so
            // Codex never saves a trust for it in the user's config.
            open.trust = TrustDecision::Unattended;
        }
        inner.read_config_in(&open.cwd).await?;
        let (initial, mut config, _) = inner.prepare(&open);
        if one_shot {
            let state = inner.state();
            let user = state.sources.config.as_ref().map(|read| &read.config);
            session::without_mcp_servers(&mut config, user);
        }
        let cwd = open.cwd.to_string_lossy().into_owned();
        let mut params = ThreadStartParams {
            cwd: Some(cwd.clone()),
            config: (!config.is_empty()).then(|| config.clone()),
            developer_instructions: open.instructions.clone(),
            // No rollout, and no environment for the shell and file tools
            // (README, "Isolated dynamic tools"). The app-server never writes
            // a title itself, so there is none to turn off.
            ephemeral: one_shot.then_some(true),
            environments: one_shot.then(Vec::new),
            disable_implicit_project_trust: inner.disable_implicit_trust.then_some(true),
            ..ThreadStartParams::default()
        };
        {
            let state = inner.state();
            state.overrides.thread_start(&state.sources, &mut params);
        }
        let started = inner
            .call_ok(inner.transport.call::<ThreadStart>(&params))
            .await?;
        let thread_id = started.thread.id.clone();
        {
            let mut state = inner.state();
            state.root = Some(thread_id.clone());
        }
        inner.claim(&thread_id)?;
        inner.check_provider(started.model_provider.as_deref())?;
        let thread = ThreadInfo {
            id: thread_id,
            cwd: cwd.clone(),
            config,
            instructions: open.instructions,
        };
        let opened = inner.opened(thread, Effective::from_start(&started), initial);
        if !one_shot {
            inner.watch_commands(cwd);
        }
        Ok(opened)
    }

    async fn load_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.inner.open_existing(fence, resume, true).await
    }

    async fn resume_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        self.inner.open_existing(fence, resume, false).await
    }

    /// Codex lists the turns a fork inherits only once it has opened the thread
    /// they are in (`fork-chain-b`). By its id, so that one it knows already stays
    /// where it is, whatever went on there since.
    async fn learn_sessions(
        &self,
        fence: Fence,
        ancestors: &[String],
        open: &OpenSession,
    ) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        if ancestors.is_empty() {
            return Ok(());
        }
        inner.read_config_in(&open.cwd).await?;
        // Nothing runs in them: they start none of the user's servers.
        let trust = trust::thread_trust_config(&TrustDecision::Unattended, &open.cwd);
        let base = &inner.split.config;
        let mut config = session::thread_config(base, &inner.connection_env, &[], trust);
        {
            let state = inner.state();
            let user = state.sources.config.as_ref().map(|read| &read.config);
            session::without_mcp_servers(&mut config, user);
        }
        for thread in ancestors {
            // One that is open here Codex knows.
            let Ok(frames) = inner.subscribe(thread) else {
                continue;
            };
            let params = ThreadResumeParams {
                thread_id: thread.clone(),
                config: Some(config.clone()),
                exclude_turns: Some(true),
                ..ThreadResumeParams::default()
            };
            let opened = inner
                .guarded(inner.transport.call::<ThreadResume>(&params))
                .await;
            let known = match opened {
                None => Err(DriverError::Closed),
                Some(Ok(_)) => {
                    inner.unsubscribe(thread).await;
                    Ok(())
                }
                // It knows these, too: one the user put away stays away, and one
                // that a terminal has open is left to it.
                Some(Err(error))
                    if session::is_archived(&error) || session::is_open_elsewhere(&error) =>
                {
                    Ok(())
                }
                Some(Err(error)) => Err(DriverError::failed(limits::request_failure(&error))),
            };
            drop(frames);
            known?;
        }
        Ok(())
    }

    async fn prompt(&self, fence: Fence, dispatch: Dispatch) -> DispatchOutcome {
        let inner = &self.inner;
        if let Err(error) = inner.check(fence) {
            return DispatchOutcome::Rejected {
                failure: Failure::new(FailureClass::Transport, error.to_string()),
            };
        }
        let opened = {
            let mut state = inner.state();
            if state.closing {
                return DispatchOutcome::Rejected {
                    failure: Failure::new(FailureClass::Transport, "the session is closing"),
                };
            }
            let Some(opened) = state.thread.clone() else {
                return DispatchOutcome::Rejected {
                    failure: Failure::new(FailureClass::Request, "no Codex thread is open"),
                };
            };
            state.withdraw_plan_review();
            state.went_on();
            opened
        };
        inner.flush();
        if let Some(command) = commands::parse(&dispatch.input) {
            return inner.run_command(&dispatch, &opened, command).await;
        }
        let thread = opened.id;
        let (params, model) = {
            let mut state = inner.state();
            let settings = state.settings();
            let input = turn::prompt_input(&dispatch.input);
            let image = input.iter().any(|part| matches!(part, UserInput::Image(_)));
            if image && !options::takes_images(&state.sources, &state.overrides) {
                return DispatchOutcome::Rejected {
                    failure: Failure::new(
                        FailureClass::Request,
                        "The current model does not support image input",
                    ),
                };
            }
            let mut params = TurnStartParams {
                thread_id: thread.clone(),
                input,
                client_user_message_id: Some(dispatch.op_id.clone()),
                ..TurnStartParams::default()
            };
            settings.turn_start(&mut params);
            let model = settings.model.clone().or_else(|| state.model_of(None));
            state.turns.dispatching.push(Dispatching {
                op_id: dispatch.op_id.clone(),
                turn: dispatch.turn.clone(),
                settings,
                review: false,
                native: None,
                cancel: false,
            });
            (params, model)
        };
        if let Some(failure) = inner.signed_out().await {
            inner.end_dispatch(&dispatch.op_id);
            return DispatchOutcome::Rejected { failure };
        }
        // A mode change that didn't reach Codex yet goes first.
        if let Err(error) = inner.send_settings(&thread).await {
            inner.end_dispatch(&dispatch.op_id);
            return commands::refused(error);
        }
        let mut echoes = inner.echoes.subscribe();
        let started = inner
            .guarded(inner.transport.call::<TurnStart>(&params))
            .await;
        let native = match started {
            Some(Ok(started)) => started.turn.id,
            Some(Err(error)) => {
                inner.end_dispatch(&dispatch.op_id);
                let rate_limits = inner.transport.rate_limits();
                return match &error {
                    RequestError::Rpc { error, .. } => DispatchOutcome::Rejected {
                        failure: limits::classify_rpc_error(
                            &inner.limit_cx(model.as_deref(), rate_limits.as_ref()),
                            error,
                        ),
                    },
                    RequestError::Encode { .. } => DispatchOutcome::Rejected {
                        failure: Failure::new(FailureClass::Request, error.to_string()),
                    },
                    // Sent, or maybe sent: whether it runs is unknown.
                    _ => DispatchOutcome::Unknown,
                };
            }
            None => {
                inner.end_dispatch(&dispatch.op_id);
                return DispatchOutcome::Unknown;
            }
        };
        inner.bind_turn(&dispatch.op_id, &thread, &native);
        // Wait (briefly) for the prompt's echo.
        let wait = tokio::time::sleep(turn::ECHO_WAIT);
        tokio::pin!(wait);
        loop {
            let echoed = inner
                .state()
                .turns
                .get(&native)
                .is_some_and(|turn| turn.echoed);
            if echoed {
                break;
            }
            tokio::select! {
                changed = echoes.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                () = &mut wait => break,
                () = inner.shutdown.cancelled() => break,
            }
        }
        // Decided under the lock: an echo after this goes as an update.
        let outcome = {
            let mut state = inner.state();
            match state.turns.get_mut(&native) {
                Some(turn) if turn.echoed => DispatchOutcome::Accepted,
                Some(turn) => {
                    turn.admitted = true;
                    DispatchOutcome::Admitted
                }
                None => DispatchOutcome::Admitted,
            }
        };
        inner.end_dispatch(&dispatch.op_id);
        inner.flush();
        outcome
    }

    async fn cancel(&self, fence: Fence) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        inner.stop(false);
        Ok(())
    }

    async fn cancel_all(&self, fence: Fence) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        inner.stop(true);
        Ok(())
    }

    fn stop_verdict(&self, fence: Fence) -> StopVerdict {
        let inner = &self.inner;
        if inner.check(fence).is_err() {
            return StopVerdict::Settle;
        }
        // The process went: `exited` says so next.
        if inner.transport.is_closed() {
            return StopVerdict::Wait;
        }
        // A late answer to the turn's start stays with it ([`turn`]), so an
        // answered stop leaves nothing for the next prompt to run into.
        if !inner.state().turns.stop_unanswered() {
            return StopVerdict::Settle;
        }
        let reserved = lock(&inner.lease)
            .as_mut()
            .is_some_and(ServerLease::reserve);
        if reserved {
            StopVerdict::Restart
        } else {
            StopVerdict::Wait
        }
    }

    async fn set_option(
        &self,
        fence: Fence,
        id: &str,
        value: OptionValue,
    ) -> Result<SetterOutcome, DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let (applied, thread, before) = {
            let mut state = inner.state();
            let before = state.overrides.clone();
            let applied = options::apply(&mut state.overrides, id, &value);
            let thread = state.thread.as_ref().map(|thread| thread.id.clone());
            (applied, thread, before)
        };
        let applied = match applied {
            Ok(applied) => applied,
            Err(error) => {
                return Ok(SetterOutcome::Refused {
                    message: error.to_string(),
                })
            }
        };
        let outcome = match (applied, thread) {
            (NativeApply::ImmediateSettings, Some(thread)) => {
                match inner.send_settings(&thread).await {
                    Ok(()) => Ok(SetterOutcome::Confirmed { current: value }),
                    Err(DriverError::Closed) => return Err(DriverError::Closed),
                    Err(error) => {
                        // Refused, it doesn't go out with the next prompt.
                        let mut state = inner.state();
                        let overrides = &mut state.overrides;
                        overrides.mode = before.mode;
                        overrides.settings_pending = before.settings_pending;
                        overrides.profile_applied = before.profile_applied;
                        Ok(SetterOutcome::Refused {
                            message: error.to_string(),
                        })
                    }
                }
            }
            // No thread yet: `thread/start` carries it.
            (NativeApply::ImmediateSettings, None) | (NativeApply::NextTurn, _) => {
                Ok(SetterOutcome::Accepted)
            }
            (NativeApply::NewSession, _) => Ok(SetterOutcome::NotExecuted),
        };
        // Codex says nothing of what waits for the next turn, nor of the
        // effort levels that come with another model.
        {
            let mut state = inner.state();
            let options = state.options();
            state.patch(SessionPatch {
                options: Some(options),
                ..SessionPatch::default()
            });
        }
        inner.flush();
        outcome
    }

    async fn respond(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
    ) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let open = inner
            .state()
            .requests
            .remove(request_id)
            .ok_or_else(|| DriverError::UnknownRequest(request_id.clone()))?;
        let result = match requests::answer(&open.pending, &answer) {
            Ok(result) => result,
            Err(error) => {
                // Nothing was sent: the request stays open.
                inner.state().requests.insert(request_id.clone(), open);
                return Err(error);
            }
        };
        if open.pending.is_message() {
            if open.pending.implements_plan(&answer) {
                inner.state().set_plan(false);
                inner.flush();
            }
            // The answer goes in as the user's words.
            if let Some(text) = result.as_str().filter(|text| !text.trim().is_empty()) {
                inner.send_answer(&open.thread, text.to_owned());
            }
            return Ok(());
        }
        let Some(rpc) = open.pending.rpc_id() else {
            return Ok(());
        };
        inner.transport.respond(rpc, &result).map_err(|error| {
            DriverError::failed(Failure::new(FailureClass::Transport, error.to_string()))
        })
    }

    /// Codex takes no words with it. An asynchronous question and a plan review
    /// hold nothing up, and no answer refuses them: their card goes.
    async fn refuse_once(
        &self,
        fence: Fence,
        request_id: &RequestId,
        _note: &str,
    ) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let open = inner
            .state()
            .requests
            .remove(request_id)
            .ok_or_else(|| DriverError::UnknownRequest(request_id.clone()))?;
        let Some(rpc) = open.pending.rpc_id() else {
            return Ok(());
        };
        let sent = match requests::refusal_once(&open.pending) {
            Refusal::Respond(result) => inner.transport.respond(rpc, &result),
            Refusal::Error(error) => inner.transport.respond_error(rpc, &error),
            Refusal::Nothing => return Ok(()),
        };
        sent.map_err(|error| {
            DriverError::failed(Failure::new(FailureClass::Transport, error.to_string()))
        })
    }

    async fn close(&self, fence: Fence) -> Result<(), DriverError> {
        let inner = &self.inner;
        if fence != inner.fence {
            return Err(DriverError::StaleFence {
                current: inner.fence,
                got: fence,
            });
        }
        let (pending, root) = {
            let mut state = inner.state();
            if state.closed {
                return Ok(());
            }
            state.closing = true;
            let pending: Vec<OpenRequest> = state.requests.drain().map(|(_, open)| open).collect();
            (pending, state.root.clone())
        };
        // Codex is told no; the broker withdraws them on Codeg's side.
        for open in &pending {
            inner.refuse(&open.pending);
        }
        // One that is ended with the session is asked nothing more.
        let reserved = lock(&inner.lease)
            .as_ref()
            .is_some_and(ServerLease::is_reserved);
        if !reserved && !inner.transport.is_closed() {
            inner.stop_work().await;
        }
        {
            let mut state = inner.state();
            state.end_children(StopReason::Cancelled);
            let ended = state.items.end_background();
            state.emit_all(ended);
        }
        inner.flush();
        // Whether the thread may still be open there: Codex lets nobody else
        // write one that is.
        let mut held = false;
        if let (Some(root), false) = (root, reserved || inner.transport.is_closed()) {
            let mut closed = inner.root_closed.subscribe();
            let params = ThreadIdParams::new(&root);
            let unsubscribe = inner.transport.call::<ThreadUnsubscribe>(&params);
            let answer = tokio::time::timeout(UNSUBSCRIBE_WAIT, unsubscribe).await;
            held = match answer.map(|answer| answer.map(|answer| answer.status)) {
                Ok(Ok(ThreadUnsubscribeStatus::NotLoaded)) => false,
                Ok(Ok(ThreadUnsubscribeStatus::Unsubscribed)) => {
                    let closed = closed.wait_for(|closed| *closed);
                    tokio::time::timeout(THREAD_CLOSED_WAIT, closed).await.is_err()
                }
                _ => true,
            };
        }
        {
            let mut state = inner.state();
            state.closed = true;
            state.out.clear();
        }
        // A delivery in progress finishes before close returns.
        drop(lock(&inner.delivery));
        inner.shutdown.cancel();
        // The next session on this app-server can claim the thread then.
        inner.stop_reading().await;
        let lease = lock(&inner.lease).take();
        let ended = match lease {
            Some(lease) => lease.end().await,
            None => Ok(()),
        };
        inner.pool.close_idle();
        // Ended with its last session, it takes the thread along.
        if let Some(gone) = inner.transport.ending().filter(|_| held) {
            let _ = tokio::time::timeout(SERVER_GONE_WAIT, gone).await;
        }
        ended.map_err(|error| DriverError::failed(limits::pool_failure(&error)))
    }

    async fn exited(&self, fence: Fence) -> Failure {
        let inner = &self.inner;
        if fence == inner.fence {
            let mut exited = inner.exited.subscribe();
            let failure = exited.wait_for(Option::is_some).await.ok().and_then(|f| f.clone());
            if let Some(failure) = failure {
                return failure;
            }
        }
        std::future::pending().await
    }

    async fn set_title(&self, fence: Fence, title: &str) -> Result<(), DriverError> {
        self.set_thread_name(fence, title).await
    }

    fn steering(&self) -> Option<&dyn Steering> {
        Some(self)
    }

    fn forking(&self) -> Option<&dyn Forking> {
        Some(self)
    }

    fn rewinding(&self) -> Option<&dyn Rewinding> {
        Some(self)
    }

    fn compacting(&self) -> Option<&dyn Compacting> {
        Some(self)
    }

    fn task_control(&self) -> Option<&dyn TaskControl> {
        Some(self)
    }

    fn goals(&self) -> Option<&dyn Goals> {
        Some(self)
    }
}

// ---------------------------------------------------------------------------
// Optional capabilities.
// ---------------------------------------------------------------------------

#[async_trait]
impl Steering for CodexDriver {
    async fn steer(&self, fence: Fence, dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        // A command waits for its turn to be one.
        if commands::parse(&dispatch.input).is_some() {
            return Ok(SteerOutcome::PromptRequired);
        }
        let params = {
            let mut state = inner.state();
            let Some(thread) = state.thread.as_ref().map(|thread| thread.id.clone()) else {
                return Ok(SteerOutcome::PromptRequired);
            };
            let settings = state.settings();
            let Some(active) = state.turns.active() else {
                return Ok(SteerOutcome::PromptRequired);
            };
            let native = active.id.clone();
            let waits = active
                .turn
                .as_ref()
                .is_some_and(|turn| state.turn_has_request(&turn.turn_id));
            // Settings of its own, or an approval open: the shell queues it.
            if waits || !settings.steers_into(&active.settings) {
                return Ok(SteerOutcome::PromptRequired);
            }
            if let Some(turn) = state.turns.get_mut(&native) {
                turn.steers.push_back(dispatch.op_id.clone());
            }
            TurnSteerParams {
                thread_id: thread,
                input: turn::prompt_input(&dispatch.input),
                expected_turn_id: native,
                client_user_message_id: Some(dispatch.op_id.clone()),
                additional_context: None,
            }
        };
        let steered = inner
            .guarded(inner.transport.call::<TurnSteer>(&params))
            .await;
        if !matches!(steered, Some(Ok(_))) {
            // Not taken: no echo will consume it.
            if let Some(turn) = inner.state().turns.get_mut(&params.expected_turn_id) {
                turn.steers.retain(|op_id| *op_id != dispatch.op_id);
            }
        }
        match steered {
            Some(Ok(_)) => Ok(SteerOutcome::Injected),
            // The turn settled first, or won't take a steer.
            Some(Err(RequestError::Rpc { .. })) => Ok(SteerOutcome::PromptRequired),
            Some(Err(error)) => Err(DriverError::failed(limits::request_failure(&error))),
            None => Err(DriverError::Closed),
        }
    }
}

#[async_trait]
impl Forking for CodexDriver {
    async fn fork(&self, fence: Fence, at: Option<ItemId>) -> Result<Forked, DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let parent = inner.root_thread()?;
        let (last_turn_id, defaults) = {
            let state = inner.state();
            if state.turns.active().is_some() || !state.turns.dispatching.is_empty() {
                return Err(requests::invalid_input(
                    "a turn is running; fork the conversation once it ends",
                ));
            }
            let last_turn_id = match &at {
                Some(item) => Some(state.native_turn(&parent.id, item)?),
                None => None,
            };
            // What the parent runs with now, not what it was opened with.
            // Always a model: a fork without one takes the config's default.
            let mut defaults = ThreadDefaults::of(&state.overrides, &state.sources);
            defaults.model = state.current_model();
            (last_turn_id, defaults)
        };
        let params = ThreadForkParams {
            thread_id: parent.id.clone(),
            last_turn_id,
            model: defaults.model.clone(),
            cwd: Some(parent.cwd.clone()),
            approval_policy: defaults.approval_policy.clone(),
            approvals_reviewer: defaults.approvals_reviewer.clone(),
            sandbox: defaults.sandbox.clone(),
            permissions: defaults.permissions.clone(),
            config: (!parent.config.is_empty()).then(|| parent.config.clone()),
            developer_instructions: parent.instructions.clone(),
            exclude_turns: Some(true),
            ..ThreadForkParams::default()
        };
        let forked = inner
            .call_ok(session::with_unarchive(&inner.transport, &parent.id, || {
                inner.transport.call::<ThreadFork>(&params)
            }))
            .await?;
        let effective = Effective::from_fork(&forked);
        let session_id = forked.thread.id;
        // The last step that can fail comes before the parent is let go.
        let subscription = match inner.subscribe(&session_id) {
            Ok(subscription) => subscription,
            Err(error) => {
                inner.unsubscribe(&session_id).await;
                return Err(error);
            }
        };
        inner.stop_reading().await;
        let fork = ThreadInfo {
            id: session_id.clone(),
            ..parent.clone()
        };
        let pending = {
            let mut state = inner.state();
            let open = !state.closing && !state.closed;
            open.then(|| state.replace_root(fork, effective))
        };
        let Some(pending) = pending else {
            // `close` came first: it let the parent go.
            drop(subscription);
            inner.unsubscribe(&session_id).await;
            return Err(DriverError::Closed);
        };
        // A delivery of the parent's in progress finishes first.
        drop(lock(&inner.delivery));
        inner.root_closed.send_replace(false);
        inner.read_frames(subscription);
        for open in &pending {
            inner.refuse(&open.pending);
        }
        inner.flush();
        inner.unsubscribe(&parent.id).await;
        Ok(Forked { session_id })
    }
}

#[async_trait]
impl Rewinding for CodexDriver {
    async fn rewind(
        &self,
        fence: Fence,
        before: ItemId,
        restore_files: bool,
    ) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        if restore_files {
            return Err(DriverError::Unsupported {
                op: "rewinding files",
            });
        }
        let thread = inner.root_thread()?;
        let native = inner.state().native_turn(&thread.id, &before)?;
        let params = ThreadRevertParams {
            thread_id: thread.id.clone(),
            before_turn_id: native.clone(),
        };
        inner
            .call_ok(inner.transport.call::<ThreadRevert>(&params))
            .await?;
        {
            let mut state = inner.state();
            let reverted = state.items.turns_from(&thread.id, &native);
            let removed: HashSet<_> = reverted
                .iter()
                .filter_map(|turn| state.turns.turn_ref(turn).map(|turn| turn.turn_id))
                .collect();
            state.withdraw(CancelCause::AgentWithdrew, |open| {
                open.outlives_turn && open.turn_id.as_ref().is_some_and(|id| removed.contains(id))
            });
            // The whole turn goes. `before` may be a later message of it (a
            // steer), or one history shows without its first.
            let first = state.items.rewind_anchor(&thread.id, &native);
            if first != before {
                state.emit(AgentEvent::ThreadTruncate { item_id: before });
            }
            state.emit(AgentEvent::ThreadTruncate { item_id: first });
            let restored = state.items.forget_turns(&thread.id, &reverted);
            state.emit_all(restored);
            state.turns.forget(&reverted);
            state.went_on();
        }
        inner.flush();
        Ok(())
    }
}

#[async_trait]
impl Compacting for CodexDriver {
    async fn compact(&self, fence: Fence) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let thread = inner.root_thread()?;
        // The compaction runs with the session's current settings.
        let update = {
            let state = inner.state();
            compact_settings(&state.overrides, &state.sources, &thread.id)
        };
        inner
            .call_ok(inner.transport.call::<ThreadSettingsUpdate>(&update))
            .await?;
        inner.state().overrides.settings_sent();
        let params = ThreadIdParams::new(&thread.id);
        inner
            .call_ok(inner.transport.call::<ThreadCompactStart>(&params))
            .await?;
        Ok(())
    }
}

#[async_trait]
impl TaskControl for CodexDriver {
    async fn stop_task(&self, fence: Fence, task_id: &str) -> Result<bool, DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let thread = inner.root_thread()?;
        let child = inner.state().running_child(task_id);
        if let Some(native) = child {
            // With what it runs: nothing else stops that once it ended. Its
            // end is told by itself.
            let stop = inner.state().stop_turn(task_id.to_owned(), native, true);
            inner.transport.urge();
            let inner = Arc::clone(inner);
            let stopping = tokio::spawn(async move { inner.interrupt(stop).await });
            return stopping.await.ok().flatten().ok_or(DriverError::Closed);
        }
        inner.state().items.stop_process(&thread.id, task_id);
        match inner.terminate_process(&thread.id, task_id).await {
            None | Some(Err(RequestError::Closed { .. })) => Err(DriverError::Closed),
            Some(Ok(terminated)) => Ok(terminated),
            // Not a running task (or no such method): nothing was stopped.
            Some(Err(_)) => Ok(false),
        }
    }
}

#[async_trait]
impl Goals for CodexDriver {
    async fn goal(&self, fence: Fence, action: GoalAction) -> Result<(), DriverError> {
        let inner = &self.inner;
        inner.check(fence)?;
        let thread = inner.root_thread()?;
        if action == GoalAction::Resume {
            return inner.resume_goal(&thread.id).await;
        }
        // The turn working on the goal is stopped first.
        let active = inner.state().turns.active().map(|turn| turn.id.clone());
        if let Some(native) = active {
            let stop = inner.state().stop_turn(thread.id.clone(), native, false);
            inner.interrupt(stop).await;
        }
        match action {
            GoalAction::Clear => inner.clear_goal(&thread.id).await,
            _ => inner.pause_goal(&thread.id).await,
        }
    }
}

// ---------------------------------------------------------------------------
// A scripted app-server for tests.
// ---------------------------------------------------------------------------

/// App-servers in memory, for this crate's tests and the driver contract
/// suite: each spawn gets a [`testing::FakeCodex`] over in-memory pipes.
#[cfg(any(test, feature = "test-utils"))]
pub mod testing {
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::mpsc;

    use super::lock;
    use super::pool::ServerSpawner;
    use super::transport::{CodexTransport, TransportConfig};
    use crate::driver::process::LaunchSpec;

    /// The `userAgent` a fake app-server reports (Codex 0.179.0).
    pub const USER_AGENT: &str = "codex_cli_rs/0.179.0 (Mac OS 27.2.1; arm64) xterm-256color";

    enum Line {
        Frame(String),
        Exit,
    }

    struct Shared {
        spec: LaunchSpec,
        out: mpsc::UnboundedSender<Line>,
        frames: Mutex<Option<mpsc::UnboundedReceiver<Value>>>,
        seen: Mutex<Vec<Value>>,
        lingers: Mutex<Duration>,
    }

    /// One app-server's side of the pipes. Cheap to clone.
    #[derive(Clone)]
    pub struct FakeCodex {
        shared: Arc<Shared>,
    }

    impl FakeCodex {
        /// How the pool started it.
        pub fn spec(&self) -> &LaunchSpec {
            &self.shared.spec
        }

        /// Write one frame to Codeg.
        pub fn send(&self, frame: &Value) {
            let _ = self.shared.out.send(Line::Frame(frame.to_string()));
        }

        /// Write one line as is (key order kept, unlike [`Self::send`]).
        pub fn send_line(&self, line: String) {
            let _ = self.shared.out.send(Line::Frame(line));
        }

        /// A notification.
        pub fn notify(&self, method: &str, params: Value) {
            self.send(&json!({ "method": method, "params": params }));
        }

        /// A server request with id `id`.
        pub fn request(&self, id: i64, method: &str, params: Value) {
            self.send(&json!({ "id": id, "method": method, "params": params }));
        }

        /// Answer the request `frame` with `result`.
        pub fn respond(&self, frame: &Value, result: Value) {
            self.send(&json!({ "id": frame["id"], "result": result }));
        }

        /// Refuse the request `frame`.
        pub fn respond_error(&self, frame: &Value, code: i64, message: &str) {
            self.send(&json!({
                "id": frame["id"],
                "error": { "code": code, "message": message },
            }));
        }

        /// Answer `initialize` the way Codex 0.179.0 does; `true` when
        /// `frame` was the handshake (`initialize` or `initialized`).
        pub fn handshake(&self, frame: &Value) -> bool {
            match frame["method"].as_str() {
                Some("initialize") => {
                    self.respond(
                        frame,
                        json!({
                            "userAgent": USER_AGENT,
                            "codexHome": "fake-codex-home",
                            "platformFamily": "unix",
                            "platformOs": "macos",
                        }),
                    );
                    true
                }
                Some("initialized") => true,
                _ => false,
            }
        }

        /// The process takes this long to exit once its stdin closed.
        pub fn linger(&self, lingers: Duration) {
            *lock(&self.shared.lingers) = lingers;
        }

        /// The process exits: its stdout closes.
        pub fn exit(&self) {
            let _ = self.shared.out.send(Line::Exit);
        }

        /// The frames Codeg writes, as they come. Taken once.
        pub fn frames(&self) -> mpsc::UnboundedReceiver<Value> {
            lock(&self.shared.frames)
                .take()
                .expect("the frame stream is taken once")
        }

        /// Every frame Codeg wrote so far.
        pub fn seen(&self) -> Vec<Value> {
            lock(&self.shared.seen).clone()
        }

        /// Every request with `method` Codeg wrote so far.
        pub fn requests(&self, method: &str) -> Vec<Value> {
            self.seen()
                .into_iter()
                .filter(|frame| frame["method"] == method && frame.get("id").is_some())
                .collect()
        }
    }

    type OnSpawn = Box<dyn Fn(FakeCodex) + Send + Sync>;

    /// A [`ServerSpawner`] whose app-servers are [`FakeCodex`]es; `on_spawn`
    /// sets each one up (answers its requests, plays its frames).
    pub struct ScriptedSpawner {
        on_spawn: OnSpawn,
        config: TransportConfig,
        spawned: Mutex<Vec<FakeCodex>>,
    }

    impl ScriptedSpawner {
        pub fn new(on_spawn: impl Fn(FakeCodex) + Send + Sync + 'static) -> Arc<Self> {
            Self::with_config(TransportConfig::default(), on_spawn)
        }

        /// Codeg's side of each transport runs with `config` (a small line
        /// limit makes a long frame an `EventsLost`).
        pub fn with_config(
            config: TransportConfig,
            on_spawn: impl Fn(FakeCodex) + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                on_spawn: Box::new(on_spawn),
                config,
                spawned: Mutex::new(Vec::new()),
            })
        }

        /// Every app-server started so far, in order.
        pub fn spawned(&self) -> Vec<FakeCodex> {
            lock(&self.spawned).clone()
        }
    }

    impl ServerSpawner for ScriptedSpawner {
        fn spawn(&self, spec: &LaunchSpec) -> std::io::Result<CodexTransport> {
            let (codex_out, codeg_in) = tokio::io::duplex(1 << 20);
            let (codeg_out, codex_in) = tokio::io::duplex(1 << 20);
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Line>();
            let (frame_tx, frame_rx) = mpsc::unbounded_channel::<Value>();
            let fake = FakeCodex {
                shared: Arc::new(Shared {
                    spec: spec.clone(),
                    out: out_tx,
                    frames: Mutex::new(Some(frame_rx)),
                    seen: Mutex::new(Vec::new()),
                    lingers: Mutex::new(Duration::ZERO),
                }),
            };
            tokio::spawn(async move {
                let mut stdout = codex_out;
                while let Some(line) = out_rx.recv().await {
                    match line {
                        Line::Frame(frame) => {
                            let line = format!("{frame}\n");
                            if stdout.write_all(line.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                        // Dropping stdout closes Codeg's reader.
                        Line::Exit => break,
                    }
                }
            });
            let reader = fake.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(codex_in).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    lock(&reader.shared.seen).push(frame.clone());
                    let _ = frame_tx.send(frame);
                }
                // Codex exits when its stdin closes.
                let lingers = *lock(&reader.shared.lingers);
                tokio::time::sleep(lingers).await;
                reader.exit();
            });
            lock(&self.spawned).push(fake.clone());
            (self.on_spawn)(fake);
            Ok(CodexTransport::start(
                codeg_in,
                codeg_out,
                self.config.clone(),
            ))
        }

        fn program_mtime(&self, _program: &Path) -> Option<SystemTime> {
            None
        }
    }
}
