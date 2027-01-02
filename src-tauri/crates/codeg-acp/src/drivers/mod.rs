//! Native drivers for Claude, Codex, Pi, OpenCode and ZCode, and what the app
//! wires around them at startup:
//!
//! - [`register_builtin`]: the driver factories.
//! - [`runtime`]: which copy of each CLI a launch runs.
//! - [`startup`]: everything both entry points install, in one order.
//! - [`error_output`]: what each connection's CLI writes to stderr.
//! - [`safety_checks`]: whether Codeg answers what a CLI asks in the mode that
//!   lets everything through.
//! - [`unknown`]: what a CLI says that Codeg doesn't know.

use std::sync::Arc;
use std::time::Duration;

use crate::driver::registry::register;
use crate::models::agent::AgentType;

pub mod claude;
pub mod codex;
pub(crate) mod error_output;
pub mod opencode;
pub mod pi;
pub mod runtime;
pub(crate) mod safety_checks;
pub mod startup;
pub(crate) mod unknown;
pub mod zcode;

use codex::pool::{CodexPool, PoolConfig};

/// The name Codeg's own MCP server runs under (`acp::connection` injects it
/// with this name, and every tool-name check keys on it).
pub const CODEG_MCP_SERVER: &str = "codeg-mcp";

/// How long a call of codeg-mcp may take, told to each agent that takes a limit
/// for one server: some of its tools wait for a person. The user's servers keep
/// theirs.
pub const CODEG_MCP_CALL_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

/// codeg-mcp's tools a session may call without an approval card, which each
/// CLI is told in its own way instead of Codeg answering the request itself
/// (§3.3, R3): the question tool (its card is the user's consent), the tools
/// that only read Codeg's own records, and those that reach agents
/// already started. All but the first mirror
/// `acp::connection::permissions::CODEG_UNASKED_TOOLS`, which says why.
pub const CODEG_MCP_AUTO_ALLOWED: &[&str] = &[
    "ask_user_question",
    "list_agents",
    "tell_agent",
    "stop_agent",
    "get_session_info",
    "project_list",
    "item_list",
    "item_read",
    "timeline_read",
    "bot_list",
    "overview",
    "board_status",
    "session_list",
    "automation_status",
    "usage_summary",
    "activity_summary",
    "history_search",
    "routine_list",
    "plan_read",
];

/// Whether a server's error text says it can't go on with what another account
/// or endpoint wrote: thinking it didn't sign, reasoning or a summary encrypted
/// for someone else.
pub(crate) fn refuses_history(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let has = |words: &str| text.contains(words);
    has("encrypted_content")
        || has("encrypted content")
        || (has("signature") && (has("thinking") || has("reasoning")))
}

/// Register the native drivers: from here on ConnectionShell hosts their
/// kinds. Answers the pool the Codex driver takes its app-servers from,
/// for the trust store, the sign-in and the sign-in probe to share.
pub fn register_builtin() -> CodexPool {
    let pool = CodexPool::new(PoolConfig::default());
    register(AgentType::ClaudeCode, claude::factory());
    register(
        AgentType::Codex,
        Arc::new(codex::CodexFactory::new(pool.clone())),
    );
    register(AgentType::Pi, pi::factory());
    register(AgentType::OpenCode, opencode::factory());
    register(AgentType::ZCode, zcode::factory());
    pool
}
