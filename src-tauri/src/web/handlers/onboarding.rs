//! HTTP handlers for `commands::onboarding` (task B13).

use std::sync::Arc;

use axum::{extract::Extension, routing::post, Json, Router};
use codeg_protocol::agent::{OnboardingState, OnboardingStep};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::onboarding as commands;
use crate::models::agent::AgentType;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/onboarding_state", post(onboarding_state))
        .route("/onboarding_set_step", post(onboarding_set_step))
        .route("/onboarding_finish", post(onboarding_finish))
        .route(
            "/onboarding_should_offer_guide",
            post(onboarding_should_offer_guide),
        )
        .route(
            "/onboarding_upgraded_agents",
            post(onboarding_upgraded_agents),
        )
}

pub async fn onboarding_state(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<OnboardingState>, AppCommandError> {
    commands::onboarding_state_core(&state.db).await.map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnboardingSetStepParams {
    pub step: OnboardingStep,
}

pub async fn onboarding_set_step(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<OnboardingSetStepParams>,
) -> Result<Json<OnboardingState>, AppCommandError> {
    commands::onboarding_set_step_core(&state.db, params.step)
        .await
        .map(Json)
}

pub async fn onboarding_finish(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<OnboardingState>, AppCommandError> {
    commands::onboarding_finish_core(&state.db).await.map(Json)
}

pub async fn onboarding_should_offer_guide() -> Json<bool> {
    Json(commands::onboarding_should_offer_guide_core().await)
}

pub async fn onboarding_upgraded_agents(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<AgentType>>, AppCommandError> {
    commands::onboarding_upgraded_agents_core(&state.db)
        .await
        .map(Json)
}
