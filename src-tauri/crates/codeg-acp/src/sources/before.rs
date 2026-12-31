//! What happens before a message goes out: the source picked for it, a way
//! back, a source that leads somewhere else now, one that is known to be used
//! up. The first that applies decides ([`before_message`]). A steer, another
//! attempt of a turn and a turn that goes on after a stop are no new message.
//! A pick of another agent isn't looked at here: that waits for the user's next
//! message ([`super::another_agent`]), and until then everything goes by the
//! agent the conversation is with.

use std::sync::Arc;

use chrono::Utc;
use codeg_protocol::agent::{
    AgentInstanceId, NoSource, OnceBack, OutReason, PickOutcome, PickReason, Picked,
};
use sea_orm::DatabaseConnection;

use super::picker::{self, GoOnRequest, PickFor, PickRequest};
use super::stops::GivesWay;
use super::switch::{self, SwitchError, SwitchRequest};
use super::{announce, announce_conversation_source, start, stops};
use crate::acp::account_moves::{tell_stays, wait_until_open, AccountMoves};
use crate::acp::connection::session_host::{self, SessionHost};
use crate::acp::error::AcpError;
use crate::acp::manager::{ConnectionManager, LiveConnection};
use crate::acp::one_shot::is_one_shot_owner;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::commands::conversation_ops::emit_conversation_upsert;
use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::{agent_instance_service, conversation_service};
use crate::models::agent::AgentType;
use crate::moves;

/// Why a message wasn't sent, or a conversation not opened: the source is the
/// user's to choose. Clients go by the code and ask; the words are for
/// everyone else.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SourceError {
    /// The one the conversation is on can't be used any more, and none that
    /// can is picked. `source_gone`.
    #[error("the connection of this conversation {}: choose another one", gone(.because))]
    Gone {
        instance: AgentInstanceId,
        because: OutReason,
    },
    /// A new conversation: only ones Codeg mustn't pick by itself are left.
    /// `source_ask`.
    #[error("{message}")]
    Ask {
        candidates: Vec<AgentInstanceId>,
        message: String,
    },
    /// A new conversation: there is none. `no_source`.
    #[error("{message}")]
    NoSource { why: NoSource, message: String },
    /// The switch to the one picked failed; the conversation is where it was,
    /// and the pick stays. `source_not_switched`.
    #[error("{message}")]
    NotSwitched {
        to: AgentInstanceId,
        message: String,
    },
    /// Another agent started in `mode`, which nobody agreed to
    /// ([`SwitchError::Mode`]); the conversation is where it was, and the pick
    /// stays. `source_not_switched`, `why: "mode"`.
    #[error("{message}")]
    Mode {
        to: AgentInstanceId,
        mode: Option<String>,
        message: String,
    },
    /// Nobody knows whether the message that went to `to`, another agent's,
    /// arrived: where the conversation goes on is the user's to say first.
    /// `source_not_switched`, `why: "unsettled"`.
    #[error(
        "it isn't known whether {} received the last message: choose which agent the conversation \
         goes on with",
        .to.kind()
    )]
    Unsettled { to: AgentInstanceId },
    /// What still runs in the conversation would end with its agent, and nobody
    /// agreed to that. `source_busy`.
    #[error("background work is still running: {}", .tasks.join(", "))]
    Busy { tasks: Vec<String> },
}

/// What is the matter with a source, after its name.
pub(crate) fn gone(because: &OutReason) -> &'static str {
    match because {
        OutReason::UsageLimit => "is at its usage limit",
        OutReason::NoBalance => "has no balance left",
        OutReason::SignedOut => "needs signing in",
        OutReason::KeyRefused => "has a key that is refused",
        OutReason::ServiceDown => "can't be reached",
        OutReason::Removed => "was removed",
        OutReason::TurnedOff => "is turned off",
        OutReason::NotInThisFolder => "isn't allowed in this folder",
        _ => "can't be used",
    }
}

impl From<SourceError> for AppCommandError {
    fn from(error: SourceError) -> Self {
        let message = error.to_string();
        let (code, params) = match error {
            SourceError::Gone { instance, because } => (
                AppErrorCode::SourceGone,
                serde_json::json!({ "instance": instance, "because": because }),
            ),
            SourceError::Ask { candidates, .. } => (
                AppErrorCode::SourceAsk,
                serde_json::json!({ "candidates": candidates }),
            ),
            SourceError::NoSource { why, .. } => {
                (AppErrorCode::NoSource, serde_json::json!({ "why": why }))
            }
            SourceError::NotSwitched { to, message } => (
                AppErrorCode::SourceNotSwitched,
                serde_json::json!({ "to": to, "message": message }),
            ),
            SourceError::Mode { to, mode, message } => (
                AppErrorCode::SourceNotSwitched,
                serde_json::json!({ "to": to, "message": message, "why": "mode", "mode": mode }),
            ),
            SourceError::Unsettled { to } => (
                AppErrorCode::SourceNotSwitched,
                serde_json::json!({ "to": to, "message": message, "why": "unsettled" }),
            ),
            SourceError::Busy { tasks } => {
                (AppErrorCode::SourceBusy, serde_json::json!({ "tasks": tasks }))
            }
        };
        AppCommandError::new(code, message).with_params(params)
    }
}

impl From<SourceError> for AcpError {
    fn from(error: SourceError) -> Self {
        Self::NoSource(Box::new(error.into()))
    }
}

/// What a pick for a conversation the user starts came to, when it picked
/// nothing.
pub(crate) async fn nothing_picked(
    conn: &DatabaseConnection,
    kind: AgentType,
    outcome: PickOutcome,
) -> SourceError {
    let message = start::why_not(conn, kind, &outcome).await;
    match outcome {
        PickOutcome::AskUser { candidates } => SourceError::Ask {
            candidates,
            message,
        },
        PickOutcome::NoSource { why } => SourceError::NoSource { why, message },
        _ => SourceError::NoSource {
            why: NoSource::Other,
            message,
        },
    }
}

/// Whether the conversation's agent has a session: what is said in it goes on.
pub(crate) fn has_session(row: &conversation::Model) -> bool {
    row.external_id.as_deref().is_some_and(|id| !id.is_empty())
}

/// What a message finds that is about to go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finds {
    /// Nothing was said in the conversation yet ([`message_sent`]).
    Nothing,
    /// The conversation goes on.
    Conversation,
    /// A turn was running: the source wasn't looked at. The message doesn't go
    /// out, also when that turn is over by now.
    Turn,
}

/// The stop of the conversation a message, new or edited, goes to on
/// `connection_id` ([`stops::give_way`]). Before the two below, which find its
/// turn over.
#[codeg_macros::boxed_async]
pub(crate) async fn stop_of(
    manager: &ConnectionManager,
    connection_id: &str,
    conversation_id: Option<i32>,
) -> Option<GivesWay> {
    let ahead = Ahead::of(manager, connection_id).await?;
    stops::give_way(ahead.live.conversation_id.or(conversation_id)?).await
}

/// Look at the source of the conversation a message goes to on
/// `connection_id`, and change it where one of the rules says so. Called before
/// the connection's prompt lock, which a change takes.
#[codeg_macros::boxed_async]
pub(crate) async fn before_message(
    manager: &ConnectionManager,
    connection_id: &str,
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
) -> Result<Finds, SourceError> {
    let (manager, connection_id) = (manager.clone_ref(), connection_id.to_owned());
    // On a task of its own: a client that goes away in the middle of a change
    // leaves none half done.
    let looked = tokio::spawn(async move {
        look_ahead(&manager, &connection_id, conversation_id, folder_id).await
    });
    looked.await.unwrap_or_else(|error| {
        tracing::error!(target: "codeg_lib::sources::before", %error,
            "looking at the conversation's source failed: the message goes out where it is");
        Ok(Finds::Conversation)
    })
}

async fn look_ahead(
    manager: &ConnectionManager,
    connection_id: &str,
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
) -> Result<Finds, SourceError> {
    let Some(ahead) = Ahead::of(manager, connection_id).await else {
        return Ok(Finds::Conversation);
    };
    let finds = |messages: i32| {
        if messages == 0 && ahead.host.shell().turn_status().completed == 0 {
            Finds::Nothing
        } else {
            Finds::Conversation
        }
    };
    let Some(id) = ahead.live.conversation_id.or(conversation_id) else {
        if ahead.is_busy().await {
            return Ok(Finds::Turn);
        }
        ahead.begins(None, folder_id).await?;
        return Ok(finds(0));
    };
    ahead.host.end_told().await;
    let lock = moves::decision_lock(id);
    let _deciding = lock.lock().await;
    if manager.replaced(connection_id).is_some() {
        // It went to another agent meanwhile. The send says so.
        return Ok(Finds::Conversation);
    }
    if ahead.is_busy().await {
        return Ok(Finds::Turn);
    }
    let Ok(row) = ahead.moves.row(id).await else {
        return Ok(Finds::Conversation);
    };
    if has_session(&row) {
        ahead.goes_on(&row).await?;
    } else {
        ahead.begins(Some(&row), Some(row.folder_id)).await?;
    }
    Ok(finds(row.message_count))
}

/// [`before_message`] for an edited message, which goes to the session it is
/// cut from: a source picked for the next message is the next one's.
#[codeg_macros::boxed_async]
pub(crate) async fn before_rewind(
    manager: &ConnectionManager,
    connection_id: &str,
    conversation_id: Option<i32>,
) -> Result<(), SourceError> {
    let Some(ahead) = Ahead::of(manager, connection_id).await else {
        return Ok(());
    };
    let Some(id) = ahead.live.conversation_id.or(conversation_id) else {
        return Ok(());
    };
    ahead.host.end_told().await;
    let Ok(row) = ahead.moves.row(id).await else {
        return Ok(());
    };
    let on = ahead.host.launch().instance;
    match is_gone(&ahead.moves, &on, Some(row.folder_id)).await {
        Some(because) => Err(SourceError::Gone {
            instance: on,
            because,
        }),
        None => Ok(()),
    }
}

/// A message went out on `connection_id`: remember where it goes, and, for the
/// `first` one of a conversation, that this started on its source.
#[codeg_macros::boxed_async]
pub(crate) async fn message_sent(manager: &ConnectionManager, connection_id: &str, first: bool) {
    let Some(Ahead { moves, live, host }) = Ahead::of(manager, connection_id).await else {
        return;
    };
    // A session that waited for the message is noted once it has it.
    if let Some(id) = live.conversation_id.filter(|_| !host.is_moving()) {
        moves.note_route(id, &host).await;
    }
    if !first {
        return;
    }
    if let Some(id) = live.conversation_id {
        announce_conversation_source(&moves.emitter, id);
    }
    let (on, now) = (host.launch().instance, Utc::now());
    let noted = async {
        agent_instance_service::mark_started(&moves.db.conn, &on, now).await?;
        if host.picked().is_some() {
            // The user's own conversation, not one of work nobody watches.
            agent_instance_service::mark_chosen(&moves.db.conn, &on, now).await?;
        }
        Ok::<_, DbError>(())
    };
    match noted.await {
        Ok(()) => announce(&moves.emitter, on.kind()),
        Err(error) => tracing::warn!(target: "codeg_lib::sources::before",
            %on, %error, "that a conversation started wasn't noted"),
    }
}

/// Before a conversation is opened for `owner`, a connection's owner label,
/// whose agent has a session: it may not be able to go on where it is. Returns
/// the connection it is open on already, for a new session of it that waits
/// there, and where its source can't be opened again: whoever joins is asked
/// with the next message. A pick of another agent changes nothing: that is for
/// the next message, not for a look at the conversation.
#[codeg_macros::boxed_async]
pub async fn before_open(
    manager: &ConnectionManager,
    conversation_id: i32,
    owner: &str,
) -> Result<Option<String>, SourceError> {
    let Some(moves) = manager.moves() else {
        return Ok(None);
    };
    if moves.is_changing(conversation_id) {
        // Not after the change: the user may be asked something for it there.
        if let Some((live, _)) = moves.hosting(conversation_id).await {
            return Ok(Some(live.id));
        }
    }
    let lock = moves::decision_lock(conversation_id);
    let _deciding = lock.lock().await;
    let Ok(row) = moves.row(conversation_id).await else {
        return Ok(None);
    };
    let Ok(on) = moves.in_use(&row).await else {
        return Ok(None);
    };
    if !has_session(&row) {
        return Ok(None);
    }
    if let Some((live, host)) = moves.hosting(conversation_id).await {
        let joined = host.is_moving()
            || host.arrives()
            || is_gone(&moves, &on, Some(row.folder_id)).await.is_some();
        return Ok(joined.then_some(live.id));
    }
    if row.agent_type != on.kind().as_wire() {
        // Nobody knows the fate of a message to another agent: until the user
        // says, it is opened by its row.
        return Ok(None);
    }
    if let Some(because) = is_gone(&moves, &on, Some(row.folder_id)).await {
        match moves.next(conversation_id).await {
            Some(next) if next.instance != on && next.instance.kind() == on.kind() => {
                to_next(&moves, conversation_id, next, Some(owner)).await?
            }
            _ => {
                return Err(SourceError::Gone {
                    instance: on,
                    because,
                })
            }
        }
    } else if moves.leads_elsewhere(conversation_id, &on).await
        && moves.wrote_elsewhere(conversation_id, &on).await
    {
        // Its session wouldn't open on what the source is now.
        again(&moves, conversation_id, &on, Some(owner)).await?;
    }
    let open = moves.hosting(conversation_id).await;
    Ok(open.map(|(live, _)| live.id))
}

/// [`picker::gone`]; what can't be told stops nobody.
async fn is_gone(
    moves: &AccountMoves,
    id: &AgentInstanceId,
    folder_id: Option<i32>,
) -> Option<OutReason> {
    picker::gone(&moves.db, &moves.data_dir, id, folder_id)
        .await
        .inspect_err(|error| {
            tracing::warn!(target: "codeg_lib::sources::before",
                %id, %error, "whether a source can be used wasn't told");
        })
        .ok()
        .flatten()
}

/// Switch the conversation to the source picked for its next message. `owner`
/// as in a [`SwitchRequest`].
async fn to_next(
    moves: &AccountMoves,
    conversation_id: i32,
    next: NextSource,
    owner: Option<&str>,
) -> Result<(), SourceError> {
    let NextSource {
        instance,
        model,
        start,
        keep_all,
        ..
    } = next;
    let request = SwitchRequest {
        model,
        start,
        keep_all,
        owner: owner.map(str::to_owned),
        ..SwitchRequest::new(conversation_id, instance.clone(), PickReason::ByHand)
    };
    let switched = switch::switch(&moves.manager, request).await;
    switched.map(drop).map_err(|error| not_switched(instance, error))
}

/// Open the conversation's session again on what `on`, the source it is on, is
/// now. Where that can't be done just now, it goes on as it is. `owner` as in a
/// [`SwitchRequest`].
async fn again(
    moves: &AccountMoves,
    conversation_id: i32,
    on: &AgentInstanceId,
    owner: Option<&str>,
) -> Result<(), SourceError> {
    let request = SwitchRequest {
        owner: owner.map(str::to_owned),
        ..SwitchRequest::new(conversation_id, on.clone(), PickReason::Unknown)
    };
    match switch::switch(&moves.manager, request).await {
        Ok(_) | Err(SwitchError::Busy { .. } | SwitchError::TurnRunning | SwitchError::Stale) => {
            Ok(())
        }
        // It would go where the source was. What was started since goes where it
        // is now.
        Err(SwitchError::NotOpen) if !started_elsewhere(moves, conversation_id, on).await => Ok(()),
        Err(error) => Err(not_switched(on.clone(), error)),
    }
}

/// Whether the conversation's connection started on something else than `on` is
/// now.
async fn started_elsewhere(moves: &AccountMoves, id: i32, on: &AgentInstanceId) -> bool {
    match moves.hosting(id).await {
        Some((_, host)) => moves.is_outdated(&host, on).await,
        None => false,
    }
}

pub(super) fn not_switched(to: AgentInstanceId, error: SwitchError) -> SourceError {
    match error {
        SwitchError::Gone(because) => SourceError::Gone {
            instance: to,
            because,
        },
        error => SourceError::NotSwitched {
            to,
            message: error.to_string(),
        },
    }
}

/// A connection a message is about to go out on.
struct Ahead {
    moves: Arc<AccountMoves>,
    live: LiveConnection,
    host: Arc<SessionHost>,
}

impl Ahead {
    /// `None`: nothing to look at, or not a conversation's.
    async fn of(manager: &ConnectionManager, connection_id: &str) -> Option<Self> {
        let moves = manager.moves()?;
        let live = manager.live_connection(connection_id).await?;
        let host = session_host::of(connection_id)?;
        let one_shot = is_one_shot_owner(&live.state.read().await.owner_window_label);
        (!one_shot).then_some(Self { moves, live, host })
    }

    async fn is_busy(&self) -> bool {
        self.host.turn_in_flight(&*self.live.state.read().await)
    }

    /// A conversation whose agent has a session goes on.
    async fn goes_on(&self, row: &conversation::Model) -> Result<(), SourceError> {
        let (moves, id) = (&self.moves, row.id);
        let folder = Some(row.folder_id);
        let on = match moves.in_use(row).await {
            Ok(on) => on,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::sources::before",
                    conversation_id = id, %error, "the conversation's source wasn't told");
                return Ok(());
            }
        };
        let remembered = conversation_source_service::get(&moves.db.conn, id)
            .await
            .ok()
            .flatten();
        let next = remembered
            .as_ref()
            .and_then(conversation_source_service::next_of)
            .filter(|next| next.instance.kind() == on.kind());
        // One that waits there with the latest only gives way to all of it.
        let elsewhere = |next: &NextSource| {
            next.instance != on || (next.keep_all && self.host.is_moving())
        };
        if let Some(next) = next.clone().filter(elsewhere) {
            return to_next(moves, id, next, None).await;
        }
        if let Some(because) = is_gone(moves, &on, folder).await {
            return Err(SourceError::Gone {
                instance: on,
                because,
            });
        }
        if self.host.is_moving() {
            // A new session waits there for this message.
            if !moves.is_outdated(&self.host, &on).await {
                return Ok(());
            }
            return match next {
                Some(next) => to_next(moves, id, next, None).await,
                None => again(moves, id, &on, None).await,
            };
        }
        let policy = agent_instance_service::policy_of(&moves.db.conn, on.kind())
            .await
            .unwrap_or_default();
        let reason = remembered
            .as_ref()
            .and_then(conversation_source_service::reason_of);
        if let Some(PickReason::Switched { from, .. }) = &reason {
            let back = policy.once_back == OnceBack::GoBack
                && !row.instance_pinned
                && *from != on
                && !moves.could_not_go_back(id);
            if back
                && self.is_back(row, &on, from).await
                && self.go_back(id, &on, from.clone()).await
            {
                return Ok(());
            }
        }
        if moves.opens_again(id, &self.host, &on).await {
            return again(moves, id, &on, None).await;
        }
        let fixed = reason == Some(PickReason::Fixed);
        if policy.when_out.switches() && !row.instance_pinned && !fixed {
            self.switch_ahead(row, &on).await;
        }
        Ok(())
    }

    /// Whether the conversation, on `on`, may and could go on with `from` again.
    async fn is_back(
        &self,
        row: &conversation::Model,
        on: &AgentInstanceId,
        from: &AgentInstanceId,
    ) -> bool {
        let moves = &self.moves;
        let automatic = picker::is_automatic(&moves.db, &moves.data_dir, from).await;
        if !matches!(automatic, Ok(true)) {
            return false;
        }
        let now = moves.model_now(row.id, on).await;
        let model = moves.model_on(row.id, &now, from).await.value;
        let folder = Some(row.folder_id);
        let stopped =
            picker::what_stops(&moves.db, &moves.data_dir, from, folder, model.as_deref()).await;
        matches!(stopped, Ok(None))
    }

    /// Back to `from`, which an automatic switch had left for `on`. `false`:
    /// the conversation is where it was; when that failed, it says so once.
    async fn go_back(&self, id: i32, on: &AgentInstanceId, from: AgentInstanceId) -> bool {
        let reason = PickReason::WentBack { from: on.clone() };
        let request = SwitchRequest::new(id, from.clone(), reason);
        match switch::switch(&self.moves.manager, request).await {
            Ok(_) => return true,
            Err(
                SwitchError::Busy { .. }
                | SwitchError::TurnRunning
                | SwitchError::NotOpen
                | SwitchError::Stale,
            ) => {}
            Err(error) => {
                if self.moves.note_not_back(id) {
                    tell_stays(&self.host, &from, error.to_string());
                }
            }
        }
        false
    }

    /// `on` may be known to be used up: switch before the message finds out,
    /// where the rules have one to go on with. What is known may be wrong, so
    /// in every other case the message goes out.
    async fn switch_ahead(&self, row: &conversation::Model, on: &AgentInstanceId) {
        let (moves, id) = (&self.moves, row.id);
        let (db, dir, folder) = (&moves.db, moves.data_dir.as_path(), Some(row.folder_id));
        let now = moves.model_now(id, on).await;
        let out = match picker::what_stops(db, dir, on, folder, now.value.as_deref()).await {
            Ok(Some(out)) if out.reason != OutReason::Other => out,
            _ => return,
        };
        let models = switch::models_there(&moves.manager, id);
        let request = GoOnRequest {
            from: on,
            because: out.reason,
            tried: &[],
            folder_id: folder,
            model: now.model.model_id.as_deref(),
            models: &models,
            unattended: self.host.unattended(),
        };
        let picked = match picker::go_on_from(db, dir, request).await {
            Ok(go_on) => match go_on.next {
                PickOutcome::Picked(picked) => picked,
                _ => return,
            },
            Err(error) => {
                tracing::warn!(target: "codeg_lib::sources::before",
                    conversation_id = id, %error, "what to go on with wasn't told");
                return;
            }
        };
        let Picked {
            instance,
            model,
            reason,
        } = picked;
        let request = SwitchRequest {
            model,
            ..SwitchRequest::new(id, instance.clone(), reason)
        };
        if let Err(error) = switch::switch(&moves.manager, request).await {
            tracing::info!(target: "codeg_lib::sources::before",
                conversation_id = id, from = %on, to = %instance, %error,
                "the conversation wasn't switched before its message");
        }
    }

    /// A conversation's first message: the source the user picked since for it,
    /// else what its source was picked by may say another one by now. One the
    /// user picked stays, and so does one that whoever started the conversation
    /// names.
    async fn begins(
        &self,
        row: Option<&conversation::Model>,
        folder_id: Option<i32>,
    ) -> Result<(), SourceError> {
        let moves = &self.moves;
        let on = self.host.launch().instance;
        let next = match row {
            Some(row) => moves.next(row.id).await,
            None => None,
        };
        let next = next.filter(|next| next.instance.kind() == on.kind());
        if let (Some(row), Some(next)) = (row, next) {
            if next.instance != on || next.model.is_some() {
                return self.start_on_next(row, next).await;
            }
            self.is_picked(row, &next).await;
        }
        let reason = self.host.picked();
        if reason.as_ref().is_some_and(PickReason::by_hand) {
            if let Some(because) = is_gone(moves, &on, folder_id).await {
                return Err(SourceError::Gone {
                    instance: on,
                    because,
                });
            }
        } else if reason.is_some() {
            let request = PickRequest {
                kind: on.kind(),
                folder_id,
                for_whom: PickFor::User,
                fixed: None,
            };
            let open = self.host.open_session();
            let outcome = {
                let _aside = open.set_aside();
                start::pick(&moves.db, &moves.data_dir, request).await
            };
            match outcome {
                Ok(PickOutcome::Picked(picked)) if picked.instance != on => {
                    return self.start_elsewhere(row, folder_id, on, picked).await;
                }
                Ok(PickOutcome::Picked(_)) => {}
                Ok(outcome) => {
                    return Err(nothing_picked(&moves.db.conn, on.kind(), outcome).await)
                }
                Err(error) => tracing::warn!(target: "codeg_lib::sources::before",
                    %on, %error, "no source could be picked again: the message goes out on this"),
            }
        }
        self.start_again(on).await
    }

    /// The conversation begins on `on`, where it was opened: on what that is
    /// now.
    async fn start_again(&self, on: AgentInstanceId) -> Result<(), SourceError> {
        let moves = &self.moves;
        let outdated = moves.is_outdated(&self.host, &on).await;
        if outdated && wait_until_open(&self.host).await {
            let opened = moves.start_on(&self.live, &self.host, &on, None).await;
            opened.map_err(|error| not_switched(on, error.into()))?;
        }
        Ok(())
    }

    /// The conversation begins on the source the user picked for its first
    /// message.
    async fn start_on_next(
        &self,
        row: &conversation::Model,
        next: NextSource,
    ) -> Result<(), SourceError> {
        let moves = &self.moves;
        let to = next.instance.clone();
        if let Some(because) = is_gone(moves, &to, Some(row.folder_id)).await {
            return Err(SourceError::Gone {
                instance: to,
                because,
            });
        }
        if !wait_until_open(&self.host).await {
            return Ok(());
        }
        let opened = moves
            .start_on(&self.live, &self.host, &to, next.model.as_deref())
            .await;
        if let Err(error) = opened {
            return Err(not_switched(to, error.into()));
        }
        self.is_picked(row, &next).await;
        Ok(())
    }

    /// The conversation begins on `next`, which the user picked for its first
    /// message.
    async fn is_picked(&self, row: &conversation::Model, next: &NextSource) {
        self.host.tell_picked(PickReason::ByHand);
        self.write_down(row, &next.instance, &PickReason::ByHand).await;
        let conn = &self.moves.db.conn;
        let used = conversation_source_service::clear_next(conn, row.id, next).await;
        if let Err(error) = used {
            tracing::warn!(target: "codeg_lib::sources::before",
                conversation_id = row.id, %error, "a pick that was used wasn't cleared");
        }
    }

    /// The conversation begins on `picked`, not on `on`, where it was opened.
    async fn start_elsewhere(
        &self,
        row: Option<&conversation::Model>,
        folder_id: Option<i32>,
        on: AgentInstanceId,
        picked: Picked,
    ) -> Result<(), SourceError> {
        let moves = &self.moves;
        let Picked {
            instance, reason, ..
        } = picked;
        if !wait_until_open(&self.host).await {
            // The send says what became of it.
            return Ok(());
        }
        let opened = moves
            .start_on(&self.live, &self.host, &instance, None)
            .await;
        if let Err(error) = opened {
            tracing::warn!(target: "codeg_lib::sources::before",
                %on, to = %instance, %error,
                "a new conversation wasn't opened on the source picked");
            return match is_gone(moves, &on, folder_id).await {
                Some(because) => Err(SourceError::Gone {
                    instance: on,
                    because,
                }),
                None => self.start_again(on).await,
            };
        }
        self.host.tell_picked(reason.clone());
        if let Some(row) = row {
            self.write_down(row, &instance, &reason).await;
        }
        Ok(())
    }

    /// [`write_first_source`], and have the clients know.
    async fn write_down(
        &self,
        row: &conversation::Model,
        instance: &AgentInstanceId,
        reason: &PickReason,
    ) {
        let moves = &self.moves;
        let written = write_first_source(&moves.db.conn, row.id, instance, reason).await;
        if let Err(error) = written {
            tracing::warn!(target: "codeg_lib::sources::before",
                conversation_id = row.id, %error, "its source wasn't written down");
        }
        emit_conversation_upsert(&moves.emitter, &moves.db.conn, row.id).await;
        announce_conversation_source(&moves.emitter, row.id);
    }
}

/// The conversation, whose agent has no session yet, begins on `instance`.
pub(crate) async fn write_first_source(
    conn: &DatabaseConnection,
    conversation_id: i32,
    instance: &AgentInstanceId,
    reason: &PickReason,
) -> Result<(), DbError> {
    conversation_service::set_first_instance(conn, conversation_id, instance).await?;
    conversation_source_service::set_reason(conn, conversation_id, Some(reason)).await
}

/// Whether nothing says yet what `row`, whose agent has no session, is to begin
/// on.
pub(crate) async fn undecided(
    conn: &DatabaseConnection,
    row: &conversation::Model,
) -> Result<bool, DbError> {
    if has_session(row) || row.agent_instance.is_some() {
        return Ok(false);
    }
    let remembered = conversation_source_service::get(conn, row.id).await?;
    Ok(remembered
        .as_ref()
        .and_then(conversation_source_service::reason_of)
        .is_none())
}
