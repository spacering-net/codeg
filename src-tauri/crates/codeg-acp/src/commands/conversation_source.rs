//! The source a conversation runs on, and changing it: the menu beside the
//! model's, over `sources::switch`. Another agent's is only noted here, for the
//! user's next message (`sources::another_agent`).

use codeg_protocol::agent::{
    AgentInstanceId, AgentSwitchOptions, AgentSwitchSettled, CannotSwitch, ConversationSettings,
    ConversationSource, MoveError, NextPick, PickReason, SettledMessage, SwitchOption, SwitchStart,
    SwitchWhen,
};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use crate::acp::account_moves::{source_of, AccountMoves};
use crate::acp::connection::session_host;
use crate::acp::manager::ConnectionManager;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::entities::conversation::{self, ConversationKind};
use crate::db::error::DbError;
use crate::db::service::agent_instance_service::{self, InstancePatch};
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::AppDatabase;
use crate::models::ConversationSelection;
use crate::moves;
use crate::sources::before::{gone, has_session, SourceError};
use crate::sources::stops::{self, MenuPick};
use crate::sources::switch::{self, SwitchError, SwitchRequest};
use crate::sources::{announce, announce_conversation_source, picker, route};
use crate::web::event_bridge::EventEmitter;

fn failed(error: MoveError) -> AppCommandError {
    AppCommandError::task_execution_failed(error.to_string())
}

fn not_switched(to: &AgentInstanceId, message: String) -> AppCommandError {
    let params = serde_json::json!({ "to": to, "message": message });
    AppCommandError::new(AppErrorCode::SourceNotSwitched, message).with_params(params)
}

fn is_busy(tasks: Vec<String>) -> AppCommandError {
    let params = serde_json::json!({ "tasks": tasks });
    let message = SwitchError::Busy { tasks }.to_string();
    AppCommandError::new(AppErrorCode::SourceBusy, message).with_params(params)
}

async fn row_of(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<conversation::Model, AppCommandError> {
    conversation::Entity::find_by_id(conversation_id)
        .one(conn)
        .await
        .map_err(DbError::from)?
        .ok_or_else(|| {
            AppCommandError::not_found(format!("there is no conversation {conversation_id}"))
        })
}

/// The conversation, and the source it goes on with: where a new session of it
/// waits, else the one it is written on. One that hasn't begun is on the one it
/// was opened on.
async fn in_use(
    manager: &ConnectionManager,
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<(conversation::Model, AgentInstanceId), AppCommandError> {
    // Read before the conversation: once that session has its first message, it
    // waits no more, and the conversation is written on its source.
    let waiting = moves::waiting_handoff(conn, conversation_id).await.map_err(failed)?;
    let row = row_of(conn, conversation_id).await?;
    if !has_session(&row) {
        let live = manager.connection_of(row.id).await;
        if let Some(host) = live.and_then(|live| session_host::of(&live.id)) {
            return Ok((row, host.launch().instance));
        }
    }
    let on = match waiting {
        Some(waiting) => waiting,
        None => source_of(&row).map_err(failed)?,
    };
    Ok((row, on))
}

/// What the conversation runs on.
#[codeg_macros::boxed_async]
pub async fn conversation_source_get_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    conversation_id: i32,
) -> Result<ConversationSource, AppCommandError> {
    let (row, instance) = in_use(manager, &db.conn, conversation_id).await?;
    let home = source_of(&row).map_err(failed)?;
    let changing = manager
        .moves()
        .is_some_and(|moves| moves.is_changing(conversation_id));
    let unsettled = if changing {
        // Its message is on the way: that is soon known.
        None
    } else {
        conversation_source_service::unsettled(&db.conn, conversation_id).await?
    };
    let remembered = conversation_source_service::get(&db.conn, conversation_id).await?;
    let waits = waits_on(&row, &instance)?;
    let next = remembered
        .as_ref()
        .and_then(conversation_source_service::next_of)
        // The one it waits on is picked again to have all of it there.
        .filter(|next| next.instance != instance || (next.keep_all && waits))
        .map(|next| NextPick {
            instance: next.instance,
            model: next.model,
            keep_all: next.keep_all,
            start: next.start,
        });
    let reason = if has_session(&row) && home != instance {
        // Only a pick by hand waits for the next message.
        Some(PickReason::ByHand)
    } else {
        remembered
            .as_ref()
            .and_then(conversation_source_service::reason_of)
    };
    let gone = match manager.moves() {
        Some(moves) => {
            picker::gone(db, &moves.data_dir, &instance, Some(row.folder_id)).await?
        }
        None => None,
    };
    // Another agent's say nothing of this one, until the conversation is its.
    let selection = ConversationSelection::parse(row.selector_state.as_deref())
        .filter(|_| home.kind() == instance.kind())
        .map(ConversationSelection::in_force);
    Ok(ConversationSource {
        conversation_id,
        instance,
        next,
        reason,
        stays: row.instance_pinned,
        gone,
        settings: selection.map(|selection| ConversationSettings {
            mode: selection.mode_id,
            next_mode: selection.composer_mode_id,
            options: selection.config_values,
        }),
        unsettled,
    })
}

/// Whether the conversation waits on `on`, in a new session that is to know only
/// the latest, for its next message.
fn waits_on(row: &conversation::Model, on: &AgentInstanceId) -> Result<bool, AppCommandError> {
    Ok(has_session(row) && source_of(row).map_err(failed)? != *on)
}

/// `next`, another agent's source: nothing of this one's can be copied there.
fn without_all(next: NextSource) -> NextSource {
    NextSource {
        keep_all: false,
        ..next
    }
}

/// How the conversation would go on with each of its agent's other sources,
/// in the order of the list. The one it only waits on is among them while all of
/// the conversation could be kept there instead.
#[codeg_macros::boxed_async]
pub async fn source_switch_options_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    conversation_id: i32,
) -> Result<Vec<SwitchOption>, AppCommandError> {
    let Some(moves) = manager.moves() else {
        return Ok(Vec::new());
    };
    let (row, on) = in_use(manager, &db.conn, conversation_id).await?;
    let waits = waits_on(&row, &on)?;
    let kind = on.kind();
    // The list shows the agent's own settings and the source that is the same
    // as one.
    let own = AgentInstanceId::default_for(kind);
    let same = route::own_as(db, &moves.data_dir, kind).await;
    let rows = agent_instance_service::list_rows(&db.conn, Some(kind), false).await?;
    let targets: Vec<AgentInstanceId> = rows
        .iter()
        .filter(|row| row.enabled)
        .filter_map(|row| agent_instance_service::id_of(row).ok())
        .filter(|id| *id != on || waits)
        .filter(|id| same.is_none() || *id != own)
        .filter(|id| on != own || Some(id) != same.as_ref())
        .collect();
    let mut options = switch::options(manager, conversation_id, &targets).await?;
    options.retain(|option| option.instance != on || option.can_keep_all);
    Ok(options)
}

/// How the conversation would go on with each other agent that is turned on, in
/// the order of the agents list.
#[codeg_macros::boxed_async]
pub async fn agent_switch_options_core(
    manager: &ConnectionManager,
    conversation_id: i32,
) -> Result<AgentSwitchOptions, AppCommandError> {
    switch::agent_options(manager, conversation_id).await
}

/// The model to use on `to` from now on for the one it lacks, when that is what
/// picking `model` there means.
async fn instead_of(
    moves: &AccountMoves,
    conversation_id: i32,
    on: &AgentInstanceId,
    to: &AgentInstanceId,
    model: Option<&String>,
) -> Option<String> {
    let model = model?;
    let now = moves.model_now(conversation_id, on).await;
    let goes = moves.model_on(conversation_id, &now, to).await;
    (!goes.same && goes.value.as_ref() != Some(model)).then(|| model.clone())
}

/// Asked once: from now on `instead` is what `to` uses for a model it lacks.
async fn keep_instead(
    conn: &DatabaseConnection,
    emitter: &EventEmitter,
    to: &AgentInstanceId,
    instead: Option<String>,
) {
    let Some(model) = instead else {
        return;
    };
    let patch = InstancePatch {
        fallback_model: Some(Some(model)),
        ..InstancePatch::default()
    };
    match agent_instance_service::update(conn, to, patch).await {
        Ok(_) => announce(emitter, to.kind()),
        Err(error) => tracing::warn!(target: "codeg_lib::commands::conversation_source",
            %to, %error, "the model to use instead wasn't kept"),
    }
}

/// Note `next`, another agent's source, for the user's next message: until that
/// goes out nothing changes. The agent the conversation of `row` is with takes
/// back the pick of another one. No lock: a switch that is at work looks at the
/// pick once more before it sends anything.
async fn pick_agent(
    moves: &AccountMoves,
    row: &conversation::Model,
    on: &AgentInstanceId,
    next: NextSource,
) -> Result<(), AppCommandError> {
    let (conn, id, to) = (&moves.db.conn, row.id, &next.instance);
    let picked = moves.next(id).await;
    if to == on && picked.as_ref().is_some_and(|picked| picked.instance == *to) {
        // It waits there for that message already.
        return Ok(());
    }
    let home = source_of(row).map_err(failed)?;
    let next = if has_session(row) && home == *to && on.kind() == to.kind() {
        None
    } else {
        // From another agent it always may go back to its own with its next message.
        let goes_back = has_session(row) && home.kind() == to.kind();
        let refused = if goes_back {
            None
        } else {
            conversation_source_service::cannot_switch(conn, row).await?
        };
        match refused {
            None => {}
            Some(CannotSwitch::SubAgent) => {
                return Err(AppCommandError::invalid_input(
                    "a subagent's conversation goes with its parent",
                ))
            }
            Some(CannotSwitch::Assistant) => {
                return Err(AppCommandError::invalid_input(
                    "an assistant's profile says which agent it runs on",
                ))
            }
            Some(_) => {
                return Err(AppCommandError::invalid_input(
                    "work that goes on by itself keeps its agent until it is over",
                ))
            }
        }
        let folder = Some(row.folder_id);
        if let Some(because) = picker::gone(&moves.db, &moves.data_dir, to, folder).await? {
            return Err(not_switched(to, format!("the connection {}", gone(&because))));
        }
        if on.kind() != to.kind() {
            let tasks = moves.at_work(id).await;
            if !next.may_end(&tasks) {
                return Err(is_busy(tasks));
            }
        }
        Some(next)
    };
    if picked != next {
        conversation_source_service::set_next(conn, id, next.as_ref()).await?;
        announce_conversation_source(&moves.emitter, id);
    }
    Ok(())
}

/// Have the conversation go on with `to`: at once, or with its next message
/// while a turn runs or before its first one. One that is stopped goes on as
/// its card would have it. The source it is on takes back what was picked for
/// the next one. Another agent's always waits for the user's next message.
#[allow(clippy::too_many_arguments)]
#[codeg_macros::boxed_async]
pub async fn source_switch_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    emitter: &EventEmitter,
    conversation_id: i32,
    to: AgentInstanceId,
    model: Option<String>,
    when: SwitchWhen,
    stop_background_work: bool,
    keep_all: bool,
    start: SwitchStart,
) -> Result<ConversationSource, AppCommandError> {
    let conn = &db.conn;
    let moves = manager.moves().ok_or_else(|| {
        AppCommandError::task_execution_failed("Codeg is still starting up".to_owned())
    })?;
    let model = model.filter(|model| !model.is_empty());
    let next = NextSource {
        start: start.clone(),
        // What the user agrees to end is what runs now.
        stops_work: match stop_background_work {
            true => moves.at_work(conversation_id).await,
            false => Vec::new(),
        },
        keep_all,
        ..NextSource::new(to.clone(), model.clone())
    };
    let sent = conversation_source_service::unsettled(conn, conversation_id).await?;
    // While a message is on its way to another agent, what is picked is for the one
    // after it.
    if sent.is_some() && !moves.is_changing(conversation_id) {
        // Nobody knows whether it arrived, unless that was just found out.
        drop(moves::decision_lock(conversation_id).lock().await);
        let sent = conversation_source_service::unsettled(conn, conversation_id).await?;
        if let Some(to) = sent {
            return Err(SourceError::Unsettled { to }.into());
        }
    }
    let (row, on) = in_use(manager, conn, conversation_id).await?;
    if switch::changes_agent(&row, &on, &to) || moves.is_changing(conversation_id) {
        let next = without_all(next);
        pick_agent(&moves, &row, &on, next).await?;
        return conversation_source_get_core(manager, db, conversation_id).await;
    }
    if row.kind == ConversationKind::Delegate {
        return Err(AppCommandError::invalid_input(
            "a subagent's conversation goes with its parent",
        ));
    }
    if when == SwitchWhen::Now {
        // Before the lock, which opening the conversation again takes.
        let instead = instead_of(&moves, conversation_id, &on, &to, model.as_ref()).await;
        let (model, stops_work) = (model.clone(), stop_background_work);
        let picked = stops::picked(conversation_id, &to, model, stops_work, keep_all).await?;
        match picked {
            MenuPick::NoStop => {}
            MenuPick::GoesOn => {
                keep_instead(conn, emitter, &to, instead).await;
                return conversation_source_get_core(manager, db, conversation_id).await;
            }
            MenuPick::Failed(message) => return Err(not_switched(&to, message)),
        }
    }
    let lock = moves::decision_lock(conversation_id);
    let deciding = lock.lock().await;
    let (row, on) = in_use(manager, conn, conversation_id).await?;
    if switch::changes_agent(&row, &on, &to) {
        // It went to another agent meanwhile.
        drop(deciding);
        let next = without_all(next);
        pick_agent(&moves, &row, &on, next).await?;
        return conversation_source_get_core(manager, db, conversation_id).await;
    }
    // The new session that waits there gives way to all of the conversation.
    let gives_way = keep_all && to == on && waits_on(&row, &on)?;
    if to == on && !gives_way {
        let picked = moves.next(conversation_id).await;
        // To have all of it there after all isn't as it stays.
        let picked = picked.map(|next| (next.instance, next.keep_all));
        // What waits there for the next message stays picked. So does what a
        // conversation is to begin on: it may be there by the rules only.
        let stays = !has_session(&row) || source_of(&row).map_err(failed)? != to;
        let next = stays.then_some((to, false));
        if picked != next {
            let next = next.map(|(instance, _)| NextSource::new(instance, None));
            conversation_source_service::set_next(conn, conversation_id, next.as_ref()).await?;
            announce_conversation_source(emitter, conversation_id);
        }
        drop(deciding);
        return conversation_source_get_core(manager, db, conversation_id).await;
    }

    if let Some(because) = picker::gone(db, &moves.data_dir, &to, Some(row.folder_id)).await? {
        return Err(not_switched(&to, format!("the connection {}", gone(&because))));
    }
    let instead = instead_of(&moves, conversation_id, &on, &to, model.as_ref()).await;
    let running = match moves.hosting(conversation_id).await {
        Some((live, host)) => host.turn_in_flight(&*live.state.read().await),
        None => false,
    };
    let mut switched = false;
    if when == SwitchWhen::Now && has_session(&row) && !running {
        let request = SwitchRequest {
            model,
            stop_background: stop_background_work,
            start,
            keep_all,
            ..SwitchRequest::new(conversation_id, to.clone(), PickReason::ByHand)
        };
        match switch::switch(manager, request).await {
            Ok(_) => switched = true,
            // One began meanwhile, or it waits for an answer first.
            Err(SwitchError::TurnRunning | SwitchError::NotOpen) => {}
            Err(SwitchError::Busy { tasks }) => return Err(is_busy(tasks)),
            Err(error) => return Err(not_switched(&to, error.to_string())),
        }
    }
    if !switched {
        conversation_source_service::set_next(conn, conversation_id, Some(&next)).await?;
        announce_conversation_source(emitter, conversation_id);
    }
    drop(deciding);
    keep_instead(conn, emitter, &to, instead).await;
    conversation_source_get_core(manager, db, conversation_id).await
}

/// The user's word on a message to another agent nobody knows the fate of
/// (`ConversationSource::unsettled`): the conversation goes on there
/// (`goes_on`), or with the agent it was with, and is opened with that one. The
/// request that took the message back has it in its answer.
#[codeg_macros::boxed_async]
pub async fn agent_switch_settle_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    conversation_id: i32,
    goes_on: bool,
) -> Result<AgentSwitchSettled, AppCommandError> {
    let moves = manager.moves().ok_or_else(|| {
        AppCommandError::task_execution_failed("Codeg is still starting up".to_owned())
    })?;
    // On a task of its own: a client that goes away in the middle leaves nothing
    // half done.
    let settled = tokio::spawn(async move {
        let lock = moves::decision_lock(conversation_id);
        let _deciding = lock.lock().await;
        let conn = &moves.db.conn;
        let pending = conversation_source_service::pending_move(conn, conversation_id).await?;
        let Some(pending) = pending else {
            // Someone else said so already.
            return Ok(None);
        };
        if conversation_source_service::unsettled_by(conn, &pending).await?.is_none() {
            return Ok(None);
        }
        moves
            .settle_change(conversation_id, goes_on)
            .await
            .map_err(failed)?;
        let text = pending.first_written.or(pending.first_message);
        let sent = pending.first_message_id.zip(text);
        let message = sent.filter(|_| !goes_on).map(|(id, text)| SettledMessage {
            id,
            text: moves::without_handoff(&text).to_owned(),
        });
        Ok::<_, AppCommandError>(message)
    });
    let message = settled.await.map_err(|error| {
        AppCommandError::task_execution_failed(format!("settling the switch stopped: {error}"))
    })??;
    let source = conversation_source_get_core(manager, db, conversation_id).await?;
    Ok(AgentSwitchSettled { source, message })
}

/// "Don't switch this conversation automatically", and its undoing. No
/// activity of the conversation's: `updated_at` stays.
#[codeg_macros::boxed_async]
pub async fn conversation_set_stays_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    conversation_id: i32,
    stays: bool,
) -> Result<(), AppCommandError> {
    let changed = conversation::Entity::update_many()
        .col_expr(conversation::Column::InstancePinned, Expr::value(stays))
        .filter(conversation::Column::Id.eq(conversation_id))
        .exec(&db.conn)
        .await
        .map_err(DbError::from)?;
    if changed.rows_affected == 0 {
        return Err(AppCommandError::not_found(format!(
            "there is no conversation {conversation_id}"
        )));
    }
    announce_conversation_source(emitter, conversation_id);
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn conversation_source_get(
    conversation_id: i32,
    manager: tauri::State<'_, ConnectionManager>,
    db: tauri::State<'_, AppDatabase>,
) -> Result<ConversationSource, AppCommandError> {
    conversation_source_get_core(&manager, &db, conversation_id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn source_switch_options(
    conversation_id: i32,
    manager: tauri::State<'_, ConnectionManager>,
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<SwitchOption>, AppCommandError> {
    source_switch_options_core(&manager, &db, conversation_id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn source_switch(
    conversation_id: i32,
    to: AgentInstanceId,
    model: Option<String>,
    when: SwitchWhen,
    stop_background_work: Option<bool>,
    keep_all: Option<bool>,
    start: Option<SwitchStart>,
    manager: tauri::State<'_, ConnectionManager>,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<ConversationSource, AppCommandError> {
    source_switch_core(
        &manager,
        &db,
        &EventEmitter::from_app(&app),
        conversation_id,
        to,
        model,
        when,
        stop_background_work.unwrap_or_default(),
        keep_all.unwrap_or_default(),
        start.unwrap_or_default(),
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn conversation_set_stays(
    conversation_id: i32,
    stays: bool,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<(), AppCommandError> {
    conversation_set_stays_core(&db, &EventEmitter::from_app(&app), conversation_id, stays).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn agent_switch_options(
    conversation_id: i32,
    manager: tauri::State<'_, ConnectionManager>,
) -> Result<AgentSwitchOptions, AppCommandError> {
    agent_switch_options_core(&manager, conversation_id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn agent_switch_settle(
    conversation_id: i32,
    goes_on: bool,
    manager: tauri::State<'_, ConnectionManager>,
    db: tauri::State<'_, AppDatabase>,
) -> Result<AgentSwitchSettled, AppCommandError> {
    agent_switch_settle_core(&manager, &db, conversation_id, goes_on).await
}
