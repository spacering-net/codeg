//! HTTP handlers for `commands::agent_trust` (task B9b): `POST
//! /api/agent_trust_*`, answered by the same `_core` fns as the Tauri
//! commands. Not relay-forbidden (DESIGN §8A): a trust card can be answered
//! through a relay too.

use std::sync::Arc;

use axum::extract::Extension;
use axum::routing::post;
use axum::{Json, Router};
use codeg_protocol::agent::{AgentInstanceId, TrustRecord};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::agent_trust as commands;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/agent_trust_list", post(agent_trust_list))
        .route("/agent_trust_revoke", post(agent_trust_revoke))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    pub instance: AgentInstanceId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeParams {
    pub instance: AgentInstanceId,
    pub record: TrustRecord,
}

pub async fn agent_trust_list(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ListParams>,
) -> Result<Json<Vec<TrustRecord>>, AppCommandError> {
    let stores = crate::trust::stores(&state.data_dir);
    commands::agent_trust_list_core(stores, &state.db, &state.data_dir, params.instance)
        .await
        .map(Json)
}

pub async fn agent_trust_revoke(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<RevokeParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::agent_trust_revoke_core(
        crate::trust::stores(&state.data_dir),
        &state.db,
        &state.data_dir,
        params.instance,
        params.record,
    )
    .await
    .map(Json)
}

#[cfg(test)]
mod tests {
    use crate::web::relay_guard::is_relay_forbidden;

    #[test]
    fn trust_can_be_managed_through_a_relay() {
        assert!(!is_relay_forbidden("/api/agent_trust_list"));
        assert!(!is_relay_forbidden("/api/agent_trust_revoke"));
    }
}
