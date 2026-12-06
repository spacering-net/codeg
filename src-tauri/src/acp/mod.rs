pub use codeg_history::acp::agent_mentions;
pub use codeg_history::acp::air_contract;
pub mod agent_process;
pub mod agent_session;
pub(crate) mod antigravity_gateway;
pub mod antigravity_login;
pub mod background_watch;
pub mod binary_cache;
pub mod binary_lookup;
pub use codeg_protocol::acp::browser_tools;
pub use codeg_protocol::acp::chat_authoring;
pub mod chat_bridge;
pub mod claude_model_picker;
pub mod codex_catalog_commit;
pub mod codex_catalog_refresh;
pub mod codex_catalog_source;
pub use codeg_history::acp::codex_context;
pub mod codex_endpoint_catalog;
pub use codeg_history::acp::codex_goal;
pub mod codex_model_catalog;
pub mod codex_runtime;
pub mod command_code;
pub mod computer_tools;
pub mod connection;
pub mod cursor_acp_retry_compat;
pub mod cursor_ext;
pub mod custom_registry;
pub mod delegation;
pub mod delegation_shape;
pub mod emit;
pub mod error;
pub mod event_stream;
pub mod feedback;
pub mod file_system_runtime;
pub mod fork;
pub mod generation_paths;
pub mod host_tools_policy;
pub mod idle_sweep;
pub mod internal_bus;
pub use codeg_history::acp::js_text;
pub mod latest_release;
pub mod lifecycle;
pub mod manager;
pub mod minimax_code;
pub(crate) mod npm_package;
pub mod one_shot;
pub mod opencode_catalog;
pub(crate) mod opencode_config;
pub(crate) mod opencode_credentials;
pub mod opencode_launch;
pub mod opencode_plugins;
pub(crate) mod opencode_skills;
pub mod own_task;
pub mod pa_bridge;
pub mod pending_permission;
pub mod plan_approval;
pub mod preflight;
pub mod prompt_hydration;
pub mod prompt_receipt;
pub(crate) mod provider_binding;
pub mod provider_models;
pub mod question;
pub(crate) mod qoder;
pub mod registry;
pub mod reply_step;
pub mod reply_turn;
pub mod remote_registry;
pub(crate) mod reported_usage;
pub mod result_tool;
pub mod rewind;
pub mod scratch_dir;
pub mod selection;
pub use codeg_history::acp::service_error;
pub mod session_info;
pub mod session_title;
pub mod session_state;
pub mod stderr_tail;
pub mod terminal_runtime;
pub mod trae;
pub(crate) mod turn_end_hold;
pub mod types;
pub mod work_task_tools;
pub mod zcode;
pub(crate) mod zcode_turn;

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
/// Empty for agents with native history stores. Custom agents and ZCode
/// use Codeg transcripts and can carry continuation ancestors forward.
pub fn continued_session_ids(agent_type: crate::models::AgentType, session_id: &str) -> Vec<String> {
    if !agent_type.uses_acp_transcript() {
        return Vec::new();
    }
    crate::acp_transcript::continuation_ancestors(registry::registry_id_for(agent_type), session_id)
}
