//! HTTP handlers for `commands::history_transcript` (task A24): `POST
//! /api/conversation_history_*` and `/api/conversation_reply_stats`, answered
//! by the same `_core` fns as the Tauri commands. Not relay-forbidden: they read history, like the
//! conversation detail.

use std::sync::Arc;

use axum::extract::Extension;
use axum::routing::post;
use axum::{Json, Router};
use codeg_history::reply_stats::ReplyStats;
use codeg_protocol::agent::{
    AgentInstanceId, ItemId, OlderCursor, TranscriptItems, TranscriptPage, TranscriptSnapshot,
};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::history_transcript as commands;
use crate::models::agent::AgentType;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route(
            "/conversation_history_transcript",
            post(conversation_history_transcript),
        )
        .route(
            "/conversation_history_transcript_page",
            post(conversation_history_transcript_page),
        )
        .route(
            "/conversation_history_transcript_outline",
            post(conversation_history_transcript_outline),
        )
        .route(
            "/conversation_history_transcript_items",
            post(conversation_history_transcript_items),
        )
        .route(
            "/conversation_history_session_transcript",
            post(conversation_history_session_transcript),
        )
        .route(
            "/conversation_history_session_transcript_items",
            post(conversation_history_session_transcript_items),
        )
        .route("/conversation_reply_stats", post(conversation_reply_stats))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptParams {
    pub conversation_id: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageParams {
    pub conversation_id: i32,
    pub cursor: OlderCursor,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineParams {
    pub conversation_id: i32,
    pub cursor: OlderCursor,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemsParams {
    pub conversation_id: i32,
    pub item_ids: Vec<ItemId>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionParams {
    pub agent_type: AgentType,
    pub session_id: String,
    #[serde(default)]
    pub instance: Option<AgentInstanceId>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionItemsParams {
    pub agent_type: AgentType,
    pub session_id: String,
    #[serde(default)]
    pub instance: Option<AgentInstanceId>,
    pub item_ids: Vec<ItemId>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyStatsParams {
    pub conversation_id: i32,
    #[serde(default)]
    pub connection_id: Option<String>,
}

pub async fn conversation_history_transcript(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<TranscriptParams>,
) -> Result<Json<TranscriptSnapshot>, AppCommandError> {
    commands::conversation_history_transcript_core(
        &state.db,
        &state.data_dir,
        params.conversation_id,
    )
    .await
    .map(Json)
}

pub async fn conversation_history_transcript_page(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<PageParams>,
) -> Result<Json<TranscriptPage>, AppCommandError> {
    commands::conversation_history_transcript_page_core(
        &state.db,
        &state.data_dir,
        params.conversation_id,
        params.cursor,
        params.limit,
    )
    .await
    .map(Json)
}

pub async fn conversation_history_transcript_outline(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<OutlineParams>,
) -> Result<Json<TranscriptPage>, AppCommandError> {
    commands::conversation_history_transcript_outline_core(
        &state.db,
        &state.data_dir,
        params.conversation_id,
        params.cursor,
    )
    .await
    .map(Json)
}

pub async fn conversation_history_transcript_items(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ItemsParams>,
) -> Result<Json<TranscriptItems>, AppCommandError> {
    commands::conversation_history_transcript_items_core(
        &state.db,
        &state.data_dir,
        params.conversation_id,
        params.item_ids,
    )
    .await
    .map(Json)
}

pub async fn conversation_history_session_transcript(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SessionParams>,
) -> Result<Json<TranscriptSnapshot>, AppCommandError> {
    commands::conversation_history_session_transcript_core(
        &state.db,
        &state.data_dir,
        params.agent_type,
        params.session_id,
        params.instance,
    )
    .await
    .map(Json)
}

pub async fn conversation_history_session_transcript_items(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SessionItemsParams>,
) -> Result<Json<TranscriptItems>, AppCommandError> {
    commands::conversation_history_session_transcript_items_core(
        &state.db,
        &state.data_dir,
        params.agent_type,
        params.session_id,
        params.instance,
        params.item_ids,
    )
    .await
    .map(Json)
}

pub async fn conversation_reply_stats(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ReplyStatsParams>,
) -> Result<Json<Vec<ReplyStats>>, AppCommandError> {
    commands::conversation_reply_stats_core(
        &state.connection_manager,
        &state.db,
        &state.data_dir,
        params.conversation_id,
        params.connection_id,
    )
    .await
    .map(Json)
}
