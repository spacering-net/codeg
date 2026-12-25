//! HTTP handlers for `commands::agent_instances` (tasks B1, B4): `POST
//! /api/agent_instances_*`, answered by the same `_core` fns as the Tauri
//! commands. Not relay-forbidden: they manage agents, not who may reach this
//! computer (DESIGN §8A "Phone and relay").

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::Extension;
use axum::routing::post;
use axum::{Json, Router};
use codeg_protocol::agent::{AccountMode, AgentInstanceId, InstanceSummary};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::agent_instances::{
    self as commands, CreateAgentInstanceInput, UpdateAgentInstanceInput,
};

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/agent_instances_list", post(agent_instances_list))
        .route("/agent_instances_create", post(agent_instances_create))
        .route("/agent_instances_update", post(agent_instances_update))
        .route(
            "/agent_instances_set_backup_order",
            post(agent_instances_set_backup_order),
        )
        .route("/agent_instances_delete", post(agent_instances_delete))
        .route(
            "/agent_instances_repair_sharing",
            post(agent_instances_repair_sharing),
        )
        .route("/agent_instances_get_env", post(agent_instances_get_env))
        .route(
            "/agent_instances_account_modes",
            post(agent_instances_account_modes),
        )
        .route(
            "/agent_instances_get_auto_switch",
            post(agent_instances_get_auto_switch),
        )
        .route(
            "/agent_instances_set_auto_switch",
            post(agent_instances_set_auto_switch),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    #[serde(default)]
    pub include_removed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateParams {
    pub input: CreateAgentInstanceInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateParams {
    pub id: AgentInstanceId,
    pub patch: UpdateAgentInstanceInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBackupOrderParams {
    pub kind: String,
    pub ids: Vec<AgentInstanceId>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteParams {
    pub id: AgentInstanceId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairSharingParams {
    pub id: AgentInstanceId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetEnvParams {
    pub id: AgentInstanceId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountModesParams {
    pub kind: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetAutoSwitchParams {
    pub on: bool,
}

pub async fn agent_instances_list(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ListParams>,
) -> Result<Json<Vec<InstanceSummary>>, AppCommandError> {
    commands::agent_instances_list_core(&state.db.conn, params.include_removed)
        .await
        .map(Json)
}

pub async fn agent_instances_create(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CreateParams>,
) -> Result<Json<InstanceSummary>, AppCommandError> {
    commands::agent_instances_create_core(&state.db, &state.emitter, &state.data_dir, params.input)
        .await
        .map(Json)
}

pub async fn agent_instances_update(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateParams>,
) -> Result<Json<InstanceSummary>, AppCommandError> {
    commands::agent_instances_update_core(&state.db.conn, &state.emitter, params.id, params.patch)
        .await
        .map(Json)
}

pub async fn agent_instances_set_backup_order(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetBackupOrderParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::agent_instances_set_backup_order_core(
        &state.db.conn,
        &state.emitter,
        params.kind,
        params.ids,
    )
    .await
    .map(Json)
}

pub async fn agent_instances_delete(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DeleteParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::agent_instances_delete_core(
        &state.db,
        &state.connection_manager,
        &state.emitter,
        &state.data_dir,
        params.id,
    )
    .await
    .map(Json)
}

pub async fn agent_instances_repair_sharing(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<RepairSharingParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::agent_instances_repair_sharing_core(
        &state.db,
        &state.emitter,
        &state.data_dir,
        params.id,
    )
    .await
    .map(Json)
}

pub async fn agent_instances_get_env(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<GetEnvParams>,
) -> Result<Json<BTreeMap<String, String>>, AppCommandError> {
    commands::agent_instances_get_env_core(&state.db.conn, params.id)
        .await
        .map(Json)
}

pub async fn agent_instances_account_modes(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AccountModesParams>,
) -> Result<Json<Vec<AccountMode>>, AppCommandError> {
    commands::agent_instances_account_modes_core(&state.db, &state.data_dir, &params.kind)
        .await
        .map(Json)
}

pub async fn agent_instances_get_auto_switch(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<bool>, AppCommandError> {
    commands::agent_instances_get_auto_switch_core(&state.db.conn)
        .await
        .map(Json)
}

pub async fn agent_instances_set_auto_switch(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetAutoSwitchParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::agent_instances_set_auto_switch_core(&state.db.conn, params.on)
        .await
        .map(Json)
}
