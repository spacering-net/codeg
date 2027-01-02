//! The one way to change a conversation's source: by hand, by the rules, by an
//! answer to a stop. It plans how the conversation goes on ([`crate::moves`]),
//! carries over what goes along, and writes the source and the reason once
//! that worked. Until then, and after anything that fails, the conversation is
//! where it was.

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentInstanceId, AgentOption, AgentSwitchOptions, Carried, Failure, HandoffReason, Ineligible,
    LastRoute, MoveActor, MoveError, MoveOutcome, MovePlan, MoveReason, OutReason, PickOutcome,
    PickReason, RefuseReason, SwitchOption, SwitchStart,
};
use futures::future::join_all;

use super::before;
use super::picker::{self, ModelsThere, Standing};
use super::{announce, announce_conversation_source, route};
use crate::acp::account_moves::{
    drop_mode, opens_by_itself, source_of, tell_not_whole, AccountMoves, ModelGoes, ModelNow, OneLook,
    MODEL_OPTION,
};
use crate::acp::connection::session_host::SessionHost;
use crate::acp::manager::ConnectionManager;
use crate::acp::registry;
use crate::acp::selection::selection_snapshot;
use crate::agents::catalog::{self, PermissionLevel};
use crate::app_error::AppCommandError;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::{
    agent_instance_service, agent_setting_service, conversation_service, conversation_stop_service,
};
use crate::driver::TurnRef;
use crate::models::agent::AgentType;
use crate::models::ConversationSelection;
use crate::moves::{self, MoveOpts, OnModel};

/// A change of a conversation's source.
#[derive(Debug, Clone)]
pub struct SwitchRequest {
    pub conversation_id: i32,
    /// The one in use: its session is opened again on what the source is now.
    pub to: AgentInstanceId,
    /// The model to go on with, a value of `to`'s; a session that doesn't take
    /// it is a failed switch. `None`: the conversation's own where `to` has
    /// it, else the one `to` uses instead.
    pub model: Option<String>,
    pub reason: PickReason,
    /// The held turn that goes on there; it stays open. `None`: between turns.
    pub expected_turn: Option<TurnRef>,
    /// What a new session is told first, behind the conversation. With
    /// `expected_turn` it is sent right away, as the next attempt of the held
    /// turn; without, the caller sends it next. Another agent is always sent it
    /// by the switch, which is only over when the agent has it
    /// (`AccountMoves::hand`). `None`: the conversation's next message isn't
    /// known yet.
    pub first_message: Option<Vec<PromptInputBlock>>,
    /// The id `first_message` is sent under.
    pub first_message_id: Option<String>,
    /// What the user wrote, where an extension made `first_message` of it for
    /// another agent.
    pub first_written: Option<Vec<PromptInputBlock>>,
    /// Stop the background work still running, instead of refusing for it.
    pub stop_background: bool,
    /// What ended the turn that goes on there; by hand, the answer to its stop.
    pub failure: Option<Failure>,
    /// The owner label of the connection that has to be opened when nobody has
    /// the conversation open. `None`: no window's, and nobody's work.
    pub owner: Option<String>,
    /// What another agent starts with.
    pub start: SwitchStart,
    /// What was picked for the next message (`Some(None)`: nothing) when the
    /// switch was decided on: once something else is, it is
    /// [`SwitchError::Stale`]. `None`: it goes there whatever is picked.
    pub goes_by: Option<Option<NextSource>>,
    /// Copy the whole conversation to `to`, where that keeps its sessions in
    /// another folder and it can be done ([`MoveOpts::keep_all`]).
    pub keep_all: bool,
}

impl SwitchRequest {
    /// Between turns, on the conversation's own model where `to` has it, and
    /// not while background work runs.
    pub(crate) fn new(conversation_id: i32, to: AgentInstanceId, reason: PickReason) -> Self {
        Self {
            conversation_id,
            to,
            model: None,
            reason,
            expected_turn: None,
            first_message: None,
            first_message_id: None,
            first_written: None,
            stop_background: false,
            failure: None,
            owner: None,
            start: SwitchStart::default(),
            goes_by: None,
            keep_all: false,
        }
    }
}

/// The conversation goes on with `to`: the next message goes out there, also
/// when nobody has the conversation open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switched {
    pub carried: Carried,
    /// The model it was opened with, `to`'s value; `None`: `to`'s own default.
    pub model: Option<String>,
    /// The background work that was stopped for it.
    pub stopped_tasks: Vec<String>,
}

/// Why the conversation is still where it was.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SwitchError {
    #[error("background work is still running: {}", tasks.join(", "))]
    Busy { tasks: Vec<String> },
    #[error("a turn is running in this conversation")]
    TurnRunning,
    /// The user has to answer something before its session opens.
    #[error("the agent waits for an answer before it starts")]
    NotOpen,
    /// `to` can't be used.
    #[error("the connection {}", before::gone(.0))]
    Gone(OutReason),
    /// Something else happened to the conversation meanwhile.
    #[error("the conversation went on meanwhile")]
    Stale,
    /// Another agent started in `mode`, which isn't known to ask at least as
    /// much as the one before did, and nobody agreed to that. `None`: it
    /// doesn't say which one it is in.
    #[error("{}", mode_not_agreed(.mode.as_deref()))]
    Mode { mode: Option<String> },
    #[error("{message}")]
    Failed {
        message: String,
        /// What the agent answered to the first message.
        failure: Option<Box<Failure>>,
        /// The agent may have got the first message.
        sent: bool,
    },
}

fn mode_not_agreed(mode: Option<&str>) -> String {
    match mode {
        Some(mode) => format!(
            "the agent starts in the mode {mode}, which may do more without asking than the one \
             before"
        ),
        None => "the agent doesn't say what it does without asking".to_owned(),
    }
}

/// Whether going on with `to` takes the conversation, which goes on with `on`
/// now, to another agent or back from one: that ends its connection.
pub(crate) fn changes_agent(
    row: &conversation::Model,
    on: &AgentInstanceId,
    to: &AgentInstanceId,
) -> bool {
    on.kind() != to.kind() || row.agent_type != to.kind().as_wire()
}

/// Change a conversation's source. Never ends a stop itself: who sends the
/// conversation a message calls [`super::stops::give_way`] before.
#[codeg_macros::boxed_async]
pub async fn switch(
    manager: &ConnectionManager,
    request: SwitchRequest,
) -> Result<Switched, SwitchError> {
    match manager.moves() {
        Some(moves) => to_its_end(async move { moves.switch(request).await }).await,
        None => Err(SwitchError::not_yet()),
    }
}

/// Run `change` on a task of its own: whoever asked for it may go away in the
/// middle, and none is left half done.
async fn to_its_end<T: Send + 'static>(
    change: impl Future<Output = Result<T, SwitchError>> + Send + 'static,
) -> Result<T, SwitchError> {
    tokio::spawn(change).await.unwrap_or_else(|error| {
        // Nobody can say how far it got.
        Err(SwitchError::Failed {
            message: error.to_string(),
            failure: None,
            sent: true,
        })
    })
}

/// The conversation can't go on with the session it has where it is: a new one
/// there is told it as text. `None`: it is in one that was, and there is nothing
/// else to try. `stop_background` as in a [`SwitchRequest`].
#[codeg_macros::boxed_async]
pub async fn carry_less(
    manager: &ConnectionManager,
    conversation_id: i32,
    turn: Option<TurnRef>,
    first_message: Option<Vec<PromptInputBlock>>,
    failure: Option<Failure>,
    stop_background: bool,
) -> Result<Option<Switched>, SwitchError> {
    match manager.moves() {
        Some(moves) => {
            let change = async move {
                moves
                    .carry_less(conversation_id, turn, first_message, failure, stop_background)
                    .await
            };
            to_its_end(change).await
        }
        None => Err(SwitchError::not_yet()),
    }
}

/// The mode an agent of `kind` works in for the conversation `parent_id`: the
/// one that does the most without asking, but no more than its own agent may
/// now. While that one asks for everything there is none, and the agent starts
/// as it does by itself; with `even_then`, one that asks too.
pub(crate) async fn mode_like(
    manager: &ConnectionManager,
    parent_id: i32,
    kind: AgentType,
    even_then: bool,
) -> Option<String> {
    let level = level_of(manager, parent_id).await?;
    if level == PermissionLevel::Ask && !even_then {
        return None;
    }
    Some(catalog::record(kind)?.mode_within(level)?.to_owned())
}

/// Whether the agent of the conversation `parent_id` may do everything, as the
/// user picked, and one of `kind` has no modes to follow it in: Codeg allows
/// then what it asks about (`collab::stand_in`).
pub(crate) async fn may_do_all(
    manager: &ConnectionManager,
    parent_id: i32,
    kind: AgentType,
) -> bool {
    let has_modes = catalog::record(kind).is_some_and(|record| {
        !record.permission_modes.is_empty() || record.full_access_option.is_some()
    });
    !has_modes && level_of(manager, parent_id).await == Some(PermissionLevel::Full)
}

/// How much the agent of `conversation_id` may do without asking now.
async fn level_of(manager: &ConnectionManager, conversation_id: i32) -> Option<PermissionLevel> {
    let moves = manager.moves()?;
    let row = moves.row(conversation_id).await.ok()?;
    let on = moves.in_use(&row).await.ok()?;
    Some(moves.level_now(&row, &on).await)
}

/// How the conversation would go on with each of `targets`: what the menu and
/// the card show is what [`switch`] then does.
#[codeg_macros::boxed_async]
pub async fn options(
    manager: &ConnectionManager,
    conversation_id: i32,
    targets: &[AgentInstanceId],
) -> Result<Vec<SwitchOption>, AppCommandError> {
    match manager.moves() {
        Some(moves) => moves.options(conversation_id, targets).await,
        None => Ok(Vec::new()),
    }
}

/// How the conversation would go on with each other agent that is turned on.
/// Starts nothing.
#[codeg_macros::boxed_async]
pub async fn agent_options(
    manager: &ConnectionManager,
    conversation_id: i32,
) -> Result<AgentSwitchOptions, AppCommandError> {
    match manager.moves() {
        Some(moves) => moves.agent_options(conversation_id).await,
        None => Ok(AgentSwitchOptions::default()),
    }
}

/// The model a conversation runs on, on other sources.
pub struct ConversationModel {
    conversation_id: i32,
    moves: Option<Arc<AccountMoves>>,
}

/// For [`super::picker::go_on_from`].
pub fn models_there(manager: &ConnectionManager, conversation_id: i32) -> ConversationModel {
    ConversationModel {
        conversation_id,
        moves: manager.moves(),
    }
}

#[async_trait]
impl ModelsThere for ConversationModel {
    async fn same_model(&self, instance: &AgentInstanceId) -> Option<String> {
        let moves = self.moves.as_ref()?;
        let row = moves.row(self.conversation_id).await.ok()?;
        let on = moves.in_use(&row).await.ok()?;
        let now = moves.model_now(row.id, &on).await;
        let goes = moves.model_on(row.id, &now, instance).await;
        goes.same.then(|| goes.value.unwrap_or_default())
    }
}

impl SwitchError {
    fn not_yet() -> Self {
        Self::failed("Codeg is still starting up")
    }

    pub(crate) fn failed(message: impl ToString) -> Self {
        Self::Failed {
            message: message.to_string(),
            failure: None,
            sent: false,
        }
    }
}

impl From<MoveError> for SwitchError {
    fn from(error: MoveError) -> Self {
        let reason = match error {
            MoveError::Ineligible { reason }
            | MoveError::Refused {
                reason: RefuseReason::Ineligible { reason },
            } => reason,
            MoveError::Refused { reason } => {
                return Self::failed(match reason {
                    RefuseReason::TargetNotReady => "the connection can't start a session now",
                    RefuseReason::DifferentKind => "the connection is another agent's",
                    RefuseReason::NoHistory => {
                        "nothing of the conversation was found to go on with"
                    }
                    _ => "the conversation can't go on there",
                })
            }
            MoveError::Stale => return Self::Stale,
            MoveError::Failed { message } => return Self::failed(message),
            MoveError::NotTaken { ref failure, sent } => {
                return Self::Failed {
                    message: error.to_string(),
                    failure: failure.clone(),
                    sent,
                }
            }
        };
        match reason {
            Ineligible::TurnRunning | Ineligible::PendingRequests => Self::TurnRunning,
            Ineligible::BackgroundWork { tasks } => Self::Busy { tasks },
            Ineligible::DelegatedChild => {
                Self::failed("a subagent's conversation goes with its parent")
            }
            Ineligible::Pinned => Self::failed("the conversation isn't switched automatically"),
            Ineligible::Archived => Self::failed("the conversation is archived"),
            _ => Self::failed("the conversation can't be switched now"),
        }
    }
}

/// What a conversation starts with on another agent.
struct Begins {
    /// The agent's value; `None`: whatever it starts new sessions with.
    model: Option<String>,
    /// Without a mode: none is known that does no more without asking.
    start: SwitchStart,
}

/// How much the user lets an agent of `kind` do without asking, where they set
/// that for the switch. A mode nobody knows the level of speaks for itself only.
fn level_set(kind: AgentType, start: &SwitchStart) -> Option<PermissionLevel> {
    let mode = start.mode.as_deref();
    catalog::record(kind)
        .and_then(|record| record.level_in(mode, &start.options))
        .or(mode.map(|_| PermissionLevel::Ask))
}

/// Whether the conversation of `row` may come back to its agent, in the mode it
/// was left in, from another one that does `level` without asking: that is to be
/// no more than there, unless the user said that any will do.
fn may_come_back(
    row: &conversation::Model,
    start: &SwitchStart,
    level: PermissionLevel,
) -> Result<(), SwitchError> {
    if level == PermissionLevel::Full || start.unlisted_ok {
        return Ok(());
    }
    let left = ConversationSelection::parse(row.selector_state.as_deref())
        .unwrap_or_default()
        .in_force();
    let does = catalog::record(source_of(row)?.kind())
        .and_then(|record| record.level_in(left.mode_id.as_deref(), &left.config_values));
    match does {
        Some(does) if does <= level => Ok(()),
        _ => Err(SwitchError::Mode { mode: left.mode_id }),
    }
}

/// How the conversation goes on by `plan`; `None`: it can't.
fn carried_in(plan: &MovePlan) -> Option<Carried> {
    match plan {
        MovePlan::ResumeInGroup | MovePlan::CopyThenResume => Some(Carried::Native),
        MovePlan::FreshWithHandoff { .. } => Some(Carried::Recent),
        MovePlan::ResumeWithHandoff { .. } => Some(Carried::SinceThen),
        _ => None,
    }
}

impl AccountMoves {
    /// The source the conversation goes on with: the one a new session of it
    /// waits on, else its row's.
    pub(crate) async fn in_use(
        &self,
        row: &conversation::Model,
    ) -> Result<AgentInstanceId, MoveError> {
        match moves::waiting_handoff(&self.db.conn, row.id).await? {
            Some(waiting) => Ok(waiting),
            None => source_of(row),
        }
    }

    /// Whether `on`, the source the conversation is on, leads somewhere else
    /// now than its last turn went.
    pub(crate) async fn leads_elsewhere(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
    ) -> bool {
        match self.route(on).await {
            Some(now) => self.went_elsewhere(conversation_id, on, &now).await,
            None => false,
        }
    }

    /// Whether the conversation's last turn, on `on`, went somewhere else than
    /// `now`, where that leads.
    async fn went_elsewhere(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
        now: &LastRoute,
    ) -> bool {
        if let Some(last) = self.last_route(conversation_id).await {
            return route::leads_elsewhere(on, &last, now);
        }
        if on.is_default() && on.kind() == AgentType::Codex {
            // From before that was written down: its files name the provider.
            return self.wrote_elsewhere(conversation_id, on).await;
        }
        match self.hosting(conversation_id).await {
            Some((_, host)) if host.launch().instance == *on => host
                .route()
                .is_some_and(|last| route::leads_elsewhere(on, &last, now)),
            _ => false,
        }
    }

    /// Whether the conversation, which nobody has open, had its last turn
    /// somewhere else than `now`, where `on` leads.
    pub(crate) async fn comes_from_elsewhere(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
        now: Option<&LastRoute>,
    ) -> bool {
        match self.last_route(conversation_id).await {
            Some(last) => now.is_some_and(|now| route::leads_elsewhere(on, &last, now)),
            // A move forgets it, until the next message.
            None => moves::moved_away_last(&self.db.conn, conversation_id)
                .await
                .unwrap_or(false),
        }
    }

    /// Where the conversation's last turn went, when that was written down.
    async fn last_route(&self, conversation_id: i32) -> Option<LastRoute> {
        let row = conversation_source_service::get(&self.db.conn, conversation_id).await;
        conversation_source_service::last_route_of(&row.ok()??)
    }

    /// Whether `on` leads somewhere else now, or has another key, than when
    /// the session of `host` was opened on it. One that had no message yet is
    /// told by that alone.
    pub(crate) async fn is_outdated(&self, host: &SessionHost, on: &AgentInstanceId) -> bool {
        let (then, now) = (host.route(), self.route(on).await);
        then.zip(now)
            .is_some_and(|(then, now)| route::is_outdated(on, &then, &now))
    }

    /// Whether the conversation, whose session `host` has, is to be opened
    /// again on `on` before its next message.
    pub(crate) async fn opens_again(
        &self,
        conversation_id: i32,
        host: &SessionHost,
        on: &AgentInstanceId,
    ) -> bool {
        let Some(now) = self.route(on).await else {
            return false;
        };
        host.route()
            .is_some_and(|then| route::is_outdated(on, &then, &now))
            || self.went_elsewhere(conversation_id, on, &now).await
    }

    /// Whether a Codex session doesn't open on what `on` is now: by its own files
    /// it was started with another provider.
    pub(crate) async fn wrote_elsewhere(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
    ) -> bool {
        let plan = moves::move_plan(&self.db.conn, self, conversation_id, on).await;
        matches!(
            plan,
            Ok(MovePlan::FreshWithHandoff { why } | MovePlan::ResumeWithHandoff { why })
                if why == HandoffReason::ProviderMismatch
        )
    }

    async fn switch(&self, request: SwitchRequest) -> Result<Switched, SwitchError> {
        let SwitchRequest {
            conversation_id,
            to,
            model,
            reason,
            expected_turn,
            first_message,
            first_message_id,
            first_written,
            stop_background,
            failure,
            owner,
            start,
            goes_by,
            keep_all,
        } = request;
        let conn = &self.db.conn;
        let row = self.row(conversation_id).await?;
        let on = source_of(&row)?;
        let in_use = self.in_use(&row).await?;
        let leaves = changes_agent(&row, &in_use, &to);
        let mut unopened = None;
        if let Some((live, host)) = self.hosting(conversation_id).await {
            // Its model is the session's own only from then on. One that hasn't
            // opened can't let go of anything: what asked would wait for the
            // answer it waits for, and the conversation with it.
            let opened = opens_by_itself(&host).await;
            if !opened && host.shell().close_cause().is_none() {
                if !leaves {
                    return Err(SwitchError::NotOpen);
                }
                unopened = Some((live, host));
            }
        }
        self.can_take(&to, Some(row.folder_id)).await?;

        let same = to == on;
        let another = leaves && !same;
        let changed = same && self.leads_elsewhere(conversation_id, &on).await;
        let now = self.model_now(conversation_id, &in_use).await;
        let picked = model.filter(|model| !model.is_empty());
        // How much its agent does without asking, and may do there.
        let level = if leaves {
            self.level_now(&row, &in_use).await
        } else {
            PermissionLevel::Ask
        };
        let set = level_set(to.kind(), &start);
        if leaves && same && set.is_none() {
            may_come_back(&row, &start, level)?;
        }
        let may = set.unwrap_or(level);
        let mut start = start;
        let goes = if same && !changed {
            None
        } else if another {
            // It has models of its own.
            let begins = self.begins_there(conversation_id, &to, level, start).await;
            let begins = begins.map_err(SwitchError::failed)?;
            start = begins.start;
            Some(ModelGoes {
                value: begins.model,
                same: false,
            })
        } else {
            Some(self.model_on(conversation_id, &now, &to).await)
        };
        // Its own model as `to` has it.
        let kept = match &goes {
            Some(goes) => goes.value.clone().filter(|_| goes.same),
            None => now.value.clone(),
        };
        let on_model = match (&picked, goes) {
            (Some(model), _) => OnModel::Only(model.clone()),
            (None, Some(goes)) => OnModel::Choice(goes.value),
            (None, None) => OnModel::AsItWas,
        };
        let opened = on_model.value().map(str::to_owned);
        let as_it_was = on_model == OnModel::AsItWas;
        let (move_reason, because) = match &reason {
            _ if changed => (MoveReason::SourceChanged, None),
            _ if same => (MoveReason::Reopened, None),
            PickReason::Switched { because, .. } => (MoveReason::Switched, Some(*because)),
            PickReason::WentBack { .. } => (MoveReason::WentBack, None),
            _ if failure.is_some() => {
                (MoveReason::Answered, self.stopped_by(conversation_id).await)
            }
            _ => (MoveReason::Manual, None),
        };
        let open = self.hosting(conversation_id).await.map(|(_, host)| host);
        let actor = match &open {
            Some(host) if host.unattended() => MoveActor::Unattended,
            _ => MoveActor::Interactive,
        };
        let outdated = match &open {
            Some(host) if in_use == to && host.is_moving() => self.is_outdated(host, &to).await,
            _ => false,
        };
        let next = if reason.by_hand() {
            self.next(conversation_id).await
        } else {
            None
        };

        let opts = MoveOpts {
            actor,
            expected_turn,
            stop_background,
            first_message,
            first_message_id,
            first_written,
            outdated,
            because,
            failure,
            from_model: now.value,
            other_model: opened.clone().filter(|model| kept.as_ref() != Some(model)),
            model: on_model,
            start,
            goes_by,
            owner,
            keep_all,
            ..MoveOpts::new(move_reason)
        };
        let outcome = if leaves {
            self.change_agent(&row, &to, may, unopened, opts).await?
        } else {
            moves::continue_under(conn, self, conversation_id, &to, opts).await?
        };

        if !same {
            self.may_go_back(conversation_id);
        }
        if reason.by_hand() {
            let kept = if leaves {
                // The move has seen to what it went by. Anything else was picked
                // since, or is for a message of the user's.
                Ok(())
            } else if outcome.pending {
                // It is on it once the next message went out there. The pick
                // outlives the connection that waits for that.
                let pick = NextSource::new(to.clone(), picked);
                conversation_source_service::set_next(conn, conversation_id, Some(&pick)).await
            } else if let Some(next) = next {
                conversation_source_service::clear_next(conn, conversation_id, &next)
                    .await
                    .map(drop)
            } else {
                Ok(())
            };
            let chosen = agent_instance_service::mark_chosen(conn, &to, Utc::now()).await;
            for error in [kept.err(), chosen.err()].into_iter().flatten() {
                tracing::warn!(target: "codeg_lib::sources::switch",
                    conversation_id, %to, %error, "what was picked wasn't written down");
            }
            announce(&self.emitter, to.kind());
        }
        if !as_it_was && self.hosting(conversation_id).await.is_none() {
            self.save_model(conversation_id, opened.as_deref()).await;
        }
        if outcome.not_whole {
            if let Some((_, host)) = self.hosting(conversation_id).await {
                tell_not_whole(&host, &to);
            }
        }
        announce_conversation_source(&self.emitter, conversation_id);
        Ok(self.switched(conversation_id, outcome, opened).await)
    }

    /// Whether `to` can be used in the folder at all.
    pub(crate) async fn can_take(
        &self,
        to: &AgentInstanceId,
        folder_id: Option<i32>,
    ) -> Result<(), SwitchError> {
        let gone = picker::gone(&self.db, &self.data_dir, to, folder_id).await;
        if let Some(because) = gone.map_err(SwitchError::failed)? {
            return Err(SwitchError::Gone(because));
        }
        if self.accounts.readiness(to) == Standing::SignedOut {
            return Err(SwitchError::Gone(OutReason::SignedOut));
        }
        Ok(())
    }

    async fn carry_less(
        &self,
        conversation_id: i32,
        turn: Option<TurnRef>,
        first_message: Option<Vec<PromptInputBlock>>,
        failure: Option<Failure>,
        stop_background: bool,
    ) -> Result<Option<Switched>, SwitchError> {
        let opts = MoveOpts {
            expected_turn: turn,
            stop_background,
            first_message,
            failure,
            ..MoveOpts::new(MoveReason::HistoryRefused)
        };
        let outcome = moves::start_over(&self.db.conn, self, conversation_id, opts).await?;
        Ok(match outcome {
            Some(outcome) => Some(self.switched(conversation_id, outcome, None).await),
            None => None,
        })
    }

    /// What `outcome` came to, opened with `model` where nobody has the
    /// conversation open to say. An open one's next turn goes where its new
    /// session was opened.
    async fn switched(
        &self,
        conversation_id: i32,
        outcome: MoveOutcome,
        model: Option<String>,
    ) -> Switched {
        let open = self.hosting(conversation_id).await;
        if let Some((_, host)) = open.as_ref().filter(|_| !outcome.pending) {
            self.note_route(conversation_id, host).await;
        }
        Switched {
            carried: moves::carried_by(outcome.method),
            model: open.and_then(|(_, host)| host.model_value()).or(model),
            stopped_tasks: outcome.stopped_tasks,
        }
    }

    /// The source picked for the conversation's next message.
    pub(crate) async fn next(&self, conversation_id: i32) -> Option<NextSource> {
        let row = conversation_source_service::get(&self.db.conn, conversation_id).await;
        conversation_source_service::next_of(&row.ok()??)
    }

    /// What was the matter with the source the conversation stopped on.
    async fn stopped_by(&self, conversation_id: i32) -> Option<OutReason> {
        let stop = conversation_stop_service::get(&self.db.conn, conversation_id).await;
        Some(conversation_stop_service::reason_of(&stop.ok()??))
    }

    /// Whoever opens the conversation next opens it with `model`; `None`: the
    /// one its source starts new sessions with.
    async fn save_model(&self, conversation_id: i32, model: Option<&str>) {
        let conn = &self.db.conn;
        let saved = async {
            let saved = conversation_service::get_selector_state(conn, conversation_id).await?;
            if saved.is_none() && model.is_none() {
                return Ok(false);
            }
            let mut saved = saved.unwrap_or_default();
            // The one its last session came to by itself.
            saved.unchosen.remove(MODEL_OPTION);
            match model {
                Some(model) => {
                    saved
                        .config_values
                        .insert(MODEL_OPTION.to_owned(), model.to_owned());
                }
                None => {
                    saved.config_values.remove(MODEL_OPTION);
                }
            }
            conversation_service::set_selector_state(conn, conversation_id, &saved).await
        };
        if let Err(error) = saved.await {
            tracing::warn!(target: "codeg_lib::sources::switch",
                conversation_id, %error, "the conversation's model wasn't saved");
        }
    }

    /// How much the conversation's agent does without asking, on `on`: in the
    /// mode picked for the next message, else the one it is in. One nobody can
    /// tell counts as asking, and so does one that asks nothing which the user
    /// didn't pick in Codeg: what the agent's own settings come to may leave out
    /// what they say beside it.
    async fn level_now(&self, row: &conversation::Model, on: &AgentInstanceId) -> PermissionLevel {
        let open = self
            .hosting(row.id)
            .await
            .filter(|(_, host)| host.is_open() && host.launch().instance.kind() == on.kind());
        let selection = match open {
            Some((live, _)) => selection_snapshot(&*live.state.read().await),
            // The session is opened in what is saved.
            None => ConversationSelection::parse(row.selector_state.as_deref()).unwrap_or_default(),
        }
        .in_force();
        let next = selection.composer_mode_id.as_deref();
        let (mode, picked) = (
            next.or(selection.mode_id.as_deref()),
            next.or(selection.picked_mode.as_deref()),
        );
        let level = catalog::record(on.kind()).and_then(|record| {
            let level = record.level_in(mode, &selection.config_values)?;
            let theirs = picked.and_then(|picked| record.permission_level(picked));
            (level < PermissionLevel::Full || theirs == Some(level)).then_some(level)
        });
        level.unwrap_or(PermissionLevel::Ask)
    }

    /// What the conversation starts with on `to`, another agent's: what was
    /// picked (`start`), else what it last had there, in a mode that does no
    /// more without asking than `level`.
    async fn begins_there(
        &self,
        conversation_id: i32,
        to: &AgentInstanceId,
        level: PermissionLevel,
        start: SwitchStart,
    ) -> Result<Begins, DbError> {
        let conn = &self.db.conn;
        let had = conversation_source_service::last_had(conn, conversation_id, to.kind()).await?;
        let (selection, model) = had.unwrap_or_default();
        let record = catalog::record(to.kind());
        let mut options = selection.config_values;
        options.remove(MODEL_OPTION);
        drop_mode(to.kind(), &mut options);
        options.extend(start.options);
        let within = || Some(record?.mode_within(level)?.to_owned());
        Ok(Begins {
            model,
            start: SwitchStart {
                mode: start.mode.or_else(within),
                unlisted_ok: start.unlisted_ok,
                options,
            },
        })
    }

    async fn agent_options(
        &self,
        conversation_id: i32,
    ) -> Result<AgentSwitchOptions, AppCommandError> {
        let conn = &self.db.conn;
        let unknown = |error: MoveError| AppCommandError::task_execution_failed(error.to_string());
        let row = self.row(conversation_id).await.map_err(unknown)?;
        if let Some(refused) = conversation_source_service::cannot_switch(conn, &row).await? {
            return Ok(AgentSwitchOptions {
                refused: Some(refused),
                agents: Vec::new(),
            });
        }
        let on = self.in_use(&row).await.map_err(unknown)?;
        let level = self.level_now(&row, &on).await;
        let look = OneLook::new(self);
        let there = registry::all_acp_agents();
        let mut agents = Vec::new();
        for setting in agent_setting_service::list(conn).await? {
            let kind = serde_json::from_str::<AgentType>(&setting.agent_type).ok();
            let other = kind.filter(|kind| *kind != on.kind() && there.contains(kind));
            if let Some(kind) = other.filter(|_| setting.enabled) {
                agents.push(self.agent_option(&row, kind, level, &look).await?);
            }
        }
        Ok(AgentSwitchOptions {
            refused: None,
            agents,
        })
    }

    /// How the conversation, whose agent does `level` without asking, would go
    /// on with `agent`.
    async fn agent_option(
        &self,
        row: &conversation::Model,
        agent: AgentType,
        level: PermissionLevel,
        look: &OneLook<'_>,
    ) -> Result<AgentOption, AppCommandError> {
        let (db, conn) = (&self.db, &self.db.conn);
        let picked = picker::preview(db, &self.data_dir, agent, Some(row.folder_id)).await?;
        let instance = match picked {
            PickOutcome::Picked(picked) => picked.instance,
            _ => {
                return Ok(AgentOption {
                    agent,
                    instance: None,
                    carried: None,
                    start: SwitchStart::default(),
                    model: None,
                    asks_mode: false,
                })
            }
        };
        let begins = self
            .begins_there(row.id, &instance, level, SwitchStart::default())
            .await?;
        let model = match begins.model {
            Some(model) => Some(model),
            None => agent_instance_service::get_row(conn, &instance)
                .await?
                .and_then(|row| row.default_model),
        };
        let carried = if before::has_session(row) {
            let plan = moves::move_plan(conn, look, row.id, &instance).await;
            plan.ok().as_ref().and_then(carried_in)
        } else {
            // There is nothing to leave behind.
            Some(Carried::Native)
        };
        Ok(AgentOption {
            agent,
            instance: Some(instance),
            carried,
            asks_mode: begins.start.mode.is_none() && level < PermissionLevel::Full,
            start: begins.start,
            model,
        })
    }

    async fn options(
        &self,
        conversation_id: i32,
        targets: &[AgentInstanceId],
    ) -> Result<Vec<SwitchOption>, AppCommandError> {
        let looked = async {
            let row = self.row(conversation_id).await?;
            let on = self.in_use(&row).await?;
            Ok::<_, MoveError>((row, on))
        };
        let (row, on) = looked
            .await
            .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?;
        let now = self.model_now(conversation_id, &on).await;
        let look = OneLook::new(self);
        let options = targets.iter().map(|to| self.option(&row, &now, to, &look));
        join_all(options).await.into_iter().collect()
    }

    /// What switching the conversation, on `now`, to `to` would come to.
    async fn option(
        &self,
        row: &conversation::Model,
        now: &ModelNow,
        to: &AgentInstanceId,
        look: &OneLook<'_>,
    ) -> Result<SwitchOption, AppCommandError> {
        let mut option = SwitchOption {
            instance: to.clone(),
            carried: None,
            why: None,
            can_keep_all: false,
            model: None,
            same_model: false,
            blocked: None,
            until: None,
        };
        let (db, dir, folder) = (&self.db, self.data_dir.as_path(), Some(row.folder_id));
        let shut = picker::what_stops(db, dir, to, folder, None)
            .await?
            .map(|out| out.reason)
            .filter(|reason| {
                matches!(
                    reason,
                    OutReason::Removed
                        | OutReason::TurnedOff
                        | OutReason::NotInThisFolder
                        | OutReason::SignedOut
                        | OutReason::Other
                )
            });
        if shut.is_some() {
            option.blocked = shut;
            return Ok(option);
        }
        let goes = self.model_on(row.id, now, to).await;
        let offer = moves::move_offer(&self.db.conn, look, row.id, to)
            .await
            .inspect_err(|error| {
                tracing::info!(target: "codeg_lib::sources::switch",
                    conversation_id = row.id, %to, %error,
                    "how the conversation would go on there can't be told");
            });
        if let Ok(offer) = offer {
            option.carried = carried_in(&offer.plan);
            option.why = match offer.plan {
                MovePlan::FreshWithHandoff { why } => Some(why),
                _ => None,
            };
            option.can_keep_all = offer.can_keep_all;
        }
        if option.carried.is_none() {
            option.blocked = Some(OutReason::Other);
            return Ok(option);
        }
        if let Some(out) = picker::what_stops(db, dir, to, folder, goes.value.as_deref()).await? {
            option.blocked = Some(out.reason);
            option.until = out.until;
        }
        option.same_model = goes.same;
        option.model = goes.value.filter(|_| !goes.same);
        Ok(option)
    }
}
