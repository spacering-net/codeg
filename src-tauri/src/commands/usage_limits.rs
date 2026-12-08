//! The usage-limits page's commands: what to draw, a refresh, the settings.

use std::path::Path;

use crate::app_error::AppCommandError;
use crate::db::AppDatabase;
use crate::usage_limits::model::{UsageLimitsSettings, UsageLimitsSnapshot};
use crate::usage_limits::service;
use crate::web::event_bridge::EventEmitter;

pub async fn usage_limits_snapshot_core(db: &AppDatabase, data_dir: &Path) -> UsageLimitsSnapshot {
    service::snapshot(db, data_dir).await
}

/// `manual`: the user pressed refresh, which skips only the schedule.
/// `ids`: just these reports.
pub async fn usage_limits_refresh_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    ids: Option<Vec<String>>,
    manual: bool,
) -> UsageLimitsSnapshot {
    service::refresh(db, emitter, data_dir, ids, manual).await
}

pub async fn usage_limits_save_settings_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    settings: UsageLimitsSettings,
) -> Result<UsageLimitsSnapshot, AppCommandError> {
    service::save_settings(db, emitter, data_dir, settings)
        .await
        .map_err(AppCommandError::from)
}

#[cfg(feature = "tauri-runtime")]
fn app_data_dir(app: &tauri::AppHandle) -> std::path::PathBuf {
    use tauri::Manager;
    app.path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn usage_limits_snapshot(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
) -> Result<UsageLimitsSnapshot, AppCommandError> {
    Ok(usage_limits_snapshot_core(&db, &app_data_dir(&app)).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn usage_limits_refresh(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    ids: Option<Vec<String>>,
    manual: Option<bool>,
) -> Result<UsageLimitsSnapshot, AppCommandError> {
    let emitter = EventEmitter::from_app(&app);
    Ok(usage_limits_refresh_core(
        &db,
        &emitter,
        &app_data_dir(&app),
        ids,
        manual.unwrap_or(false),
    )
    .await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn usage_limits_save_settings(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    settings: UsageLimitsSettings,
) -> Result<UsageLimitsSnapshot, AppCommandError> {
    let emitter = EventEmitter::from_app(&app);
    usage_limits_save_settings_core(&db, &emitter, &app_data_dir(&app), settings).await
}
