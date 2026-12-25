//! ACP dialect for Cline (`cline`'s ACP agent).
//!
//! - **MCP**: Cline's ACP agent (`apps/cli/src/acp/acpAgent.ts`) keeps the
//!   `mcpServers` of `session/new` and `session/load` in its session state and
//!   never reads them back; the SDK connects only the servers in its own
//!   `cline_mcp_settings.json` (which codeg's MCP page manages) and its
//!   plugins. So nothing travels over the wire — the codeg-mcp companion
//!   included — and the user's servers reach it through that file (see
//!   `acp::connection::agent_delivers_wire_mcp` / `agent_reads_own_mcp_config`).
//! - **Provider selector**: `CLINE_PROVIDER` in the launch env freezes the
//!   `provider` selector, and the built-in Cline's saved provider is never
//!   replayed, because its settings panel owns it.

use std::collections::BTreeMap;

use super::{AcpDialect, HandshakeFlag, InitInfo};
use crate::models::agent::AgentType;

/// Cline's provider selector id — the one `CLINE_PROVIDER` freezes.
pub(crate) const CLINE_PROVIDER_CONFIG_OPTION_ID: &str = "provider";

pub struct Cline;

impl AcpDialect for Cline {
    /// Both are facts of the CLI, so a custom agent that launches cline has
    /// them too.
    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        matches!(
            flag,
            HandshakeFlag::NoWireMcp | HandshakeFlag::ReadsOwnMcpConfig
        )
    }

    /// cline's `provider` selector is hard-refused whenever `CLINE_PROVIDER` is
    /// exported, which codeg does for every bring-your-own provider. The check
    /// is on the variable codeg actually ships, not on the configured provider
    /// id, because the pin is what the agent tests.
    ///
    /// Emptiness is judged the way the agent judges it. cline's guard is a bare
    /// `if (process.env.CLINE_PROVIDER)`, so only the empty string is falsy —
    /// whitespace is a pin, and `buildConfig`'s `??` would go on to use it
    /// verbatim as the provider id. Trimming first would leave the selector on
    /// screen for a session that refuses every choice in it.
    fn env_pinned_options(&self, runtime_env: &BTreeMap<String, String>) -> Option<Vec<String>> {
        let pinned = runtime_env
            .get("CLINE_PROVIDER")
            .is_some_and(|value| !value.is_empty());
        Some(if pinned {
            vec![CLINE_PROVIDER_CONFIG_OPTION_ID.to_string()]
        } else {
            Vec::new()
        })
    }

    /// The BUILT-IN Cline's only: it exists because that agent's settings panel
    /// owns the provider (it writes providers.json and decides the launch env).
    /// A custom agent running cline has no such panel, so its saved pick is
    /// replayed unless its own launch env pinned the provider.
    fn never_replays_option(&self, agent: AgentType, config_id: &str) -> bool {
        !agent.is_custom() && config_id == CLINE_PROVIDER_CONFIG_OPTION_ID
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::dialect_for;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn cline_takes_no_mcp_over_the_wire_and_reads_its_own_file() {
        let cline = dialect_for(AgentType::Cline);
        for agent in [AgentType::Cline, AgentType::Custom("my-cline")] {
            assert!(cline.handshake_flag(HandshakeFlag::NoWireMcp, agent, None));
            assert!(cline.handshake_flag(HandshakeFlag::ReadsOwnMcpConfig, agent, None));
        }
        for flag in [
            HandshakeFlag::BridgesInteractionQuestions,
            HandshakeFlag::SkipCancelsTurn,
            HandshakeFlag::KeepsTaskStore,
            HandshakeFlag::EagerCodegMcp,
            HandshakeFlag::NoGoalControls,
        ] {
            assert!(!cline.handshake_flag(flag, AgentType::Cline, None), "{flag:?}");
        }
    }

    #[test]
    fn the_provider_is_pinned_by_a_non_empty_cline_provider() {
        let cline = dialect_for(AgentType::Cline);
        assert_eq!(
            cline.env_pinned_options(&env(&[("CLINE_PROVIDER", "openai-compatible")])),
            Some(vec![CLINE_PROVIDER_CONFIG_OPTION_ID.to_string()])
        );
        // Whitespace is truthy in JS: still a pin.
        assert_eq!(
            cline.env_pinned_options(&env(&[("CLINE_PROVIDER", "  ")])),
            Some(vec![CLINE_PROVIDER_CONFIG_OPTION_ID.to_string()])
        );
        // The empty string and an unset variable pin nothing, and the answer
        // is still Cline's own (an empty list, not "no opinion").
        assert_eq!(
            cline.env_pinned_options(&env(&[("CLINE_PROVIDER", "")])),
            Some(Vec::new())
        );
        assert_eq!(
            cline.env_pinned_options(&env(&[("CLINE_MODEL", "gpt-4o")])),
            Some(Vec::new())
        );
    }

    #[test]
    fn only_the_built_in_never_replays_its_provider() {
        let cline = dialect_for(AgentType::Cline);
        assert!(cline.never_replays_option(AgentType::Cline, CLINE_PROVIDER_CONFIG_OPTION_ID));
        assert!(!cline.never_replays_option(AgentType::Cline, "model"));
        assert!(!cline.never_replays_option(
            AgentType::Custom("my-cline"),
            CLINE_PROVIDER_CONFIG_OPTION_ID
        ));
    }
}
