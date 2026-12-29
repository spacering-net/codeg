//! HTTP handlers for `commands::transcript` (task A2p2).

use std::sync::Arc;

use axum::{extract::Extension, routing::post, Json, Router};
use codeg_protocol::agent::{
    ItemId, OlderCursor, RequestAnswer, RequestId, RespondOutcome, SnapshotSince, TranscriptItems,
    TranscriptPage, TranscriptSnapshot,
};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::transcript as commands;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route(
            "/conversation_transcript_snapshot",
            post(conversation_transcript_snapshot),
        )
        .route(
            "/conversation_transcript_page",
            post(conversation_transcript_page),
        )
        .route(
            "/conversation_transcript_outline",
            post(conversation_transcript_outline),
        )
        .route(
            "/conversation_transcript_items",
            post(conversation_transcript_items),
        )
        .route(
            "/conversation_request_respond",
            post(conversation_request_respond),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSnapshotParams {
    pub connection_id: String,
    #[serde(default)]
    pub since: Option<SnapshotSince>,
}

pub async fn conversation_transcript_snapshot(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<TranscriptSnapshotParams>,
) -> Result<Json<TranscriptSnapshot>, AppCommandError> {
    commands::conversation_transcript_snapshot_core(
        &state.connection_manager,
        &params.connection_id,
        params.since,
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptPageParams {
    pub connection_id: String,
    pub cursor: OlderCursor,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub async fn conversation_transcript_page(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<TranscriptPageParams>,
) -> Result<Json<TranscriptPage>, AppCommandError> {
    commands::conversation_transcript_page_core(
        &state.connection_manager,
        &params.connection_id,
        params.cursor,
        params.limit,
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptOutlineParams {
    pub connection_id: String,
    pub cursor: OlderCursor,
}

pub async fn conversation_transcript_outline(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<TranscriptOutlineParams>,
) -> Result<Json<TranscriptPage>, AppCommandError> {
    commands::conversation_transcript_outline_core(
        &state.connection_manager,
        &params.connection_id,
        params.cursor,
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptItemsParams {
    pub connection_id: String,
    pub item_ids: Vec<ItemId>,
}

pub async fn conversation_transcript_items(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<TranscriptItemsParams>,
) -> Result<Json<TranscriptItems>, AppCommandError> {
    commands::conversation_transcript_items_core(
        &state.connection_manager,
        &params.connection_id,
        params.item_ids,
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestRespondParams {
    pub connection_id: String,
    pub request_id: RequestId,
    pub answer: RequestAnswer,
}

pub async fn conversation_request_respond(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<RequestRespondParams>,
) -> Result<Json<RespondOutcome>, AppCommandError> {
    commands::conversation_request_respond_core(
        &state.connection_manager,
        &params.connection_id,
        params.request_id,
        params.answer,
    )
    .await
    .map(Json)
}
