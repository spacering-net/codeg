//! Latest upstream release lookups.

use super::*;

/// The newest upstream release of an agent that is newer than codeg's pin and
/// that Custom install can fetch, for Version Status' "Upgrade to unreviewed
/// latest". The settings page asks once each time the user opens the agent.
#[codeg_macros::boxed_async]
pub async fn acp_fetch_agent_latest_release_core(
    agent_type: AgentType,
) -> Result<Option<latest_release::AgentLatestRelease>, AcpError> {
    latest_release::resolve(agent_type)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_fetch_agent_latest_release(
    agent_type: AgentType,
) -> Result<Option<latest_release::AgentLatestRelease>, AcpError> {
    acp_fetch_agent_latest_release_core(agent_type).await
}
