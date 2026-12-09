//! `agents/list` (`agents:read`): the agents Codeg can run.
//!
//! The gateway (stream M3) builds the list from read-only queries of the
//! agent registry and settings (plan deltas D14: not through
//! `acp_list_agents_core`, which writes), and merges extension agents from
//! the extension agent catalog. Nothing about an agent's configuration
//! (environment, credentials, config files) is exposed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::InstanceId;

/// Params of `agents/list`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListAgentsParams {
    /// Also list agents the user disabled (default: no).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub include_disabled: bool,
}

/// Result of `agents/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentList {
    /// The agents, in the order the user arranged them.
    pub agents: Vec<AgentSummary>,
}

/// An agent Codeg can run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentSummary {
    /// The agent's id, as `conversations/create` takes it: `claude_code`,
    /// `codex`, … or `custom:<id>`.
    pub agent: String,
    /// Its display name.
    pub name: String,
    /// Whether it is installed and can be started now.
    pub available: bool,
    /// Whether the user has it enabled.
    pub enabled: bool,
    /// The installed version, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// For an agent an extension provides, that extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<InstanceId>,
    /// The models Codeg knows the agent offers (from its sessions so far);
    /// empty when it has not seen any yet.
    pub models: Vec<AgentModel>,
}

/// A model an agent offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentModel {
    /// The model's id, as `conversations/create` takes it.
    pub id: String,
    /// Its display name.
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agents_summary_wire_form() {
        let agent = AgentSummary {
            agent: "custom:ext~acme.tools~helper".to_owned(),
            name: "Helper".to_owned(),
            available: true,
            enabled: true,
            version: None,
            extension: Some("acme.tools".parse().expect("valid instance")),
            models: vec![AgentModel {
                id: "fast".to_owned(),
                name: "Fast".to_owned(),
            }],
        };
        let wire = serde_json::to_value(&agent).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "agent": "custom:ext~acme.tools~helper",
                "name": "Helper",
                "available": true,
                "enabled": true,
                "extension": "acme.tools",
                "models": [{ "id": "fast", "name": "Fast" }]
            })
        );
        let back: AgentSummary = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, agent);
    }
}
