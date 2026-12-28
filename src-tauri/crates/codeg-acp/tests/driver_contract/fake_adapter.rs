//! The suite's first driver: `FakeUnderTest` scripts a `FakeDriver` to play
//! each scenario the way a driver that keeps the contract does and, given a
//! [`Flaw`], the way one that breaks it does (`self_test` checks that the
//! suite notices).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use codeg_acp::driver::fake::{FakeCall, FakeCommand, FakeDriver, FakeOptional, FakeStep};
use codeg_acp::driver::{
    create_driver, AgentDriver, Dispatch, DispatchUpdate, DriverContext, DriverError,
    DriverFactory, Fence, TurnEnd, TurnRef,
};
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, ApprovalOption, ApprovalSubject, CancelCause, CredentialBinding,
    DispatchOutcome, Failure, FailureClass, ForkSupport, Item, ItemBody, ItemId, ItemStatus,
    LimitHit, LimitKind, LimitScope, NoticeSeverity, Request, RequestId, RequestPayload,
    ResolvedLaunch, ResponseRoute, RewindSupport, SessionCapabilities, SteeringMode, StopReason,
    TextChannel, ToolCall, ToolCanonical, ToolKind, TurnId,
};
use codeg_protocol::models::agent::AgentType;

use crate::harness::{eventually, Beat, Call, DriverUnderTest, ProcessMode, SessionUnderTest};
use crate::scenarios::{Grade, Scenario, TurnEndPath};

/// The credential the fixture launch and its limit name.
const BINDING: &str = "fake:fixture";

/// Every optional capability, so every accessor is on trial.
pub fn every_capability() -> SessionCapabilities {
    SessionCapabilities {
        fork: ForkSupport::Checkpoint,
        rewind: RewindSupport::Files,
        compact: true,
        steering: SteeringMode::Inject,
        goal: true,
        async_tasks: true,
        ..SessionCapabilities::default()
    }
}

/// A launch nothing runs: the fake has no process.
pub fn launch() -> ResolvedLaunch {
    ResolvedLaunch {
        instance: AgentInstanceId::default_for(AgentType::Codex),
        program: PathBuf::from("fake-agent"),
        args: Vec::new(),
        env_set: BTreeMap::new(),
        env_remove: Vec::new(),
        home: BTreeMap::new(),
        credential_binding: CredentialBinding::new(BINDING),
        provider_binding: None,
    }
}

/// The optional methods a fake declaring `declared` offers: exactly those.
fn implemented(declared: &SessionCapabilities) -> FakeOptional {
    FakeOptional {
        steering: declared.steering == SteeringMode::Inject,
        forking: declared.fork != ForkSupport::None,
        rewinding: declared.rewind != RewindSupport::None,
        compacting: declared.compact,
        task_control: declared.async_tasks,
        goals: declared.goal,
        option_probe: true,
    }
}

/// A way to break the contract, one per rule `self_test` proves the suite
/// enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flaw {
    /// Ends a turn with its running tool call still open.
    LeavesToolOpen,
    /// Closes a half-streamed item as failed instead of retracting it.
    FailsDraft,
    /// Opens the turn-scoped request without naming its turn.
    UntaggedRequest,
    /// Opens the turn-scoped request naming the turn before.
    MistagsRequest,
    /// Withdraws the request that outlives the turn when the turn ends.
    WithdrawsOutliving,
    /// Reports a repeated terminal frame as a second turn end.
    RepeatsTurnEnd,
    /// Reports a late terminal frame as the end of the latest turn.
    EndsLatestTurn,
    /// Emits an event after `close` returned.
    TalksAfterClose,
    /// At close, withdraws its pending requests itself as `agent_withdrew`,
    /// so they miss the `session_ended` withdrawal a closed session owes.
    WithdrawsAtClose,
    /// At close, withdraws its turn-scoped requests as `turn_ended` without
    /// ending their turn.
    WithdrawsAsTurnEnded,
    /// Streams a reply delta and a tool call's output and close for a
    /// prompt it rejected.
    StreamsRejected,
    /// The same for a prompt handled without the model.
    StreamsHandled,
    /// Upgrades an admitted dispatch under the next attempt.
    UpgradesWrongAttempt,
    /// Offers every optional method whatever it declares.
    UndeclaredAccessor,
    /// Its `cancel` waits behind the hung dispatch.
    CancelWaits,
    /// Never says its process is gone.
    HidesExit,
    /// Says its process is gone before it has settled its turn.
    ExitsFirst,
    /// Reports its own close as an exit.
    ExitsAtClose,
}

/// FakeDriver under test, declaring `declared`, in `modes`.
pub struct FakeUnderTest {
    declared: SessionCapabilities,
    modes: Vec<ProcessMode>,
    flaw: Option<Flaw>,
    /// Whether a turn still running at close ends, reported, on the way out.
    ends_turn_at_close: bool,
    /// The process mode of every session opened so far.
    opened: Mutex<Vec<ProcessMode>>,
}

impl FakeUnderTest {
    pub fn new(declared: SessionCapabilities, modes: &[ProcessMode]) -> Self {
        Self {
            declared,
            modes: modes.to_vec(),
            flaw: None,
            ends_turn_at_close: false,
            opened: Mutex::default(),
        }
    }

    pub fn flawed(declared: SessionCapabilities, modes: &[ProcessMode], flaw: Flaw) -> Self {
        Self {
            flaw: Some(flaw),
            ..Self::new(declared, modes)
        }
    }

    /// This fake, except that closing ends a turn still running, cancelled,
    /// and reports it, the way an agent answering its stdin closing with a
    /// last terminal frame does. Equally within the contract.
    pub fn ending_turns_at_close(self) -> Self {
        Self {
            ends_turn_at_close: true,
            ..self
        }
    }

    /// The process mode of every session opened so far, in order.
    pub fn opened_modes(&self) -> Vec<ProcessMode> {
        lock(&self.opened).clone()
    }
}

#[async_trait]
impl DriverUnderTest for FakeUnderTest {
    fn name(&self) -> &str {
        "FakeDriver"
    }

    fn modes(&self) -> Vec<ProcessMode> {
        self.modes.clone()
    }

    /// The fake has no process, so both modes play alike; recording the
    /// mode shows the harness asks for each.
    async fn open(
        &self,
        scenario: Scenario,
        mode: ProcessMode,
        fence: Fence,
        ctx: DriverContext,
    ) -> Result<Box<dyn SessionUnderTest>, DriverError> {
        lock(&self.opened).push(mode);
        let optional = if self.flaw == Some(Flaw::UndeclaredAccessor) {
            FakeOptional::ALL
        } else {
            implemented(&self.declared)
        };
        let factory = FakeFactory::new(self.declared, optional);
        create_driver(&factory, fence, launch(), ctx).await?;
        let driver = factory.take().ok_or(DriverError::Closed)?;
        Ok(Box::new(FakeSession {
            driver,
            declared: self.declared,
            scenario,
            flaw: self.flaw,
            ends_turn_at_close: self.ends_turn_at_close,
            native: Mutex::default(),
        }))
    }
}

/// A factory for `create_driver` that keeps the `FakeDriver` it made, so
/// the adapter can script it.
pub struct FakeFactory {
    declared: SessionCapabilities,
    optional: FakeOptional,
    created: Mutex<Option<Arc<FakeDriver>>>,
}

impl FakeFactory {
    pub fn new(declared: SessionCapabilities, optional: FakeOptional) -> Self {
        Self {
            declared,
            optional,
            created: Mutex::new(None),
        }
    }

    fn take(&self) -> Option<Arc<FakeDriver>> {
        lock(&self.created).take()
    }
}

#[async_trait]
impl DriverFactory for FakeFactory {
    fn declared(&self) -> SessionCapabilities {
        self.declared
    }

    async fn create(
        &self,
        fence: Fence,
        _launch: ResolvedLaunch,
        ctx: DriverContext,
    ) -> Result<Arc<dyn AgentDriver>, DriverError> {
        let driver = Arc::new(FakeDriver::new(fence, ctx).with_optional(self.optional));
        *lock(&self.created) = Some(driver.clone());
        Ok(driver)
    }
}

/// One fake session and the native side the scripts stand for.
struct FakeSession {
    driver: Arc<FakeDriver>,
    declared: SessionCapabilities,
    scenario: Scenario,
    flaw: Option<Flaw>,
    ends_turn_at_close: bool,
    native: Mutex<Native>,
}

/// What the native side has going.
#[derive(Default)]
struct Native {
    /// Running tool calls, with their turns.
    running: Vec<(TurnId, ItemId)>,
    /// Half-streamed items not settled yet, with their turns.
    drafts: Vec<(TurnId, ItemId)>,
    /// Every item half-streamed so far.
    half_streamed: Vec<ItemId>,
    /// Requests opened and not answered.
    open: Vec<Request>,
    /// Turns whose end was sent.
    ended: Vec<TurnRef>,
    /// The turn of the latest prompt.
    latest: Option<TurnRef>,
}

impl FakeSession {
    fn has(&self, flaw: Flaw) -> bool {
        self.flaw == Some(flaw)
    }

    fn native(&self) -> MutexGuard<'_, Native> {
        lock(&self.native)
    }

    fn ended(&self, turn: &TurnRef) -> bool {
        self.native().ended.contains(turn)
    }

    /// Queue the reply to a prompt this scenario needs.
    fn prepare_prompt(&self, dispatch: &Dispatch) {
        let turn = &dispatch.turn;
        match self.scenario {
            Scenario::Dispatch(Grade::AdmittedThenAccepted) => {
                self.driver.push_outcome(DispatchOutcome::Admitted)
            }
            // The agent refused it: nothing runs.
            Scenario::Dispatch(Grade::Rejected) => {
                self.driver.push_outcome(DispatchOutcome::Rejected {
                    failure: Failure::new(FailureClass::Request, "The agent refused the prompt."),
                });
                if self.has(Flaw::StreamsRejected) {
                    self.driver
                        .script(FakeCall::Prompt, stray_output(&turn.turn_id));
                }
            }
            // A local command: the turn ends without the model, showing
            // only the command's notice and its reply.
            Scenario::Dispatch(Grade::Handled) => {
                self.driver.push_outcome(DispatchOutcome::Handled);
                let mut steps = command_notice(&turn.turn_id);
                steps.push(command_reply(&turn.turn_id));
                if self.has(Flaw::StreamsHandled) {
                    steps.extend(stray_output(&turn.turn_id));
                }
                let end = end_of(turn, StopReason::EndTurn, None);
                steps.push(FakeStep::TurnEnded(end));
                self.driver.script(FakeCall::Prompt, steps);
                self.native().ended.push(turn.clone());
            }
            Scenario::Dispatch(Grade::Unknown) => {
                self.driver.push_outcome(DispatchOutcome::Unknown)
            }
            // The write hangs on an approval nobody answers.
            Scenario::StuckDispatch => {
                let stuck = approval(&turn.turn_id, "stuck", false);
                self.native().open.push(stuck.clone());
                self.driver
                    .script(FakeCall::Prompt, vec![FakeStep::OpenRequest(stuck)]);
            }
            _ => {}
        }
    }

    /// Open `request` from a background script, whose step waits for the
    /// answer; returns once the driver waits on it.
    async fn open_request(&self, request: Request) {
        let request_id = request.request_id.clone();
        self.native().open.push(request.clone());
        let driver = self.driver.clone();
        tokio::spawn(async move { driver.play(vec![FakeStep::OpenRequest(request)]).await });
        eventually(|| self.driver.waiting_requests().contains(&request_id)).await;
    }

    async fn work(&self, turn: &TurnRef) {
        let turn_id = &turn.turn_id;
        let tool = ItemId::new(format!("{turn_id}-tool"));
        let draft = ItemId::new(format!("{turn_id}-draft"));
        {
            let mut native = self.native();
            native.running.push((turn_id.clone(), tool.clone()));
            native.drafts.push((turn_id.clone(), draft.clone()));
            native.half_streamed.push(draft.clone());
        }
        let opened = "{\"cmd";
        self.driver
            .play(vec![
                upsert(&tool, turn_id, ItemStatus::InProgress, shell_call(None)),
                FakeStep::Emit(AgentEvent::ItemAppendOutput {
                    item_id: tool,
                    text: "running 12 tests\n".to_string(),
                    replace: false,
                }),
                upsert(&draft, turn_id, ItemStatus::Pending, shell_call(Some(opened))),
                FakeStep::Emit(AgentEvent::ItemAppendText {
                    item_id: draft,
                    channel: TextChannel::Input,
                    from: opened.len() as u64,
                    text: "\": \"cargo".to_string(),
                }),
            ])
            .await;
        let mut scoped = approval(turn_id, "approval", false);
        if self.has(Flaw::UntaggedRequest) {
            scoped.turn_id = None;
        } else if self.has(Flaw::MistagsRequest) {
            scoped.turn_id = Some(TurnId::new("t0"));
        }
        self.open_request(scoped).await;
        self.open_request(approval(turn_id, "question", true)).await;
    }

    async fn end_turn(&self, turn: &TurnRef, path: TurnEndPath) {
        let steps = self.turn_end_steps(turn, path);
        self.driver.play(steps).await;
    }

    /// The agent's process goes in `turn`: the driver settles it, then says
    /// so.
    async fn exit(&self, turn: &TurnRef) {
        if self.has(Flaw::ExitsFirst) {
            self.driver.exit(process_gone());
            // Whoever waits on the exit hears of it now.
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
        }
        let mut steps = self.turn_end_steps(turn, TurnEndPath::ProcessExit);
        if !self.has(Flaw::HidesExit) {
            steps.push(FakeStep::Exit(process_gone()));
        }
        self.driver.play(steps).await;
    }

    /// What ending `turn` along `path` sends: its items settled, then its
    /// end, unless Codeg ended it.
    fn turn_end_steps(&self, turn: &TurnRef, path: TurnEndPath) -> Vec<FakeStep> {
        let (tool_status, stop_reason, failure) = match path {
            TurnEndPath::EndTurn => (ItemStatus::Completed, StopReason::EndTurn, None),
            TurnEndPath::Cancel => (ItemStatus::Cancelled, StopReason::Cancelled, None),
            TurnEndPath::Failure => (ItemStatus::Failed, StopReason::Error, Some(usage_limit())),
            // Settled as cancelled, the way Pi does when its stdin closes.
            TurnEndPath::ProcessExit => (ItemStatus::Cancelled, StopReason::Cancelled, None),
            // Not reported: the controller closed the turn already.
            TurnEndPath::Superseded => (ItemStatus::Cancelled, StopReason::Superseded, None),
        };
        let draft_status = if self.has(Flaw::FailsDraft) {
            ItemStatus::Failed
        } else {
            ItemStatus::Retracted
        };
        let mut steps = Vec::new();
        {
            let mut native = self.native();
            for item_id in take_turn(&mut native.running, &turn.turn_id) {
                if !self.has(Flaw::LeavesToolOpen) {
                    steps.push(close_item(item_id, tool_status));
                }
            }
            for item_id in take_turn(&mut native.drafts, &turn.turn_id) {
                steps.push(close_item(item_id, draft_status));
            }
            if self.has(Flaw::WithdrawsOutliving) {
                for request in &native.open {
                    if request.outlives_turn && request.turn_id.as_ref() == Some(&turn.turn_id) {
                        let request_id = request.request_id.clone();
                        steps.push(FakeStep::Withdraw(request_id, CancelCause::TurnEnded));
                    }
                }
            }
            native.ended.push(turn.clone());
        }
        if path != TurnEndPath::Superseded {
            steps.push(FakeStep::TurnEnded(end_of(turn, stop_reason, failure)));
        }
        steps
    }

    /// The latest prompt's turn, if it hasn't ended and still has a tool
    /// call, a draft or a turn-scoped request going.
    fn running_turn(&self) -> Option<TurnRef> {
        let native = self.native();
        let latest = native.latest.clone()?;
        let turn_id = &latest.turn_id;
        let items_going = native
            .running
            .iter()
            .chain(&native.drafts)
            .any(|(owner, _)| owner == turn_id);
        let requests_going = native
            .open
            .iter()
            .any(|request| !request.outlives_turn && request.turn_id.as_ref() == Some(turn_id));
        let ended = native.ended.contains(&latest);
        ((items_going || requests_going) && !ended).then_some(latest)
    }

    /// The native protocol sent `turn`'s terminal frame again.
    async fn repeat_end(&self, turn: TurnRef) {
        if !self.ended(&turn) {
            self.end_turn(&turn, TurnEndPath::EndTurn).await;
        } else if self.has(Flaw::RepeatsTurnEnd) {
            let end = end_of(&turn, StopReason::EndTurn, None);
            self.driver.play(vec![FakeStep::TurnEnded(end)]).await;
        } else if self.has(Flaw::EndsLatestTurn) {
            let latest = self.native().latest.clone();
            if let Some(latest) = latest.filter(|latest| *latest != turn) {
                let end = end_of(&latest, StopReason::EndTurn, None);
                self.driver.play(vec![FakeStep::TurnEnded(end)]).await;
            }
        }
        // Otherwise the driver drops the repeat, as it should.
    }
}

#[async_trait]
impl SessionUnderTest for FakeSession {
    fn driver(&self) -> Arc<dyn AgentDriver> {
        self.driver.clone()
    }

    fn declared(&self) -> SessionCapabilities {
        self.declared
    }

    fn prepare(&self, call: Call<'_>) {
        match call {
            Call::Prompt(dispatch) => {
                self.native().latest = Some(dispatch.turn.clone());
                self.prepare_prompt(dispatch);
            }
            Call::Respond(request_id) => self
                .native()
                .open
                .retain(|request| request.request_id != *request_id),
            Call::Cancel if self.has(Flaw::CancelWaits) => self.driver.script(
                FakeCall::Cancel,
                vec![FakeStep::OpenRequest(cancel_blocker())],
            ),
            Call::Close if self.has(Flaw::TalksAfterClose) => {
                let driver = self.driver.clone();
                tokio::spawn(async move {
                    // The reader runs on after `close` returned.
                    eventually(|| driver.commands().contains(&FakeCommand::Close)).await;
                    driver.play(vec![late_text()]).await;
                });
            }
            Call::Close if self.has(Flaw::ExitsAtClose) => self.driver.exit(process_gone()),
            Call::Close if self.has(Flaw::WithdrawsAtClose) => {
                let steps: Vec<FakeStep> = self
                    .native()
                    .open
                    .iter()
                    .map(|request| {
                        let request_id = request.request_id.clone();
                        FakeStep::Withdraw(request_id, CancelCause::AgentWithdrew)
                    })
                    .collect();
                self.driver.script(FakeCall::Close, steps);
            }
            Call::Close if self.has(Flaw::WithdrawsAsTurnEnded) => {
                let steps: Vec<FakeStep> = self
                    .native()
                    .open
                    .iter()
                    .filter(|request| !request.outlives_turn)
                    .map(|request| {
                        let request_id = request.request_id.clone();
                        FakeStep::Withdraw(request_id, CancelCause::TurnEnded)
                    })
                    .collect();
                self.driver.script(FakeCall::Close, steps);
            }
            // The agent's last terminal frame arrives while it shuts down.
            Call::Close if self.ends_turn_at_close => {
                if let Some(turn) = self.running_turn() {
                    let steps = self.turn_end_steps(&turn, TurnEndPath::Cancel);
                    self.driver.script(FakeCall::Close, steps);
                }
            }
            Call::Cancel | Call::StopTask | Call::Close => {}
        }
    }

    async fn beat(&self, beat: Beat) {
        match beat {
            Beat::Work(turn) => self.work(&turn).await,
            Beat::End(turn, TurnEndPath::ProcessExit) => self.exit(&turn).await,
            Beat::End(turn, path) => self.end_turn(&turn, path).await,
            Beat::RepeatEnd(turn) => self.repeat_end(turn).await,
            Beat::AgentTurn => self.driver.play(vec![FakeStep::AgentTurnStarted]).await,
            Beat::Confirm(op_id, turn) => {
                let attempt = if self.has(Flaw::UpgradesWrongAttempt) {
                    turn.attempt + 1
                } else {
                    turn.attempt
                };
                let update = DispatchUpdate {
                    op_id,
                    turn: TurnRef { attempt, ..turn },
                    outcome: DispatchOutcome::Accepted,
                };
                self.driver
                    .play(vec![FakeStep::DispatchUpdate(update)])
                    .await;
            }
            Beat::Aside => self.open_request(aside()).await,
            Beat::Rejoin(turn) => self.driver.play(rejoin(&turn.turn_id)).await,
        }
    }

    fn writes(&self) -> Vec<String> {
        self.driver
            .commands()
            .into_iter()
            .filter_map(|command| match command {
                FakeCommand::Prompt(dispatch) | FakeCommand::Steer(dispatch) => {
                    Some(dispatch.op_id)
                }
                _ => None,
            })
            .collect()
    }

    fn half_streamed(&self) -> Vec<ItemId> {
        self.native().half_streamed.clone()
    }
}

// ---------------------------------------------------------------------------
// Fixture values.
// ---------------------------------------------------------------------------

fn upsert(id: &ItemId, turn_id: &TurnId, status: ItemStatus, body: ItemBody) -> FakeStep {
    FakeStep::Emit(AgentEvent::ItemUpsert {
        item: Item {
            id: id.clone(),
            turn_id: Some(turn_id.clone()),
            parent_id: None,
            status,
            at: None,
            body,
        },
    })
}

fn close_item(item_id: ItemId, status: ItemStatus) -> FakeStep {
    FakeStep::Emit(AgentEvent::ItemClose { item_id, status })
}

/// `cargo test`, its arguments still streaming when `input_streaming` is
/// given.
fn shell_call(input_streaming: Option<&str>) -> ItemBody {
    ItemBody::ToolCall(Box::new(ToolCall {
        name: "Bash".to_string(),
        canonical: ToolCanonical::Shell,
        title: Some("cargo test".to_string()),
        kind: Some(ToolKind::Execute),
        input: None,
        input_streaming: input_streaming.map(str::to_string),
        output: None,
        images: Vec::new(),
        exit_code: None,
        changes: Vec::new(),
        terminal_ref: None,
        locations: Vec::new(),
        approval: None,
        subagent_ref: None,
        extra: None,
    }))
}

/// An approval for the turn's tool call, `<turn>-<name>`.
fn approval(turn_id: &TurnId, name: &str, outlives_turn: bool) -> Request {
    Request {
        request_id: RequestId::new(format!("{turn_id}-{name}")),
        turn_id: Some(turn_id.clone()),
        item_id: Some(ItemId::new(format!("{turn_id}-tool"))),
        response_route: if outlives_turn {
            ResponseRoute::Message
        } else {
            ResponseRoute::Live
        },
        outlives_turn,
        payload: RequestPayload::Approval {
            subject: ApprovalSubject::Tool,
            title: "Run cargo test?".to_string(),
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

/// An MCP server asks the user to sign in, outside any turn.
fn aside() -> Request {
    url_request("aside-sign-in", ResponseRoute::Live)
}

/// What a `cancel` that waits behind dispatch hangs on.
fn cancel_blocker() -> Request {
    url_request("cancel-blocker", ResponseRoute::NotResumable)
}

fn url_request(request_id: &str, response_route: ResponseRoute) -> Request {
    Request {
        request_id: RequestId::new(request_id),
        turn_id: None,
        item_id: None,
        response_route,
        outlives_turn: true,
        payload: RequestPayload::Url {
            server: Some("docs".to_string()),
            message: "Sign in to the docs server.".to_string(),
            url: "https://docs.example.com/sign-in".to_string(),
        },
    }
}

/// What a local command shows: a notice under a provisional id, rebound to
/// its own, then completed under that.
fn command_notice(turn_id: &TurnId) -> Vec<FakeStep> {
    let provisional = ItemId::new(format!("{turn_id}-notice-draft"));
    let notice = ItemId::new(format!("{turn_id}-notice"));
    let head = "Context: ";
    let body = ItemBody::Notice {
        severity: NoticeSeverity::Info,
        text: head.to_string(),
        detail: None,
        code: None,
        params: BTreeMap::new(),
    };
    vec![
        upsert(&provisional, turn_id, ItemStatus::InProgress, body),
        FakeStep::Emit(AgentEvent::ItemRebind {
            from: provisional,
            to: notice.clone(),
        }),
        FakeStep::Emit(AgentEvent::ItemAppendText {
            item_id: notice.clone(),
            channel: TextChannel::Text,
            from: head.len() as u64,
            text: "12% used.".to_string(),
        }),
        close_item(notice, ItemStatus::Completed),
    ]
}

/// What a local command answers: an assistant message, whole.
fn command_reply(turn_id: &TurnId) -> FakeStep {
    upsert(
        &ItemId::new(format!("{turn_id}-command-reply")),
        turn_id,
        ItemStatus::Completed,
        ItemBody::AssistantText {
            text: "**Model:** opus".to_string(),
        },
    )
}

/// Output for a turn with no model behind it: a reply delta, a tool call's
/// output and its close, none of them started.
fn stray_output(turn_id: &TurnId) -> Vec<FakeStep> {
    let reply = ItemId::new(format!("{turn_id}-reply"));
    let tool = ItemId::new(format!("{turn_id}-tool"));
    vec![
        FakeStep::Emit(AgentEvent::ItemAppendText {
            item_id: reply,
            channel: TextChannel::Text,
            from: 0,
            text: "Running the tests now.".to_string(),
        }),
        FakeStep::Emit(AgentEvent::ItemAppendOutput {
            item_id: tool.clone(),
            text: "running 12 tests\n".to_string(),
            replace: false,
        }),
        close_item(tool, ItemStatus::Completed),
    ]
}

fn late_text() -> FakeStep {
    FakeStep::Emit(AgentEvent::ItemAppendText {
        item_id: ItemId::new("late-reply"),
        channel: TextChannel::Text,
        from: 0,
        text: "Still here.".to_string(),
    })
}

/// A rejoin replay of the turn: the reply's last delta, a tool call's
/// output and close, all without their starts; then the reply's completion,
/// twice.
fn rejoin(turn_id: &TurnId) -> Vec<FakeStep> {
    let reply = ItemId::new(format!("{turn_id}-reply"));
    let tool = ItemId::new(format!("{turn_id}-rejoin-tool"));
    let head = "All 12";
    let tail = " tests pass.";
    let done = upsert(
        &reply,
        turn_id,
        ItemStatus::Completed,
        ItemBody::AssistantText {
            text: format!("{head}{tail}"),
        },
    );
    vec![
        FakeStep::Emit(AgentEvent::ItemAppendText {
            item_id: reply,
            channel: TextChannel::Text,
            from: head.len() as u64,
            text: tail.to_string(),
        }),
        FakeStep::Emit(AgentEvent::ItemAppendOutput {
            item_id: tool.clone(),
            text: "test result: ok. 12 passed\n".to_string(),
            replace: false,
        }),
        close_item(tool, ItemStatus::Completed),
        done.clone(),
        done,
    ]
}

/// The failure of a turn that ran into the five-hour window.
fn usage_limit() -> Failure {
    Failure {
        native_code: Some("usage_limit_reached".to_string()),
        limit: Some(LimitHit {
            kind: LimitKind::Window,
            scope: LimitScope::Account,
            window_id: Some("five_hour".to_string()),
            credential_binding: CredentialBinding::new(BINDING),
            provider: "fake".to_string(),
        }),
        ..Failure::new(FailureClass::UsageLimit, "You've hit your usage limit.")
    }
}

/// Why `exited` says the process went.
fn process_gone() -> Failure {
    Failure::new(FailureClass::Transport, "The agent process exited.")
}

fn end_of(turn: &TurnRef, stop_reason: StopReason, failure: Option<Failure>) -> TurnEnd {
    TurnEnd {
        turn: turn.clone(),
        stop_reason,
        failure,
    }
}

/// Take `turn_id`'s entries out of `items`.
fn take_turn(items: &mut Vec<(TurnId, ItemId)>, turn_id: &TurnId) -> Vec<ItemId> {
    let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(items)
        .into_iter()
        .partition(|(owner, _)| owner == turn_id);
    *items = kept;
    taken.into_iter().map(|(_, item_id)| item_id).collect()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
