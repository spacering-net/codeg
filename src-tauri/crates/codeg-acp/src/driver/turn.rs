//! TurnController (task A3): the one place a connection's turn boundaries are
//! decided and published (DESIGN §2.1, §2.3, §5C).
//!
//! Drivers report protocol facts through [`TurnHandle`]: a turn the agent
//! started, later delivery evidence, a consumed steer, a native turn end, a
//! hold. ConnectionShell calls the shell-facing methods as it dispatches:
//! [`TurnController::begin_prompt`] mints the logical turn a prompt runs in,
//! [`TurnController::record_dispatch`] records what the driver's `prompt`
//! returned, [`TurnController::request_cancel`] /
//! [`TurnController::settle_cancelled`] stop it, and
//! [`TurnController::session_ended`] settles what a closed session leaves
//! open. The controller alone publishes `turn.started` / `turn.completed`,
//! through the shell's [`EventSink`] with the current fence.
//!
//! Rules:
//! - One turn is open at a time. A native end, a hold or delivery evidence
//!   names its [`TurnRef`]; one naming any other turn (an earlier one, an
//!   earlier attempt of this one) is dropped, and so is every call with a
//!   stale fence. That is what makes the terminal **exactly one per
//!   `(turn_id, attempt)`**: a settled turn is never open again.
//! - A dispatch outcome only moves towards certainty: `Admitted` / `Unknown`
//!   may become anything, `Accepted` / `Rejected` / `Handled` are final.
//!   `Rejected` ends the turn with its failure; `Handled` ends it at once
//!   (`end_turn`) without waiting for the model. `Unknown` is kept as it is;
//!   nothing here resends anything.
//! - A hold ([`TurnHold`]) keeps the turn open: a native end reported while
//!   it is set is held back (the latest one wins) and goes out when the hold
//!   is released.
//! - An end on something another connection, or time, may get past (a usage
//!   limit, a refused key, a service that is down), when a [`HeldTurns`] is
//!   installed and the turn was not stopped, is deferred: the turn stays open,
//!   the hook is told, and it answers with [`TurnController::continue_held`]
//!   (same `turn_id`, `attempt + 1`) or [`TurnController::release_deferred`]
//!   (the original failure goes out, once). An attempt that was continued has
//!   no terminal of its own: the logical turn has one, published when it is
//!   really over. A `rate_limited` end may prove to be a usage limit
//!   ([`TurnController::reclassify_deferred`]); an attempt that can't go on
//!   from the native history is deferred too ([`HeldAs::HistoryRefused`]).
//! - A deferred turn may rest ([`TurnController::rest`]): nothing is done to it
//!   until someone answers, or until a moment comes.
//! - A continued attempt remembers the end it carries the turn on from: it goes
//!   out when the attempt is cut off with its session.
//! - A session closed by a move is not a turn end
//!   ([`SessionEnd::Continued`]); any other close settles the open turn.
//! - A stopped turn ([`TurnController::request_cancel`]) is not held or
//!   continued: a deferred one ends `cancelled` at once, a session end settles
//!   it `cancelled`, and neither [`TurnController::begin_attempt`] nor
//!   [`TurnController::take_parked`] takes it.
//! - Nothing starts on a dead generation: after
//!   [`TurnController::session_ended`] no turn or attempt begins until
//!   [`TurnController::set_fence`] names the next one.
//!
//! Prompt receipts (`acp::prompt_receipt`) stay with the shell: it fires
//! them from [`TurnObserver::delivery`], which reports every change of a
//! dispatch's recorded outcome. Who wants to know of one turn alone follows it
//! ([`TurnController::follow`]), and hears of a later attempt also when that
//! comes back long after the turn's end ([`TurnController::attempt_out`]).
//! Steers are recorded per turn; an injected steer is consumed and never
//! resent, a `PromptRequired` one goes out again as a prompt (the shell's job).
//!
//! Delivery: nothing is called out while the state lock is held. A step that
//! publishes (any method that may start or settle a turn, or tell the
//! observer or the hook something) decides under the state lock and queues
//! what it decided (turn events with the fence of the moment, observer and
//! hook callbacks) in an outbox; then, with the state lock released, it
//! delivers the outbox in order. A gate lets one thread at a time take such
//! steps and deliver, so events go out in the order the steps were taken,
//! each before its caller returns: a concurrent caller waits at the gate
//! while another delivers. A callback that calls back into the controller
//! (the sink, the observer or the hook, on the delivering thread)
//! passes the gate at once: it sees the state already moved on, and what it
//! queues goes out right after the callbacks queued before it. Callbacks must
//! not block on another thread that is itself calling the controller.
//! [`TurnController::set_fence`] goes through the gate too, and the new fence
//! is installed only once what the old generation queued went out: the
//! shell's order on a new generation is `session_ended`, then
//! `set_fence(new)`, then moving its sink to `new`.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::ThreadId;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AgentEvent, DispatchOutcome, Failure, FailureClass, SteerOutcome, StopReason, TurnId,
    TurnOrigin,
};

use super::{DispatchUpdate, EventSink, Fence, TurnEnd, TurnHandle, TurnHold, TurnRef};

/// How a turn ended: what its `turn.completed` carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    pub stop_reason: StopReason,
    pub failure: Option<Failure>,
}

impl TurnOutcome {
    fn cancelled() -> Self {
        Self {
            stop_reason: StopReason::Cancelled,
            failure: None,
        }
    }

    fn failed(failure: Failure) -> Self {
        Self {
            stop_reason: StopReason::Error,
            failure: Some(failure),
        }
    }
}

/// The prompt an attempt was dispatched with, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchRecord {
    pub op_id: String,
    /// `None` until the shell records what the driver's `prompt` returned (or
    /// the driver reports evidence first).
    pub outcome: Option<DispatchOutcome>,
}

/// What became of a steer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SteerState {
    /// Handed to the driver; it hasn't answered yet.
    Sent,
    /// `SteerOutcome::Injected`: pushed into the running turn. Consumed as far
    /// as the shell is concerned: never resent.
    Injected,
    /// The turn reported consuming it ([`TurnHandle::steer_consumed`]: Claude
    /// listed its uuid on a result, …). Never undone by a later outcome.
    Consumed,
    /// `SteerOutcome::PromptRequired`: the turn settled first and the steer
    /// was not consumed; the shell sends it again as a prompt.
    PromptRequired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteerRecord {
    pub op_id: String,
    pub state: SteerState,
}

/// The open turn, as the controller holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenTurn {
    pub turn: TurnRef,
    pub origin: TurnOrigin,
    /// `None` for a turn the agent started, or a continued attempt that sent
    /// nothing.
    pub dispatch: Option<DispatchRecord>,
    /// The steers sent into this turn, in order.
    pub steers: Vec<SteerRecord>,
    pub hold: Option<TurnHold>,
    /// The native end, reported while the hold kept the turn open; published
    /// when the hold is released.
    pub ended: Option<TurnOutcome>,
    /// Set while a stop or a move owns the turn: what goes out if it gives up
    /// ([`TurnController::release_deferred`]). Reports of the old session are
    /// dropped meanwhile.
    pub deferred: Option<TurnOutcome>,
    /// What the deferred turn rests on ([`TurnController::rest`]); `None` while
    /// something is done to it.
    pub rest: Option<Rest>,
    /// The end this attempt carries the turn on from
    /// ([`TurnController::begin_attempt`]); `None` for a first attempt.
    pub carried_from: Option<TurnOutcome>,
    /// Someone asked to stop it: no hold, no next attempt.
    pub cancel_requested: bool,
    /// When the logical turn began, its first attempt that is.
    pub started_at: DateTime<Utc>,
}

impl OpenTurn {
    fn new(turn: TurnRef, origin: TurnOrigin, op_id: Option<&str>) -> Self {
        Self {
            turn,
            origin,
            dispatch: op_id.map(|op_id| DispatchRecord {
                op_id: op_id.to_string(),
                outcome: None,
            }),
            steers: Vec::new(),
            hold: None,
            ended: None,
            deferred: None,
            rest: None,
            carried_from: None,
            cancel_requested: false,
            started_at: Utc::now(),
        }
    }

    fn steer_mut(&mut self, op_id: &str) -> Option<&mut SteerRecord> {
        self.steers.iter_mut().find(|steer| steer.op_id == op_id)
    }
}

/// A turn whose `turn.completed` went out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRecord {
    pub turn: TurnRef,
    pub origin: TurnOrigin,
    pub outcome: TurnOutcome,
    /// The attempt's dispatch; evidence that arrives after a quick end still
    /// lands here.
    pub dispatch: Option<DispatchRecord>,
    pub cancel_requested: bool,
    /// It was stopped, or closed with its session, as it rested
    /// ([`TurnController::rest`]): its agent had nothing left to stop.
    pub rested: bool,
    /// Its end had been deferred: whoever held it knew of its failure then, and
    /// what that said may be over by now.
    pub deferred: bool,
    /// [`OpenTurn::started_at`].
    pub started_at: DateTime<Utc>,
    /// When it was published.
    pub at: DateTime<Utc>,
}

/// What the controller knows, read in one go: the state `turn_end_hold`,
/// the idle sweeps, the steer and cancel guards and the stops read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnStatus {
    pub open: Option<OpenTurn>,
    pub last_terminal: Option<TerminalRecord>,
    /// How many `turn.completed` went out: moves only when a turn settles.
    pub completed: u64,
    /// The turn an aimed cancel (`request_cancel(Some(turn))`) last stopped.
    pub cancel_applied_for: Option<TurnRef>,
}

impl TurnStatus {
    /// The open turn waits on its connection: parked until a limit resets, or
    /// held while a stop is decided or a move carries it over. Such a turn just
    /// takes longer: the delegation, assistant and work-board timeouts don't
    /// count it.
    pub fn waiting_on_limit(&self) -> bool {
        self.open.as_ref().is_some_and(|open| {
            open.deferred.is_some() || held_on_limit(open.hold.as_ref()).is_some()
        })
    }

    /// The open turn does nothing until someone answers.
    pub fn waits_for_answer(&self) -> bool {
        let open = self.open.as_ref();
        open.is_some_and(|open| open.rest == Some(Rest::ForAnswer))
    }
}

/// How a session ended, as far as its open turn is concerned. Phase 2 maps
/// ConnectionShell's close cause onto it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    /// Closed or exited for good: a disconnect, a reconnect, a process exit
    /// or crash. The open turn settles `cancelled`, or `error` with `failure`
    /// when the exit was one; a turn that had already ended natively (held
    /// back, or deferred) settles as it ended; a turn being stopped settles
    /// `cancelled`.
    Closed { failure: Option<Failure> },
    /// Closed by a move. Not a turn end: the open turn is deferred until the
    /// continuation calls [`TurnController::begin_attempt`] or
    /// [`TurnController::release_deferred`]. A turn being stopped is not
    /// continued: it settles `cancelled`.
    Continued,
    /// Closed because the agent let a stop go unanswered, or its process went
    /// under one: another process takes the session. The turn being stopped
    /// stays open, so nothing is sent meanwhile, until the shell settles it
    /// ([`TurnController::settle_cancelled`]). Any other open turn settles as
    /// with [`Self::Closed`].
    Restarting,
}

/// What a deferred turn rests on, while nothing is done to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rest {
    /// An answer. The connection may be closed for being idle: whoever answers
    /// opens the conversation again.
    ForAnswer,
    /// A moment, when it goes on by itself.
    UntilTime,
}

/// How a turn came to be held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HeldAs {
    /// The attempt ended. Its terminal is deferred: the hook must answer with
    /// [`TurnController::continue_held`] or
    /// [`TurnController::release_deferred`]. A failure of class `rate_limited`
    /// is an ambiguous one: whether it was a usage limit is the hook's to
    /// confirm.
    Ended,
    /// The attempt is parked on a usage limit and still running (Claude ≥2.1.348
    /// `api_retry{usage_limit}`). Nothing is deferred: the hook calls
    /// [`TurnController::take_parked`] to interrupt it.
    Parked,
    /// The attempt ended because its connection can't go on from the native
    /// history another one wrote (`Failure::history_incompatible`). Deferred
    /// like [`Self::Ended`].
    HistoryRefused,
}

/// Who looks at a turn that ended on its connection before anyone hears of the
/// end (`sources::stops`). A turn stopped meanwhile settles `cancelled`, and
/// [`TurnController::begin_attempt`] then refuses it. Called outside the
/// controller's lock; it may call back (see "Delivery" in the module docs).
pub trait HeldTurns: Send + Sync {
    fn held(&self, turn: &TurnRef, failure: &Failure, how: HeldAs);

    /// `turn.completed` went out for `record.turn`, after the observer heard
    /// it.
    fn settled(&self, _record: &TerminalRecord) {}
}

/// What the shell hears from the controller. Called outside the controller's
/// lock; it may call back (see "Delivery" in the module docs).
pub trait TurnObserver: Send + Sync {
    /// The recorded outcome of the dispatch `op_id` of `turn` changed: the
    /// shell's report, or later evidence from the driver. The shell fires the
    /// prompt's receipt from here. Who follows the turn is also told what each
    /// attempt came back with, recorded or not
    /// ([`TurnController::attempt_out`]).
    fn delivery(&self, _op_id: &str, _turn: &TurnRef, _outcome: &DispatchOutcome) {}

    /// `turn.completed` went out for `record.turn`: what the turn left behind
    /// (its turn-scoped requests) is settled from here.
    fn turn_settled(&self, _record: &TerminalRecord) {}
}

pub struct TurnController {
    events: Arc<dyn EventSink>,
    state: Mutex<State>,
    /// One thread at a time takes a publishing step and delivers.
    gate: Gate,
    /// What publishing steps decided and nobody delivered yet, in order.
    outbox: Mutex<VecDeque<Outgoing>>,
    held_turns: OnceLock<Arc<dyn HeldTurns>>,
    observer: OnceLock<Arc<dyn TurnObserver>>,
}

struct State {
    /// The generation driver calls must carry, and turn events go out with.
    fence: Fence,
    /// Whether the session of `fence` is up. After [`SessionEnd`] its
    /// driver's calls are dropped until [`TurnController::set_fence`] names
    /// the next generation.
    live: bool,
    open: Option<OpenTurn>,
    last_terminal: Option<TerminalRecord>,
    completed: u64,
    cancel_applied_for: Option<TurnRef>,
    /// [`TurnController::follow`], by the turn followed.
    followers: Vec<(TurnId, Arc<dyn TurnObserver>)>,
    /// The attempts that aren't back yet ([`TurnController::attempt_out`]).
    attempts_out: Vec<TurnRef>,
}

impl State {
    fn accepts(&self, fence: Fence) -> bool {
        self.live && self.fence == fence
    }

    fn open_turn(&mut self, turn: &TurnRef) -> Option<&mut OpenTurn> {
        self.open.as_mut().filter(|open| open.turn == *turn)
    }

    /// Whether nothing more comes of the turn `id`: it ended, and no attempt of
    /// it is out.
    fn is_over(&self, id: &TurnId) -> bool {
        let open = self.open.as_ref().map(|open| &open.turn);
        let mut goes_on = open.into_iter().chain(&self.attempts_out);
        !goes_on.any(|turn| turn.turn_id == *id)
    }
}

/// What a publishing step decided to tell the world, delivered once the
/// state lock is released.
enum Outgoing {
    /// A turn event, with the fence of the moment it was decided.
    Event {
        fence: Fence,
        event: Box<AgentEvent>,
    },
    Delivery {
        op_id: String,
        turn: TurnRef,
        outcome: DispatchOutcome,
    },
    /// An attempt is back ([`TurnController::attempt_out`]).
    Answered {
        op_id: String,
        turn: TurnRef,
        outcome: DispatchOutcome,
        /// [`State::is_over`].
        over: bool,
    },
    Settled {
        record: Box<TerminalRecord>,
        /// [`State::is_over`].
        over: bool,
    },
    Held {
        turn: TurnRef,
        failure: Failure,
        how: HeldAs,
    },
    /// [`TurnController::set_fence`]: the next generation, installed once
    /// what was queued before it went out.
    Fence(Fence),
}

/// A lock its holder passes again: the thread delivering the outbox may call
/// back into the controller (from the sink, the observer or the hook)
/// without waiting on itself.
#[derive(Default)]
struct Gate {
    owner: Mutex<Option<ThreadId>>,
    free: Condvar,
}

struct GateGuard<'a> {
    gate: &'a Gate,
    /// This guard took the gate, so it delivers the outbox and frees the
    /// gate; otherwise it passed the gate again from a callback.
    outermost: bool,
}

impl Gate {
    /// Wait until the gate is free, or held by this very thread.
    fn enter(&self) -> GateGuard<'_> {
        let me = std::thread::current().id();
        let busy = |holder: &mut Option<ThreadId>| matches!(*holder, Some(id) if id != me);
        let mut owner = self
            .free
            .wait_while(self.lock_owner(), busy)
            .unwrap_or_else(PoisonError::into_inner);
        let outermost = owner.is_none();
        *owner = Some(me);
        GateGuard {
            gate: self,
            outermost,
        }
    }

    fn leave(&self) {
        *self.lock_owner() = None;
        self.free.notify_one();
    }

    fn lock_owner(&self) -> MutexGuard<'_, Option<ThreadId>> {
        self.owner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        if self.outermost {
            self.gate.leave();
        }
    }
}

/// An attempt that is with the driver, or on its way there
/// ([`TurnController::attempt_out`]). Dropped, it is over: nobody waits for its
/// answer any more.
pub(crate) struct AttemptOut<'a> {
    turns: &'a TurnController,
    op_id: String,
    turn: TurnRef,
    outcome: DispatchOutcome,
}

impl AttemptOut<'_> {
    /// It is back.
    pub(crate) fn came_to(mut self, outcome: DispatchOutcome) {
        self.outcome = outcome;
    }
}

impl Drop for AttemptOut<'_> {
    fn drop(&mut self) {
        let outcome = self.outcome.clone();
        self.turns.attempt_back(&self.op_id, &self.turn, outcome);
    }
}

/// One publishing step: the gate, the state, and what the step decided to
/// tell the world, in order.
struct Txn<'a> {
    state: MutexGuard<'a, State>,
    out: Vec<Outgoing>,
    may_hold: bool,
    gate: GateGuard<'a>,
}

impl TurnController {
    /// A controller publishing through `events` (ConnectionShell's sink) for
    /// the generation `fence`.
    pub fn new(events: Arc<dyn EventSink>, fence: Fence) -> Self {
        Self {
            events,
            state: Mutex::new(State {
                fence,
                live: true,
                open: None,
                last_terminal: None,
                completed: 0,
                cancel_applied_for: None,
                followers: Vec::new(),
                attempts_out: Vec::new(),
            }),
            gate: Gate::default(),
            outbox: Mutex::new(VecDeque::new()),
            held_turns: OnceLock::new(),
            observer: OnceLock::new(),
        }
    }

    /// Install who looks at held turns. `false` when someone does already.
    pub fn set_held_turns(&self, held_turns: Arc<dyn HeldTurns>) -> bool {
        self.held_turns.set(held_turns).is_ok()
    }

    /// Install the shell's observer. `false` when one is installed already.
    pub fn set_observer(&self, observer: Arc<dyn TurnObserver>) -> bool {
        self.observer.set(observer).is_ok()
    }

    /// Have `by` told of `turn` too, whatever attempt it is at, until nothing
    /// more comes of it. Then it is let go of; at once when `turn` isn't open.
    pub(crate) fn follow(&self, turn: &TurnRef, by: Arc<dyn TurnObserver>) {
        let mut state = self.locked();
        if state.open_turn(turn).is_some() {
            state.followers.push((turn.turn_id.clone(), by));
        }
    }

    /// The dispatch `op_id` is sent now, for the attempt `turn`. Who follows that
    /// turn hears from here what it comes to, whether or not anybody records it
    /// and whatever ended meanwhile, and isn't let go of before.
    pub(crate) fn attempt_out(&self, op_id: &str, turn: &TurnRef) -> AttemptOut<'_> {
        let mut state = self.locked();
        // One of a turn that is over isn't written any more.
        if state.open_turn(turn).is_some() {
            state.attempts_out.push(turn.clone());
        }
        drop(state);
        AttemptOut {
            turns: self,
            op_id: op_id.to_string(),
            turn: turn.clone(),
            outcome: DispatchOutcome::Unknown,
        }
    }

    fn attempt_back(&self, op_id: &str, turn: &TurnRef, outcome: DispatchOutcome) {
        let mut txn = self.begin();
        txn.state.attempts_out.retain(|out| out != turn);
        let over = txn.state.is_over(&turn.turn_id);
        txn.out.push(Outgoing::Answered {
            op_id: op_id.to_string(),
            turn: turn.clone(),
            outcome,
            over,
        });
        self.finish(txn, ())
    }

    /// A new generation: from now on only `fence` is accepted from drivers,
    /// and turn events go out with it. Returns once everything the old
    /// generation still had to deliver (a `turn.completed` from
    /// [`Self::session_ended`], from a driver's last end) went out under the
    /// old fence. So on a new generation the shell ends the session
    /// ([`Self::session_ended`]), then calls `set_fence(new)`, and only then
    /// moves its sink to `new`: no terminal meets a sink that already left
    /// its fence. Called from a callback on the delivering thread it returns
    /// at once and takes effect after what was queued before it.
    pub fn set_fence(&self, fence: Fence) {
        let mut txn = self.begin();
        txn.out.push(Outgoing::Fence(fence));
        self.finish(txn, ())
    }

    /// Start the logical turn a prompt runs in (`attempt` 1), before the
    /// shell hands the prompt to the driver. An agent-started turn still open
    /// is closed first (`superseded`, or as it ended if a hold held its end
    /// back). `None` while a prompt's turn, or a deferred one, is open, or
    /// while no session is up (after [`Self::session_ended`], until
    /// [`Self::set_fence`]): the prompt waits.
    pub fn begin_prompt(&self, op_id: &str) -> Option<TurnRef> {
        let mut txn = self.begin();
        let started = txn.begin_prompt(op_id);
        self.finish(txn, started)
    }

    /// Record what the driver's `prompt` returned for `op_id`. Also lands on
    /// a turn that already settled (a driver may end a turn before `prompt`
    /// returns).
    pub fn record_dispatch(&self, op_id: &str, turn: &TurnRef, outcome: DispatchOutcome) {
        let mut txn = self.begin();
        txn.record_delivery(op_id, turn, outcome);
        self.finish(txn, ())
    }

    /// Register a steer for the running turn, before the shell hands it to
    /// the driver. `expect` names the turn its sender aimed at. `None` when
    /// no turn takes it (idle, deferred, stopping, or another turn than the
    /// one aimed at): send it as a prompt instead.
    pub fn begin_steer(&self, op_id: &str, expect: Option<&TurnRef>) -> Option<TurnRef> {
        let mut state = self.locked();
        let open = state.open.as_mut()?;
        if open.deferred.is_some()
            || open.cancel_requested
            || expect.is_some_and(|turn| *turn != open.turn)
        {
            return None;
        }
        open.steers.push(SteerRecord {
            op_id: op_id.to_string(),
            state: SteerState::Sent,
        });
        Some(open.turn.clone())
    }

    /// Record what the driver's `steer` returned. A consumed steer stays
    /// consumed.
    pub fn record_steer(&self, op_id: &str, turn: &TurnRef, outcome: SteerOutcome) {
        let mut state = self.locked();
        let Some(steer) = state
            .open_turn(turn)
            .and_then(|open| open.steer_mut(op_id))
        else {
            return;
        };
        steer.state = match (steer.state, outcome) {
            (SteerState::Consumed, _) => SteerState::Consumed,
            (_, SteerOutcome::Injected) => SteerState::Injected,
            (_, SteerOutcome::PromptRequired) => SteerState::PromptRequired,
        };
    }

    /// Someone asked to stop the open turn; `expect` names the turn a cancel
    /// is aimed at (today's `CancelTurn`), and any other turn is left alone.
    /// The turn won't be held or continued any more: an end a hold held back
    /// goes out now, and a deferred turn settles `cancelled` now (so the turn
    /// returned may already have settled). The shell then cancels the driver,
    /// and waits for its end or settles the turn itself
    /// ([`Self::settle_cancelled`]). `None` when there was nothing to stop.
    pub fn request_cancel(&self, expect: Option<&TurnRef>) -> Option<TurnRef> {
        let mut txn = self.begin();
        let cancelled = txn.request_cancel(expect);
        self.finish(txn, cancelled)
    }

    /// Publish `turn` as `cancelled` now, without waiting for the driver (the
    /// ACP loop's Stop; a bounded wait running out). Whatever the driver
    /// reports for it later is dropped. `false` when it isn't open.
    pub fn settle_cancelled(&self, turn: &TurnRef) -> bool {
        let mut txn = self.begin();
        let is_open = txn
            .state
            .open
            .as_ref()
            .is_some_and(|open| open.turn == *turn);
        if is_open {
            txn.settle(TurnOutcome::cancelled());
        }
        self.finish(txn, is_open)
    }

    /// The session of the current fence ended; see [`SessionEnd`]. Its
    /// driver's calls are dropped from now on.
    pub fn session_ended(&self, end: SessionEnd) {
        let mut txn = self.begin();
        txn.state.live = false;
        match end {
            SessionEnd::Continued => txn.hand_over(),
            SessionEnd::Closed { failure } => txn.close_open(failure),
            SessionEnd::Restarting if txn.is_stopping() => {}
            SessionEnd::Restarting => txn.close_open(None),
        }
        self.finish(txn, ())
    }

    /// Take `turn`, parked on a usage limit: its terminal is deferred (the
    /// limit's failure, or the end a hold held back), and what the old session
    /// reports from now on (the interrupt it is about to get) is dropped.
    /// `false` unless the turn is open, parked on a limit, not stopping and not
    /// taken already.
    pub fn take_parked(&self, turn: &TurnRef) -> bool {
        let mut state = self.locked();
        let Some(open) = state.open_turn(turn) else {
            return false;
        };
        if open.deferred.is_some() || open.cancel_requested {
            return false;
        }
        let Some(failure) = held_on_limit(open.hold.as_ref()).cloned() else {
            return false;
        };
        let outcome = open
            .ended
            .take()
            .unwrap_or_else(|| TurnOutcome::failed(failure));
        open.hold = None;
        open.deferred = Some(outcome);
        true
    }

    /// Continue the logical turn `turn` with its next attempt (same
    /// `turn_id`, `attempt + 1`), publishing `turn.started` for it; `op_id`
    /// is the dispatch the attempt is sent with, if any. Allowed while the
    /// turn is deferred, whose attempt then gets no terminal of its own, or
    /// when it is the last turn that settled, with a
    /// failure, and nothing is open (`ContinueFailedTurn`). Never for a turn
    /// someone stopped, nor while no session is up (after
    /// [`Self::session_ended`], until [`Self::set_fence`]). `None` otherwise.
    pub fn begin_attempt(&self, turn: &TurnRef, op_id: Option<&str>) -> Option<TurnRef> {
        let mut txn = self.begin();
        let started = txn.begin_attempt(turn, op_id);
        self.finish(txn, started)
    }

    /// [`Self::begin_attempt`] only while `turn` is still deferred. One whose
    /// end went out meanwhile (the agent's process exited while the
    /// conversation moved) is over for everyone who waited on it.
    pub fn continue_held(&self, turn: &TurnRef, op_id: Option<&str>) -> Option<TurnRef> {
        let mut txn = self.begin();
        let held = txn
            .state
            .open_turn(turn)
            .is_some_and(|open| open.deferred.is_some());
        let started = if held {
            txn.begin_attempt(turn, op_id)
        } else {
            None
        };
        self.finish(txn, started)
    }

    /// Nothing goes on with `turn`: publish its deferred outcome, once.
    /// `false` when it isn't open and deferred.
    pub fn release_deferred(&self, turn: &TurnRef) -> bool {
        let mut txn = self.begin();
        let outcome = txn.state.open_turn(turn).and_then(|open| {
            // Whatever it rested on doesn't matter any more.
            open.rest = None;
            open.deferred.clone()
        });
        let released = outcome.is_some();
        if let Some(outcome) = outcome {
            txn.settle(outcome);
        }
        self.finish(txn, released)
    }

    /// What the deferred end of `turn` really was (a throttling error that is a
    /// usage limit): `failure` goes out instead when nothing goes on with it.
    /// `false` when it isn't open and deferred.
    pub fn reclassify_deferred(&self, turn: &TurnRef, failure: Failure) -> bool {
        let mut state = self.locked();
        let Some(deferred) = state
            .open_turn(turn)
            .and_then(|open| open.deferred.as_mut())
        else {
            return false;
        };
        deferred.failure = Some(failure);
        true
    }

    /// The deferred `turn` rests on `on`; `None`: something is done to it again.
    /// `false` when it isn't open and deferred.
    pub fn rest(&self, turn: &TurnRef, on: Option<Rest>) -> bool {
        let mut state = self.locked();
        let deferred = state
            .open_turn(turn)
            .filter(|open| open.deferred.is_some());
        let Some(open) = deferred else {
            return false;
        };
        open.rest = on;
        true
    }

    /// Whether the open turn, ending on `failure` now, would be deferred.
    pub(crate) fn would_defer(&self, failure: &Failure) -> bool {
        let ending = TurnOutcome::failed(failure.clone());
        self.held_turns.get().is_some()
            && self.locked().open.as_ref().is_some_and(|open| {
                open.deferred.is_none() && !open.cancel_requested && holdable(&ending).is_some()
            })
    }

    /// [`TurnHandle::turn_ended`] for an end everybody has heard of already:
    /// it isn't held.
    pub(crate) fn turn_over(&self, fence: Fence, end: TurnEnd) {
        let mut txn = self.begin();
        let TurnEnd {
            turn,
            stop_reason,
            failure,
        } = end;
        let ends = txn.state.accepts(fence)
            && txn
                .state
                .open_turn(&turn)
                .is_some_and(|open| open.deferred.is_none());
        if ends {
            txn.settle(TurnOutcome {
                stop_reason,
                failure,
            });
        }
        self.finish(txn, ())
    }

    /// Whether `turn` is open and its end is held back.
    pub fn is_deferred(&self, turn: &TurnRef) -> bool {
        self.locked()
            .open_turn(turn)
            .is_some_and(|open| open.deferred.is_some())
    }

    /// The open turn, if any.
    pub fn current(&self) -> Option<TurnRef> {
        self.locked().open.as_ref().map(|open| open.turn.clone())
    }

    pub fn status(&self) -> TurnStatus {
        let state = self.locked();
        TurnStatus {
            open: state.open.clone(),
            last_terminal: state.last_terminal.clone(),
            completed: state.completed,
            cancel_applied_for: state.cancel_applied_for.clone(),
        }
    }

    fn locked(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start a publishing step: pass the gate, then lock the state.
    fn begin(&self) -> Txn<'_> {
        let gate = self.gate.enter();
        Txn {
            state: self.locked(),
            out: Vec::new(),
            may_hold: self.held_turns.get().is_some(),
            gate,
        }
    }

    /// Queue what the step decided and unlock the state. The thread that
    /// took the gate then delivers the outbox; a call made from a callback
    /// leaves its share to the delivery already under way.
    fn finish<R>(&self, txn: Txn<'_>, result: R) -> R {
        let Txn {
            state,
            out,
            gate,
            ..
        } = txn;
        self.lock_outbox().extend(out);
        drop(state);
        if gate.outermost {
            while let Some(outgoing) = self.next_outgoing() {
                self.deliver(outgoing);
            }
        }
        drop(gate);
        result
    }

    fn lock_outbox(&self) -> MutexGuard<'_, VecDeque<Outgoing>> {
        self.outbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Who follows the turn `id`.
    fn followers(&self, id: &TurnId) -> Vec<Arc<dyn TurnObserver>> {
        let state = self.locked();
        let theirs = state.followers.iter().filter(|(turn, _)| turn == id);
        theirs.map(|(_, by)| Arc::clone(by)).collect()
    }

    fn let_go_of(&self, id: &TurnId) {
        self.locked().followers.retain(|(turn, _)| turn != id);
    }

    /// The next item to deliver; the outbox is not locked while it is.
    fn next_outgoing(&self) -> Option<Outgoing> {
        self.lock_outbox().pop_front()
    }

    fn deliver(&self, outgoing: Outgoing) {
        match outgoing {
            Outgoing::Event { fence, event } => {
                if !self.events.emit(fence, *event) {
                    tracing::warn!(target: "codeg_lib::driver::turn",
                        "[turn] dropped a turn event: the sink no longer takes fence {fence:?}"
                    );
                }
            }
            Outgoing::Delivery {
                op_id,
                turn,
                outcome,
            } => {
                if let Some(observer) = self.observer.get() {
                    observer.delivery(&op_id, &turn, &outcome);
                }
                for by in self.followers(&turn.turn_id) {
                    by.delivery(&op_id, &turn, &outcome);
                }
            }
            Outgoing::Answered {
                op_id,
                turn,
                outcome,
                over,
            } => {
                for by in self.followers(&turn.turn_id) {
                    by.delivery(&op_id, &turn, &outcome);
                }
                if over {
                    self.let_go_of(&turn.turn_id);
                }
            }
            Outgoing::Settled { record, over } => {
                if let Some(observer) = self.observer.get() {
                    observer.turn_settled(&record);
                }
                for by in self.followers(&record.turn.turn_id) {
                    by.turn_settled(&record);
                }
                if over {
                    self.let_go_of(&record.turn.turn_id);
                }
                if let Some(held_turns) = self.held_turns.get() {
                    held_turns.settled(&record);
                }
            }
            Outgoing::Held { turn, failure, how } => {
                if let Some(held_turns) = self.held_turns.get() {
                    held_turns.held(&turn, &failure, how);
                }
            }
            Outgoing::Fence(fence) => {
                let mut state = self.locked();
                state.fence = fence;
                state.live = true;
            }
        }
    }
}

impl TurnHandle for TurnController {
    fn agent_turn_started(&self, fence: Fence) -> Option<TurnRef> {
        let mut txn = self.begin();
        let started = if txn.state.accepts(fence) && txn.state.open.is_none() {
            let turn = TurnRef {
                turn_id: new_turn_id(),
                attempt: 1,
            };
            txn.start(turn.clone(), TurnOrigin::Agent, None);
            Some(turn)
        } else {
            None
        };
        self.finish(txn, started)
    }

    fn dispatch_update(&self, fence: Fence, update: DispatchUpdate) {
        let mut txn = self.begin();
        if txn.state.accepts(fence) {
            let DispatchUpdate {
                op_id,
                turn,
                outcome,
            } = update;
            txn.record_delivery(&op_id, &turn, outcome);
        }
        self.finish(txn, ())
    }

    fn steer_consumed(&self, fence: Fence, op_id: &str) {
        let mut state = self.locked();
        if !state.accepts(fence) {
            return;
        }
        if let Some(steer) = state.open.as_mut().and_then(|open| open.steer_mut(op_id)) {
            steer.state = SteerState::Consumed;
        }
    }

    fn turn_ended(&self, fence: Fence, end: TurnEnd) {
        let mut txn = self.begin();
        if txn.state.accepts(fence) {
            let TurnEnd {
                turn,
                stop_reason,
                failure,
            } = end;
            txn.attempt_ended(
                &turn,
                TurnOutcome {
                    stop_reason,
                    failure,
                },
            );
        }
        self.finish(txn, ())
    }

    fn set_hold(&self, fence: Fence, turn: &TurnRef, hold: Option<TurnHold>) {
        let mut txn = self.begin();
        if txn.state.accepts(fence) {
            txn.set_hold(turn, hold);
        }
        self.finish(txn, ())
    }
}

impl Txn<'_> {
    /// Queue a turn event, with the current fence.
    fn publish(&mut self, event: AgentEvent) {
        let fence = self.state.fence;
        self.out.push(Outgoing::Event {
            fence,
            event: Box::new(event),
        });
    }

    /// Open `turn` and publish its `turn.started`.
    fn start(&mut self, turn: TurnRef, origin: TurnOrigin, op_id: Option<&str>) {
        self.publish(AgentEvent::TurnStarted {
            turn_id: turn.turn_id.clone(),
            attempt: turn.attempt,
            origin,
        });
        self.state.open = Some(OpenTurn::new(turn, origin, op_id));
    }

    /// Publish the open turn's `turn.completed` and close it.
    fn settle(&mut self, outcome: TurnOutcome) {
        let Some(open) = self.state.open.take() else {
            return;
        };
        self.publish(AgentEvent::TurnCompleted {
            turn_id: open.turn.turn_id.clone(),
            attempt: open.turn.attempt,
            origin: open.origin,
            stop_reason: outcome.stop_reason,
            failure: outcome.failure.clone(),
        });
        let record = TerminalRecord {
            turn: open.turn,
            origin: open.origin,
            outcome,
            dispatch: open.dispatch,
            cancel_requested: open.cancel_requested,
            rested: open.rest.is_some(),
            deferred: open.deferred.is_some(),
            started_at: open.started_at,
            at: Utc::now(),
        };
        self.state.completed = self.state.completed.saturating_add(1);
        self.state.last_terminal = Some(record.clone());
        let over = self.state.is_over(&record.turn.turn_id);
        self.out.push(Outgoing::Settled {
            record: Box::new(record),
            over,
        });
    }

    /// The open turn's attempt ended with `outcome`: published, unless the hook
    /// is to look at it first, which defers it.
    fn end(&mut self, outcome: TurnOutcome) {
        let may_hold = self.may_hold;
        let Some(open) = self.state.open.as_mut() else {
            return;
        };
        match holdable(&outcome) {
            Some((failure, how)) if may_hold && !open.cancel_requested => {
                open.hold = None;
                open.ended = None;
                open.deferred = Some(outcome);
                let turn = open.turn.clone();
                self.out.push(Outgoing::Held { turn, failure, how });
            }
            _ => self.settle(outcome),
        }
    }

    /// A native end (or a dispatch that proved one) for `turn`'s attempt.
    fn attempt_ended(&mut self, turn: &TurnRef, outcome: TurnOutcome) {
        let Some(open) = self.state.open_turn(turn) else {
            return;
        };
        if open.deferred.is_some() {
            // A stop or a move owns the turn: what its old session says now is
            // not the logical end.
            return;
        }
        if open.hold.is_some() {
            open.ended = Some(outcome);
            return;
        }
        self.end(outcome);
    }

    fn set_hold(&mut self, turn: &TurnRef, hold: Option<TurnHold>) {
        let Some(open) = self.state.open_turn(turn) else {
            return;
        };
        if open.deferred.is_some() || open.cancel_requested {
            return;
        }
        match hold {
            Some(hold) => {
                // The hook hears of a limit once, as the turn parks on it.
                let parked = if held_on_limit(open.hold.as_ref()).is_none() {
                    held_on_limit(Some(&hold)).cloned()
                } else {
                    None
                };
                open.hold = Some(hold);
                if let Some(failure) = parked {
                    let turn = open.turn.clone();
                    self.out.push(Outgoing::Held {
                        turn,
                        failure,
                        how: HeldAs::Parked,
                    });
                }
            }
            None => {
                open.hold = None;
                if let Some(outcome) = open.ended.take() {
                    self.end(outcome);
                }
            }
        }
    }

    /// Record delivery evidence for `op_id` on `turn`'s dispatch (the open
    /// turn's, or the last settled one's). Final outcomes stay; `Rejected` and
    /// `Handled` end an open attempt.
    fn record_delivery(&mut self, op_id: &str, turn: &TurnRef, outcome: DispatchOutcome) {
        let state = &mut *self.state;
        let record = match state.open.as_mut() {
            Some(open) if open.turn == *turn => open.dispatch.as_mut(),
            _ => state
                .last_terminal
                .as_mut()
                .filter(|last| last.turn == *turn)
                .and_then(|last| last.dispatch.as_mut()),
        };
        let Some(record) = record.filter(|record| record.op_id == op_id) else {
            return;
        };
        if record.outcome.as_ref().is_some_and(is_final) {
            return;
        }
        record.outcome = Some(outcome.clone());
        self.out.push(Outgoing::Delivery {
            op_id: op_id.to_string(),
            turn: turn.clone(),
            outcome: outcome.clone(),
        });
        match outcome {
            DispatchOutcome::Rejected { failure } => {
                self.attempt_ended(turn, TurnOutcome::failed(failure));
            }
            DispatchOutcome::Handled => self.attempt_ended(
                turn,
                TurnOutcome {
                    stop_reason: StopReason::EndTurn,
                    failure: None,
                },
            ),
            _ => {}
        }
    }

    fn begin_prompt(&mut self, op_id: &str) -> Option<TurnRef> {
        if !self.state.live {
            // No session to run it in: nothing starts on a dead generation.
            return None;
        }
        if let Some(open) = &self.state.open {
            if open.origin != TurnOrigin::Agent || open.deferred.is_some() {
                return None;
            }
            // Codeg closes a turn the agent started to make room for the
            // prompt (§2.3 `superseded`).
            let outcome = open.ended.clone().unwrap_or(TurnOutcome {
                stop_reason: StopReason::Superseded,
                failure: None,
            });
            self.settle(outcome);
        }
        let turn = TurnRef {
            turn_id: new_turn_id(),
            attempt: 1,
        };
        self.start(turn.clone(), TurnOrigin::Prompt, Some(op_id));
        Some(turn)
    }

    fn request_cancel(&mut self, expect: Option<&TurnRef>) -> Option<TurnRef> {
        let open = self.state.open.as_mut()?;
        if expect.is_some_and(|turn| *turn != open.turn) {
            return None;
        }
        open.cancel_requested = true;
        open.hold = None;
        // A stopped turn is not carried on: a deferred one ends `cancelled` now,
        // and nothing begins its next attempt.
        let was_deferred = open.deferred.take().is_some();
        let held_back = open.ended.take();
        let turn = open.turn.clone();
        if expect.is_some() {
            self.state.cancel_applied_for = Some(turn.clone());
        }
        if was_deferred {
            self.settle(TurnOutcome::cancelled());
        } else if let Some(outcome) = held_back {
            self.end(outcome);
        }
        Some(turn)
    }

    /// [`SessionEnd::Continued`]: defer the open turn for the continuation;
    /// a stopped one ends `cancelled` instead.
    fn hand_over(&mut self) {
        let Some(open) = self.state.open.as_mut() else {
            return;
        };
        if open.deferred.is_some() {
            return;
        }
        if open.cancel_requested {
            self.settle(TurnOutcome::cancelled());
            return;
        }
        let parked = held_on_limit(open.hold.as_ref()).cloned();
        let outcome = open
            .ended
            .take()
            .or_else(|| parked.map(TurnOutcome::failed))
            // A continued attempt cut off with its session: the turn still
            // ends the way it was carried on from.
            .or_else(|| open.carried_from.clone())
            .unwrap_or_else(TurnOutcome::cancelled);
        open.hold = None;
        open.deferred = Some(outcome);
    }

    /// Someone stops the open turn.
    fn is_stopping(&self) -> bool {
        let open = self.state.open.as_ref();
        open.is_some_and(|open| open.cancel_requested)
    }

    /// [`SessionEnd::Closed`]: settle the open turn.
    fn close_open(&mut self, failure: Option<Failure>) {
        let Some(open) = self.state.open.as_ref() else {
            return;
        };
        let outcome = if open.cancel_requested {
            // Whatever closed the session, the turn was being stopped.
            TurnOutcome::cancelled()
        } else {
            open
                .deferred
                .clone()
                .or_else(|| open.ended.clone())
                .unwrap_or_else(|| match failure {
                    Some(failure) => TurnOutcome::failed(failure),
                    None => TurnOutcome::cancelled(),
                })
        };
        self.settle(outcome);
    }

    fn begin_attempt(&mut self, turn: &TurnRef, op_id: Option<&str>) -> Option<TurnRef> {
        if !self.state.live {
            // No session to run it in: nothing starts on a dead generation.
            return None;
        }
        // Never for a turn someone stopped.
        let (origin, carried_from) = match (&self.state.open, &self.state.last_terminal) {
            (Some(open), _) if open.turn == *turn && !open.cancel_requested => {
                (open.origin, open.deferred.clone()?)
            }
            (None, Some(last)) if last.turn == *turn => {
                let failed = last.outcome.failure.is_some() && !last.cancel_requested;
                failed.then(|| (last.origin, last.outcome.clone()))?
            }
            _ => return None,
        };
        let next = TurnRef {
            turn_id: turn.turn_id.clone(),
            attempt: turn.attempt.saturating_add(1),
        };
        // A deferred attempt folds into the logical turn: no terminal of its
        // own.
        let deferred = self.state.open.take();
        self.start(next.clone(), origin, op_id);
        if let Some(open) = self.state.open.as_mut() {
            open.carried_from = Some(carried_from);
            if let Some(deferred) = deferred {
                open.started_at = deferred.started_at;
            }
        }
        Some(next)
    }
}

fn new_turn_id() -> TurnId {
    TurnId::new(uuid::Uuid::new_v4().to_string())
}

fn is_final(outcome: &DispatchOutcome) -> bool {
    matches!(
        outcome,
        DispatchOutcome::Accepted | DispatchOutcome::Rejected { .. } | DispatchOutcome::Handled
    )
}

/// What is looked at before an attempt's end goes out: what its connection
/// can't do any more, throttling that may be a usage limit, and a native
/// history it can't go on from.
fn holdable(outcome: &TurnOutcome) -> Option<(Failure, HeldAs)> {
    let failure = outcome.failure.as_ref()?;
    let how = match failure.class {
        _ if failure.history_incompatible => HeldAs::HistoryRefused,
        FailureClass::UsageLimit
        | FailureClass::RateLimited
        | FailureClass::Auth
        | FailureClass::Overloaded => HeldAs::Ended,
        // One that trying again can't help is no service that is down: the
        // agent's own process, or a file it writes.
        FailureClass::Transport if failure.retryable => HeldAs::Ended,
        _ => return None,
    };
    Some((failure.clone(), how))
}

/// The usage limit a hold parks the turn on.
fn held_on_limit(hold: Option<&TurnHold>) -> Option<&Failure> {
    match hold? {
        TurnHold::UsageLimit { failure } => Some(failure),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Weak};
    use std::time::Duration;

    use codeg_history::acp::types::PromptInputBlock;

    use super::*;
    use crate::driver::fake::{FakeCall, FakeDriver, FakeHost, FakeStep};
    use crate::driver::{AgentDriver, Dispatch, DriverContext, Steering};

    fn context(host: &Arc<FakeHost>, turns: &Arc<TurnController>) -> DriverContext {
        DriverContext {
            events: host.clone(),
            turns: turns.clone(),
            requests: host.clone(),
        }
    }

    /// A host recording what is published, a controller publishing to it,
    /// and a driver of the same generation reporting to the controller.
    fn setup(fence: Fence) -> (Arc<FakeHost>, Arc<TurnController>, FakeDriver) {
        let host = FakeHost::new(fence);
        let turns = Arc::new(TurnController::new(host.clone(), fence));
        let driver = FakeDriver::new(fence, context(&host, &turns));
        (host, turns, driver)
    }

    /// A new generation for both, in the shell's order: the controller (once
    /// the old generation's events went out), then the sink.
    fn reconnect(host: &FakeHost, turns: &TurnController, fence: Fence) {
        turns.set_fence(fence);
        host.set_fence(fence);
    }

    fn events(host: &FakeHost) -> Vec<AgentEvent> {
        host.log().events
    }

    fn started(turn: &TurnRef, origin: TurnOrigin) -> AgentEvent {
        AgentEvent::TurnStarted {
            turn_id: turn.turn_id.clone(),
            attempt: turn.attempt,
            origin,
        }
    }

    fn completed(
        turn: &TurnRef,
        origin: TurnOrigin,
        stop_reason: StopReason,
        failure: Option<Failure>,
    ) -> AgentEvent {
        AgentEvent::TurnCompleted {
            turn_id: turn.turn_id.clone(),
            attempt: turn.attempt,
            origin,
            stop_reason,
            failure,
        }
    }

    fn ended(turn: &TurnRef, stop_reason: StopReason, failure: Option<Failure>) -> TurnEnd {
        TurnEnd {
            turn: turn.clone(),
            stop_reason,
            failure,
        }
    }

    fn dispatch(op_id: &str, turn: &TurnRef) -> Dispatch {
        Dispatch {
            op_id: op_id.to_string(),
            turn: turn.clone(),
            input: vec![PromptInputBlock::Text {
                text: "hello".to_string(),
            }],
        }
    }

    fn update(op_id: &str, turn: &TurnRef, outcome: DispatchOutcome) -> DispatchUpdate {
        DispatchUpdate {
            op_id: op_id.to_string(),
            turn: turn.clone(),
            outcome,
        }
    }

    fn limit() -> Failure {
        Failure::new(FailureClass::UsageLimit, "You've hit your usage limit")
    }

    fn outcome(stop_reason: StopReason, failure: Option<Failure>) -> TurnOutcome {
        TurnOutcome {
            stop_reason,
            failure,
        }
    }

    /// Holds every turn it is told of, and only records them.
    #[derive(Default)]
    struct Holder {
        calls: Mutex<Vec<(TurnRef, Failure, HeldAs)>>,
    }

    impl Holder {
        fn calls(&self) -> Vec<(TurnRef, Failure, HeldAs)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HeldTurns for Holder {
        fn held(&self, turn: &TurnRef, failure: &Failure, how: HeldAs) {
            self.calls
                .lock()
                .unwrap()
                .push((turn.clone(), failure.clone(), how));
        }
    }

    fn with_holder(turns: &TurnController) -> Arc<Holder> {
        let holder = Arc::new(Holder::default());
        assert!(turns.set_held_turns(holder.clone()));
        holder
    }

    /// The shell's observer, recording.
    #[derive(Default)]
    struct Watcher {
        deliveries: Mutex<Vec<(String, TurnRef, DispatchOutcome)>>,
        settled: Mutex<Vec<TerminalRecord>>,
    }

    impl TurnObserver for Watcher {
        fn delivery(&self, op_id: &str, turn: &TurnRef, outcome: &DispatchOutcome) {
            self.deliveries
                .lock()
                .unwrap()
                .push((op_id.to_string(), turn.clone(), outcome.clone()));
        }

        fn turn_settled(&self, record: &TerminalRecord) {
            self.settled.lock().unwrap().push(record.clone());
        }
    }

    #[tokio::test]
    async fn one_terminal_per_attempt_even_when_the_driver_reports_twice() {
        let (host, turns, driver) = setup(Fence(1));
        let turn = turns.begin_prompt("op1").expect("idle");
        assert_eq!(turn.attempt, 1);
        let end = ended(&turn, StopReason::EndTurn, None);
        driver.script(
            FakeCall::Prompt,
            vec![FakeStep::TurnEnded(end.clone()), FakeStep::TurnEnded(end)],
        );

        let dispatched = driver.prompt(Fence(1), dispatch("op1", &turn)).await;
        turns.record_dispatch("op1", &turn, dispatched);
        // A late end of the settled turn goes nowhere either.
        driver
            .play(vec![FakeStep::TurnEnded(ended(
                &turn,
                StopReason::Cancelled,
                None,
            ))])
            .await;

        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::EndTurn, None),
            ]
        );
        let status = turns.status();
        assert!(status.open.is_none());
        assert_eq!(status.completed, 1);
        let last = status.last_terminal.expect("settled");
        assert_eq!(last.turn, turn);
        assert_eq!(last.outcome, outcome(StopReason::EndTurn, None));
        // The turn ended before `prompt` returned; its outcome still lands.
        assert_eq!(
            last.dispatch,
            Some(DispatchRecord {
                op_id: "op1".to_string(),
                outcome: Some(DispatchOutcome::Accepted),
            })
        );
    }

    #[tokio::test]
    async fn a_stale_fence_is_ignored() {
        let (host, turns, _driver) = setup(Fence(2));
        let old = FakeDriver::new(Fence(1), context(&host, &turns));
        assert_eq!(turns.agent_turn_started(Fence(1)), None);

        let turn = turns.begin_prompt("op1").expect("idle");
        old.play(vec![
            FakeStep::AgentTurnStarted,
            FakeStep::DispatchUpdate(update("op1", &turn, DispatchOutcome::Handled)),
            FakeStep::Hold(
                turn.clone(),
                Some(TurnHold::UsageLimit { failure: limit() }),
            ),
            FakeStep::TurnEnded(ended(&turn, StopReason::EndTurn, None)),
        ])
        .await;

        let open = turns.status().open.expect("still running");
        assert_eq!(open.turn, turn);
        assert_eq!(open.hold, None);
        assert_eq!(open.dispatch.and_then(|dispatch| dispatch.outcome), None);
        assert_eq!(events(&host), vec![started(&turn, TurnOrigin::Prompt)]);

        // Once its session ended, even the current fence is stale until the
        // next generation.
        turns.session_ended(SessionEnd::Closed { failure: None });
        assert_eq!(turns.agent_turn_started(Fence(2)), None);
        reconnect(&host, &turns, Fence(3));
        assert!(turns.agent_turn_started(Fence(3)).is_some());
    }

    #[tokio::test]
    async fn a_handled_dispatch_settles_at_once() {
        let (host, turns, driver) = setup(Fence(1));
        let watcher = Arc::new(Watcher::default());
        assert!(turns.set_observer(watcher.clone()));
        let turn = turns.begin_prompt("op1").expect("idle");
        driver.push_outcome(DispatchOutcome::Handled);

        let dispatched = driver.prompt(Fence(1), dispatch("op1", &turn)).await;
        turns.record_dispatch("op1", &turn, dispatched);

        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::EndTurn, None),
            ]
        );
        assert!(turns.current().is_none());
        let settled = watcher.settled.lock().unwrap().clone();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].turn, turn);
        assert_eq!(
            settled[0].dispatch.as_ref().and_then(|d| d.outcome.clone()),
            Some(DispatchOutcome::Handled)
        );

        // A native end that still follows is the settled turn's: dropped.
        driver
            .play(vec![FakeStep::TurnEnded(ended(
                &turn,
                StopReason::EndTurn,
                None,
            ))])
            .await;
        assert_eq!(events(&host).len(), 2);
    }

    #[tokio::test]
    async fn an_admitted_dispatch_is_upgraded_with_the_same_ids() {
        let (host, turns, driver) = setup(Fence(1));
        let watcher = Arc::new(Watcher::default());
        assert!(turns.set_observer(watcher.clone()));
        let turn = turns.begin_prompt("op1").expect("idle");
        driver.push_outcome(DispatchOutcome::Admitted);
        let dispatched = driver.prompt(Fence(1), dispatch("op1", &turn)).await;
        turns.record_dispatch("op1", &turn, dispatched);

        let second_attempt = TurnRef {
            turn_id: turn.turn_id.clone(),
            attempt: 2,
        };
        driver
            .play(vec![
                // Evidence for another operation, or another attempt of the
                // turn, is not this dispatch's.
                FakeStep::DispatchUpdate(update("op2", &turn, DispatchOutcome::Accepted)),
                FakeStep::DispatchUpdate(update(
                    "op1",
                    &second_attempt,
                    DispatchOutcome::Accepted,
                )),
                FakeStep::DispatchUpdate(update("op1", &turn, DispatchOutcome::Accepted)),
                // A final outcome is never replaced.
                FakeStep::DispatchUpdate(update("op1", &turn, DispatchOutcome::Unknown)),
            ])
            .await;

        let open = turns.status().open.expect("still running");
        assert_eq!(open.turn, turn);
        assert_eq!(
            open.dispatch,
            Some(DispatchRecord {
                op_id: "op1".to_string(),
                outcome: Some(DispatchOutcome::Accepted),
            })
        );
        assert_eq!(
            watcher.deliveries.lock().unwrap().clone(),
            vec![
                ("op1".to_string(), turn.clone(), DispatchOutcome::Admitted),
                ("op1".to_string(), turn.clone(), DispatchOutcome::Accepted),
            ]
        );
        assert_eq!(events(&host), vec![started(&turn, TurnOrigin::Prompt)]);
    }

    #[tokio::test]
    async fn the_agent_starts_a_turn_of_its_own() {
        let (host, turns, driver) = setup(Fence(1));
        driver.play(vec![FakeStep::AgentTurnStarted]).await;
        let turn = turns.current().expect("the agent's turn");
        let open = turns.status().open.expect("open");
        assert_eq!(open.origin, TurnOrigin::Agent);
        assert_eq!(open.dispatch, None);
        // What the agent does while it runs belongs to it: no second turn.
        assert_eq!(turns.agent_turn_started(Fence(1)), None);

        driver
            .play(vec![FakeStep::TurnEnded(ended(
                &turn,
                StopReason::EndTurn,
                None,
            ))])
            .await;

        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Agent),
                completed(&turn, TurnOrigin::Agent, StopReason::EndTurn, None),
            ]
        );
    }

    #[test]
    fn a_prompt_supersedes_a_turn_the_agent_started() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let agent = turns.agent_turn_started(Fence(1)).expect("idle");

        let prompt = turns.begin_prompt("op1").expect("room is made");
        assert_ne!(prompt.turn_id, agent.turn_id);
        // The next prompt waits for this one.
        assert_eq!(turns.begin_prompt("op2"), None);

        assert_eq!(
            events(&host),
            vec![
                started(&agent, TurnOrigin::Agent),
                completed(&agent, TurnOrigin::Agent, StopReason::Superseded, None),
                started(&prompt, TurnOrigin::Prompt),
            ]
        );
    }

    #[tokio::test]
    async fn a_hold_keeps_the_turn_open_until_released() {
        let (host, turns, driver) = setup(Fence(1));
        let turn = turns.begin_prompt("op1").expect("idle");
        let hold = TurnHold::UsageLimit { failure: limit() };

        driver
            .play(vec![
                FakeStep::Hold(turn.clone(), Some(hold.clone())),
                // An intermediate end, then the one that counts.
                FakeStep::TurnEnded(ended(&turn, StopReason::Cancelled, None)),
                FakeStep::TurnEnded(ended(&turn, StopReason::EndTurn, None)),
            ])
            .await;

        assert_eq!(events(&host), vec![started(&turn, TurnOrigin::Prompt)]);
        let status = turns.status();
        assert!(status.waiting_on_limit());
        let open = status.open.expect("held open");
        assert_eq!(open.hold, Some(hold));
        assert_eq!(open.ended, Some(outcome(StopReason::EndTurn, None)));

        driver.play(vec![FakeStep::Hold(turn.clone(), None)]).await;

        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::EndTurn, None),
            ]
        );
        assert!(!turns.status().waiting_on_limit());
    }

    #[test]
    fn a_session_end_settles_the_open_turn_unless_it_continues_elsewhere() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));

        let first = turns.begin_prompt("op1").expect("idle");
        turns.session_ended(SessionEnd::Closed { failure: None });

        reconnect(&host, &turns, Fence(2));
        let second = turns.begin_prompt("op2").expect("idle");
        let crash = Failure::new(FailureClass::Transport, "the agent exited (code 1)");
        turns.session_ended(SessionEnd::Closed {
            failure: Some(crash.clone()),
        });

        reconnect(&host, &turns, Fence(3));
        let third = turns.begin_prompt("op3").expect("idle");
        turns.session_ended(SessionEnd::Continued);
        // The closed session's late end is not the turn's.
        turns.turn_ended(Fence(3), ended(&third, StopReason::Cancelled, None));

        assert_eq!(
            events(&host),
            vec![
                started(&first, TurnOrigin::Prompt),
                completed(&first, TurnOrigin::Prompt, StopReason::Cancelled, None),
                started(&second, TurnOrigin::Prompt),
                completed(
                    &second,
                    TurnOrigin::Prompt,
                    StopReason::Error,
                    Some(crash)
                ),
                started(&third, TurnOrigin::Prompt),
            ]
        );
        let open = turns.status().open.expect("left to the continuation");
        assert_eq!(open.turn, third);
        assert_eq!(open.deferred, Some(outcome(StopReason::Cancelled, None)));
        // A new prompt waits until the continuation is done with it.
        assert_eq!(turns.begin_prompt("op4"), None);

        // The continuation gives up: the turn settles, once.
        assert!(turns.release_deferred(&third));
        assert!(!turns.release_deferred(&third));
        assert_eq!(
            events(&host).last(),
            Some(&completed(
                &third,
                TurnOrigin::Prompt,
                StopReason::Cancelled,
                None
            ))
        );
    }

    #[test]
    fn a_restart_leaves_only_a_stopped_turn_open() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let first = turns.begin_prompt("op1").expect("idle");
        turns.session_ended(SessionEnd::Restarting);

        reconnect(&host, &turns, Fence(2));
        let second = turns.begin_prompt("op2").expect("idle");
        turns.request_cancel(None);
        turns.session_ended(SessionEnd::Restarting);
        reconnect(&host, &turns, Fence(3));
        assert_eq!(turns.status().open.map(|open| open.turn), Some(second.clone()));
        assert_eq!(turns.begin_prompt("op3"), None, "nothing goes out before it ends");
        assert!(turns.settle_cancelled(&second));
        assert_eq!(
            events(&host),
            vec![
                started(&first, TurnOrigin::Prompt),
                completed(&first, TurnOrigin::Prompt, StopReason::Cancelled, None),
                started(&second, TurnOrigin::Prompt),
                completed(&second, TurnOrigin::Prompt, StopReason::Cancelled, None),
            ]
        );
    }

    #[tokio::test]
    async fn a_held_turn_continues_with_its_next_attempt() {
        let (host, turns, driver) = setup(Fence(1));
        let holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        driver.script(
            FakeCall::Prompt,
            vec![FakeStep::TurnEnded(ended(
                &turn,
                StopReason::Error,
                Some(limit()),
            ))],
        );
        let dispatched = driver.prompt(Fence(1), dispatch("op1", &turn)).await;
        turns.record_dispatch("op1", &turn, dispatched);

        // Deferred: nothing published, the holder told.
        assert_eq!(holder.calls(), vec![(turn.clone(), limit(), HeldAs::Ended)]);
        assert_eq!(events(&host), vec![started(&turn, TurnOrigin::Prompt)]);
        let open = turns.status().open.expect("deferred");
        let began = open.started_at;
        assert_eq!(
            open.deferred,
            Some(outcome(StopReason::Error, Some(limit())))
        );
        // What the dispatch got is there to decide on.
        assert_eq!(
            open.dispatch.and_then(|dispatch| dispatch.outcome),
            Some(DispatchOutcome::Accepted)
        );

        // The conversation moves: the session closes as continued
        // and the next generation carries the turn on.
        turns.session_ended(SessionEnd::Continued);
        reconnect(&host, &turns, Fence(2));
        let next = turns
            .begin_attempt(&turn, Some("op1-again"))
            .expect("deferred turn continues");
        assert_eq!(next.turn_id, turn.turn_id);
        assert_eq!(next.attempt, 2);
        // A late end of the first attempt is not the second's.
        turns.turn_ended(Fence(2), ended(&turn, StopReason::EndTurn, None));

        let driver = FakeDriver::new(Fence(2), context(&host, &turns));
        driver.script(
            FakeCall::Prompt,
            vec![FakeStep::TurnEnded(ended(&next, StopReason::EndTurn, None))],
        );
        let dispatched = driver.prompt(Fence(2), dispatch("op1-again", &next)).await;
        turns.record_dispatch("op1-again", &next, dispatched);

        // One logical terminal: the first attempt has none of its own.
        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                started(&next, TurnOrigin::Prompt),
                completed(&next, TurnOrigin::Prompt, StopReason::EndTurn, None),
            ]
        );
        assert_eq!(turns.begin_attempt(&turn, None), None);
        assert_eq!(holder.calls().len(), 1);
        // It took as long as both.
        let last = turns.status().last_terminal.expect("settled");
        assert_eq!(last.started_at, began);
    }

    #[test]
    fn a_released_turn_publishes_the_original_failure_once() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        // Refused on the limit before it ran (Codex `turn/start`).
        turns.record_dispatch(
            "op1",
            &turn,
            DispatchOutcome::Rejected { failure: limit() },
        );
        assert_eq!(holder.calls(), vec![(turn.clone(), limit(), HeldAs::Ended)]);
        assert_eq!(events(&host), vec![started(&turn, TurnOrigin::Prompt)]);
        // What the old session says meanwhile changes nothing.
        turns.turn_ended(
            Fence(1),
            ended(
                &turn,
                StopReason::Error,
                Some(Failure::new(FailureClass::Transport, "broken pipe")),
            ),
        );

        assert!(turns.release_deferred(&turn));
        assert!(!turns.release_deferred(&turn));
        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::Error, Some(limit())),
            ]
        );

        // The failed attempt is the last terminal turn, so the card can still
        // continue it (`ContinueFailedTurn`).
        let next = turns
            .begin_attempt(&turn, Some("op1-continue"))
            .expect("continues the failed attempt");
        assert_eq!(next.turn_id, turn.turn_id);
        assert_eq!(next.attempt, 2);
        assert_eq!(
            events(&host).last(),
            Some(&started(&next, TurnOrigin::Prompt))
        );
    }

    #[tokio::test]
    async fn a_parked_limit_is_told_and_may_be_taken() {
        let (host, turns, driver) = setup(Fence(1));
        let holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        let hold = TurnHold::UsageLimit { failure: limit() };

        // Parked, with the retry repeating: it is told once.
        driver
            .play(vec![
                FakeStep::Hold(turn.clone(), Some(hold.clone())),
                FakeStep::Hold(turn.clone(), Some(hold)),
            ])
            .await;
        assert_eq!(
            holder.calls(),
            vec![(turn.clone(), limit(), HeldAs::Parked)]
        );
        assert!(turns.status().open.expect("open").deferred.is_none());

        assert!(turns.take_parked(&turn));
        assert!(!turns.take_parked(&turn));
        // The interrupt it then gets is not the turn's end.
        driver
            .play(vec![FakeStep::TurnEnded(ended(
                &turn,
                StopReason::Cancelled,
                None,
            ))])
            .await;

        assert_eq!(events(&host), vec![started(&turn, TurnOrigin::Prompt)]);
        let status = turns.status();
        assert!(status.waiting_on_limit());
        assert_eq!(
            status.open.expect("deferred").deferred,
            Some(outcome(StopReason::Error, Some(limit())))
        );
    }

    #[tokio::test]
    async fn a_cancel_settles_only_the_turn_it_aims_at_and_only_once() {
        let (host, turns, driver) = setup(Fence(1));
        let holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        let earlier = TurnRef {
            turn_id: TurnId::new("an-earlier-turn"),
            attempt: 1,
        };

        assert_eq!(turns.request_cancel(Some(&earlier)), None);
        assert!(!turns.status().open.expect("open").cancel_requested);
        assert_eq!(turns.request_cancel(Some(&turn)), Some(turn.clone()));
        assert!(turns.settle_cancelled(&turn));
        // What the agent reports afterwards, a limit included, is the settled
        // turn's.
        driver
            .play(vec![FakeStep::TurnEnded(ended(
                &turn,
                StopReason::Error,
                Some(limit()),
            ))])
            .await;
        assert!(!turns.settle_cancelled(&turn));

        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::Cancelled, None),
            ]
        );
        assert!(holder.calls().is_empty());
        let status = turns.status();
        assert_eq!(status.cancel_applied_for, Some(turn));
        assert!(status.last_terminal.expect("settled").cancel_requested);
    }

    #[tokio::test]
    async fn a_stopped_turn_ending_on_a_limit_is_not_held() {
        let (host, turns, driver) = setup(Fence(1));
        let holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");

        assert_eq!(turns.request_cancel(None), Some(turn.clone()));
        driver
            .play(vec![FakeStep::TurnEnded(ended(
                &turn,
                StopReason::Error,
                Some(limit()),
            ))])
            .await;

        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::Error, Some(limit())),
            ]
        );
        assert!(holder.calls().is_empty());
        // Not aimed: nothing for an aimed cancel's sender to claim.
        assert_eq!(turns.status().cancel_applied_for, None);
        // Its failure is not one to continue: the turn was stopped.
        assert_eq!(turns.begin_attempt(&turn, None), None);
    }

    #[test]
    fn a_cancel_ends_a_deferred_turn_and_nothing_carries_it_on() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        turns.turn_ended(Fence(1), ended(&turn, StopReason::Error, Some(limit())));
        assert_eq!(holder.calls(), vec![(turn.clone(), limit(), HeldAs::Ended)]);
        assert!(turns.status().waiting_on_limit());

        // Stopped while it is held: it ends cancelled at once, not on the limit.
        assert_eq!(turns.request_cancel(None), Some(turn.clone()));
        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::Cancelled, None),
            ]
        );
        // Who held it comes back too late: nothing carries the turn on, and a
        // session end doesn't publish the limit after all.
        assert_eq!(turns.begin_attempt(&turn, Some("op1-again")), None);
        assert!(!turns.release_deferred(&turn));
        assert!(!turns.take_parked(&turn));
        turns.session_ended(SessionEnd::Closed { failure: None });
        assert_eq!(events(&host).len(), 2);
        let last = turns.status().last_terminal.expect("settled");
        assert!(last.cancel_requested);
        assert_eq!(last.outcome, outcome(StopReason::Cancelled, None));

        // Taken while parked, then stopped: the same.
        reconnect(&host, &turns, Fence(2));
        let parked = turns.begin_prompt("op2").expect("idle");
        let hold = TurnHold::UsageLimit { failure: limit() };
        turns.set_hold(Fence(2), &parked, Some(hold));
        assert!(turns.take_parked(&parked));
        assert_eq!(turns.request_cancel(Some(&parked)), Some(parked.clone()));
        assert_eq!(turns.begin_attempt(&parked, None), None);
        assert_eq!(
            events(&host)[2..],
            [
                started(&parked, TurnOrigin::Prompt),
                completed(&parked, TurnOrigin::Prompt, StopReason::Cancelled, None),
            ]
        );
        assert!(turns.current().is_none());
    }

    /// What a deferred turn rests on is known until it goes on or ends, and
    /// its end says that its agent had nothing left to do.
    #[test]
    fn a_deferred_turn_rests_until_it_goes_on_or_ends() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let _holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        // It runs: there is nothing to rest on.
        assert!(!turns.rest(&turn, Some(Rest::UntilTime)));
        turns.turn_ended(Fence(1), ended(&turn, StopReason::Error, Some(limit())));
        assert!(turns.rest(&turn, Some(Rest::UntilTime)));
        assert!(turns.status().waiting_on_limit());
        assert!(!turns.status().waits_for_answer());
        assert!(turns.rest(&turn, Some(Rest::ForAnswer)));
        assert!(turns.status().waits_for_answer());

        let next = turns.continue_held(&turn, None).expect("held");
        assert!(!turns.status().waits_for_answer());
        turns.turn_ended(Fence(1), ended(&next, StopReason::Error, Some(limit())));
        assert!(turns.rest(&next, Some(Rest::ForAnswer)));
        assert!(turns.rest(&next, None), "someone answered");
        assert!(!turns.status().waits_for_answer());
        assert!(turns.release_deferred(&next));
        let last = turns.status().last_terminal.expect("settled");
        assert!(!last.rested && last.deferred);

        let third = turns.begin_prompt("op2").expect("idle");
        turns.turn_ended(Fence(1), ended(&third, StopReason::Error, Some(limit())));
        assert!(turns.rest(&third, Some(Rest::UntilTime)));
        assert_eq!(turns.request_cancel(None), Some(third));
        assert!(turns.status().last_terminal.expect("settled").rested);

        let fourth = turns.begin_prompt("op3").expect("idle");
        turns.turn_ended(Fence(1), ended(&fourth, StopReason::Error, Some(limit())));
        assert!(turns.rest(&fourth, Some(Rest::ForAnswer)));
        assert!(turns.release_deferred(&fourth));
        let last = turns.status().last_terminal.expect("settled");
        assert!(!last.rested, "it was let go of");
    }

    /// Whoever follows a turn hears of each attempt and of its end, and isn't
    /// kept longer than there is something to hear.
    #[test]
    fn a_turn_is_followed_until_nothing_more_comes_of_it() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let _holder = with_holder(&turns);
        let watcher = Arc::new(Watcher::default());
        let settled = || watcher.settled.lock().unwrap().len();
        let turn = turns.begin_prompt("op1").expect("idle");
        turns.follow(&turn, watcher.clone());
        let refused = DispatchOutcome::Rejected { failure: limit() };
        turns.record_dispatch("op1", &turn, refused.clone());
        let next = turns.continue_held(&turn, Some("op2")).expect("held");
        assert_eq!(settled(), 0);
        // It is stopped while that one is out, and another turn is over before
        // that comes back.
        let out = turns.attempt_out("op2", &next);
        assert!(turns.settle_cancelled(&next));
        let other = turns.begin_prompt("op3").expect("idle");
        turns.turn_ended(Fence(1), ended(&other, StopReason::EndTurn, None));
        assert_eq!(settled(), 1);
        assert_eq!(Arc::strong_count(&watcher), 2);
        out.came_to(DispatchOutcome::Accepted);
        assert_eq!(
            *watcher.deliveries.lock().unwrap(),
            [
                ("op1".to_string(), turn.clone(), refused.clone()),
                ("op2".to_string(), next, DispatchOutcome::Accepted),
            ]
        );
        assert_eq!(Arc::strong_count(&watcher), 1);

        turns.follow(&turn, watcher.clone());
        assert_eq!(Arc::strong_count(&watcher), 1, "it is over");

        // Refused, and nobody records that: the turn's own end is the last.
        let turn = turns.begin_prompt("op4").expect("idle");
        turns.follow(&turn, watcher.clone());
        turns.record_dispatch("op4", &turn, refused.clone());
        let next = turns.continue_held(&turn, Some("op5")).expect("held");
        turns.attempt_out("op5", &next).came_to(refused);
        assert_eq!(Arc::strong_count(&watcher), 2, "it is open");
        turns.session_ended(SessionEnd::Closed { failure: None });
        assert_eq!(settled(), 2);
        assert_eq!(Arc::strong_count(&watcher), 1);

        // Nobody waits any more for what is out.
        reconnect(&host, &turns, Fence(2));
        let turn = turns.begin_prompt("op6").expect("idle");
        turns.follow(&turn, watcher.clone());
        let out = turns.attempt_out("op6", &turn);
        turns.turn_ended(Fence(2), ended(&turn, StopReason::EndTurn, None));
        assert_eq!(Arc::strong_count(&watcher), 2);
        drop(out);
        let last = watcher.deliveries.lock().unwrap().pop();
        let unknown = ("op6".to_string(), turn, DispatchOutcome::Unknown);
        assert_eq!(last, Some(unknown));
        assert_eq!(Arc::strong_count(&watcher), 1);
    }

    /// An attempt cut off with its session ends the turn the way it was carried
    /// on from.
    #[test]
    fn a_continued_attempt_cut_off_ends_on_the_failure_it_went_on_from() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let _holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        turns.turn_ended(Fence(1), ended(&turn, StopReason::Error, Some(limit())));

        // The move opened a session, whose first message didn't take.
        turns.session_ended(SessionEnd::Continued);
        reconnect(&host, &turns, Fence(2));
        let next = turns
            .continue_held(&turn, Some("op1-again"))
            .expect("deferred");
        assert!(!turns.is_deferred(&next));
        turns.session_ended(SessionEnd::Continued);
        assert!(turns.is_deferred(&next));
        assert!(!turns.release_deferred(&turn), "that attempt is over");
        assert!(turns.release_deferred(&next));

        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                started(&next, TurnOrigin::Prompt),
                completed(&next, TurnOrigin::Prompt, StopReason::Error, Some(limit())),
            ]
        );
    }

    /// What a connection can't do any more is held; what is wrong with the
    /// request, or with the agent's own process, is not.
    #[test]
    fn what_another_connection_may_get_past_is_held() {
        let retryable = |class| Failure {
            retryable: true,
            ..Failure::new(class, "it failed")
        };
        let holds = |failure: Failure| {
            let host = FakeHost::new(Fence(1));
            let turns = TurnController::new(host.clone(), Fence(1));
            let _holder = with_holder(&turns);
            let turn = turns.begin_prompt("op1").expect("idle");
            let would = turns.would_defer(&failure);
            turns.turn_ended(Fence(1), ended(&turn, StopReason::Error, Some(failure)));
            assert_eq!(turns.is_deferred(&turn), would);
            would
        };
        for class in [
            FailureClass::UsageLimit,
            FailureClass::RateLimited,
            FailureClass::Auth,
            FailureClass::Overloaded,
        ] {
            assert!(holds(Failure::new(class, "it failed")), "{class:?}");
        }
        assert!(holds(retryable(FailureClass::Transport)));
        assert!(!holds(Failure::new(FailureClass::Transport, "it failed")));
        for class in [
            FailureClass::Context,
            FailureClass::Request,
            FailureClass::Policy,
            FailureClass::Other,
        ] {
            assert!(!holds(retryable(class)), "{class:?}");
        }
    }

    #[test]
    fn only_a_turn_still_held_continues() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let _holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        assert_eq!(turns.continue_held(&turn, Some("op2")), None);
        turns.turn_ended(Fence(1), ended(&turn, StopReason::Error, Some(limit())));

        // The process goes while the conversation moves: the failure is out,
        // and only the user goes on from it.
        turns.session_ended(SessionEnd::Closed { failure: None });
        reconnect(&host, &turns, Fence(2));
        assert_eq!(turns.continue_held(&turn, Some("op2")), None);
        let next = turns.begin_attempt(&turn, Some("op2")).expect("failed last");

        turns.turn_ended(Fence(2), ended(&next, StopReason::Error, Some(limit())));
        let third = turns
            .continue_held(&next, Some("op3"))
            .expect("deferred");
        assert_eq!(third.attempt, 3);
    }

    #[test]
    fn throttling_is_deferred_until_it_is_known_what_it_was() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let holder = with_holder(&turns);
        let throttled = Failure::new(FailureClass::RateLimited, "429");
        let turn = turns.begin_prompt("op1").expect("idle");
        assert!(!turns.reclassify_deferred(&turn, limit()));
        turns.turn_ended(
            Fence(1),
            ended(&turn, StopReason::Error, Some(throttled.clone())),
        );
        assert_eq!(holder.calls(), vec![(turn.clone(), throttled, HeldAs::Ended)]);
        assert!(turns.reclassify_deferred(&turn, limit()));
        assert!(turns.release_deferred(&turn));
        assert_eq!(
            events(&host)[1..],
            [completed(
                &turn,
                TurnOrigin::Prompt,
                StopReason::Error,
                Some(limit())
            )]
        );
    }

    #[test]
    fn a_turn_that_cannot_read_its_history_is_deferred() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let holder = with_holder(&turns);
        let mut unreadable = Failure::new(FailureClass::Request, "invalid_encrypted_content");
        unreadable.history_incompatible = true;

        // The first turn after a move by hand.
        let plain = turns.begin_prompt("op1").expect("idle");
        assert!(turns.would_defer(&unreadable));
        turns.turn_ended(
            Fence(1),
            ended(&plain, StopReason::Error, Some(unreadable.clone())),
        );
        assert!(turns.is_deferred(&plain));
        assert!(!turns.would_defer(&unreadable), "it is already");
        assert!(turns.release_deferred(&plain));

        let turn = turns.begin_prompt("op2").expect("idle");
        turns.turn_ended(Fence(1), ended(&turn, StopReason::Error, Some(limit())));
        let next = turns.begin_attempt(&turn, Some("op3")).expect("deferred");
        turns.turn_ended(
            Fence(1),
            ended(&next, StopReason::Error, Some(unreadable.clone())),
        );
        assert!(turns.is_deferred(&next));
        let refused = |turn| (turn, unreadable.clone(), HeldAs::HistoryRefused);
        let calls = holder.calls();
        assert_eq!(calls[0], refused(plain));
        assert_eq!(calls[2..], [refused(next)]);
    }

    #[test]
    fn an_end_everybody_heard_of_is_not_deferred() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let holder = with_holder(&turns);
        let turn = turns.begin_prompt("op1").expect("idle");
        turns.turn_over(Fence(1), ended(&turn, StopReason::Error, Some(limit())));
        assert!(turns.current().is_none());
        assert!(holder.calls().is_empty());
        assert_eq!(turns.status().completed, 1);

        // One that is held stays held.
        let turn = turns.begin_prompt("op2").expect("idle");
        turns.turn_ended(Fence(1), ended(&turn, StopReason::Error, Some(limit())));
        turns.turn_over(Fence(1), ended(&turn, StopReason::Error, Some(limit())));
        assert!(turns.is_deferred(&turn));
    }

    #[test]
    fn a_stopped_turn_continues_nowhere_and_ends_cancelled() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));

        // A move closes the session while the turn is being stopped.
        let moved = turns.begin_prompt("op1").expect("idle");
        assert_eq!(turns.request_cancel(None), Some(moved.clone()));
        turns.session_ended(SessionEnd::Continued);
        assert!(turns.current().is_none());
        reconnect(&host, &turns, Fence(2));
        assert_eq!(turns.begin_attempt(&moved, None), None);

        // The agent exits while the turn is being stopped.
        let crashed = turns.begin_prompt("op2").expect("idle");
        assert_eq!(turns.request_cancel(Some(&crashed)), Some(crashed.clone()));
        let crash = Failure::new(FailureClass::Transport, "the agent exited (code 1)");
        turns.session_ended(SessionEnd::Closed {
            failure: Some(crash),
        });

        assert_eq!(
            events(&host),
            vec![
                started(&moved, TurnOrigin::Prompt),
                completed(&moved, TurnOrigin::Prompt, StopReason::Cancelled, None),
                started(&crashed, TurnOrigin::Prompt),
                completed(&crashed, TurnOrigin::Prompt, StopReason::Cancelled, None),
            ]
        );
    }

    #[test]
    fn nothing_starts_on_a_dead_generation() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        let turn = turns.begin_prompt("op1").expect("idle");
        turns.turn_ended(Fence(1), ended(&turn, StopReason::Error, Some(limit())));
        turns.session_ended(SessionEnd::Closed { failure: None });

        // The session is gone and the next one isn't up: nothing begins.
        assert_eq!(turns.begin_prompt("op2"), None);
        assert_eq!(turns.begin_attempt(&turn, Some("op1-continue")), None);
        assert_eq!(turns.agent_turn_started(Fence(1)), None);
        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::Error, Some(limit())),
            ]
        );

        reconnect(&host, &turns, Fence(2));
        let next = turns
            .begin_attempt(&turn, Some("op1-continue"))
            .expect("the next session is up");
        assert_eq!(next.attempt, 2);

        // A continuation, too, carries a turn on only once its session is up.
        turns.session_ended(SessionEnd::Continued);
        assert_eq!(turns.begin_attempt(&next, None), None);
        reconnect(&host, &turns, Fence(3));
        let third = turns.begin_attempt(&next, None).expect("continued");
        assert_eq!(third.attempt, 3);
        assert_eq!(
            events(&host)[2..],
            [
                started(&next, TurnOrigin::Prompt),
                started(&third, TurnOrigin::Prompt),
            ]
        );
    }

    /// The shell's sink, observer and holder all at once, calling back
    /// into the controller as they are told things.
    struct Reentrant {
        host: Arc<FakeHost>,
        turns: OnceLock<Weak<TurnController>>,
        stopped: AtomicBool,
        prompted: AtomicBool,
    }

    impl Reentrant {
        fn turns(&self) -> Arc<TurnController> {
            self.turns
                .get()
                .and_then(Weak::upgrade)
                .expect("the controller is alive")
        }
    }

    impl EventSink for Reentrant {
        fn emit(&self, fence: Fence, event: AgentEvent) -> bool {
            if let AgentEvent::TurnStarted {
                turn_id,
                attempt,
                ..
            } = &event
            {
                let turns = self.turns();
                let turn = TurnRef {
                    turn_id: turn_id.clone(),
                    attempt: *attempt,
                };
                // The state moved on before the event went out.
                assert_eq!(turns.current(), Some(turn.clone()));
                if !self.stopped.swap(true, Ordering::SeqCst) {
                    assert_eq!(turns.request_cancel(Some(&turn)), Some(turn.clone()));
                    assert!(turns.settle_cancelled(&turn));
                }
            }
            self.host.emit(fence, event)
        }
    }

    impl TurnObserver for Reentrant {
        fn turn_settled(&self, record: &TerminalRecord) {
            let turns = self.turns();
            assert_eq!(turns.status().last_terminal.as_ref(), Some(record));
            if !self.prompted.swap(true, Ordering::SeqCst) {
                assert!(turns.begin_prompt("op2").is_some());
            }
        }
    }

    impl HeldTurns for Reentrant {
        fn held(&self, turn: &TurnRef, _failure: &Failure, how: HeldAs) {
            assert_eq!(how, HeldAs::Ended);
            let turns = self.turns();
            assert!(turns.status().waiting_on_limit());
            assert!(turns.release_deferred(turn));
        }
    }

    #[test]
    fn callbacks_may_call_back_into_the_controller() {
        let host = FakeHost::new(Fence(1));
        let shell = Arc::new(Reentrant {
            host: host.clone(),
            turns: OnceLock::new(),
            stopped: AtomicBool::new(false),
            prompted: AtomicBool::new(false),
        });
        let turns = Arc::new(TurnController::new(shell.clone(), Fence(1)));
        assert!(shell.turns.set(Arc::downgrade(&turns)).is_ok());
        assert!(turns.set_observer(shell.clone()));
        assert!(turns.set_held_turns(shell.clone()));

        // The sink stops the first turn as its `turn.started` goes out, and
        // the observer sends the next prompt as the first one settles.
        let first = turns.begin_prompt("op1").expect("idle");
        let second = turns.current().expect("the observer's prompt");
        assert_ne!(second.turn_id, first.turn_id);

        // The holder releases a limit from inside its callback.
        turns.record_dispatch(
            "op2",
            &second,
            DispatchOutcome::Rejected { failure: limit() },
        );

        assert_eq!(
            events(&host),
            vec![
                started(&first, TurnOrigin::Prompt),
                completed(&first, TurnOrigin::Prompt, StopReason::Cancelled, None),
                started(&second, TurnOrigin::Prompt),
                completed(
                    &second,
                    TurnOrigin::Prompt,
                    StopReason::Error,
                    Some(limit())
                ),
            ]
        );
        assert!(turns.current().is_none());
        assert_eq!(turns.status().completed, 2);
    }

    #[test]
    fn concurrent_callers_publish_in_the_order_they_decided() {
        let host = FakeHost::new(Fence(1));
        let turns = TurnController::new(host.clone(), Fence(1));
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let turns = &turns;
                scope.spawn(move || {
                    for round in 0..50 {
                        let op_id = format!("op-{worker}-{round}");
                        if let Some(turn) = turns.begin_prompt(&op_id) {
                            assert!(turns.settle_cancelled(&turn));
                        }
                    }
                });
            }
        });

        // Every turn.started is followed by its own turn.completed, before
        // the next turn's.
        let events = events(&host);
        let expected: Vec<AgentEvent> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnStarted {
                    turn_id,
                    attempt,
                    ..
                } => Some(TurnRef {
                    turn_id: turn_id.clone(),
                    attempt: *attempt,
                }),
                _ => None,
            })
            .flat_map(|turn| {
                [
                    started(&turn, TurnOrigin::Prompt),
                    completed(&turn, TurnOrigin::Prompt, StopReason::Cancelled, None),
                ]
            })
            .collect();
        assert!(!events.is_empty());
        assert_eq!(events, expected);
        assert_eq!(turns.status().completed, (events.len() / 2) as u64);
    }

    /// A sink that holds each `turn.completed` until the test lets it go.
    struct Paused {
        host: Arc<FakeHost>,
        reached: Mutex<mpsc::Sender<Fence>>,
        resume: Mutex<mpsc::Receiver<()>>,
    }

    impl EventSink for Paused {
        fn emit(&self, fence: Fence, event: AgentEvent) -> bool {
            if matches!(event, AgentEvent::TurnCompleted { .. }) {
                let _ = self.reached.lock().unwrap().send(fence);
                let _ = self.resume.lock().unwrap().recv();
            }
            self.host.emit(fence, event)
        }
    }

    #[test]
    fn a_new_fence_waits_for_what_the_old_one_still_has_to_deliver() {
        let host = FakeHost::new(Fence(1));
        let (reached_tx, reached_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let sink = Arc::new(Paused {
            host: host.clone(),
            reached: Mutex::new(reached_tx),
            resume: Mutex::new(resume_rx),
        });
        let turns = TurnController::new(sink, Fence(1));
        let turn = turns.begin_prompt("op1").expect("idle");

        std::thread::scope(|scope| {
            // Dropped if an assertion fails, so the paused sink lets go.
            let resume = resume_tx;
            let (turns, host, turn) = (&turns, &host, &turn);
            // The driver's end settles the turn; its turn.completed is on
            // its way out under the old fence.
            let ending = scope.spawn(move || {
                turns.turn_ended(Fence(1), ended(turn, StopReason::EndTurn, None));
            });
            assert_eq!(reached_rx.recv().unwrap(), Fence(1));
            assert!(turns.current().is_none());

            // Meanwhile the shell moves to the next generation: the
            // controller first, then its sink.
            let (moved_tx, moved_rx) = mpsc::channel();
            let moving = scope.spawn(move || {
                turns.set_fence(Fence(2));
                moved_tx.send(()).unwrap();
                host.set_fence(Fence(2));
            });
            // The new fence waits for the old terminal to go out.
            assert!(moved_rx.recv_timeout(Duration::from_millis(100)).is_err());
            resume.send(()).unwrap();
            ending.join().unwrap();
            moving.join().unwrap();
            assert!(moved_rx.try_recv().is_ok());
        });

        // Nothing lost, and the next generation is up.
        let agent = turns.agent_turn_started(Fence(2)).expect("fence 2 is live");
        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::EndTurn, None),
                started(&agent, TurnOrigin::Agent),
            ]
        );
        assert_eq!(turns.status().completed, 1);
    }

    /// A sink moving the controller to the next generation as a turn's
    /// `turn.completed` goes out, and an observer checking it hasn't yet.
    struct MovesOn {
        host: Arc<FakeHost>,
        turns: OnceLock<Weak<TurnController>>,
        moved: AtomicBool,
    }

    impl MovesOn {
        fn turns(&self) -> Arc<TurnController> {
            self.turns
                .get()
                .and_then(Weak::upgrade)
                .expect("the controller is alive")
        }
    }

    impl EventSink for MovesOn {
        fn emit(&self, fence: Fence, event: AgentEvent) -> bool {
            let completed = matches!(event, AgentEvent::TurnCompleted { .. });
            let delivered = self.host.emit(fence, event);
            if completed && !self.moved.swap(true, Ordering::SeqCst) {
                self.turns().set_fence(Fence(2));
                self.host.set_fence(Fence(2));
            }
            delivered
        }
    }

    impl TurnObserver for MovesOn {
        fn turn_settled(&self, _record: &TerminalRecord) {
            // Queued before the new fence: still the old generation.
            assert_eq!(self.turns().agent_turn_started(Fence(2)), None);
        }
    }

    #[test]
    fn a_fence_set_from_a_callback_applies_after_what_was_queued() {
        let host = FakeHost::new(Fence(1));
        let shell = Arc::new(MovesOn {
            host: host.clone(),
            turns: OnceLock::new(),
            moved: AtomicBool::new(false),
        });
        let turns = Arc::new(TurnController::new(shell.clone(), Fence(1)));
        assert!(shell.turns.set(Arc::downgrade(&turns)).is_ok());
        assert!(turns.set_observer(shell.clone()));

        let turn = turns.begin_prompt("op1").expect("idle");
        turns.turn_ended(Fence(1), ended(&turn, StopReason::EndTurn, None));

        // Applied before the step that queued it returned.
        assert_eq!(turns.agent_turn_started(Fence(1)), None);
        let agent = turns.agent_turn_started(Fence(2)).expect("fence 2 is live");
        assert_eq!(
            events(&host),
            vec![
                started(&turn, TurnOrigin::Prompt),
                completed(&turn, TurnOrigin::Prompt, StopReason::EndTurn, None),
                started(&agent, TurnOrigin::Agent),
            ]
        );
    }

    #[tokio::test]
    async fn steers_are_recorded_and_consumption_is_never_undone() {
        let (_host, turns, driver) = setup(Fence(1));
        // Idle: the steer goes as a prompt instead.
        assert_eq!(turns.begin_steer("s0", None), None);
        let turn = turns.begin_prompt("op1").expect("idle");

        // Consumed while the steer call was still out.
        let target = turns.begin_steer("s1", Some(&turn)).expect("running");
        driver.script(
            FakeCall::Steer,
            vec![FakeStep::SteerConsumed("s1".to_string())],
        );
        let injected = driver
            .steer(Fence(1), dispatch("s1", &target))
            .await
            .unwrap();
        turns.record_steer("s1", &target, injected);

        let target = turns.begin_steer("s2", None).expect("running");
        let injected = driver
            .steer(Fence(1), dispatch("s2", &target))
            .await
            .unwrap();
        turns.record_steer("s2", &target, injected);

        driver.push_steer_outcome(SteerOutcome::PromptRequired);
        let target = turns.begin_steer("s3", None).expect("running");
        let refused = driver
            .steer(Fence(1), dispatch("s3", &target))
            .await
            .unwrap();
        turns.record_steer("s3", &target, refused);

        // Aimed at another turn: not sent into this one.
        let earlier = TurnRef {
            turn_id: TurnId::new("an-earlier-turn"),
            attempt: 1,
        };
        assert_eq!(turns.begin_steer("s4", Some(&earlier)), None);

        let record = |op_id: &str, state| SteerRecord {
            op_id: op_id.to_string(),
            state,
        };
        assert_eq!(
            turns.status().open.expect("open").steers,
            vec![
                record("s1", SteerState::Consumed),
                record("s2", SteerState::Injected),
                record("s3", SteerState::PromptRequired),
            ]
        );

        // A turn being stopped takes no more steers.
        assert_eq!(turns.request_cancel(None), Some(turn));
        assert_eq!(turns.begin_steer("s5", None), None);
    }
}
