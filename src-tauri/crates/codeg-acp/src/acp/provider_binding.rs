//! Which agents can use a model provider, in which wire formats, and what a
//! source that runs on one resolves to at launch.
//!
//! A provider holds a base URL per format it serves; a source of it talks one
//! of the formats its agent does (`agent_instance.model_provider_protocol`)
//! and keeps the agent's model settings for it (`model_provider_model`, in
//! the agent's own format: Claude Code's slot JSON, Codex's model config, else
//! a model id). The frontend mirrors this table in `src/lib/provider-binding.ts`.

use sha2::{Digest, Sha256};

use crate::db::entities::model_provider;
use crate::db::service::model_provider_service;
use crate::models::agent::AgentType;
use crate::models::model_provider::{
    endpoint_url, parse_models, ProviderModelEntry, ProviderProtocol,
};

/// What an agent is given as the key of a provider that has none. With an
/// address and no key, a CLI falls back to the login or key it has stored,
/// and sends that to the address.
pub const PLACEHOLDER_KEY: &str = "no-key";

/// The formats `agent` can talk to a provider in, most preferred first. Empty
/// for an agent that takes no codeg model provider — one that only talks to
/// its own service, or keeps its providers in its own configuration.
pub fn binding_protocols(agent: AgentType) -> &'static [ProviderProtocol] {
    use ProviderProtocol::*;
    match agent {
        AgentType::ClaudeCode => &[AnthropicMessages],
        // Codex talks to every provider but its own with `wire_api = "responses"`.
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
        // Both have a client for each. Chat Completions last: it is the one
        // that carries the least of a model's thinking.
        AgentType::OpenCode | AgentType::Pi => {
            &[OpenaiResponses, AnthropicMessages, Gemini, OpenaiChat]
        }
        _ => &[],
    }
}

pub fn accepts_provider(agent: AgentType) -> bool {
    !binding_protocols(agent).is_empty()
}

/// The protocol `agent` would talk to `provider` in when none is named: the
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

/// How [`provider_id`]'s ids start.
pub const PROVIDER_ID_START: &str = "codeg-";

/// The id a CLI knows a provider of codeg's by (Codex, OpenCode, Pi): only
/// `[A-Za-z0-9_-]`, the same at every start and on every computer, and
/// another one when the address changes. A CLI ties a conversation to the id,
/// so a conversation never carries one service's encrypted thinking to the
/// next under the same name.
pub fn provider_id(uid: &str, base_url: &str) -> String {
    let digest = Sha256::digest(format!("{uid}|{}", base_url.trim()).as_bytes());
    let hex: String = digest[..5].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{PROVIDER_ID_START}{hex}")
}

/// What a source of a provider runs on.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedBinding {
    /// [`provider_id`].
    pub id: String,
    /// The provider's name.
    pub name: String,
    pub protocol: ProviderProtocol,
    /// The provider's URL for `protocol`.
    pub base_url: String,
    /// [`PLACEHOLDER_KEY`] for a provider without one, never empty.
    pub api_key: String,
    /// The agent's own model value for this provider.
    pub model: Option<String>,
    /// The models the provider is known to serve.
    pub models: Vec<ProviderModelEntry>,
}

impl std::fmt::Debug for ResolvedBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedBinding")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("models", &self.models)
            .finish_non_exhaustive()
    }
}

impl ResolvedBinding {
    /// `provider` as `agent` uses it: `protocol` and `model` as a source
    /// stores them. `None` when the two share no format.
    pub fn of(
        agent: AgentType,
        protocol: Option<&str>,
        model: Option<&str>,
        provider: &model_provider::Model,
    ) -> Option<Self> {
        // The stored format while the provider still serves it, else the
        // agent's first one it does, as the interface shows it
        // (`provider-binding.ts` `effectiveProtocol`).
        let protocol = protocol
            .and_then(ProviderProtocol::parse)
            .filter(|p| binding_protocols(agent).contains(p))
            .filter(|p| endpoint_url(provider, *p).is_some())
            .or_else(|| default_protocol(agent, provider))?;
        let base_url = endpoint_url(provider, protocol)?;
        let api_key = model_provider_service::key_of(provider).unwrap_or(PLACEHOLDER_KEY);
        Some(Self {
            id: provider_id(&provider.uid, &base_url),
            name: provider.name.clone(),
            protocol,
            base_url,
            api_key: api_key.to_string(),
            model: model
                .filter(|model| !model.trim().is_empty())
                .map(str::to_string),
            models: parse_models(provider.models_json.as_deref()),
        })
    }
}

/// The one provider a session of an agent with several of its own may use:
/// codeg's, or one the CLI has itself.
#[derive(Debug, Clone, Copy)]
pub enum OnlyProvider<'a> {
    Model(&'a ResolvedBinding),
    /// The CLI's own id of it.
    BuiltIn(&'a str),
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
                    | AgentType::OpenCode
                    | AgentType::Pi
            );
            assert_eq!(accepts_provider(*agent), expected, "{agent:?}");
        }
    }

    fn provider(endpoints: &str) -> model_provider::Model {
        model_provider::Model {
            id: 7,
            name: "GW".into(),
            api_url: String::new(),
            api_key: " sk ".into(),
            agent_types_json: "[]".into(),
            agent_type: String::new(),
            model: None,
            endpoints_json: endpoints.into(),
            models_json: Some(r#"[{"id":"m1","name":"M1"}]"#.into()),
            preset_id: None,
            uid: "u7".into(),
            billing: None,
            no_key: false,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn a_binding_resolves_to_the_providers_url_for_its_format() {
        let gw = provider(
            r#"[{"protocol":"openai_chat","baseUrl":"https://gw/v1"},{"protocol":"anthropic_messages","baseUrl":"https://gw/anthropic"}]"#,
        );
        let bound = ResolvedBinding::of(
            AgentType::ClaudeCode,
            Some("anthropic_messages"),
            Some(r#"{"main":"m"}"#),
            &gw,
        )
        .unwrap();
        assert_eq!(bound.protocol, ProviderProtocol::AnthropicMessages);
        assert_eq!(bound.base_url, "https://gw/anthropic");
        assert_eq!(bound.api_key, "sk");
        assert_eq!(bound.name, "GW");
        assert_eq!(bound.id, provider_id("u7", "https://gw/anthropic"));
        assert_eq!(bound.model.as_deref(), Some(r#"{"main":"m"}"#));
        assert_eq!(bound.models.len(), 1);

        // A missing or foreign protocol falls back to the first one both share.
        for stored in [None, Some("openai_chat"), Some("bogus")] {
            let bound = ResolvedBinding::of(AgentType::ClaudeCode, stored, Some(" "), &gw).unwrap();
            assert_eq!(bound.base_url, "https://gw/anthropic", "{stored:?}");
            assert_eq!(bound.model, None, "a blank model is none");
        }
        let both = ResolvedBinding::of(AgentType::OpenCode, None, None, &gw).unwrap();
        assert_eq!(both.protocol, ProviderProtocol::AnthropicMessages);

        // A stored format the provider no longer serves gives way to one it
        // does, for an agent that talks both.
        let chat_only = provider(r#"[{"protocol":"openai_chat","baseUrl":"https://gw/v1"}]"#);
        let bound =
            ResolvedBinding::of(AgentType::Antigravity, Some("gemini"), None, &chat_only).unwrap();
        assert_eq!(bound.protocol, ProviderProtocol::OpenaiChat);
        assert_eq!(bound.base_url, "https://gw/v1");

        // A provider that serves no format the agent talks resolves to nothing.
        assert!(ResolvedBinding::of(AgentType::ClaudeCode, None, None, &chat_only).is_none());
        assert!(ResolvedBinding::of(AgentType::Codex, None, None, &chat_only).is_none());
    }

    /// A provider without a key gets a stand-in, so that no stored login goes
    /// to its address: one that takes none, and one whose key is missing.
    #[test]
    fn a_provider_without_a_key_gets_a_placeholder() {
        let mut gw = provider(r#"[{"protocol":"openai_chat","baseUrl":"http://localhost:1/v1"}]"#);
        gw.api_key = String::new();
        let of = |gw: &model_provider::Model| {
            ResolvedBinding::of(AgentType::Pi, None, None, gw)
                .unwrap()
                .api_key
        };
        assert_eq!(of(&gw), PLACEHOLDER_KEY);
        gw.no_key = true;
        assert_eq!(of(&gw), PLACEHOLDER_KEY);
    }

    #[test]
    fn a_provider_has_the_same_id_until_its_address_changes() {
        let id = provider_id("u7", "https://gw/v1");
        assert_eq!(id, provider_id("u7", " https://gw/v1"));
        assert_ne!(id, provider_id("u7", "https://gw2/v1"));
        assert_ne!(id, provider_id("u8", "https://gw/v1"));
        assert_eq!(id.len(), "codeg-".len() + 10);
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn a_binding_prints_no_key() {
        let gw = provider(r#"[{"protocol":"gemini","baseUrl":"https://gw"}]"#);
        let bound = ResolvedBinding::of(AgentType::Gemini, None, None, &gw).unwrap();
        assert!(!format!("{bound:?}").contains("sk"));
    }
}
