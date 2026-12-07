//! The agent list (plan §6.2 `agents:read`, deltas D14).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::agents::{AgentList, ListAgentsParams};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `agents/list`. The installed agents and their models from read-only queries; never `acp_list_agents_core`, which writes (plan deltas D14).
pub async fn list(cx: &MethodContext<'_>, params: ListAgentsParams) -> ExtResult<AgentList> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_agents_list_is_read_only() {
        // agents/list writes no agent_setting row and no installed_version (deltas D14).
    }
}
