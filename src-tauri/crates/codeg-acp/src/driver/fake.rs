//! FakeDriver (tests only) (task P3): a scripted [`AgentDriver`] the M2
//! consumers, the move engine, the stops and the driver contract suite are
//! built against, plus [`FakeHost`], a recording stand-in for the shell, the
//! TurnController and the RequestBroker.
//!
//! Each call of the driver records a [`FakeCommand`] and plays the next script
//! queued for that call ([`FakeDriver::script`]) before it returns; scripts
//! can also be played out of band ([`FakeDriver::play`]). A script step that
//! opens a request waits until [`AgentDriver::respond`] answers it, the
//! request is withdrawn, or the driver closes. Outcomes and failures to return
//! are queued per call. Calls with a fence other than the driver's are refused
//! the way a real driver refuses them. The driver's process can go by itself
//! ([`FakeDriver::exit`], [`FakeStep::Exit`]): [`AgentDriver::exited`] then
//! resolves, and every later call but `close` is refused.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AgentEvent, CancelCause, ConfigOption, DispatchOutcome, Failure, FailureClass, GoalAction,
    InitialOption, InitialOptionOutcome, InitialOptionResult, ItemId, OptionValue, Request,
    RequestAnswer, RequestId, SessionCapabilities, SetterOutcome, SteerOutcome, TurnId,
};
use tokio::sync::{oneshot, watch, Notify};

use super::{
    AgentDriver, BrokerHandle, Compacting, Dispatch, DispatchUpdate, DriverContext, DriverError,
    EventSink, Fence, Forked, Forking, Goals, Initialized, OpenSession, OptionProbe, ResumeSession,
    Rewinding, SessionOpened, Steering, StopVerdict, TaskControl, TurnEnd, TurnHandle, TurnHold,
    TurnRef,
};

/// Which driver call a script, outcome or failure is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FakeCall {
    Initialize,
    NewSession,
    LoadSession,
    ResumeSession,
    Prompt,
    Cancel,
    SetOption,
    Respond,
    Close,
    Steer,
    Fork,
    Rewind,
    Compact,
    StopTask,
    Goal,
    ProbeOptions,
}

/// One step of a script.
#[derive(Debug, Clone)]
pub enum FakeStep {
    /// Emit through the event sink with the driver's fence.
    Emit(AgentEvent),
    /// Emit with another fence: a stale driver's late event.
    EmitWithFence(Fence, AgentEvent),
    /// Open a request through the broker, then wait until `respond` answers
    /// it, it is withdrawn, or the driver closes or exits (which ends the
    /// script).
    OpenRequest(Request),
    /// Withdraw a request through the broker (releasing a step waiting on it).
    Withdraw(RequestId, CancelCause),
    /// Report a turn the agent started on its own.
    AgentTurnStarted,
    DispatchUpdate(DispatchUpdate),
    SteerConsumed(String),
    TurnEnded(TurnEnd),
    Hold(TurnRef, Option<TurnHold>),
    /// Do nothing until told to go on.
    Wait(Arc<Notify>),
    /// [`FakeDriver::exit`]; ends the script. Settle what the driver would
    /// (its turns, its items) in the steps before.
    Exit(Failure),
}

/// A call the driver received (with its own fence).
#[derive(Debug, Clone, PartialEq)]
pub enum FakeCommand {
    Initialize,
    NewSession(OpenSession),
    LoadSession(ResumeSession),
    ResumeSession(ResumeSession),
    Prompt(Dispatch),
    Cancel,
    CancelAll,
    SetOption {
        id: String,
        value: OptionValue,
    },
    Respond {
        request_id: RequestId,
        answer: RequestAnswer,
    },
    Close,
    Steer(Dispatch),
    Fork {
        at: Option<ItemId>,
    },
    Rewind {
        before: ItemId,
        restore_files: bool,
    },
    Compact,
    StopTask {
        task_id: String,
    },
    Goal(GoalAction),
    ProbeOptions {
        cwd: PathBuf,
    },
}

/// Which optional methods the fake offers (all by default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FakeOptional {
    pub steering: bool,
    pub forking: bool,
    pub rewinding: bool,
    pub compacting: bool,
    pub task_control: bool,
    pub goals: bool,
    pub option_probe: bool,
}

impl FakeOptional {
    pub const ALL: Self = Self {
        steering: true,
        forking: true,
        rewinding: true,
        compacting: true,
        task_control: true,
        goals: true,
        option_probe: true,
    };

    pub const NONE: Self = Self {
        steering: false,
        forking: false,
        rewinding: false,
        compacting: false,
        task_control: false,
        goals: false,
        option_probe: false,
    };
}

pub struct FakeDriver {
    fence: Fence,
    ctx: DriverContext,
    optional: FakeOptional,
    state: Mutex<FakeState>,
    /// Why the process went by itself, once it has.
    exit: watch::Sender<Option<Failure>>,
}

#[derive(Default)]
struct FakeState {
    scripts: HashMap<FakeCall, VecDeque<Vec<FakeStep>>>,
    failures: HashMap<FakeCall, VecDeque<DriverError>>,
    outcomes: VecDeque<DispatchOutcome>,
    steer_outcomes: VecDeque<SteerOutcome>,
    setter_outcomes: VecDeque<SetterOutcome>,
    stop_verdicts: VecDeque<StopVerdict>,
    verdicts_asked: usize,
    ends_after_verdict: Option<TurnEnd>,
    expects_saved: bool,
    capabilities: SessionCapabilities,
    options: Vec<ConfigOption>,
    session_id: String,
    ignored_initial_options: HashSet<String>,
    commands: Vec<FakeCommand>,
    waiting: HashMap<RequestId, oneshot::Sender<RequestAnswer>>,
    close_held: Option<oneshot::Receiver<()>>,
    closed: bool,
    went_on: bool,
}

impl FakeDriver {
    /// A driver of generation `fence`, with every optional method, least
    /// capabilities, no options and the session id `fake-session`.
    pub fn new(fence: Fence, ctx: DriverContext) -> Self {
        Self {
            fence,
            ctx,
            optional: FakeOptional::ALL,
            state: Mutex::new(FakeState {
                session_id: "fake-session".to_string(),
                ..FakeState::default()
            }),
            exit: watch::channel(None).0,
        }
    }

    pub fn with_optional(mut self, optional: FakeOptional) -> Self {
        self.optional = optional;
        self
    }

    pub fn fence(&self) -> Fence {
        self.fence
    }

    /// Queue `steps` for the next `call`.
    pub fn script(&self, call: FakeCall, steps: Vec<FakeStep>) {
        self.lock().scripts.entry(call).or_default().push_back(steps);
    }

    /// The next `prompt` returns `outcome` (default `Accepted`).
    pub fn push_outcome(&self, outcome: DispatchOutcome) {
        self.lock().outcomes.push_back(outcome);
    }

    /// The next `steer` returns `outcome` (default `Injected`).
    pub fn push_steer_outcome(&self, outcome: SteerOutcome) {
        self.lock().steer_outcomes.push_back(outcome);
    }

    /// The next `set_option` returns `outcome` (default `Confirmed` with the
    /// value asked for).
    pub fn push_setter_outcome(&self, outcome: SetterOutcome) {
        self.lock().setter_outcomes.push_back(outcome);
    }

    /// What `stop_verdict` says (default `Settle`), one after the other; the
    /// last one from then on.
    pub fn set_stop_verdicts(&self, verdicts: impl IntoIterator<Item = StopVerdict>) {
        self.lock().stop_verdicts = verdicts.into_iter().collect();
    }

    /// How often `stop_verdict` was asked.
    pub fn verdicts_asked(&self) -> usize {
        self.lock().verdicts_asked
    }

    /// The next `stop_verdict` is followed by `end` at once, before the host
    /// has done what it says: the agent answered just then.
    pub fn end_after_verdict(&self, end: TurnEnd) {
        self.lock().ends_after_verdict = Some(end);
    }

    /// Whether `expect_saved` was called.
    pub fn expects_saved(&self) -> bool {
        self.lock().expects_saved
    }

    /// `close` takes until the sender is used or dropped: a process that is
    /// slow to go.
    pub fn hold_close(&self) -> oneshot::Sender<()> {
        let (let_go, held) = oneshot::channel();
        self.lock().close_held = Some(held);
        let_go
    }

    /// Somebody else went on with the session: `went_on_since` says so.
    pub fn goes_on_elsewhere(&self) {
        self.lock().went_on = true;
    }

    /// The next `call` fails with `error` (its script stays queued). For
    /// `prompt` the error becomes a `Rejected` outcome.
    pub fn fail_next(&self, call: FakeCall, error: DriverError) {
        self.lock().failures.entry(call).or_default().push_back(error);
    }

    /// What `initialize` and opened sessions report.
    pub fn set_capabilities(&self, capabilities: SessionCapabilities) {
        self.lock().capabilities = capabilities;
    }

    /// The option catalog `initialize`, opened sessions and `probe_options`
    /// report.
    pub fn set_options(&self, options: Vec<ConfigOption>) {
        self.lock().options = options;
    }

    /// The id `new_session` reports.
    pub fn set_session_id(&self, session_id: impl Into<String>) {
        self.lock().session_id = session_id.into();
    }

    /// Report the initial option `id` as `NotExecuted` (silently ignored).
    pub fn ignore_initial_option(&self, id: impl Into<String>) {
        self.lock().ignored_initial_options.insert(id.into());
    }

    /// Every call received with the driver's fence, in order.
    pub fn commands(&self) -> Vec<FakeCommand> {
        self.lock().commands.clone()
    }

    /// The requests a script step is waiting on.
    pub fn waiting_requests(&self) -> Vec<RequestId> {
        self.lock().waiting.keys().cloned().collect()
    }

    /// The process goes by itself, for `failure`: scripts waiting on a
    /// request end, and `exited` resolves. Nothing once closed (its process
    /// went with the close) or gone already.
    pub fn exit(&self, failure: Failure) {
        if self.is_gone() {
            return;
        }
        self.exit.send_replace(Some(failure));
        self.lock().waiting.clear();
    }

    /// Play `steps` now, outside any call.
    pub async fn play(&self, steps: Vec<FakeStep>) {
        for step in steps {
            match step {
                FakeStep::Emit(event) => {
                    self.ctx.events.emit(self.fence, event);
                }
                FakeStep::EmitWithFence(fence, event) => {
                    self.ctx.events.emit(fence, event);
                }
                FakeStep::OpenRequest(request) => {
                    let request_id = request.request_id.clone();
                    let (tx, rx) = oneshot::channel();
                    self.wait_for(request_id.clone(), tx);
                    if !self.ctx.requests.open(self.fence, request) {
                        self.stop_waiting(&request_id);
                        continue;
                    }
                    // A dropped sender means withdrawn (go on), or closed or
                    // exited (stop).
                    if rx.await.is_err() && self.is_gone() {
                        return;
                    }
                }
                FakeStep::Withdraw(request_id, cause) => {
                    self.stop_waiting(&request_id);
                    self.ctx.requests.withdraw(self.fence, &request_id, cause);
                }
                FakeStep::AgentTurnStarted => {
                    self.ctx.turns.agent_turn_started(self.fence);
                }
                FakeStep::DispatchUpdate(update) => {
                    self.ctx.turns.dispatch_update(self.fence, update);
                }
                FakeStep::SteerConsumed(op_id) => {
                    self.ctx.turns.steer_consumed(self.fence, &op_id);
                }
                FakeStep::TurnEnded(end) => {
                    self.ctx.turns.turn_ended(self.fence, end);
                }
                FakeStep::Hold(turn, hold) => {
                    self.ctx.turns.set_hold(self.fence, &turn, hold);
                }
                FakeStep::Wait(go_on) => go_on.notified().await,
                FakeStep::Exit(failure) => {
                    self.exit(failure);
                    return;
                }
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn check_fence(&self, fence: Fence) -> Result<(), DriverError> {
        if fence == self.fence {
            Ok(())
        } else {
            Err(DriverError::StaleFence {
                current: self.fence,
                got: fence,
            })
        }
    }

    /// Check the fence, refuse calls after `close` or an exit, record the
    /// call, and hand back its failure or its script.
    fn start(
        &self,
        call: FakeCall,
        fence: Fence,
        command: FakeCommand,
    ) -> Result<Vec<FakeStep>, DriverError> {
        self.check_fence(fence)?;
        if self.is_gone() && call != FakeCall::Close {
            return Err(DriverError::Closed);
        }
        let mut state = self.lock();
        state.commands.push(command);
        if let Some(error) = state.failures.get_mut(&call).and_then(VecDeque::pop_front) {
            return Err(error);
        }
        Ok(state
            .scripts
            .get_mut(&call)
            .and_then(VecDeque::pop_front)
            .unwrap_or_default())
    }

    fn wait_for(&self, request_id: RequestId, tx: oneshot::Sender<RequestAnswer>) {
        self.lock().waiting.insert(request_id, tx);
    }

    fn stop_waiting(&self, request_id: &RequestId) {
        self.lock().waiting.remove(request_id);
    }

    /// Closed, or its process gone by itself.
    fn is_gone(&self) -> bool {
        self.lock().closed || self.exit.borrow().is_some()
    }

    fn initialized(&self) -> Initialized {
        let state = self.lock();
        Initialized {
            capabilities: state.capabilities,
            options: state.options.clone(),
            version: None,
        }
    }

    /// `session_id`: the resumed session, or `None` for a new one.
    fn opened(&self, session_id: Option<String>, initial: &[InitialOption]) -> SessionOpened {
        let state = self.lock();
        SessionOpened {
            session_id: session_id.unwrap_or_else(|| state.session_id.clone()),
            capabilities: state.capabilities,
            options: state.options.clone(),
            initial_options: initial
                .iter()
                .map(|option| InitialOptionResult {
                    id: option.id.clone(),
                    outcome: if state.ignored_initial_options.contains(&option.id) {
                        InitialOptionOutcome::NotExecuted
                    } else {
                        InitialOptionOutcome::Confirmed
                    },
                })
                .collect(),
        }
    }

    fn next_outcome(&self) -> DispatchOutcome {
        self.lock()
            .outcomes
            .pop_front()
            .unwrap_or(DispatchOutcome::Accepted)
    }

    fn next_steer_outcome(&self) -> SteerOutcome {
        self.lock()
            .steer_outcomes
            .pop_front()
            .unwrap_or(SteerOutcome::Injected)
    }

    fn next_setter_outcome(&self, value: &OptionValue) -> SetterOutcome {
        self.lock()
            .setter_outcomes
            .pop_front()
            .unwrap_or_else(|| SetterOutcome::Confirmed {
                current: value.clone(),
            })
    }

    /// Hand `answer` to the step waiting on `request_id`.
    fn deliver(&self, request_id: &RequestId, answer: RequestAnswer) -> Result<(), DriverError> {
        let waiting = self.lock().waiting.remove(request_id);
        match waiting {
            Some(tx) => {
                // The waiting step may have been dropped with its call; the
                // answer then has nowhere to go, which is not an error here.
                let _ = tx.send(answer);
                Ok(())
            }
            None => Err(DriverError::UnknownRequest(request_id.clone())),
        }
    }

    fn close_now(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.waiting.clear();
    }

    async fn run(
        &self,
        call: FakeCall,
        fence: Fence,
        command: FakeCommand,
    ) -> Result<(), DriverError> {
        let steps = self.start(call, fence, command)?;
        self.play(steps).await;
        Ok(())
    }
}

#[async_trait]
impl AgentDriver for FakeDriver {
    async fn initialize(&self, fence: Fence) -> Result<Initialized, DriverError> {
        self.run(FakeCall::Initialize, fence, FakeCommand::Initialize)
            .await?;
        Ok(self.initialized())
    }

    async fn new_session(
        &self,
        fence: Fence,
        open: OpenSession,
    ) -> Result<SessionOpened, DriverError> {
        let initial = open.initial_options.clone();
        self.run(FakeCall::NewSession, fence, FakeCommand::NewSession(open))
            .await?;
        Ok(self.opened(None, &initial))
    }

    async fn load_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        let session_id = resume.session_id.clone();
        let initial = resume.open.initial_options.clone();
        self.run(FakeCall::LoadSession, fence, FakeCommand::LoadSession(resume))
            .await?;
        Ok(self.opened(Some(session_id), &initial))
    }

    async fn resume_session(
        &self,
        fence: Fence,
        resume: ResumeSession,
    ) -> Result<SessionOpened, DriverError> {
        let session_id = resume.session_id.clone();
        let initial = resume.open.initial_options.clone();
        self.run(
            FakeCall::ResumeSession,
            fence,
            FakeCommand::ResumeSession(resume),
        )
        .await?;
        Ok(self.opened(Some(session_id), &initial))
    }

    async fn prompt(&self, fence: Fence, dispatch: Dispatch) -> DispatchOutcome {
        let steps = match self.start(FakeCall::Prompt, fence, FakeCommand::Prompt(dispatch)) {
            Ok(steps) => steps,
            Err(DriverError::Failed(failure)) => {
                return DispatchOutcome::Rejected { failure: *failure };
            }
            Err(error) => {
                return DispatchOutcome::Rejected {
                    failure: Failure::new(FailureClass::Transport, error.to_string()),
                };
            }
        };
        let outcome = self.next_outcome();
        self.play(steps).await;
        outcome
    }

    async fn cancel(&self, fence: Fence) -> Result<(), DriverError> {
        self.run(FakeCall::Cancel, fence, FakeCommand::Cancel).await
    }

    async fn cancel_all(&self, fence: Fence) -> Result<(), DriverError> {
        self.run(FakeCall::Cancel, fence, FakeCommand::CancelAll)
            .await
    }

    fn stop_verdict(&self, fence: Fence) -> StopVerdict {
        if self.check_fence(fence).is_err() {
            return StopVerdict::Settle;
        }
        let mut state = self.lock();
        state.verdicts_asked += 1;
        let next = if state.stop_verdicts.len() > 1 {
            state.stop_verdicts.pop_front()
        } else {
            state.stop_verdicts.front().copied()
        };
        let end = state.ends_after_verdict.take();
        drop(state);
        if let Some(end) = end {
            self.ctx.turns.turn_ended(self.fence, end);
        }
        next.unwrap_or(StopVerdict::Settle)
    }

    fn expect_saved(&self) {
        self.lock().expects_saved = true;
    }

    async fn set_option(
        &self,
        fence: Fence,
        id: &str,
        value: OptionValue,
    ) -> Result<SetterOutcome, DriverError> {
        let command = FakeCommand::SetOption {
            id: id.to_string(),
            value: value.clone(),
        };
        self.run(FakeCall::SetOption, fence, command).await?;
        Ok(self.next_setter_outcome(&value))
    }

    async fn respond(
        &self,
        fence: Fence,
        request_id: &RequestId,
        answer: RequestAnswer,
    ) -> Result<(), DriverError> {
        let command = FakeCommand::Respond {
            request_id: request_id.clone(),
            answer: answer.clone(),
        };
        let steps = self.start(FakeCall::Respond, fence, command)?;
        self.deliver(request_id, answer)?;
        self.play(steps).await;
        Ok(())
    }

    async fn close(&self, fence: Fence) -> Result<(), DriverError> {
        let steps = self.start(FakeCall::Close, fence, FakeCommand::Close)?;
        self.close_now();
        self.play(steps).await;
        let held = self.lock().close_held.take();
        if let Some(held) = held {
            let _ = held.await;
        }
        Ok(())
    }

    async fn went_on_since(
        &self,
        fence: Fence,
        _since: DateTime<Utc>,
    ) -> Result<bool, DriverError> {
        self.check_fence(fence)?;
        Ok(self.lock().went_on)
    }

    async fn exited(&self, fence: Fence) -> Failure {
        if fence == self.fence {
            let mut exit = self.exit.subscribe();
            let failure = match exit.wait_for(Option::is_some).await {
                Ok(failure) => (*failure).clone(),
                Err(_) => None,
            };
            if let Some(failure) = failure {
                return failure;
            }
        }
        std::future::pending().await
    }

    fn steering(&self) -> Option<&dyn Steering> {
        self.optional.steering.then_some(self as &dyn Steering)
    }

    fn forking(&self) -> Option<&dyn Forking> {
        self.optional.forking.then_some(self as &dyn Forking)
    }

    fn rewinding(&self) -> Option<&dyn Rewinding> {
        self.optional.rewinding.then_some(self as &dyn Rewinding)
    }

    fn compacting(&self) -> Option<&dyn Compacting> {
        self.optional.compacting.then_some(self as &dyn Compacting)
    }

    fn task_control(&self) -> Option<&dyn TaskControl> {
        self.optional.task_control.then_some(self as &dyn TaskControl)
    }

    fn goals(&self) -> Option<&dyn Goals> {
        self.optional.goals.then_some(self as &dyn Goals)
    }

    fn option_probe(&self) -> Option<&dyn OptionProbe> {
        self.optional.option_probe.then_some(self as &dyn OptionProbe)
    }
}

#[async_trait]
impl Steering for FakeDriver {
    async fn steer(&self, fence: Fence, dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        let steps = self.start(FakeCall::Steer, fence, FakeCommand::Steer(dispatch))?;
        let outcome = self.next_steer_outcome();
        self.play(steps).await;
        Ok(outcome)
    }
}

#[async_trait]
impl Forking for FakeDriver {
    async fn fork(&self, fence: Fence, at: Option<ItemId>) -> Result<Forked, DriverError> {
        self.run(FakeCall::Fork, fence, FakeCommand::Fork { at }).await?;
        let session_id = format!("{}-fork", self.lock().session_id);
        Ok(Forked { session_id })
    }
}

#[async_trait]
impl Rewinding for FakeDriver {
    async fn rewind(
        &self,
        fence: Fence,
        before: ItemId,
        restore_files: bool,
    ) -> Result<(), DriverError> {
        let command = FakeCommand::Rewind {
            before,
            restore_files,
        };
        self.run(FakeCall::Rewind, fence, command).await
    }
}

#[async_trait]
impl Compacting for FakeDriver {
    async fn compact(&self, fence: Fence) -> Result<(), DriverError> {
        self.run(FakeCall::Compact, fence, FakeCommand::Compact).await
    }
}

#[async_trait]
impl TaskControl for FakeDriver {
    async fn stop_task(&self, fence: Fence, task_id: &str) -> Result<bool, DriverError> {
        let command = FakeCommand::StopTask {
            task_id: task_id.to_string(),
        };
        self.run(FakeCall::StopTask, fence, command).await?;
        Ok(true)
    }
}

#[async_trait]
impl Goals for FakeDriver {
    async fn goal(&self, fence: Fence, action: GoalAction) -> Result<(), DriverError> {
        self.run(FakeCall::Goal, fence, FakeCommand::Goal(action)).await
    }
}

#[async_trait]
impl OptionProbe for FakeDriver {
    async fn probe_options(
        &self,
        fence: Fence,
        cwd: &Path,
    ) -> Result<Vec<ConfigOption>, DriverError> {
        let command = FakeCommand::ProbeOptions {
            cwd: cwd.to_path_buf(),
        };
        self.run(FakeCall::ProbeOptions, fence, command).await?;
        Ok(self.lock().options.clone())
    }
}

// ---------------------------------------------------------------------------
// FakeHost
// ---------------------------------------------------------------------------

/// A recording stand-in for ConnectionShell, the TurnController and the
/// RequestBroker. It accepts calls with its current fence and counts the rest
/// as dropped.
pub struct FakeHost {
    fence: Mutex<Fence>,
    log: Mutex<FakeHostLog>,
}

/// Everything a [`FakeHost`] accepted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FakeHostLog {
    pub events: Vec<AgentEvent>,
    pub opened: Vec<Request>,
    pub withdrawn: Vec<(RequestId, CancelCause)>,
    pub turns: Vec<FakeTurnCall>,
    /// What [`EventSink::goal_runs`] was told.
    pub goal_runs: Vec<bool>,
    /// What [`EventSink::waits_until`] was told.
    pub waits_until: Vec<Option<DateTime<Utc>>>,
    /// Calls refused for a stale fence.
    pub dropped: usize,
}

/// A [`TurnHandle`] call a [`FakeHost`] accepted.
#[derive(Debug, Clone, PartialEq)]
pub enum FakeTurnCall {
    AgentTurnStarted(TurnRef),
    DispatchUpdate(DispatchUpdate),
    SteerConsumed(String),
    TurnEnded(TurnEnd),
    Hold(TurnRef, Option<TurnHold>),
}

impl FakeHost {
    pub fn new(fence: Fence) -> Arc<Self> {
        Arc::new(Self {
            fence: Mutex::new(fence),
            log: Mutex::new(FakeHostLog::default()),
        })
    }

    /// Handles for a driver.
    pub fn context(self: &Arc<Self>) -> DriverContext {
        DriverContext {
            events: self.clone(),
            turns: self.clone(),
            requests: self.clone(),
        }
    }

    /// A reconnect: from now on only `fence` is accepted.
    pub fn set_fence(&self, fence: Fence) {
        *self.fence.lock().unwrap_or_else(PoisonError::into_inner) = fence;
    }

    pub fn log(&self) -> FakeHostLog {
        self.log_mut().clone()
    }

    fn log_mut(&self) -> MutexGuard<'_, FakeHostLog> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `fence` is current; counts a stale one as dropped.
    fn accept(&self, fence: Fence) -> bool {
        let current = *self.fence.lock().unwrap_or_else(PoisonError::into_inner);
        if fence == current {
            true
        } else {
            self.log_mut().dropped += 1;
            false
        }
    }
}

impl EventSink for FakeHost {
    fn emit(&self, fence: Fence, event: AgentEvent) -> bool {
        if !self.accept(fence) {
            return false;
        }
        self.log_mut().events.push(event);
        true
    }

    fn goal_runs(&self, fence: Fence, runs: bool) {
        if self.accept(fence) {
            self.log_mut().goal_runs.push(runs);
        }
    }

    fn waits_until(&self, fence: Fence, until: Option<DateTime<Utc>>) {
        if self.accept(fence) {
            self.log_mut().waits_until.push(until);
        }
    }
}

impl TurnHandle for FakeHost {
    fn agent_turn_started(&self, fence: Fence) -> Option<TurnRef> {
        if !self.accept(fence) {
            return None;
        }
        let mut log = self.log_mut();
        let started = log
            .turns
            .iter()
            .filter(|call| matches!(call, FakeTurnCall::AgentTurnStarted(_)))
            .count();
        let turn = TurnRef {
            turn_id: TurnId::new(format!("agent-turn-{}", started + 1)),
            attempt: 1,
        };
        log.turns.push(FakeTurnCall::AgentTurnStarted(turn.clone()));
        Some(turn)
    }

    fn dispatch_update(&self, fence: Fence, update: DispatchUpdate) {
        if self.accept(fence) {
            self.log_mut().turns.push(FakeTurnCall::DispatchUpdate(update));
        }
    }

    fn steer_consumed(&self, fence: Fence, op_id: &str) {
        if self.accept(fence) {
            self.log_mut()
                .turns
                .push(FakeTurnCall::SteerConsumed(op_id.to_string()));
        }
    }

    fn turn_ended(&self, fence: Fence, end: TurnEnd) {
        if self.accept(fence) {
            self.log_mut().turns.push(FakeTurnCall::TurnEnded(end));
        }
    }

    fn set_hold(&self, fence: Fence, turn: &TurnRef, hold: Option<TurnHold>) {
        if self.accept(fence) {
            self.log_mut()
                .turns
                .push(FakeTurnCall::Hold(turn.clone(), hold));
        }
    }
}

impl BrokerHandle for FakeHost {
    fn open(&self, fence: Fence, request: Request) -> bool {
        if !self.accept(fence) {
            return false;
        }
        self.log_mut().opened.push(request);
        true
    }

    fn withdraw(&self, fence: Fence, request_id: &RequestId, cause: CancelCause) {
        if self.accept(fence) {
            self.log_mut().withdrawn.push((request_id.clone(), cause));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use codeg_history::acp::types::PromptInputBlock;
    use codeg_protocol::agent::{
        AgentInstanceId, ApprovalOption, ApprovalSubject, CredentialBinding, Item, ItemBody,
        ItemStatus, RequestPayload, ResolvedLaunch, ResponseRoute, StopReason,
    };
    use codeg_protocol::models::agent::AgentType;
    use futures::FutureExt;

    use super::*;
    use crate::driver::{create_driver, DriverFactory, TrustDecision};

    fn turn(id: &str) -> TurnRef {
        TurnRef {
            turn_id: TurnId::new(id),
            attempt: 1,
        }
    }

    fn dispatch(op_id: &str, turn_id: &str) -> Dispatch {
        Dispatch {
            op_id: op_id.to_string(),
            turn: turn(turn_id),
            input: vec![PromptInputBlock::Text {
                text: "hello".to_string(),
            }],
        }
    }

    fn reply(id: &str, text: &str) -> AgentEvent {
        AgentEvent::ItemUpsert {
            item: Item {
                id: ItemId::new(id),
                turn_id: Some(TurnId::new("t1")),
                parent_id: None,
                status: ItemStatus::Completed,
                at: None,
                body: ItemBody::AssistantText {
                    text: text.to_string(),
                },
            },
        }
    }

    fn approval(id: &str) -> Request {
        Request {
            request_id: RequestId::new(id),
            turn_id: Some(TurnId::new("t1")),
            item_id: None,
            response_route: ResponseRoute::Live,
            outlives_turn: false,
            payload: RequestPayload::Approval {
                subject: ApprovalSubject::Tool,
                title: "Run tests?".to_string(),
                detail: None,
                path: None,
                entries: Vec::new(),
                options: vec![ApprovalOption {
                    option_id: "allow".to_string(),
                    label: "Allow".to_string(),
                    description: None,
                    intent: None,
                    target_mode: None,
                    subject: None,
                }],
            },
        }
    }

    fn allow() -> RequestAnswer {
        RequestAnswer::Option {
            option_id: "allow".to_string(),
            feedback: None,
        }
    }

    fn open_session(initial: Vec<InitialOption>) -> OpenSession {
        OpenSession {
            cwd: PathBuf::from("fixture-folder"),
            segment: "s0".to_owned(),
            mcp_servers: Vec::new(),
            initial_options: initial,
            instructions: None,
            trust: TrustDecision::NotAsked,
            one_shot: None,
            suggest_prompts: false,
        }
    }

    fn setup(fence: Fence) -> (Arc<FakeHost>, Arc<FakeDriver>) {
        let host = FakeHost::new(fence);
        let driver = Arc::new(FakeDriver::new(fence, host.context()));
        (host, driver)
    }

    async fn until_waiting(driver: &FakeDriver, request_id: &RequestId) {
        while !driver.waiting_requests().contains(request_id) {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn a_prompt_plays_its_script_and_returns_the_queued_outcome() {
        let (host, driver) = setup(Fence(1));
        let end = TurnEnd {
            turn: turn("t1"),
            stop_reason: StopReason::EndTurn,
            failure: None,
        };
        driver.script(
            FakeCall::Prompt,
            vec![
                FakeStep::Emit(reply("m1", "hi")),
                FakeStep::TurnEnded(end.clone()),
            ],
        );
        driver.push_outcome(DispatchOutcome::Admitted);

        let outcome = driver.prompt(Fence(1), dispatch("op1", "t1")).await;

        assert_eq!(outcome, DispatchOutcome::Admitted);
        let log = host.log();
        assert_eq!(log.events, vec![reply("m1", "hi")]);
        assert_eq!(log.turns, vec![FakeTurnCall::TurnEnded(end)]);
        assert_eq!(
            driver.commands(),
            vec![FakeCommand::Prompt(dispatch("op1", "t1"))]
        );
        // Nothing queued: the next prompt is Accepted and plays nothing.
        assert_eq!(
            driver.prompt(Fence(1), dispatch("op2", "t2")).await,
            DispatchOutcome::Accepted
        );
        assert_eq!(host.log().events.len(), 1);
    }

    #[tokio::test]
    async fn an_open_request_waits_for_respond() {
        let (host, driver) = setup(Fence(1));
        let request_id = RequestId::new("r1");
        driver.script(
            FakeCall::Prompt,
            vec![
                FakeStep::OpenRequest(approval("r1")),
                FakeStep::Emit(reply("m1", "done")),
            ],
        );

        let running = tokio::spawn({
            let driver = driver.clone();
            async move { driver.prompt(Fence(1), dispatch("op1", "t1")).await }
        });
        until_waiting(&driver, &request_id).await;
        assert_eq!(host.log().opened, vec![approval("r1")]);
        assert!(host.log().events.is_empty());

        driver
            .respond(Fence(1), &request_id, allow())
            .await
            .unwrap();
        assert_eq!(running.await.unwrap(), DispatchOutcome::Accepted);
        assert_eq!(host.log().events, vec![reply("m1", "done")]);
        assert!(driver.commands().contains(&FakeCommand::Respond {
            request_id: request_id.clone(),
            answer: allow(),
        }));

        // Answered once; a second answer finds nothing to answer.
        assert!(matches!(
            driver.respond(Fence(1), &request_id, allow()).await,
            Err(DriverError::UnknownRequest(_))
        ));
    }

    #[tokio::test]
    async fn a_withdrawn_request_releases_the_script() {
        let (host, driver) = setup(Fence(1));
        let request_id = RequestId::new("r1");
        driver.script(
            FakeCall::Prompt,
            vec![
                FakeStep::OpenRequest(approval("r1")),
                FakeStep::Emit(reply("m1", "after")),
            ],
        );
        let running = tokio::spawn({
            let driver = driver.clone();
            async move { driver.prompt(Fence(1), dispatch("op1", "t1")).await }
        });
        until_waiting(&driver, &request_id).await;

        driver
            .play(vec![FakeStep::Withdraw(
                request_id.clone(),
                CancelCause::AgentWithdrew,
            )])
            .await;

        assert_eq!(running.await.unwrap(), DispatchOutcome::Accepted);
        let log = host.log();
        assert_eq!(log.withdrawn, vec![(request_id, CancelCause::AgentWithdrew)]);
        assert_eq!(log.events, vec![reply("m1", "after")]);
    }

    #[tokio::test]
    async fn stale_fences_are_refused_both_ways() {
        let (host, driver) = setup(Fence(2));

        assert!(matches!(
            driver.initialize(Fence(1)).await,
            Err(DriverError::StaleFence {
                current: Fence(2),
                got: Fence(1)
            })
        ));
        match driver.prompt(Fence(1), dispatch("op1", "t1")).await {
            DispatchOutcome::Rejected { failure } => {
                assert_eq!(failure.class, FailureClass::Transport)
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
        assert!(matches!(
            driver.respond(Fence(1), &RequestId::new("r1"), allow()).await,
            Err(DriverError::StaleFence { .. })
        ));
        assert!(driver.commands().is_empty());

        // A late event from an older generation is dropped by the host…
        driver
            .play(vec![FakeStep::EmitWithFence(Fence(1), reply("m0", "late"))])
            .await;
        // …and so is everything from this driver once the host reconnects.
        host.set_fence(Fence(3));
        driver.play(vec![FakeStep::Emit(reply("m1", "old"))]).await;

        let log = host.log();
        assert!(log.events.is_empty());
        assert_eq!(log.dropped, 2);
    }

    #[tokio::test]
    async fn queued_failures_and_close() {
        let (_host, driver) = setup(Fence(1));
        driver.fail_next(
            FakeCall::Initialize,
            DriverError::failed(Failure::new(FailureClass::Auth, "signed out")),
        );
        match driver.initialize(Fence(1)).await {
            Err(DriverError::Failed(failure)) => assert_eq!(failure.class, FailureClass::Auth),
            other => panic!("expected an auth failure, got {other:?}"),
        }
        assert!(driver.initialize(Fence(1)).await.is_ok());

        driver.fail_next(
            FakeCall::Prompt,
            DriverError::failed(Failure::new(FailureClass::UsageLimit, "limit")),
        );
        match driver.prompt(Fence(1), dispatch("op1", "t1")).await {
            DispatchOutcome::Rejected { failure } => {
                assert_eq!(failure.class, FailureClass::UsageLimit)
            }
            other => panic!("expected Rejected, got {other:?}"),
        }

        // Closing releases a waiting script and refuses later calls.
        let request_id = RequestId::new("r1");
        driver.script(
            FakeCall::Prompt,
            vec![
                FakeStep::OpenRequest(approval("r1")),
                FakeStep::Emit(reply("m1", "never")),
            ],
        );
        let running = tokio::spawn({
            let driver = driver.clone();
            async move { driver.prompt(Fence(1), dispatch("op2", "t2")).await }
        });
        until_waiting(&driver, &request_id).await;
        driver.close(Fence(1)).await.unwrap();
        assert_eq!(running.await.unwrap(), DispatchOutcome::Accepted);
        assert!(driver.waiting_requests().is_empty());
        assert!(matches!(
            driver
                .set_option(Fence(1), "model", OptionValue::String("x".to_string()))
                .await,
            Err(DriverError::Closed)
        ));
        assert!(matches!(
            driver.prompt(Fence(1), dispatch("op3", "t3")).await,
            DispatchOutcome::Rejected { .. }
        ));
    }

    #[tokio::test]
    async fn an_exit_is_reported_ends_waiting_scripts_and_refuses_later_calls() {
        let (host, driver) = setup(Fence(1));
        let request_id = RequestId::new("r1");
        driver.script(
            FakeCall::Prompt,
            vec![
                FakeStep::OpenRequest(approval("r1")),
                FakeStep::Emit(reply("m1", "never")),
            ],
        );
        let running = tokio::spawn({
            let driver = driver.clone();
            async move { driver.prompt(Fence(1), dispatch("op1", "t1")).await }
        });
        until_waiting(&driver, &request_id).await;
        assert!(driver.exited(Fence(1)).now_or_never().is_none());

        let failure = Failure::new(FailureClass::Transport, "the agent crashed");
        driver.play(vec![FakeStep::Exit(failure.clone())]).await;

        assert_eq!(running.await.unwrap(), DispatchOutcome::Accepted);
        assert!(host.log().events.is_empty());
        // Asked after the exit: at once, and again. Never under another fence.
        for _ in 0..2 {
            let reported = driver.exited(Fence(1)).now_or_never();
            assert_eq!(reported, Some(failure.clone()));
        }
        assert!(driver.exited(Fence(2)).now_or_never().is_none());
        assert!(matches!(
            driver.cancel(Fence(1)).await,
            Err(DriverError::Closed)
        ));
        driver.close(Fence(1)).await.unwrap();
    }

    #[tokio::test]
    async fn a_close_is_not_an_exit() {
        let (_host, driver) = setup(Fence(1));
        let failure = Failure::new(FailureClass::Transport, "gone with the close");
        driver.script(FakeCall::Close, vec![FakeStep::Exit(failure)]);
        driver.close(Fence(1)).await.unwrap();
        assert!(driver.exited(Fence(1)).now_or_never().is_none());
    }

    #[tokio::test]
    async fn sessions_report_ignored_initial_options() {
        let (_host, driver) = setup(Fence(1));
        driver.ignore_initial_option("mode");
        let initial = vec![
            InitialOption {
                id: "model".to_string(),
                value: OptionValue::String("gpt-5".to_string()),
            },
            InitialOption {
                id: "mode".to_string(),
                value: OptionValue::String("plan".to_string()),
            },
        ];

        let opened = driver
            .new_session(Fence(1), open_session(initial.clone()))
            .await
            .unwrap();
        assert_eq!(opened.session_id, "fake-session");
        assert_eq!(
            opened.initial_options,
            vec![
                InitialOptionResult {
                    id: "model".to_string(),
                    outcome: InitialOptionOutcome::Confirmed,
                },
                InitialOptionResult {
                    id: "mode".to_string(),
                    outcome: InitialOptionOutcome::NotExecuted,
                },
            ]
        );

        let resumed = driver
            .resume_session(
                Fence(1),
                ResumeSession {
                    session_id: "native-1".to_string(),
                    store: None,
                    open: open_session(Vec::new()),
                },
            )
            .await
            .unwrap();
        assert_eq!(resumed.session_id, "native-1");
    }

    #[tokio::test]
    async fn setter_and_steer_outcomes_default_and_queue() {
        let (host, driver) = setup(Fence(1));
        let value = OptionValue::String("gpt-5".to_string());
        assert_eq!(
            driver.set_option(Fence(1), "model", value.clone()).await.unwrap(),
            SetterOutcome::Confirmed {
                current: value.clone()
            }
        );
        driver.push_setter_outcome(SetterOutcome::NotExecuted);
        assert_eq!(
            driver.set_option(Fence(1), "model", value).await.unwrap(),
            SetterOutcome::NotExecuted
        );

        let steering = driver.steering().expect("steering offered");
        driver.script(
            FakeCall::Steer,
            vec![FakeStep::SteerConsumed("op9".to_string())],
        );
        assert_eq!(
            steering.steer(Fence(1), dispatch("op9", "t1")).await.unwrap(),
            SteerOutcome::Injected
        );
        driver.push_steer_outcome(SteerOutcome::PromptRequired);
        assert_eq!(
            steering.steer(Fence(1), dispatch("op10", "t1")).await.unwrap(),
            SteerOutcome::PromptRequired
        );
        assert_eq!(
            host.log().turns,
            vec![FakeTurnCall::SteerConsumed("op9".to_string())]
        );
    }

    #[test]
    fn optional_methods_follow_fake_optional() {
        let host = FakeHost::new(Fence(1));
        let all = FakeDriver::new(Fence(1), host.context());
        assert!(all.steering().is_some() && all.forking().is_some());
        assert!(all.rewinding().is_some() && all.compacting().is_some());
        assert!(all.task_control().is_some() && all.goals().is_some());
        assert!(all.option_probe().is_some());

        let none = FakeDriver::new(Fence(1), host.context()).with_optional(FakeOptional::NONE);
        assert!(none.steering().is_none() && none.forking().is_none());
        assert!(none.rewinding().is_none() && none.compacting().is_none());
        assert!(none.task_control().is_none() && none.goals().is_none());
        assert!(none.option_probe().is_none());
    }

    struct Factory {
        declared: SessionCapabilities,
        optional: FakeOptional,
    }

    #[async_trait]
    impl DriverFactory for Factory {
        fn declared(&self) -> SessionCapabilities {
            self.declared
        }

        async fn create(
            &self,
            fence: Fence,
            _launch: ResolvedLaunch,
            ctx: DriverContext,
        ) -> Result<Arc<dyn AgentDriver>, DriverError> {
            Ok(Arc::new(
                FakeDriver::new(fence, ctx).with_optional(self.optional),
            ))
        }
    }

    fn launch() -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Pi),
            program: PathBuf::from("pi"),
            args: vec!["--mode".to_string(), "rpc".to_string()],
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            credential_binding: CredentialBinding::new("pi:fixture"),
            provider_binding: None,
        }
    }

    #[tokio::test]
    async fn create_driver_refuses_an_undeclared_implementation_gap() {
        let host = FakeHost::new(Fence(1));
        let declared = SessionCapabilities {
            compact: true,
            ..SessionCapabilities::default()
        };

        let ok = Factory {
            declared,
            optional: FakeOptional::ALL,
        };
        assert!(create_driver(&ok, Fence(1), launch(), host.context())
            .await
            .is_ok());

        let missing = Factory {
            declared,
            optional: FakeOptional {
                compacting: false,
                ..FakeOptional::ALL
            },
        };
        match create_driver(&missing, Fence(1), launch(), host.context()).await {
            Err(DriverError::Capability(error)) => assert_eq!(error.capability, "compact"),
            Err(other) => panic!("expected a capability error, got {other:?}"),
            Ok(_) => panic!("expected a capability error"),
        }
    }
}
