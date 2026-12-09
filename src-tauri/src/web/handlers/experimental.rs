//! The "Experimental" settings group over HTTP: the same two calls as the
//! desktop's Tauri commands (`crate::commands::experimental`).

use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::experimental::{self as core, ExperimentalFeature, ExperimentalSettings};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetExperimentalFeatureParams {
    pub feature: ExperimentalFeature,
    pub enabled: bool,
}

pub async fn get_experimental_settings(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<ExperimentalSettings>, AppCommandError> {
    Ok(Json(
        core::get_experimental_settings_core(&state.db.conn).await,
    ))
}

pub async fn set_experimental_feature(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetExperimentalFeatureParams>,
) -> Result<Json<ExperimentalSettings>, AppCommandError> {
    let settings = core::set_experimental_feature_core(
        &state.db.conn,
        &state.extensions_switch,
        &state.emitter,
        params.feature,
        params.enabled,
    )
    .await?;
    Ok(Json(settings))
}
