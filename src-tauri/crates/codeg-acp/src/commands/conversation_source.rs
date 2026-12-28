//! The source a conversation runs on, and changing it: the menu beside the
//! model's, over `sources::switch`.

use codeg_protocol::agent::{
    AgentInstanceId, ConversationSettings, ConversationSource, MoveError, NextPick, PickReason,
    SwitchOption, SwitchStart, SwitchWhen,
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
use crate::sources::before::{gone, has_session};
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

/// The source the conversation goes on with: where a new session of it waits,
/// else the one it is written on. One that hasn't begun is on the one it was
/// opened on.
async fn in_use(
    manager: &ConnectionManager,
    conn: &DatabaseConnection,
    row: &conversation::Model,
) -> Result<AgentInstanceId, AppCommandError> {
    if !has_session(row) {
        let live = manager.connection_of(row.id).await;
        if let Some(host) = live.and_then(|live| session_host::of(&live.id)) {
            return Ok(host.launch().instance);
        }
    }
    let waiting = moves::waiting_handoff(conn, row.id).await.map_err(failed)?;
    match waiting {
        Some(waiting) => Ok(waiting),
        None => source_of(row).map_err(failed),
    }
}

/// What the conversation runs on.
#[codeg_macros::boxed_async]
pub async fn conversation_source_get_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    conversation_id: i32,
) -> Result<ConversationSource, AppCommandError> {
    let row = row_of(&db.conn, conversation_id).await?;
    let instance = in_use(manager, &db.conn, &row).await?;
    let remembered = conversation_source_service::get(&db.conn, conversation_id).await?;
    let next = remembered
        .as_ref()
        .and_then(conversation_source_service::next_of)
        .filter(|next| next.instance != instance)
        .map(|next| NextPick {
            instance: next.instance,
            model: next.model,
            start: next.start,
        });
    let reason = if has_session(&row) && source_of(&row).map_err(failed)? != instance {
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
    Ok(ConversationSource {
        conversation_id,
        instance,
        next,
        reason,
        stays: row.instance_pinned,
        gone,
        settings: ConversationSelection::parse(row.selector_state.as_deref()).map(|selection| {
            ConversationSettings {
                mode: selection.mode_id,
                next_mode: selection.composer_mode_id,
                options: selection.config_values,
            }
        }),
        unsettled: None,
    })
}

/// How the conversation would go on with each of its agent's other sources,
/// in the order of the list.
#[codeg_macros::boxed_async]
pub async fn source_switch_options_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    conversation_id: i32,
) -> Result<Vec<SwitchOption>, AppCommandError> {
    let Some(moves) = manager.moves() else {
        return Ok(Vec::new());
    };
    let row = row_of(&db.conn, conversation_id).await?;
    let on = in_use(manager, &db.conn, &row).await?;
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
        .filter(|id| *id != on)
        .filter(|id| same.is_none() || *id != own)
        .filter(|id| on != own || Some(id) != same.as_ref())
        .collect();
    switch::options(manager, conversation_id, &targets).await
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

/// Have the conversation go on with `to`: at once, or with its next message
/// while a turn runs or before its first one. One that is stopped goes on as
/// its card would have it. The source it is on takes back what was picked for
/// the next one.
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
    start: SwitchStart,
) -> Result<ConversationSource, AppCommandError> {
    let conn = &db.conn;
    let moves = manager.moves().ok_or_else(|| {
        AppCommandError::task_execution_failed("Codeg is still starting up".to_owned())
    })?;
    let row = row_of(conn, conversation_id).await?;
    if row.agent_type != to.kind().as_wire() {
        return Err(AppCommandError::invalid_input(format!(
            "{to} is not a connection of this conversation's agent"
        )));
    }
    if row.kind == ConversationKind::Delegate {
        return Err(AppCommandError::invalid_input(
            "a subagent's conversation goes with its parent",
        ));
    }
    let model = model.filter(|model| !model.is_empty());
    if when == SwitchWhen::Now {
        // Before the lock, which opening the conversation again takes.
        let on = in_use(manager, conn, &row).await?;
        let instead = instead_of(&moves, conversation_id, &on, &to, model.as_ref()).await;
        let picked =
            stops::picked(conversation_id, &to, model.clone(), stop_background_work).await?;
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
    let row = row_of(conn, conversation_id).await?;
    let on = in_use(manager, conn, &row).await?;
    if to == on {
        let picked = moves.next(conversation_id).await.map(|next| next.instance);
        // What waits there for the next message stays picked. So does what a
        // conversation is to begin on: it may be there by the rules only.
        let stays = !has_session(&row) || source_of(&row).map_err(failed)? != to;
        let next = stays.then_some(to);
        if picked != next {
            let next = next.map(|instance| NextSource {
                instance,
                model: None,
            });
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
            model: model.clone(),
            stop_background: stop_background_work,
            start: start.clone(),
            ..SwitchRequest::new(conversation_id, to.clone(), PickReason::ByHand)
        };
        match switch::switch(manager, request).await {
            Ok(_) => switched = true,
            // One began meanwhile, or it waits for an answer first.
            Err(SwitchError::TurnRunning | SwitchError::NotOpen) => {}
            Err(SwitchError::Busy { tasks }) => {
                let message = SwitchError::Busy {
                    tasks: tasks.clone(),
                }
                .to_string();
                let params = serde_json::json!({ "tasks": tasks });
                return Err(AppCommandError::new(AppErrorCode::SourceBusy, message)
                    .with_params(params));
            }
            Err(error) => return Err(not_switched(&to, error.to_string())),
        }
    }
    if !switched {
        let next = NextSource {
            start,
            stops_work: stop_background_work,
            ..NextSource::new(to.clone(), model)
        };
        conversation_source_service::set_next(conn, conversation_id, Some(&next)).await?;
        announce_conversation_source(emitter, conversation_id);
    }
    drop(deciding);
    keep_instead(conn, emitter, &to, instead).await;
    conversation_source_get_core(manager, db, conversation_id).await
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
