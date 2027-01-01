//! HTTP handlers for `commands::sources`: `POST /api/source*`, answered by
//! the same `_core` fns as the Tauri commands. Not relay-forbidden: they
//! manage agents, not who may reach this computer, and never answer a key.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Extension};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use codeg_acp::source_conversion::{self, UpgradeNote};
use codeg_acp::sources::built_in::BuiltInProvider;
use codeg_acp::sources::own;
use codeg_acp::sources::terminal::TerminalChange;
use codeg_protocol::agent::{
    AgentInstanceId, FoundWhich, KindSources, PickOutcome, RemoveImpact, SignInInteraction,
    SourcePolicy, SourceSummary,
};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::sources::{
    self as commands, AddBuiltInInput, AddKeyInput, AddLoginInput, AddProviderInput, AddedLogin,
    UpdateSourceInput,
};
use crate::models::AgentType;
use crate::web::auth::AuthKind;
use crate::web::handlers::agent_auth::request_origin;
use crate::web::relay_guard::RequestChannel;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/sources_list", post(sources_list))
        .route("/source_preview", post(source_preview))
        .route("/source_get_env", post(source_get_env))
        .route(
            "/source_built_in_providers",
            post(source_built_in_providers),
        )
        .route("/source_add_found", post(source_add_found))
        .route("/source_add_login", post(source_add_login))
        .route("/source_add_key", post(source_add_key))
        .route("/source_add_provider", post(source_add_provider))
        .route("/source_add_built_in", post(source_add_built_in))
        .route("/source_save_as_provider", post(source_save_as_provider))
        .route("/source_use_in_terminal", post(source_use_in_terminal))
        .route("/source_update", post(source_update))
        .route("/sources_reorder", post(sources_reorder))
        .route("/source_policy_set", post(source_policy_set))
        .route("/source_repair_sharing", post(source_repair_sharing))
        .route("/source_remove_impact", post(source_remove_impact))
        .route("/source_remove", post(source_remove))
        .route("/source_upgrade_notes", post(source_upgrade_notes))
        .route("/source_upgrade_note_seen", post(source_upgrade_note_seen))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    #[serde(default)]
    pub kind: Option<AgentType>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewParams {
    pub kind: AgentType,
    #[serde(default)]
    pub folder_id: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdParams {
    pub id: AgentInstanceId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UseInTerminalParams {
    pub id: AgentInstanceId,
    /// Without it nothing is written.
    pub confirm: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KindParams {
    pub kind: AgentType,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddFoundParams {
    pub kind: AgentType,
    pub which: FoundWhich,
}

/// The adding calls' one parameter.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputParams<T> {
    pub input: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateParams {
    pub id: AgentInstanceId,
    pub patch: UpdateSourceInput,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReorderParams {
    pub kind: AgentType,
    pub ids: Vec<AgentInstanceId>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicySetParams {
    pub kind: AgentType,
    pub policy: SourcePolicy,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveParams {
    pub id: AgentInstanceId,
    #[serde(default)]
    pub sign_out: Option<bool>,
    #[serde(default)]
    pub alone: Option<bool>,
}

pub async fn sources_list(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ListParams>,
) -> Result<Json<Vec<KindSources>>, AppCommandError> {
    // A page that lists them all may come after a change in a terminal. The
    // desktop app looks when its window gets the focus. What is found is
    // announced; it limits itself.
    if params.kind.is_none() {
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            own::settle_all(&state.db, &state.data_dir, &state.emitter).await;
        });
    }
    commands::sources_list_core(&state.db, &state.data_dir, params.kind)
        .await
        .map(Json)
}

pub async fn source_preview(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<PreviewParams>,
) -> Result<Json<PickOutcome>, AppCommandError> {
    commands::source_preview_core(&state.db, &state.data_dir, params.kind, params.folder_id)
        .await
        .map(Json)
}

pub async fn source_get_env(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IdParams>,
) -> Result<Json<BTreeMap<String, String>>, AppCommandError> {
    commands::source_get_env_core(&state.db.conn, params.id)
        .await
        .map(Json)
}

pub async fn source_built_in_providers(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<KindParams>,
) -> Result<Json<Vec<BuiltInProvider>>, AppCommandError> {
    commands::source_built_in_providers_core(&state.db, &state.data_dir, params.kind)
        .await
        .map(Json)
}

pub async fn source_add_found(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AddFoundParams>,
) -> Result<Json<SourceSummary>, AppCommandError> {
    commands::source_add_found_core(
        &state.db,
        &state.emitter,
        &state.data_dir,
        params.kind,
        params.which,
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddLoginParams {
    pub input: AddLoginInput,
    #[serde(default)]
    pub interaction: Option<SignInInteraction>,
}

pub async fn source_add_login(
    Extension(state): Extension<Arc<AppState>>,
    channel: Option<Extension<RequestChannel>>,
    auth: Option<Extension<AuthKind>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(params): Json<AddLoginParams>,
) -> Result<Json<AddedLogin>, AppCommandError> {
    commands::source_sign_in_core(
        &state.db,
        &state.sign_in,
        &state.data_dir,
        &state.emitter,
        params.input,
        params.interaction,
        request_origin(channel, auth, connect, &headers),
    )
    .await
    .map(Json)
}

pub async fn source_add_key(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InputParams<AddKeyInput>>,
) -> Result<Json<SourceSummary>, AppCommandError> {
    commands::source_add_key_core(&state.db, &state.emitter, &state.data_dir, params.input)
        .await
        .map(Json)
}

pub async fn source_add_provider(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InputParams<AddProviderInput>>,
) -> Result<Json<Vec<SourceSummary>>, AppCommandError> {
    commands::source_add_provider_core(&state.db, &state.emitter, &state.data_dir, params.input)
        .await
        .map(Json)
}

pub async fn source_add_built_in(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InputParams<AddBuiltInInput>>,
) -> Result<Json<SourceSummary>, AppCommandError> {
    commands::source_add_built_in_core(&state.db, &state.emitter, &state.data_dir, params.input)
        .await
        .map(Json)
}

pub async fn source_save_as_provider(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<KindParams>,
) -> Result<Json<i32>, AppCommandError> {
    commands::source_save_as_provider_core(&state.db, &state.data_dir, params.kind)
        .await
        .map(Json)
}

pub async fn source_use_in_terminal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UseInTerminalParams>,
) -> Result<Json<TerminalChange>, AppCommandError> {
    let UseInTerminalParams { id, confirm } = params;
    commands::source_use_in_terminal_core(&state.db, &state.emitter, &state.data_dir, id, confirm)
        .await
        .map(Json)
}

pub async fn source_update(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateParams>,
) -> Result<Json<SourceSummary>, AppCommandError> {
    commands::source_update_core(&state.db, &state.emitter, params.id, params.patch)
        .await
        .map(Json)
}

pub async fn sources_reorder(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ReorderParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::sources_reorder_core(&state.db.conn, &state.emitter, params.kind, params.ids)
        .await
        .map(Json)
}

pub async fn source_policy_set(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<PolicySetParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::source_policy_set_core(&state.db.conn, &state.emitter, params.kind, params.policy)
        .await
        .map(Json)
}

pub async fn source_repair_sharing(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IdParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::source_repair_sharing_core(&state.db, &state.emitter, &state.data_dir, params.id)
        .await
        .map(Json)
}

pub async fn source_remove_impact(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IdParams>,
) -> Result<Json<RemoveImpact>, AppCommandError> {
    commands::source_remove_impact_core(&state.db, &state.data_dir, params.id)
        .await
        .map(Json)
}

pub async fn source_remove(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<RemoveParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::source_remove_core(
        &state.db,
        &state.connection_manager,
        &state.sign_in,
        &state.emitter,
        &state.data_dir,
        params.id,
        params.sign_out.unwrap_or(false),
        params.alone.unwrap_or(false),
    )
    .await
    .map(Json)
}

pub async fn source_upgrade_notes(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<UpgradeNote>>, AppCommandError> {
    source_conversion::source_upgrade_notes(&state.db)
        .await
        .map(Json)
}

pub async fn source_upgrade_note_seen(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<KindParams>,
) -> Result<Json<()>, AppCommandError> {
    source_conversion::source_upgrade_note_seen(&state.db, params.kind)
        .await
        .map(Json)
}
