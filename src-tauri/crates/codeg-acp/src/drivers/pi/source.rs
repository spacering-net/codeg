//! What a Pi launch gets for a source that is one provider: a model provider
//! of Codeg's, or one Pi has itself.
//!
//! Only an extension can give Pi a provider without writing to its files, or
//! hide the others. So the launch names the provider it is limited to in
//! [`SOURCE_VAR`], with the definition of Codeg's, and that one's key in
//! [`KEY_VAR`]. Codeg's extension (`resources/pi-extension/codeg.ts`) reads
//! both and takes them out of Pi's environment, so every process of such a
//! launch loads it.
//!
//! Pi has chosen its model by the time the extension hides the others. So the
//! model goes along with `--model` when it is known by then, and the driver
//! checks the one in effect against what Pi offers ([`Limit::opens_on`]).

use std::collections::BTreeMap;

use codeg_protocol::agent::{Failure, FailureClass, ResolvedLaunch};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::session::ModelRef;
use crate::acp::error::SOURCE_NOT_IN_EFFECT;
use crate::acp::model_capacity;
use crate::acp::opencode_source::models_of;
use crate::acp::provider_binding::{OnlyProvider, ResolvedBinding, PLACEHOLDER_KEY};
use crate::models::model_provider::{ProviderModelEntry, ProviderProtocol};

/// The [`Limit`] of the launch, as JSON. It holds no key.
pub const SOURCE_VAR: &str = "CODEG_PI_SOURCE";

/// The key of Codeg's provider.
pub const KEY_VAR: &str = "CODEG_PI_KEY";

/// The flag Pi reads the model it starts on from (`<provider>/<model>`). It
/// goes before the model of a session that is reopened.
pub const MODEL_FLAG: &str = "--model";

/// How Pi exits when it has no model by the name in `--model`.
pub const NO_SUCH_MODEL: &str = "Use --list-models to see available";

/// Limit the launch `env` is for to one provider. `default_model` is the
/// source's own, which goes before the binding's.
pub fn limit_env(
    env: &mut BTreeMap<String, String>,
    only: OnlyProvider<'_>,
    default_model: Option<&str>,
) {
    let limit = match only {
        OnlyProvider::Model(binding) => {
            // Pi leaves out the models of a provider without a key. With this
            // one the service itself says that the key is missing.
            let key = match binding.api_key.as_str() {
                "" => PLACEHOLDER_KEY,
                key => key,
            };
            env.insert(KEY_VAR.to_owned(), key.to_owned());
            let (models, model) = models_of(binding, default_model);
            Limit {
                only: binding.id.clone(),
                name: binding.name.clone(),
                model,
                provider: Some(Definition::of(binding, models)),
            }
        }
        OnlyProvider::BuiltIn(id) => Limit {
            only: id.to_owned(),
            name: id.to_owned(),
            model: default_model
                .map(str::trim)
                .map(|model| match model.strip_prefix(id) {
                    Some(rest) => rest.strip_prefix('/').unwrap_or(model),
                    None => model,
                })
                .filter(|model| !model.is_empty())
                .map(str::to_owned),
            provider: None,
        },
    };
    if let Ok(text) = serde_json::to_string(&limit) {
        env.insert(SOURCE_VAR.to_owned(), text);
    }
}

/// What a launch is limited to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    /// The provider's id in Pi.
    only: String,
    /// What the user knows it by.
    name: String,
    /// The source's default model, as the provider names it.
    model: Option<String>,
    /// Codeg's provider; `None` for one of Pi's own.
    provider: Option<Definition>,
}

/// Codeg's provider in Pi's terms. What Pi's list knows about its models
/// (thinking levels, output limit, images) the extension adds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Definition {
    /// Pi's name of the format.
    pub api: String,
    pub base_url: String,
    pub models: Vec<ProviderModelEntry>,
}

/// Pi's name of `protocol`, and the address its clients want for `base_url`:
/// as Codeg keeps it ([`ProviderProtocol`]), but for Gemini's, which wants the
/// version too.
pub(crate) fn api_and_url(protocol: ProviderProtocol, base_url: &str) -> (&'static str, String) {
    let base = base_url.trim().trim_end_matches('/');
    match protocol {
        ProviderProtocol::OpenaiChat => ("openai-completions", base.to_owned()),
        ProviderProtocol::OpenaiResponses => ("openai-responses", base.to_owned()),
        ProviderProtocol::AnthropicMessages => ("anthropic-messages", base.to_owned()),
        ProviderProtocol::Gemini => ("google-generative-ai", format!("{base}/v1beta")),
    }
}

impl Definition {
    pub(crate) fn of(binding: &ResolvedBinding, mut models: Vec<ProviderModelEntry>) -> Self {
        let (api, base_url) = api_and_url(binding.protocol, &binding.base_url);
        for model in &mut models {
            model.context_window = model
                .context_window
                .or_else(|| model_capacity::context_window(&model.id));
        }
        Self {
            api: api.to_owned(),
            base_url,
            models,
        }
    }
}

impl Limit {
    /// The limit `launch` has; `None` for one that has none.
    pub fn of(launch: &ResolvedLaunch) -> Option<Self> {
        serde_json::from_str(launch.env_set.get(SOURCE_VAR)?).ok()
    }

    fn model(&self, id: &str) -> ModelRef {
        ModelRef {
            provider: self.only.clone(),
            id: id.to_owned(),
        }
    }

    /// Whether `model` is one of the provider's.
    pub fn allows(&self, model: Option<&ModelRef>) -> bool {
        model.is_some_and(|model| model.provider == self.only)
    }

    /// The provider's of `models` (`get_available_models`).
    pub fn own(&self, mut models: Vec<Value>) -> Vec<Value> {
        models.retain(|model| self.allows(ModelRef::of_model(model).as_ref()));
        models
    }

    /// What a menu calls the provider `id`: Codeg's own ids say nothing to
    /// the user.
    pub fn shown<'a>(&'a self, id: &'a str) -> &'a str {
        if id == self.only {
            &self.name
        } else {
            id
        }
    }

    /// The model for `--model`. Pi hasn't listed any yet, so one of Pi's own
    /// provider is only known when it was picked before or is the default.
    pub fn starts_on(&self, wanted: Option<&ModelRef>) -> Option<ModelRef> {
        match &self.provider {
            Some(provider) => {
                let models: Vec<ModelRef> = provider
                    .models
                    .iter()
                    .map(|model| self.model(&model.id))
                    .collect();
                self.opens_on(wanted, None, &models).cloned()
            }
            None => wanted
                .filter(|wanted| wanted.provider == self.only)
                .cloned()
                .or_else(|| self.model.as_deref().map(|id| self.model(id))),
        }
    }

    /// The model of the provider's `offered` ones a session runs on: the one
    /// `wanted` (picked, or the session's own), else the source's default,
    /// else the one it is `running` on, else the first. `None` when the
    /// provider offers none.
    pub fn opens_on<'a>(
        &self,
        wanted: Option<&ModelRef>,
        running: Option<&ModelRef>,
        offered: &'a [ModelRef],
    ) -> Option<&'a ModelRef> {
        let default = self.model.as_deref().map(|id| self.model(id));
        let found = [wanted, default.as_ref(), running]
            .into_iter()
            .flatten()
            .find_map(|wanted| same_model(wanted, offered));
        found.or_else(|| offered.first())
    }

    /// Why a session can't run on this source.
    pub fn refusal(&self) -> Failure {
        let check = if self.provider.is_some() {
            "it has a model in Codeg's model providers"
        } else {
            "Pi is still signed in to it"
        };
        let mut failure = Failure::new(
            FailureClass::Request,
            format!(
                "Pi offers no model of {}, the provider this connection runs on. Check that \
                 {check}.",
                self.name
            ),
        );
        failure.native_code = Some(SOURCE_NOT_IN_EFFECT.to_owned());
        failure
    }
}

/// `wanted` itself, or the model it names at another provider: a conversation
/// that comes from another source goes on with the same one.
fn same_model<'a>(wanted: &ModelRef, offered: &'a [ModelRef]) -> Option<&'a ModelRef> {
    offered.iter().find(|model| *model == wanted).or_else(|| {
        let wanted = wanted.to_string();
        offered
            .iter()
            .filter(|model| names(&wanted, model))
            .max_by_key(|model| model.id.len())
    })
}

/// Whether the option value `value` names `model`, be it at another provider.
pub fn names(value: &str, model: &ModelRef) -> bool {
    value.ends_with(&format!("/{}", model.id))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn binding(protocol: ProviderProtocol, base_url: &str) -> ResolvedBinding {
        let entry = |id: &str, name: Option<&str>, context_window: Option<u64>| ProviderModelEntry {
            id: id.to_owned(),
            name: name.map(str::to_owned),
            context_window,
        };
        ResolvedBinding {
            id: "codeg-0123456789".to_owned(),
            name: "My gateway".to_owned(),
            protocol,
            base_url: base_url.to_owned(),
            api_key: "sk-secret".to_owned(),
            model: Some("m2".to_owned()),
            models: vec![
                entry("m1", Some("Model One"), Some(400_000)),
                entry("org/m3", None, None),
            ],
        }
    }

    fn limited(only: OnlyProvider<'_>, default_model: Option<&str>) -> (Limit, Value) {
        let mut env = BTreeMap::new();
        limit_env(&mut env, only, default_model);
        let text = &env[SOURCE_VAR];
        (
            serde_json::from_str(text).expect("a limit"),
            serde_json::from_str(text).expect("JSON"),
        )
    }

    fn model(provider: &str, id: &str) -> ModelRef {
        ModelRef {
            provider: provider.to_owned(),
            id: id.to_owned(),
        }
    }

    #[test]
    fn codeg_s_provider_is_defined_and_its_key_goes_alone() {
        let gateway = binding(ProviderProtocol::AnthropicMessages, "https://gw.example/ ");
        let mut env = BTreeMap::new();
        limit_env(&mut env, OnlyProvider::Model(&gateway), None);
        assert_eq!(env[KEY_VAR], "sk-secret");
        assert!(!env[SOURCE_VAR].contains("sk-secret"));
        let source: Value = serde_json::from_str(&env[SOURCE_VAR]).unwrap();
        assert_eq!(source["only"], "codeg-0123456789");
        assert_eq!(source["name"], "My gateway");
        let provider = &source["provider"];
        assert_eq!(provider["api"], "anthropic-messages");
        assert_eq!(provider["baseUrl"], "https://gw.example");
        assert_eq!(
            provider["models"][0],
            json!({"id": "m1", "name": "Model One", "contextWindow": 400_000})
        );
        // The default is offered although the provider doesn't list it.
        let ids: Vec<&str> = provider["models"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|model| model["id"].as_str())
            .collect();
        assert_eq!(ids, ["m1", "org/m3", "m2"]);
    }

    #[test]
    fn each_format_has_its_api_and_address() {
        for (protocol, base, api, url) in [
            (
                ProviderProtocol::OpenaiChat,
                "https://gw/v1",
                "openai-completions",
                "https://gw/v1",
            ),
            (
                ProviderProtocol::OpenaiResponses,
                "https://gw/v1/",
                "openai-responses",
                "https://gw/v1",
            ),
            (
                ProviderProtocol::Gemini,
                "https://gw",
                "google-generative-ai",
                "https://gw/v1beta",
            ),
        ] {
            let gateway = binding(protocol, base);
            let (_, source) = limited(OnlyProvider::Model(&gateway), None);
            assert_eq!(source["provider"]["api"], api);
            assert_eq!(source["provider"]["baseUrl"], url, "{api}");
        }
    }

    /// Pi wouldn't list the provider's models, and the user would read that it
    /// has none.
    #[test]
    fn a_missing_key_is_the_service_s_to_refuse() {
        let mut gateway = binding(ProviderProtocol::OpenaiChat, "https://gw/v1");
        gateway.api_key = String::new();
        let mut env = BTreeMap::new();
        limit_env(&mut env, OnlyProvider::Model(&gateway), None);
        assert_eq!(env[KEY_VAR], PLACEHOLDER_KEY);
    }

    #[test]
    fn one_of_pi_s_own_providers_needs_no_definition() {
        let mut env = BTreeMap::new();
        limit_env(
            &mut env,
            OnlyProvider::BuiltIn("openrouter"),
            Some("openrouter/openai/gpt-5"),
        );
        assert!(!env.contains_key(KEY_VAR));
        let (limit, source) = limited(
            OnlyProvider::BuiltIn("openrouter"),
            Some("openrouter/openai/gpt-5"),
        );
        assert_eq!(source["provider"], Value::Null);
        assert_eq!(
            limit.starts_on(None),
            Some(model("openrouter", "openai/gpt-5"))
        );
        let (bare, _) = limited(OnlyProvider::BuiltIn("openrouter"), Some("openai/gpt-5"));
        assert_eq!(bare, limit);
        let (none, _) = limited(OnlyProvider::BuiltIn("openrouter"), Some(" "));
        assert_eq!(none.starts_on(None), None);
        // Another provider's model says nothing about this one's ids yet.
        assert_eq!(none.starts_on(Some(&model("anthropic", "m1"))), None);
        let picked = model("openrouter", "m1");
        assert_eq!(limit.starts_on(Some(&picked)), Some(picked));
    }

    #[test]
    fn a_session_opens_on_the_same_model_else_the_default_else_the_first() {
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw/v1");
        let (limit, _) = limited(OnlyProvider::Model(&gateway), None);
        let own = |id: &str| Some(model("codeg-0123456789", id));
        assert_eq!(limit.starts_on(own("m1").as_ref()), own("m1"));
        // The same model at another provider, whose id may hold the maker's.
        assert_eq!(limit.starts_on(Some(&model("anthropic", "m1"))), own("m1"));
        assert_eq!(
            limit.starts_on(Some(&model("openrouter", "org/m3"))),
            own("org/m3")
        );
        assert_eq!(limit.starts_on(Some(&model("anthropic", "gone"))), own("m2"));
        assert_eq!(limit.starts_on(None), own("m2"));

        let offered = [model("codeg-0123456789", "m1"), model("codeg-0123456789", "m9")];
        // The default isn't offered: the running one, else the first.
        let running = model("codeg-0123456789", "m9");
        assert_eq!(
            limit.opens_on(None, Some(&running), &offered),
            Some(&offered[1])
        );
        assert_eq!(limit.opens_on(None, None, &offered), Some(&offered[0]));
        assert_eq!(limit.opens_on(None, Some(&running), &[]), None);
    }
}
