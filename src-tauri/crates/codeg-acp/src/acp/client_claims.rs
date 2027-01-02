//! What codeg tells an ACP agent, on `initialize`, that it can do: the optional
//! client capabilities a custom agent's settings can turn on or off
//! ([`ClientCapability`]).
//!
//! The user's own answer goes first (`CustomAgentDef::client_capabilities`),
//! then what codeg knows of the CLI: a built-in's dialect, or the lists here
//! for a CLI of the ACP registry that needs nothing else from codeg.

use crate::acp::agent_family::custom_agent_runs;
use crate::acp::client_capability::ClientCapability;
use crate::acp::dialect::{dialect_for, ClientCapabilityExtras};
use crate::models::agent::AgentType;

/// Commands of the ACP registry's CLIs that cannot put every question to the
/// user unless the client claims forms, and whose forms the card's generic
/// reading answers. One that asks some other way (Auggie, through permission
/// buttons) is left out.
const FORM_QUESTION_COMMANDS: &[&str] = &[
    // Registers its follow-up question callback only with the claim (0.9.16).
    "autohand",
    // Tells the user that "This ACP client does not support form elicitation"
    // and drops the question (0.6.9). The package's name, and its program's.
    "dirac-cli",
    "dirac",
    // Without it, one single-choice question goes out as permission buttons;
    // more than one, or a multiple choice, fails (1.21.1).
    "glm-acp-agent",
    // Drops a question for typed text; a choice goes out as permission
    // buttons (1.71.0).
    "kimchi",
    // Mistral Vibe offers its question tool only with it (3.2.8).
    "vibe-acp",
];

/// The same for `session.compaction`: without the claim, Kimchi says nothing of
/// a compaction (1.71.0).
const COMPACTION_COMMANDS: &[&str] = &["kimchi"];

/// What codeg claims to `agent_type` when the user has not said.
pub fn claimed_by_default(agent_type: AgentType, capability: ClientCapability) -> bool {
    let mut extras = ClientCapabilityExtras::default();
    dialect_for(agent_type).client_capabilities(&mut extras);
    let runs_one_of = |commands: &[&str]| {
        commands
            .iter()
            .any(|command| custom_agent_runs(agent_type, command))
    };
    match capability {
        ClientCapability::FormQuestions => {
            extras.elicitation_form || runs_one_of(FORM_QUESTION_COMMANDS)
        }
        ClientCapability::Compaction => {
            extras.session_compaction || runs_one_of(COMPACTION_COMMANDS)
        }
        // Cline sends booleans unasked; for the rest, an on/off select says
        // the same.
        ClientCapability::BooleanOptions => false,
        // Safe with any agent: one that doesn't know them ignores them.
        ClientCapability::Notices
        | ClientCapability::TokenUsage
        | ClientCapability::PromptSuggestions => true,
    }
}

/// Whether codeg claims `capability` to `agent_type`. Notices and the like go
/// out on every connection that can use them (`connection::initialize_params`).
pub fn claimed(agent_type: AgentType, capability: ClientCapability) -> bool {
    let declared = match agent_type {
        AgentType::Custom(id) => {
            crate::acp::custom_registry::declared_client_capability(id, capability)
        }
        _ => None,
    };
    declared.unwrap_or_else(|| claimed_by_default(agent_type, capability))
}
