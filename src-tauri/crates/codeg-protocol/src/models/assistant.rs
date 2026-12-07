//! What a delegation child keeps of the assistant it ran as. The rest of the
//! assistant models are the app's `models::assistant`.

use serde::{Deserialize, Serialize};

use crate::acp::delegation::types::AgentDelegationDefaults;

/// What a delegation child keeps of the assistant it ran as
/// (`conversation.assistant_snapshot`), frozen when the delegation started.
/// The agent is not in it: that is the child row's own `agent_type`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantRunSnapshot {
    pub name: String,
    #[serde(default)]
    pub agent_options: AgentDelegationDefaults,
    #[serde(default)]
    pub instructions: String,
    /// The owner's assistant's face then (absent on a child from before
    /// them).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<super::personal_agent_bots::BotAvatar>,
}

impl AssistantRunSnapshot {
    /// Just the name out of a stored snapshot, for summaries: they are built
    /// per row on every list, and need nothing else from it.
    pub fn name_from_json(raw: &str) -> Option<String> {
        #[derive(Deserialize)]
        struct NameOnly {
            name: String,
        }
        serde_json::from_str::<NameOnly>(raw)
            .ok()
            .map(|s| s.name)
            .filter(|name| !name.is_empty())
    }
}
