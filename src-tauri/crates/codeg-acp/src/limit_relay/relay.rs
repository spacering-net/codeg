//! The relay itself: what happens between a usage limit and the logical
//! turn's one outcome. The rules are in the module docs of `limit_relay`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, CredentialBinding, DispatchOutcome, Failure, FailureClass, Item,
    ItemBody, ItemId, ItemStatus, LimitHit, LimitKind, LimitScope, MoveActor, MoveError,
    MoveMethod, MoveOutcome, MovePlan, MoveReason, NoticeCode, NoticeSeverity, RefuseReason,
    RelayState, RelayStatus, RetryStatus, SessionPatch, StopReason,
};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter};
use tokio::runtime::Handle;
use tokio::sync::Notify;

use super::continuation::{
    continuation, evidence, last_text, Continuation, CONTINUATION_MESSAGE, RESET_MESSAGE,
};
use super::policy::{
    choose, matching_choice, AccountState, Candidate, Choice, ModelInUse, NotSwitched,
};
use super::runtime::{LiveConversation, RelayRuntime};
use crate::db::entities::conversation;
use crate::db::entities::conversation_instance_move::{self, MoveStatus};
use crate::db::service::agent_instance_service;
use crate::db::service::personal_agent_service::stored_instance;
use crate::driver::turn::{
    DispatchRecord, LimitPhase, LimitRelayHook, OpenTurn, TerminalRecord, TurnController,
};
use crate::driver::{AccountIdentity, Dispatch, TurnRef};
use crate::models::agent::AgentType;
use crate::moves::{FirstTurnVerdict, MoveOpts};
use crate::usage_limits::evidence::CONFIRM_TIMEOUT;
use crate::usage_limits::{self, Exhaustion};
use crate::web::event_bridge::EventEmitter;

/// The native code of the failure a launch on an exhausted account gets
/// without being started.
pub const LATCHED_USAGE_LIMIT: &str = "usage_limit_latched";

/// How long a fresh session's first message may take to be confirmed, and how
/// often that is looked at.
const DELIVERY_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
const DELIVERY_POLL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 100 });

/// A turn waits for a reset that is at most this far from the limit it hit:
/// five-hour windows, not weekly ones.
const LONGEST_WAIT: chrono::Duration = chrono::Duration::hours(6);
/// How often an episode may wait.
const MAX_WAITS: u32 = 2;
/// It goes on this long after the reset, which the agent's side may see a
/// little later.
const RESET_GRACE: chrono::Duration = chrono::Duration::seconds(30);
/// How often a waiting turn looks at the clock: a timer stands still while the
/// computer sleeps.
const LOOK_EVERY: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 30_000 });
/// Conversations waiting on one login go on this far apart.
const RESUME_SPACING: chrono::Duration = chrono::Duration::seconds(5);

/// Switches conversations to another account on usage limits. One per
/// process ([`super::install`]).
pub struct LimitRelay {
    conn: DatabaseConnection,
    emitter: EventEmitter,
    runtime: Arc<dyn RelayRuntime>,
    /// The conversations in an episode: from their first usage limit until a
    /// turn succeeds.
    conversations: Mutex<HashMap<i32, Episode>>,
    /// Counts the attempts taken on ([`Episode::handled_at`]).
    clock: AtomicU64,
    /// When the last conversation that waited on a login goes on
    /// ([`RESUME_SPACING`]).
    resumed: Mutex<HashMap<CredentialBinding, DateTime<Utc>>>,
}

#[derive(Default)]
struct Episode {
    /// Held by the relay, or continuation, at work: one at a time.
    gate: Arc<tokio::sync::Mutex<()>>,
    /// The attempts looked at.
    handled: HashSet<TurnRef>,
    /// [`LimitRelay::clock`] when the last attempt was taken on: what an older
    /// turn leaves to clean up is none of its business.
    handled_at: u64,
    /// The accounts used, the first one included.
    tried: HashSet<AgentInstanceId>,
    /// How often it was switched.
    hops: u32,
    /// How often it waited for a reset.
    waits: u32,
    /// The last attempt the relay sent.
    sent: Option<Sent>,
    /// The move at work.
    opening: Option<Opening>,
    /// Clients show a relay status.
    status_shown: bool,
}

/// An attempt the relay sent.
#[derive(Clone)]
struct Sent {
    turn: TurnRef,
    input: Vec<PromptInputBlock>,
    /// Into a native history, and nobody asked for it: when the account can't
    /// read that history, a fresh session follows.
    into_history: bool,
    model: Option<String>,
}

/// A move at work, as the runtime asks about it meanwhile.
struct Opening {
    turns: Arc<TurnController>,
    /// The attempt the move continues; `None`: it is made ahead of a prompt.
    turn: Option<TurnRef>,
    reason: MoveReason,
    /// The model value the session opens with; `None`: the account's own
    /// default.
    model: Option<String>,
    /// What a fresh session's first message says; taken when it is sent.
    first: Option<Vec<PromptInputBlock>>,
}

/// A launch about to happen ([`LimitRelay::preflight`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCheck {
    /// The conversation it is for, when there is one already.
    pub conversation_id: Option<i32>,
    pub instance: AgentInstanceId,
    /// The model it will run on.
    pub model: ModelInUse,
    /// The provider, for a kind whose login holds several (Pi).
    pub provider: Option<String>,
    /// An assistant's, the work board's or an automation's run, or a
    /// delegated child: nobody is there to see it retry.
    pub unattended: bool,
}

/// [`LimitRelay::preflight`]'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preflight {
    Launch,
    /// The account is at its limit: launch on this one instead (a
    /// conversation that exists is moved first, reason `usage_limit_auto`).
    LaunchOn {
        instance: AgentInstanceId,
        /// The model value to open the session with.
        model: String,
        /// The limit it is about.
        failure: Failure,
    },
    /// The account is at its limit and no other can stand in: don't start,
    /// fail with this.
    Refuse(Failure),
}

/// The conversation's row, as far as a relay cares.
struct Subject {
    instance: AgentInstanceId,
    pinned: bool,
    archived: bool,
}

/// What a relay that goes ahead sends next; `None`: nothing more to send.
type Next = Option<Dispatch>;

/// What becomes of a turn that hit a limit, once it was looked at.
enum Step {
    /// Its end went out, or its next attempt did.
    Over,
    /// Its next attempt goes to the conversation.
    Send(i32, Dispatch),
    Wait(Box<Wait>),
}

/// A turn waiting on its account for the limit to reset.
struct Wait {
    conversation_id: i32,
    instance: AgentInstanceId,
    failure: Failure,
    /// `failure`'s limit.
    hit: LimitHit,
    /// Who the account was signed in as when the wait began, when known.
    login: Option<AccountIdentity>,
    /// When it is over, by the clock.
    until: DateTime<Utc>,
}

impl Wait {
    /// What the session shows meanwhile: what it shows while Claude Code waits
    /// by itself.
    fn status(&self) -> RetryStatus {
        let message = format!(
            "{} reached its usage limit. This turn waits for the reset and goes on at {}.",
            self.instance,
            self.until.to_rfc3339()
        );
        RetryStatus {
            attempt: None,
            max_attempts: None,
            next_at: Some(self.until),
            message: Some(message),
            limit: Some(self.hit.clone()),
        }
    }
}

impl LimitRelay {
    pub fn new(
        conn: DatabaseConnection,
        emitter: EventEmitter,
        runtime: Arc<dyn RelayRuntime>,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            emitter,
            runtime,
            conversations: Mutex::new(HashMap::new()),
            clock: AtomicU64::new(0),
            resumed: Mutex::new(HashMap::new()),
        })
    }

    /// Have this relay look at the usage limits of the connection
    /// `connection_id`, whose controller is `turns`. Call on the app's tokio
    /// runtime, where the relay's tasks then run (not on the connection's own
    /// thread, which they may outlive), once per connection; `false` when a
    /// relay is attached already.
    pub fn attach(self: &Arc<Self>, connection_id: &str, turns: &Arc<TurnController>) -> bool {
        turns.set_relay(Arc::new(ConnectionRelay {
            relay: Arc::clone(self),
            connection: Arc::new(Connection {
                id: connection_id.to_owned(),
                conversation: OnceLock::new(),
                settled: Notify::new(),
            }),
            turns: Arc::downgrade(turns),
            tasks: Handle::current(),
        }))
    }

    // ── What the runtime asks during a move ─────────────────────────────

    /// The model value the session being opened for `conversation_id` starts
    /// with, so the conversation stays on its model. `None`: no relay is
    /// moving it, or the account doesn't offer that model (only when the user
    /// chose it).
    pub fn model_for(&self, conversation_id: i32) -> Option<String> {
        self.read(conversation_id, |episode| {
            episode.opening.as_ref().and_then(|opening| opening.model.clone())
        })
        .flatten()
    }

    /// Why the relay, or the user's continuation, moves `conversation_id` now:
    /// a turn that is open stays open across that move. `None`: none does.
    pub fn moving_reason(&self, conversation_id: i32) -> Option<MoveReason> {
        self.read(conversation_id, |episode| {
            episode.opening.as_ref().map(|opening| opening.reason)
        })
        .flatten()
    }

    /// Whether the move at work carries an open turn of `conversation_id` on
    /// with it; one ahead of a prompt has none.
    pub(crate) fn carries_turn(&self, conversation_id: i32) -> bool {
        self.read(conversation_id, |episode| {
            episode
                .opening
                .as_ref()
                .is_some_and(|opening| opening.turn.is_some())
        })
        .unwrap_or(false)
    }

    /// Send a fresh session's first message for the relay moving
    /// `conversation_id`: `handoff`, then what the turn goes on with, as the
    /// turn's next attempt. The outcome is the delivery evidence, waited for.
    /// `None`: no relay is sending anything, the message is the runtime's own.
    pub async fn send_handoff(
        &self,
        conversation_id: i32,
        handoff: &str,
    ) -> Option<DispatchOutcome> {
        let (turns, turn, reason, model, input) = self.edit(conversation_id, |episode| {
            let opening = episode.opening.as_mut()?;
            let turn = opening.turn.clone()?;
            let input = opening.first.take()?;
            Some((
                Arc::clone(&opening.turns),
                turn,
                opening.reason,
                opening.model.clone(),
                input,
            ))
        })?;
        let op_id = new_id();
        let Some(next) = next_attempt(&turns, &turn, &op_id, reason) else {
            return Some(DispatchOutcome::Rejected {
                failure: Failure::new(FailureClass::Request, "the turn is over"),
            });
        };
        let mut message = Vec::with_capacity(input.len() + 1);
        if !handoff.trim().is_empty() {
            message.push(PromptInputBlock::Text {
                text: handoff.to_owned(),
            });
        }
        message.extend(input.iter().cloned());
        self.edit(conversation_id, |episode| {
            episode.sent = Some(Sent {
                turn: next.clone(),
                input,
                into_history: false,
                model,
            });
        });
        let dispatch = Dispatch {
            op_id: op_id.clone(),
            turn: next.clone(),
            input: message,
        };
        let outcome = self.runtime.prompt(conversation_id, dispatch).await;
        if let DispatchOutcome::Rejected { failure } = &outcome {
            // The move rolls back, and the turn goes on elsewhere or ends the
            // way it was carried on from, not on this. Nothing was sent.
            usage_limits::record_failure(failure, Some(conversation_id), &self.emitter);
            self.edit(conversation_id, |episode| episode.sent = None);
            return Some(outcome);
        }
        turns.record_dispatch(&op_id, &next, outcome.clone());
        Some(delivered(&turns, &next, &op_id, outcome).await)
    }

    // ── Before a launch ─────────────────────────────────────────────────

    /// Look at the latch before a prompt goes to an account (§5C "Pre-flight
    /// check"). At its limit, and with automatic switching on, another account
    /// takes the launch. With none to take it, or with switching off, an
    /// unattended launch fails at once with the usage limit, while a person's
    /// goes ahead: they can see what comes of it.
    pub async fn preflight(&self, launch: &LaunchCheck) -> Preflight {
        let account = match self
            .runtime
            .account(&launch.instance, launch.provider.as_deref())
            .await
        {
            Ok(account) => account,
            // The launch itself says what is wrong.
            Err(_) => return Preflight::Launch,
        };
        let model = launch.model.model_id.as_deref();
        let Exhaustion::Exhausted { until } =
            usage_limits::is_exhausted(&account.binding, &account.provider, model)
        else {
            return Preflight::Launch;
        };
        if let Some(choice) = self
            .stand_in(launch, &account.binding, &account.provider)
            .await
        {
            return Preflight::LaunchOn {
                instance: choice.to,
                model: choice.model,
                failure: latched_failure(until),
            };
        }
        if launch.unattended {
            Preflight::Refuse(latched_failure(until))
        } else {
            Preflight::Launch
        }
    }

    /// Move the conversation to `to` before the prompt of `launch` goes out,
    /// as [`Preflight::LaunchOn`] said. A fresh session waits for that prompt,
    /// which carries the handoff (`MoveOutcome::pending`). `Stale` when a turn
    /// started, or the conversation moved, since.
    pub async fn move_ahead(
        &self,
        conversation_id: i32,
        launch: &LaunchCheck,
        to: &AgentInstanceId,
        model: String,
        failure: Failure,
    ) -> Result<MoveOutcome, MoveError> {
        let from = &launch.instance;
        let live = self
            .runtime
            .live(conversation_id)
            .await
            .ok_or(MoveError::Stale)?;
        let gate = self.gate(conversation_id);
        let _alone = gate.lock().await;
        let subject = self.subject(conversation_id).await.map_err(failed_move)?;
        if subject.instance != *from || live.turns.current().is_some() {
            return Err(MoveError::Stale);
        }
        let opts = MoveOpts {
            reason: MoveReason::UsageLimitAuto,
            actor: actor(&live),
            expected_turn: None,
            stop_background: true,
            first_message: None,
            failure: Some(failure.clone()),
        };
        self.edit(conversation_id, |episode| {
            episode.tried.extend([from.clone(), to.clone()]);
            episode.hops += 1;
            episode.opening = Some(Opening {
                turns: Arc::clone(&live.turns),
                turn: None,
                reason: MoveReason::UsageLimitAuto,
                model: Some(model),
                first: None,
            });
        });
        let result = self.runtime.continue_under(conversation_id, to, opts).await;
        self.edit(conversation_id, |episode| episode.opening = None);
        let outcome = result?;
        if !outcome.pending {
            let model_id = launch.model.model_id.clone();
            tell_switched(&live, None, from, to, model_id, &failure, &outcome);
        }
        Ok(outcome)
    }

    /// The account that takes a launch from an exhausted one.
    async fn stand_in(
        &self,
        launch: &LaunchCheck,
        binding: &CredentialBinding,
        provider: &str,
    ) -> Option<Choice> {
        if !self.switches_automatically().await {
            return None;
        }
        let (mut tried, mut hops) = (HashSet::new(), 0);
        if let Some(conversation_id) = launch.conversation_id {
            let subject = self.subject(conversation_id).await.ok()?;
            if subject.pinned || subject.archived {
                return None;
            }
            (tried, hops) = self
                .read(conversation_id, |episode| {
                    (episode.tried.clone(), episode.hops)
                })
                .unwrap_or_default();
        }
        let source = Source {
            instance: &launch.instance,
            binding,
            provider,
            model: &launch.model,
        };
        let candidates = self.candidates(&source, &tried, true).await.ok()?;
        choose(&candidates, &launch.model, hops).ok()
    }

    // ── A usage limit ───────────────────────────────────────────────────

    /// A turn of `connection` ran into a limit (the hook's task). Its end
    /// goes out, or the turn goes on, before this returns. Neither the
    /// controller nor the gate is held while the turn waits for a reset.
    async fn on_limit(
        &self,
        connection: &Connection,
        turns: &Weak<TurnController>,
        turn: TurnRef,
        failure: Failure,
        phase: LimitPhase,
    ) {
        let mut unfinished = Unfinished {
            turns: Weak::clone(turns),
            turn: turn.clone(),
            armed: true,
        };
        let mut step = self
            .first_look(connection, turns, &turn, failure, phase)
            .await;
        loop {
            match step {
                Step::Over => break,
                Step::Send(conversation_id, dispatch) => {
                    if let Some(turns) = turns.upgrade() {
                        self.send(conversation_id, &turns, dispatch).await;
                    }
                    break;
                }
                Step::Wait(mut wait) => {
                    if !self.wait_out(connection, turns, &turn, &wait).await {
                        break;
                    }
                    wait.until = self.next_slot(&wait.hit.credential_binding);
                    if !self.wait_out(connection, turns, &turn, &wait).await {
                        break;
                    }
                    step = self.after_reset(connection, turns, &turn, *wait).await;
                }
            }
        }
        unfinished.armed = false;
    }

    /// Take the turn on, unless it is over by now or was looked at before.
    async fn first_look(
        &self,
        connection: &Connection,
        turns: &Weak<TurnController>,
        turn: &TurnRef,
        failure: Failure,
        phase: LimitPhase,
    ) -> Step {
        let hit_at = self.runtime.now();
        let Some(turns) = turns.upgrade() else {
            return Step::Over;
        };
        let Some(live) = self.runtime.conversation_on(&connection.id).await else {
            turns.release_deferred(turn);
            return Step::Over;
        };
        let _ = connection.conversation.set(live.conversation_id);
        let gate = self.gate(live.conversation_id);
        let _alone = gate.lock().await;
        // Whatever becomes of the turn, the account is at its limit.
        usage_limits::record_failure(&failure, Some(live.conversation_id), &self.emitter);
        if turns.current().as_ref() != Some(turn) {
            // Stopped, or given up on, while another relay was at work.
            return Step::Over;
        }
        if !self.take_on(live.conversation_id, turn) {
            turns.release_deferred(turn);
            return Step::Over;
        }
        self.look_at(&live, &turns, turn, failure, phase, hit_at)
            .await
    }

    /// Look at the limit `failure` is about, seen at `seen_at`, with the
    /// conversation's gate held: the turn goes on elsewhere, waits, or ends.
    async fn look_at(
        &self,
        live: &LiveConversation,
        turns: &Arc<TurnController>,
        turn: &TurnRef,
        mut failure: Failure,
        phase: LimitPhase,
        seen_at: DateTime<Utc>,
    ) -> Step {
        let mut taken = false;
        let result = if phase == LimitPhase::HistoryRefused {
            taken = true;
            self.history_refused(live, turns, turn, failure.clone())
                .await
        } else {
            self.switch(live, turns, turn, &mut failure, &mut taken)
                .await
        };
        let why = match result {
            Ok(Some(dispatch)) => return Step::Send(live.conversation_id, dispatch),
            Ok(None) => return Step::Over,
            Err(why) => why,
        };
        tracing::info!(target: "codeg_lib::limit_relay::relay",
            conversation_id = live.conversation_id,
            reason = why.code(),
            "usage limit: the conversation stays on its account"
        );
        // Claude parked on a limit waits by itself.
        if phase == LimitPhase::Ended && turns.is_deferred(turn) {
            self.learn_reset(live, turns, turn, &mut failure).await;
            let wait = self.wait_for(live, turns, turn, &failure, seen_at).await;
            if let Some(wait) = wait.filter(|wait| turns.wait_for_reset(turn, wait.status())) {
                // A move that failed says so no longer.
                self.clear_status(live);
                self.edit(live.conversation_id, |episode| episode.waits += 1);
                tracing::info!(target: "codeg_lib::limit_relay::relay",
                    conversation_id = live.conversation_id,
                    until = %wait.until,
                    "usage limit: the turn waits for the reset"
                );
                return Step::Wait(Box::new(wait));
            }
            if !turns.is_deferred(turn) {
                // Stopped meanwhile.
                return Step::Over;
            }
        }
        if let Some(explanation) = why.explanation() {
            notify(
                live,
                Some(turn),
                NoticeSeverity::Warning,
                Some(NoticeCode::AccountNotSwitched),
                explanation.text,
                explanation.params,
            );
        }
        if taken {
            turns.abandon_relay(turn);
        } else {
            // A parked turn that nobody took goes on waiting for the reset.
            turns.release_deferred(turn);
        }
        Step::Over
    }

    // ── Waiting for the reset ───────────────────────────────────────────

    /// Put the reset on `failure`, the limit `turn` ended on, and on what is
    /// kept of the account, when the agent didn't name one (Codex's errors
    /// have none): from what is known of the account, or else from one usage
    /// read.
    async fn learn_reset(
        &self,
        live: &LiveConversation,
        turns: &TurnController,
        turn: &TurnRef,
        failure: &mut Failure,
    ) {
        if failure.class != FailureClass::UsageLimit || failure.reset_at.is_some() {
            return;
        }
        let hit = failure.limit.clone();
        let Some(hit) = hit.filter(|hit| hit.kind == LimitKind::Window) else {
            return;
        };
        let (binding, provider) = (&hit.credential_binding, hit.provider.as_str());
        let model = self.runtime.model_in_use(live.conversation_id).await;
        let model_id = model.model_id.as_deref();
        let mut known = usage_limits::is_exhausted(binding, provider, model_id);
        if !matches!(known, Exhaustion::Exhausted { until: Some(_) }) {
            let reading = self.runtime.confirm_limit(binding, provider, model_id);
            // One that doesn't come in time says nothing.
            if let Ok(read) = tokio::time::timeout(CONFIRM_TIMEOUT, reading).await {
                known = read;
            }
        }
        if let Exhaustion::Exhausted { until: Some(reset) } = known {
            failure.reset_at = Some(reset);
            usage_limits::record_failure(failure, Some(live.conversation_id), &self.emitter);
            turns.reclassify_deferred(turn, failure.clone());
        }
    }

    /// The wait for the limit of `failure`, seen at `seen_at`, to reset:
    /// `None` when `turn` is to end on it instead (module docs of
    /// `limit_relay`, "Waiting").
    async fn wait_for(
        &self,
        live: &LiveConversation,
        turns: &TurnController,
        turn: &TurnRef,
        failure: &Failure,
        seen_at: DateTime<Utc>,
    ) -> Option<Wait> {
        let hit = failure.limit.clone()?;
        let reset = failure.reset_at?;
        let soon = reset > seen_at && reset <= seen_at + LONGEST_WAIT;
        if failure.class != FailureClass::UsageLimit || hit.kind != LimitKind::Window || !soon {
            return None;
        }
        let conversation_id = live.conversation_id;
        let waits = self.read(conversation_id, |episode| episode.waits);
        if waits.unwrap_or_default() >= MAX_WAITS {
            return None;
        }
        let wait = Wait {
            conversation_id,
            instance: self.subject(conversation_id).await.ok()?.instance,
            failure: failure.clone(),
            login: usage_limits::noted_account(&hit.credential_binding),
            hit,
            until: reset + RESET_GRACE,
        };
        if !self.still_holds(&wait).await {
            return None;
        }
        let dispatch = held_turn(turns, turn)?.dispatch;
        self.what_to_send(
            conversation_id,
            turn,
            dispatch.as_ref(),
            false,
            RESET_MESSAGE,
        )
        .await?;
        if !live.unattended && self.another_is_offered(&wait).await {
            return None;
        }
        Some(wait)
    }

    /// Whether the usage-limit card could offer another account that takes the
    /// turn right away. It offers every one of the kind, backup or not.
    async fn another_is_offered(&self, wait: &Wait) -> bool {
        let model = self.runtime.model_in_use(wait.conversation_id).await;
        let source = Source {
            instance: &wait.instance,
            binding: &wait.hit.credential_binding,
            provider: &wait.hit.provider,
            model: &model,
        };
        let mut refused = HashSet::new();
        loop {
            let candidates = self.candidates(&source, &refused, false).await;
            let Ok(choice) = choose(&candidates.unwrap_or_default(), &model, 0) else {
                return false;
            };
            let plan = self
                .runtime
                .move_plan(wait.conversation_id, &choice.to)
                .await;
            if !matches!(plan, Ok(MovePlan::Refuse { .. })) {
                return true;
            }
            refused.insert(choice.to);
        }
    }

    /// Let `wait` pass, by the clock. `false` when the turn is over before
    /// that: stopped, closed with its connection, or ended here because the
    /// wait no longer holds.
    async fn wait_out(
        &self,
        connection: &Connection,
        turns: &Weak<TurnController>,
        turn: &TurnRef,
        wait: &Wait,
    ) -> bool {
        loop {
            // Listening before the look, so an end in between isn't missed.
            let mut settled = std::pin::pin!(connection.settled.notified());
            settled.as_mut().enable();
            let waits = turns.upgrade().is_some_and(|turns| turns.is_deferred(turn));
            if !waits {
                return false;
            }
            if !self.still_holds(wait).await {
                if let Some(turns) = turns.upgrade() {
                    turns.release_deferred(turn);
                }
                return false;
            }
            let left = wait.until - self.runtime.now();
            match left.to_std() {
                Ok(left) if !left.is_zero() => {
                    let _ = tokio::time::timeout(left.min(LOOK_EVERY), settled).await;
                }
                _ => return true,
            }
        }
    }

    /// Whether the conversation is still where it waits, on an account that
    /// may still be used, by the same login: another one's limit is not this
    /// one, and the session has to start again to use it. What can't be read
    /// says nothing against it.
    async fn still_holds(&self, wait: &Wait) -> bool {
        let row = conversation::Entity::find_by_id(wait.conversation_id)
            .one(&self.conn)
            .await;
        let stays = match row {
            Ok(Some(row)) => {
                let on = stored_instance(&row.agent_type, row.agent_instance.as_deref());
                row.deleted_at.is_none() && on.as_ref() == Some(&wait.instance)
            }
            Ok(None) => false,
            Err(_) => true,
        };
        let usable = match agent_instance_service::get(&self.conn, &wait.instance).await {
            Ok(Some(account)) => account.enabled && account.removed_at.is_none(),
            // A default account nobody changed the settings of.
            Ok(None) => wait.instance.is_default(),
            Err(_) => true,
        };
        let same_login = wait.login.is_none()
            || usage_limits::noted_account(&wait.hit.credential_binding) == wait.login;
        if !stays || !usable || !same_login {
            return false;
        }
        let account = self
            .runtime
            .account(&wait.instance, Some(&wait.hit.provider))
            .await;
        !matches!(account, Ok(account) if account.state == AccountState::NeedsSignIn)
    }

    /// When the next conversation that waited on `binding` may go on.
    fn next_slot(&self, binding: &CredentialBinding) -> DateTime<Utc> {
        let now = self.runtime.now();
        let mut resumed = self.resumed.lock().unwrap_or_else(PoisonError::into_inner);
        resumed.retain(|_, last| *last + RESUME_SPACING > now);
        let slot = resumed
            .get(binding)
            .map_or(now, |last| *last + RESUME_SPACING);
        resumed.insert(binding.clone(), slot);
        slot
    }

    /// The reset `wait` was for has passed: go on, unless one usage read says
    /// that the account is at its limit still.
    async fn after_reset(
        &self,
        connection: &Connection,
        turns: &Weak<TurnController>,
        turn: &TurnRef,
        wait: Wait,
    ) -> Step {
        let Some(turns) = turns.upgrade() else {
            return Step::Over;
        };
        let conversation_id = wait.conversation_id;
        let live = self.runtime.conversation_on(&connection.id).await;
        let Some(live) = live.filter(|live| live.conversation_id == conversation_id) else {
            turns.release_deferred(turn);
            return Step::Over;
        };
        let gate = self.gate(conversation_id);
        let _alone = gate.lock().await;
        let model = self.runtime.model_in_use(conversation_id).await;
        let reading = self.runtime.confirm_limit(
            &wait.hit.credential_binding,
            &wait.hit.provider,
            model.model_id.as_deref(),
        );
        // One that doesn't come in time proves nothing.
        let found = tokio::time::timeout(CONFIRM_TIMEOUT, reading).await;
        if !self.still_holds(&wait).await {
            turns.release_deferred(turn);
            return Step::Over;
        }
        let now = self.runtime.now();
        match found {
            Ok(Exhaustion::Exhausted { until: Some(reset) }) if reset > now => {
                let mut failure = wait.failure;
                failure.reset_at = Some(reset);
                if !turns.reclassify_deferred(turn, failure.clone()) {
                    return Step::Over;
                }
                self.look_at(&live, &turns, turn, failure, LimitPhase::Ended, now)
                    .await
            }
            _ => self.go_on_here(&turns, turn, &wait, &model).await,
        }
    }

    /// Begin the next attempt of `turn` on the account it waited on, in the
    /// session it has: nothing moves.
    async fn go_on_here(
        &self,
        turns: &TurnController,
        turn: &TurnRef,
        wait: &Wait,
        model: &ModelInUse,
    ) -> Step {
        let conversation_id = wait.conversation_id;
        let Some(OpenTurn { dispatch, .. }) = held_turn(turns, turn) else {
            return Step::Over;
        };
        let send = self
            .what_to_send(
                conversation_id,
                turn,
                dispatch.as_ref(),
                false,
                RESET_MESSAGE,
            )
            .await;
        let Some(send) = send else {
            turns.release_deferred(turn);
            return Step::Over;
        };
        let model = matching_choice(model, &self.runtime.models(&wait.instance).await);
        // As after a move: the same message keeps its id.
        let op_id = dispatch
            .filter(|_| send.resend)
            .map_or_else(new_id, |dispatch| dispatch.op_id);
        let Some(next) = turns.begin_relayed_attempt(turn, Some(&op_id)) else {
            // Stopped meanwhile, or the session is gone.
            turns.release_deferred(turn);
            return Step::Over;
        };
        let input = send.native;
        self.edit(conversation_id, |episode| {
            episode.sent = Some(Sent {
                turn: next.clone(),
                input: input.clone(),
                into_history: true,
                model,
            });
        });
        let dispatch = Dispatch {
            op_id,
            turn: next,
            input,
        };
        Step::Send(conversation_id, dispatch)
    }

    // ── Switching ───────────────────────────────────────────────────────

    /// Move the conversation to another account and say what to send there.
    /// `failure` becomes what is known of the limit by then. `taken` is set
    /// once the turn is the relay's: a parked one no longer waits by itself.
    async fn switch(
        &self,
        live: &LiveConversation,
        turns: &Arc<TurnController>,
        turn: &TurnRef,
        failure: &mut Failure,
        taken: &mut bool,
    ) -> Result<Next, NotSwitched> {
        let conversation_id = live.conversation_id;
        let subject = self.subject(conversation_id).await.map_err(move_failed)?;
        let model = self.runtime.model_in_use(conversation_id).await;
        if failure.class == FailureClass::RateLimited {
            let confirmed = self
                .confirmed(&subject.instance, &model, failure.clone())
                .await
                .ok_or(NotSwitched::NotALimit)?;
            if !turns.reclassify_deferred(turn, confirmed.clone()) {
                return Err(NotSwitched::TurnOver);
            }
            usage_limits::record_failure(&confirmed, Some(conversation_id), &self.emitter);
            *failure = confirmed;
        }

        if !self.switches_automatically().await {
            return Err(NotSwitched::Off);
        }
        if subject.pinned {
            return Err(NotSwitched::Pinned);
        }
        if subject.archived {
            return Err(NotSwitched::Archived);
        }
        let (binding, provider) = match &failure.limit {
            Some(hit) => (hit.credential_binding.clone(), hit.provider.clone()),
            None => {
                let account = self
                    .runtime
                    .account(&subject.instance, None)
                    .await
                    .map_err(move_failed)?;
                (account.binding, account.provider)
            }
        };
        self.edit(conversation_id, |episode| {
            episode.tried.insert(subject.instance.clone());
        });
        let source = Source {
            instance: &subject.instance,
            binding: &binding,
            provider: &provider,
            model: &model,
        };
        let dispatched = turns
            .status()
            .open
            .filter(|open| open.turn == *turn)
            .ok_or(NotSwitched::TurnOver)?
            .dispatch;
        let send = self
            .what_to_send(
                conversation_id,
                turn,
                dispatched.as_ref(),
                false,
                CONTINUATION_MESSAGE,
            )
            .await;

        // One account after the other, until one opens. `at`: the attempt the
        // relay holds; `failed`: why the last account didn't take it.
        let mut at = turn.clone();
        let mut failed: Option<NotSwitched> = None;
        loop {
            let (tried, hops) = self
                .read(conversation_id, |episode| {
                    (episode.tried.clone(), episode.hops)
                })
                .unwrap_or_default();
            let candidates = self
                .candidates(&source, &tried, true)
                .await
                .map_err(move_failed)?;
            let choice = match choose(&candidates, &model, hops) {
                Ok(choice) => choice,
                Err(why) => return Err(failed.unwrap_or(why)),
            };
            self.edit(conversation_id, |episode| {
                episode.tried.insert(choice.to.clone());
            });
            let fresh = match self.runtime.move_plan(conversation_id, &choice.to).await {
                Ok(MovePlan::Refuse { reason }) => {
                    failed = Some(move_failed(MoveError::Refused { reason }));
                    continue;
                }
                Ok(plan) => matches!(plan, MovePlan::FreshWithHandoff { .. }),
                Err(error) => {
                    failed = Some(move_failed(error));
                    continue;
                }
            };
            if send.is_none() && (live.unattended || fresh) {
                return Err(NotSwitched::Unconfirmed);
            }

            // The last look before anything moves: from here the turn is the
            // relay's.
            if !turns.take_for_relay(&at) && !turns.is_deferred(&at) {
                return Err(NotSwitched::TurnOver);
            }
            *taken = true;
            self.edit(conversation_id, |episode| episode.hops += 1);
            let work = Work {
                live,
                turns,
                turn: &at,
                op_id: dispatched.as_ref().map(|dispatch| dispatch.op_id.clone()),
                from: &subject.instance,
                to: &choice.to,
                model: Some(choice.model),
                model_id: model.model_id.clone(),
                failure: failure.clone(),
                reason: MoveReason::UsageLimitAuto,
            };
            let error = match self.carry_on(work, send.clone()).await {
                Ok((_, next)) => return Ok(next),
                Err(error) => error,
            };
            tracing::info!(target: "codeg_lib::limit_relay::relay",
                conversation_id,
                to = %choice.to,
                %error,
                "usage limit: the conversation couldn't move to an account"
            );
            let Some(held) = turns.current() else {
                return Err(NotSwitched::TurnOver);
            };
            // Nothing about the conversation another account would change.
            let hopeless = matches!(error, MoveError::Stale | MoveError::Ineligible { .. });
            if hopeless || !turns.is_deferred(&held) {
                return Err(move_failed(error));
            }
            // The fresh session may have got the message.
            let sent = self
                .read(conversation_id, |episode| {
                    episode.sent.as_ref().is_some_and(|sent| sent.turn == held)
                })
                .unwrap_or(false);
            if held != at && sent {
                return Err(NotSwitched::Unconfirmed);
            }
            at = held;
            failed = Some(move_failed(error));
        }
    }

    /// §5B step 6: the account the turn went on with can't read the native
    /// history. After an automatic move the turn goes on there in a fresh
    /// session; after the user's, they are told, and the turn ends.
    async fn history_refused(
        &self,
        live: &LiveConversation,
        turns: &Arc<TurnController>,
        turn: &TurnRef,
        failure: Failure,
    ) -> Result<Next, NotSwitched> {
        let conversation_id = live.conversation_id;
        let Some(sent) = self
            .read(conversation_id, |episode| episode.sent.clone())
            .flatten()
            .filter(|sent| sent.turn == *turn && sent.into_history)
        else {
            let verdict = self
                .runtime
                .first_turn_failed(conversation_id, &failure)
                .await
                .map_err(move_failed)?;
            self.tell_verdict(live, turn, &verdict).await;
            return Err(NotSwitched::NotALimit);
        };
        let opts = MoveOpts {
            reason: MoveReason::UsageLimitAuto,
            actor: actor(live),
            expected_turn: Some(turn.clone()),
            stop_background: true,
            first_message: last_text(&sent.input).map(str::to_owned),
            failure: Some(failure),
        };
        self.edit(conversation_id, |episode| {
            episode.opening = Some(Opening {
                turns: Arc::clone(turns),
                turn: Some(turn.clone()),
                reason: MoveReason::UsageLimitAuto,
                model: sent.model,
                first: Some(sent.input),
            });
        });
        let result = self.runtime.fresh_under_current(conversation_id, opts).await;
        self.edit(conversation_id, |episode| episode.opening = None);
        match result {
            Ok(outcome) if outcome.pending => Err(NotSwitched::Unconfirmed),
            Ok(_) => Ok(None),
            Err(error) => Err(move_failed(error)),
        }
    }

    /// §5B step 6 for a turn the relay didn't carry on: `turn` settled on a
    /// history its account can't read, and may be the first one after a move
    /// from the conversation's menu.
    async fn first_turn_failed(&self, connection: &Connection, turn: &TurnRef, failure: &Failure) {
        let Some(live) = self.runtime.conversation_on(&connection.id).await else {
            return;
        };
        let conversation_id = live.conversation_id;
        // Its own it looked at before their end went out.
        let looked_at = self
            .read(conversation_id, |episode| episode.handled.contains(turn))
            .unwrap_or(false);
        if looked_at {
            return;
        }
        match self
            .runtime
            .first_turn_failed(conversation_id, failure)
            .await
        {
            Ok(verdict) => self.tell_verdict(&live, turn, &verdict).await,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::limit_relay::relay",
                    conversation_id,
                    %error,
                    "an account can't read the conversation's history, and no fresh session opened"
                );
            }
        }
    }

    /// Say that the account can't read the conversation's history: the
    /// conversation offers to start fresh there, or already did.
    async fn tell_verdict(
        &self,
        live: &LiveConversation,
        turn: &TurnRef,
        verdict: &FirstTurnVerdict,
    ) {
        let fresh_ready = match verdict {
            FirstTurnVerdict::NotAHistoryFailure => return,
            FirstTurnVerdict::AskUser { .. } => false,
            FirstTurnVerdict::FreshOnNextSend => true,
        };
        let mut params = BTreeMap::new();
        let account = match self.subject(live.conversation_id).await {
            Ok(subject) => subject.instance.to_string(),
            Err(_) => "This account".to_owned(),
        };
        params.insert("instance".to_owned(), account.clone());
        let next = if fresh_ready {
            params.insert("fresh_ready".to_owned(), "true".to_owned());
            "Send your message again: it starts a new session there, with this conversation \
             summed up."
        } else {
            params.insert("turn_id".to_owned(), turn.turn_id.to_string());
            params.insert("attempt".to_owned(), turn.attempt.to_string());
            "Start a new session there, or move the conversation to another account."
        };
        notify(
            live,
            Some(turn),
            NoticeSeverity::Warning,
            Some(NoticeCode::HistoryUnreadable),
            format!("{account} can't read this conversation's history. {next}"),
            params,
        );
    }

    // ── By hand ─────────────────────────────────────────────────────────

    /// The usage-limit card's "Continue on {to}": move the conversation and go
    /// on with the turn that failed as `turn`. Single-use: only while that
    /// attempt is the conversation's last turn, hosted by a live connection,
    /// and nothing moved the conversation since (`Stale` otherwise). Works
    /// whatever the setting says; background work of the old account stops
    /// with it.
    pub async fn continue_failed_turn(
        &self,
        conversation_id: i32,
        to: &AgentInstanceId,
        turn: &TurnRef,
    ) -> Result<MoveOutcome, MoveError> {
        let live = self
            .runtime
            .live(conversation_id)
            .await
            .ok_or(MoveError::Stale)?;
        let gate = self.gate(conversation_id);
        let (outcome, next) = {
            let _alone = gate.lock().await;
            self.continue_by_hand(&live, to, turn).await?
        };
        if let Some(dispatch) = next {
            self.send(conversation_id, &live.turns, dispatch).await;
        }
        Ok(outcome)
    }

    async fn continue_by_hand(
        &self,
        live: &LiveConversation,
        to: &AgentInstanceId,
        turn: &TurnRef,
    ) -> Result<(MoveOutcome, Next), MoveError> {
        let conversation_id = live.conversation_id;
        let status = live.turns.status();
        let failed = status
            .last_terminal
            .filter(|last| status.open.is_none() && last.turn == *turn && !last.cancel_requested)
            .ok_or(MoveError::Stale)?;
        let Some(failure) = failed
            .outcome
            .failure
            .filter(|failure| failure.class == FailureClass::UsageLimit)
        else {
            return Err(MoveError::Refused {
                reason: RefuseReason::Other,
            });
        };
        if self.moved_since(conversation_id, failed.at).await? {
            return Err(MoveError::Stale);
        }
        let subject = self.subject(conversation_id).await.map_err(failed_move)?;
        if let MovePlan::Refuse { reason } = self.runtime.move_plan(conversation_id, to).await? {
            return Err(MoveError::Refused { reason });
        }
        let model = self.runtime.model_in_use(conversation_id).await;
        let value = matching_choice(&model, &self.runtime.models(to).await);
        let send = self
            .what_to_send(
                conversation_id,
                turn,
                failed.dispatch.as_ref(),
                true,
                CONTINUATION_MESSAGE,
            )
            .await;
        self.take_on(conversation_id, turn);
        self.edit(conversation_id, |episode| {
            episode.tried.insert(subject.instance.clone());
            episode.tried.insert(to.clone());
        });
        let work = Work {
            live,
            turns: &live.turns,
            turn,
            op_id: failed.dispatch.map(|dispatch| dispatch.op_id),
            from: &subject.instance,
            to,
            // The notice names the model only while it is the same one.
            model_id: model.model_id.filter(|_| value.is_some()),
            model: value,
            failure,
            reason: MoveReason::UsageLimitManual,
        };
        let result = self.carry_on(work, send).await;
        if result.is_err() {
            self.give_up(live, turn);
        }
        result
    }

    /// Whether the conversation moved, or waits to, since `at`.
    async fn moved_since(
        &self,
        conversation_id: i32,
        at: DateTime<Utc>,
    ) -> Result<bool, MoveError> {
        use conversation_instance_move::Column;
        let moves = conversation_instance_move::Entity::find()
            .filter(Column::ConversationId.eq(conversation_id))
            .filter(Column::Status.ne(MoveStatus::RolledBack))
            .filter(Column::CreatedAt.gte(at))
            .count(&self.conn)
            .await
            .map_err(failed_move)?;
        Ok(moves > 0)
    }

    // ── Both ────────────────────────────────────────────────────────────

    /// Move the conversation and begin the turn's next attempt. A fresh
    /// session's was sent within the move ([`Self::send_handoff`]); a resumed
    /// one's is returned.
    async fn carry_on(
        &self,
        work: Work<'_>,
        send: Option<Continuation>,
    ) -> Result<(MoveOutcome, Next), MoveError> {
        let Work {
            live,
            turns,
            turn,
            op_id,
            from,
            to,
            model,
            model_id,
            failure,
            reason,
        } = work;
        let conversation_id = live.conversation_id;
        let (native, fresh, resend) = match send {
            Some(send) => (Some(send.native), Some(send.fresh), send.resend),
            None => (None, None, false),
        };
        let opts = MoveOpts {
            reason,
            actor: actor(live),
            expected_turn: Some(turn.clone()),
            stop_background: true,
            first_message: fresh.as_deref().and_then(last_text).map(str::to_owned),
            failure: Some(failure.clone()),
        };
        self.edit(conversation_id, |episode| {
            episode.opening = Some(Opening {
                turns: Arc::clone(turns),
                turn: Some(turn.clone()),
                reason,
                model: model.clone(),
                first: fresh,
            });
            episode.status_shown = true;
        });
        let status = |state| RelayStatus {
            state,
            to: to.clone(),
            reason,
        };
        patch(
            live,
            SessionPatch {
                relay: Some(Some(status(RelayState::Moving))),
                ..SessionPatch::default()
            },
        );
        let result = self.runtime.continue_under(conversation_id, to, opts).await;
        self.edit(conversation_id, |episode| episode.opening = None);
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(error) => {
                patch(
                    live,
                    SessionPatch {
                        relay: Some(Some(status(RelayState::Failed))),
                        ..SessionPatch::default()
                    },
                );
                return Err(error);
            }
        };
        if outcome.pending {
            // A fresh session waits for the user's next message: nothing was
            // sent, and the conversation is still on `from`.
            self.clear_status(live);
            turns.release_deferred(turn);
            return Ok((outcome, None));
        }
        let account = self.runtime.account(to, None).await.ok();
        patch(
            live,
            SessionPatch {
                instance: Some(to.clone()),
                credential_binding: account.map(|account| account.binding),
                relay: Some(Some(status(RelayState::Done))),
                // Whatever the old session was waiting for.
                retry: Some(None),
                ..SessionPatch::default()
            },
        );
        tell_switched(live, Some(turn), from, to, model_id, &failure, &outcome);

        if outcome.method == MoveMethod::FreshWithHandoff {
            return Ok((outcome, None));
        }
        let Some(input) = native else {
            // Moved, but nothing may be sent: the failure stands, and the user
            // goes on from here.
            turns.release_deferred(turn);
            return Ok((outcome, None));
        };
        // The same message still on its way keeps its id, so clients go on
        // showing the one the user wrote.
        let op_id = op_id.filter(|_| resend).unwrap_or_else(new_id);
        let Some(next) = next_attempt(turns, turn, &op_id, reason) else {
            // Stopped meanwhile, or the new session is gone already.
            self.give_up(live, turn);
            return Ok((outcome, None));
        };
        self.edit(conversation_id, |episode| {
            episode.sent = Some(Sent {
                turn: next.clone(),
                input: input.clone(),
                into_history: reason == MoveReason::UsageLimitAuto,
                model,
            });
        });
        let dispatch = Dispatch {
            op_id,
            turn: next,
            input,
        };
        Ok((outcome, Some(dispatch)))
    }

    /// Nothing goes on after `turn`: an attempt still open ends the way `turn`
    /// had, and a relay status no turn end takes away goes now.
    fn give_up(&self, live: &LiveConversation, turn: &TurnRef) {
        if !live.turns.abandon_relay(turn) {
            self.clear_status(live);
        }
    }

    /// Take the relay's status away, if clients show one.
    fn clear_status(&self, live: &LiveConversation) {
        let shown = self.edit(live.conversation_id, |episode| {
            std::mem::take(&mut episode.status_shown)
        });
        if shown {
            patch(
                live,
                SessionPatch {
                    relay: Some(None),
                    ..SessionPatch::default()
                },
            );
        }
    }

    /// Send the turn's next attempt. Without the gate: it may run into the
    /// next limit before this returns.
    async fn send(&self, conversation_id: i32, turns: &TurnController, dispatch: Dispatch) {
        let op_id = dispatch.op_id.clone();
        let turn = dispatch.turn.clone();
        let outcome = self.runtime.prompt(conversation_id, dispatch).await;
        turns.record_dispatch(&op_id, &turn, outcome);
    }

    /// What the evidence of `turn`'s attempt allows to be sent; `go_on` is what
    /// tells the agent to go on.
    async fn what_to_send(
        &self,
        conversation_id: i32,
        turn: &TurnRef,
        dispatch: Option<&DispatchRecord>,
        asked: bool,
        go_on: &str,
    ) -> Option<Continuation> {
        let mut facts = match dispatch {
            Some(dispatch) => {
                self.runtime
                    .attempt_facts(conversation_id, turn, &dispatch.op_id)
                    .await
            }
            None => Default::default(),
        };
        // What the relay sent itself it knows best (without the handoff).
        let sent = self
            .read(conversation_id, |episode| episode.sent.clone())
            .flatten()
            .filter(|sent| sent.turn == *turn);
        if let Some(sent) = sent {
            facts.input = Some(sent.input);
        }
        continuation(evidence(dispatch, facts), asked, go_on)
    }

    /// Throttling that one usage read proves to be a usage limit, as that.
    async fn confirmed(
        &self,
        instance: &AgentInstanceId,
        model: &ModelInUse,
        mut failure: Failure,
    ) -> Option<Failure> {
        let hit_provider = failure.limit.as_ref().map(|hit| hit.provider.clone());
        let account = self
            .runtime
            .account(instance, hit_provider.as_deref())
            .await
            .ok()?;
        let model_id = model.model_id.as_deref();
        let reading = self
            .runtime
            .confirm_limit(&account.binding, &account.provider, model_id);
        // One that doesn't come in time proves nothing.
        let Ok(Exhaustion::Exhausted { until }) =
            tokio::time::timeout(CONFIRM_TIMEOUT, reading).await
        else {
            return None;
        };
        let whole_account =
            usage_limits::is_exhausted(&account.binding, &account.provider, None).is_exhausted();
        let scope = match model_id {
            Some(model_id) if !whole_account => LimitScope::Model {
                model_id: model_id.to_owned(),
            },
            _ => LimitScope::Account,
        };
        failure.class = FailureClass::UsageLimit;
        failure.retryable = false;
        failure.reset_at = failure.reset_at.or(until);
        failure.limit = Some(LimitHit {
            kind: LimitKind::Window,
            scope,
            window_id: None,
            credential_binding: account.binding,
            provider: account.provider,
        });
        Some(failure)
    }

    /// The accounts of the source's kind, in the user's order; with
    /// `only_backups`, those that may stand in by themselves.
    async fn candidates(
        &self,
        source: &Source<'_>,
        tried: &HashSet<AgentInstanceId>,
        only_backups: bool,
    ) -> Result<Vec<Candidate>, String> {
        let kind = source.instance.kind();
        let listed = agent_instance_service::list(&self.conn, false)
            .await
            .map_err(|error| error.to_string())?;
        let mut candidates = Vec::new();
        for listed in listed {
            let stands_in = listed.id.kind() == kind
                && listed.id != *source.instance
                && listed.enabled
                && (listed.use_as_backup || !only_backups);
            if !stands_in {
                continue;
            }
            let tried = tried.contains(&listed.id);
            let account = match self
                .runtime
                .account(&listed.id, Some(source.provider))
                .await
            {
                Ok(account) => account,
                Err(error) => {
                    tracing::warn!(target: "codeg_lib::limit_relay::relay",
                        instance = %listed.id,
                        %error,
                        "usage limit: another account couldn't be looked at"
                    );
                    candidates.push(Candidate {
                        instance: listed.id,
                        same_account: false,
                        tried,
                        state: AccountState::Blocked,
                        provider_matches: true,
                        model: None,
                        exhaustion: Exhaustion::Unknown,
                        headroom: None,
                    });
                    continue;
                }
            };
            let model_id = source.model.model_id.as_deref();
            let same_account = usage_limits::same_account(source.binding, &account.binding);
            let provider_matches = kind != AgentType::Pi || account.provider == source.provider;
            // Nothing else about the account rules it out.
            let model = if !tried
                && !same_account
                && provider_matches
                && account.state == AccountState::Ready
            {
                matching_choice(source.model, &self.runtime.models(&listed.id).await)
            } else {
                None
            };
            candidates.push(Candidate {
                same_account,
                tried,
                state: account.state,
                provider_matches,
                model,
                exhaustion: usage_limits::is_exhausted(
                    &account.binding,
                    &account.provider,
                    model_id,
                ),
                headroom: usage_limits::headroom(&account.binding, &account.provider, model_id),
                instance: listed.id,
            });
        }
        Ok(candidates)
    }

    async fn switches_automatically(&self) -> bool {
        match agent_instance_service::auto_switch_on_limit(&self.conn).await {
            Ok(on) => on,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::limit_relay::relay",
                    %error,
                    "usage limit: the setting couldn't be read; not switching"
                );
                false
            }
        }
    }

    async fn subject(&self, conversation_id: i32) -> Result<Subject, String> {
        let row = conversation::Entity::find_by_id(conversation_id)
            .one(&self.conn)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("there is no conversation {conversation_id}"))?;
        let instance = stored_instance(&row.agent_type, row.agent_instance.as_deref())
            .ok_or_else(|| format!("conversation {conversation_id} has no known agent"))?;
        Ok(Subject {
            instance,
            pinned: row.instance_pinned,
            archived: row.deleted_at.is_some(),
        })
    }

    // ── Episodes ────────────────────────────────────────────────────────

    /// Read the conversation's episode, when it is in one.
    fn read<R>(&self, conversation_id: i32, read: impl FnOnce(&Episode) -> R) -> Option<R> {
        self.conversations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&conversation_id)
            .map(read)
    }

    /// Change the conversation's episode, starting one if there is none.
    fn edit<R>(&self, conversation_id: i32, edit: impl FnOnce(&mut Episode) -> R) -> R {
        let mut conversations = self
            .conversations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        edit(conversations.entry(conversation_id).or_default())
    }

    /// The relay takes the attempt `turn` on; `false` when it had already.
    fn take_on(&self, conversation_id: i32, turn: &TurnRef) -> bool {
        self.edit(conversation_id, |episode| {
            episode.handled_at = self.clock.fetch_add(1, Ordering::SeqCst) + 1;
            episode.handled.insert(turn.clone())
        })
    }

    fn gate(&self, conversation_id: i32) -> Arc<tokio::sync::Mutex<()>> {
        self.edit(conversation_id, |episode| Arc::clone(&episode.gate))
    }

    /// No conversation is in an episode.
    fn is_idle(&self) -> bool {
        self.conversations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    /// A turn of `connection` settled when the clock stood at `settled_at`: a
    /// relay's status goes away with it, and a success ends the episode, also
    /// when the connection is gone by now. Nothing when the relay took a later
    /// attempt on since: what there is to clean up is that one's.
    async fn after_turn(&self, connection: &Connection, settled_at: u64, succeeded: bool) {
        let live = self.runtime.conversation_on(&connection.id).await;
        let known = connection.conversation.get().copied();
        let Some(conversation_id) = live.as_ref().map(|live| live.conversation_id).or(known)
        else {
            return;
        };
        let Some(gate) = self.read(conversation_id, |episode| Arc::clone(&episode.gate)) else {
            return;
        };
        let _alone = gate.lock().await;
        let later = self.read(conversation_id, |episode| episode.handled_at > settled_at);
        if later != Some(false) {
            return;
        }
        match &live {
            Some(live) => self.clear_status(live),
            // Nobody is shown it any more.
            None => self.edit(conversation_id, |episode| episode.status_shown = false),
        }
        if !succeeded {
            return;
        }
        let mut conversations = self
            .conversations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(episode) = conversations.get_mut(&conversation_id) {
            // The map's and this one's; a third is someone waiting at it.
            if Arc::strong_count(&episode.gate) > 2 {
                *episode = Episode {
                    gate: Arc::clone(&gate),
                    ..Episode::default()
                };
            } else {
                conversations.remove(&conversation_id);
            }
        }
    }
}

/// Where a usage limit struck.
struct Source<'a> {
    instance: &'a AgentInstanceId,
    binding: &'a CredentialBinding,
    provider: &'a str,
    model: &'a ModelInUse,
}

/// One move of a failed turn ([`LimitRelay::carry_on`]).
struct Work<'a> {
    live: &'a LiveConversation,
    turns: &'a Arc<TurnController>,
    turn: &'a TurnRef,
    /// What the message that failed was dispatched as.
    op_id: Option<String>,
    from: &'a AgentInstanceId,
    to: &'a AgentInstanceId,
    /// The model value the session opens with.
    model: Option<String>,
    /// The model's id, for the notice.
    model_id: Option<String>,
    failure: Failure,
    reason: MoveReason,
}

/// Ends the turn when a relay's task goes away before it decided (a panic, the
/// runtime shutting down): nothing else would.
struct Unfinished {
    turns: Weak<TurnController>,
    turn: TurnRef,
    armed: bool,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some(turns) = self.turns.upgrade().filter(|_| self.armed) {
            turns.abandon_relay(&self.turn);
        }
    }
}

/// A connection the relay is attached to.
struct Connection {
    id: String,
    /// The conversation it hosts, remembered at its first limit: its last turn
    /// may settle as the connection goes.
    conversation: OnceLock<i32>,
    /// One of its turns settled: a wait for a reset may be over.
    settled: Notify,
}

/// A connection's [`LimitRelayHook`] ([`LimitRelay::attach`]). The controller
/// calls it while it delivers, so all it does is start a task.
pub struct ConnectionRelay {
    relay: Arc<LimitRelay>,
    connection: Arc<Connection>,
    /// The controller holds this hook.
    turns: Weak<TurnController>,
    tasks: Handle,
}

impl LimitRelayHook for ConnectionRelay {
    fn usage_limit(&self, turn: &TurnRef, failure: &Failure, phase: LimitPhase) {
        let relay = Arc::clone(&self.relay);
        let connection = Arc::clone(&self.connection);
        let turns = Weak::clone(&self.turns);
        let (turn, failure) = (turn.clone(), failure.clone());
        self.tasks.spawn(async move {
            relay
                .on_limit(&connection, &turns, turn, failure, phase)
                .await;
        });
    }

    fn settled(&self, record: &TerminalRecord) {
        self.connection.settled.notify_waiters();
        let failure = record.outcome.failure.as_ref();
        if let Some(failure) = failure.filter(|failure| failure.history_incompatible) {
            let relay = Arc::clone(&self.relay);
            let connection = Arc::clone(&self.connection);
            let (turn, failure) = (record.turn.clone(), failure.clone());
            self.tasks.spawn(async move {
                relay.first_turn_failed(&connection, &turn, &failure).await;
            });
        }
        if self.relay.is_idle() {
            return;
        }
        let succeeded = record.outcome.stop_reason == StopReason::EndTurn
            && record.outcome.failure.is_none();
        // Read here, as the turn settles: a later one's limit comes after.
        let settled_at = self.relay.clock.load(Ordering::SeqCst);
        let relay = Arc::clone(&self.relay);
        let connection = Arc::clone(&self.connection);
        self.tasks.spawn(async move {
            relay.after_turn(&connection, settled_at, succeeded).await;
        });
    }
}

/// `turn`, while it is open and a relay's to go on with.
fn held_turn(turns: &TurnController, turn: &TurnRef) -> Option<OpenTurn> {
    let open = turns.status().open?;
    (open.turn == *turn && open.deferred.is_some()).then_some(open)
}

/// Begin `turn`'s next attempt: a relay's own only while it still holds the
/// turn, the user's also after its end went out.
fn next_attempt(
    turns: &TurnController,
    turn: &TurnRef,
    op_id: &str,
    reason: MoveReason,
) -> Option<TurnRef> {
    if reason == MoveReason::UsageLimitAuto {
        turns.begin_relayed_attempt(turn, Some(op_id))
    } else {
        turns.begin_attempt(turn, Some(op_id))
    }
}

/// `outcome`, or the later evidence that settles it: a fresh session's move
/// commits only on `Accepted`, and most agents confirm a prompt after the call
/// that sent it returned.
pub(crate) async fn delivered(
    turns: &TurnController,
    turn: &TurnRef,
    op_id: &str,
    mut outcome: DispatchOutcome,
) -> DispatchOutcome {
    let deadline = tokio::time::Instant::now() + DELIVERY_WAIT;
    while matches!(outcome, DispatchOutcome::Admitted | DispatchOutcome::Unknown)
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(DELIVERY_POLL).await;
        let status = turns.status();
        let running = status.open.filter(|open| open.turn == *turn);
        // A deferred turn's session says nothing more.
        let over = !running
            .as_ref()
            .is_some_and(|open| open.deferred.is_none());
        let record = running.and_then(|open| open.dispatch).or_else(|| {
            status
                .last_terminal
                .filter(|last| last.turn == *turn)
                .and_then(|last| last.dispatch)
        });
        if let Some(latest) = record
            .filter(|record| record.op_id == op_id)
            .and_then(|record| record.outcome)
        {
            outcome = latest;
        }
        if over {
            break;
        }
    }
    outcome
}

/// The usage limit an account is known to be at, for a launch that isn't
/// started. It names no `LimitHit`: this is the latch speaking, not a new hit,
/// and recording it as one would keep the latch closed.
fn latched_failure(until: Option<DateTime<Utc>>) -> Failure {
    let message = match until {
        Some(reset) => format!(
            "This account has reached its usage limit. It resets at {}.",
            reset.to_rfc3339()
        ),
        None => "This account has reached its usage limit.".to_owned(),
    };
    let mut failure = Failure::new(FailureClass::UsageLimit, message);
    failure.native_code = Some(LATCHED_USAGE_LIMIT.to_owned());
    failure.reset_at = until;
    failure
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn actor(live: &LiveConversation) -> MoveActor {
    if live.unattended {
        MoveActor::Unattended
    } else {
        MoveActor::Interactive
    }
}

fn move_failed(error: impl ToString) -> NotSwitched {
    NotSwitched::MoveFailed {
        error: error.to_string(),
    }
}

fn failed_move(error: impl ToString) -> MoveError {
    MoveError::Failed {
        message: error.to_string(),
    }
}

fn patch(live: &LiveConversation, patch: SessionPatch) {
    (live.publish)(AgentEvent::SessionPatch {
        patch: Box::new(patch),
    });
}

fn notify(
    live: &LiveConversation,
    turn: Option<&TurnRef>,
    severity: NoticeSeverity,
    code: Option<NoticeCode>,
    text: String,
    params: BTreeMap<String, String>,
) {
    (live.publish)(AgentEvent::ItemUpsert {
        item: Item {
            id: ItemId::new(format!("codeg:relay:{}", new_id())),
            turn_id: turn.map(|turn| turn.turn_id.clone()),
            parent_id: None,
            status: ItemStatus::Completed,
            at: Some(Utc::now()),
            body: ItemBody::Notice {
                severity,
                text,
                detail: None,
                code,
                params,
            },
        },
    });
}

/// The "switched" notice, and what the move ended on the way.
pub(crate) fn tell_switched(
    live: &LiveConversation,
    turn: Option<&TurnRef>,
    from: &AgentInstanceId,
    to: &AgentInstanceId,
    model_id: Option<String>,
    failure: &Failure,
    outcome: &MoveOutcome,
) {
    let mut params = BTreeMap::from([
        ("from".to_owned(), from.to_string()),
        ("to".to_owned(), to.to_string()),
    ]);
    if let Some(window) = failure.limit.as_ref().and_then(|hit| hit.window_id.clone()) {
        params.insert("window".to_owned(), window);
    }
    if let Some(reset) = failure.reset_at {
        params.insert("resets_at".to_owned(), reset.to_rfc3339());
    }
    let mut text = format!("{from} reached its usage limit. This conversation continues on {to}");
    if let Some(model) = model_id {
        text.push_str(&format!(" with {model}"));
        params.insert("model".to_owned(), model);
    }
    text.push('.');
    notify(
        live,
        turn,
        NoticeSeverity::Info,
        Some(NoticeCode::AccountSwitched),
        text,
        params,
    );
    if outcome.withdrawn_requests > 0 {
        let count = outcome.withdrawn_requests.to_string();
        notify(
            live,
            turn,
            NoticeSeverity::Info,
            Some(NoticeCode::RequestsWithdrawn),
            format!("{count} open requests were withdrawn by the switch."),
            BTreeMap::from([("count".to_owned(), count)]),
        );
    }
    if !outcome.stopped_tasks.is_empty() {
        let tasks = outcome.stopped_tasks.join("\n");
        notify(
            live,
            turn,
            NoticeSeverity::Info,
            Some(NoticeCode::BackgroundWorkStopped),
            format!("Background work was stopped by the switch:\n{tasks}"),
            BTreeMap::from([("tasks".to_owned(), tasks)]),
        );
    }
}
