//! ACP agent commands: shared types and helpers here, each area in a child
//! module (re-exported, so every `commands::acp::…` path keeps working).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
#[cfg(feature = "tauri-runtime")]
use tauri::{Manager, State};

use crate::acp::binary_cache;
use crate::acp::custom_registry;
use crate::acp::error::AcpError;
use crate::acp::latest_release;
use crate::acp::manager::ConnectionManager;
use crate::acp::opencode_plugins::{self, PluginList};
use crate::acp::registry;
use crate::acp::types::{
    AcpAgentInfo, AgentDiagnosticsReport, AgentSkillItem, AgentSkillLayout, AgentSkillScope,
    CodexGranularApproval, CodexSandboxSettings, CodexSandboxStructuredConfig,
    CodexWorkspaceWrite, ConfigStaleKind, ConnectionStatus, DiagCheck, DiagLevel, DiagSection,
    DiagnosticsVerdict, GrokSettings, GrokStructuredConfig,
};
#[cfg(feature = "tauri-runtime")]
use crate::acp::types::{ConnectionInfo, ForkResultInfo, PromptInputBlock};
use crate::db::service::agent_setting_service;
use crate::db::service::model_provider_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

// Defined in `commands::officecli` (core), where the officecli resolver
// needs it too; re-exported for this module and its callers.
pub use crate::commands::officecli::resolve_command_on_path;

mod config_paths;
mod config_paths_cline;
mod config_paths_codex;
mod config_paths_grok;
mod config_paths_hermes;
mod config_paths_kimi;
mod config_paths_pi;
mod connect;
mod connection_report;
mod env;
mod install;
mod install_detect;
mod install_native;
mod install_npm;
mod latest;
mod mcp;
mod preflight;
mod settings;
mod settings_auth;
mod settings_trust;
mod skills;

use self::config_paths::*;
use self::config_paths_cline::*;
use self::config_paths_codex::*;
use self::config_paths_grok::*;
use self::config_paths_hermes::*;
use self::config_paths_kimi::*;
use self::config_paths_pi::*;
#[cfg(test)]
use self::connect::*;
use self::env::*;
use self::install::*;
use self::install_detect::*;
use self::install_native::*;
use self::install_npm::*;
use self::mcp::*;
#[cfg(test)]
use self::preflight::*;
#[cfg(test)]
use self::settings::*;
#[cfg(test)]
use self::settings_auth::*;
#[cfg(test)]
use self::skills::*;

pub use self::config_paths::{
    agent_native_home, agent_system_instructions_path, claude_global_config_path, codex_home_dir,
    default_codex_home, hermes_home_dir, load_agent_local_config_json,
    load_agent_system_instructions, parse_cursor_settings,
};
pub use self::config_paths_codex::apply_codex_sandbox_config;
pub use self::config_paths_hermes::{
    acp_update_hermes_config_core, ensure_hermes_home_secure, hermes_config_yaml_path,
    reconcile_hermes_runtime_env, write_hermes_secret_file, HermesConfigUpdate,
};
#[cfg(feature = "tauri-runtime")]
pub use self::config_paths_hermes::{
    __cmd__acp_open_hermes_setup_terminal, __cmd__acp_reveal_hermes_home,
    __cmd__acp_update_hermes_config, __tauri_command_name_acp_open_hermes_setup_terminal,
    __tauri_command_name_acp_reveal_hermes_home, __tauri_command_name_acp_update_hermes_config,
    acp_open_hermes_setup_terminal, acp_reveal_hermes_home, acp_update_hermes_config,
};
pub use self::config_paths_kimi::{
    acp_update_kimi_code_config_and_refresh, acp_update_kimi_code_config_core, KimiCodeConfigUpdate,
};
#[cfg(feature = "tauri-runtime")]
pub use self::config_paths_kimi::{
    __cmd__acp_update_kimi_code_config, __tauri_command_name_acp_update_kimi_code_config,
    acp_update_kimi_code_config,
};
pub use self::config_paths_pi::{
    acp_update_pi_config_core, list_pi_model_catalog_core, load_pi_config_at,
    load_pi_config_for_db, pi_agent_dir, pi_stored_api_key, PiCatalogStatus, PiConfigProjection,
    PiConfigUpdate, PiCustomModel, PiCustomProvider, PiModelCapability, PiModelCatalog,
    PiModelReasoningSpec, CHILD_HOME_KEY,
};
pub(crate) use self::config_paths_pi::pi_agent_dir_for_env;
#[cfg(feature = "tauri-runtime")]
pub use self::config_paths_pi::{
    __cmd__acp_list_pi_model_capabilities, __cmd__acp_load_pi_config, __cmd__acp_update_pi_config,
    __tauri_command_name_acp_list_pi_model_capabilities, __tauri_command_name_acp_load_pi_config,
    __tauri_command_name_acp_update_pi_config, acp_list_pi_model_capabilities, acp_load_pi_config,
    acp_update_pi_config,
};
pub use self::connect::{
    acp_describe_agent_options_core, acp_find_connection_for_conversation_core,
    acp_get_prompt_original_core, acp_get_session_snapshot_by_conversation_core,
    acp_get_session_snapshot_core, grok_launch_permission_mode,
    grok_launch_permission_mode_for_env, instance_of_conversation, resolve_connect_instance,
    resolve_connect_selection, spawn_and_bind_conversation_selection,
    spawn_with_conversation_selection, ConnectSelection, SpawnedConversationConnection,
};
#[cfg(all(unix, any(test, feature = "test-utils")))]
pub use self::connect::testing as connect_testing;
#[cfg(feature = "tauri-runtime")]
pub use self::connect::{
    __cmd__acp_answer_plan_approval, __cmd__acp_answer_question, __cmd__acp_cancel,
    __cmd__acp_connect, __cmd__acp_describe_agent_options, __cmd__acp_disconnect,
    __cmd__acp_find_connection_for_conversation, __cmd__acp_fork, __cmd__acp_get_prompt_original,
    __cmd__acp_get_session_snapshot, __cmd__acp_get_session_snapshot_by_conversation,
    __cmd__acp_goal_control, __cmd__acp_list_connections, __cmd__acp_prompt,
    __cmd__acp_respond_permission, __cmd__acp_set_composer_mode, __cmd__acp_set_config_option,
    __cmd__acp_set_mode, __cmd__acp_stop_async_task, __cmd__acp_touch_connection,
    __tauri_command_name_acp_answer_plan_approval, __tauri_command_name_acp_answer_question,
    __tauri_command_name_acp_cancel, __tauri_command_name_acp_connect,
    __tauri_command_name_acp_describe_agent_options, __tauri_command_name_acp_disconnect,
    __tauri_command_name_acp_find_connection_for_conversation, __tauri_command_name_acp_fork,
    __tauri_command_name_acp_get_prompt_original, __tauri_command_name_acp_get_session_snapshot,
    __tauri_command_name_acp_get_session_snapshot_by_conversation,
    __tauri_command_name_acp_goal_control, __tauri_command_name_acp_list_connections,
    __tauri_command_name_acp_prompt, __tauri_command_name_acp_respond_permission,
    __tauri_command_name_acp_set_composer_mode, __tauri_command_name_acp_set_config_option,
    __tauri_command_name_acp_set_mode, __tauri_command_name_acp_stop_async_task,
    __tauri_command_name_acp_touch_connection, acp_answer_plan_approval, acp_answer_question,
    acp_cancel, acp_connect, acp_describe_agent_options, acp_disconnect,
    acp_find_connection_for_conversation, acp_fork, acp_get_prompt_original,
    acp_get_session_snapshot, acp_get_session_snapshot_by_conversation, acp_goal_control,
    acp_list_connections, acp_prompt, acp_respond_permission, acp_set_composer_mode,
    acp_set_config_option, acp_set_mode, acp_stop_async_task, acp_touch_connection,
};
pub use self::env::{
    apply_model_provider_env, build_runtime_env_for_agent, build_runtime_env_from_setting,
    build_session_runtime_env, launch_env_map, launch_fingerprint, resolve_for_spawn,
    resolve_launch_for_instance,
};
pub(crate) use self::env::{rebind_credentials, resolve_history_store, usage_account_of};
pub use self::install::{
    acp_clear_binary_cache, acp_download_agent_binary_core, acp_install_uv_tool_core,
    acp_prepare_npx_agent_core, acp_uninstall_agent_core, acp_update_system_agent_core,
    apply_custom_version_to_url, package_name_from_spec, sanitize_custom_version,
    AgentInstallEvent, AgentInstallEventKind,
};
#[cfg(feature = "tauri-runtime")]
pub use self::install::{
    __cmd__acp_clear_binary_cache, __cmd__acp_download_agent_binary, __cmd__acp_install_uv_tool,
    __cmd__acp_prepare_npx_agent, __cmd__acp_uninstall_agent, __cmd__acp_update_system_agent,
    __tauri_command_name_acp_clear_binary_cache, __tauri_command_name_acp_download_agent_binary,
    __tauri_command_name_acp_install_uv_tool, __tauri_command_name_acp_prepare_npx_agent,
    __tauri_command_name_acp_uninstall_agent, __tauri_command_name_acp_update_system_agent,
    acp_download_agent_binary, acp_install_uv_tool, acp_prepare_npx_agent, acp_uninstall_agent,
    acp_update_system_agent,
};
pub use self::install_detect::{
    acp_detect_agent_local_version_core, cached_npm_global_prefix, detect_npm_global_version,
    is_cmd_available, known_system_probed_version, npx_command_name, resolve_launchable_binary_for,
    resolve_npx_command, resolve_npx_command_for, resolve_system_agent_binary,
    resolve_system_agent_binary_for, resolve_uvx_command, resolve_vendor_cli,
    system_dir_agent_version, system_probed_version, uvx_python_args, verify_agent_installed,
    QODER_CLI_CMD,
};
#[cfg(feature = "tauri-runtime")]
pub use self::install_detect::{
    __cmd__acp_detect_agent_local_version, __tauri_command_name_acp_detect_agent_local_version,
    acp_detect_agent_local_version,
};
pub(crate) use self::install_native::located_native;
pub use self::install_npm::NPM_OFFICIAL_REGISTRY;
pub use self::latest::acp_fetch_agent_latest_release_core;
#[cfg(feature = "tauri-runtime")]
pub use self::latest::{
    __cmd__acp_fetch_agent_latest_release, __tauri_command_name_acp_fetch_agent_latest_release,
    acp_fetch_agent_latest_release,
};
pub use self::preflight::{acp_env_diagnostics_core, acp_preflight_core};
#[cfg(feature = "tauri-runtime")]
pub use self::preflight::{
    __cmd__acp_env_diagnostics, __cmd__acp_preflight, __tauri_command_name_acp_env_diagnostics,
    __tauri_command_name_acp_preflight, acp_env_diagnostics, acp_preflight,
};
pub use self::settings::{
    acp_get_agent_status_core, acp_list_agents_core, acp_reorder_agents_core,
    acp_update_agent_config_and_refresh, acp_update_agent_config_core,
    acp_update_agent_env_and_refresh, acp_update_agent_env_core,
    acp_update_agent_preferences_and_refresh, acp_update_agent_preferences_core,
    acp_update_claude_model_picker_core, cascade_update_model_provider, codex_bundled_catalog_core,
    compute_session_config_fingerprint, fingerprint_config, opencode_add_plugin,
    opencode_add_plugin_core, opencode_list_plugins, opencode_list_plugins_core,
    opencode_provider_catalog_core, opencode_remove_plugin, opencode_remove_plugin_core,
    parse_provider_model, provider_codex_model_action, refresh_config_staleness, CodexModelAction,
    ProviderBindingRequest,
};
#[cfg(feature = "tauri-runtime")]
pub use self::settings::{
    __cmd__acp_get_agent_status, __cmd__acp_list_agents, __cmd__acp_reorder_agents,
    __cmd__acp_update_agent_config, __cmd__acp_update_agent_env,
    __cmd__acp_update_agent_preferences, __cmd__acp_update_claude_model_picker,
    __cmd__codex_bundled_catalog, __cmd__opencode_add_plugin, __cmd__opencode_list_plugins,
    __cmd__opencode_provider_catalog, __cmd__opencode_remove_plugin,
    __tauri_command_name_acp_get_agent_status, __tauri_command_name_acp_list_agents,
    __tauri_command_name_acp_reorder_agents, __tauri_command_name_acp_update_agent_config,
    __tauri_command_name_acp_update_agent_env, __tauri_command_name_acp_update_agent_preferences,
    __tauri_command_name_acp_update_claude_model_picker, __tauri_command_name_codex_bundled_catalog,
    __tauri_command_name_opencode_add_plugin, __tauri_command_name_opencode_list_plugins,
    __tauri_command_name_opencode_provider_catalog, __tauri_command_name_opencode_remove_plugin,
    acp_get_agent_status, acp_list_agents, acp_reorder_agents, acp_update_agent_config,
    acp_update_agent_env, acp_update_agent_preferences, acp_update_claude_model_picker,
    codex_bundled_catalog, opencode_provider_catalog,
};
pub use self::settings_auth::{
    acp_antigravity_login_cancel_core, acp_antigravity_login_finish_core,
    acp_antigravity_login_start_core, acp_antigravity_sign_out_core, acp_cursor_auth_status_core,
    acp_cursor_list_models_core, acp_qoder_auth_status_core, codex_poll_device_code,
    codex_poll_device_code_core, codex_request_device_code, codex_request_device_code_core,
    CodexDeviceCodePollResult, CodexDeviceCodeResponse,
};
#[cfg(feature = "tauri-runtime")]
pub use self::settings_auth::{
    __cmd__acp_antigravity_login_cancel, __cmd__acp_antigravity_login_finish,
    __cmd__acp_antigravity_login_start, __cmd__acp_antigravity_sign_out,
    __cmd__acp_cursor_auth_status, __cmd__acp_cursor_list_models, __cmd__acp_qoder_auth_status,
    __cmd__codex_poll_device_code, __cmd__codex_request_device_code,
    __tauri_command_name_acp_antigravity_login_cancel,
    __tauri_command_name_acp_antigravity_login_finish,
    __tauri_command_name_acp_antigravity_login_start, __tauri_command_name_acp_antigravity_sign_out,
    __tauri_command_name_acp_cursor_auth_status, __tauri_command_name_acp_cursor_list_models,
    __tauri_command_name_acp_qoder_auth_status, __tauri_command_name_codex_poll_device_code,
    __tauri_command_name_codex_request_device_code, acp_antigravity_login_cancel,
    acp_antigravity_login_finish, acp_antigravity_login_start, acp_antigravity_sign_out,
    acp_cursor_auth_status, acp_cursor_list_models, acp_qoder_auth_status,
};
pub use self::settings_trust::acp_cursor_trust_workspace_core;
#[cfg(feature = "tauri-runtime")]
pub use self::settings_trust::{
    __cmd__acp_cursor_trust_workspace, __tauri_command_name_acp_cursor_trust_workspace,
    acp_cursor_trust_workspace,
};
pub use self::skills::{
    build_skill_item, is_read_only_skill_path, list_skills_from_dir,
    locate_existing_skill_across_dirs, project_skill_dirs, read_skill_description,
    remove_skill_entry, scoped_skill_dirs, skill_content_path, skill_storage_spec,
    validate_skill_id, SkillStorageKind, SkillStorageSpec,
};

const ACP_AGENTS_UPDATED_EVENT: &str = "app://acp-agents-updated";
const NPM_PREFIX_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Serialize, Clone)]
#[serde(rename_all = "snake_case")]
struct AcpAgentsUpdatedEventPayload {
    reason: &'static str,
    agent_type: Option<AgentType>,
}

pub fn emit_acp_agents_updated(
    emitter: &EventEmitter,
    reason: &'static str,
    agent_type: Option<AgentType>,
) {
    crate::web::event_bridge::emit_event(
        emitter,
        ACP_AGENTS_UPDATED_EVENT,
        AcpAgentsUpdatedEventPayload { reason, agent_type },
    );
    if let ("env_updated" | "config_updated", Some(kind)) = (reason, agent_type) {
        crate::readiness::settings_changed(kind);
    }
}

fn home_dir_or_default() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentRuntimeConfig {
    #[serde(default, alias = "api_base_url")]
    api_base_url: Option<String>,
    #[serde(default, alias = "api_key")]
    api_key: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, deserialize_with = "deserialize_env_strings")]
    env: BTreeMap<String, String>,
}

/// Read an agent config's `env` map, skipping entries whose value is not a
/// string instead of failing the whole parse.
///
/// Both readers of this struct discard the ENTIRE local config on a parse error
/// (`build_runtime_env_from_setting` and the agent-info env projection), so one
/// odd value would silently cost the launch env its base URL and key too. The
/// value seen in the wild is `null` — written by an older
/// [`merge_json_values`], see [`patch_addition`] — but a hand-edited number or
/// bool deserves the same containment.
fn deserialize_env_strings<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .filter_map(|(key, value)| match value {
            serde_json::Value::String(value) => Some((key, value)),
            _ => None,
        })
        .collect())
}

fn trim_non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

#[cfg(test)]
mod tests;
