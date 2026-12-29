//! "Continue conversations after a restart" over HTTP: the same two calls as the
//! desktop's Tauri commands (`crate::commands::after_restart`).

use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::after_restart as core;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetContinueAfterRestartParams {
    pub enabled: bool,
}

pub async fn get_continue_after_restart(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<bool>, AppCommandError> {
    let on = core::get_continue_after_restart_core(&state.db.conn).await?;
    Ok(Json(on))
}

pub async fn set_continue_after_restart(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetContinueAfterRestartParams>,
) -> Result<Json<()>, AppCommandError> {
    core::set_continue_after_restart_core(&state.db.conn, params.enabled).await?;
    Ok(Json(()))
}
