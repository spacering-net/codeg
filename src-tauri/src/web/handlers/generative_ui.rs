//! HTTP handlers for the generative-UI skill pack (`ui-render`, and the
//! extension authoring skill's preview) — the
//! web-mode mirror of the commands in `commands::generative_ui`, which they
//! call as is.

use std::sync::Arc;

use axum::{Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::experts::{ExpertInstallStatus, LinkOp, LinkOpResult};
use crate::commands::generative_ui::{self as commands, GenerativeUiSkillInfo};

#[derive(Deserialize)]
pub struct ApplyLinksParams {
    pub ops: Vec<LinkOp>,
}

pub async fn generative_ui_skill_info() -> Result<Json<GenerativeUiSkillInfo>, AppCommandError> {
    Ok(Json(commands::generative_ui_skill_info().await?))
}

pub async fn generative_ui_list_all_install_statuses(
) -> Result<Json<Vec<ExpertInstallStatus>>, AppCommandError> {
    Ok(Json(
        commands::generative_ui_list_all_install_statuses().await?,
    ))
}

pub async fn generative_ui_apply_links(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ApplyLinksParams>,
) -> Result<Json<Vec<LinkOpResult>>, AppCommandError> {
    Ok(Json(
        commands::generative_ui_apply_links_core(&state.emitter, params.ops).await?,
    ))
}

/// `{}` (the `ui-render` skill, what clients from before the second skill
/// send) or `{ "skillId": "…" }`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReadContentParams {
    #[serde(default)]
    pub skill_id: Option<String>,
}

pub async fn generative_ui_read_content(
    Json(params): Json<ReadContentParams>,
) -> Result<Json<String>, AppCommandError> {
    Ok(Json(
        commands::generative_ui_read_content(params.skill_id).await?,
    ))
}
