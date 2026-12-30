//! HTTP handlers for `commands::conversation_search`, answered by the same
//! `_core` fns as the Tauri commands.

use std::sync::Arc;

use axum::extract::Extension;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::conversation_search as commands;
use crate::models::conversation_search::{
    ConversationFindMatch, ConversationPlace, ConversationSearchQuery, ConversationSearchResults,
    ConversationSearchStatus,
};

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/conversation_search", post(conversation_search))
        .route(
            "/conversation_search_locate",
            post(conversation_search_locate),
        )
        .route(
            "/conversation_search_status",
            post(conversation_search_status),
        )
        .route(
            "/conversation_search_set_enabled",
            post(conversation_search_set_enabled),
        )
        .route("/conversation_find", post(conversation_find))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchParams {
    pub query: ConversationSearchQuery,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocateParams {
    pub conversation_id: i32,
    pub match_id: i64,
    #[serde(default)]
    pub connection_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetEnabledParams {
    pub enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindParams {
    pub conversation_id: i32,
    pub query: String,
    #[serde(default)]
    pub connection_id: Option<String>,
}

pub async fn conversation_search(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SearchParams>,
) -> Result<Json<ConversationSearchResults>, AppCommandError> {
    commands::conversation_search_core(&state.db, params.query)
        .await
        .map(Json)
}

pub async fn conversation_search_locate(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<LocateParams>,
) -> Result<Json<Option<ConversationPlace>>, AppCommandError> {
    commands::conversation_search_locate_core(
        &state.connection_manager,
        &state.db,
        &state.data_dir,
        params.conversation_id,
        params.match_id,
        params.connection_id,
    )
    .await
    .map(Json)
}

pub async fn conversation_search_status(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<ConversationSearchStatus>, AppCommandError> {
    commands::conversation_search_status_core(&state.db)
        .await
        .map(Json)
}

pub async fn conversation_search_set_enabled(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetEnabledParams>,
) -> Result<Json<ConversationSearchStatus>, AppCommandError> {
    commands::conversation_search_set_enabled_core(&state.db, &state.emitter, params.enabled)
        .await
        .map(Json)
}

pub async fn conversation_find(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FindParams>,
) -> Result<Json<Vec<ConversationFindMatch>>, AppCommandError> {
    commands::conversation_find_core(
        &state.connection_manager,
        &state.db,
        &state.data_dir,
        params.conversation_id,
        params.query,
        params.connection_id,
    )
    .await
    .map(Json)
}
