//! HTTP handlers for `commands::conversation_move` (task B5).

use std::sync::Arc;

use axum::{
    extract::Extension,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use codeg_protocol::agent::{AgentInstanceId, MoveError, MoveOutcome, SwitchInstanceRequest};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::conversation_move as commands;
use crate::moves::MoveFactsAndPlan;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/conversation_move_facts", post(conversation_move_facts))
        .route(
            "/conversation_switch_instance",
            post(conversation_switch_instance),
        )
        .route(
            "/conversation_stays_on_account",
            post(conversation_stays_on_account),
        )
        .route(
            "/conversation_set_stay_on_account",
            post(conversation_set_stay_on_account),
        )
}

/// A [`MoveError`] as the response body, as the desktop command returns it:
/// 409 for a refusal or a stale request, 500 for a failure.
pub struct MoveErrorResponse(pub MoveError);

impl IntoResponse for MoveErrorResponse {
    fn into_response(self) -> Response {
        let status = match self.0 {
            MoveError::Failed { .. } => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::CONFLICT,
        };
        (status, Json(self.0)).into_response()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMoveFactsParams {
    pub conversation_id: i32,
    pub instance: AgentInstanceId,
}

pub async fn conversation_move_facts(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationMoveFactsParams>,
) -> Result<Json<MoveFactsAndPlan>, MoveErrorResponse> {
    commands::conversation_move_facts_core(&state.db, params.conversation_id, params.instance)
        .await
        .map(Json)
        .map_err(MoveErrorResponse)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSwitchInstanceParams {
    pub req: SwitchInstanceRequest,
}

pub async fn conversation_switch_instance(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationSwitchInstanceParams>,
) -> Result<Json<MoveOutcome>, MoveErrorResponse> {
    commands::conversation_switch_instance_core(&state.db, params.req)
        .await
        .map(Json)
        .map_err(MoveErrorResponse)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationStaysOnAccountParams {
    pub conversation_id: i32,
}

pub async fn conversation_stays_on_account(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationStaysOnAccountParams>,
) -> Result<Json<bool>, AppCommandError> {
    commands::conversation_stays_on_account_core(&state.db, params.conversation_id)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSetStayOnAccountParams {
    pub conversation_id: i32,
    pub stay: bool,
}

pub async fn conversation_set_stay_on_account(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationSetStayOnAccountParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::conversation_set_stay_on_account_core(&state.db, params.conversation_id, params.stay)
        .await
        .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_are_conflicts_and_failures_server_errors() {
        assert_eq!(
            MoveErrorResponse(MoveError::Stale).into_response().status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            MoveErrorResponse(MoveError::Failed {
                message: "boom".to_owned()
            })
            .into_response()
            .status(),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn params_are_camel_case() {
        let params: ConversationMoveFactsParams = serde_json::from_value(serde_json::json!({
            "conversationId": 7,
            "instance": "codex@work"
        }))
        .unwrap();
        assert_eq!(params.conversation_id, 7);
        assert_eq!(params.instance.to_string(), "codex@work");
        let params: ConversationSetStayOnAccountParams =
            serde_json::from_value(serde_json::json!({
                "conversationId": 7,
                "stay": true
            }))
            .unwrap();
        assert_eq!((params.conversation_id, params.stay), (7, true));
    }
}
