use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::model_provider as mp_commands;
use crate::models::model_provider::ModelProviderInfo;

// ---------------------------------------------------------------------------
// Param structs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct CreateModelProviderParams {
    pub input: mp_commands::ModelProviderInput,
}

#[derive(Deserialize)]
pub struct UpdateModelProviderParams {
    pub input: mp_commands::ModelProviderUpdateInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProviderIdParams {
    pub id: i32,
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

pub async fn list_model_providers(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<ModelProviderInfo>>, AppCommandError> {
    let result = mp_commands::list_model_providers_core(&state.db).await?;
    Ok(Json(result))
}

pub async fn create_model_provider(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CreateModelProviderParams>,
) -> Result<Json<ModelProviderInfo>, AppCommandError> {
    let result = mp_commands::create_model_provider_core(&state.db, params.input).await?;
    Ok(Json(result))
}

pub async fn update_model_provider(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateModelProviderParams>,
) -> Result<Json<mp_commands::UpdateModelProviderResult>, AppCommandError> {
    let result = mp_commands::update_model_provider_core(
        &state.db,
        &state.data_dir,
        params.input,
        &state.emitter,
    )
    .await?;
    Ok(Json(result))
}

pub async fn delete_model_provider(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ModelProviderIdParams>,
) -> Result<Json<()>, AppCommandError> {
    mp_commands::delete_model_provider_core(&state.db, &state.data_dir, &state.emitter, params.id)
        .await?;
    Ok(Json(()))
}

pub async fn model_provider_delete_impact(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ModelProviderIdParams>,
) -> Result<Json<mp_commands::ProviderDeleteImpact>, AppCommandError> {
    mp_commands::model_provider_delete_impact_core(&state.db, &state.data_dir, params.id)
        .await
        .map(Json)
}

pub async fn model_provider_reveal_key(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ModelProviderIdParams>,
) -> Result<Json<String>, AppCommandError> {
    mp_commands::model_provider_reveal_key_core(&state.db, params.id)
        .await
        .map(Json)
}

pub async fn model_provider_test(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<mp_commands::ModelProviderTestParams>,
) -> Result<Json<mp_commands::ModelProviderTestResult>, AppCommandError> {
    mp_commands::model_provider_test_core(&state.db, params)
        .await
        .map(Json)
}

#[derive(Deserialize)]
pub struct ListProviderModelsBody {
    pub params: mp_commands::ListProviderModelsParams,
}

pub async fn list_provider_models(
    Extension(state): Extension<Arc<AppState>>,
    Json(body): Json<ListProviderModelsBody>,
) -> Result<Json<crate::acp::provider_models::ModelList>, AppCommandError> {
    mp_commands::list_provider_models_core(&state.db, &state.data_dir, body.params)
        .await
        .map(Json)
}
