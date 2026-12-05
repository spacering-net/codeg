use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::acp::error::AcpError;
use crate::acp::opencode_plugins::PluginList;
use crate::acp::preflight::PreflightResult;
use crate::acp::types::{
    AcpAgentInfo, AcpAgentStatus, AgentDiagnosticsReport, AgentSkillContent, AgentSkillItem,
    AgentSkillLayout, AgentSkillScope, AgentSkillsListResult, ConnectionInfo, ForkResultInfo,
};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::app_state::AppState;
use crate::commands::acp as acp_commands;
use crate::commands::custom_agents as custom_agent_commands;
use crate::commands::deepseek_settings as deepseek_settings_commands;
use crate::models::agent::AgentType;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTypeParams {
    pub agent_type: AgentType,
}

pub async fn acp_get_agent_status(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AgentTypeParams>,
) -> Result<Json<AcpAgentStatus>, AppCommandError> {
    let db = &state.db;
    let result = acp_commands::acp_get_agent_status_core(params.agent_type, db)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

pub async fn acp_list_agents(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<AcpAgentInfo>>, AppCommandError> {
    let db = &state.db;
    let result = acp_commands::acp_list_agents_core(db)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpEnvDiagnosticsParams {
    #[serde(default)]
    pub agent_type: Option<AgentType>,
}

pub async fn acp_env_diagnostics(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpEnvDiagnosticsParams>,
) -> Result<Json<AgentDiagnosticsReport>, AppCommandError> {
    let db = &state.db;
    let result = acp_commands::acp_env_diagnostics_core(db, params.agent_type)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConnectParams {
    pub agent_type: AgentType,
    pub agent_account_id: Option<String>,
    pub working_dir: Option<String>,
    pub session_id: Option<String>,
    #[serde(default)]
    pub preferred_mode_id: Option<String>,
    #[serde(default)]
    pub preferred_config_values: Option<BTreeMap<String, String>>,
    /// The conversation this connect opens, when it is an existing one: its
    /// stored selection wins over the client's default (codeg#1179). Older
    /// clients omit it and fall back to the session-id lookup.
    #[serde(default)]
    pub conversation_id: Option<i32>,
}

pub async fn acp_connect(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpConnectParams>,
) -> Result<Json<String>, AppCommandError> {
    let db = &state.db;
    let manager = &state.connection_manager;

    let connect_barrier = manager.lock_for_connect().await;
    let account_id = crate::db::service::agent_account_service::connection_account(
        &db.conn, params.agent_type, params.agent_account_id, params.conversation_id,
    ).await.map_err(AppCommandError::from)?;
    let runtime_env = acp_commands::build_account_session_runtime_env(
        db,
        params.agent_type,
        params.session_id.as_deref(),
        &state.data_dir,
        account_id.as_deref(),
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;

    // Guard: the session page must never trigger a download or install.
    // If the agent isn't ready, return SdkNotInstalled here so the frontend
    // can prompt the user to install it from Agent Settings.
    acp_commands::verify_agent_installed(params.agent_type)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;

    let emitter = state.emitter.clone();
    let connection_id = acp_commands::spawn_with_conversation_selection(
        manager,
        &connect_barrier,
        &db.conn,
        params.agent_type,
        params.working_dir,
        params.session_id,
        runtime_env,
        "web".to_string(),
        emitter,
        params.conversation_id,
        params.preferred_mode_id,
        params.preferred_config_values.unwrap_or_default(),
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;

    Ok(Json(connection_id))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSetComposerModeParams {
    pub connection_id: String,
    #[serde(default)]
    pub mode_id: Option<String>,
    #[serde(default)]
    pub initial: Option<bool>,
}

pub async fn acp_set_composer_mode(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpSetComposerModeParams>,
) -> Result<Json<bool>, AppCommandError> {
    let applied = state
        .connection_manager
        .set_composer_mode(
            &params.connection_id,
            params.mode_id,
            params.initial.unwrap_or(false),
        )
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(applied))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpDisconnectParams {
    pub connection_id: String,
    #[serde(default)]
    pub only_if_idle: bool,
}

pub async fn acp_disconnect(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpDisconnectParams>,
) -> Result<Json<Option<bool>>, AppCommandError> {
    let manager = &state.connection_manager;
    let result = if params.only_if_idle {
        manager
            .release_idle(&params.connection_id, chrono::Utc::now())
            .await
            .map(Some)
    } else {
        manager
            .disconnect(&params.connection_id)
            .await
            .map(|()| None)
    };
    result
        .map(Json)
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpTouchConnectionParams {
    pub connection_id: String,
}

pub async fn acp_touch_connection(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpTouchConnectionParams>,
) -> Result<Json<bool>, AppCommandError> {
    let touched = state.connection_manager.touch(&params.connection_id).await;
    Ok(Json(touched))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPromptParams {
    pub connection_id: String,
    pub blocks: Vec<crate::acp::types::PromptInputBlock>,
    pub folder_id: Option<i32>,
    pub conversation_id: Option<i32>,
    #[serde(default)]
    pub client_message_id: Option<String>,
    /// An edited message's rewind (see the Tauri command of the same name).
    #[serde(default)]
    pub rewind: Option<crate::acp::rewind::RewindTarget>,
}

pub async fn acp_prompt(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpPromptParams>,
) -> Result<Json<()>, AppCommandError> {
    let manager = &state.connection_manager;
    let sent = match params.rewind {
        Some(rewind) => {
            manager
                .send_prompt_linked_rewinding(
                    &state.db,
                    &params.connection_id,
                    params.blocks,
                    params.folder_id,
                    params.conversation_id,
                    params.client_message_id,
                    rewind,
                )
                .await
        }
        None => {
            manager
                .send_prompt_linked_with_message_id(
                    &state.db,
                    &params.connection_id,
                    params.blocks,
                    params.folder_id,
                    params.conversation_id,
                    None,
                    params.client_message_id,
                )
                .await
        }
    };
    sent.map_err(|e| {
        let message = e.to_string();
        // A concurrent send while a turn is in flight is an expected,
        // recoverable condition (409), not a server fault (500). The
        // frontend re-queues the draft. Other errors stay 500.
        match e {
            AcpError::TurnInProgress => AppCommandError::new(AppErrorCode::TurnInProgress, message),
            // An edited message's rewind was declined: expected, nothing
            // changed, and the client keeps its editor open.
            AcpError::RewindRefused(_) => AppCommandError::new(AppErrorCode::InvalidInput, message),
            // The conversation was moved to another folder: expected, and
            // the client recovers by re-pointing its tab — not a fault.
            AcpError::ConversationMoved { .. } => {
                AppCommandError::new(AppErrorCode::InvalidInput, message)
            }
            _ => AppCommandError::task_execution_failed(message),
        }
    })?;
    // A person typed this in a codeg window: a dispatch they write in is
    // theirs from now on.
    crate::personal_agent::note_owner_prompt(&params.connection_id, params.conversation_id);
    Ok(Json(()))
}

// --- Pattern A: Pure function handlers ---

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPreflightParams {
    pub agent_type: AgentType,
    pub force_refresh: Option<bool>,
}

pub async fn acp_preflight(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpPreflightParams>,
) -> Result<Json<PreflightResult>, AppCommandError> {
    let result = acp_commands::acp_preflight_core(&state.db, params.agent_type, params.force_refresh)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

pub async fn acp_clear_binary_cache(
    Json(params): Json<AgentTypeParams>,
) -> Result<Json<()>, AppCommandError> {
    acp_commands::acp_clear_binary_cache(params.agent_type)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpListAgentSkillsParams {
    pub agent_type: AgentType,
    pub workspace_path: Option<String>,
    /// List dangling links under a skill's name too (owner `broken`).
    #[serde(default)]
    pub include_broken: Option<bool>,
}

pub async fn acp_list_agent_skills(
    Json(params): Json<AcpListAgentSkillsParams>,
) -> Result<Json<AgentSkillsListResult>, AppCommandError> {
    let result = acp_commands::acp_list_agent_skills_with(
        params.agent_type,
        params.workspace_path,
        params.include_broken.unwrap_or(false),
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

pub async fn acp_list_agent_runtime_skills(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpListAgentSkillsParams>,
) -> Result<Json<AgentSkillsListResult>, AppCommandError> {
    let result = acp_commands::acp_list_agent_runtime_skills_core(
        params.agent_type,
        params.workspace_path,
        &state.db,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpReadAgentSkillParams {
    pub agent_type: AgentType,
    pub scope: AgentSkillScope,
    pub skill_id: String,
    pub workspace_path: Option<String>,
}

pub async fn acp_read_agent_skill(
    Json(params): Json<AcpReadAgentSkillParams>,
) -> Result<Json<AgentSkillContent>, AppCommandError> {
    let result = acp_commands::acp_read_agent_skill(
        params.agent_type,
        params.scope,
        params.skill_id,
        params.workspace_path,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSaveAgentSkillParams {
    pub agent_type: AgentType,
    pub scope: AgentSkillScope,
    pub skill_id: String,
    pub content: String,
    pub workspace_path: Option<String>,
    pub layout: Option<AgentSkillLayout>,
    /// A new skill: refused when the id is already used (`id_taken`).
    #[serde(default)]
    pub create: Option<bool>,
}

pub async fn acp_save_agent_skill(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpSaveAgentSkillParams>,
) -> Result<Json<AgentSkillItem>, AppCommandError> {
    let skill = acp_commands::acp_save_agent_skill_core(
        &state.emitter,
        params.agent_type,
        params.scope,
        params.skill_id,
        params.content,
        params.workspace_path,
        params.layout,
        params.create.unwrap_or(false),
    )
    .await?;
    Ok(Json(skill))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpDeleteAgentSkillParams {
    pub agent_type: AgentType,
    pub scope: AgentSkillScope,
    pub skill_id: String,
    pub workspace_path: Option<String>,
    /// Say what the delete would do (who else loses the skill), do nothing.
    #[serde(default)]
    pub preflight: Option<bool>,
    /// The `ack` the preflight returned, for a delete in a folder other
    /// agents read.
    #[serde(default)]
    pub ack: Option<String>,
}

pub async fn acp_delete_agent_skill(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpDeleteAgentSkillParams>,
) -> Result<Json<acp_commands::SkillPageDeleteResult>, AppCommandError> {
    let result = acp_commands::acp_delete_agent_skill_core(
        &state.emitter,
        params.agent_type,
        params.scope,
        params.skill_id,
        params.workspace_path,
        acp_commands::SkillPageDeleteConfirm {
            preflight: params.preflight.unwrap_or(false),
            ack: params.ack,
        },
    )
    .await?;
    Ok(Json(result))
}

// --- Pattern C: ConnectionManager handlers ---

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConnectionIdParams {
    pub connection_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpForkParams {
    pub connection_id: String,
    /// Caller-supplied linkage for a resumed historical conversation whose row
    /// isn't bound to the connection yet (fork-send forks before the first
    /// prompt links it). Both are ignored once the connection is already
    /// linked. See `ConnectionManager::fork_session`.
    #[serde(default)]
    pub conversation_id: Option<i32>,
    #[serde(default)]
    pub folder_id: Option<i32>,
    /// "Fork from here": the rendered turn to fork at. Absent = fork at the
    /// tail, the composer's fork-send behaviour.
    #[serde(default)]
    pub fork_from_turn_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSetModeParams {
    pub connection_id: String,
    pub mode_id: String,
}

pub async fn acp_set_mode(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpSetModeParams>,
) -> Result<Json<()>, AppCommandError> {
    let manager = &state.connection_manager;
    manager
        .set_mode(&params.connection_id, params.mode_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSetConfigOptionParams {
    pub connection_id: String,
    pub config_id: String,
    pub value_id: String,
}

pub async fn acp_set_config_option(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpSetConfigOptionParams>,
) -> Result<Json<()>, AppCommandError> {
    let manager = &state.connection_manager;
    manager
        .set_config_option(&params.connection_id, params.config_id, params.value_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpGoalControlParams {
    pub connection_id: String,
    pub action: crate::acp::connection::GoalControlAction,
}

pub async fn acp_goal_control(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpGoalControlParams>,
) -> Result<Json<()>, AppCommandError> {
    let manager = &state.connection_manager;
    manager
        .goal_control(&state.db.conn, &params.connection_id, params.action)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpDescribeAgentOptionsParams {
    pub agent_type: crate::models::AgentType,
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Config selections to apply on the probe session before reading the
    /// snapshot — callers pass the model so per-model option lists match.
    #[serde(default)]
    pub config_values: Option<std::collections::BTreeMap<String, String>>,
}

pub async fn acp_describe_agent_options(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpDescribeAgentOptionsParams>,
) -> Result<Json<crate::acp::types::AgentOptionsSnapshot>, AppCommandError> {
    let snapshot = crate::commands::acp::acp_describe_agent_options_core(
        &state.connection_manager,
        &state.db,
        &state.data_dir,
        params.agent_type,
        params.working_dir,
        params.config_values.unwrap_or_default(),
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(snapshot))
}

pub async fn acp_cancel(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpConnectionIdParams>,
) -> Result<Json<()>, AppCommandError> {
    // A personal agent's handed-out work: the owner stopping it (D2),
    // through to its end even if this request is dropped.
    let conn = params.connection_id.clone();
    let stopped = crate::commands::personal_agent::on_own_task(async move {
        crate::personal_agent::stop::note_owner_cancel(&conn)
            .await
            .map_err(AppCommandError::task_execution_failed)
    })
    .await?;
    if stopped {
        return Ok(Json(()));
    }
    let manager = &state.connection_manager;
    manager
        .cancel(&state.db.conn, &params.connection_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_fork(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpForkParams>,
) -> Result<Json<ForkResultInfo>, AppCommandError> {
    let manager = &state.connection_manager;
    let result = manager
        .fork_session(
            &state.db,
            &params.connection_id,
            params.conversation_id,
            params.folder_id,
            params.fork_from_turn_id,
        )
        .await
        .map_err(|e| {
            let message = e.to_string();
            // A fork requested while a turn is in flight is an expected,
            // recoverable condition (409) — the frontend re-queues — not a
            // server fault (500). Mirror `acp_prompt`. Other errors stay 500.
            match e {
                AcpError::TurnInProgress => {
                    AppCommandError::new(AppErrorCode::TurnInProgress, message)
                }
                _ => AppCommandError::task_execution_failed(message),
            }
        })?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpStopAsyncTaskParams {
    pub connection_id: String,
    pub task_id: String,
}

/// `Ok(false)` = the adapter declined to stop the task — a real answer, not a
/// failure, so it is a 200 with `false` rather than an error status.
pub async fn acp_stop_async_task(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpStopAsyncTaskParams>,
) -> Result<Json<bool>, AppCommandError> {
    let stopped = state
        .connection_manager
        .stop_async_task(&params.connection_id, &params.task_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(stopped))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRespondPermissionParams {
    pub connection_id: String,
    pub request_id: String,
    pub option_id: String,
}

pub async fn acp_respond_permission(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpRespondPermissionParams>,
) -> Result<Json<()>, AppCommandError> {
    let manager = &state.connection_manager;
    manager
        .respond_permission(&params.connection_id, &params.request_id, &params.option_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAnswerQuestionParams {
    pub connection_id: String,
    pub question_id: String,
    pub answer: crate::acp::question::QuestionAnswer,
}

pub async fn acp_answer_question(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpAnswerQuestionParams>,
) -> Result<Json<()>, AppCommandError> {
    let manager = &state.connection_manager;
    manager
        .answer_question(&params.connection_id, &params.question_id, params.answer)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAnswerPlanApprovalParams {
    pub connection_id: String,
    pub approval_id: String,
    pub answer: crate::acp::plan_approval::PlanApprovalAnswer,
}

pub async fn acp_answer_plan_approval(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpAnswerPlanApprovalParams>,
) -> Result<Json<()>, AppCommandError> {
    let manager = &state.connection_manager;
    manager
        .answer_plan_approval(&params.connection_id, &params.approval_id, params.answer)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_list_connections(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<ConnectionInfo>>, AppCommandError> {
    let manager = &state.connection_manager;
    let result = manager.list_connections().await;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpGetSessionSnapshotParams {
    pub connection_id: String,
}

pub async fn acp_get_session_snapshot(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpGetSessionSnapshotParams>,
) -> Result<Json<Option<crate::acp::LiveSessionSnapshot>>, AppCommandError> {
    let snap = acp_commands::acp_get_session_snapshot_core(
        &state.connection_manager,
        &params.connection_id,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(snap))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpGetSessionSnapshotByConversationParams {
    pub conversation_id: i32,
}

pub async fn acp_get_session_snapshot_by_conversation(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpGetSessionSnapshotByConversationParams>,
) -> Result<Json<Option<crate::acp::LiveSessionSnapshot>>, AppCommandError> {
    let snap = acp_commands::acp_get_session_snapshot_by_conversation_core(
        &state.connection_manager,
        params.conversation_id,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(snap))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpFindConnectionForConversationParams {
    pub conversation_id: i32,
    /// Optional session id (`external_id`) fallback, matched (with `agent_type`)
    /// when no live connection is bound to `conversation_id` yet (pre-first-
    /// prompt window).
    #[serde(default)]
    pub session_id: Option<String>,
    pub agent_type: AgentType,
}

pub async fn acp_find_connection_for_conversation(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpFindConnectionForConversationParams>,
) -> Result<Json<Option<crate::acp::ConversationConnectionInfo>>, AppCommandError> {
    let info = acp_commands::acp_find_connection_for_saved_conversation_core(
        &state.connection_manager,
        &state.db,
        params.conversation_id,
        params.session_id.as_deref(),
        params.agent_type,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(info))
}

// --- Pattern B+: Core function handlers ---

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdateAgentPreferencesParams {
    pub agent_type: AgentType,
    pub enabled: bool,
    pub env: BTreeMap<String, String>,
    pub config_json: Option<String>,
    pub codex_auth_json: Option<String>,
    pub codex_config_toml: Option<String>,
}

pub async fn acp_update_agent_preferences(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateAgentPreferencesParams>,
) -> Result<Json<usize>, AppCommandError> {
    let db = &state.db;
    let emitter = state.emitter.clone();
    let affected = acp_commands::acp_update_agent_preferences_and_refresh(
        params.agent_type,
        params.enabled,
        params.env,
        params.config_json,
        params.codex_auth_json,
        params.codex_config_toml,
        db,
        &state.connection_manager,
        &state.data_dir,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(affected))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdateAgentEnvParams {
    pub agent_type: AgentType,
    pub enabled: bool,
    pub env: BTreeMap<String, String>,
    pub model_provider_id: Option<i32>,
    #[serde(default)]
    pub model_provider_protocol: Option<crate::models::model_provider::ProviderProtocol>,
    #[serde(default)]
    pub model_provider_model: Option<String>,
}

pub async fn acp_update_agent_env(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateAgentEnvParams>,
) -> Result<Json<usize>, AppCommandError> {
    let db = &state.db;
    let emitter = state.emitter.clone();
    let affected = acp_commands::acp_update_agent_env_and_refresh(
        params.agent_type,
        params.enabled,
        params.env,
        acp_commands::ProviderBindingRequest::from_args(
            params.model_provider_id,
            params.model_provider_protocol,
            params.model_provider_model,
        ),
        db,
        &state.connection_manager,
        &state.data_dir,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(affected))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdateAgentConfigParams {
    pub agent_type: AgentType,
    pub config_json: Option<String>,
    pub system_instructions_content: Option<String>,
    #[serde(default)]
    pub system_instructions_file_path: Option<String>,
    pub codex_auth_json: Option<String>,
    pub codex_config_toml: Option<String>,
    #[serde(default)]
    pub codex_config_toml_baseline: Option<String>,
    pub codex_model_catalog: Option<String>,
    pub codex_sandbox: Option<crate::acp::types::CodexSandboxStructuredConfig>,
    pub grok_config_toml: Option<String>,
    pub grok_structured: Option<crate::acp::types::GrokStructuredConfig>,
    pub cursor_cli_config_json: Option<String>,
    pub cursor_structured: Option<crate::acp::types::CursorStructuredConfig>,
}

pub async fn acp_update_agent_config(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateAgentConfigParams>,
) -> Result<Json<usize>, AppCommandError> {
    let emitter = state.emitter.clone();
    let affected = acp_commands::acp_update_agent_config_and_refresh(
        params.agent_type,
        params.config_json,
        params.system_instructions_content,
        params.system_instructions_file_path,
        params.codex_auth_json,
        params.codex_config_toml,
        params.codex_config_toml_baseline,
        params.codex_model_catalog,
        params.codex_sandbox,
        params.grok_config_toml,
        params.grok_structured,
        params.cursor_cli_config_json,
        params.cursor_structured,
        &state.db,
        &state.connection_manager,
        &state.data_dir,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(affected))
}

/// Optional live personal access token from the Qoder settings form, forwarded
/// so the `status` probe reports on what's on screen.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct QoderProbeParams {
    pub personal_access_token: Option<String>,
}

pub async fn acp_qoder_auth_status(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<QoderProbeParams>,
) -> Result<Json<crate::acp::types::QoderAuthStatus>, AppCommandError> {
    Ok(Json(
        acp_commands::acp_qoder_auth_status_core(&state.db, params.personal_access_token).await,
    ))
}

/// Optional live API key from the Cursor settings form, forwarded so the
/// `status` / `models` probes test what's on screen (empty ⇒ browser-login).
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CursorProbeParams {
    pub api_key: Option<String>,
}

pub async fn acp_cursor_auth_status(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CursorProbeParams>,
) -> Result<Json<crate::acp::types::CursorAuthStatus>, AppCommandError> {
    Ok(Json(
        acp_commands::acp_cursor_auth_status_core(&state.db, params.api_key).await,
    ))
}

pub async fn acp_cursor_list_models(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CursorProbeParams>,
) -> Result<Json<crate::acp::types::CursorModelsResult>, AppCommandError> {
    Ok(Json(
        acp_commands::acp_cursor_list_models_core(&state.db, params.api_key).await,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdateHermesConfigParams {
    pub provider: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub raw_config_yaml: Option<String>,
}

pub async fn acp_update_hermes_config(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateHermesConfigParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    acp_commands::acp_update_hermes_config_core(
        acp_commands::HermesConfigUpdate {
            provider: params.provider,
            api_key: params.api_key,
            model: params.model,
            base_url: params.base_url,
            raw_config_yaml: params.raw_config_yaml,
        },
        &emitter,
    )
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdateKimiCodeConfigParams {
    pub mode: String,
    #[serde(default)]
    pub interface_type: Option<String>,
    #[serde(default)]
    pub auth_type: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub max_context_size: Option<i64>,
    #[serde(default)]
    pub vertex_project: Option<String>,
    #[serde(default)]
    pub vertex_location: Option<String>,
    #[serde(default)]
    pub raw_config_toml: Option<String>,
    #[serde(default)]
    pub reasoning_enabled: Option<bool>,
    #[serde(default)]
    pub always_thinking: Option<bool>,
    #[serde(default)]
    pub support_efforts: Option<Vec<String>>,
    #[serde(default)]
    pub default_effort: Option<String>,
}

#[derive(Deserialize)]
pub struct AcpUpdateClaudeModelPickerParams {
    pub models: Vec<String>,
}

pub async fn acp_update_claude_model_picker(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateClaudeModelPickerParams>,
) -> Result<Json<usize>, AppCommandError> {
    let affected = acp_commands::acp_update_claude_model_picker_core(
        params.models,
        &state.db,
        &state.connection_manager,
        &state.data_dir,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(affected))
}

pub async fn acp_update_kimi_code_config(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateKimiCodeConfigParams>,
) -> Result<Json<usize>, AppCommandError> {
    let emitter = state.emitter.clone();
    let affected = acp_commands::acp_update_kimi_code_config_and_refresh(
        acp_commands::KimiCodeConfigUpdate {
            mode: params.mode,
            interface_type: params.interface_type,
            auth_type: params.auth_type,
            base_url: params.base_url,
            api_key: params.api_key,
            model: params.model,
            max_context_size: params.max_context_size,
            vertex_project: params.vertex_project,
            vertex_location: params.vertex_location,
            raw_config_toml: params.raw_config_toml,
            reasoning_enabled: params.reasoning_enabled,
            always_thinking: params.always_thinking,
            support_efforts: params.support_efforts,
            default_effort: params.default_effort,
        },
        &state.db,
        &state.connection_manager,
        &state.data_dir,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(affected))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdatePiConfigParams {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub thinking_level: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub custom_base_url: Option<String>,
    #[serde(default)]
    pub custom_api: Option<String>,
    #[serde(default)]
    pub model_reasoning: Option<acp_commands::PiModelReasoningSpec>,
    #[serde(default)]
    pub custom_models: Option<Vec<String>>,
}

pub async fn acp_update_pi_config(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdatePiConfigParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    acp_commands::acp_update_pi_config_core(
        acp_commands::PiConfigUpdate {
            provider: params.provider,
            model: params.model,
            thinking_level: params.thinking_level,
            api_key: params.api_key,
            custom_base_url: params.custom_base_url,
            custom_api: params.custom_api,
            model_reasoning: params.model_reasoning,
            custom_models: params.custom_models,
        },
        &state.db,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_load_pi_config(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<acp_commands::PiConfigProjection>, AppCommandError> {
    let config = acp_commands::load_pi_config_for_db(&state.db)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(config))
}

pub async fn acp_list_pi_model_capabilities(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<acp_commands::PiModelCatalog>, AppCommandError> {
    Ok(Json(
        acp_commands::list_pi_model_catalog_core(&state.db, &state.data_dir).await,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpLoadDeepSeekModelCatalogParams {
    /// The deepseek-acp version the settings page judges by (installed, else
    /// pinned): it decides which document holds the catalog.
    #[serde(default)]
    pub version: Option<String>,
}

pub async fn acp_load_deepseek_model_catalog(
    Json(params): Json<AcpLoadDeepSeekModelCatalogParams>,
) -> Result<Json<deepseek_settings_commands::DeepSeekModelCatalog>, AppCommandError> {
    Ok(Json(
        deepseek_settings_commands::load_deepseek_model_catalog_core(params.version.as_deref()),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdateDeepSeekModelCatalogParams {
    /// Absent (or empty) clears the stored catalog so the agent's built-in one
    /// is inherited again.
    #[serde(default)]
    pub models: Option<Vec<deepseek_settings_commands::DeepSeekCatalogModel>>,
    /// As in [`AcpLoadDeepSeekModelCatalogParams::version`].
    #[serde(default)]
    pub version: Option<String>,
}

pub async fn acp_update_deepseek_model_catalog(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateDeepSeekModelCatalogParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    deepseek_settings_commands::update_deepseek_model_catalog_core(
        params.models,
        params.version.as_deref(),
        &emitter,
    )
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_load_deepseek_provider_routes(
) -> Result<Json<deepseek_settings_commands::DeepSeekProviderRoutes>, AppCommandError> {
    Ok(Json(
        deepseek_settings_commands::load_deepseek_provider_routes_core(),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdateDeepSeekProviderRoutesParams {
    /// Absent (or empty) clears the stored routes so only the official
    /// DeepSeek route remains.
    #[serde(default)]
    pub routes: Option<Vec<deepseek_settings_commands::DeepSeekProviderRoute>>,
}

pub async fn acp_update_deepseek_provider_routes(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateDeepSeekProviderRoutesParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    deepseek_settings_commands::update_deepseek_provider_routes_core(params.routes, &emitter)
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpValidatePiCommandParams {
    pub command: String,
}

pub async fn acp_validate_pi_command(
    Json(params): Json<AcpValidatePiCommandParams>,
) -> Result<Json<acp_commands::PiCommandValidation>, AppCommandError> {
    Ok(Json(acp_commands::acp_validate_pi_command_core(
        params.command,
    )))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAntigravityLoginStartParams {
    pub method_id: String,
    pub account_id: Option<String>,
}

pub async fn acp_antigravity_login_start(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpAntigravityLoginStartParams>,
) -> Result<Json<crate::acp::antigravity_login::AntigravityLoginStart>, AppCommandError> {
    let result = acp_commands::acp_antigravity_account_login_start_core(&state.db, params.method_id, params.account_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAntigravityLoginFinishParams {
    pub handle: String,
    pub redirect: String,
}

pub async fn acp_antigravity_login_finish(
    Json(params): Json<AcpAntigravityLoginFinishParams>,
) -> Result<Json<crate::acp::antigravity_login::AntigravityLoginOutcome>, AppCommandError> {
    let result = acp_commands::acp_antigravity_login_finish_core(params.handle, params.redirect)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAntigravityLoginCancelParams {
    pub handle: String,
}

pub async fn acp_antigravity_login_cancel(
    Json(params): Json<AcpAntigravityLoginCancelParams>,
) -> Result<Json<()>, AppCommandError> {
    acp_commands::acp_antigravity_login_cancel_core(params.handle)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_antigravity_sign_out(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<()>, AppCommandError> {
    acp_commands::acp_antigravity_sign_out_core(&state.db, &state.connection_manager)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPiProjectTrustStateParams {
    pub workspace: String,
    pub agent_account_id: Option<String>,
}

pub async fn acp_pi_project_trust_state(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpPiProjectTrustStateParams>,
) -> Result<Json<acp_commands::PiProjectTrustState>, AppCommandError> {
    let result = acp_commands::acp_pi_project_trust_state_core(&state.db, params.workspace, params.agent_account_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPiSetProjectTrustParams {
    pub workspace: String,
    pub agent_account_id: Option<String>,
    /// `null` clears codeg's entry for this exact folder (revoke), rather than
    /// recording a verdict — matching the command's `Option<bool>`.
    #[serde(default)]
    pub trusted: Option<bool>,
}

pub async fn acp_pi_set_project_trust(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpPiSetProjectTrustParams>,
) -> Result<Json<()>, AppCommandError> {
    acp_commands::acp_pi_set_project_trust_core(&state.db, params.workspace, params.trusted, params.agent_account_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPiAcknowledgeProjectTrustParams {
    pub workspace: String,
    pub agent_account_id: Option<String>,
}

pub async fn acp_pi_acknowledge_project_trust(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpPiAcknowledgeProjectTrustParams>,
) -> Result<Json<()>, AppCommandError> {
    acp_commands::acp_pi_acknowledge_project_trust_core(&state.db, params.workspace, params.agent_account_id)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_pi_list_trust_entries(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<acp_commands::PiTrustEntry>>, AppCommandError> {
    let result = acp_commands::acp_pi_list_trust_entries_core(&state.db)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpDownloadAgentBinaryParams {
    pub agent_type: AgentType,
    #[serde(default)]
    pub version: Option<String>,
    pub task_id: String,
}

pub async fn acp_download_agent_binary(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpDownloadAgentBinaryParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    acp_commands::acp_download_agent_binary_core(
        params.agent_type,
        params.version,
        params.task_id,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUpdateSystemAgentParams {
    pub agent_type: AgentType,
    pub task_id: String,
}

pub async fn acp_update_system_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUpdateSystemAgentParams>,
) -> Result<Json<Option<String>>, AppCommandError> {
    let emitter = state.emitter.clone();
    let version = acp_commands::acp_update_system_agent_core(
        params.agent_type,
        params.task_id,
        &state.db,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(version))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpInstallUvToolParams {
    pub task_id: String,
}

pub async fn acp_install_uv_tool(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpInstallUvToolParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    acp_commands::acp_install_uv_tool_core(params.task_id, &emitter)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_detect_agent_local_version(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AgentTypeParams>,
) -> Result<Json<Option<String>>, AppCommandError> {
    let db = &state.db;
    let emitter = state.emitter.clone();
    let result =
        acp_commands::acp_detect_agent_local_version_core(params.agent_type, &db.conn, &emitter)
            .await
            .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

pub async fn acp_fetch_agent_latest_release(
    Json(params): Json<AgentTypeParams>,
) -> Result<Json<Option<crate::acp::latest_release::AgentLatestRelease>>, AppCommandError> {
    let result = acp_commands::acp_fetch_agent_latest_release_core(params.agent_type)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPrepareNpxAgentParams {
    pub agent_type: AgentType,
    pub registry_version: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub clean_first: bool,
    pub task_id: String,
}

pub async fn acp_prepare_npx_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpPrepareNpxAgentParams>,
) -> Result<Json<String>, AppCommandError> {
    let db = &state.db;
    let emitter = state.emitter.clone();
    let result = acp_commands::acp_prepare_npx_agent_core(
        params.agent_type,
        params.registry_version,
        params.version,
        params.clean_first,
        params.task_id,
        db,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpUninstallAgentParams {
    pub agent_type: AgentType,
    pub task_id: String,
}

pub async fn acp_uninstall_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpUninstallAgentParams>,
) -> Result<Json<()>, AppCommandError> {
    let db = &state.db;
    let emitter = state.emitter.clone();
    acp_commands::acp_uninstall_agent_core(params.agent_type, params.task_id, db, &emitter)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPiBinaryParams {
    pub task_id: String,
}

pub async fn acp_install_pi_binary(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpPiBinaryParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    acp_commands::acp_install_pi_binary_core(params.task_id, &emitter)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_uninstall_pi_binary(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpPiBinaryParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    acp_commands::acp_uninstall_pi_binary_core(params.task_id, &emitter)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpReorderAgentsParams {
    pub agent_types: Vec<AgentType>,
}

pub async fn acp_reorder_agents(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpReorderAgentsParams>,
) -> Result<Json<()>, AppCommandError> {
    let db = &state.db;
    let emitter = state.emitter.clone();
    acp_commands::acp_reorder_agents_core(&params.agent_types, db, &emitter)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn opencode_list_plugins() -> Result<Json<PluginList>, AppCommandError> {
    let result = acp_commands::opencode_list_plugins_core()
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpencodeProviderCatalogParams {
    #[serde(default)]
    pub force_refresh: Option<bool>,
}

pub async fn opencode_provider_catalog(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<OpencodeProviderCatalogParams>,
) -> Result<Json<Vec<crate::acp::opencode_catalog::CatalogProvider>>, AppCommandError> {
    let catalog = acp_commands::opencode_provider_catalog_core(
        &state.data_dir,
        params.force_refresh.unwrap_or(false),
    )
    .await;
    Ok(Json(catalog))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexBundledCatalogParams {
    #[serde(default)]
    pub force_refresh: Option<bool>,
}

pub async fn codex_bundled_catalog(
    Extension(_state): Extension<Arc<AppState>>,
    Json(params): Json<CodexBundledCatalogParams>,
) -> Result<Json<Vec<serde_json::Value>>, AppCommandError> {
    Ok(Json(
        acp_commands::codex_bundled_catalog_core(params.force_refresh.unwrap_or(false)).await,
    ))
}

/// Wrapper matching the Tauri commands' single `params` argument.
#[derive(Deserialize)]
pub struct CodexCatalogRequestBody {
    pub params: crate::commands::codex_catalog::CodexCatalogRequestParams,
}

#[derive(Deserialize)]
pub struct CodexPlanPreviewBody {
    pub params: crate::commands::codex_catalog::CodexPlanPreviewParams,
}

pub async fn codex_catalog_plan_preview(
    Json(body): Json<CodexPlanPreviewBody>,
) -> Result<Json<crate::acp::codex_catalog_commit::PlanPreview>, AppCommandError> {
    crate::commands::codex_catalog::codex_catalog_plan_preview_core(body.params)
        .await
        .map(Json)
}

pub async fn codex_fetch_endpoint_catalog(
    Extension(state): Extension<Arc<AppState>>,
    Json(body): Json<CodexCatalogRequestBody>,
) -> Result<Json<crate::commands::codex_catalog::CodexEndpointCatalogView>, AppCommandError> {
    crate::commands::codex_catalog::codex_fetch_endpoint_catalog_core(&state.db, body.params)
        .await
        .map(Json)
}

pub async fn codex_endpoint_catalog_published(
    Extension(state): Extension<Arc<AppState>>,
    Json(body): Json<CodexCatalogRequestBody>,
) -> Result<Json<crate::commands::codex_catalog::CatalogLookup>, AppCommandError> {
    crate::commands::codex_catalog::codex_endpoint_catalog_published_core(&state.db, body.params)
        .await
        .map(Json)
}

pub async fn codex_endpoint_catalog_cached(
    Extension(state): Extension<Arc<AppState>>,
    Json(body): Json<CodexCatalogRequestBody>,
) -> Result<Json<crate::commands::codex_catalog::CatalogLookup>, AppCommandError> {
    crate::commands::codex_catalog::codex_endpoint_catalog_cached_core(&state.db, body.params)
        .await
        .map(Json)
}

pub async fn codex_endpoint_catalog_status(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<crate::commands::codex_catalog::CodexCatalogStatus>, AppCommandError> {
    crate::commands::codex_catalog::codex_endpoint_catalog_status_core(&state.db)
        .await
        .map(Json)
}

pub async fn codex_refresh_endpoint_catalog(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<crate::commands::codex_catalog::CodexCatalogStatus>, AppCommandError> {
    let emitter = state.emitter.clone();
    crate::commands::codex_catalog::codex_refresh_endpoint_catalog_core(&state.db, &emitter)
        .await
        .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpencodePluginSpecParams {
    pub spec: String,
}

pub async fn opencode_add_plugin(
    Json(params): Json<OpencodePluginSpecParams>,
) -> Result<Json<PluginList>, AppCommandError> {
    let result = acp_commands::opencode_add_plugin_core(params.spec)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

pub async fn opencode_remove_plugin(
    Json(params): Json<OpencodePluginSpecParams>,
) -> Result<Json<PluginList>, AppCommandError> {
    let result = acp_commands::opencode_remove_plugin_core(params.spec)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

pub async fn codex_request_device_code(
) -> Result<Json<acp_commands::CodexDeviceCodeResponse>, AppCommandError> {
    let result = acp_commands::codex_request_device_code_core()
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexPollDeviceCodeParams {
    pub device_auth_id: String,
    pub user_code: String,
}

pub async fn codex_poll_device_code(
    Json(params): Json<CodexPollDeviceCodeParams>,
) -> Result<Json<acp_commands::CodexDeviceCodePollResult>, AppCommandError> {
    let result = acp_commands::codex_poll_device_code_core(params.device_auth_id, params.user_code)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

// ---------------------------------------------------------------------------
// Custom ACP agents (user-registered). See `commands::custom_agents`.
// ---------------------------------------------------------------------------

pub async fn acp_list_custom_agents(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<custom_agent_commands::CustomAgentInfo>>, AppCommandError> {
    let result = custom_agent_commands::acp_list_custom_agents_core(&state.db)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpLoginExtraAgentParams {
    pub registry_id: String,
}

pub async fn acp_login_extra_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpLoginExtraAgentParams>,
) -> Result<Json<custom_agent_commands::ExtraSlotLoginResult>, AppCommandError> {
    let result = custom_agent_commands::acp_login_extra_agent_core(&params.registry_id, &state.db)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

/// Wrapper matching the Tauri command's single `params` argument — the shared
/// frontend client sends the same body to both runtimes.
#[derive(Deserialize)]
pub struct AcpSaveCustomAgentBody {
    pub params: custom_agent_commands::SaveCustomAgentParams,
}

pub async fn acp_save_custom_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(body): Json<AcpSaveCustomAgentBody>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    custom_agent_commands::acp_save_custom_agent_params_core(body.params, &state.db, &emitter)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpDeleteCustomAgentParams {
    pub registry_id: String,
    #[serde(default)]
    pub delete_transcripts: bool,
}

pub async fn acp_delete_custom_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpDeleteCustomAgentParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    custom_agent_commands::acp_delete_custom_agent_core(
        params.registry_id,
        params.delete_transcripts,
        &state.db,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_fetch_registry_catalog(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<crate::acp::remote_registry::RegistryCatalogAgent>>, AppCommandError> {
    let result = custom_agent_commands::acp_fetch_registry_catalog_core(&state.db)
        .await
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAddRegistryAgentParams {
    pub registry_id: String,
    #[serde(default)]
    pub distribution_kind: Option<String>,
}

pub async fn acp_add_registry_agent(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AcpAddRegistryAgentParams>,
) -> Result<Json<()>, AppCommandError> {
    let emitter = state.emitter.clone();
    custom_agent_commands::acp_add_registry_agent_core(
        params.registry_id,
        params.distribution_kind,
        &state.db,
        &emitter,
    )
    .await
    .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    Ok(Json(()))
}

pub async fn acp_current_platform() -> Json<String> {
    Json(custom_agent_commands::acp_current_platform_core())
}

#[cfg(test)]
mod tests {

    use super::*;

    use crate::acp::agent_mentions::append_agent_routes;

    /// The editor reopens what it just saved from this response, so the web
    /// endpoint must return the saved item as the desktop command does.
    #[cfg(not(windows))] // a home of its own: `skills::tests::with_hermetic_home`
    #[tokio::test]
    async fn skill_save_returns_the_item_the_web_editor_needs() {
        let tmp = tempfile::tempdir().unwrap();
        let params = serde_json::from_value(serde_json::json!({
            "agentType": "zcode",
            "scope": "project",
            "skillId": "web-skill",
            "content": "---\nname: web-skill\ndescription: Test\n---\nbody",
            "workspacePath": tmp.path().to_string_lossy(),
            "layout": "markdown_file"
        }))
        .unwrap();
        // The handler announces the change through the server's emitter, and
        // the save consults Codeg's skill store: under a home of the test's own.
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let state = Arc::new(AppState::new_for_test(db, tmp.path().join("data")));
        let home = tempfile::tempdir().unwrap();
        let response = crate::skills::tests::with_hermetic_home(
            home.path(),
            acp_save_agent_skill(Extension(state), Json(params)),
        )
        .await
        .unwrap();
        let value = serde_json::to_value(response.0).unwrap();
        assert_eq!(value["id"], "web-skill");
        assert_eq!(value["scope"], "project");
        assert_eq!(value["layout"], "skill_directory");
        assert_eq!(value["description"], "Test");
        let directory = tmp.path().join(".zcode/skills/web-skill");
        assert_eq!(
            std::path::Path::new(value["path"].as_str().unwrap()),
            directory
        );
        assert!(std::fs::read_to_string(directory.join("SKILL.md"))
            .unwrap()
            .ends_with("body"));
    }

    #[test]
    fn prompt_params_deserialize_camel_case_fields() {
        let params: AcpPromptParams = serde_json::from_value(serde_json::json!({
            "connectionId": "conn-1",
            "blocks": [{"type": "text", "text": "delegate this"}],
            "folderId": 7,
            "conversationId": 9,
            "clientMessageId": "optimistic-1"
        }))
        .unwrap();

        assert_eq!(params.connection_id, "conn-1");
        assert_eq!(params.folder_id, Some(7));
        assert_eq!(params.client_message_id.as_deref(), Some("optimistic-1"));
    }

    #[test]
    fn an_older_clients_agent_mentions_sidecar_is_ignored_not_rejected() {
        // The sidecar was removed; a client that still posts it must keep
        // working, since routing now comes from the prompt's own visible link.
        let params: AcpPromptParams = serde_json::from_value(serde_json::json!({
            "connectionId": "conn-1",
            "blocks": [{
                "type": "text",
                "text": "ask [@Antigravity](codeg://agent/antigravity)"
            }],
            "agentMentions": [{"agentType": "codex", "proof": "whatever"}]
        }))
        .expect("an unknown field must not fail the request");

        let mut blocks = params.blocks;
        append_agent_routes(&mut blocks, true);

        // The frame follows the VISIBLE link, so the stale sidecar's `codex`
        // has no effect either way.
        assert_eq!(blocks.len(), 2);
        let crate::acp::types::PromptInputBlock::Text { text } = &blocks[1] else {
            panic!("expected a routing text block");
        };
        assert!(text.contains(r#"{"agentType":"antigravity"}"#));
        assert!(!text.contains("codex"));
    }
}
#[cfg(test)]
mod extra_slot_login_api_tests {
    use super::*;
    use axum_test::TestServer;
    use serde_json::{json, Value};

    #[test]
    fn isolated_sign_in_round_trips_through_the_authenticated_http_api() {
        // The registry is process-wide; keep its test guard outside the async runtime.
        let _guard = crate::acp::custom_registry::hydrate_test_guard();
        struct ClearRegistry;
        impl Drop for ClearRegistry {
            fn drop(&mut self) { crate::acp::custom_registry::hydrate(&[]); }
        }
        let _clear = ClearRegistry;
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let data = tempfile::tempdir().unwrap();
        let static_dir = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let auth = home.path().join("auth.json");
        std::fs::write(&auth, b"untouched-account-file").unwrap();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let state = Arc::new(AppState::new_for_test(db, data.path().to_path_buf()));
        let router = crate::web::router::build_router(
            state,
            "test-login-token".into(),
            static_dir.path().to_path_buf(),
            Arc::new(crate::web::shutdown::ShutdownSignal::new()),
        );
        let server = TestServer::new(router).unwrap();
        server.post("/api/acp_login_extra_agent")
            .json(&json!({"registryId": "codex-login-test"})).await.assert_status_unauthorized();
        let saved = server.post("/api/acp_save_custom_agent")
            .add_header("authorization", "Bearer test-login-token")
            .json(&json!({"params": {
                "registryId": "codex-login-test", "name": "Work", "version": "1.0.0",
                "distributionKind": "npx", "spec": {"npx": {
                    "package": "@agentclientprotocol/codex-acp@1.0.0", "cmd": "codex-acp",
                    "env": {"CODEX_HOME": home.path().display().to_string()}
                }}
            }})).await;
        saved.assert_status_ok();
        let listed = server.post("/api/acp_list_custom_agents")
            .add_header("authorization", "Bearer test-login-token").json(&json!({})).await;
        listed.assert_status_ok();
        let rows: Value = listed.json();
        assert_eq!(rows[0]["isolatedLogin"]["key"], "CODEX_HOME");
        let login = server.post("/api/acp_login_extra_agent")
            .add_header("authorization", "Bearer test-login-token")
            .json(&json!({"registryId": "codex-login-test"})).await;
        login.assert_status_ok();
        let result: Value = login.json();
        assert_eq!(result["home"], home.path().display().to_string());
        assert_eq!(result["launched"], false);
        assert!(!result["command"].as_str().unwrap().is_empty());
        assert_eq!(std::fs::read(auth).unwrap(), b"untouched-account-file");
        });
    }
}
