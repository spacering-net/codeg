use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::{Deserialize, Serialize};

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::create_directory::create_directory_core;
use crate::commands::folders as folder_commands;
use crate::models::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderIdParams {
    pub folder_id: i32,
}

pub async fn load_folder_history(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<FolderHistoryEntry>>, AppCommandError> {
    Ok(Json(
        folder_commands::load_folder_history_core(&state.db).await?,
    ))
}

pub async fn list_open_folders(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<FolderHistoryEntry>>, AppCommandError> {
    Ok(Json(
        folder_commands::list_open_folders_core(&state.db).await?,
    ))
}

pub async fn get_folder(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FolderIdParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::get_folder_core(&state.db, params.folder_id).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddFolderParams {
    pub path: String,
}

/// Add the folder to the workspace (upsert + set is_open=true), broadcast
/// `folder://changed` so peer clients converge, and return its full detail.
pub async fn open_folder(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AddFolderParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::open_folder_core(&state.emitter, &state.db, params.path).await?,
    ))
}

/// Launch Visual Studio Code against a file or directory on this host.
pub async fn open_in_code(
    Json(params): Json<AddFolderParams>,
) -> Result<Json<()>, AppCommandError> {
    crate::commands::open_in::open_in_code_core(params.path).await?;
    Ok(Json(()))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenWorktreeFolderParams {
    pub path: String,
    pub source_folder_id: i32,
}

/// Open a freshly created worktree directory as a folder, recording the root
/// folder it descends from. See `open_worktree_folder_core`.
pub async fn open_worktree_folder(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<OpenWorktreeFolderParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::open_worktree_folder_core(
            &state.emitter,
            &state.db,
            params.path,
            params.source_folder_id,
        )
        .await?,
    ))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveWorktreeFolderParams {
    pub repo_path: String,
    pub branch: String,
}

/// Resolve where a branch is checked out (worktree path + owning folder).
/// See `resolve_worktree_folder_core`.
pub async fn resolve_worktree_folder(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResolveWorktreeFolderParams>,
) -> Result<Json<folder_commands::WorktreeResolution>, AppCommandError> {
    Ok(Json(
        folder_commands::resolve_worktree_folder_core(&state.db, params.repo_path, params.branch)
            .await?,
    ))
}

/// Open a folder into the workspace and broadcast it to workspace clients so
/// the (separate) launcher tab's handoff lands. See
/// `open_folder_in_workspace_core`.
pub async fn open_folder_in_workspace(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AddFolderParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    let emitter = state.emitter.clone();
    Ok(Json(
        folder_commands::open_folder_in_workspace_core(&emitter, &state.db, params.path).await?,
    ))
}

// --- New workspace handlers ---

pub async fn list_open_folder_details(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<FolderDetail>>, AppCommandError> {
    Ok(Json(
        folder_commands::list_open_folder_details_core(&state.db).await?,
    ))
}

pub async fn list_all_folder_details(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<FolderDetail>>, AppCommandError> {
    Ok(Json(
        folder_commands::list_all_folder_details_core(&state.db).await?,
    ))
}

pub async fn open_folder_by_id(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FolderIdParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::open_folder_by_id_core(&state.emitter, &state.db, params.folder_id)
            .await?,
    ))
}

pub async fn remove_folder_from_workspace(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FolderIdParams>,
) -> Result<Json<()>, AppCommandError> {
    folder_commands::remove_folder_from_workspace_core(
        &state.emitter,
        &state.db,
        params.folder_id,
    )
    .await?;
    Ok(Json(()))
}

pub async fn list_folder_groups(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<FolderGroupDetail>>, AppCommandError> {
    Ok(Json(
        folder_commands::list_folder_groups_core(&state.db).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateFolderGroupParams {
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

pub async fn create_folder_group(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CreateFolderGroupParams>,
) -> Result<Json<FolderGroupDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::create_folder_group_core(
            &state.emitter,
            &state.db,
            params.name,
            params.color,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFolderGroupParams {
    pub group_id: i32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

pub async fn update_folder_group(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateFolderGroupParams>,
) -> Result<Json<FolderGroupDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::update_folder_group_core(
            &state.emitter,
            &state.db,
            params.group_id,
            params.name,
            params.color,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderGroupIdParams {
    pub group_id: i32,
}

pub async fn delete_folder_group(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FolderGroupIdParams>,
) -> Result<Json<()>, AppCommandError> {
    folder_commands::delete_folder_group_core(&state.emitter, &state.db, params.group_id).await?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplySidebarLayoutParams {
    pub entries: Vec<SidebarLayoutEntry>,
}

pub async fn apply_sidebar_layout(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ApplySidebarLayoutParams>,
) -> Result<Json<()>, AppCommandError> {
    folder_commands::apply_sidebar_layout_core(&state.emitter, &state.db, params.entries).await?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetFolderGroupParams {
    pub folder_id: i32,
    #[serde(default)]
    pub group_id: Option<i32>,
}

pub async fn set_folder_group(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetFolderGroupParams>,
) -> Result<Json<()>, AppCommandError> {
    folder_commands::set_folder_group_core(
        &state.emitter,
        &state.db,
        params.folder_id,
        params.group_id,
    )
    .await?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFolderColorParams {
    pub folder_id: i32,
    pub color: String,
}

pub async fn update_folder_color(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateFolderColorParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::update_folder_color_core(&state.db, params.folder_id, params.color)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFolderAliasParams {
    pub folder_id: i32,
    pub alias: Option<String>,
}

pub async fn update_folder_alias(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateFolderAliasParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::update_folder_alias_core(&state.db, params.folder_id, params.alias)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFolderDefaultAgentParams {
    pub folder_id: i32,
    pub default_agent_type: Option<AgentType>,
}

pub async fn update_folder_default_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateFolderDefaultAgentParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::update_folder_default_agent_core(
            &state.emitter,
            &state.db,
            params.folder_id,
            params.default_agent_type,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderSetSourceLimitsParams {
    pub folder_id: i32,
    pub kind: AgentType,
    /// Empty = no limit.
    pub ids: Vec<codeg_protocol::agent::AgentInstanceId>,
}

pub async fn folder_set_source_limits(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FolderSetSourceLimitsParams>,
) -> Result<Json<FolderDetail>, AppCommandError> {
    Ok(Json(
        folder_commands::folder_set_source_limits_core(
            &state.emitter,
            &state.db,
            params.folder_id,
            params.kind,
            params.ids,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PathParams {
    pub path: String,
}

pub async fn get_git_branch(
    Json(params): Json<PathParams>,
) -> Result<Json<Option<String>>, AppCommandError> {
    let result = folder_commands::get_git_branch(params.path).await?;
    Ok(Json(result))
}

pub async fn get_git_head(
    Json(params): Json<PathParams>,
) -> Result<Json<folder_commands::GitHeadInfo>, AppCommandError> {
    let result = folder_commands::get_git_head(params.path).await?;
    Ok(Json(result))
}

pub async fn get_home_directory() -> Result<Json<String>, AppCommandError> {
    let result = folder_commands::get_home_directory().await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListDirectoryEntriesParams {
    pub path: String,
}

pub async fn list_directory_entries(
    Json(params): Json<ListDirectoryEntriesParams>,
) -> Result<Json<Vec<folder_commands::DirectoryEntry>>, AppCommandError> {
    let result = folder_commands::list_directory_entries(params.path).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDirectoryParams {
    pub parent_path: String,
    pub name: String,
}

pub async fn create_directory(
    Json(params): Json<CreateDirectoryParams>,
) -> Result<Json<String>, AppCommandError> {
    let created = create_directory_core(&params.parent_path, &params.name)?;
    Ok(Json(created))
}

pub async fn list_directory_with_files(
    Json(params): Json<ListDirectoryEntriesParams>,
) -> Result<Json<Vec<folder_commands::DirectoryItem>>, AppCommandError> {
    let result = folder_commands::list_directory_with_files(params.path).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetFileTreeParams {
    pub path: String,
    pub max_depth: Option<usize>,
}

pub async fn get_file_tree(
    Json(params): Json<GetFileTreeParams>,
) -> Result<Json<Vec<folder_commands::FileTreeNode>>, AppCommandError> {
    let result = folder_commands::get_file_tree(params.path, params.max_depth).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListWorkspaceFilesParams {
    pub path: String,
}

pub async fn list_workspace_files(
    Json(params): Json<ListWorkspaceFilesParams>,
) -> Result<Json<Vec<folder_commands::WorkspaceFileEntry>>, AppCommandError> {
    let result = folder_commands::list_workspace_files(params.path).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchWorkspaceFilesParams {
    pub path: String,
    pub query: String,
    pub limit: Option<usize>,
    pub files_only: Option<bool>,
    pub refresh: Option<bool>,
    pub request: Option<crate::commands::workspace_file_search::SearchRequest>,
    pub max_age_ms: Option<u64>,
}

pub async fn search_workspace_files(
    Json(params): Json<SearchWorkspaceFilesParams>,
) -> Result<Json<Vec<folder_commands::WorkspaceFileEntry>>, AppCommandError> {
    Ok(Json(
        crate::commands::workspace_file_search::search_workspace_files(
            params.path,
            params.query,
            params.limit,
            params.files_only,
            params.refresh,
            params.request,
            params.max_age_ms,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
pub struct CancelWorkspaceFileSearchParams {
    pub request: crate::commands::workspace_file_search::SearchRequest,
}

pub async fn cancel_workspace_file_search(
    Json(params): Json<CancelWorkspaceFileSearchParams>,
) -> Result<Json<()>, AppCommandError> {
    crate::commands::workspace_file_search::cancel_workspace_file_search(params.request).await?;
    Ok(Json(()))
}

pub async fn prepare_workspace_file_search(
    Json(params): Json<ListWorkspaceFilesParams>,
) -> Json<()> {
    crate::commands::workspace_file_search::prepare_workspace_file_search(params.path).await;
    Json(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenSettingsWindowParams {
    pub section: Option<String>,
    pub agent_type: Option<String>,
    pub source: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsNavigationResult {
    pub path: String,
}

/// The Settings page a section names, for a browser session: the desktop's
/// `resolve_settings_route`. Remote access is there too (a codeg-server's
/// browser sees its relays and devices); only the page's old name,
/// `web-service`, is not.
///
/// Anything else lands on Appearance, as an unnamed section does — including
/// the MCP, Skills and Skill packs pages (and the Experts, Science and Office
/// tools addresses that led to the last), which moved to the workspace's
/// Harness page.
fn resolve_web_settings_route(section: Option<&str>) -> &'static str {
    match section {
        Some("general") => "settings/general",
        Some("appearance") => "settings/appearance",
        Some("agents") => "settings/agents",
        Some("collaboration") => "settings/collaboration",
        Some("browser") => "settings/browser",
        Some("computer-use") => "settings/computer-use",
        Some("voice") => "settings/voice",
        Some("version-control") => "settings/version-control",
        Some("shortcuts") => "settings/shortcuts",
        Some("system") => "settings/system",
        Some("remote-access") => "settings/remote-access",
        _ => "settings/appearance",
    }
}

/// Where Settings opens on the agents page, in a window and in a browser: the
/// agent, and one of its connections. Without an agent there is no connection
/// to open.
pub(crate) fn agents_settings_path(
    route: &str,
    agent_type: Option<&str>,
    source: Option<&str>,
) -> String {
    let Some(agent) = agent_type.map(str::trim).filter(|agent| !agent.is_empty()) else {
        return route.to_string();
    };
    let path = format!("{route}?agent={}", urlencoding::encode(agent));
    match source.map(str::trim).filter(|source| !source.is_empty()) {
        Some(source) => format!("{path}&source={}", urlencoding::encode(source)),
        None => path,
    }
}

/// Web equivalent of `open_settings_window`: returns the target navigation path.
/// The web client handles the actual navigation.
pub async fn open_settings_window(
    Json(params): Json<OpenSettingsWindowParams>,
) -> Result<Json<SettingsNavigationResult>, AppCommandError> {
    let route = resolve_web_settings_route(params.section.as_deref());

    let target = if route == "settings/agents" {
        agents_settings_path(
            route,
            params.agent_type.as_deref(),
            params.source.as_deref(),
        )
    } else {
        route.to_string()
    };

    Ok(Json(SettingsNavigationResult {
        path: format!("/{target}"),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCommitWindowParams {
    pub folder_id: i32,
}

/// Web equivalent of `open_commit_window`: returns the navigation path.
pub async fn open_commit_window(
    Json(params): Json<OpenCommitWindowParams>,
) -> Result<Json<SettingsNavigationResult>, AppCommandError> {
    Ok(Json(SettingsNavigationResult {
        path: format!("/commit?folderId={}", params.folder_id),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenMergeWindowParams {
    pub folder_id: i32,
    pub operation: Option<String>,
    pub upstream_commit: Option<String>,
}

pub async fn open_merge_window(
    Json(params): Json<OpenMergeWindowParams>,
) -> Result<Json<SettingsNavigationResult>, AppCommandError> {
    let mut path = format!("/merge?folderId={}", params.folder_id);
    if let Some(op) = &params.operation {
        path.push_str(&format!("&operation={op}"));
    }
    if let Some(uc) = &params.upstream_commit {
        path.push_str(&format!("&upstreamCommit={uc}"));
    }
    Ok(Json(SettingsNavigationResult { path }))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OpenImportSessionsWindowParams {
    pub focus_path: Option<String>,
}

/// Web equivalent of `open_import_sessions_window`: returns the navigation
/// path; the web client opens it in a new browser window.
pub async fn open_import_sessions_window(
    Json(params): Json<OpenImportSessionsWindowParams>,
) -> Result<Json<SettingsNavigationResult>, AppCommandError> {
    let mut path = "/import-sessions".to_string();
    if let Some(focus) = params
        .focus_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        path.push_str(&format!("?focusPath={}", urlencoding::encode(focus)));
    }
    Ok(Json(SettingsNavigationResult { path }))
}

pub async fn open_stash_window(
    Json(params): Json<OpenCommitWindowParams>,
) -> Result<Json<SettingsNavigationResult>, AppCommandError> {
    Ok(Json(SettingsNavigationResult {
        path: format!("/stash?folderId={}", params.folder_id),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenPushWindowParams {
    pub folder_id: i32,
    /// Branch to push; omitted targets the checked-out one.
    pub branch: Option<String>,
}

pub async fn open_push_window(
    Json(params): Json<OpenPushWindowParams>,
) -> Result<Json<SettingsNavigationResult>, AppCommandError> {
    // Branch names carry `/` (and may carry `#`/`?`), so they have to be encoded
    // before riding a query string.
    let branch_param = params
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| format!("&branch={}", urlencoding::encode(value)))
        .unwrap_or_default();
    Ok(Json(SettingsNavigationResult {
        path: format!("/push?folderId={}{branch_param}", params.folder_id),
    }))
}

pub async fn add_folder_to_history(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AddFolderParams>,
) -> Result<Json<FolderHistoryEntry>, AppCommandError> {
    Ok(Json(
        folder_commands::add_folder_to_history_core(&state.emitter, &state.db, params.path)
            .await?,
    ))
}

pub async fn remove_folder_from_history(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AddFolderParams>,
) -> Result<Json<()>, AppCommandError> {
    folder_commands::remove_folder_from_history_core(&state.db, params.path).await?;
    Ok(Json(()))
}

pub async fn create_folder_directory(
    Json(params): Json<AddFolderParams>,
) -> Result<Json<()>, AppCommandError> {
    folder_commands::create_folder_directory(params.path).await?;
    Ok(Json(()))
}

#[cfg(test)]
mod settings_route_web_tests {
    use super::{agents_settings_path, resolve_web_settings_route};

    /// Every section the frontend's `SettingsSection` can send from a browser
    /// session reaches its own page.
    #[test]
    fn every_web_settings_section_resolves_to_its_own_route() {
        for section in [
            "general",
            "appearance",
            "agents",
            "collaboration",
            "browser",
            "computer-use",
            "voice",
            "version-control",
            "shortcuts",
            "system",
            "remote-access",
        ] {
            assert_eq!(
                resolve_web_settings_route(Some(section)),
                format!("settings/{section}"),
                "section {section} must route to its own page"
            );
        }
        assert_eq!(resolve_web_settings_route(None), "settings/appearance");
    }

    /// The pages that moved to the workspace's Harness page, the redirects
    /// that led to them, and the Remote access page's old name all land where
    /// an unknown section does, rather than on a route the build no longer has.
    #[test]
    fn sections_without_a_web_page_fall_back_like_unknown_ones() {
        for section in [
            "mcp",
            "skills",
            "skill-packs",
            "experts",
            "science",
            "office-tools",
            "web-service",
            "no-such-section",
        ] {
            assert_eq!(
                resolve_web_settings_route(Some(section)),
                "settings/appearance",
                "section {section} must land where an unknown section does"
            );
        }
    }

    #[test]
    fn the_agents_page_opens_on_an_agent_and_one_of_its_connections() {
        let path = |agent, source| agents_settings_path("settings/agents", agent, source);
        assert_eq!(path(None, None), "settings/agents");
        assert_eq!(path(Some("codex"), None), "settings/agents?agent=codex");
        assert_eq!(
            path(Some("codex"), Some("codex@work-2")),
            "settings/agents?agent=codex&source=codex%40work-2"
        );
        assert_eq!(
            path(Some("custom:goose"), None),
            "settings/agents?agent=custom%3Agoose"
        );
        // Neither goes into the address as it is written.
        assert_eq!(
            path(Some("co dex&x=1"), None),
            "settings/agents?agent=co%20dex%26x%3D1"
        );
        assert_eq!(
            path(Some("codex"), Some("codex@a&x=1")),
            "settings/agents?agent=codex&source=codex%40a%26x%3D1"
        );
        assert_eq!(path(None, Some("codex@work")), "settings/agents");
    }
}
