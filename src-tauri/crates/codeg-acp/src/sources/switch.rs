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
    AgentInstanceId, Carried, Failure, HandoffReason, Ineligible, LastRoute, MoveActor, MoveError,
    MoveOutcome, MovePlan, MoveReason, OutReason, PickReason, RefuseReason, SwitchOption,
    SwitchStart,
};
use futures::future::join_all;

use super::before;
use super::picker::{self, ModelsThere, Standing};
use super::{announce, announce_conversation_source, route};
use crate::acp::account_moves::{opens_by_itself, source_of, AccountMoves, ModelNow, MODEL_OPTION};
use crate::acp::connection::session_host::SessionHost;
use crate::acp::manager::ConnectionManager;
use crate::app_error::AppCommandError;
use crate::db::entities::conversation;
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::{agent_instance_service, conversation_service, conversation_stop_service};
use crate::driver::TurnRef;
use crate::models::agent::AgentType;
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
    /// What a new session is told first, and so isn't given with the
    /// conversation. With `expected_turn` it is sent right away, as the next
    /// attempt of the held turn; without, the caller sends it next. `None`:
    /// the conversation's next message isn't known yet.
    pub first_message: Option<Vec<PromptInputBlock>>,
    /// Stop the background work still running, instead of refusing for it.
    pub stop_background: bool,
    /// What ended the turn that goes on there; by hand, the answer to its stop.
    pub failure: Option<Failure>,
    /// The owner label of the connection that has to be opened when nobody has
    /// the conversation open. `None`: no window's, and nobody's work.
    pub owner: Option<String>,
    /// What another agent starts with.
    pub start: SwitchStart,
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
            stop_background: false,
            failure: None,
            owner: None,
            start: SwitchStart::default(),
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
    #[error("{message}")]
    Failed {
        message: String,
        /// What the agent answered to the first message.
        failure: Option<Box<Failure>>,
        /// The agent may have got the first message.
        sent: bool,
    },
}

/// Change a conversation's source. Never ends a stop itself: who moves the
/// conversation on calls [`super::stops::moved_on`] before.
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

/// The conversation can't go on with what it was given where it is: open it
/// there again with less, one level down. `None`: nothing lower is left.
/// `stop_background` as in a [`SwitchRequest`].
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

    fn failed(message: impl ToString) -> Self {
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

/// How the conversation goes on by `plan`; `None`: it can't.
fn carried_in(plan: &MovePlan) -> Option<Carried> {
    match plan {
        MovePlan::ResumeInGroup | MovePlan::Transplant => Some(Carried::Native),
        MovePlan::FreshWithHistory { .. } => Some(Carried::Full),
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
        let remembered = conversation_source_service::get(&self.db.conn, conversation_id)
            .await
            .ok()
            .flatten();
        let last = remembered
            .as_ref()
            .and_then(conversation_source_service::last_route_of);
        if let Some(last) = last {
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

    /// Whether a Codex session's own files say that it ran on something else
    /// than `on` is now.
    pub(crate) async fn wrote_elsewhere(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
    ) -> bool {
        let conn = &self.db.conn;
        let plan = moves::move_plan(conn, self, conversation_id, on, &OnModel::AsItWas).await;
        match plan {
            Ok(MovePlan::FreshWithHistory { why } | MovePlan::FreshWithHandoff { why }) => {
                why != HandoffReason::HistoryUnreadable
            }
            _ => false,
        }
    }

    async fn switch(&self, request: SwitchRequest) -> Result<Switched, SwitchError> {
        let SwitchRequest {
            conversation_id,
            to,
            model,
            reason,
            expected_turn,
            first_message,
            stop_background,
            failure,
            owner,
            start,
        } = request;
        let conn = &self.db.conn;
        if let Some((_, host)) = self.hosting(conversation_id).await {
            // Its model is the session's own only from then on. One that hasn't
            // opened can't let go of anything: what asked would wait for the
            // answer it waits for, and the conversation with it.
            let opened = opens_by_itself(&host).await;
            if !opened && host.shell().close_cause().is_none() {
                return Err(SwitchError::NotOpen);
            }
        }
        let row = self.row(conversation_id).await?;
        let on = source_of(&row)?;
        let folder = Some(row.folder_id);
        match picker::gone(&self.db, &self.data_dir, &to, folder).await {
            Ok(None) => {}
            Ok(Some(because)) => return Err(SwitchError::Gone(because)),
            Err(error) => return Err(SwitchError::failed(error)),
        }
        if self.accounts.readiness(&to).0 == Standing::SignedOut {
            return Err(SwitchError::Gone(OutReason::SignedOut));
        }

        let same = to == on;
        let changed = same && self.leads_elsewhere(conversation_id, &on).await;
        let in_use = self.in_use(&row).await?;
        let now = self.model_now(conversation_id, &in_use).await;
        let goes = if same && !changed {
            None
        } else {
            Some(self.model_on(conversation_id, &now, &to).await)
        };
        // Its own model as `to` has it.
        let kept = match &goes {
            Some(goes) => goes.value.clone().filter(|_| goes.same),
            None => now.value.clone(),
        };
        let picked = model.filter(|model| !model.is_empty());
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
            outdated,
            because,
            failure,
            from_model: now.value,
            other_model: opened.clone().filter(|model| kept.as_ref() != Some(model)),
            model: on_model,
            start: start.clone(),
            owner,
            ..MoveOpts::new(move_reason)
        };
        let outcome = moves::continue_under(conn, self, conversation_id, &to, opts).await?;

        if !same {
            self.may_go_back(conversation_id);
        }
        if reason.by_hand() {
            let kept = if outcome.pending {
                // It is on it once the next message went out there. The pick
                // outlives the connection that waits for that.
                let pick = NextSource {
                    start,
                    ..NextSource::new(to.clone(), picked)
                };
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
        announce_conversation_source(&self.emitter, conversation_id);
        Ok(self.switched(conversation_id, outcome, opened).await)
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
        let outcome = moves::one_level_down(&self.db.conn, self, conversation_id, opts).await?;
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
        let options = targets.iter().map(|to| self.option(&row, &now, to));
        join_all(options).await.into_iter().collect()
    }

    /// What switching the conversation, on `now`, to `to` would come to.
    async fn option(
        &self,
        row: &conversation::Model,
        now: &ModelNow,
        to: &AgentInstanceId,
    ) -> Result<SwitchOption, AppCommandError> {
        let mut option = SwitchOption {
            instance: to.clone(),
            carried: None,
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
        let model = OnModel::Choice(goes.value.clone());
        let plan = moves::move_plan(&self.db.conn, self, row.id, to, &model)
            .await
            .inspect_err(|error| {
                tracing::info!(target: "codeg_lib::sources::switch",
                    conversation_id = row.id, %to, %error,
                    "how the conversation would go on there can't be told");
            });
        option.carried = plan.ok().as_ref().and_then(carried_in);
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
