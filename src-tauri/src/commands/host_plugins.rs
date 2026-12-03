use std::sync::Arc;

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
#[cfg(feature = "tauri-runtime")]
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::{entities::conversation, error::DbError, AppDatabase};
use crate::host_plugins::source::{self, PluginIndex, Registry};
use crate::host_plugins::{
    ExpectedPlugin, HostPlugins, InstallPreview, InstalledPlugin, Mutation, PluginSettings,
    PluginUpdate, SettingsChangedEvent, SettingsRequest, TimelineItem, TransformRequest,
    TransformResult, UsageQueryResult, CATALOG_CHANGED, SETTINGS_CHANGED,
};
use crate::web::event_bridge::{emit_event, EventEmitter};

pub async fn apply_core(
    plugins: &Arc<HostPlugins>,
    emitter: &EventEmitter,
    mutation: Mutation,
) -> Result<Vec<InstalledPlugin>, AppCommandError> {
    let catalog = plugins.apply_with_events(mutation, emitter).await?;
    emit_event(emitter, CATALOG_CHANGED, ());
    plugins.emit_provider_changes(emitter);
    Ok(catalog)
}

pub async fn preview_install_core(
    plugins: &HostPlugins,
    input: &str,
    registry: Registry,
    expected: Option<ExpectedPlugin>,
) -> Result<InstallPreview, AppCommandError> {
    plugins.preview_install(input, registry, expected).await
}

pub fn confirm_install_core(
    plugins: &HostPlugins,
    emitter: &EventEmitter,
    ticket: Uuid,
) -> Result<Vec<InstalledPlugin>, AppCommandError> {
    let catalog = plugins.confirm_install(ticket)?;
    emit_event(emitter, CATALOG_CHANGED, ());
    Ok(catalog)
}

pub async fn update_core(
    plugins: &HostPlugins,
    emitter: &EventEmitter,
    plugin_id: &str,
) -> Result<PluginUpdate, AppCommandError> {
    let update = plugins.update_with_events(plugin_id, emitter).await?;
    if update.updated {
        emit_event(emitter, CATALOG_CHANGED, ());
        plugins.emit_provider_changes(emitter);
    }
    Ok(update)
}

pub async fn fetch_index_core(url: &str) -> Result<PluginIndex, AppCommandError> {
    source::fetch_index(url).await
}

pub async fn usage_query_core(
    plugins: &Arc<HostPlugins>,
    plugin_id: &str,
    source_id: &str,
    locale: Option<&str>,
) -> Result<UsageQueryResult, AppCommandError> {
    plugins.usage_query(plugin_id, source_id, locale).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_usage_query(
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    plugin_id: String,
    source_id: String,
    locale: Option<String>,
) -> Result<UsageQueryResult, AppCommandError> {
    usage_query_core(&plugins, &plugin_id, &source_id, locale.as_deref()).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_list(
    plugins: tauri::State<'_, Arc<HostPlugins>>,
) -> Result<Vec<InstalledPlugin>, AppCommandError> {
    plugins.list()
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_apply(
    app: tauri::AppHandle,
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    mutation: Mutation,
) -> Result<Vec<InstalledPlugin>, AppCommandError> {
    apply_core(&plugins, &EventEmitter::from_app(&app), mutation).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_activity(
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    plugin_id: String,
    folder_id: i32,
) -> Result<Vec<crate::host_plugins::TurnActivity>, AppCommandError> {
    plugins.activity(&plugin_id, folder_id)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_update(
    app: tauri::AppHandle,
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    plugin_id: String,
) -> Result<PluginUpdate, AppCommandError> {
    update_core(&plugins, &EventEmitter::from_app(&app), &plugin_id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_fetch_index(url: String) -> Result<PluginIndex, AppCommandError> {
    fetch_index_core(&url).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_preview_install(
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    input: String,
    registry: Registry,
    expected: Option<ExpectedPlugin>,
) -> Result<InstallPreview, AppCommandError> {
    preview_install_core(&plugins, &input, registry, expected).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_confirm_install(
    app: tauri::AppHandle,
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    ticket: Uuid,
) -> Result<Vec<InstalledPlugin>, AppCommandError> {
    confirm_install_core(&plugins, &EventEmitter::from_app(&app), ticket)
}

pub async fn call_core(
    plugins: &Arc<HostPlugins>,
    db: &AppDatabase,
    emitter: &EventEmitter,
    plugin_id: String,
    method: String,
    input: Value,
    conversation_id: Option<i32>,
) -> Result<Value, AppCommandError> {
    if let Some(id) = conversation_id {
        require_saved_conversation(db, id).await?;
    }
    plugins
        .call_with_timeline(&plugin_id, method, input, conversation_id, Some(emitter))
        .await
}

async fn require_saved_conversation(db: &AppDatabase, id: i32) -> Result<(), AppCommandError> {
    if id <= 0 {
        return Err(AppCommandError::invalid_input(
            "A positive conversation ID is required",
        ));
    }
    let conversation = conversation::Entity::find_by_id(id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(&db.conn)
        .await
        .map_err(DbError::from)?;
    conversation
        .map(|_| ())
        .ok_or_else(|| AppCommandError::not_found("Conversation not found"))
}

pub async fn timeline_list_core(
    plugins: &Arc<HostPlugins>,
    db: &AppDatabase,
    conversation_id: i32,
) -> Result<Vec<TimelineItem>, AppCommandError> {
    require_saved_conversation(db, conversation_id).await?;
    let plugins = plugins.clone();
    tokio::task::spawn_blocking(move || plugins.timeline_list(conversation_id))
        .await
        .map_err(|_| {
            AppCommandError::new(
                AppErrorCode::TaskExecutionFailed,
                "Plugin timeline read stopped",
            )
        })?
}

pub async fn timeline_transform_core(
    plugins: &Arc<HostPlugins>,
    db: &AppDatabase,
    emitter: &EventEmitter,
    request: TransformRequest,
) -> Result<TransformResult, AppCommandError> {
    request.validate()?;
    if let Some(id) = request.conversation_id {
        require_saved_conversation(db, id).await?;
    }
    plugins.timeline_transform(request, emitter).await
}

pub async fn client_html_core(
    plugins: &Arc<HostPlugins>,
    plugin_id: String,
) -> Result<Arc<str>, AppCommandError> {
    let plugins = plugins.clone();
    tokio::task::spawn_blocking(move || plugins.client_html(&plugin_id))
        .await
        .map_err(|_| {
            AppCommandError::new(
                crate::app_error::AppErrorCode::TaskExecutionFailed,
                "Plugin client HTML operation stopped",
            )
        })?
}

pub async fn settings_core(
    plugins: &Arc<HostPlugins>,
    emitter: &EventEmitter,
    plugin_id: String,
    request: SettingsRequest,
) -> Result<PluginSettings, AppCommandError> {
    let plugins = plugins.clone();
    let saved = matches!(request, SettingsRequest::Save { .. });
    let id = plugin_id.clone();
    let settings = tokio::task::spawn_blocking(move || match request {
        SettingsRequest::Read => plugins.settings(&id),
        SettingsRequest::Save { revision, value } => plugins.save_settings(&id, revision, value),
    })
    .await
    .map_err(|_| {
        AppCommandError::new(
            crate::app_error::AppErrorCode::TaskExecutionFailed,
            "Plugin settings operation stopped",
        )
    })??;
    if saved {
        emit_event(
            emitter,
            SETTINGS_CHANGED,
            SettingsChangedEvent {
                plugin_id,
                revision: settings.revision,
            },
        );
    }
    Ok(settings)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_call(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    plugin_id: String,
    method: String,
    input: Value,
    conversation_id: Option<i32>,
) -> Result<Value, AppCommandError> {
    call_core(
        &plugins,
        &db,
        &EventEmitter::from_app(&app),
        plugin_id,
        method,
        input,
        conversation_id,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_timeline_list(
    db: tauri::State<'_, AppDatabase>,
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    conversation_id: i32,
) -> Result<Vec<TimelineItem>, AppCommandError> {
    timeline_list_core(&plugins, &db, conversation_id).await
}

#[cfg(feature = "tauri-runtime")]
fn parse_timeline_transform_body(
    body: &tauri::ipc::InvokeBody,
) -> Result<TransformRequest, AppCommandError> {
    let tauri::ipc::InvokeBody::Json(payload) = body else {
        return Err(AppCommandError::invalid_input(
            "Expected a JSON timeline transform request",
        ));
    };
    TransformRequest::deserialize(payload)
        .map_err(|_| AppCommandError::invalid_input("Invalid timeline transform request"))
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_timeline_transform(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    request: tauri::ipc::Request<'_>,
) -> Result<TransformResult, AppCommandError> {
    timeline_transform_core(
        &plugins,
        &db,
        &EventEmitter::from_app(&app),
        parse_timeline_transform_body(request.body())?,
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_client_html(
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    plugin_id: String,
) -> Result<Arc<str>, AppCommandError> {
    client_html_core(&plugins, plugin_id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn host_plugins_settings(
    app: tauri::AppHandle,
    plugins: tauri::State<'_, Arc<HostPlugins>>,
    plugin_id: String,
    request: SettingsRequest,
) -> Result<PluginSettings, AppCommandError> {
    settings_core(&plugins, &EventEmitter::from_app(&app), plugin_id, request).await
}
