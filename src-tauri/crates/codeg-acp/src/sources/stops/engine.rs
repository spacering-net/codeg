//! The stops of the process: the turns that are held for one, the answers, the
//! waits, and what is known of each conversation while it is acted on.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use codeg_extension::hooks::Origin;
use codeg_protocol::agent::{
    AgentInstanceId, CredentialBinding, Failure, FailureClass, LastRoute, LimitHit, LimitKind,
    LimitScope, OutReason, StopAction, StopAnswered, StopOwner, StopReason, StopRef, SwitchStart,
    WhenOut,
};
use futures::future::{BoxFuture, FutureExt};
use sea_orm::{DatabaseConnection, EntityTrait};
use tokio::runtime::Handle;
use tokio::sync::{oneshot, Notify, OwnedMutexGuard};
use tokio::time::Instant;

use super::acting::{warn, Acting, Answer, Reply, Work};
use super::continuation::{delivery, AttemptFacts};
use super::owner::owner_of;
use super::reason::reason_of;
use super::row::{attempt_id, Memo, Stop};
use super::runtime::{LiveConversation, StopRuntime};
use super::StopOwners;
use crate::acp::account_moves::evidence_provider;
use crate::acp::prompt_admission::PromptSource;
use crate::agents::resolver::LaunchCommand;
use crate::app_error::AppCommandError;
use crate::commands::acp::resolve_launch_for_instance;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::agent_instance_service::{self, InstancePatch};
use crate::db::service::conversation_stop_service::{self as rows, StopState};
use crate::db::AppDatabase;
use crate::driver::turn::{HeldAs, HeldTurns, OpenTurn, TerminalRecord, TurnController};
use crate::driver::TurnRef;
use crate::drivers::startup::report_auth_failure;
use crate::models::agent::AgentType;
use crate::sources::picker::{self, GoOn, GoOnRequest};
use crate::sources::switch::SwitchError;
use crate::sources::{self, out, route};
use crate::usage_limits::{self, Exhaustion};
use crate::web::event_bridge::EventEmitter;

/// It goes on this long after the reset, which the agent's side may see a
/// little later.
const RESET_GRACE: chrono::Duration = chrono::Duration::seconds(30);
/// How often the waits are looked at, at least: a timer stands still while the
/// computer sleeps.
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// The same for the end of a service's pause.
const PAUSE_LOOK: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 30_000 });
/// How soon the next run of an automation comes once it is due, and ends the one
/// that still waits. One that waits longer has no next run.
const NEXT_RUN_COMES: chrono::Duration = chrono::Duration::minutes(2);
/// Conversations go on with one source this far apart.
pub(super) const SPACING: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 5_000 });
/// A connection that drops takes its turn with it a moment later; only what is
/// still open then is worth a stop.
const DROP_SETTLES: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 1_000 });
/// How soon the turn that goes on has to begin, and how often it is looked at.
const BEGINS_WITHIN: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 60_000 });
const WATCH_LOOK: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 500 });

/// One per process ([`super::install`]).
pub struct Stops {
    pub(super) db: AppDatabase,
    pub(super) data_dir: PathBuf,
    emitter: EventEmitter,
    pub(super) runtime: Arc<dyn StopRuntime>,
    owners: Mutex<Vec<Arc<dyn StopOwners>>>,
    conversations: Mutex<HashMap<i32, Current>>,
    /// When the last conversation went on with a source ([`SPACING`]). Not by the
    /// wall clock, which may be set back.
    went_on: Mutex<HashMap<AgentInstanceId, Instant>>,
    /// A wait was added.
    pub(super) waits: Notify,
}

/// What is at work on a conversation's stop.
#[derive(Default)]
struct Current {
    /// Held while one acts on it: one at a time.
    gate: Arc<tokio::sync::Mutex<()>>,
    work: Option<Arc<Work>>,
}

/// Alone with a conversation's stop, until dropped.
pub(super) struct Alone {
    stops: Arc<Stops>,
    conversation_id: i32,
    pub(super) work: Arc<Work>,
    _gate: OwnedMutexGuard<()>,
}

impl Drop for Alone {
    fn drop(&mut self) {
        self.stops.current(self.conversation_id, |current| current.work = None);
    }
}

/// A stop that gives way to a message of the user's ([`super::give_way`]).
/// Nobody else acts on it until this is dropped; dropped before the message went,
/// it is stopped as before.
pub(crate) struct GivesWay {
    alone: Alone,
    row: rows::Model,
}

impl GivesWay {
    /// The message goes out on `connection_id` next: the run or the task that
    /// waits goes on with it. Not with a message of its own (`source`), which it
    /// knows of.
    pub(crate) async fn goes_out_on(&self, connection_id: &str, source: &PromptSource) {
        let its_own = matches!(source.origin(), Some(Origin::Task | Origin::Automation));
        if its_own || self.row.state == StopState::Taken {
            return;
        }
        let Some(owner) = rows::owner_of(&self.row) else {
            return;
        };
        if let Some(owners) = self.alone.stops.owners_of(&owner) {
            owners.user_writes(&owner, self.row.conversation_id, connection_id).await;
        }
    }

    /// The message is with the agent: the stop is over. On a task of its own:
    /// whoever sent it may be gone.
    pub(crate) fn went(self) {
        tokio::spawn(async move {
            let Self { alone, row } = self;
            let (stops, id) = (&alone.stops, row.conversation_id);
            stops.clear(id, Some(&row.attempt_id)).await;
            if let Some(instance) = asked_on(&row) {
                stops.announce_others(id, &instance).await;
            }
        });
    }
}

/// What is to be done with a stop whose row was taken.
enum Task {
    Answer(Answer, oneshot::Sender<Reply>),
    /// The time it waited for has come.
    Resume,
    /// What went on with it got nowhere.
    AskAgain(Option<String>),
    GiveUp,
}

/// What a pick in the menu does to the conversation's stop.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MenuPick {
    /// Nothing: there is none, it stopped on that very source, or it goes on
    /// already.
    NoStop,
    /// It goes on with the pick, at the latest once its background work is
    /// done.
    GoesOn,
    /// It couldn't, for this reason, and is stopped as before.
    Failed(String),
}

/// Why a held turn is no stop.
enum Leave {
    /// Someone else has it, or it is over.
    Alone,
    /// It ends with its failure.
    End,
}

impl Stops {
    pub(crate) fn new(
        db: AppDatabase,
        data_dir: PathBuf,
        emitter: EventEmitter,
        runtime: Arc<dyn StopRuntime>,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            data_dir,
            emitter,
            runtime,
            owners: Mutex::default(),
            conversations: Mutex::default(),
            went_on: Mutex::default(),
            waits: Notify::new(),
        })
    }

    pub(super) fn add_owners(&self, owners: Arc<dyn StopOwners>) {
        self.owners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(owners);
    }

    pub(crate) fn attach(self: &Arc<Self>, connection_id: &str, turns: &Arc<TurnController>) {
        turns.set_held_turns(Arc::new(ConnectionStops {
            stops: Arc::clone(self),
            connection: Arc::new(Connection {
                id: connection_id.to_owned(),
                conversation: OnceLock::new(),
            }),
            turns: Arc::downgrade(turns),
            tasks: Handle::current(),
        }));
    }

    // ── A turn is held ──────────────────────────────────────────────────

    /// `on`: the source it stopped on.
    async fn on_held(
        self: &Arc<Self>,
        connection: &Connection,
        on: Option<AgentInstanceId>,
        turns: &Arc<TurnController>,
        turn: &TurnRef,
        failure: Failure,
        how: HeldAs,
    ) {
        let live = self.runtime.conversation_on(&connection.id).await;
        let (Some(live), Some(on)) = (live, on) else {
            // Not a conversation's.
            turns.release_deferred(turn);
            return;
        };
        let id = live.conversation_id;
        // Everyone else is to know at once.
        usage_limits::record_failure(&failure, Some(id), &self.emitter);
        if !self.runtime.is_here(id, &connection.id).await {
            // Whoever sent the message hears of it, and has it again.
            turns.release_deferred(turn);
            return;
        }
        let _ = connection.conversation.set(id);
        let alone = self.enter(id).await;
        let went_on = match self.look_at(&live, on, turns, turn, failure, how).await {
            Ok((stop, row)) => {
                let attempt = stop.attempt_id.clone();
                let mut acting = Acting::on_new(self, stop, &row, turns, &alone.work);
                acting.decide().await.then_some(attempt)
            }
            Err(Leave::End) => {
                turns.release_deferred(turn);
                None
            }
            Err(Leave::Alone) => None,
        };
        drop(alone);
        if let Some(attempt) = went_on {
            self.watch(id, &attempt).await;
        }
    }

    /// The stop of `instance` that `turn`, held on `failure`, begins.
    async fn look_at(
        &self,
        live: &LiveConversation,
        instance: AgentInstanceId,
        turns: &TurnController,
        turn: &TurnRef,
        mut failure: Failure,
        how: HeldAs,
    ) -> Result<(Stop, conversation::Model), Leave> {
        let id = live.conversation_id;
        if how == HeldAs::Parked {
            // The agent waits by itself, in a process that has to live as long
            // as the limit: from here on Codeg does.
            if !turns.take_parked(turn) {
                return Err(Leave::Alone);
            }
            self.runtime.interrupt(id).await;
        }
        let open = || new_held(turns, turn).ok_or(Leave::Alone);
        open()?;
        if failure.class == FailureClass::Transport {
            tokio::time::sleep(DROP_SETTLES).await;
            open()?;
        }
        let row = match self.conversation(id).await {
            Ok(Some(row)) => row,
            Ok(None) => return Err(Leave::End),
            Err(error) => {
                warn(id, &error);
                return Err(Leave::End);
            }
        };
        let on_key = route::route_of(&self.db, &self.data_dir, &instance)
            .await
            .is_some_and(|route| route.credential.is_some());
        let reason = match reason_of(&failure, on_key) {
            Some(reason) => reason,
            None => {
                // Throttling that is no limit is over by the time anyone looks.
                failure = self.confirmed(id, &instance, failure).await.ok_or(Leave::End)?;
                usage_limits::record_failure(&failure, Some(id), &self.emitter);
                turns.reclassify_deferred(turn, failure.clone());
                OutReason::UsageLimit
            }
        };
        if reason == OutReason::UsageLimit && failure.reset_at.is_none() {
            self.learn_reset(id, &mut failure).await;
            turns.reclassify_deferred(turn, failure.clone());
        }
        self.keep(id, &instance, reason).await;

        let dispatch = open()?.dispatch;
        let facts = match &dispatch {
            Some(dispatch) => self.runtime.attempt_facts(id, turn, &dispatch.op_id).await,
            None => AttemptFacts::default(),
        };
        let worked = facts.output;
        let delivery = delivery(dispatch.as_ref(), facts);
        // One that got nowhere belongs to the stop it went on from.
        let earlier = match rows::get(self.conn(), id).await {
            Ok(row) => row.as_ref().and_then(Stop::of).filter(|_| !worked),
            Err(error) => {
                warn(id, &error);
                None
            }
        };
        let earlier = earlier.map(|stop| stop.memo).unwrap_or_default();
        let mut tried = earlier.tried;
        if !tried.contains(&instance) {
            tried.push(instance.clone());
        }
        let owner = owner_of(self.conn(), &row).await.unwrap_or_else(|error| {
            warn(id, &error);
            None
        });
        let now = self.runtime.now();
        let until = failure
            .reset_at
            .filter(|reset| reason == OutReason::UsageLimit && *reset > now);
        open()?;
        let stop = Stop {
            conversation_id: id,
            attempt_id: attempt_id(turn),
            instance,
            reason,
            until,
            failure: Some(failure),
            input: delivery.input,
            owner,
            unattended: live.unattended,
            memo: Memo {
                evidence: Some(delivery.evidence),
                op_id: dispatch.map(|dispatch| dispatch.op_id),
                tried,
                waits: earlier.waits,
                unreadable: how == HeldAs::HistoryRefused,
                ..Memo::default()
            },
        };
        Ok((stop, row))
    }

    /// Throttling that one usage read proves to be a usage limit, as that.
    async fn confirmed(
        &self,
        id: i32,
        instance: &AgentInstanceId,
        mut failure: Failure,
    ) -> Option<Failure> {
        let (binding, provider) = match &failure.limit {
            Some(hit) => (hit.credential_binding.clone(), hit.provider.clone()),
            None => self.account(instance).await?,
        };
        let model = self.runtime.model(id).await.model_id;
        let read = self
            .runtime
            .confirm_limit(&binding, &provider, model.as_deref())
            .await;
        let Exhaustion::Exhausted { until } = read else {
            return None;
        };
        let whole_account = usage_limits::is_exhausted(&binding, &provider, None).is_exhausted();
        failure.class = FailureClass::UsageLimit;
        failure.retryable = false;
        failure.reset_at = failure.reset_at.or(until);
        failure.limit = Some(LimitHit {
            kind: LimitKind::Window,
            scope: match model.filter(|_| !whole_account) {
                Some(model_id) => LimitScope::Model { model_id },
                None => LimitScope::Account,
            },
            window_id: None,
            credential_binding: binding,
            provider,
        });
        Some(failure)
    }

    /// Put the reset on `failure` when the agent didn't name one (Codex's
    /// errors have none): from what is known of the account, or else from one
    /// usage read.
    async fn learn_reset(&self, id: i32, failure: &mut Failure) {
        let Some(hit) = failure.limit.clone() else {
            return;
        };
        let (binding, provider) = (&hit.credential_binding, hit.provider.as_str());
        let model = self.runtime.model(id).await.model_id;
        let mut known = usage_limits::is_exhausted(binding, provider, model.as_deref());
        if !matches!(known, Exhaustion::Exhausted { until: Some(_) }) {
            known = self
                .runtime
                .confirm_limit(binding, provider, model.as_deref())
                .await;
        }
        if let Exhaustion::Exhausted { until: Some(reset) } = known {
            failure.reset_at = Some(reset);
            usage_limits::record_failure(failure, Some(id), &self.emitter);
        }
    }

    // ── What is known of a source ───────────────────────────────────────

    /// `instance` failed for `reason`: until that is over nobody else tries it.
    async fn keep(&self, id: i32, instance: &AgentInstanceId, reason: OutReason) {
        match reason {
            OutReason::SignedOut | OutReason::KeyRefused => report_auth_failure(instance),
            OutReason::ServiceDown | OutReason::NoBalance => {
                let route = route::route_of(&self.db, &self.data_dir, instance).await;
                out::mark(instance, route.as_ref(), reason);
                self.announce_out(instance, route.as_ref()).await;
                if reason == OutReason::ServiceDown && out::wait_out(instance, route.as_ref()) {
                    self.announce_end(instance.clone(), route);
                }
                tracing::info!(target: "codeg_lib::sources::stops::engine",
                    conversation_id = id, %instance, ?reason, "a source is passed over");
            }
            _ => {}
        }
    }

    async fn announce_out(&self, instance: &AgentInstanceId, route: Option<&LastRoute>) {
        out::announce(&self.db, &self.data_dir, &self.emitter, instance, route).await;
    }

    /// Tell the lists once the service of `instance` isn't passed over any
    /// more, because the time is up. That it works before is told by itself.
    fn announce_end(&self, instance: AgentInstanceId, route: Option<LastRoute>) {
        let db = AppDatabase {
            conn: self.db.conn.clone(),
        };
        let (data_dir, emitter) = (self.data_dir.clone(), self.emitter.clone());
        tokio::spawn(async move {
            let route = route.as_ref();
            loop {
                match out::pause(&instance, route) {
                    out::Pause::Lasts(left) => tokio::time::sleep(left.min(PAUSE_LOOK)).await,
                    out::Pause::Over => break,
                    out::Pause::Cleared => return,
                }
            }
            out::announce(&db, &data_dir, &emitter, &instance, route).await;
        });
    }

    /// `to` answered the first message there with `failure`.
    pub(super) async fn failed_on(&self, id: i32, to: &AgentInstanceId, failure: &Failure) {
        usage_limits::record_failure(failure, Some(id), &self.emitter);
        let route = route::route_of(&self.db, &self.data_dir, to).await;
        let on_key = route.is_some_and(|route| route.credential.is_some());
        if let Some(reason) = reason_of(failure, on_key) {
            self.keep(id, to, reason).await;
        }
    }

    /// `instance` can be used, by a turn that went through or by the user's
    /// word.
    pub(super) async fn works_again(&self, instance: &AgentInstanceId) {
        crate::readiness::works_again(instance);
        if out::any() {
            let route = route::route_of(&self.db, &self.data_dir, instance).await;
            if out::clear(instance, route.as_ref()) {
                self.announce_out(instance, route.as_ref()).await;
            }
        }
    }

    /// Whose usage `instance` counts against, and with whom.
    pub(super) async fn account(
        &self,
        instance: &AgentInstanceId,
    ) -> Option<(CredentialBinding, String)> {
        let command = LaunchCommand::default();
        let launch =
            resolve_launch_for_instance(&self.db, instance, command, None, &self.data_dir, true)
                .await
                .ok()?;
        let provider = evidence_provider(&launch, None, None);
        Some((launch.credential_binding, provider))
    }

    pub(super) async fn when_out(&self, kind: AgentType) -> WhenOut {
        match agent_instance_service::policy_of(self.conn(), kind).await {
            Ok(policy) => policy.when_out,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::sources::stops::engine",
                    %kind, %error, "the policy couldn't be read; asking");
                WhenOut::Ask
            }
        }
    }

    pub(super) async fn go_on_from(
        &self,
        stop: &Stop,
        folder_id: i32,
        tried: &[AgentInstanceId],
    ) -> Result<GoOn, AppCommandError> {
        let id = stop.conversation_id;
        let model = self.runtime.model(id).await.model_id;
        let models = self.runtime.models(id);
        let request = GoOnRequest {
            from: &stop.instance,
            because: stop.reason,
            tried,
            folder_id: Some(folder_id),
            model: model.as_deref(),
            models: models.as_ref(),
            unattended: stop.unattended,
        };
        picker::go_on_from(&self.db, &self.data_dir, request).await
    }

    /// Wait until the next conversation may go on with `instance`.
    pub(crate) async fn take_turn_on(&self, instance: &AgentInstanceId) {
        tokio::time::sleep_until(self.slot(instance)).await;
    }

    pub(super) fn slot(&self, instance: &AgentInstanceId) -> Instant {
        let now = Instant::now();
        let mut went_on = self.went_on.lock().unwrap_or_else(PoisonError::into_inner);
        went_on.retain(|_, last| *last + SPACING > now);
        let slot = went_on.get(instance).map_or(now, |last| *last + SPACING);
        went_on.insert(instance.clone(), slot);
        slot
    }

    // ── Acting on one ───────────────────────────────────────────────────

    /// Wait to be the only one who acts on the conversation's stop.
    async fn enter(self: &Arc<Self>, conversation_id: i32) -> Alone {
        let gate = self.current(conversation_id, |current| Arc::clone(&current.gate));
        self.alone(conversation_id, gate.lock_owned().await)
    }

    fn alone(self: &Arc<Self>, conversation_id: i32, gate: OwnedMutexGuard<()>) -> Alone {
        let work = Arc::new(Work::default());
        self.current(conversation_id, |current| current.work = Some(Arc::clone(&work)));
        Alone {
            stops: Arc::clone(self),
            conversation_id,
            work,
            _gate: gate,
        }
    }

    /// Do `task` with `stop`, whose row was taken, and see that the
    /// conversation goes on. Should that break off, the row is put back: one
    /// that stays taken is nobody's. Boxed: watching it may lead here again.
    fn act(self: &Arc<Self>, stop: Stop, task: Task) -> BoxFuture<'static, ()> {
        let stops = Arc::clone(self);
        async move {
            let id = stop.conversation_id;
            let attempt = stop.attempt_id.clone();
            let waited = match &task {
                Task::Answer(answer, _) => answer.waited,
                Task::Resume => true,
                Task::AskAgain(_) | Task::GiveUp => false,
            };
            let back = match stop.unattended || waited {
                true => StopState::Waiting,
                false => StopState::Asking,
            };
            let done = tokio::spawn(Arc::clone(&stops).carry_out(stop, task)).await;
            let error = match done {
                Ok(Ok(())) => return,
                Ok(Err(error)) => error.to_string(),
                Err(error) => error.to_string(),
            };
            warn(id, &error);
            let taken = StopState::Taken;
            match rows::change(stops.conn(), id, &attempt, taken, back, None).await {
                Ok(true) => stops.announce(id),
                Ok(false) => {}
                Err(error) => warn(id, &error),
            }
        }
        .boxed()
    }

    async fn carry_out(self: Arc<Self>, stop: Stop, task: Task) -> Result<(), DbError> {
        let id = stop.conversation_id;
        let attempt = stop.attempt_id.clone();
        let alone = self.enter(id).await;
        let Some(row) = self.conversation(id).await? else {
            self.clear(id, Some(&attempt)).await;
            return Ok(());
        };
        let mut acting = Acting::on_taken(&self, stop, &row, &alone.work).await;
        let goes_on = match task {
            Task::Answer(answer, reply) => acting.answer(answer, reply).await,
            Task::Resume => acting.resume().await,
            Task::AskAgain(error) => acting.ask_again(error).await,
            Task::GiveUp => acting.give_up().await,
        };
        drop(acting);
        drop(alone);
        if goes_on {
            self.watch(id, &attempt).await;
        }
        Ok(())
    }

    /// Until the turn that goes on gives output its stop stays: should it be
    /// cut off, there is something left to answer.
    async fn watch(self: &Arc<Self>, id: i32, attempt: &str) {
        let begins_by = Instant::now() + BEGINS_WITHIN;
        let mut began = false;
        loop {
            tokio::time::sleep(WATCH_LOOK).await;
            // Someone else's by now, or over.
            let Some(stop) = self.taken(id, attempt).await else {
                return;
            };
            let live = self.runtime.live(id).await;
            let open = live.and_then(|live| live.turns.status().open);
            match open {
                // It stopped again, which is looked at.
                Some(open) if open.deferred.is_some() => return,
                Some(open) => {
                    began = true;
                    let Some(dispatch) = &open.dispatch else {
                        continue;
                    };
                    if self.runtime.worked(id, &open.turn, &dispatch.op_id).await {
                        self.clear(id, Some(attempt)).await;
                        return;
                    }
                }
                // What it ended with is looked at ([`Self::on_settled`]).
                None if began => return,
                None if Instant::now() < begins_by => {}
                None => {
                    let error = "the conversation didn't go on".to_owned();
                    return self.act(stop, Task::AskAgain(Some(error))).await;
                }
            }
        }
    }

    /// The stop `attempt` of the conversation, while it is acted on.
    async fn taken(&self, id: i32, attempt: &str) -> Option<Stop> {
        let row = rows::get(self.conn(), id)
            .await
            .inspect_err(|error| warn(id, error))
            .ok()??;
        (row.state == StopState::Taken && row.attempt_id == attempt)
            .then(|| Stop::of(&row))
            .flatten()
    }

    // ── A turn settled ──────────────────────────────────────────────────

    /// `on`: the source its turn ended on.
    async fn on_settled(
        self: &Arc<Self>,
        connection: &Connection,
        on: Option<AgentInstanceId>,
        record: TerminalRecord,
    ) {
        let live = self.runtime.conversation_on(&connection.id).await;
        let known = connection.conversation.get().copied();
        let Some(id) = live.map(|live| live.conversation_id).or(known) else {
            return;
        };
        let outcome = &record.outcome;
        let succeeded = outcome.stop_reason == StopReason::EndTurn && outcome.failure.is_none();
        if let Some(on) = on.filter(|_| succeeded) {
            self.works_again(&on).await;
        }
        if record.cancel_requested {
            // Stopped while it was held, or before it gave anything.
            self.over(id).await;
            return;
        }
        let alone = self.enter(id).await;
        let row = match rows::get(self.conn(), id).await {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(error) => return warn(id, &error),
        };
        // One that rests outlives its turn, which its connection took along.
        if row.state != StopState::Taken {
            return;
        }
        if let Some(live) = self.runtime.live(id).await {
            let status = live.turns.status();
            let later = status.last_terminal.is_some_and(|last| last.turn != record.turn);
            if status.open.is_some() || later {
                return;
            }
        }
        let cut_off = !succeeded
            && match &record.outcome.failure {
                // The one it went on from: it had none of its own.
                Some(failure) => Stop::of(&row).is_some_and(|stop| {
                    stop.failure.as_ref().is_some_and(|before| before.class == failure.class)
                }),
                None => record.outcome.stop_reason == StopReason::Cancelled,
            };
        drop(alone);
        match Stop::of(&row).filter(|_| cut_off) {
            Some(stop) => {
                let error = "the connection closed before the agent answered".to_owned();
                self.act(stop, Task::AskAgain(Some(error))).await;
            }
            None => {
                self.clear(id, Some(&row.attempt_id)).await;
            }
        }
    }

    // ── The user moves on ───────────────────────────────────────────────

    pub(super) async fn moved_on(&self, id: i32) {
        self.over(id).await;
    }

    pub(super) async fn give_way(self: &Arc<Self>, id: i32) -> Option<GivesWay> {
        let gate = self.current(id, |current| Arc::clone(&current.gate));
        let Ok(gate) = gate.try_lock_owned() else {
            // Whoever acts on it stops, and leaves nothing to come back to.
            self.over(id).await;
            return None;
        };
        let alone = self.alone(id, gate);
        self.end_held(id).await;
        let row = rows::get(self.conn(), id).await.unwrap_or_else(|error| {
            warn(id, &error);
            None
        });
        row.map(|row| GivesWay { alone, row })
    }

    /// Whatever stopped the conversation no longer matters. A turn held open
    /// for it ends with its failure.
    async fn over(&self, id: i32) {
        let work = self.current_work(id);
        if let Some(work) = work {
            work.end();
        }
        let row = rows::get(self.conn(), id).await.unwrap_or_else(|error| {
            warn(id, &error);
            None
        });
        // Before the turn ends: whoever hears that asks whether it still waits.
        self.clear(id, None).await;
        self.end_held(id).await;
        if let Some(instance) = row.as_ref().and_then(asked_on) {
            self.announce_others(id, &instance).await;
        }
    }

    /// A turn held open for the conversation's stop ends with its failure.
    async fn end_held(&self, id: i32) {
        let Some(live) = self.runtime.live(id).await else {
            return;
        };
        let open = live.turns.status().open;
        if let Some(open) = open.filter(|open| open.deferred.is_some()) {
            live.turns.release_deferred(&open.turn);
        }
    }

    // ── Answers ─────────────────────────────────────────────────────────

    /// On its own: whoever asked may be gone before it is done, and what was
    /// taken by then goes on all the same.
    pub(super) async fn answer(
        self: &Arc<Self>,
        asked: StopRef,
        action: StopAction,
        remember: bool,
        others: Vec<StopRef>,
    ) -> Result<Vec<StopAnswered>, AppCommandError> {
        let stops = Arc::clone(self);
        tokio::spawn(async move { stops.take_and_go(asked, action, remember, others).await })
            .await
            .unwrap_or_else(|error| Err(AppCommandError::task_execution_failed(error.to_string())))
    }

    /// The user picked `to` in the menu: while the conversation is stopped that
    /// is the card's Switch.
    pub(super) async fn picked(
        self: &Arc<Self>,
        id: i32,
        to: &AgentInstanceId,
        model: Option<String>,
        stop_background_work: bool,
        keep_all: bool,
    ) -> Result<MenuPick, AppCommandError> {
        let row = rows::get(self.conn(), id).await?;
        let Some(row) = row.filter(|row| Stop::of(row).is_some_and(|stop| stop.instance != *to))
        else {
            return Ok(MenuPick::NoStop);
        };
        let asked = StopRef {
            conversation_id: id,
            attempt_id: row.attempt_id,
        };
        let action = StopAction::Switch {
            to: to.clone(),
            model,
            stop_background_work,
            keep_all,
            start: SwitchStart::default(),
        };
        let answered = self.answer(asked, action, false, Vec::new()).await?;
        Ok(match answered.into_iter().next() {
            Some(StopAnswered { done: true, .. }) => MenuPick::GoesOn,
            Some(StopAnswered {
                error: Some(error), ..
            }) => MenuPick::Failed(error),
            _ if row.state == StopState::Taken => MenuPick::NoStop,
            _ => MenuPick::Failed(SwitchError::Stale.to_string()),
        })
    }

    async fn take_and_go(
        self: &Arc<Self>,
        asked: StopRef,
        action: StopAction,
        remember: bool,
        others: Vec<StopRef>,
    ) -> Result<Vec<StopAnswered>, AppCommandError> {
        let id = asked.conversation_id;
        let row = rows::get(self.conn(), id).await?;
        let row = row.filter(|row| row.attempt_id == asked.attempt_id);
        let stop = row.as_ref().and_then(Stop::of);
        let no = |conversation_id, error: Option<String>| StopAnswered {
            conversation_id,
            done: false,
            error,
        };
        let nobody = |error| {
            let rest = others.iter().map(|other| no(other.conversation_id, None));
            Ok(std::iter::once(no(id, error)).chain(rest).collect())
        };
        let (Some(row), Some(mut stop)) = (row, stop) else {
            return nobody(None);
        };
        stop.said(&action);
        if action == StopAction::Wait && !stop.can_wait(self.runtime.now()) {
            let error = "it isn't known when the connection can be used again";
            return nobody(Some(error.to_owned()));
        }
        let instance = stop.instance.clone();
        let first = if row.state == StopState::Taken {
            // What it was answered with first may wait for background work.
            let work = self.current_work(id);
            if !work.is_some_and(|work| work.replace(action.clone(), remember)) {
                return nobody(None);
            }
            Reply {
                done: true,
                error: None,
            }
        } else {
            if !rows::take(self.conn(), &row).await? {
                return nobody(None);
            }
            let answer = Answer {
                action: action.clone(),
                remember,
                waited: row.state == StopState::Waiting,
            };
            self.do_answer(stop, answer).await
        };
        let mut answers = vec![StopAnswered {
            conversation_id: id,
            done: first.done,
            error: first.error,
        }];
        // All at once, so nobody else answers one of them meanwhile.
        let mut next = Vec::new();
        for other in others {
            let taken = self.take_too(&other, &action).await.unwrap_or_else(|error| {
                warn(other.conversation_id, &error);
                None
            });
            answers.push(StopAnswered {
                conversation_id: other.conversation_id,
                done: taken.is_some(),
                error: None,
            });
            next.extend(taken);
        }
        self.announce_others(id, &instance).await;
        if !next.is_empty() {
            let stops = Arc::clone(self);
            tokio::spawn(async move {
                for (stop, action) in next {
                    let on = match &action {
                        StopAction::Switch { to, .. } => to.clone(),
                        _ => stop.instance.clone(),
                    };
                    stops.take_turn_on(&on).await;
                    let answer = Answer {
                        action,
                        remember: false,
                        waited: false,
                    };
                    stops.do_answer(stop, answer).await;
                }
            });
        }
        Ok(answers)
    }

    /// Carry an answer out. Returns once it did, or has begun to wait for
    /// background work.
    async fn do_answer(self: &Arc<Self>, stop: Stop, answer: Answer) -> Reply {
        let (reply, answered) = oneshot::channel();
        tokio::spawn(self.act(stop, Task::Answer(answer, reply)));
        answered.await.unwrap_or_default()
    }

    /// Take another conversation that is to go on the same way, if it still can:
    /// it may have changed since the card listed it.
    async fn take_too(
        &self,
        other: &StopRef,
        action: &StopAction,
    ) -> Result<Option<(Stop, StopAction)>, AppCommandError> {
        let row = rows::get(self.conn(), other.conversation_id).await?;
        let row = row.filter(|row| {
            row.attempt_id == other.attempt_id && row.state == StopState::Asking
        });
        let Some((row, mut stop)) = row.and_then(|row| Stop::of(&row).map(|stop| (row, stop)))
        else {
            return Ok(None);
        };
        stop.memo.waits = 0;
        let action = match action {
            // Its own model there, and its own background work. Each goes along
            // whole where it can.
            StopAction::Switch { to, keep_all, .. } => StopAction::Switch {
                to: to.clone(),
                model: None,
                stop_background_work: false,
                keep_all: *keep_all,
                start: SwitchStart::default(),
            },
            action => action.clone(),
        };
        let can = match &action {
            StopAction::Cancel => true,
            StopAction::Wait => stop.can_wait(self.runtime.now()),
            StopAction::Retry => stop.is_certain(),
            StopAction::Switch { to, .. } => self.goes_along(&stop).await?.contains(to),
        };
        if !can || !rows::take(self.conn(), &row).await? {
            return Ok(None);
        }
        Ok(Some((stop, action)))
    }

    /// "Do this from now on".
    pub(super) async fn remember(
        &self,
        kind: AgentType,
        action: &StopAction,
    ) -> Result<(), DbError> {
        let mut policy = agent_instance_service::policy_of(self.conn(), kind).await?;
        match action {
            StopAction::Switch { to, .. } => {
                let used = InstancePatch {
                    auto_use: Some(true),
                    ..InstancePatch::default()
                };
                agent_instance_service::update(self.conn(), to, used).await?;
                if !policy.when_out.switches() {
                    policy.when_out = WhenOut::SwitchInOrder;
                }
            }
            StopAction::Wait => policy.when_out = WhenOut::WaitForReset,
            StopAction::Retry | StopAction::Cancel => return Ok(()),
        }
        agent_instance_service::set_policy(self.conn(), kind, &policy).await?;
        sources::announce(&self.emitter, kind);
        Ok(())
    }

    // ── Waits ───────────────────────────────────────────────────────────

    pub(super) async fn start(self: &Arc<Self>) {
        if let Err(error) = self.after_restart().await {
            tracing::error!(target: "codeg_lib::sources::stops::engine",
                %error, "the stops of the last run couldn't be read");
        }
        let stops = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let wait = stops.resume_due().await;
                let _ = tokio::time::timeout(wait, stops.waits.notified()).await;
            }
        });
    }

    /// What was being acted on when Codeg ended asks again. Where nobody can
    /// answer, the work it belongs to ends.
    async fn after_restart(self: &Arc<Self>) -> Result<(), DbError> {
        for mut row in rows::list(self.conn()).await? {
            let id = row.conversation_id;
            if row.state == StopState::Taken {
                // It may have been sent or not. Another runtime may be at it
                // still.
                if !self.runtime.takes_on(id).await {
                    continue;
                }
                let (from, to) = (StopState::Taken, StopState::Asking);
                rows::change(self.conn(), id, &row.attempt_id, from, to, None).await?;
                row.state = to;
            }
            if self.conversation(id).await?.is_none() {
                rows::clear(self.conn(), id, None).await?;
                continue;
            }
            if !row.unattended || row.state != StopState::Asking {
                continue;
            }
            if !self.runtime.takes_on(id).await {
                continue;
            }
            if let Some(stop) = Stop::of(&row) {
                if rows::take(self.conn(), &row).await? {
                    self.act(stop, Task::GiveUp).await;
                }
            }
        }
        Ok(())
    }

    /// Go on with every conversation whose time has come. Returns how long the
    /// next look can wait.
    pub(super) async fn resume_due(self: &Arc<Self>) -> Duration {
        let waiting = match rows::waiting(self.conn()).await {
            Ok(waiting) => waiting,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::sources::stops::engine",
                    %error, "the waits couldn't be read");
                return LOOK_EVERY;
            }
        };
        let now = self.runtime.now();
        for row in waiting {
            let due = row.until.map_or(now, |until| until + RESET_GRACE);
            if let Some(left) = (due - now).to_std().ok().filter(|left| !left.is_zero()) {
                return left.min(LOOK_EVERY);
            }
            let Some(stop) = Stop::of(&row) else {
                continue;
            };
            let task = match stop.is_late(now) {
                false => Task::Resume,
                true if stop.is_late(now - NEXT_RUN_COMES) => Task::GiveUp,
                // Taken, it would have the next run skipped.
                true => continue,
            };
            // Two processes on one database: whoever runs its agents goes on.
            if !self.runtime.takes_on(row.conversation_id).await {
                continue;
            }
            match rows::take(self.conn(), &row).await {
                Ok(true) => {
                    tokio::spawn(self.act(stop, task));
                }
                Ok(false) => {}
                Err(error) => warn(row.conversation_id, &error),
            }
        }
        LOOK_EVERY
    }

    // ── Rows and conversations ──────────────────────────────────────────

    pub(super) fn conn(&self) -> &DatabaseConnection {
        &self.db.conn
    }

    /// The conversation, unless it was deleted.
    pub(super) async fn conversation(
        &self,
        id: i32,
    ) -> Result<Option<conversation::Model>, DbError> {
        let row = conversation::Entity::find_by_id(id).one(self.conn()).await?;
        Ok(row.filter(|row| row.deleted_at.is_none()))
    }

    pub(super) fn owners_of(&self, owner: &StopOwner) -> Option<Arc<dyn StopOwners>> {
        self.owners
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|owners| owners.owns(owner))
            .cloned()
    }

    pub(super) async fn clear(&self, id: i32, attempt: Option<&str>) {
        match rows::clear(self.conn(), id, attempt).await {
            Ok(true) => self.announce(id),
            Ok(false) => {}
            Err(error) => warn(id, &error),
        }
    }

    pub(super) fn announce(&self, id: i32) {
        super::change(id);
        sources::announce_conversation_stop(&self.emitter, id);
    }

    /// The stop of `id` on `instance` began to ask, or doesn't any more: the
    /// cards of the others there list it.
    pub(super) async fn announce_others(&self, id: i32, instance: &AgentInstanceId) {
        let rows = match rows::list(self.conn()).await {
            Ok(rows) => rows,
            Err(error) => return warn(id, &error),
        };
        let instance = instance.to_string();
        for row in rows {
            let lists = row.state == StopState::Asking && !row.unattended;
            if lists && row.instance == instance && row.conversation_id != id {
                self.announce(row.conversation_id);
            }
        }
    }

    pub(super) fn current_work(&self, id: i32) -> Option<Arc<Work>> {
        self.current(id, |current| current.work.clone())
    }

    /// Look at what is at work on a conversation, or change it. An entry stays
    /// for good: someone may be waiting at its gate.
    fn current<R>(&self, id: i32, look: impl FnOnce(&mut Current) -> R) -> R {
        let mut conversations = self
            .conversations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        look(conversations.entry(id).or_default())
    }
}

/// The source the stop of `row` asks about.
fn asked_on(row: &rows::Model) -> Option<AgentInstanceId> {
    (row.state == StopState::Asking).then(|| rows::instance_of(row)).flatten()
}

/// `turn`, held and looked at by nobody yet.
fn new_held(turns: &TurnController, turn: &TurnRef) -> Option<OpenTurn> {
    let open = turns.status().open?;
    (open.turn == *turn && open.deferred.is_some() && open.rest.is_none()).then_some(open)
}

/// A connection whose turns are held.
struct Connection {
    id: String,
    /// The conversation it hosts, remembered at its first stop: its last turn
    /// may settle as the connection goes.
    conversation: OnceLock<i32>,
}

/// A connection's [`HeldTurns`]. The controller calls it while it delivers, so
/// all it does is look where the turn ran and start a task.
struct ConnectionStops {
    stops: Arc<Stops>,
    connection: Arc<Connection>,
    /// The controller holds this hook.
    turns: Weak<TurnController>,
    tasks: Handle,
}

/// Ends a held turn when the task that looks at it goes away before it is done
/// (a panic, the runtime shutting down): nothing else would.
struct Unfinished {
    turns: Arc<TurnController>,
    turn: TurnRef,
    armed: bool,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if self.armed {
            self.turns.release_deferred(&self.turn);
        }
    }
}

impl HeldTurns for ConnectionStops {
    fn held(&self, turn: &TurnRef, failure: &Failure, how: HeldAs) {
        let Some(turns) = self.turns.upgrade() else {
            return;
        };
        let stops = Arc::clone(&self.stops);
        let connection = Arc::clone(&self.connection);
        let on = stops.runtime.runs_on(&connection.id);
        let (turn, failure) = (turn.clone(), failure.clone());
        self.tasks.spawn(async move {
            let mut unfinished = Unfinished {
                turns: Arc::clone(&turns),
                turn: turn.clone(),
                armed: true,
            };
            stops.on_held(&connection, on, &turns, &turn, failure, how).await;
            unfinished.armed = false;
        });
    }

    fn settled(&self, record: &TerminalRecord) {
        let stops = Arc::clone(&self.stops);
        let connection = Arc::clone(&self.connection);
        let on = stops.runtime.runs_on(&connection.id);
        let record = record.clone();
        self.tasks.spawn(async move { stops.on_settled(&connection, on, record).await });
    }
}
