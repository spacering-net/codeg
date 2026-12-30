//! Which agents can use a model provider, in which wire formats, and what a
//! source that runs on one resolves to at launch.
//!
//! A provider holds a base URL per format it serves; a source of it talks one
//! of the formats its agent does (`agent_instance.model_provider_protocol`)
//! and keeps the agent's model settings for it (`model_provider_model`, in
//! the agent's own format: Claude Code's slot JSON, Codex's model config, else
//! a model id). The frontend mirrors this table in `src/lib/provider-binding.ts`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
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
        // `KIMI_MODEL_PROVIDER_TYPE` names the format. Chat Completions first:
        // its Messages client sends the key as `x-api-key` alone, which many a
        // compatible service doesn't take.
        AgentType::KimiCode => &[OpenaiChat, AnthropicMessages],
        // A client for each (`acp::cline_source`).
        AgentType::Cline => &[OpenaiResponses, OpenaiChat, AnthropicMessages, Gemini],
        // A model's `api_backend` (`acp::dialect::grok::provider`).
        AgentType::Grok => &[OpenaiResponses, AnthropicMessages, OpenaiChat],
        // `COPILOT_PROVIDER_TYPE` and `COPILOT_PROVIDER_WIRE_API`. Its Gemini
        // client is for a service of Google's alone, and an experiment.
        AgentType::Copilot => &[OpenaiResponses, AnthropicMessages, OpenaiChat],
        // The `api.type` of a provider (`drivers::zcode::account`). It has no
        // client for Gemini.
        AgentType::ZCode => &[OpenaiResponses, AnthropicMessages, OpenaiChat],
        _ => &[],
    }
}

pub fn accepts_provider(agent: AgentType) -> bool {
    !binding_protocols(agent).is_empty()
}

/// Whether `agent` can't start on a provider without being told a model: it
/// asks for none by itself. Mirrored in the frontend's `source-models.ts`
/// (`needsModel`).
pub fn needs_model(agent: AgentType) -> bool {
    matches!(
        agent,
        AgentType::KimiCode
            | AgentType::Cline
            | AgentType::Grok
            | AgentType::Copilot
            | AgentType::ZCode
    )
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

/// The id a CLI knows a provider of codeg's by (Codex, OpenCode, Pi, ZCode): only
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

/// The models a source of codeg's provider offers, and the one it starts
/// with: `default_model`, else the binding's. A model the user set is offered
/// also when the provider's own list doesn't have it.
pub(crate) fn models_of(
    binding: &ResolvedBinding,
    default_model: Option<&str>,
) -> (Vec<ProviderModelEntry>, Option<String>) {
    let set: Vec<&str> = [default_model, binding.model.as_deref()]
        .into_iter()
        .flatten()
        .map(plain_model)
        .filter(|model| !model.is_empty())
        .collect();
    let mut models = binding.models.clone();
    for id in &set {
        if !models.iter().any(|model| model.id == *id) {
            models.push(ProviderModelEntry {
                id: id.to_string(),
                name: None,
                context_window: None,
            });
        }
    }
    (models, set.first().map(|model| model.to_string()))
}

/// [`models_of`] for an agent that [`needs_model`]: where none was chosen it
/// starts with the first the provider has. `None`: there is none at all.
pub(crate) fn models_and_first(
    binding: &ResolvedBinding,
    default_model: Option<&str>,
) -> Option<(Vec<ProviderModelEntry>, ProviderModelEntry)> {
    let (models, chosen) = models_of(binding, default_model);
    let first = match chosen {
        Some(id) => models.iter().find(|model| model.id == id),
        None => models.first(),
    };
    let first = first.cloned()?;
    Some((models, first))
}

/// A model as its provider names it. One picked from a model menu is stored as
/// `<provider>/<model>`, and the id codeg gave the provider there was another
/// one while the provider had another address.
fn plain_model(model: &str) -> &str {
    let model = model.trim();
    match model.split_once('/') {
        Some((provider, id)) if provider.starts_with(PROVIDER_ID_START) => id,
        _ => model,
    }
}

/// The model provider a launch runs on, for an agent whose dialect has to see
/// to it: read back from the launch's environment
/// (`SessionState::launch_provider`). It holds no key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchProvider {
    /// The provider's name, for messages.
    pub name: String,
    /// The model a session starts on, as the provider names it.
    pub model: String,
}

/// The [`LaunchProvider`] of the launch, as JSON; no agent reads it.
pub(crate) const LAUNCH_PROVIDER_VAR: &str = "CODEG_LAUNCH_PROVIDER";

impl LaunchProvider {
    /// Say it in `env`.
    pub(crate) fn tell(&self, env: &mut BTreeMap<String, String>) {
        if let Ok(text) = serde_json::to_string(self) {
            env.insert(LAUNCH_PROVIDER_VAR.to_string(), text);
        }
    }

    /// The one `env` says; `None` for a launch on anything else.
    pub fn of(env: &BTreeMap<String, String>) -> Option<Self> {
        serde_json::from_str(env.get(LAUNCH_PROVIDER_VAR)?).ok()
    }

    /// What to say of a message the provider refused for its key. `agent`
    /// words it (`said`) as a sign-in of its own that is missing, and it isn't.
    pub fn key_refused(&self, agent: AgentType, said: &str) -> String {
        format!(
            "{}, the model provider this connection of {agent} runs on, didn't take its key: \
             {said}",
            self.name
        )
    }

    /// Why a session isn't used that `agent` opened on something else than the
    /// provider, or not at all.
    pub(crate) fn not_in_effect(&self, agent: AgentType, why: &str) -> String {
        format!(
            "{agent} doesn't run on {}, the model provider of this connection: {why}",
            self.name
        )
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
                    | AgentType::KimiCode
                    | AgentType::Cline
                    | AgentType::Grok
                    | AgentType::Copilot
                    | AgentType::ZCode
            );
            assert_eq!(accepts_provider(*agent), expected, "{agent:?}");
            assert!(expected || !needs_model(*agent), "{agent:?}");
        }
    }

    #[test]
    fn an_agent_that_needs_a_model_gets_the_chosen_one_or_the_first() {
        let mut gw = provider(r#"[{"protocol":"openai_chat","baseUrl":"https://gw/v1"}]"#);
        let of = |gw: &model_provider::Model, model: Option<&str>, default: Option<&str>| {
            let bound = ResolvedBinding::of(AgentType::KimiCode, None, model, gw).unwrap();
            let (models, first) = models_and_first(&bound, default)?;
            Some((models.len(), first.id, first.name))
        };
        let m1 = || (1, "m1".to_string(), Some("M1".to_string()));
        assert_eq!(of(&gw, None, None), Some(m1()));
        assert_eq!(of(&gw, Some("m1"), None), Some(m1()));
        // One the provider doesn't list is offered beside its own.
        assert_eq!(of(&gw, Some("m2"), None), Some((2, "m2".to_string(), None)));
        // The source's default goes before the binding's; a menu's value names
        // the provider too.
        let default = Some("codeg-0123456789/org/m3");
        assert_eq!(of(&gw, Some("m1"), default), Some((2, "org/m3".to_string(), None)));

        gw.models_json = None;
        assert_eq!(of(&gw, None, None), None);
        assert_eq!(of(&gw, Some("m2"), None), Some((1, "m2".to_string(), None)));
    }

    #[test]
    fn a_launch_says_which_provider_it_runs_on() {
        let runs_on = LaunchProvider {
            name: "GW".to_string(),
            model: "m1".to_string(),
        };
        let mut env = BTreeMap::new();
        assert_eq!(LaunchProvider::of(&env), None);
        runs_on.tell(&mut env);
        assert_eq!(LaunchProvider::of(&env), Some(runs_on));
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
