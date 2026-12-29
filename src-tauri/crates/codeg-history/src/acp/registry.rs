//! The ACP registry id of an agent type — the name codeg's own transcript
//! directory for it is keyed by, so the history reader needs it as well as the
//! registry (`codeg_lib`'s `acp::registry`, which re-exports it at its old
//! path).

use codeg_protocol::models::agent::AgentType;

pub fn registry_id_for(agent_type: AgentType) -> &'static str {
    match agent_type {
        AgentType::ClaudeCode => "claude-acp",
        AgentType::Codex => "codex-acp",
        AgentType::Gemini => "gemini",
        AgentType::OpenClaw => "openclaw-acp",
        AgentType::OpenCode => "opencode",
        AgentType::Cline => "cline",
        AgentType::Hermes => "hermes",
        AgentType::CodeBuddy => "codebuddy-code",
        AgentType::KimiCode => "kimi-code",
        AgentType::Pi => "pi-acp",
        AgentType::Grok => "grok-build",
        AgentType::Cursor => "cursor",
        AgentType::DeepSeek => "deepseek-acp",
        AgentType::Qoder => "qoder-cli",
        AgentType::Antigravity => "antigravity-acp",
        AgentType::Kiro => "kiro-cli",
        // Keep the pre-integration custom:zcode-acp registry and history distinct.
        AgentType::ZCode => "codeg-zcode-acp",
        // TRAE CLI is not in the ACP registry, so before it was built in it ran
        // only as a hand-registered custom agent under an id the user picked
        // (`trae-cli`, `traecli`, …). Prefixed so none of those can collide
        // with the built-in: a custom definition under a built-in registry id
        // stops launching (`custom_registry::validate`), and the id also names
        // the ACP transcript directory both would write to.
        AgentType::Trae => "codeg-trae-cli",
        // Not in the ACP registry either, so the same reasoning as TRAE CLI:
        // a hand-registered custom Command Code most likely sits under the
        // package or bin name (`command-code`, `commandcode`, `cmd`, …).
        AgentType::CommandCode => "codeg-command-code",
        // Preserve pre-existing hand-registered mcode / minimax-code agents.
        AgentType::MiniMaxCode => "codeg-minimax-code",
        // The ACP registry lists it as `github-copilot-cli`, which is how it
        // could be added as a custom agent before it was built in; that agent
        // keeps its id and its history.
        AgentType::Copilot => "codeg-copilot",
        // A custom agent's registry id IS its identity.
        AgentType::Custom(id) => id,
    }
}
