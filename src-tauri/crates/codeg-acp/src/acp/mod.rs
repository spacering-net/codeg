pub use codeg_history::acp::agent_mentions;
pub use codeg_history::acp::air_contract;
pub use codeg_core::acp::agent_family;
pub mod account_moves;
pub mod agent_process;
pub mod agent_session;
pub mod antigravity_gateway;
pub mod antigravity_login;
pub mod binary_cache;
pub use codeg_core::acp::binary_lookup;
pub use codeg_protocol::acp::browser_tools;
pub use codeg_protocol::acp::chat_authoring;
pub mod chat_bridge;
pub mod claude_model_picker;
pub use codeg_core::acp::client_capability;
pub mod client_claims;
pub mod cline_source;
pub mod collab;
pub mod codex_catalog_commit;
pub mod codex_catalog_refresh;
pub mod codex_catalog_source;
pub use codeg_history::acp::codex_context;
pub mod codex_endpoint_catalog;
pub use codeg_history::acp::codex_goal;
pub use codeg_core::acp::codex_model_catalog;
pub mod codex_runtime;
pub mod codex_source_catalog;
pub mod command_code;
pub mod computer_tools;
pub mod connect_requests;
pub mod connection;
pub mod current_connection;
pub mod cursor_acp_retry_compat;
pub mod cursor_ext;
pub mod cursor_workspace_trust;
pub use codeg_core::acp::custom_registry;
pub mod delegation;
pub mod dialect;
pub use codeg_core::acp::delegation_shape;
pub mod emit;
pub use codeg_core::acp::error;
pub mod event_stream;
pub mod ext_agent;
pub mod ext_bridge;
pub mod ext_host_tool;
pub mod ext_launch;
pub mod ext_permission;
pub mod ext_tools;
pub use codeg_core::acp::feedback;
pub mod file_system_runtime;
pub mod fork;
pub(crate) mod fork_moves;
pub use codeg_core::acp::generation_paths;
pub mod host_tools_policy;
pub mod idle_sweep;
pub use codeg_core::acp::internal_bus;
pub mod items;
pub use codeg_history::acp::js_text;
pub mod kept_questions;
pub mod latest_release;
pub mod lifecycle;
pub mod manager;
pub mod minimax_code;
pub(crate) mod mirror;
pub use codeg_core::acp::model_capacity;
pub mod native_cli;
pub mod npm_package;
pub mod one_shot;
pub mod opencode_catalog;
pub mod opencode_config;
pub mod opencode_credentials;
pub mod opencode_plugins;
pub mod opencode_skills;
pub mod opencode_source;
pub mod own_task;
pub mod pa_bridge;
pub use codeg_core::acp::pending_permission;
pub use codeg_core::acp::plan_approval;
pub mod preflight;
pub mod prompt_admission;
pub mod prompt_hydration;
pub mod prompt_receipt;
pub mod provider_binding;
pub use codeg_core::acp::provider_models;
pub mod question;
pub mod qoder;
pub use codeg_core::acp::registry;
pub use codeg_core::acp::reply_step;
pub mod reply_turn;
pub mod remote_registry;
pub use codeg_core::acp::reported_usage;
pub mod result_tool;
pub mod rewind;
pub mod scratch_dir;
pub mod selection;
pub mod send_requests;
pub use codeg_history::acp::service_error;
pub mod session_info;
pub mod session_title;
pub mod session_state;
pub mod standby_pool;
pub mod stderr_tail;
pub mod terminal_runtime;
pub use codeg_core::acp::trae;
pub mod turn_end_hold;
pub use codeg_core::acp::types;
pub mod work_task_tools;
pub mod zcode;

pub use idle_sweep::{idle_sweep_task, idle_timeout_from_env, SWEEP_INTERVAL_SECS};
pub use internal_bus::{EventBusMetrics, EventBusMetricsSnapshot, InternalEventBus};
pub use lifecycle::lifecycle_subscriber_task;
pub use session_state::{LiveSessionSnapshot, SessionState};
// Re-export the inner types of LiveSessionSnapshot for downstream consumers; not all are
// directly named in Rust today (they ride along through the snapshot struct), so silence
// dead-import warnings rather than dropping them.
#[allow(unused_imports)]
pub use session_state::{
    LiveContentBlock, LiveMessage, PendingPermissionState, ToolCallOutput, ToolCallState,
    ToolCallStatus, ToolKind, UsageInfo,
};
pub use types::{
    user_blocks_from_prompt, AcpEvent, ConversationConnectionInfo, EventEnvelope, UserMessageBlock,
};

/// The session ids `session_id` carries forward — i.e. earlier sessions of the
/// SAME conversation, whose turns remain readable through `session_id`.
///
/// Feed this to [`crate::db::service::conversation_service::bind_external_id`]
/// so it can tell "this conversation continues under a new agent session" from
/// "an unrelated session landed on this row". The first is routine: when a
/// custom agent has forgotten a session, codeg opens a fresh one and links the
/// transcripts, and both the reader and the generic parser then treat the chain
/// as one conversation. Splitting there would clone the conversation in the
/// sidebar on every restart. The second is codeg#500, where the split is the
/// whole point.
///
/// Custom agents and ZCode use Codeg transcripts and can carry continuation
/// ancestors forward. For agents with native history stores these are the
/// sessions that a rewind on `connection_id` put another in the place of.
pub fn continued_session_ids(
    connection_id: &str,
    agent_type: crate::models::AgentType,
    session_id: &str,
) -> Vec<String> {
    if !agent_type.uses_acp_transcript() {
        return connection::hosted::rewound_sessions(connection_id);
    }
    crate::acp_transcript::continuation_ancestors(registry::registry_id_for(agent_type), session_id)
}
