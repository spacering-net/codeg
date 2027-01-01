//! HTTP handlers for `commands::conversation_source`.

use std::sync::Arc;

use axum::{extract::Extension, routing::post, Json, Router};
use codeg_protocol::agent::{
    AgentInstanceId, AgentSwitchOptions, AgentSwitchSettled, ConversationSource, SwitchOption,
    SwitchStart, SwitchWhen,
};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::conversation_source as commands;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/conversation_source_get", post(conversation_source_get))
        .route("/source_switch_options", post(source_switch_options))
        .route("/source_switch", post(source_switch))
        .route("/conversation_set_stays", post(conversation_set_stays))
        .route("/agent_switch_options", post(agent_switch_options))
        .route("/agent_switch_settle", post(agent_switch_settle))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationParams {
    pub conversation_id: i32,
}

pub async fn conversation_source_get(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationParams>,
) -> Result<Json<ConversationSource>, AppCommandError> {
    let manager = &state.connection_manager;
    commands::conversation_source_get_core(manager, &state.db, params.conversation_id)
        .await
        .map(Json)
}

pub async fn source_switch_options(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationParams>,
) -> Result<Json<Vec<SwitchOption>>, AppCommandError> {
    let manager = &state.connection_manager;
    commands::source_switch_options_core(manager, &state.db, params.conversation_id)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSwitchParams {
    pub conversation_id: i32,
    pub to: AgentInstanceId,
    #[serde(default)]
    pub model: Option<String>,
    pub when: SwitchWhen,
    #[serde(default)]
    pub stop_background_work: Option<bool>,
    /// Copy the whole conversation there, where that can be done.
    #[serde(default)]
    pub keep_all: Option<bool>,
    #[serde(default)]
    pub start: Option<SwitchStart>,
}

pub async fn source_switch(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SourceSwitchParams>,
) -> Result<Json<ConversationSource>, AppCommandError> {
    commands::source_switch_core(
        &state.connection_manager,
        &state.db,
        &state.emitter,
        params.conversation_id,
        params.to,
        params.model,
        params.when,
        params.stop_background_work.unwrap_or_default(),
        params.keep_all.unwrap_or_default(),
        params.start.unwrap_or_default(),
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSetStaysParams {
    pub conversation_id: i32,
    pub stays: bool,
}

pub async fn conversation_set_stays(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationSetStaysParams>,
) -> Result<Json<()>, AppCommandError> {
    let ConversationSetStaysParams {
        conversation_id,
        stays,
    } = params;
    commands::conversation_set_stays_core(&state.db, &state.emitter, conversation_id, stays)
        .await
        .map(Json)
}

pub async fn agent_switch_options(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationParams>,
) -> Result<Json<AgentSwitchOptions>, AppCommandError> {
    commands::agent_switch_options_core(&state.connection_manager, params.conversation_id)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSwitchSettleParams {
    pub conversation_id: i32,
    pub goes_on: bool,
}

pub async fn agent_switch_settle(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AgentSwitchSettleParams>,
) -> Result<Json<AgentSwitchSettled>, AppCommandError> {
    let AgentSwitchSettleParams {
        conversation_id,
        goes_on,
    } = params;
    let manager = &state.connection_manager;
    commands::agent_switch_settle_core(manager, &state.db, conversation_id, goes_on)
        .await
        .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_reads_as_the_clients_send_it() {
        let params: SourceSwitchParams = serde_json::from_value(serde_json::json!({
            "conversationId": 7,
            "to": "codex@work",
            "model": null,
            "when": "next_message",
            "stopBackgroundWork": false,
            "keepAll": true
        }))
        .unwrap();
        assert_eq!(params.conversation_id, 7);
        assert_eq!(params.to.to_string(), "codex@work");
        assert_eq!(params.model, None);
        assert_eq!(params.when, SwitchWhen::NextMessage);
        assert_eq!(params.stop_background_work, Some(false));
        assert_eq!(params.keep_all, Some(true));

        let short: SourceSwitchParams = serde_json::from_value(serde_json::json!({
            "conversationId": 7,
            "to": "codex",
            "when": "now"
        }))
        .unwrap();
        assert_eq!((short.when, short.stop_background_work), (SwitchWhen::Now, None));
        assert_eq!(short.keep_all, None);
    }

    #[test]
    fn the_word_on_a_switch_reads_as_the_clients_send_it() {
        let params: AgentSwitchSettleParams = serde_json::from_value(serde_json::json!({
            "conversationId": 7,
            "goesOn": true
        }))
        .unwrap();
        assert_eq!((params.conversation_id, params.goes_on), (7, true));
    }
}
