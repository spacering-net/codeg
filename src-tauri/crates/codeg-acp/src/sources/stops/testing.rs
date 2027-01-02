//! Stops of fake conversations (tests only): real [`TurnController`]s and a
//! real database under a [`StopRuntime`] that plays the agents, changes sources
//! the way `sources::switch` does, and has a clock the tests set.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI32, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, SubsecRound, Utc};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, Carried, ConversationStop, CredentialBinding, DispatchOutcome,
    Failure, FailureClass, ItemBody, LimitHit, LimitKind, LimitScope, NoticeCode, PickReason,
    SourcePolicy, StopAction, StopAnswered, StopOwner, StopPhase, StopReason, StopRef,
    SwitchOption, SwitchStart, WhenOut,
};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use tempfile::TempDir;
use tokio::sync::broadcast;

use super::continuation::{last_text, plain, text, AttemptFacts};
use super::runtime::{LiveConversation, StopRuntime};
use super::{StopOwners, Stops};
use crate::db::entities::automation::{self, IsolationMode, TriggerKind};
use crate::db::entities::automation_run::{self, AutomationRunStatus};
use crate::db::entities::conversation::{self, ConversationKind};
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::{agent_instance_service, folder_service};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::db::AppDatabase;
use crate::driver::fake::FakeHost;
use crate::driver::turn::{SessionEnd, TurnController};
use crate::driver::{Dispatch, EventSink, Fence, TurnEnd, TurnHandle, TurnHold, TurnRef};
use crate::models::agent::AgentType;
use crate::sources::model_match::ModelInUse;
use crate::sources::picker::ModelsThere;
use crate::sources::switch::{SwitchError, SwitchRequest, Switched};
use crate::sources::{
    testing as sources, CONVERSATION_STOP_CHANGED_EVENT, SOURCES_CHANGED_EVENT,
};
use crate::usage_limits::Exhaustion;
use crate::web::event_bridge::{EventEmitter, WebEvent, WebEventBroadcaster};

pub(super) const KIND: AgentType = AgentType::ClaudeCode;
/// What is known of usage is the process's, by the source's id: these are the
/// ids of these tests alone.
pub(super) const ONE: &str = "stops-one";
pub(super) const TWO: &str = "stops-two";
pub(super) const THREE: &str = "stops-three";
/// The conversations' model, which every source has.
pub(super) const MODEL: &str = "opus";

const FENCE: Fence = Fence(1);

pub(super) fn id(slug: &str) -> AgentInstanceId {
    format!("claude_code@{slug}").parse().expect("a source's id")
}

/// A usage limit of an account nothing else knows of.
pub(super) fn limit(reset: Option<DateTime<Utc>>) -> Failure {
    Failure {
        reset_at: reset,
        limit: Some(LimitHit {
            kind: LimitKind::Window,
            scope: LimitScope::Account,
            window_id: None,
            credential_binding: CredentialBinding::new(format!("stops:{}", uuid::Uuid::new_v4())),
            provider: "anthropic".to_owned(),
        }),
        ..Failure::new(FailureClass::UsageLimit, "You've hit your limit")
    }
}

pub(super) fn down() -> Failure {
    Failure::new(FailureClass::Overloaded, "Overloaded")
}

pub(super) fn in_hours(hours: i64) -> DateTime<Utc> {
    (Utc::now() + chrono::Duration::hours(hours)).trunc_subsecs(0)
}

/// Until `done`, which has to come soon.
pub(super) async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// Long enough for whatever would still happen.
pub(super) async fn calm() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

/// What an agent makes of the next message it gets.
#[derive(Debug, Clone)]
pub(super) enum Play {
    /// It answers, and the turn ends well.
    Done,
    /// It takes the message and says nothing yet.
    Silent,
    /// The turn ends on this before anything was said.
    Fails(Failure),
    WorksThenFails(Failure),
    /// As [`Self::Fails`], and nobody can tell whether the message arrived.
    FailsUnsure(Failure),
    /// The message isn't taken.
    Rejects(Failure),
    /// It waits for the reset by itself.
    Parks(Failure),
}

/// A message an agent got.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Sent {
    pub(super) on: AgentInstanceId,
    pub(super) op_id: String,
    pub(super) text: String,
}

struct Agent {
    on: AgentInstanceId,
    plays: VecDeque<Play>,
    sent: Vec<Sent>,
    facts: HashMap<String, AttemptFacts>,
}

/// A conversation somebody has open.
pub(super) struct FakeLive {
    pub(super) conversation_id: i32,
    connection_id: String,
    pub(super) turns: Arc<TurnController>,
    host: Arc<FakeHost>,
    unattended: bool,
    agent: Mutex<Agent>,
}

impl FakeLive {
    fn new(conversation_id: i32, on: AgentInstanceId, unattended: bool) -> Arc<Self> {
        let host = FakeHost::new(FENCE);
        Arc::new(Self {
            conversation_id,
            connection_id: uuid::Uuid::new_v4().to_string(),
            turns: Arc::new(TurnController::new(host.clone(), FENCE)),
            host,
            unattended,
            agent: Mutex::new(Agent {
                on,
                plays: VecDeque::new(),
                sent: Vec::new(),
                facts: HashMap::new(),
            }),
        })
    }

    fn agent(&self) -> MutexGuard<'_, Agent> {
        self.agent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the agent makes of its next messages, whatever source it is on;
    /// [`Play::Done`] of the ones after.
    pub(super) fn plays(&self, plays: impl IntoIterator<Item = Play>) {
        self.agent().plays.extend(plays);
    }

    /// A switch opened a session on `slug`, and didn't go through yet.
    pub(super) fn runs_on(&self, slug: &str) {
        self.agent().on = id(slug);
    }

    /// Send a message as a new turn.
    pub(super) fn say(&self, message: &str) -> TurnRef {
        self.send(text(message)).expect("no turn is open")
    }

    fn send(&self, input: Vec<PromptInputBlock>) -> Option<TurnRef> {
        let op_id = uuid::Uuid::new_v4().to_string();
        let turn = self.turns.begin_prompt(&op_id)?;
        let outcome = self.answer(Dispatch {
            op_id: op_id.clone(),
            turn: turn.clone(),
            input,
        });
        self.turns.record_dispatch(&op_id, &turn, outcome);
        Some(turn)
    }

    /// The agent gets `dispatch`.
    fn answer(&self, dispatch: Dispatch) -> DispatchOutcome {
        let Dispatch { op_id, turn, input } = dispatch;
        let play = {
            let mut agent = self.agent();
            let play = agent.plays.pop_front().unwrap_or(Play::Done);
            let (recorded, output) = match &play {
                Play::Done | Play::WorksThenFails(_) => (Some(true), true),
                Play::Silent | Play::Fails(_) | Play::Parks(_) => (Some(true), false),
                Play::FailsUnsure(_) | Play::Rejects(_) => (None, false),
            };
            let sent = Sent {
                on: agent.on.clone(),
                op_id: op_id.clone(),
                text: plain(&input),
            };
            agent.sent.push(sent);
            let facts = AttemptFacts {
                input: Some(input),
                recorded,
                unreadable_store: false,
                output,
            };
            agent.facts.insert(op_id, facts);
            play
        };
        match play {
            Play::Silent => {}
            Play::Done => self.ends(turn, None),
            Play::Fails(failure) | Play::WorksThenFails(failure) | Play::FailsUnsure(failure) => {
                self.ends(turn, Some(failure));
            }
            Play::Rejects(failure) => return DispatchOutcome::Rejected { failure },
            Play::Parks(failure) => {
                let hold = TurnHold::UsageLimit { failure };
                self.turns.set_hold(FENCE, &turn, Some(hold));
            }
        }
        DispatchOutcome::Accepted
    }

    fn ends(&self, turn: TurnRef, failure: Option<Failure>) {
        let stop_reason = match failure {
            Some(_) => StopReason::Error,
            None => StopReason::EndTurn,
        };
        self.turns.turn_ended(
            FENCE,
            TurnEnd {
                turn,
                stop_reason,
                failure,
            },
        );
    }

    /// The agent begins to answer the message it got last.
    pub(super) fn speaks(&self) {
        let mut agent = self.agent();
        let op_id = agent.sent.last().expect("a message").op_id.clone();
        agent.facts.get_mut(&op_id).expect("its facts").output = true;
    }

    /// The user presses Stop.
    pub(super) fn stop(&self) {
        if let Some(turn) = self.turns.request_cancel(None) {
            self.turns.settle_cancelled(&turn);
        }
    }

    pub(super) fn sent(&self) -> Vec<Sent> {
        self.agent().sent.clone()
    }

    /// What was sent, by source and text.
    pub(super) fn said(&self) -> Vec<(AgentInstanceId, String)> {
        let sent = self.sent().into_iter();
        sent.map(|sent| (sent.on, sent.text)).collect()
    }

    /// The turns that ended, as everyone hears of them.
    pub(super) fn completed(&self) -> Vec<(u32, StopReason, Option<Failure>)> {
        let events = self.host.log().events.into_iter();
        events
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted {
                    attempt,
                    stop_reason,
                    failure,
                    ..
                } => Some((attempt, stop_reason, failure)),
                _ => None,
            })
            .collect()
    }

    /// The background work a notice says was stopped.
    pub(super) fn told_stopped(&self) -> Vec<String> {
        let events = self.host.log().events.into_iter();
        events
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => match item.body {
                    ItemBody::Notice {
                        code: Some(NoticeCode::BackgroundWorkStopped),
                        params,
                        ..
                    } => params.get("tasks").cloned(),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The end everyone heard of, once there is one: only one.
    pub(super) async fn end(&self) -> (u32, StopReason, Option<Failure>) {
        until("the turn ends", || !self.completed().is_empty()).await;
        calm().await;
        let mut completed = self.completed();
        assert_eq!(completed.len(), 1, "{completed:?}");
        completed.remove(0)
    }

    /// It ends as it would have without anyone looking: once, with `failure`,
    /// and nothing else was sent.
    pub(super) async fn ends_with(&self, failure: &Failure) {
        let (_, stop_reason, ended) = self.end().await;
        assert_eq!(stop_reason, StopReason::Error);
        assert_eq!(ended.as_ref(), Some(failure));
    }
}

/// What the fake runtime was told to do, and what it was asked for.
#[derive(Default)]
pub(super) struct Script {
    lives: HashMap<i32, Arc<FakeLive>>,
    /// What the next switches fail with.
    pub(super) refusals: VecDeque<SwitchError>,
    pub(super) switches: Vec<SwitchRequest>,
    /// How a switch carries a conversation over; the native session by default.
    pub(super) carried: Option<Carried>,
    /// How the same source starts over; by default it can't.
    pub(super) less: Option<Carried>,
    /// A switch never comes back.
    pub(super) hangs: bool,
    /// A switch panics.
    pub(super) breaks: bool,
    /// What runs in the background, by conversation.
    pub(super) tasks: HashMap<i32, Vec<String>>,
    /// What a usage read says, by account; that it can be used by default.
    pub(super) usage: HashMap<CredentialBinding, Exhaustion>,
    pub(super) reads: Vec<CredentialBinding>,
    /// How long a usage read takes, in milliseconds.
    pub(super) read_takes: i64,
    pub(super) interrupted: Vec<i32>,
    /// The messages that went out as turns of their own.
    pub(super) sent: Vec<(i32, AgentInstanceId, String)>,
    /// The messages that took their conversation to another agent, and what was
    /// picked for the next one when the user said so.
    pub(super) sent_away: Vec<(NextSource, Option<NextSource>, String)>,
    /// Why a conversation can't be opened.
    pub(super) cannot_open: Option<String>,
    /// The conversations another process runs.
    pub(super) elsewhere: Vec<i32>,
}

pub(super) struct FakeRuntime {
    db: AppDatabase,
    /// How far the clock is ahead, in milliseconds.
    ahead: AtomicI64,
    script: Mutex<Script>,
    stops: Mutex<Weak<Stops>>,
}

impl FakeRuntime {
    pub(super) fn script(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn live_of(&self, conversation_id: i32) -> Option<Arc<FakeLive>> {
        self.script().lives.get(&conversation_id).cloned()
    }

    fn connected(&self, connection_id: &str) -> Option<Arc<FakeLive>> {
        let script = self.script();
        let mut lives = script.lives.values();
        lives.find(|live| live.connection_id == connection_id).cloned()
    }

    /// Have `live` be the one the conversation is open on.
    fn host(&self, live: &Arc<FakeLive>) {
        let stops = self.stops.lock().unwrap_or_else(PoisonError::into_inner);
        let stops = stops.upgrade().expect("the stops");
        stops.attach(&live.connection_id, &live.turns);
        self.script()
            .lives
            .insert(live.conversation_id, Arc::clone(live));
    }

    async fn store(&self, conversation_id: i32, on: &AgentInstanceId) {
        conversation::Entity::update_many()
            .col_expr(
                conversation::Column::AgentInstance,
                Expr::value(on.to_string()),
            )
            .filter(conversation::Column::Id.eq(conversation_id))
            .exec(&self.db.conn)
            .await
            .expect("stored");
    }

    /// The conversation is on `on` now, in a session that is told `first`.
    async fn go(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
        carried: Carried,
        turn: Option<&TurnRef>,
        first: Option<Vec<PromptInputBlock>>,
    ) -> Result<(), SwitchError> {
        let live = self.live_of(conversation_id);
        if let (Some(live), Some(turn)) = (&live, turn) {
            if !live.turns.is_deferred(turn) {
                return Err(SwitchError::Stale);
            }
        }
        self.store(conversation_id, on).await;
        let Some(live) = live else {
            return Ok(());
        };
        live.agent().on = on.clone();
        if carried == Carried::Native {
            return Ok(());
        }
        if let (Some(turn), Some(input)) = (turn, first) {
            let op_id = uuid::Uuid::new_v4().to_string();
            let next = live
                .turns
                .continue_held(turn, Some(&op_id))
                .ok_or(SwitchError::Stale)?;
            let outcome = live.answer(Dispatch {
                op_id: op_id.clone(),
                turn: next.clone(),
                input,
            });
            live.turns.record_dispatch(&op_id, &next, outcome);
        }
        Ok(())
    }
}

struct FakeModels;

#[async_trait]
impl ModelsThere for FakeModels {
    async fn same_model(&self, _instance: &AgentInstanceId) -> Option<String> {
        Some(MODEL.to_owned())
    }
}

#[async_trait]
impl StopRuntime for FakeRuntime {
    fn now(&self) -> DateTime<Utc> {
        Utc::now() + chrono::Duration::milliseconds(self.ahead.load(Ordering::SeqCst))
    }

    fn runs_on(&self, connection_id: &str) -> Option<AgentInstanceId> {
        let live = self.connected(connection_id)?;
        let on = live.agent().on.clone();
        Some(on)
    }

    async fn conversation_on(&self, connection_id: &str) -> Option<LiveConversation> {
        let live = self.connected(connection_id)?;
        self.live(live.conversation_id).await
    }

    async fn is_here(&self, _conversation_id: i32, _connection_id: &str) -> bool {
        true
    }

    async fn takes_on(&self, conversation_id: i32) -> bool {
        !self.script().elsewhere.contains(&conversation_id)
    }

    async fn live(&self, conversation_id: i32) -> Option<LiveConversation> {
        let live = self.live_of(conversation_id)?;
        let host = Arc::clone(&live.host);
        let on = live.agent().on.clone();
        Some(LiveConversation {
            conversation_id,
            on,
            turns: Arc::clone(&live.turns),
            publish: Arc::new(move |event| {
                host.emit(FENCE, event);
            }),
            unattended: live.unattended,
        })
    }

    async fn model(&self, _conversation_id: i32) -> ModelInUse {
        ModelInUse {
            model_id: Some(MODEL.to_owned()),
            ..ModelInUse::default()
        }
    }

    fn models(&self, _conversation_id: i32) -> Box<dyn ModelsThere> {
        Box::new(FakeModels)
    }

    async fn background_tasks(&self, conversation_id: i32) -> Vec<String> {
        let tasks = self.script().tasks.get(&conversation_id).cloned();
        tasks.unwrap_or_default()
    }

    async fn attempt_facts(
        &self,
        conversation_id: i32,
        _turn: &TurnRef,
        op_id: &str,
    ) -> AttemptFacts {
        self.live_of(conversation_id)
            .and_then(|live| live.agent().facts.get(op_id).cloned())
            .unwrap_or_default()
    }

    async fn worked(&self, conversation_id: i32, _turn: &TurnRef, op_id: &str) -> bool {
        self.live_of(conversation_id)
            .and_then(|live| live.agent().facts.get(op_id).map(|facts| facts.output))
            .unwrap_or_default()
    }

    async fn interrupt(&self, conversation_id: i32) {
        self.script().interrupted.push(conversation_id);
    }

    async fn confirm_limit(
        &self,
        binding: &CredentialBinding,
        _provider: &str,
        _model: Option<&str>,
    ) -> Exhaustion {
        let mut script = self.script();
        self.ahead.fetch_add(script.read_takes, Ordering::SeqCst);
        script.reads.push(binding.clone());
        let read = script.usage.get(binding).copied();
        read.unwrap_or(Exhaustion::Available)
    }

    async fn options(
        &self,
        _conversation_id: i32,
        targets: &[AgentInstanceId],
    ) -> Vec<SwitchOption> {
        targets
            .iter()
            .map(|instance| SwitchOption {
                instance: instance.clone(),
                carried: Some(Carried::Native),
                why: None,
                can_keep_all: false,
                model: None,
                same_model: true,
                blocked: None,
                until: None,
            })
            .collect()
    }

    async fn switch(&self, request: SwitchRequest) -> Result<Switched, SwitchError> {
        let id = request.conversation_id;
        let (hangs, breaks, refusal, carried, tasks) = {
            let mut script = self.script();
            script.switches.push(request.clone());
            let tasks = script.tasks.get(&id).cloned().unwrap_or_default();
            if !tasks.is_empty() && !request.stop_background {
                return Err(SwitchError::Busy { tasks });
            }
            let refusal = script.refusals.pop_front();
            (script.hangs, script.breaks, refusal, script.carried, tasks)
        };
        assert!(!breaks, "the switch breaks");
        if hangs {
            std::future::pending::<()>().await;
        }
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        self.script().tasks.remove(&id);
        let carried = carried.unwrap_or(Carried::Native);
        let turn = request.expected_turn.as_ref();
        self.go(id, &request.to, carried, turn, request.first_message)
            .await?;
        Ok(Switched {
            carried,
            model: request.model,
            stopped_tasks: tasks,
        })
    }

    async fn carry_less(
        &self,
        conversation_id: i32,
        turn: Option<TurnRef>,
        first_message: Option<Vec<PromptInputBlock>>,
        _failure: Option<Failure>,
        stop_background: bool,
    ) -> Result<Option<Switched>, SwitchError> {
        let Some(carried) = self.script().less else {
            return Ok(None);
        };
        let tasks = self.background_tasks(conversation_id).await;
        if !tasks.is_empty() && !stop_background {
            return Err(SwitchError::Busy { tasks });
        }
        self.script().tasks.remove(&conversation_id);
        let live = self.live_of(conversation_id).expect("it is open");
        let on = live.agent().on.clone();
        self.go(conversation_id, &on, carried, turn.as_ref(), first_message)
            .await?;
        Ok(Some(Switched {
            carried,
            model: None,
            stopped_tasks: tasks,
        }))
    }

    async fn prompt(&self, conversation_id: i32, dispatch: Dispatch) -> DispatchOutcome {
        match self.live_of(conversation_id) {
            Some(live) => live.answer(dispatch),
            None => DispatchOutcome::Unknown,
        }
    }

    async fn send(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
        message: Vec<PromptInputBlock>,
    ) -> Result<(), String> {
        if let Some(error) = self.script().cannot_open.clone() {
            return Err(error);
        }
        let live = self.live_of(conversation_id).unwrap_or_else(|| {
            let live = FakeLive::new(conversation_id, on.clone(), false);
            self.host(&live);
            live
        });
        let words = last_text(&message).unwrap_or_default().to_owned();
        self.script().sent.push((conversation_id, on.clone(), words));
        live.send(message)
            .map(drop)
            .ok_or_else(|| "a turn is running".to_owned())
    }

    async fn send_to_agent(
        &self,
        conversation_id: i32,
        to: NextSource,
        picked: Option<NextSource>,
        _stop_background: bool,
        message: Vec<PromptInputBlock>,
    ) -> Result<(), String> {
        if let Some(error) = self.script().cannot_open.clone() {
            return Err(error);
        }
        if let Some(left) = self.live_of(conversation_id) {
            if let Some(open) = left.turns.status().open {
                left.turns.release_deferred(&open.turn);
            }
        }
        let live = FakeLive::new(conversation_id, to.instance.clone(), false);
        self.host(&live);
        let words = last_text(&message).unwrap_or_default().to_owned();
        self.script().sent_away.push((to, picked, words));
        live.send(message)
            .map(drop)
            .ok_or_else(|| "a turn is running".to_owned())
    }
}

/// The automations of a stage: their runs go on in the conversation they had.
pub(super) struct FakeOwners {
    runtime: Arc<FakeRuntime>,
    /// The runs are over.
    pub(super) over: Mutex<bool>,
    pub(super) went_on: Mutex<Vec<(i32, AgentInstanceId, String)>>,
    /// Where the user wrote into their conversations.
    pub(super) written: Mutex<Vec<(i32, String)>>,
    pub(super) gave_up: Mutex<Vec<(i32, String)>>,
}

#[async_trait]
impl StopOwners for FakeOwners {
    fn owns(&self, owner: &StopOwner) -> bool {
        matches!(owner, StopOwner::AutomationRun { .. })
    }

    async fn go_on(
        &self,
        _owner: &StopOwner,
        conversation_id: i32,
        on: &AgentInstanceId,
        message: &str,
    ) -> Result<bool, String> {
        if *self.over.lock().unwrap() {
            return Ok(false);
        }
        let went_on = (conversation_id, on.clone(), message.to_owned());
        self.went_on.lock().unwrap().push(went_on);
        self.runtime.send(conversation_id, on, text(message)).await?;
        Ok(true)
    }

    async fn user_writes(&self, _owner: &StopOwner, conversation_id: i32, connection_id: &str) {
        let written = (conversation_id, connection_id.to_owned());
        self.written.lock().unwrap().push(written);
    }

    async fn gave_up(&self, _owner: &StopOwner, conversation_id: i32, failure: &str) {
        let gave_up = (conversation_id, failure.to_owned());
        self.gave_up.lock().unwrap().push(gave_up);
    }
}

/// A Codeg with sources and conversations.
pub(super) struct Stage {
    pub(super) db: AppDatabase,
    pub(super) runtime: Arc<FakeRuntime>,
    pub(super) stops: Arc<Stops>,
    pub(super) owners: Arc<FakeOwners>,
    pub(super) folder_id: i32,
    emitter: EventEmitter,
    changes: broadcast::Receiver<WebEvent>,
    pub(super) dir: TempDir,
}

impl Stage {
    /// With these sources, in this order, all used automatically.
    pub(super) async fn new(slugs: &[&str]) -> Self {
        let db = fresh_in_memory_db().await;
        for slug in slugs {
            sources::add(&db, KIND, slug).await;
        }
        let folder_id = seed_folder(&db, "/work/stops").await;
        let dir = tempfile::tempdir().expect("a folder");
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let changes = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);
        let runtime = Arc::new(FakeRuntime {
            db: AppDatabase {
                conn: db.conn.clone(),
            },
            ahead: AtomicI64::new(0),
            script: Mutex::default(),
            stops: Mutex::default(),
        });
        let owners = Arc::new(FakeOwners {
            runtime: Arc::clone(&runtime),
            over: Mutex::default(),
            went_on: Mutex::default(),
            written: Mutex::default(),
            gave_up: Mutex::default(),
        });
        let stops = stops_of(&db, &dir, &emitter, &runtime, &owners);
        Self {
            db,
            runtime,
            stops,
            owners,
            folder_id,
            emitter,
            changes,
            dir,
        }
    }

    /// What to do when a source stops working.
    pub(super) async fn when_out(&self, when_out: WhenOut) {
        let policy = SourcePolicy {
            when_out,
            ..SourcePolicy::default()
        };
        agent_instance_service::set_policy(&self.db.conn, KIND, &policy)
            .await
            .expect("the policy");
    }

    pub(super) fn script(&self) -> MutexGuard<'_, Script> {
        self.runtime.script()
    }

    /// A conversation on `slug`, open and watched.
    pub(super) async fn open(&self, slug: &str) -> Arc<FakeLive> {
        self.open_as(slug, false).await
    }

    pub(super) async fn open_as(&self, slug: &str, unattended: bool) -> Arc<FakeLive> {
        // The ids are the process's, as what is told of them is ([`super::asks`]).
        static IDS: AtomicI32 = AtomicI32::new(100_000);
        let id = IDS.fetch_add(1, Ordering::SeqCst);
        let row = seed_conversation(&self.db, self.folder_id, KIND).await;
        conversation::Entity::update_many()
            .col_expr(conversation::Column::Id, Expr::value(id))
            .filter(conversation::Column::Id.eq(row))
            .exec(&self.db.conn)
            .await
            .expect("its id");
        let on = self::id(slug);
        self.runtime.store(id, &on).await;
        let live = FakeLive::new(id, on, unattended);
        self.runtime.host(&live);
        live
    }

    /// Have the conversation be a child of `parent`.
    pub(super) async fn delegate(&self, live: &FakeLive, parent: &FakeLive) {
        self.change(live, |row| {
            row.kind = Set(ConversationKind::Delegate);
            row.parent_id = Set(Some(parent.conversation_id));
        })
        .await;
    }

    /// Have the conversation be a run of an automation that is due next at
    /// `next_at`. Returns the run.
    pub(super) async fn automate(&self, live: &FakeLive, next_at: Option<DateTime<Utc>>) -> i32 {
        let now = Utc::now();
        let automation = automation::ActiveModel {
            name: Set("Every morning".to_owned()),
            enabled: Set(true),
            trigger_kind: Set(TriggerKind::Schedule),
            timezone: Set("UTC".to_owned()),
            next_run_at: Set(next_at),
            agent_type: Set(KIND.as_wire().into_owned()),
            isolation: Set(IsolationMode::SharedInRoot),
            is_remote_branch: Set(false),
            config: Set("{}".to_owned()),
            unseen_failures: Set(0),
            created_at: Set(now),
            updated_at: Set(now),
            ..Default::default()
        };
        let automation = automation.insert(&self.db.conn).await.expect("automation");
        let run = automation_run::ActiveModel {
            automation_id: Set(automation.id),
            status: Set(AutomationRunStatus::Running),
            trigger: Set("schedule".to_owned()),
            conversation_id: Set(Some(live.conversation_id)),
            created_at: Set(now),
            ..Default::default()
        };
        run.insert(&self.db.conn).await.expect("run").id
    }

    pub(super) async fn change(
        &self,
        live: &FakeLive,
        change: impl FnOnce(&mut conversation::ActiveModel),
    ) {
        let mut row = conversation::ActiveModel {
            id: Set(live.conversation_id),
            ..Default::default()
        };
        change(&mut row);
        row.update(&self.db.conn).await.expect("the conversation");
    }

    /// The user picks `slug` for the next message.
    pub(super) async fn pick_next(&self, live: &FakeLive, slug: &str) {
        let next = NextSource::new(id(slug), None);
        let (conn, id) = (&self.db.conn, live.conversation_id);
        conversation_source_service::set_next(conn, id, Some(&next))
            .await
            .expect("picked");
    }

    /// Why the conversation is on the source it is on.
    pub(super) async fn is_there_for(&self, live: &FakeLive, reason: PickReason) {
        let (conn, id) = (&self.db.conn, live.conversation_id);
        conversation_source_service::set_reason(conn, id, Some(&reason))
            .await
            .expect("its reason");
    }

    /// The conversations' folder allows only `slugs`; any, without.
    pub(super) async fn allow(&self, slugs: &[&str]) {
        let allowed: Vec<_> = slugs.iter().map(|slug| id(slug)).collect();
        folder_service::set_source_limits(&self.db.conn, self.folder_id, KIND, &allowed)
            .await
            .expect("the folder's limit");
    }

    /// Whether something is still picked for the next message.
    pub(super) async fn has_next(&self, live: &FakeLive) -> bool {
        let row = conversation_source_service::get(&self.db.conn, live.conversation_id);
        let row = row.await.expect("read");
        row.is_some_and(|row| conversation_source_service::next_of(&row).is_some())
    }

    /// The source the conversation is on.
    pub(super) async fn on(&self, live: &FakeLive) -> AgentInstanceId {
        let row = conversation::Entity::find_by_id(live.conversation_id)
            .one(&self.db.conn)
            .await
            .expect("read")
            .expect("the conversation");
        row.agent_instance.expect("its source").parse().expect("an id")
    }

    /// The conversation's connection ends.
    pub(super) fn close(&self, live: &FakeLive) {
        live.turns.session_ended(SessionEnd::Closed { failure: None });
        self.script().lives.remove(&live.conversation_id);
    }

    /// The connection the conversation is open on now.
    pub(super) fn live(&self, conversation_id: i32) -> Option<Arc<FakeLive>> {
        self.runtime.live_of(conversation_id)
    }

    /// Time passes, asleep or awake.
    pub(super) fn later(&self, by: chrono::Duration) {
        let by = by.num_milliseconds();
        self.runtime.ahead.fetch_add(by, Ordering::SeqCst);
    }

    /// Codeg ends without a word, and starts again.
    pub(super) async fn restart(&mut self) {
        {
            let mut script = self.script();
            script.lives.clear();
            script.hangs = false;
            script.tasks.clear();
        }
        self.stops = stops_of(
            &self.db,
            &self.dir,
            &self.emitter,
            &self.runtime,
            &self.owners,
        );
        self.stops.start().await;
    }

    pub(super) async fn stop_of(&self, conversation_id: i32) -> Option<ConversationStop> {
        self.stops.view(conversation_id).await.expect("read")
    }

    /// The conversation's stop, once it `is` so.
    pub(super) async fn stop_that(
        &self,
        live: &FakeLive,
        is: impl Fn(&ConversationStop) -> bool,
    ) -> ConversationStop {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let stop = self.stop_of(live.conversation_id).await;
            if let Some(stop) = stop.clone().filter(|stop| is(stop)) {
                return stop;
            }
            assert!(Instant::now() < deadline, "timed out: {stop:?}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    pub(super) async fn asks(&self, live: &FakeLive) -> ConversationStop {
        self.stop_that(live, |stop| stop.phase == StopPhase::Asking).await
    }

    pub(super) async fn waits(&self, live: &FakeLive) -> ConversationStop {
        self.stop_that(live, |stop| stop.phase == StopPhase::Waiting).await
    }

    /// The conversation's stop, once a switch waits for its background work.
    pub(super) async fn waits_for_tasks(&self, live: &FakeLive) -> ConversationStop {
        let waits = |stop: &ConversationStop| {
            stop.phase == StopPhase::Taken && !stop.running_tasks.is_empty()
        };
        self.stop_that(live, waits).await
    }

    /// Until the conversation's stop is over.
    pub(super) async fn is_over(&self, live: &FakeLive) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Some(stop) = self.stop_of(live.conversation_id).await {
            assert!(Instant::now() < deadline, "it is still there: {stop:?}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// Answer `stop` alone.
    pub(super) async fn answer(&self, stop: &ConversationStop, action: StopAction) -> StopAnswered {
        let mut answers = self.answer_all(stop, action, false, Vec::new()).await;
        assert_eq!(answers.len(), 1);
        answers.remove(0)
    }

    pub(super) async fn answer_all(
        &self,
        stop: &ConversationStop,
        action: StopAction,
        remember: bool,
        others: Vec<StopRef>,
    ) -> Vec<StopAnswered> {
        let asked = StopRef {
            conversation_id: stop.conversation_id,
            attempt_id: stop.attempt_id.clone(),
        };
        self.stops
            .answer(asked, action, remember, others)
            .await
            .expect("answered")
    }

    /// The conversations whose stops were told to have changed since the last
    /// look.
    pub(super) fn told(&mut self) -> Vec<i64> {
        let mut told = Vec::new();
        while let Ok(event) = self.changes.try_recv() {
            if event.channel == CONVERSATION_STOP_CHANGED_EVENT {
                told.extend(event.payload["conversation_id"].as_i64());
            }
        }
        told
    }

    /// How often open lists of sources were told to read again since the last
    /// look.
    pub(super) fn lists_told(&mut self) -> usize {
        self.kinds_told().len()
    }

    /// Whose lists of sources were told to since then.
    pub(super) fn kinds_told(&mut self) -> Vec<String> {
        let mut told = Vec::new();
        while let Ok(event) = self.changes.try_recv() {
            if event.channel == SOURCES_CHANGED_EVENT {
                told.extend(event.payload["kind"].as_str().map(str::to_owned));
            }
        }
        told
    }
}

fn stops_of(
    db: &AppDatabase,
    dir: &TempDir,
    emitter: &EventEmitter,
    runtime: &Arc<FakeRuntime>,
    owners: &Arc<FakeOwners>,
) -> Arc<Stops> {
    let db = AppDatabase {
        conn: db.conn.clone(),
    };
    let runs = Arc::clone(runtime) as Arc<dyn StopRuntime>;
    let stops = Stops::new(db, dir.path().to_owned(), emitter.clone(), runs);
    stops.add_owners(Arc::clone(owners) as Arc<dyn StopOwners>);
    *runtime.stops.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&stops);
    stops
}

/// Go on with `slug`.
pub(super) fn switch(slug: &str) -> StopAction {
    StopAction::Switch {
        to: id(slug),
        model: None,
        stop_background_work: false,
        keep_all: false,
        start: SwitchStart::default(),
    }
}
