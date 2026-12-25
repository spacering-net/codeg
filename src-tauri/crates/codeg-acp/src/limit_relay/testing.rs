//! A relay on fake connections (tests only): real TurnControllers and the
//! fake driver under a [`RelayRuntime`] that moves conversations the way the
//! engine and the manager do.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AccountMode, AgentEvent, AgentInstanceId, ConfigChoice, CredentialBinding, DispatchOutcome,
    Failure, FailureClass, HandoffReason, ItemBody, LimitHit, LimitKind, LimitScope, MoveError,
    MoveMethod, MoveOutcome, MovePlan, NoticeCode, RelayState, RetryStatus, StopReason,
};
use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Set};
use tokio::sync::{oneshot, Semaphore};

use super::continuation::AttemptFacts;
use super::policy::{AccountState, ModelInUse};
use super::runtime::{AccountView, LiveConversation, RelayRuntime};
use super::LimitRelay;
use crate::db::entities::conversation;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::service::agent_instance_service::{self, NewInstance};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;
use crate::driver::fake::{FakeCall, FakeDriver, FakeHost, FakeStep};
use crate::driver::turn::{SessionEnd, TurnController};
use crate::driver::{
    AgentDriver, Dispatch, DispatchUpdate, DriverContext, EventSink, Fence, TurnEnd, TurnHold,
    TurnRef,
};
use crate::models::agent::AgentType;
use crate::moves::{is_manual, FirstTurnVerdict, MoveOpts};
use crate::usage_limits::{self, Exhaustion};
use crate::web::event_bridge::EventEmitter;

/// The model every fake conversation runs on.
pub(crate) const MODEL: &str = "claude-opus-5-5-20261101";
const WINDOW: u64 = 200_000;
const PROVIDER: &str = "anthropic";
/// What the runtime puts ahead of a fresh session's first message.
pub(crate) const HANDOFF: &str = "The conversation so far";

pub(crate) fn text(text: &str) -> Vec<PromptInputBlock> {
    vec![PromptInputBlock::Text {
        text: text.to_owned(),
    }]
}

pub(crate) fn instance(slug: &str) -> AgentInstanceId {
    AgentInstanceId::new(AgentType::ClaudeCode, slug).unwrap()
}

pub(crate) fn default_instance() -> AgentInstanceId {
    AgentInstanceId::default_for(AgentType::ClaudeCode)
}

/// A choice of the model option.
pub(crate) fn model_choice(model_id: Option<&str>) -> ConfigChoice {
    ConfigChoice {
        value: "opus".to_owned(),
        name: "Opus".to_owned(),
        description: None,
        model_id: model_id.map(str::to_owned),
        context_window: Some(WINDOW),
    }
}

/// What the agent does with a prompt.
#[derive(Debug, Clone)]
pub(crate) enum Play {
    Succeed,
    /// Takes it, then hits its account's usage limit.
    Limit,
    /// Takes it, then parks on that limit.
    Park,
    /// Takes it, then fails with this.
    Fail(Failure),
    /// Refuses it.
    Reject(Failure),
    /// Never says whether it got it.
    Silent,
    /// Takes it and works on.
    Work,
}

/// How a move goes.
#[derive(Debug, Clone)]
pub(crate) enum Moving {
    Works,
    /// The engine turns it down before anything happens.
    Refused(MoveError),
    /// The old session is gone when the new one doesn't open.
    FailsToOpen(MoveError),
    Panics,
}

/// A move the runtime was asked for.
#[derive(Debug, Clone)]
pub(crate) struct Moved {
    pub conversation_id: i32,
    pub to: AgentInstanceId,
    pub opts: MoveOpts,
    /// What the relay said the session opens with.
    pub model: Option<String>,
}

/// A conversation's connection.
pub(crate) struct FakeLive {
    pub conversation_id: i32,
    pub host: Arc<FakeHost>,
    pub turns: Arc<TurnController>,
    unattended: bool,
    fence: Arc<AtomicU64>,
    state: Mutex<LiveState>,
}

struct LiveState {
    instance: AgentInstanceId,
    driver: Arc<FakeDriver>,
    plays: HashMap<AgentInstanceId, VecDeque<Play>>,
    /// What was sent, by op id.
    inputs: HashMap<String, Vec<PromptInputBlock>>,
    /// Every prompt, with the account that got it.
    sent: Vec<(AgentInstanceId, Dispatch)>,
}

fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FakeLive {
    fn new(conversation_id: i32, unattended: bool) -> Arc<Self> {
        let fence = Fence(1);
        let host = FakeHost::new(fence);
        let turns = Arc::new(TurnController::new(host.clone(), fence));
        let driver = Arc::new(FakeDriver::new(fence, context(&host, &turns)));
        Arc::new(Self {
            conversation_id,
            host,
            turns,
            unattended,
            fence: Arc::new(AtomicU64::new(fence.0)),
            state: Mutex::new(LiveState {
                instance: default_instance(),
                driver,
                plays: HashMap::new(),
                inputs: HashMap::new(),
                sent: Vec::new(),
            }),
        })
    }

    /// What `instance` does with its next prompts; it succeeds after them.
    pub fn plays(&self, instance: &AgentInstanceId, plays: impl IntoIterator<Item = Play>) {
        locked(&self.state)
            .plays
            .entry(instance.clone())
            .or_default()
            .extend(plays);
    }

    pub fn sent(&self) -> Vec<(AgentInstanceId, Dispatch)> {
        locked(&self.state).sent.clone()
    }

    fn driver(&self) -> Arc<FakeDriver> {
        Arc::clone(&locked(&self.state).driver)
    }

    /// The agent's process goes by itself.
    pub fn exit(&self) {
        self.turns.session_ended(SessionEnd::Closed {
            failure: Some(Failure::new(FailureClass::Transport, "exited")),
        });
    }

    async fn release(&self) {
        self.turns.session_ended(SessionEnd::Continued);
        let driver = self.driver();
        let _ = driver.close(driver.fence()).await;
    }

    /// A new generation under `instance`, in the shell's order.
    fn open(&self, instance: &AgentInstanceId) {
        let fence = Fence(self.fence.load(Ordering::SeqCst) + 1);
        self.turns.set_fence(fence);
        self.host.set_fence(fence);
        self.fence.store(fence.0, Ordering::SeqCst);
        let driver = Arc::new(FakeDriver::new(fence, context(&self.host, &self.turns)));
        let mut state = locked(&self.state);
        state.instance = instance.clone();
        state.driver = driver;
    }

    async fn deliver(&self, dispatch: Dispatch, bindings: &Accounts) -> DispatchOutcome {
        let (driver, play, on) = {
            let mut state = locked(&self.state);
            let on = state.instance.clone();
            state
                .inputs
                .insert(dispatch.op_id.clone(), dispatch.input.clone());
            state.sent.push((on.clone(), dispatch.clone()));
            let play = state
                .plays
                .get_mut(&on)
                .and_then(VecDeque::pop_front)
                .unwrap_or(Play::Succeed);
            (Arc::clone(&state.driver), play, on)
        };
        let turn = dispatch.turn.clone();
        let accepted = FakeStep::DispatchUpdate(DispatchUpdate {
            op_id: dispatch.op_id.clone(),
            turn: turn.clone(),
            outcome: DispatchOutcome::Accepted,
        });
        let ended = |stop_reason, failure| {
            FakeStep::TurnEnded(TurnEnd {
                turn: turn.clone(),
                stop_reason,
                failure,
            })
        };
        let steps = match play {
            Play::Succeed => vec![accepted, ended(StopReason::EndTurn, None)],
            Play::Limit => vec![accepted, ended(StopReason::Error, Some(bindings.limit(&on)))],
            Play::Park => vec![
                accepted,
                FakeStep::Hold(
                    turn.clone(),
                    Some(TurnHold::UsageLimit {
                        failure: bindings.limit(&on),
                    }),
                ),
            ],
            Play::Fail(failure) => vec![accepted, ended(StopReason::Error, Some(failure))],
            Play::Work => vec![accepted],
            Play::Silent => {
                driver.push_outcome(DispatchOutcome::Unknown);
                Vec::new()
            }
            Play::Reject(failure) => {
                driver.push_outcome(DispatchOutcome::Rejected { failure });
                Vec::new()
            }
        };
        driver.script(FakeCall::Prompt, steps);
        driver.prompt(driver.fence(), dispatch).await
    }

    pub fn events(&self) -> Vec<AgentEvent> {
        self.host.log().events
    }

    /// Every `turn.completed`: the attempt it names, and its failure.
    pub fn completed(&self) -> Vec<(u32, Option<Failure>)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted {
                    attempt, failure, ..
                } => Some((attempt, failure)),
                _ => None,
            })
            .collect()
    }

    /// Every relay status published, `None` where it went away.
    pub fn relay_states(&self) -> Vec<Option<RelayState>> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::SessionPatch { patch } => patch.relay,
                _ => None,
            })
            .map(|relay| relay.map(|status| status.state))
            .collect()
    }

    /// Every `retry` published, `None` where it went away.
    pub fn retries(&self) -> Vec<Option<RetryStatus>> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::SessionPatch { patch } => patch.retry,
                _ => None,
            })
            .collect()
    }

    /// The params of every notice `code`.
    pub fn notices(&self, code: NoticeCode) -> Vec<BTreeMap<String, String>> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item.body),
                _ => None,
            })
            .filter_map(|body| match body {
                ItemBody::Notice {
                    code: Some(told),
                    params,
                    ..
                } if told == code => Some(params),
                _ => None,
            })
            .collect()
    }

    /// Wait until `count` turns completed.
    pub async fn settled(&self, count: usize) {
        until(|| self.completed().len() >= count).await;
    }
}

fn context(host: &Arc<FakeHost>, turns: &Arc<TurnController>) -> DriverContext {
    DriverContext {
        events: host.clone(),
        turns: turns.clone(),
        requests: host.clone(),
    }
}

/// Wait until `done`.
pub(crate) async fn until(done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("it never came to that");
}

/// Let the relay's tasks do whatever they still would.
pub(crate) async fn calm() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

/// The accounts, each with a credential no other test uses.
#[derive(Default)]
pub(crate) struct Accounts {
    views: Mutex<HashMap<AgentInstanceId, AccountView>>,
    models: Mutex<HashMap<AgentInstanceId, Vec<ConfigChoice>>>,
    /// When the limits hit reset; [`RESET`] while `None`.
    resets_at: Mutex<Option<DateTime<Utc>>>,
}

impl Accounts {
    fn add(&self, instance: &AgentInstanceId) {
        let binding = format!("limit-relay-test:{}:{instance}", uuid::Uuid::new_v4());
        locked(&self.views).insert(
            instance.clone(),
            AccountView {
                binding: CredentialBinding::from(binding),
                provider: PROVIDER.to_owned(),
                state: AccountState::Ready,
            },
        );
        self.offer(instance, vec![model_choice(Some(MODEL))]);
    }

    /// `instance` offers `models` from now on.
    pub fn offer(&self, instance: &AgentInstanceId, models: Vec<ConfigChoice>) {
        locked(&self.models).insert(instance.clone(), models);
    }

    pub fn change(&self, instance: &AgentInstanceId, change: impl FnOnce(&mut AccountView)) {
        change(
            locked(&self.views)
                .get_mut(instance)
                .expect("an account of this stage"),
        );
    }

    pub fn view(&self, instance: &AgentInstanceId) -> AccountView {
        locked(&self.views)[instance].clone()
    }

    fn hit(&self, instance: &AgentInstanceId) -> LimitHit {
        LimitHit {
            kind: LimitKind::Window,
            scope: LimitScope::Account,
            window_id: Some("five_hour".to_owned()),
            credential_binding: self.view(instance).binding,
            provider: PROVIDER.to_owned(),
        }
    }

    /// The limits hit from now on reset at `at`.
    pub fn resets_at(&self, at: DateTime<Utc>) {
        *locked(&self.resets_at) = Some(at);
    }

    /// The failure of a turn that hit `instance`'s limit.
    pub fn limit(&self, instance: &AgentInstanceId) -> Failure {
        let resets_at = *locked(&self.resets_at);
        Failure {
            reset_at: Some(resets_at.unwrap_or(*RESET)),
            limit: Some(self.hit(instance)),
            ..Failure::new(FailureClass::UsageLimit, format!("{instance} is out"))
        }
    }

    /// `instance` is at its limit already.
    pub fn exhaust(&self, instance: &AgentInstanceId) {
        usage_limits::record_hit(
            &self.view(instance).binding,
            PROVIDER,
            self.hit(instance),
            Some(*RESET),
            None,
            &EventEmitter::Noop,
        );
    }

    pub fn is_exhausted(&self, instance: &AgentInstanceId) -> bool {
        usage_limits::is_exhausted(&self.view(instance).binding, PROVIDER, Some(MODEL))
            .is_exhausted()
    }
}

/// When a fake limit resets, unless told otherwise: too far to wait for.
pub(crate) static RESET: LazyLock<DateTime<Utc>> =
    LazyLock::new(|| Utc::now() + chrono::Duration::days(2));

/// What the runtime answers.
pub(crate) struct Script {
    /// The clock, which stands still.
    pub now: DateTime<Utc>,
    pub model: ModelInUse,
    pub plan: MovePlan,
    pub moving: Moving,
    /// How moves to an account go that go another way.
    pub moving_to: HashMap<AgentInstanceId, Moving>,
    /// The agent's history holds the prompts it got.
    pub recorded: Option<bool>,
    pub output: bool,
    /// What a confirmation finds, by credential.
    pub confirmations: HashMap<CredentialBinding, Exhaustion>,
    /// A confirmation never comes back.
    pub confirmation_hangs: bool,
    /// The credentials confirmed, in order.
    pub confirmed: Vec<CredentialBinding>,
    pub withdrawn_requests: u32,
    pub stopped_tasks: Vec<String>,
}

pub(crate) struct FakeRuntime {
    db: AppDatabase,
    pub accounts: Accounts,
    script: Mutex<Script>,
    lives: Mutex<HashMap<i32, Arc<FakeLive>>>,
    moves: Mutex<Vec<Moved>>,
    /// One permit lets one move go on.
    gate: Semaphore,
    /// While set, whoever looks a connection up waits in here.
    lookups: Mutex<Option<Vec<oneshot::Sender<()>>>>,
    relay: Mutex<Weak<LimitRelay>>,
}

fn connection_id(conversation_id: i32) -> String {
    format!("connection-{conversation_id}")
}

impl FakeRuntime {
    fn live_of(&self, conversation_id: i32) -> Arc<FakeLive> {
        Arc::clone(&locked(&self.lives)[&conversation_id])
    }

    fn relay(&self) -> Arc<LimitRelay> {
        locked(&self.relay).upgrade().expect("the stage holds it")
    }

    /// What the engine and the manager do for a move to `to`.
    async fn run_move(
        &self,
        conversation_id: i32,
        to: &AgentInstanceId,
        opts: MoveOpts,
        method: MoveMethod,
    ) -> Result<MoveOutcome, MoveError> {
        let first_message = opts.first_message.clone();
        locked(&self.moves).push(Moved {
            conversation_id,
            to: to.clone(),
            opts,
            model: self.relay().model_for(conversation_id),
        });
        self.gate.acquire().await.expect("never closed").forget();
        let (moving, withdrawn_requests, stopped_tasks) = {
            let script = locked(&self.script);
            (
                script
                    .moving_to
                    .get(to)
                    .unwrap_or(&script.moving)
                    .clone(),
                script.withdrawn_requests,
                script.stopped_tasks.clone(),
            )
        };
        let live = self.live_of(conversation_id);
        let from = locked(&live.state).instance.clone();
        match moving {
            Moving::Refused(error) => return Err(error),
            Moving::Panics => panic!("the move engine broke"),
            Moving::Works | Moving::FailsToOpen(_) => {}
        }
        live.release().await;
        if let Moving::FailsToOpen(error) = moving {
            live.open(&from);
            return Err(error);
        }
        live.open(to);
        let mut pending = false;
        if method == MoveMethod::FreshWithHandoff {
            pending = first_message.is_none();
            if !pending {
                let outcome = self
                    .relay()
                    .send_handoff(conversation_id, HANDOFF)
                    .await
                    .expect("the relay's message");
                if outcome != DispatchOutcome::Accepted {
                    live.release().await;
                    live.open(&from);
                    return Err(MoveError::Failed {
                        message: format!("not taken: {outcome:?}"),
                    });
                }
            }
        }
        if !pending {
            self.commit(conversation_id, &from, to).await;
        }
        Ok(MoveOutcome {
            method,
            pending,
            withdrawn_requests,
            stopped_tasks,
        })
    }

    async fn commit(&self, conversation_id: i32, from: &AgentInstanceId, to: &AgentInstanceId) {
        let mut row = self.row(conversation_id).await.into_active_model();
        row.agent_instance = Set(Some(to.to_string()));
        row.update(&self.db.conn).await.unwrap();
        self.add_move_row(conversation_id, from, to, MoveStatus::Committed)
            .await;
    }

    pub async fn row(&self, conversation_id: i32) -> conversation::Model {
        conversation::Entity::find_by_id(conversation_id)
            .one(&self.db.conn)
            .await
            .unwrap()
            .unwrap()
    }

    /// A move of the conversation, made now.
    pub async fn add_move_row(
        &self,
        conversation_id: i32,
        from: &AgentInstanceId,
        to: &AgentInstanceId,
        status: MoveStatus,
    ) {
        let rows = conversation_instance_move::Entity::find()
            .all(&self.db.conn)
            .await
            .unwrap();
        let seq = rows
            .iter()
            .filter(|row| row.conversation_id == conversation_id)
            .count();
        conversation_instance_move::ActiveModel {
            conversation_id: Set(conversation_id),
            seq: Set(i32::try_from(seq).unwrap() + 1),
            from_instance: Set(from.to_string()),
            to_instance: Set(to.to_string()),
            method: Set("resume_in_group".to_owned()),
            reason: Set("manual".to_owned()),
            actor: Set("interactive".to_owned()),
            status: Set(status),
            planned_files: Set("[]".to_owned()),
            created_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(&self.db.conn)
        .await
        .unwrap();
    }
}

#[async_trait]
impl RelayRuntime for FakeRuntime {
    fn now(&self) -> DateTime<Utc> {
        locked(&self.script).now
    }

    async fn conversation_on(&self, connection: &str) -> Option<LiveConversation> {
        let held = locked(&self.lookups).as_mut().map(|waiting| {
            let (go, wait) = oneshot::channel();
            waiting.push(go);
            wait
        });
        if let Some(wait) = held {
            let _ = wait.await;
        }
        let conversation_id = locked(&self.lives)
            .keys()
            .copied()
            .find(|id| connection_id(*id) == connection)?;
        self.live(conversation_id).await
    }

    async fn live(&self, conversation_id: i32) -> Option<LiveConversation> {
        let live = locked(&self.lives).get(&conversation_id).cloned()?;
        let (host, fence) = (Arc::clone(&live.host), Arc::clone(&live.fence));
        Some(LiveConversation {
            conversation_id,
            turns: Arc::clone(&live.turns),
            publish: Arc::new(move |event| {
                host.emit(Fence(fence.load(Ordering::SeqCst)), event);
            }),
            unattended: live.unattended,
        })
    }

    async fn model_in_use(&self, _conversation_id: i32) -> ModelInUse {
        locked(&self.script).model.clone()
    }

    async fn account(
        &self,
        instance: &AgentInstanceId,
        _provider: Option<&str>,
    ) -> Result<AccountView, String> {
        Ok(self.accounts.view(instance))
    }

    async fn models(&self, instance: &AgentInstanceId) -> Vec<ConfigChoice> {
        locked(&self.accounts.models)
            .get(instance)
            .cloned()
            .unwrap_or_default()
    }

    async fn attempt_facts(
        &self,
        conversation_id: i32,
        _turn: &TurnRef,
        op_id: &str,
    ) -> AttemptFacts {
        let live = self.live_of(conversation_id);
        let input = locked(&live.state).inputs.get(op_id).cloned();
        let script = locked(&self.script);
        AttemptFacts {
            input,
            recorded: script.recorded,
            output: script.output,
        }
    }

    async fn confirm_limit(
        &self,
        binding: &CredentialBinding,
        _provider: &str,
        _model: Option<&str>,
    ) -> Exhaustion {
        // Everyone confirming at the same moment is under way together.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let (hangs, found) = {
            let mut script = locked(&self.script);
            script.confirmed.push(binding.clone());
            (
                script.confirmation_hangs,
                script.confirmations.get(binding).copied(),
            )
        };
        if hangs {
            std::future::pending::<()>().await;
        }
        found.unwrap_or(Exhaustion::Unknown)
    }

    async fn move_plan(
        &self,
        _conversation_id: i32,
        _to: &AgentInstanceId,
    ) -> Result<MovePlan, MoveError> {
        Ok(locked(&self.script).plan.clone())
    }

    async fn continue_under(
        &self,
        conversation_id: i32,
        to: &AgentInstanceId,
        opts: MoveOpts,
    ) -> Result<MoveOutcome, MoveError> {
        let method = match locked(&self.script).plan {
            MovePlan::FreshWithHandoff { .. } => MoveMethod::FreshWithHandoff,
            _ => MoveMethod::ResumeInGroup,
        };
        self.run_move(conversation_id, to, opts, method).await
    }

    async fn fresh_under_current(
        &self,
        conversation_id: i32,
        opts: MoveOpts,
    ) -> Result<MoveOutcome, MoveError> {
        let on = locked(&self.live_of(conversation_id).state).instance.clone();
        self.run_move(conversation_id, &on, opts, MoveMethod::FreshWithHandoff)
            .await
    }

    async fn first_turn_failed(
        &self,
        conversation_id: i32,
        failure: &Failure,
    ) -> Result<FirstTurnVerdict, MoveError> {
        let last = locked(&self.moves)
            .iter()
            .rfind(|moved| moved.conversation_id == conversation_id)
            .map(|moved| moved.opts.reason);
        Ok(match last {
            Some(reason) if failure.history_incompatible && is_manual(reason) => {
                FirstTurnVerdict::AskUser {
                    why: HandoffReason::HistoryUnreadable,
                }
            }
            _ => FirstTurnVerdict::NotAHistoryFailure,
        })
    }

    async fn prompt(&self, conversation_id: i32, dispatch: Dispatch) -> DispatchOutcome {
        self.live_of(conversation_id)
            .deliver(dispatch, &self.accounts)
            .await
    }
}

/// A relay, its database and its fake connections.
pub(crate) struct Stage {
    pub db: AppDatabase,
    pub relay: Arc<LimitRelay>,
    pub runtime: Arc<FakeRuntime>,
    folder: i32,
}

impl Stage {
    /// Claude's default account and `backups`, in that order, all signed in
    /// with room; switching automatically.
    pub async fn new(backups: &[&str]) -> Self {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/limit-relay").await;
        let accounts = Accounts::default();
        accounts.add(&default_instance());
        for slug in backups {
            agent_instance_service::create(
                &db.conn,
                NewInstance {
                    kind: AgentType::ClaudeCode,
                    slug: (*slug).to_owned(),
                    name: format!("Account {slug}"),
                    color: None,
                    account_mode: AccountMode::SeparateFolder,
                    home_dir: None,
                    share_with: None,
                    env: Default::default(),
                },
            )
            .await
            .unwrap();
            accounts.add(&instance(slug));
        }
        agent_instance_service::set_auto_switch_on_limit(&db.conn, true)
            .await
            .unwrap();
        let runtime = Arc::new(FakeRuntime {
            db: AppDatabase {
                conn: db.conn.clone(),
            },
            accounts,
            script: Mutex::new(Script {
                now: Utc::now(),
                model: ModelInUse {
                    model_id: Some(MODEL.to_owned()),
                    context_window: Some(WINDOW),
                },
                plan: MovePlan::ResumeInGroup,
                moving: Moving::Works,
                moving_to: HashMap::new(),
                recorded: Some(true),
                output: true,
                confirmations: HashMap::new(),
                confirmation_hangs: false,
                confirmed: Vec::new(),
                withdrawn_requests: 0,
                stopped_tasks: Vec::new(),
            }),
            lives: Mutex::new(HashMap::new()),
            moves: Mutex::new(Vec::new()),
            gate: Semaphore::new(1_000),
            lookups: Mutex::new(None),
            relay: Mutex::new(Weak::new()),
        });
        let relay = LimitRelay::new(
            db.conn.clone(),
            EventEmitter::Noop,
            Arc::clone(&runtime) as Arc<dyn RelayRuntime>,
        );
        *locked(&runtime.relay) = Arc::downgrade(&relay);
        Self {
            db,
            relay,
            runtime,
            folder,
        }
    }

    pub fn accounts(&self) -> &Accounts {
        &self.runtime.accounts
    }

    pub fn script(&self, change: impl FnOnce(&mut Script)) {
        change(&mut locked(&self.runtime.script));
    }

    /// The clock moves on by `time`.
    pub fn pass(&self, time: chrono::Duration) {
        self.script(|script| script.now += time);
    }

    /// The limits hit from now on reset in `time`.
    pub fn limits_reset_in(&self, time: chrono::Duration) {
        self.accounts().resets_at(self.runtime.now() + time);
    }

    /// Fresh sessions from now on.
    pub fn moves_start_fresh(&self) {
        self.script(|script| {
            script.plan = MovePlan::FreshWithHandoff {
                why: HandoffReason::Other,
            };
        });
    }

    pub async fn switch_automatically(&self, on: bool) {
        agent_instance_service::set_auto_switch_on_limit(&self.db.conn, on)
            .await
            .unwrap();
    }

    /// Moves wait for [`Self::let_a_move_go`] from now on.
    pub fn hold_moves(&self) {
        self.runtime
            .gate
            .forget_permits(self.runtime.gate.available_permits());
    }

    pub fn let_a_move_go(&self) {
        self.runtime.gate.add_permits(1);
    }

    /// Whoever looks a connection up from now on waits.
    pub fn hold_lookups(&self) {
        *locked(&self.runtime.lookups) = Some(Vec::new());
    }

    pub fn held_lookups(&self) -> usize {
        locked(&self.runtime.lookups).as_ref().map_or(0, Vec::len)
    }

    /// Later lookups don't wait; the ones held still do, until what this
    /// returns is dropped.
    pub fn stop_holding_lookups(&self) -> Vec<oneshot::Sender<()>> {
        locked(&self.runtime.lookups).take().unwrap_or_default()
    }

    pub fn moves(&self) -> Vec<Moved> {
        locked(&self.runtime.moves).clone()
    }

    /// A conversation on the default account, hosted by a connection the
    /// relay is attached to.
    pub async fn open(&self) -> Arc<FakeLive> {
        self.open_as(false).await
    }

    pub async fn open_as(&self, unattended: bool) -> Arc<FakeLive> {
        let id = seed_conversation(&self.db, self.folder, AgentType::ClaudeCode).await;
        self.connect(id, unattended)
    }

    /// A new connection for the conversation, on the default account.
    pub fn connect(&self, conversation_id: i32, unattended: bool) -> Arc<FakeLive> {
        let live = FakeLive::new(conversation_id, unattended);
        locked(&self.runtime.lives).insert(conversation_id, Arc::clone(&live));
        assert!(self
            .relay
            .attach(&connection_id(conversation_id), &live.turns));
        live
    }

    /// The connection of the conversation is gone.
    pub fn disconnect(&self, live: &FakeLive) {
        locked(&self.runtime.lives).remove(&live.conversation_id);
    }

    /// Change the conversation's row.
    pub async fn change_row(
        &self,
        live: &FakeLive,
        change: impl FnOnce(&mut conversation::ActiveModel),
    ) {
        let mut row = self
            .runtime
            .row(live.conversation_id)
            .await
            .into_active_model();
        change(&mut row);
        row.update(&self.db.conn).await.unwrap();
    }

    /// The account the conversation is stored on.
    pub async fn stored_on(&self, live: &FakeLive) -> AgentInstanceId {
        self.runtime
            .row(live.conversation_id)
            .await
            .agent_instance
            .map_or_else(default_instance, |id| id.parse().unwrap())
    }

    /// The user sends `message`, as the shell does it.
    pub async fn send(&self, live: &FakeLive, message: &str) -> TurnRef {
        let op_id = uuid::Uuid::new_v4().to_string();
        let turn = live.turns.begin_prompt(&op_id).expect("idle");
        let dispatch = Dispatch {
            op_id: op_id.clone(),
            turn: turn.clone(),
            input: text(message),
        };
        let outcome = live.deliver(dispatch, &self.runtime.accounts).await;
        live.turns.record_dispatch(&op_id, &turn, outcome);
        turn
    }
}
