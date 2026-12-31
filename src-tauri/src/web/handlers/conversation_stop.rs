//! HTTP handlers for `commands::conversation_stop`.

use std::sync::Arc;

use axum::{extract::Extension, routing::post, Json, Router};
use codeg_acp::sources::stops;
use codeg_protocol::agent::{ConversationStop, StopAction, StopAnswered, StopRef};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/conversation_stop_get", post(conversation_stop_get))
        .route("/conversation_stops_list", post(conversation_stops_list))
        .route("/source_stop_answer", post(source_stop_answer))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationStopGetParams {
    pub conversation_id: i32,
}

pub async fn conversation_stop_get(
    Json(params): Json<ConversationStopGetParams>,
) -> Result<Json<Option<ConversationStop>>, AppCommandError> {
    stops::view(params.conversation_id).await.map(Json)
}

pub async fn conversation_stops_list(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<ConversationStop>>, AppCommandError> {
    stops::list(&state.db).await.map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStopAnswerParams {
    pub conversation_id: i32,
    pub attempt_id: String,
    pub action: StopAction,
    pub remember: bool,
    pub others: Vec<StopRef>,
}

pub async fn source_stop_answer(
    Json(params): Json<SourceStopAnswerParams>,
) -> Result<Json<Vec<StopAnswered>>, AppCommandError> {
    let SourceStopAnswerParams {
        conversation_id,
        attempt_id,
        action,
        remember,
        others,
    } = params;
    stops::answer(conversation_id, attempt_id, action, remember, others)
        .await
        .map(Json)
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::SwitchStart;

    use super::*;

    #[test]
    fn an_answer_reads_as_the_clients_send_it() {
        let params: SourceStopAnswerParams = serde_json::from_value(serde_json::json!({
            "conversationId": 7,
            "attemptId": "turn/2",
            "action": {"type": "switch", "to": "codex@work", "stop_background_work": true, "keep_all": true},
            "remember": false,
            "others": [{"conversation_id": 8, "attempt_id": "turn/1"}]
        }))
        .unwrap();
        assert_eq!(params.conversation_id, 7);
        assert_eq!(params.attempt_id, "turn/2");
        assert_eq!(
            params.action,
            StopAction::Switch {
                to: "codex@work".parse().unwrap(),
                model: None,
                stop_background_work: true,
                keep_all: true,
                start: SwitchStart::default(),
            }
        );
        assert!(!params.remember);
        assert_eq!(params.others[0].conversation_id, 8);
    }
}
