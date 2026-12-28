//! What an OpenCode launch gets for a source that is one provider: a model
//! provider of codeg's, or one OpenCode has itself.
//!
//! It all goes through `OPENCODE_CONFIG_CONTENT`, a config document OpenCode
//! merges with the user's files and never writes anywhere: the definition of
//! codeg's provider, its key by reference to [`KEY_VAR`], and policies that
//! deny every other provider. The policies also keep the requests the user
//! picks no model for (a session's title, on `small_model`) on that provider.
//!
//! The user's files outrank the document's policies. With `enabled_providers`
//! or `disabled_providers` in one of them, OpenCode offers another provider's
//! models, or none, and says nothing about it. So the launch also says in
//! [`LIMIT_VAR`] what it is limited to, and the dialect checks each session it
//! opens against that ([`Limit::refusal`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::acp::dialect::selectors::MODEL_OPTION_ID;
use crate::acp::opencode_config;
use crate::acp::provider_binding::{OnlyProvider, ResolvedBinding};
use crate::acp::types::{SessionConfigKindInfo, SessionConfigOptionInfo, SessionConfigSelectInfo};
use crate::models::model_provider::{ProviderModelEntry, ProviderProtocol};

/// A config document OpenCode reads from the environment.
const CONTENT_VAR: &str = "OPENCODE_CONFIG_CONTENT";

/// The key of codeg's provider, which its definition names as `{env:…}`.
pub(crate) const KEY_VAR: &str = "CODEG_OPENCODE_KEY";

/// The [`Limit`] of the launch, for codeg's own dialect; OpenCode reads no
/// such variable.
const LIMIT_VAR: &str = "CODEG_OPENCODE_LIMIT";

/// Limit the launch `env` is for to one provider. `default_model` is the
/// source's own, which goes before the binding's.
pub fn limit_env(
    env: &mut BTreeMap<String, String>,
    only: OnlyProvider<'_>,
    default_model: Option<&str>,
) {
    // The user may pass a document of their own. One OpenCode can't parse it
    // ignores as a whole, so nothing of it is lost here either.
    let mut config = env
        .get(CONTENT_VAR)
        .and_then(|text| opencode_config::parse_object(text).ok())
        .unwrap_or_default();
    let limit = match only {
        OnlyProvider::Model(binding) => {
            let (models, model) = models_of(binding, default_model);
            let mut providers = match config.remove("providers") {
                Some(Value::Object(providers)) => providers,
                _ => Map::new(),
            };
            providers.insert(binding.id.clone(), definition(binding, &models));
            config.insert("providers".to_string(), Value::Object(providers));
            env.insert(KEY_VAR.to_string(), binding.api_key.clone());
            Limit {
                provider: binding.id.clone(),
                name: binding.name.clone(),
                built_in: false,
                model,
                reopened: false,
            }
        }
        OnlyProvider::BuiltIn(id) => Limit {
            provider: id.to_string(),
            name: id.to_string(),
            built_in: true,
            model: default_model
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .map(str::to_string),
            reopened: false,
        },
    };
    // Of two policies of one document that match, the later one counts.
    let mut policies = match config.remove("policies") {
        Some(Value::Array(policies)) => policies,
        _ => Vec::new(),
    };
    for (resource, effect) in [("*", "deny"), (limit.provider.as_str(), "allow")] {
        policies.push(json!({"action": "provider.use", "resource": resource, "effect": effect}));
    }
    config.insert("policies".to_string(), Value::Array(policies));
    if let Some(model) = &limit.model {
        let prefix = limit.prefix();
        let model = model.strip_prefix(&prefix).unwrap_or(model);
        config.insert("model".to_string(), Value::from(format!("{prefix}{model}")));
    }
    env.insert(CONTENT_VAR.to_string(), Value::Object(config).to_string());
    if let Ok(text) = serde_json::to_string(&limit) {
        env.insert(LIMIT_VAR.to_string(), text);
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

/// A model as its provider names it. One picked from a model menu is stored as
/// `<provider>/<model>`, and the id codeg gave the provider there was another
/// one while the provider had another address.
fn plain_model(model: &str) -> &str {
    let model = model.trim();
    match model.split_once('/') {
        Some((provider, id)) if provider.starts_with("codeg-") => id,
        _ => model,
    }
}

/// codeg's provider in OpenCode's terms. OpenCode's packages want the base URL
/// with the version, which codeg keeps for the OpenAI formats only
/// ([`ProviderProtocol`]). What the document doesn't say about a model
/// (output limit, tools, images, thinking levels) is OpenCode's default for
/// models it doesn't know.
pub(crate) fn definition(binding: &ResolvedBinding, models: &[ProviderModelEntry]) -> Value {
    let (package, base_url) = package_and_url(binding.protocol, &binding.base_url);
    let models: Map<String, Value> = models
        .iter()
        .map(|model| {
            let mut entry = Map::new();
            if let Some(name) = &model.name {
                entry.insert("name".to_string(), Value::from(name.as_str()));
            }
            if let Some(context) = model.context_window {
                entry.insert("limit".to_string(), json!({ "context": context }));
            }
            (model.id.clone(), Value::Object(entry))
        })
        .collect();
    json!({
        "name": binding.name,
        "package": package,
        "settings": {"baseURL": base_url, "apiKey": format!("{{env:{KEY_VAR}}}")},
        "models": models,
    })
}

/// The package OpenCode talks `protocol` with, and the address it wants for
/// `base_url`.
pub(crate) fn package_and_url(
    protocol: ProviderProtocol,
    base_url: &str,
) -> (&'static str, String) {
    let base = base_url.trim().trim_end_matches('/');
    match protocol {
        ProviderProtocol::OpenaiChat => (
            "@opencode/ai/providers/openai-compatible",
            base.to_string(),
        ),
        ProviderProtocol::OpenaiResponses => (
            "@opencode/ai/providers/openai-compatible/responses",
            base.to_string(),
        ),
        ProviderProtocol::AnthropicMessages => (
            "@opencode/ai/providers/anthropic-compatible",
            format!("{base}/v1"),
        ),
        ProviderProtocol::Gemini => ("@opencode/ai/providers/google", format!("{base}/v1beta")),
    }
}

/// What a launch is limited to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    /// The provider's id in OpenCode: what its models' values start with.
    provider: String,
    /// What a message calls it.
    name: String,
    /// One of OpenCode's own, not codeg's.
    built_in: bool,
    /// The source's default model.
    model: Option<String>,
    /// The launch reopens a session, which has a model already.
    #[serde(skip)]
    reopened: bool,
}

impl Limit {
    /// The limit a launch with `env` has; `None` for one that has none.
    pub(crate) fn of(env: &BTreeMap<String, String>, reopened: bool) -> Option<Self> {
        let limit: Self = serde_json::from_str(env.get(LIMIT_VAR)?).ok()?;
        Some(Self { reopened, ..limit })
    }

    fn prefix(&self) -> String {
        format!("{}/", self.provider)
    }

    /// The model a session is to be set to when it opens: the `saved` one,
    /// else the source's default or, in a session that is reopened, the one it
    /// reports; else the first the provider has. `None` when it has none here.
    pub(crate) fn opens_on(
        &self,
        saved: Option<&str>,
        options: &[SessionConfigOptionInfo],
    ) -> Option<String> {
        let selector = model_selector(options)?;
        self.model_of(saved, Some(&selector.current_value), &values(selector))
    }

    /// The same for a session that reports the model `reported` and offers
    /// `offered`, each as `<provider>/<model>`.
    pub(crate) fn model_of(
        &self,
        saved: Option<&str>,
        reported: Option<&str>,
        offered: &[&str],
    ) -> Option<String> {
        let prefix = self.prefix();
        let offered: Vec<&str> = offered
            .iter()
            .copied()
            .filter(|value| value.starts_with(&prefix))
            .collect();
        let default = self.model.as_deref().map(|model| format!("{prefix}{model}"));
        let mut wanted = [saved, default.as_deref(), reported];
        if self.reopened {
            wanted.swap(1, 2);
        }
        let found = wanted
            .into_iter()
            .flatten()
            .find_map(|wanted| self.same_model(wanted, &offered));
        found
            .or_else(|| offered.first().copied())
            .map(str::to_string)
    }

    /// The models to ask for when a session opened without one of the
    /// provider's, the likeliest first; none when it offers some. OpenCode
    /// may not have read its configuration yet and then lists what it brings
    /// itself; asked for a model it doesn't know, it looks again
    /// (`cli/src/acp/service.ts` `withReload`, 2.2.0 to 2.6.7).
    pub(crate) fn to_ask_for(
        &self,
        saved: Option<&str>,
        options: &[SessionConfigOptionInfo],
    ) -> Vec<String> {
        let Some(selector) = model_selector(options) else {
            return Vec::new();
        };
        let prefix = self.prefix();
        if selector.options.iter().any(|option| option.value.starts_with(&prefix)) {
            return Vec::new();
        }
        let named = |value: &str| Some(value.split_once('/')?.1.to_string());
        let mut models = Vec::new();
        for model in [
            self.model.clone(),
            saved.and_then(named),
            named(&selector.current_value),
        ] {
            let model = model.map(|model| format!("{prefix}{model}"));
            models.extend(model.filter(|model| !models.contains(model)));
        }
        models
    }

    /// `wanted` itself, or the model it names at another provider: a
    /// conversation that comes from another source goes on with the same one.
    fn same_model<'a>(&self, wanted: &str, offered: &[&'a str]) -> Option<&'a str> {
        let same = |value: &&'a str| wanted.ends_with(&value[self.provider.len()..]);
        offered
            .iter()
            .copied()
            .find(|value| *value == wanted)
            .or_else(|| {
                offered
                    .iter()
                    .copied()
                    .filter(same)
                    .max_by_key(|value| value.len())
            })
    }

    /// Why a session must not be used, given the options it opened with or the
    /// error it didn't open with: it runs on another provider, or none.
    pub(crate) fn refusal(
        &self,
        opened: Result<&[SessionConfigOptionInfo], &agent_client_protocol::Error>,
    ) -> Option<String> {
        let in_effect = match opened {
            Ok(options) => model_selector(options)
                .is_some_and(|selector| self.allows(&selector.current_value, &values(selector))),
            Err(error) => !crate::acp::connection::agent_error_text(error).contains(NO_MODELS),
        };
        (!in_effect).then(|| self.no_model())
    }

    /// Whether a session may run on `model`, given all it offers. One that is
    /// reopened reports the model it had also when nothing here offers it any
    /// more.
    pub(crate) fn allows(&self, model: &str, offered: &[&str]) -> bool {
        model.starts_with(&self.prefix()) && offered.contains(&model)
    }

    /// Why a session must not be used that has no model of the provider.
    pub(crate) fn no_model(&self) -> String {
        let check = if self.built_in {
            "it is still signed in there"
        } else {
            "it has a model in Codeg's model providers"
        };
        format!(
            "OpenCode offers no model of {}, the provider this connection runs on. Check that \
             {check}, and that `enabled_providers`, `disabled_providers` and `policies` in \
             OpenCode's own configuration (opencode.json) let it be used.",
            self.name
        )
    }

    /// Why a session must not be used whose model OpenCode didn't take, though
    /// it may report the right one.
    pub(crate) fn model_not_set(&self) -> String {
        format!(
            "OpenCode didn't confirm the model Codeg set for this session, so a message could go \
             to another provider than {}, the one this connection runs on. Open the conversation \
             again to retry.",
            self.name
        )
    }
}

/// How OpenCode refuses to open a session when no provider it may use has a
/// model (`cli/src/acp/error.ts` `CatalogNotReadyError`, 2.2.0 to 2.6.7).
pub(crate) const NO_MODELS: &str = "No models are available";

fn model_selector(options: &[SessionConfigOptionInfo]) -> Option<&SessionConfigSelectInfo> {
    options.iter().find_map(|option| match &option.kind {
        SessionConfigKindInfo::Select(select) if option.id == MODEL_OPTION_ID => Some(select),
        _ => None,
    })
}

fn values(selector: &SessionConfigSelectInfo) -> Vec<&str> {
    selector
        .options
        .iter()
        .map(|option| option.value.as_str())
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn binding(protocol: ProviderProtocol, base_url: &str) -> ResolvedBinding {
        ResolvedBinding {
            id: "codeg-0123456789".to_string(),
            name: "My gateway".to_string(),
            protocol,
            base_url: base_url.to_string(),
            api_key: "sk-secret".to_string(),
            model: Some("m2".to_string()),
            models: vec![
                ProviderModelEntry {
                    id: "m1".to_string(),
                    name: Some("Model One".to_string()),
                    context_window: Some(400_000),
                },
                ProviderModelEntry {
                    id: "org/m3".to_string(),
                    name: None,
                    context_window: None,
                },
            ],
        }
    }

    fn content(env: &BTreeMap<String, String>) -> Value {
        serde_json::from_str(&env[CONTENT_VAR]).expect("JSON")
    }

    /// The options a session reports: its model selector on `current`,
    /// offering `offered`.
    pub(crate) fn options(current: &str, offered: &[&str]) -> Vec<SessionConfigOptionInfo> {
        let offered: Vec<Value> = offered
            .iter()
            .map(|value| json!({"value": value, "name": value, "description": null}))
            .collect();
        serde_json::from_value(json!([{
            "id": "model",
            "name": "Model",
            "description": null,
            "category": "model",
            "kind": {"type": "select", "current_value": current, "options": offered, "groups": []},
        }]))
        .expect("options")
    }

    fn limit(provider: &str, model: Option<&str>, reopened: bool) -> Limit {
        Limit {
            provider: provider.to_string(),
            name: "My gateway".to_string(),
            built_in: false,
            model: model.map(str::to_string),
            reopened,
        }
    }

    #[test]
    fn a_provider_of_codeg_s_is_defined_and_the_only_one_allowed() {
        let mut env = BTreeMap::new();
        let gateway = binding(ProviderProtocol::OpenaiResponses, "https://gw.example/v1/");
        limit_env(&mut env, OnlyProvider::Model(&gateway), None);

        assert_eq!(
            content(&env),
            json!({
                "model": "codeg-0123456789/m2",
                "providers": {"codeg-0123456789": {
                    "name": "My gateway",
                    "package": "@opencode/ai/providers/openai-compatible/responses",
                    "settings": {
                        "baseURL": "https://gw.example/v1",
                        "apiKey": "{env:CODEG_OPENCODE_KEY}",
                    },
                    "models": {
                        "m1": {"name": "Model One", "limit": {"context": 400_000}},
                        "org/m3": {},
                        "m2": {},
                    },
                }},
                "policies": [
                    {"action": "provider.use", "resource": "*", "effect": "deny"},
                    {"action": "provider.use", "resource": "codeg-0123456789", "effect": "allow"},
                ],
            })
        );
        assert_eq!(env[KEY_VAR], "sk-secret");
        // The key is in its own variable and nowhere else.
        assert!(!env[CONTENT_VAR].contains("sk-secret"));
        assert!(!env[LIMIT_VAR].contains("sk-secret"));
    }

    #[test]
    fn each_format_has_its_package_and_base_url() {
        for (protocol, base, package, base_url) in [
            (
                ProviderProtocol::OpenaiChat,
                "https://gw.example/v1",
                "@opencode/ai/providers/openai-compatible",
                "https://gw.example/v1",
            ),
            (
                ProviderProtocol::AnthropicMessages,
                "https://gw.example/anthropic/",
                "@opencode/ai/providers/anthropic-compatible",
                "https://gw.example/anthropic/v1",
            ),
            (
                ProviderProtocol::Gemini,
                "https://gw.example",
                "@opencode/ai/providers/google",
                "https://gw.example/v1beta",
            ),
        ] {
            let definition = definition(&binding(protocol, base), &[]);
            assert_eq!(definition["package"], package, "{protocol}");
            assert_eq!(definition["settings"]["baseURL"], base_url, "{protocol}");
        }
    }

    /// What the user passes in the variable themselves stays, below what the
    /// source needs; text OpenCode would not read counts as nothing.
    #[test]
    fn the_user_s_own_document_is_kept() {
        let own = r#"{
            // theirs
            "small_model": "alpha/m9",
            "model": "alpha/m1",
            "providers": {"alpha": {"name": "Alpha"}},
            "policies": [{"action": "provider.use", "resource": "*", "effect": "allow"}],
        }"#;
        let mut env = BTreeMap::from([(CONTENT_VAR.to_string(), own.to_string())]);
        limit_env(&mut env, OnlyProvider::BuiltIn("anthropic"), None);
        assert_eq!(
            content(&env),
            json!({
                "small_model": "alpha/m9",
                "model": "alpha/m1",
                "providers": {"alpha": {"name": "Alpha"}},
                "policies": [
                    {"action": "provider.use", "resource": "*", "effect": "allow"},
                    {"action": "provider.use", "resource": "*", "effect": "deny"},
                    {"action": "provider.use", "resource": "anthropic", "effect": "allow"},
                ],
            })
        );
        assert!(!env.contains_key(KEY_VAR));

        let mut env = BTreeMap::from([(CONTENT_VAR.to_string(), "{broken".to_string())]);
        limit_env(&mut env, OnlyProvider::BuiltIn("anthropic"), None);
        assert_eq!(content(&env).as_object().expect("an object").len(), 1);
    }

    /// The source's own default goes before the binding's, in either of the
    /// two ways it may be stored.
    #[test]
    fn a_default_model_is_read_with_or_without_its_provider() {
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1");
        for stored in ["m7", " codeg-0123456789/m7 ", "codeg-ffffffffff/m7"] {
            let mut env = BTreeMap::new();
            limit_env(&mut env, OnlyProvider::Model(&gateway), Some(stored));
            let content = content(&env);
            assert_eq!(content["model"], "codeg-0123456789/m7", "{stored}");
            let models = &content["providers"]["codeg-0123456789"]["models"];
            assert_eq!(models.as_object().expect("models").len(), 4, "{stored}");
            assert_eq!(models["m7"], json!({}), "{stored}");
        }
        for stored in ["claude-x", "anthropic/claude-x"] {
            let mut env = BTreeMap::new();
            limit_env(&mut env, OnlyProvider::BuiltIn("anthropic"), Some(stored));
            assert_eq!(content(&env)["model"], "anthropic/claude-x", "{stored}");
        }
    }

    #[test]
    fn a_launch_reads_back_what_it_is_limited_to() {
        let mut env = BTreeMap::new();
        assert_eq!(Limit::of(&env, true), None);
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1");
        limit_env(&mut env, OnlyProvider::Model(&gateway), None);
        assert_eq!(
            Limit::of(&env, true),
            Some(limit("codeg-0123456789", Some("m2"), true))
        );
    }

    #[test]
    fn a_session_opens_on_the_saved_model_else_the_default() {
        let new = limit("p", Some("m2"), false);
        let there = options("p/m3", &["p/m1", "p/m2", "p/m3", "p/org/m1"]);
        let on = |limit: &Limit, saved| limit.opens_on(saved, &there);

        assert_eq!(on(&new, Some("p/m1")).as_deref(), Some("p/m1"));
        // The same model of another provider, the whole id first.
        assert_eq!(on(&new, Some("other/m1")).as_deref(), Some("p/m1"));
        assert_eq!(on(&new, Some("other/org/m1")).as_deref(), Some("p/org/m1"));
        // Neither saved nor known here: the default, but in a session that is
        // reopened the model it is on.
        assert_eq!(on(&new, Some("other/zzz")).as_deref(), Some("p/m2"));
        assert_eq!(on(&new, None).as_deref(), Some("p/m2"));
        let reopened = limit("p", Some("m2"), true);
        assert_eq!(on(&reopened, None).as_deref(), Some("p/m3"));

        // Nothing named fits: the first one there is, or none at all.
        let other = options("other/m9", &["other/m9", "p/m4", "p/m5"]);
        assert_eq!(
            limit("p", None, false).opens_on(None, &other).as_deref(),
            Some("p/m4")
        );
        assert_eq!(limit("q", None, false).opens_on(None, &other), None);
    }

    #[test]
    fn a_session_without_acp_options_is_held_to_the_same_limit() {
        let limit = limit("p", Some("m2"), false);
        let offered = ["other/m9", "p/m1", "p/m2"];
        let on = |saved, reported| limit.model_of(saved, reported, &offered);
        assert_eq!(on(Some("other/m1"), None).as_deref(), Some("p/m1"));
        assert_eq!(on(None, Some("other/m9")).as_deref(), Some("p/m2"));
        assert_eq!(limit.model_of(None, None, &["other/m9"]), None);

        assert!(limit.allows("p/m1", &offered));
        assert!(!limit.allows("other/m9", &offered));
        assert!(!limit.allows("p/m4", &offered), "it isn't offered any more");
        assert!(limit.no_model().contains("My gateway"));
    }

    #[test]
    fn a_session_without_the_provider_is_asked_for_its_models() {
        let limit = limit("p", Some("m2"), true);
        let ask = |current, offered: &[&str], saved| limit.to_ask_for(saved, &options(current, offered));

        // What OpenCode lists before it read its configuration.
        assert_eq!(ask("p/m3", &["opencode/free"], None), ["p/m2", "p/m3"]);
        assert_eq!(
            ask("other/m2", &["opencode/free"], Some("other/org/m1")),
            ["p/m2", "p/org/m1"]
        );
        assert!(ask("other/m1", &["other/m1", "p/m1"], None).is_empty());
        assert!(limit.to_ask_for(None, &[]).is_empty());
    }

    #[test]
    fn a_session_on_another_provider_is_refused() {
        let limit = limit("p", None, false);
        assert_eq!(limit.refusal(Ok(&options("p/m1", &["p/m1"]))), None);
        for (current, offered) in [
            // The user's `enabled_providers` left the provider out.
            ("other/m1", &["other/m1"][..]),
            // A reopened session still names the model it can't use.
            ("p/m1", &["other/m1"][..]),
            // Another provider whose id starts the same.
            ("pp/m1", &["pp/m1"][..]),
        ] {
            let message = limit
                .refusal(Ok(&options(current, offered)))
                .unwrap_or_else(|| panic!("{current} is not the provider's"));
            assert!(message.contains("My gateway"), "{message}");
            assert!(message.contains("enabled_providers"), "{message}");
        }
        assert!(limit.refusal(Ok(&[])).is_some(), "nothing says what it runs on");
    }

    #[test]
    fn only_opencode_s_no_models_error_is_the_provider_s() {
        let limit = limit("p", None, false);
        let error = |message: &str| {
            agent_client_protocol::Error::new(-32603, "Internal error")
                .data(json!({ "details": message }))
        };
        assert!(limit.refusal(Err(&error("No models are available"))).is_some());
        assert_eq!(limit.refusal(Err(&error("database is locked"))), None);
        let message_only = agent_client_protocol::Error::new(-32603, "No models are available");
        assert!(limit.refusal(Err(&message_only)).is_some());
    }
}
