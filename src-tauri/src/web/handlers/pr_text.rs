//! HTTP handlers of the pull request text generator — the web-mode mirror of
//! the Tauri commands in `commands::pr_text`, over the same core functions.

use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::pr_text::{
    delete_pr_text_settings_core, get_pr_text_settings_core, set_pr_text_settings_core,
    work_task_generate_pr_text_cancel_core, work_task_generate_pr_text_core,
};
use crate::work_task::pr_text::{GenerateRequest, GeneratedPrText, PrTextSettings};

/// Held for as long as the generation runs. A client that goes away drops the
/// handler's future, and the run's agent process with it.
pub async fn work_task_generate_pr_text(
    Extension(state): Extension<Arc<AppState>>,
    Json(request): Json<GenerateRequest>,
) -> Result<Json<GeneratedPrText>, AppCommandError> {
    let generated = work_task_generate_pr_text_core(
        &state.db,
        &state.connection_manager,
        &state.data_dir,
        request,
    )
    .await?;
    Ok(Json(generated))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelParams {
    pub request_id: String,
}

pub async fn work_task_generate_pr_text_cancel(
    Json(params): Json<CancelParams>,
) -> Result<Json<()>, AppCommandError> {
    work_task_generate_pr_text_cancel_core(&params.request_id);
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetSettingsParams {
    #[serde(default)]
    pub folder_id: Option<i32>,
}

pub async fn get_pr_text_settings(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<GetSettingsParams>,
) -> Result<Json<Option<PrTextSettings>>, AppCommandError> {
    Ok(Json(
        get_pr_text_settings_core(&state.db, params.folder_id).await,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSettingsParams {
    #[serde(default)]
    pub folder_id: Option<i32>,
    pub settings: PrTextSettings,
}

pub async fn set_pr_text_settings(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetSettingsParams>,
) -> Result<Json<PrTextSettings>, AppCommandError> {
    let saved = set_pr_text_settings_core(&state.db, params.folder_id, params.settings).await?;
    Ok(Json(saved))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSettingsParams {
    pub folder_id: i32,
}

pub async fn delete_pr_text_settings(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DeleteSettingsParams>,
) -> Result<Json<()>, AppCommandError> {
    delete_pr_text_settings_core(&state.db, params.folder_id).await?;
    Ok(Json(()))
}
