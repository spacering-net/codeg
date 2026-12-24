//! What the `get_session_info` tool's companion side needs of the session
//! lookup; the lookup itself is the app's `acp::session_info`.

/// Hard cap on how many recent turns a single `get_session_info` call may
/// request. The companion clamps the agent-supplied `max_messages` to this, and
/// the resolver treats it as the authoritative ceiling so a pathological value
/// can't blow up the UDS frame or the LLM context.
pub const MAX_SESSION_MESSAGES: u32 = 200;

use serde::{Deserialize, Serialize};

/// History is bounded independently from the compact session preview.
pub const MAX_HISTORY_CHARS: u32 = 16_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionHistoryOptions {
    pub limit: u32,
    /// Exclusive original transcript turn ID, never a numeric offset.
    pub before: Option<String>,
    pub query: Option<String>,
    pub include_tools: bool,
    pub max_chars: u32,
}

impl Default for SessionHistoryOptions {
    fn default() -> Self {
        Self {
            limit: 20,
            before: None,
            query: None,
            include_tools: false,
            max_chars: MAX_HISTORY_CHARS,
        }
    }
}
