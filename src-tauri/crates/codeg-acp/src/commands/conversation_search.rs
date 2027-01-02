//! `conversation_search*` and `conversation_find`: the search over titles and
//! what conversations say (`crate::conversation_search`). Each `_core` fn
//! answers the Tauri command and the HTTP route alike.

use std::path::Path;

use crate::acp::manager::ConnectionManager;
use crate::app_error::AppCommandError;
use crate::conversation_search as engine;
use crate::db::service::conversation_search_service as store;
use crate::db::AppDatabase;
use crate::models::conversation_search::{
    ConversationFindMatch, ConversationPlace, ConversationSearchQuery, ConversationSearchResults,
    ConversationSearchStatus,
};
use crate::web::event_bridge::{emit_event, EventEmitter, CONVERSATION_SEARCH_STATUS_EVENT};

#[codeg_macros::boxed_async]
pub async fn conversation_search_core(
    db: &AppDatabase,
    query: ConversationSearchQuery,
) -> Result<ConversationSearchResults, AppCommandError> {
    store::search(&db.conn, &query)
        .await
        .map_err(AppCommandError::from)
}

#[codeg_macros::boxed_async]
pub async fn conversation_search_locate_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    match_id: i64,
    connection_id: Option<String>,
) -> Result<Option<ConversationPlace>, AppCommandError> {
    engine::locate(
        manager,
        db,
        data_dir,
        conversation_id,
        match_id,
        connection_id,
    )
    .await
}

#[codeg_macros::boxed_async]
pub async fn conversation_search_status_core(
    db: &AppDatabase,
) -> Result<ConversationSearchStatus, AppCommandError> {
    store::status(&db.conn).await.map_err(AppCommandError::from)
}

/// Turning it off drops what was kept, for good where the agent's own
/// transcript is gone.
#[codeg_macros::boxed_async]
pub async fn conversation_search_set_enabled_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    enabled: bool,
) -> Result<ConversationSearchStatus, AppCommandError> {
    store::set_enabled(&db.conn, enabled)
        .await
        .map_err(AppCommandError::from)?;
    if enabled {
        engine::wake();
    }
    let status = conversation_search_status_core(db).await?;
    emit_event(emitter, CONVERSATION_SEARCH_STATUS_EVENT, &status);
    Ok(status)
}

#[codeg_macros::boxed_async]
pub async fn conversation_find_core(
    manager: &ConnectionManager,
    db: &AppDatabase,
    data_dir: &Path,
    conversation_id: i32,
    query: String,
    connection_id: Option<String>,
) -> Result<Vec<ConversationFindMatch>, AppCommandError> {
    engine::find(
        manager,
        db,
        data_dir,
        conversation_id,
        &query,
        connection_id,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
fn app_data_dir(app_handle: &tauri::AppHandle) -> std::path::PathBuf {
    use tauri::Manager;
    app_handle
        .path()
        .app_data_dir()
        .map(|dir| crate::paths::resolve_effective_data_dir(&dir))
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn conversation_search(
    db: tauri::State<'_, AppDatabase>,
    query: ConversationSearchQuery,
) -> Result<ConversationSearchResults, AppCommandError> {
    conversation_search_core(&db, query).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn conversation_search_locate(
    manager: tauri::State<'_, ConnectionManager>,
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    conversation_id: i32,
    match_id: i64,
    connection_id: Option<String>,
) -> Result<Option<ConversationPlace>, AppCommandError> {
    conversation_search_locate_core(
        &manager,
        &db,
        &app_data_dir(&app_handle),
        conversation_id,
        match_id,
        connection_id,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn conversation_search_status(
    db: tauri::State<'_, AppDatabase>,
) -> Result<ConversationSearchStatus, AppCommandError> {
    conversation_search_status_core(&db).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn conversation_search_set_enabled(
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    enabled: bool,
) -> Result<ConversationSearchStatus, AppCommandError> {
    conversation_search_set_enabled_core(&db, &EventEmitter::from_app(&app_handle), enabled).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn conversation_find(
    manager: tauri::State<'_, ConnectionManager>,
    db: tauri::State<'_, AppDatabase>,
    app_handle: tauri::AppHandle,
    conversation_id: i32,
    query: String,
    connection_id: Option<String>,
) -> Result<Vec<ConversationFindMatch>, AppCommandError> {
    conversation_find_core(
        &manager,
        &db,
        &app_data_dir(&app_handle),
        conversation_id,
        query,
        connection_id,
    )
    .await
}
