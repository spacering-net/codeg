//! Which agents can use a model provider, in which wire formats, and what a
//! binding resolves to at launch.
//!
//! A provider holds a base URL per format it serves; an agent binds it in one
//! of the formats it talks (`agent_setting.model_provider_protocol`) and keeps
//! its own model settings for it (`agent_setting.model_provider_model`, in the
//! agent's own format: Claude Code's slot JSON, Codex's model config, else a
//! model id). The frontend mirrors this table in `src/lib/provider-binding.ts`.

use crate::db::entities::{agent_setting, model_provider};
use crate::db::service::model_provider_service;
use crate::models::agent::AgentType;
use crate::models::model_provider::{endpoint_url, ProviderProtocol};

/// The formats `agent` can talk to a provider in, most preferred first. Empty
/// for an agent that takes no codeg model provider — one that only talks to
/// its own service, or keeps its providers in its own configuration.
pub fn binding_protocols(agent: AgentType) -> &'static [ProviderProtocol] {
    use ProviderProtocol::*;
    match agent {
        AgentType::ClaudeCode => &[AnthropicMessages],
        // codeg's `[model_providers.codeg]` is always `wire_api = "responses"`.
        AgentType::Codex => &[OpenaiResponses],
        AgentType::Gemini => &[Gemini],
        // `agy acp` sends every model call to `AGY_LLM_GATEWAY_URL` once that
        // is set (key as a Bearer token) — see
        // `acp::connection::antigravity_gateway_bound` — in the format
        // `AGY_LLM_GATEWAY_WIRE_PROTOCOL` names. Chat Completions first: its
        // Gemini format carries a Vertex-style `labels` object that most
        // Gemini-compatible gateways reject (`acp::antigravity_gateway`).
        AgentType::Antigravity => &[OpenaiChat, Gemini],
        // deepseek-acp's official route speaks DeepSeek's Anthropic-compatible
        // Messages API at `DEEPSEEK_BASE_URL`.
        AgentType::DeepSeek => &[AnthropicMessages],
        _ => &[],
    }
}

pub fn accepts_provider(agent: AgentType) -> bool {
    !binding_protocols(agent).is_empty()
}

/// The protocol a stored binding names, if it is one the agent talks.
pub fn stored_protocol(
    agent: AgentType,
    setting: &agent_setting::Model,
) -> Option<ProviderProtocol> {
    setting
        .model_provider_protocol
        .as_deref()
        .and_then(ProviderProtocol::parse)
        .filter(|p| binding_protocols(agent).contains(p))
}

/// The protocol `agent` would bind `provider` in when none is named: the
/// first it talks that the provider serves.
pub fn default_protocol(
    agent: AgentType,
    provider: &model_provider::Model,
) -> Option<ProviderProtocol> {
    binding_protocols(agent)
        .iter()
        .copied()
        .find(|p| endpoint_url(provider, *p).is_some())
}

/// A binding with everything a launch or a config write needs.
#[derive(Debug, Clone)]
pub struct ResolvedBinding {
    pub protocol: ProviderProtocol,
    /// The provider's URL for `protocol`.
    pub base_url: String,
    pub api_key: String,
    /// The agent's own model value for this provider.
    pub model: Option<String>,
}

impl ResolvedBinding {
    pub fn of(
        agent: AgentType,
        setting: &agent_setting::Model,
        provider: &model_provider::Model,
    ) -> Option<Self> {
        // The stored format while the provider still serves it, else the
        // agent's first one it does — as the panel shows it
        // (`provider-binding.ts` `effectiveProtocol`). A provider that lost
        // the stored endpoint (an import, say) would otherwise resolve to no
        // binding, leaving the launch on the old URL and key in the env.
        let protocol = stored_protocol(agent, setting)
            .filter(|p| endpoint_url(provider, *p).is_some())
            .or_else(|| default_protocol(agent, provider))?;
        let base_url = endpoint_url(provider, protocol)?;
        Some(Self {
            protocol,
            base_url,
            api_key: provider.api_key.clone(),
            model: setting
                .model_provider_model
                .clone()
                .filter(|m| !m.trim().is_empty()),
        })
    }
}

/// The binding `setting` holds for `agent`, resolved against its provider.
/// `None` when nothing is bound, the agent takes no provider, the provider is
/// gone, or it no longer serves a format the agent talks.
pub async fn resolve(
    conn: &sea_orm::DatabaseConnection,
    agent: AgentType,
    setting: Option<&agent_setting::Model>,
) -> Option<ResolvedBinding> {
    if !accepts_provider(agent) {
        return None;
    }
    let setting = setting?;
    let id = setting.model_provider_id?;
    let provider = model_provider_service::get_by_id(conn, id).await.ok()??;
    ResolvedBinding::of(agent, setting, &provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_agents_that_talk_a_provider_format_take_one() {
        for agent in crate::models::agent::BUILTIN_AGENT_TYPES {
            let expected = matches!(
                agent,
                AgentType::ClaudeCode
                    | AgentType::Codex
                    | AgentType::Gemini
                    | AgentType::Antigravity
                    | AgentType::DeepSeek
            );
            assert_eq!(accepts_provider(*agent), expected, "{agent:?}");
        }
        // These keep their own provider configuration.
        assert!(!accepts_provider(AgentType::OpenCode));
        assert!(!accepts_provider(AgentType::MiniMaxCode));
    }

    fn provider(endpoints: &str) -> model_provider::Model {
        model_provider::Model {
            id: 7,
            name: "GW".into(),
            api_url: String::new(),
            api_key: "sk".into(),
            agent_types_json: "[]".into(),
            agent_type: String::new(),
            model: None,
            endpoints_json: endpoints.into(),
            models_json: None,
            preset_id: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn setting(protocol: Option<&str>, model: Option<&str>) -> agent_setting::Model {
        agent_setting::Model {
            id: 1,
            agent_type: "\"claude_code\"".into(),
            registry_id: "claude-code".into(),
            enabled: true,
            sort_order: 0,
            installed_version: None,
            env_json: None,
            model_provider_id: Some(7),
            model_provider_protocol: protocol.map(str::to_string),
            model_provider_model: model.map(str::to_string),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            use_as_backup: true,
            backup_order: 0,
        }
    }

    #[test]
    fn a_binding_resolves_to_the_providers_url_for_its_format() {
        let gw = provider(
            r#"[{"protocol":"openai_chat","baseUrl":"https://gw/v1"},{"protocol":"anthropic_messages","baseUrl":"https://gw/anthropic"}]"#,
        );
        let bound = ResolvedBinding::of(
            AgentType::ClaudeCode,
            &setting(Some("anthropic_messages"), Some(r#"{"main":"m"}"#)),
            &gw,
        )
        .unwrap();
        assert_eq!(bound.protocol, ProviderProtocol::AnthropicMessages);
        assert_eq!(bound.base_url, "https://gw/anthropic");
        assert_eq!(bound.api_key, "sk");
        assert_eq!(bound.model.as_deref(), Some(r#"{"main":"m"}"#));

        // A missing or foreign protocol falls back to the first one both share.
        for stored in [None, Some("openai_chat"), Some("bogus")] {
            let bound =
                ResolvedBinding::of(AgentType::ClaudeCode, &setting(stored, None), &gw).unwrap();
            assert_eq!(bound.base_url, "https://gw/anthropic", "{stored:?}");
        }

        // A stored format the provider no longer serves gives way to one it
        // does, for an agent that talks both.
        let openai_only = provider(r#"[{"protocol":"openai_chat","baseUrl":"https://gw/v1"}]"#);
        let bound = ResolvedBinding::of(
            AgentType::Antigravity,
            &setting(Some("gemini"), None),
            &openai_only,
        )
        .unwrap();
        assert_eq!(bound.protocol, ProviderProtocol::OpenaiChat);
        assert_eq!(bound.base_url, "https://gw/v1");

        // A provider that serves no format the agent talks resolves to nothing.
        let chat_only = provider(r#"[{"protocol":"openai_chat","baseUrl":"https://gw/v1"}]"#);
        assert!(
            ResolvedBinding::of(AgentType::ClaudeCode, &setting(None, None), &chat_only).is_none()
        );
        assert!(ResolvedBinding::of(AgentType::Codex, &setting(None, None), &chat_only).is_none());
    }
}
