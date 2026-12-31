//! HTTP side of `commands::collab`.

use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::acp::collab::view::{AtWork, CollabTree};
use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::collab as commands;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationParams {
    pub conversation_id: i32,
}

pub async fn get_collab_tree(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationParams>,
) -> Result<Json<Option<CollabTree>>, AppCommandError> {
    let tree = commands::get_collab_tree_core(&state.collab, params.conversation_id).await?;
    Ok(Json(tree))
}

pub async fn get_collab_at_work(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<AtWork>, AppCommandError> {
    Ok(Json(commands::get_collab_at_work_core(&state.collab).await?))
}

pub async fn stop_collab_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationParams>,
) -> Result<Json<()>, AppCommandError> {
    state.collab.user_stops(params.conversation_id).await;
    Ok(Json(()))
}
