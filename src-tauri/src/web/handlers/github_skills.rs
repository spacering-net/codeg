use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::github_skills::{
    github_skills_install_core, github_skills_scan_core, GithubSkillsInstallRequest,
    GithubSkillsInstallResponse, GithubSkillsScanResponse,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubSkillsScanParams {
    pub repo: String,
    #[serde(default)]
    pub subpath: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
}

pub async fn github_skills_scan(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<GithubSkillsScanParams>,
) -> Result<Json<GithubSkillsScanResponse>, AppCommandError> {
    let result =
        github_skills_scan_core(&state.db, params.repo, params.subpath, params.branch).await?;
    Ok(Json(result))
}

pub async fn github_skills_install(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<GithubSkillsInstallRequest>,
) -> Result<Json<GithubSkillsInstallResponse>, AppCommandError> {
    let result = github_skills_install_core(&state.emitter, params).await?;
    Ok(Json(result))
}
