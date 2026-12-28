//! What a Grok launch on a model provider of codeg's runs on (1.0.116).
//!
//! Grok knows a service of the user's by the models its `config.toml` has for
//! it, so the launch runs in a view of its folder (`agents::home_view`) whose
//! copy of that file has the provider's, under the names the provider gives
//! them. The key goes by [`key_var`], which each of them names.
//!
//! `GROK_CONFIG` goes over that file. It keeps the menu to those models, and
//! has the one the session starts on do what Grok asks a model of xAI's for
//! otherwise: the title, a web search, the description of an image. A key of
//! xAI's in the environment would do so again, even an empty one.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};
use toml_edit::{value, Document, InlineTable, Item, Table};

use codeg_protocol::agent::{Failure, FailureClass};

use crate::acp::connection::agent_error_text;
use crate::acp::dialect::selectors::model_selector;
use crate::acp::model_capacity;
use crate::acp::opencode_source::package_and_url;
use crate::acp::provider_binding::{
    models_and_first, LaunchProvider, ResolvedBinding, PROVIDER_ID_START,
};
use crate::acp::types::SessionConfigOptionInfo;
use crate::agents::home_view;
use crate::models::agent::AgentType;
use crate::models::model_provider::{host_of, ProviderModelEntry, ProviderProtocol};

/// A piece of configuration Grok lays over its files.
const CONFIG_VAR: &str = "GROK_CONFIG";

/// xAI's keys, and the models that would go before [`CONFIG_VAR`]'s.
const REMOVED_VARS: [&str; 4] = [
    "XAI_API_KEY",
    "GROK_CODE_XAI_API_KEY",
    "GROK_DEFAULT_MODEL",
    "GROK_WEB_SEARCH_MODEL",
];

/// The variable with the key of codeg's provider `id`, which its models name as
/// their `env_key`. An id is of one address, and so is the name: every launch
/// of a source reads the file the last one wrote, and must not take the key it
/// brought itself to an address the provider only has since.
pub(crate) fn key_var(id: &str) -> String {
    format!("CODEG_GROK_{}_KEY", id.trim_start_matches(PROVIDER_ID_START))
}

/// Have a launch run on a model provider of codeg's.
pub(crate) fn run_on_provider(
    env: &mut BTreeMap<String, String>,
    binding: &ResolvedBinding,
    default_model: Option<&str>,
) {
    for name in REMOVED_VARS {
        env.insert(name.to_string(), String::new());
    }
    env.insert(key_var(&binding.id), binding.api_key.clone());
    let Some((models, first)) = models_and_first(binding, default_model) else {
        return;
    };
    env.insert(home_view::ADDS_KEY.to_string(), model_tables(binding, &models));

    let mut config: Map<String, Value> = env
        .get(CONFIG_VAR)
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    let allowed: Vec<String> = models.iter().map(|model| pattern_of(&model.id)).collect();
    let uses = json!({
        "default": first.id,
        "session_summary": first.id,
        "web_search": first.id,
        "image_description": first.id,
        "allowed_models": allowed,
    });
    config.insert("models".to_string(), uses);
    env.insert(CONFIG_VAR.to_string(), Value::Object(config).to_string());
    LaunchProvider {
        name: binding.name.clone(),
        model: first.id,
    }
    .tell(env);
}

/// The provider's models as `config.toml` has them.
fn model_tables(binding: &ResolvedBinding, models: &[ProviderModelEntry]) -> String {
    // Grok wants the version in the address, as OpenCode does.
    let (_, base_url) = package_and_url(binding.protocol, &binding.base_url);
    let api_backend = match binding.protocol {
        ProviderProtocol::OpenaiResponses => "responses",
        ProviderProtocol::AnthropicMessages => "messages",
        ProviderProtocol::OpenaiChat | ProviderProtocol::Gemini => "chat_completions",
    };
    let key_var = key_var(&binding.id);
    let mut tables = Table::new();
    tables.set_implicit(true);
    for model in models {
        let mut table = Table::new();
        table.insert("model", value(model.id.as_str()));
        table.insert("name", value(model.name.as_ref().unwrap_or(&model.id).as_str()));
        table.insert("base_url", value(base_url.as_str()));
        table.insert("api_backend", value(api_backend));
        table.insert("env_key", value(key_var.as_str()));
        let window = model
            .context_window
            .or_else(|| model_capacity::context_window(&model.id))
            .and_then(|window| i64::try_from(window).ok());
        if let Some(window) = window {
            table.insert("context_window", value(window));
        }
        if binding.protocol == ProviderProtocol::AnthropicMessages {
            let mut headers = InlineTable::new();
            headers.insert("anthropic-version", "2023-06-01".into());
            // Grok sends a key as a bearer token, which Anthropic's own service
            // takes for one of a sign-in: its keys go as `x-api-key`.
            if host_of(&binding.base_url).as_deref() == Some("api.anthropic.com") {
                headers.insert("authorization", "".into());
                let mut from_env = InlineTable::new();
                from_env.insert("x-api-key", key_var.as_str().into());
                table.insert("env_http_headers", value(from_env));
            }
            table.insert("extra_headers", value(headers));
        }
        tables.insert(&model.id, Item::Table(table));
    }
    let mut config = Document::new();
    config.insert("model", Item::Table(tables));
    config.to_string()
}

/// The pattern `allowed_models` takes for `model` alone, as far as it can say
/// so: any character stands for one that has a meaning of its own there.
fn pattern_of(model: &str) -> String {
    model.replace(['*', '?', '[', ']', '{', '}', '!', '\\'], "?")
}

/// Why a session isn't on the launch's `provider`: it settled on `opened`, or
/// didn't open. What an administrator set up for Grok goes before the launch.
pub(super) fn refusal(
    provider: &LaunchProvider,
    agent: AgentType,
    opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
) -> Option<String> {
    use agent_client_protocol::schema::v1::ErrorCode;

    let why = match opened {
        Ok(options) => {
            let Some(selector) = model_selector(options) else {
                return Some(provider.not_in_effect(agent, "it names no model"));
            };
            let offers = |model: &str| selector.options.iter().any(|row| row.value == model);
            if !offers(&provider.model) {
                format!("it doesn't offer {}", provider.model)
            } else if !offers(&selector.current_value) {
                format!("the conversation is on {}", selector.current_value)
            } else {
                return None;
            }
        }
        Err(error) if matches!(error.code, ErrorCode::AuthRequired) => agent_error_text(error),
        Err(_) => return None,
    };
    Some(provider.not_in_effect(agent, &why))
}

/// A message the service refused the key of. Grok calls that an internal error,
/// and has what happened in the first line of what goes with it.
pub(super) fn key_refused(error: &agent_client_protocol::Error) -> Option<Failure> {
    let data = error.data.as_ref()?;
    if data.get("http_status")?.as_u64()? != 401 {
        return None;
    }
    let said = data.get("message").and_then(Value::as_str);
    let said = said.and_then(|said| said.lines().next()).map(str::trim);
    let message = match said {
        Some(said) if !said.is_empty() => said.to_string(),
        _ => agent_error_text(error),
    };
    let mut failure = Failure::new(FailureClass::Auth, message);
    failure.native_code = Some("401".to_string());
    Some(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::opencode_source::tests::options;
    use crate::acp::provider_binding::provider_id;
    use crate::sources::mask::is_secret_var;

    fn binding(protocol: ProviderProtocol, base_url: &str) -> ResolvedBinding {
        let model = |id: &str, name: Option<&str>, context_window| ProviderModelEntry {
            id: id.to_string(),
            name: name.map(str::to_string),
            context_window,
        };
        ResolvedBinding {
            id: provider_id("uid", base_url),
            name: "My gateway".to_string(),
            protocol,
            base_url: base_url.to_string(),
            api_key: "sk-secret".to_string(),
            model: Some("org/m.1".to_string()),
            models: vec![
                model("m2", None, None),
                model("org/m.1", Some("Model One"), Some(400_000)),
            ],
        }
    }

    /// The environment of a launch on `binding`, over what is there already.
    fn launch_env(
        binding: &ResolvedBinding,
        model: Option<&str>,
        there: &[(&str, &str)],
    ) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = there
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        run_on_provider(&mut env, binding, model);
        env
    }

    fn tables(env: &BTreeMap<String, String>) -> Document {
        env[home_view::ADDS_KEY].parse().expect("a config.toml")
    }

    fn grok_config(env: &BTreeMap<String, String>) -> Value {
        serde_json::from_str(&env[CONFIG_VAR]).expect("JSON")
    }

    #[test]
    fn each_format_has_its_client_and_address() {
        use ProviderProtocol::{AnthropicMessages, OpenaiChat, OpenaiResponses};
        for (protocol, url, client) in [
            (OpenaiChat, "https://gw.example/v1/", "chat_completions"),
            (OpenaiResponses, "https://gw.example/v1", "responses"),
            (AnthropicMessages, "https://gw.example", "messages"),
        ] {
            let gateway = binding(protocol, url);
            let key_var = key_var(&gateway.id);
            let config = tables(&launch_env(&gateway, None, &[]));
            let models = config["model"].as_table().expect("the models");
            assert_eq!(models.len(), 2, "{config}");
            let table = &config["model"]["org/m.1"];
            for (name, value) in [
                ("model", "org/m.1"),
                ("name", "Model One"),
                ("base_url", "https://gw.example/v1"),
                ("api_backend", client),
                ("env_key", key_var.as_str()),
            ] {
                assert_eq!(table[name].as_str(), Some(value), "{client}: {name}");
            }
            assert_eq!(table["context_window"].as_integer(), Some(400_000));
            let version = table
                .get("extra_headers")
                .and_then(|headers| headers.get("anthropic-version"))
                .and_then(Item::as_str);
            assert_eq!(version.is_some(), protocol == AnthropicMessages, "{client}");
            assert!(table.get("env_http_headers").is_none(), "{client}");
        }
    }

    #[test]
    fn anthropic_s_own_service_gets_its_key_as_one() {
        let anthropic = binding(ProviderProtocol::AnthropicMessages, "https://api.anthropic.com");
        let config = tables(&launch_env(&anthropic, None, &[]));
        let table = &config["model"]["m2"];
        let header = table["env_http_headers"]["x-api-key"].as_str();
        assert_eq!(header, Some(key_var(&anthropic.id).as_str()));
        assert_eq!(table["extra_headers"]["authorization"].as_str(), Some(""));
    }

    /// The launches of a source read one file, whichever wrote it last.
    #[test]
    fn a_key_never_goes_to_an_address_the_provider_has_since() {
        let on = |url: &str| launch_env(&binding(ProviderProtocol::OpenaiChat, url), None, &[]);
        let (before, now) = (on("https://old.example/v1"), on("https://new.example/v1"));
        let config = tables(&now);
        let named = config["model"]["m2"]["env_key"].as_str().expect("a variable");
        assert_eq!(now[named], "sk-secret");
        assert!(!before.contains_key(named), "{named}");
        // What an agent says on its way out is cleared of it by its name.
        assert!(is_secret_var(named), "{named}");
    }

    /// Everything Grok asks a model for goes to the provider, and the menu has
    /// nothing else. What the user has in the same variable beside it stays.
    #[test]
    fn nothing_is_left_that_xai_is_asked_for() {
        let gateway = binding(ProviderProtocol::OpenaiResponses, "https://gw.example/v1");
        let there = [
            ("XAI_API_KEY", "xai-own"),
            ("GROK_DEFAULT_MODEL", "org/m.1"),
            (CONFIG_VAR, r#"{"ui":{"theme":"dark"},"models":{"web_search":"grok-4.6"}}"#),
        ];
        let env = launch_env(&gateway, None, &there);
        for name in REMOVED_VARS {
            assert_eq!(env[name], "", "{name}");
        }
        assert_eq!(
            grok_config(&env),
            json!({
                "ui": {"theme": "dark"},
                "models": {
                    "default": "org/m.1",
                    "session_summary": "org/m.1",
                    "web_search": "org/m.1",
                    "image_description": "org/m.1",
                    "allowed_models": ["m2", "org/m.1"],
                },
            })
        );
        let with_key: Vec<&str> = env
            .iter()
            .filter(|(_, value)| value.contains("sk-secret"))
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(with_key, [key_var(&gateway.id)]);
        let provider = LaunchProvider::of(&env).expect("a provider");
        assert_eq!((provider.name.as_str(), provider.model.as_str()), ("My gateway", "org/m.1"));
    }

    /// The source's own model goes before the provider's list. One nobody knows
    /// has no window, and one that reads as a pattern is offered all the same.
    #[test]
    fn the_source_s_model_is_there_too() {
        let mut gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1");
        let env = launch_env(&gateway, Some("m[9]*"), &[]);
        let config = grok_config(&env);
        assert_eq!(config["models"]["default"], "m[9]*");
        let allowed = json!(["m2", "org/m.1", "m?9??"]);
        assert_eq!(config["models"]["allowed_models"], allowed);
        let config = tables(&env);
        assert_eq!(config["model"]["m[9]*"]["model"].as_str(), Some("m[9]*"));
        assert!(config["model"]["m[9]*"].get("context_window").is_none());

        // None at all: the launch is refused before this, and only looked at.
        gateway.model = None;
        gateway.models.clear();
        let env = launch_env(&gateway, None, &[]);
        assert_eq!(env[&key_var(&gateway.id)], "sk-secret");
        assert!(!env.contains_key(home_view::ADDS_KEY));
        assert!(LaunchProvider::of(&env).is_none());
    }

    #[test]
    fn a_session_on_another_model_is_refused() {
        let provider = LaunchProvider {
            name: "My gateway".to_string(),
            model: "m1".to_string(),
        };
        let refusal =
            |opened: &[SessionConfigOptionInfo]| refusal(&provider, AgentType::Grok, Ok(opened));
        assert_eq!(refusal(&options("m1", &["m1", "m2"])), None);
        assert_eq!(refusal(&options("m2", &["m1", "m2"])), None);
        for (opened, why) in [
            (options("grok-4.6", &["m1", "m2"]), "grok-4.6"),
            (options("grok-4.6", &["grok-4.6"]), "m1"),
            (Vec::new(), "no model"),
        ] {
            let refused = refusal(&opened).expect("a refusal");
            assert!(refused.contains("My gateway") && refused.contains(why), "{refused}");
        }
    }

    /// As recorded with 1.0.116.
    #[test]
    fn a_refused_key_is_told_in_a_line() {
        let refused = |status: u64| {
            let said = "Unauthorized (401) from https://gateway.invalid/v1/chat/completions: \
                        authentication_error: fake 401\n\n  Model:     fake-1\n  Auth:      ApiKey";
            let data = json!({"message": said, "http_status": status});
            key_refused(&agent_client_protocol::Error::new(-32603, "Internal error").data(data))
        };
        let failure = refused(401).expect("a refused key");
        assert_eq!(failure.class, FailureClass::Auth);
        assert!(failure.message.starts_with("Unauthorized (401) from https://"));
        assert!(failure.message.ends_with("fake 401"), "{}", failure.message);
        assert_eq!(refused(500), None);
        assert_eq!(key_refused(&agent_client_protocol::Error::internal_error()), None);
    }
}
