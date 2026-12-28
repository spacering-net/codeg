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
//! - **A session** isn't opened again: whatever `session/load` is asked for,
//!   the agent starts a new one.
//! - **A model provider of codeg's** is in files of the source's own, which the
//!   agent's process alone is pointed at (`acp::cline_source`). The model menu
//!   has what is in them and nothing else.

use std::collections::BTreeMap;

use agent_client_protocol::schema::v1::ErrorCode;

use super::selectors::model_selector;
use super::{AcpDialect, HandshakeFlag, InitInfo, Launch, Spawn};
use crate::acp::cline_source::{Files, FILES_VAR, SETTINGS_PATH_VAR};
use crate::acp::connection::agent_error_text;
use crate::acp::provider_binding::LaunchProvider;
use crate::acp::session_state::SessionState;
use crate::acp::types::SessionConfigOptionInfo;
use crate::models::agent::AgentType;

/// Cline's provider selector id — the one `CLINE_PROVIDER` freezes.
pub(crate) const CLINE_PROVIDER_CONFIG_OPTION_ID: &str = "provider";

pub struct Cline;

impl AcpDialect for Cline {
    fn launch_env(&self, launch: &Launch<'_>, env: &mut Vec<(String, String)>) -> bool {
        let Some(files) = Files::of(launch.runtime_env) else {
            return false;
        };
        env.retain(|(name, _)| name != FILES_VAR && name != SETTINGS_PATH_VAR);
        let path = files.settings_path().to_string_lossy().into_owned();
        env.push((SETTINGS_PATH_VAR.to_string(), path));
        true
    }

    /// The built-in's only: a custom agent has no model provider of codeg's.
    fn seed_session_state(&self, spawn: &Spawn<'_>, state: &mut SessionState) -> bool {
        if spawn.agent.is_custom() {
            return false;
        }
        state.launch_provider = LaunchProvider::of(spawn.runtime_env);
        state.launch_provider.is_some()
    }

    /// All are facts of the CLI, so a custom agent that launches cline has them
    /// too.
    fn handshake_flag(
        &self,
        flag: HandshakeFlag,
        _agent: AgentType,
        _init: Option<&InitInfo<'_>>,
    ) -> bool {
        matches!(
            flag,
            HandshakeFlag::NoWireMcp
                | HandshakeFlag::ReadsOwnMcpConfig
                | HandshakeFlag::OpensNoSessionAgain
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

    /// Files Cline doesn't take, a provider or a model it doesn't know: it says
    /// nothing of any and offers other models, or none.
    fn source_refusal(
        &self,
        state: &SessionState,
        opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
    ) -> Option<String> {
        let provider = state.launch_provider.as_ref()?;
        let why = match opened {
            Ok(options) => {
                let offered = model_selector(options).is_some_and(|selector| {
                    let mut models = selector.options.iter();
                    models.any(|model| model.value == provider.model)
                });
                if offered {
                    return None;
                }
                format!("it doesn't offer {}", provider.model)
            }
            Err(error) if matches!(error.code, ErrorCode::AuthRequired) => agent_error_text(error),
            Err(_) => return None,
        };
        Some(provider.not_in_effect(state.agent_type, &why))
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
    fn cline_opens_no_session_again() {
        for agent in [AgentType::Cline, AgentType::Custom("my-cline")] {
            let again = HandshakeFlag::OpensNoSessionAgain;
            assert!(dialect_for(AgentType::Cline).handshake_flag(again, agent, None));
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

    /// Codeg reads the user's own file by the variable the agent's process gets
    /// the source's in.
    #[test]
    fn only_the_process_is_pointed_at_the_source_s_files() {
        use crate::acp::dialect::LaunchChannel;
        use crate::acp::provider_binding::ResolvedBinding;
        use crate::models::model_provider::ProviderProtocol;

        let gateway = ResolvedBinding {
            id: "codeg-0123456789".to_string(),
            name: "My gateway".to_string(),
            protocol: ProviderProtocol::OpenaiChat,
            base_url: "https://gw.example/v1".to_string(),
            api_key: "sk-secret".to_string(),
            model: Some("m1".to_string()),
            models: Vec::new(),
        };
        let own = env(&[(SETTINGS_PATH_VAR, "/own/providers.json"), ("KEPT", "1")]);
        let mut on_provider = own.clone();
        let folder = std::path::Path::new("/data/agent-homes/cline@gw");
        crate::acp::cline_source::run_on_provider(&mut on_provider, &gateway, None, folder);
        assert_eq!(on_provider[SETTINGS_PATH_VAR], "/own/providers.json");

        let cwd = std::path::Path::new("/w");
        let started_with = |runtime_env: &BTreeMap<String, String>| {
            let launch = Launch {
                agent: AgentType::Cline,
                family: AgentType::Cline,
                channel: LaunchChannel::Npx,
                knob_env: runtime_env,
                runtime_env,
                cwd,
            };
            let mut env: Vec<(String, String)> = runtime_env.clone().into_iter().collect();
            let changed = Cline.launch_env(&launch, &mut env);
            (changed, env.into_iter().collect::<BTreeMap<_, _>>())
        };
        let (changed, process) = started_with(&on_provider);
        assert!(changed);
        let path = folder.join("settings").join("providers.json");
        assert_eq!(process[SETTINGS_PATH_VAR], path.to_string_lossy());
        assert_eq!(process["KEPT"], "1");
        assert!(!process.contains_key(FILES_VAR));
        assert_eq!(started_with(&own), (false, own));
    }

    #[test]
    fn a_session_without_the_provider_s_model_is_not_used() {
        use crate::acp::opencode_source::tests::options;

        fn refused(
            state: &SessionState,
            opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
        ) -> bool {
            Cline.source_refusal(state, opened).is_some()
        }
        let mut state = SessionState::new(
            "conn-cline".to_string(),
            AgentType::Cline,
            None,
            "main".to_string(),
            None,
        );
        let own = options("own-1", &["own-1"]);
        let signed_out = agent_client_protocol::Error::auth_required();
        assert!(!refused(&state, Ok(&own[..])));
        assert!(!refused(&state, Err(&signed_out)));

        let provider = LaunchProvider {
            name: "My gateway".to_string(),
            model: "m1".to_string(),
        };
        let mut env = BTreeMap::new();
        provider.tell(&mut env);
        let seed = |agent: AgentType, state: &mut SessionState| {
            let spawn = Spawn {
                agent,
                family: AgentType::Cline,
                knob_env: &env,
                runtime_env: &env,
                cwd: std::path::Path::new("/w"),
                session_id: None,
            };
            Cline.seed_session_state(&spawn, state)
        };
        assert!(!seed(AgentType::Custom("my-cline"), &mut state));
        assert!(seed(AgentType::Cline, &mut state));
        // Another model of the provider's is the user's own pick.
        assert!(!refused(&state, Ok(&options("m2", &["m1", "m2"])[..])));
        assert!(refused(&state, Ok(&own[..])));
        assert!(refused(&state, Ok(&[])));
        assert!(refused(&state, Err(&signed_out)));
        let other = agent_client_protocol::Error::internal_error();
        assert!(!refused(&state, Err(&other)));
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
