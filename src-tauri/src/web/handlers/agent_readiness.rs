//! HTTP handlers for `commands::agent_readiness` (task B7): `POST
//! /api/agent_readiness_*`, answered by the same `_core` fns as the Tauri
//! commands.

use std::sync::Arc;

use axum::extract::Extension;
use axum::routing::post;
use axum::{Json, Router};
use codeg_protocol::agent::{AgentInstanceId, ReadinessFix, ReadinessSnapshot};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::agent_readiness::{self as commands, RunUpdateResult};
use crate::models::agent::AgentType;
use crate::readiness::{InstanceDiagnostics, InstanceInstallPlan};

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/agent_readiness_list", post(agent_readiness_list))
        .route("/agent_readiness_refresh", post(agent_readiness_refresh))
        .route("/agent_readiness_apply_fix", post(agent_readiness_apply_fix))
        .route("/agent_readiness_upgrade", post(agent_readiness_upgrade))
        .route(
            "/agent_readiness_cancel_install",
            post(agent_readiness_cancel_install),
        )
        .route(
            "/agent_readiness_install_plan",
            post(agent_readiness_install_plan),
        )
        .route(
            "/agent_readiness_diagnostics",
            post(agent_readiness_diagnostics),
        )
        .route(
            "/agent_readiness_choose_binary",
            post(agent_readiness_choose_binary),
        )
        .route("/agent_readiness_run_update", post(agent_readiness_run_update))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshParams {
    #[serde(default)]
    pub instance: Option<AgentInstanceId>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyFixParams {
    pub instance: AgentInstanceId,
    pub fix: ReadinessFix,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeParams {
    pub agents: Vec<AgentType>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceParams {
    pub instance: AgentInstanceId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChooseBinaryParams {
    pub instance: AgentInstanceId,
    pub path: String,
}

pub async fn agent_readiness_list(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<ReadinessSnapshot>>, AppCommandError> {
    commands::agent_readiness_list_core(&state.readiness)
        .await
        .map(Json)
}

pub async fn agent_readiness_refresh(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<RefreshParams>,
) -> Result<Json<Vec<ReadinessSnapshot>>, AppCommandError> {
    commands::agent_readiness_refresh_core(
        &state.readiness,
        &state.sign_in,
        &state.db,
        &state.emitter,
        params.instance,
    )
    .await
    .map(Json)
}

pub async fn agent_readiness_apply_fix(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ApplyFixParams>,
) -> Result<Json<ReadinessSnapshot>, AppCommandError> {
    commands::agent_readiness_apply_fix_core(&state.readiness, params.instance, params.fix)
        .await
        .map(Json)
}

pub async fn agent_readiness_upgrade(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpgradeParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::agent_readiness_upgrade_core(&state.readiness, params.agents)
        .await
        .map(Json)
}

pub async fn agent_readiness_cancel_install(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InstanceParams>,
) -> Result<Json<ReadinessSnapshot>, AppCommandError> {
    commands::agent_readiness_cancel_install_core(&state.readiness, params.instance)
        .await
        .map(Json)
}

pub async fn agent_readiness_install_plan(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InstanceParams>,
) -> Result<Json<InstanceInstallPlan>, AppCommandError> {
    commands::agent_readiness_install_plan_core(&state.readiness, params.instance)
        .await
        .map(Json)
}

pub async fn agent_readiness_diagnostics(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InstanceParams>,
) -> Result<Json<InstanceDiagnostics>, AppCommandError> {
    commands::agent_readiness_diagnostics_core(&state.readiness, params.instance)
        .await
        .map(Json)
}

pub async fn agent_readiness_choose_binary(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ChooseBinaryParams>,
) -> Result<Json<ReadinessSnapshot>, AppCommandError> {
    commands::agent_readiness_choose_binary_core(&state.readiness, params.instance, params.path)
        .await
        .map(Json)
}

pub async fn agent_readiness_run_update(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InstanceParams>,
) -> Result<Json<RunUpdateResult>, AppCommandError> {
    commands::agent_readiness_run_update_core(&state.readiness, params.instance)
        .await
        .map(Json)
}
