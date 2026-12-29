//! opencode driver: `options`. The model, its effort, and the mode.
//!
//! - The ids and the values are those of OpenCode's own ACP server, so what a
//!   user saved goes on being theirs: a model is `<provider>/<model>`, an
//!   effort is one of its variants or [`DEFAULT_EFFORT`], a mode is an agent
//!   that isn't a sub-agent.
//! - A model without variants has no effort to choose.
//! - A change goes to the session at once (`select_model`, `select_agent`) and
//!   holds from the next model call on, so every option is `live`.
//! - What there is comes and changes with the folder's plugins: it is read
//!   again when `model.updated`, `provider.updated` or `agent.updated` says so.
//! - A launch for one source runs on that source's provider alone
//!   (`acp::opencode_source`): a session that opens on another model gets one of
//!   its own set, and is refused when there is none.
//! - A session whose model the folder doesn't offer, such as one that ran on a
//!   source's provider before, opens on what a new session would.
//! - A session is always given the model and the mode it opens on, defaults too:
//!   without them it would run on whatever is the folder's default when a turn
//!   starts, which may no longer be what the options show.

use std::collections::BTreeMap;

use codeg_protocol::agent::{
    ConfigChoice, ConfigOption, InitialOption, InitialOptionOutcome, InitialOptionResult,
    OptionApply, OptionCategory, OptionKind, OptionValue, ValueSource,
};

use super::client::{ApiResult, OpenCodeApi};
use super::types::{AgentInfo, AgentMode, LocationRef, ModelInfo, ModelRef, ProviderInfo};
use crate::acp::opencode_source::{Limit, NO_MODELS};

/// The model option's id.
pub const MODEL_OPTION: &str = "model";
/// The effort option's id.
pub const EFFORT_OPTION: &str = "effort";
/// The mode option's id.
pub const MODE_OPTION: &str = "mode";
/// The effort a model takes when none is asked for.
pub const DEFAULT_EFFORT: &str = "default";

/// What a folder offers to choose from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catalog {
    /// For their names.
    pub providers: Vec<ProviderInfo>,
    /// The models a session can run on.
    pub models: Vec<ModelInfo>,
    /// The one a session without a model runs on.
    pub default_model: Option<ModelRef>,
    /// The agents that are modes, a new session's first.
    pub modes: Vec<AgentInfo>,
}

impl Catalog {
    /// What the folder `at` offers now. It may offer more once its plugins are
    /// loaded ([`OpenCodeApi::plugins`]).
    pub async fn read(api: &dyn OpenCodeApi, at: &LocationRef) -> ApiResult<Self> {
        let mut models = api.models(at).await?;
        models.retain(|model| model.enabled && model.is_chat());
        models.sort_by_cached_key(|model| (model.provider_id.clone(), model.name.to_lowercase()));
        let mut modes = api.agents(at).await?;
        modes.retain(|agent| agent.mode != AgentMode::Subagent && !agent.hidden);
        let default_model = api.default_model(at).await?;
        let mut catalog = Self {
            providers: api.providers(at).await?,
            models,
            default_model: None,
            modes,
        };
        catalog.default_model = default_model
            .map(|model| model.reference())
            .filter(|model| catalog.model(model).is_some())
            .or_else(|| catalog.models.first().map(ModelInfo::reference));
        Ok(catalog)
    }

    /// The model `wanted` names, whatever its effort.
    pub fn model(&self, wanted: &ModelRef) -> Option<&ModelInfo> {
        self.models
            .iter()
            .find(|model| model.provider_id == wanted.provider_id && model.id == wanted.id)
    }

    /// How many tokens fit into `model`'s context, when that is known.
    pub fn context_window(&self, model: &ModelRef) -> Option<u64> {
        let window = self.model(model)?.limit.context;
        (window > 0).then_some(window)
    }

    /// The model an option value names: `<provider>/<model>`, or with an effort
    /// behind it.
    fn named(&self, value: &str) -> Option<ModelRef> {
        let exact = ModelRef::parse(value).filter(|model| self.model(model).is_some());
        exact.or_else(|| {
            let (model, effort) = value.rsplit_once('/')?;
            let mut model = ModelRef::parse(model)?;
            self.has_effort(&model, effort).then(|| {
                model.variant = Some(effort.to_owned());
                model
            })
        })
    }

    /// The models offered, as the option names them.
    fn values(&self) -> Vec<String> {
        self.models.iter().map(|model| model.reference().value()).collect()
    }

    fn has_effort(&self, model: &ModelRef, effort: &str) -> bool {
        self.model(model)
            .is_some_and(|model| model.variants.iter().any(|variant| variant.id == effort))
    }

    fn mode(&self, id: &str) -> Option<&AgentInfo> {
        self.modes.iter().find(|mode| mode.id == id)
    }
}

/// What a session runs on: `None` is the folder's default. One that is open has
/// no model only where the folder offered none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// The variant is the effort.
    pub model: Option<ModelRef>,
    pub agent: Option<String>,
}

/// What changing an option asks of OpenCode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Model(ModelRef),
    Agent(String),
}

/// The change that sets the option `id` to `value`, or why it can't be, such as
/// for a model the launch is not to run on. `None` for an option OpenCode
/// doesn't have.
pub fn change(
    catalog: &Catalog,
    selection: &Selection,
    id: &str,
    value: &str,
    limit: Option<&Limit>,
) -> Option<Result<Change, String>> {
    let change = match id {
        MODEL_OPTION => catalog
            .named(value)
            .map(|mut model| {
                // Choosing the model it runs on already isn't choosing another
                // effort.
                let same = |now: &&ModelRef| now.value() == model.value();
                let now = selection.model.as_ref().filter(same);
                if model.variant.is_none() {
                    model.variant = now.and_then(|now| now.variant.clone());
                }
                Change::Model(model)
            })
            .ok_or_else(|| format!("OpenCode offers no model {value} here")),
        EFFORT_OPTION => selection
            .model
            .as_ref()
            .filter(|model| value == DEFAULT_EFFORT || catalog.has_effort(model, value))
            .map(|model| {
                Change::Model(ModelRef {
                    variant: Some(value.to_owned()),
                    ..model.clone()
                })
            })
            .ok_or_else(|| format!("The model has no effort {value}")),
        MODE_OPTION => catalog
            .mode(value)
            .map(|mode| Change::Agent(mode.id.clone()))
            .ok_or_else(|| format!("OpenCode has no mode {value} here")),
        _ => return None,
    };
    let refusal = |change: &Change| match (limit, change) {
        (Some(limit), Change::Model(model)) => {
            let offered = catalog.values();
            let offered: Vec<&str> = offered.iter().map(String::as_str).collect();
            (!limit.allows(&model.value(), &offered)).then(|| limit.no_model())
        }
        _ => None,
    };
    Some(change.and_then(|change| match refusal(&change) {
        Some(why) => Err(why),
        None => Ok(change),
    }))
}

/// What a session opens on: what the user chose (`initial`), else what the
/// session `has`, either as far as the folder has it, else the folder's
/// defaults. A launch limited to one provider runs on that one's models only. An
/// error says why there is no model to run on.
pub fn opens_on(
    catalog: &Catalog,
    has: &Selection,
    initial: &[InitialOption],
    limit: Option<&Limit>,
) -> Result<Selection, String> {
    let mode = chosen(initial, MODE_OPTION)
        .and_then(|mode| catalog.mode(mode))
        .map(|mode| mode.id.clone());
    let agent = mode
        .or_else(|| has.agent.clone())
        .or_else(|| catalog.modes.first().map(|mode| mode.id.clone()));
    // A mode may have a model of its own, for a session that has none.
    let modes_own = || catalog.mode(agent.as_deref()?)?.model.clone();
    let is_offered = |model: &ModelRef| catalog.model(model).is_some();
    let own = has
        .model
        .clone()
        .filter(is_offered)
        .or_else(|| modes_own().filter(is_offered))
        .or_else(|| catalog.default_model.clone());
    let saved = chosen(initial, MODEL_OPTION);
    let wanted = match limit {
        Some(limit) => {
            let reported = has.model.as_ref().or(own.as_ref()).map(ModelRef::value);
            let offered = catalog.values();
            let offered: Vec<&str> = offered.iter().map(String::as_str).collect();
            let model = limit
                .model_of(saved, reported.as_deref(), &offered)
                .ok_or_else(|| limit.no_model())?;
            catalog.named(&model)
        }
        None => saved.and_then(|model| catalog.named(model)),
    };
    let mut model = match (wanted, own) {
        // The same model: with the effort it has.
        (Some(wanted), Some(own)) if wanted.variant.is_none() && wanted.value() == own.value() => {
            own
        }
        (Some(wanted), _) => wanted,
        (None, Some(own)) => own,
        (None, None) => return Err(NO_MODELS.to_owned()),
    };
    if let Some(effort) = chosen(initial, EFFORT_OPTION) {
        if effort == DEFAULT_EFFORT || catalog.has_effort(&model, effort) {
            model.variant = Some(effort.to_owned());
        }
    }
    Ok(Selection {
        model: Some(model),
        agent,
    })
}

/// Whether the folder doesn't offer the model the session `has`, and nobody
/// chose one it does.
pub fn lacks_its_model(catalog: &Catalog, has: &Selection, initial: &[InitialOption]) -> bool {
    let picked = chosen(initial, MODEL_OPTION).and_then(|model| catalog.named(model));
    let own = has.model.as_ref().filter(|_| picked.is_none());
    own.is_some_and(|model| catalog.model(model).is_none())
}

/// What became of the options a session opened with, given what it runs on.
pub fn outcomes(
    initial: &[InitialOption],
    selection: &Selection,
    limited: bool,
) -> Vec<InitialOptionResult> {
    let model = selection.model.as_ref();
    let runs_on = |value: &str| {
        model.is_some_and(|model| {
            // The model asked for, at the provider this launch is limited to.
            let elsewhere = || value.split_once('/').is_some_and(|(_, id)| id == model.id);
            value == model.value() || (limited && elsewhere())
        })
    };
    let effort = model.map(effort_of);
    initial
        .iter()
        .map(|option| {
            let took_effect = match (option.id.as_str(), &option.value) {
                (MODEL_OPTION, OptionValue::String(value)) => runs_on(value),
                (EFFORT_OPTION, OptionValue::String(value)) => effort == Some(value.as_str()),
                (MODE_OPTION, OptionValue::String(value)) => {
                    selection.agent.as_deref() == Some(value.as_str())
                }
                _ => false,
            };
            InitialOptionResult {
                id: option.id.clone(),
                outcome: match took_effect {
                    true => InitialOptionOutcome::Confirmed,
                    false => InitialOptionOutcome::NotExecuted,
                },
            }
        })
        .collect()
}

/// The text the option `id` is to open with.
fn chosen<'a>(initial: &'a [InitialOption], id: &str) -> Option<&'a str> {
    let option = initial.iter().find(|option| option.id == id)?;
    match &option.value {
        OptionValue::String(value) => Some(value),
        OptionValue::Bool(_) => None,
    }
}

/// The effort `model` runs at, as the option names it.
pub fn effort_of(model: &ModelRef) -> &str {
    model.variant.as_deref().unwrap_or(DEFAULT_EFFORT)
}

/// The options of a session that runs on `selection`.
pub fn options(catalog: &Catalog, selection: &Selection) -> Vec<ConfigOption> {
    let model = selection.model.as_ref().or(catalog.default_model.as_ref());
    let agent = selection.agent.as_deref();
    let mode = agent.or_else(|| catalog.modes.first().map(|mode| mode.id.as_str()));
    let mut options = vec![select(
        MODEL_OPTION,
        "Model",
        OptionCategory::Model,
        model.map(ModelRef::value),
        models(catalog, model),
    )];
    if let Some(model) = model {
        options.extend(effort(catalog, model));
    }
    if !catalog.modes.is_empty() {
        let choices = catalog.modes.iter().map(|mode| ConfigChoice {
            description: mode.description.clone().filter(|text| !text.is_empty()),
            ..choice(&mode.id, &mode.name)
        });
        options.push(select(
            MODE_OPTION,
            "Session Mode",
            OptionCategory::Mode,
            mode.map(str::to_owned),
            choices.collect(),
        ));
    }
    options
}

/// The models offered, and the one in effect when it isn't among them.
fn models(catalog: &Catalog, current: Option<&ModelRef>) -> Vec<ConfigChoice> {
    let provider = |id: &str| {
        let known = catalog.providers.iter().find(|provider| provider.id == id);
        known.map_or(id, |provider| provider.name.as_str()).to_owned()
    };
    let gone = current
        .filter(|model| catalog.model(model).is_none())
        .map(|model| ConfigChoice {
            model_id: Some(model.id.clone()),
            ..choice(&model.value(), &format!("{} / {}", provider(&model.provider_id), model.id))
        });
    let offered = catalog.models.iter().map(|model| {
        let name = format!("{} / {}", provider(&model.provider_id), model.name);
        let reference = model.reference();
        ConfigChoice {
            model_id: Some(model.id.clone()),
            context_window: catalog.context_window(&reference),
            ..choice(&reference.value(), &name)
        }
    });
    gone.into_iter().chain(offered).collect()
}

/// The efforts `model` offers: none for a model without variants.
fn effort(catalog: &Catalog, model: &ModelRef) -> Option<ConfigOption> {
    let efforts = |model: &ModelInfo| {
        let mut efforts: Vec<String> = Vec::new();
        let variants = model.variants.iter().map(|variant| variant.id.as_str());
        for effort in variants.chain([DEFAULT_EFFORT]) {
            if !efforts.iter().any(|known| known == effort) {
                efforts.push(effort.to_owned());
            }
        }
        efforts
    };
    let info = catalog.model(model).filter(|model| !model.variants.is_empty())?;
    let efforts_here = efforts(info);
    let current = efforts_here
        .iter()
        .find(|effort| effort.as_str() == effort_of(model))
        .map_or(DEFAULT_EFFORT, String::as_str);
    let choices = efforts_here.iter().map(|effort| choice(effort, &effort_name(effort)));
    let levels = catalog
        .models
        .iter()
        .filter(|model| !model.variants.is_empty())
        .map(|model| (model.reference().value(), efforts(model)));
    Some(ConfigOption {
        description: Some("Available effort levels for this model".to_owned()),
        model_levels: levels.collect(),
        ..select(
            EFFORT_OPTION,
            "Effort",
            OptionCategory::ThoughtLevel,
            Some(current.to_owned()),
            choices.collect(),
        )
    })
}

/// `extra_high` as `Extra High`.
fn effort_name(effort: &str) -> String {
    let word = |word: &str| {
        let mut chars = word.chars();
        let first = chars.next().map(|first| first.to_uppercase().to_string());
        first.unwrap_or_default() + chars.as_str()
    };
    let words: Vec<String> = effort.split(['_', '-']).map(word).collect();
    words.join(" ")
}

fn choice(value: &str, name: &str) -> ConfigChoice {
    ConfigChoice {
        value: value.to_owned(),
        name: name.to_owned(),
        description: None,
        model_id: None,
        context_window: None,
    }
}

fn select(
    id: &str,
    name: &str,
    category: OptionCategory,
    value: Option<String>,
    choices: Vec<ConfigChoice>,
) -> ConfigOption {
    ConfigOption {
        id: id.to_owned(),
        name: name.to_owned(),
        description: None,
        category,
        kind: OptionKind::Select { value, choices },
        apply: OptionApply::Live,
        recommended: None,
        pending: None,
        value_source: ValueSource::Applied,
        disabled_reason: None,
        model_levels: BTreeMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::drivers::opencode::scripted::ScriptedApi;

    fn model(id: &str, more: Value) -> Value {
        let mut model = json!({ "id": id, "providerID": "p", "name": id });
        for (key, value) in more.as_object().into_iter().flatten() {
            model[key.as_str()] = value.clone();
        }
        model
    }

    #[tokio::test]
    async fn only_what_a_session_can_run_on_is_offered() {
        let api = ScriptedApi::new();
        let models = json!([
            model("off", json!({ "enabled": false })),
            model("painter", json!({ "type": "image" })),
            model("a", json!({})),
            model("b", json!({ "type": "chat" })),
        ]);
        api.answer("models", models.clone());
        api.answer("default_model", model("b", json!({})));
        api.answer(
            "agents",
            json!([
                { "id": "build", "name": "Build", "mode": "primary" },
                { "id": "explore", "name": "Explore", "mode": "subagent" },
                { "id": "title", "name": "Title", "mode": "primary", "hidden": true },
                { "id": "own", "name": "Own", "mode": "all" },
            ]),
        );

        let at = LocationRef::new("/project");
        let catalog = Catalog::read(&api, &at).await.unwrap();
        let ids: Vec<&str> = catalog.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        let modes: Vec<&str> = catalog.modes.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(modes, ["build", "own"]);
        assert_eq!(catalog.default_model, ModelRef::parse("p/b"));

        // A default that isn't offered gives way to the first model that is.
        api.answer("models", models);
        api.answer("default_model", model("off", json!({})));
        let catalog = Catalog::read(&api, &at).await.unwrap();
        assert_eq!(catalog.default_model, ModelRef::parse("p/a"));
    }

    /// Two providers, one of whose models has efforts, and two modes.
    fn catalog() -> Catalog {
        let model = |value: Value| serde_json::from_value::<ModelInfo>(value).unwrap();
        let mode = |value: Value| serde_json::from_value::<AgentInfo>(value).unwrap();
        Catalog {
            providers: serde_json::from_value(json!([{ "id": "openai", "name": "OpenAI" }]))
                .unwrap(),
            models: vec![
                model(json!({
                    "id": "org/m1", "providerID": "gw", "name": "M1",
                    "limit": { "context": 400_000 },
                })),
                model(json!({
                    "id": "gpt", "providerID": "openai", "name": "GPT",
                    "variants": [{ "id": "low" }, { "id": "extra_high" }],
                })),
            ],
            default_model: ModelRef::parse("openai/gpt"),
            modes: vec![
                mode(json!({ "id": "build", "name": "Build", "mode": "primary" })),
                mode(json!({
                    "id": "plan", "name": "Plan", "mode": "primary", "description": "Think",
                    "model": { "providerID": "gw", "id": "org/m1" },
                })),
            ],
        }
    }

    fn on(model: &str, effort: Option<&str>, agent: &str) -> Selection {
        let model = ModelRef::parse(model).map(|model| ModelRef {
            variant: effort.map(str::to_owned),
            ..model
        });
        Selection {
            model,
            agent: Some(agent.to_owned()),
        }
    }

    fn initial(options: &[(&str, &str)]) -> Vec<InitialOption> {
        let option = |(id, value): &(&str, &str)| InitialOption {
            id: (*id).to_owned(),
            value: OptionValue::String((*value).to_owned()),
        };
        options.iter().map(option).collect()
    }

    fn values(option: &ConfigOption) -> (Option<&str>, Vec<(&str, &str)>) {
        let OptionKind::Select { value, choices } = &option.kind else {
            panic!("not a list: {option:?}");
        };
        let choices = choices.iter().map(|c| (c.value.as_str(), c.name.as_str()));
        (value.as_deref(), choices.collect())
    }

    #[test]
    fn the_options_are_those_of_opencodes_own_acp_server() {
        let offered = options(&catalog(), &on("openai/gpt", Some("low"), "plan"));
        let ids: Vec<&str> = offered.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(ids, ["model", "effort", "mode"]);
        assert_eq!(
            values(&offered[0]),
            (Some("openai/gpt"), vec![("gw/org/m1", "gw / M1"), ("openai/gpt", "OpenAI / GPT")])
        );
        let efforts = [("low", "Low"), ("extra_high", "Extra High"), ("default", "Default")];
        assert_eq!(values(&offered[1]), (Some("low"), efforts.to_vec()));
        assert_eq!(offered[1].model_levels.len(), 1);
        assert_eq!(offered[1].model_levels["openai/gpt"], ["low", "extra_high", "default"]);
        let modes = [("build", "Build"), ("plan", "Plan")];
        assert_eq!(values(&offered[2]), (Some("plan"), modes.to_vec()));

        // Without variants there is no effort; one that is gone is the default.
        let plain = options(&catalog(), &on("gw/org/m1", None, "build"));
        assert_eq!(plain.len(), 2);
        let other = options(&catalog(), &on("openai/gpt", Some("max"), "build"));
        assert_eq!(values(&other[1]).0, Some("default"));
    }

    #[test]
    fn a_model_that_isnt_offered_any_more_is_still_shown_as_the_one_in_effect() {
        let shown = options(&catalog(), &on("old/m0", None, "build"));
        let (value, choices) = values(&shown[0]);
        assert_eq!((value, choices[0]), (Some("old/m0"), ("old/m0", "old / m0")));
        assert_eq!(choices.len(), 3);
    }

    #[test]
    fn a_change_keeps_the_effort_only_with_the_same_model() {
        let (catalog, now) = (catalog(), on("openai/gpt", Some("low"), "build"));
        let set = |id: &str, value: &str| change(&catalog, &now, id, value, None);
        let model = |value: &str, effort: Option<&str>| {
            Some(Ok(Change::Model(on(value, effort, "").model.unwrap())))
        };
        assert_eq!(set("model", "openai/gpt"), model("openai/gpt", Some("low")));
        assert_eq!(set("model", "gw/org/m1"), model("gw/org/m1", None));
        assert_eq!(set("model", "openai/gpt/extra_high"), model("openai/gpt", Some("extra_high")));
        assert_eq!(set("effort", "default"), model("openai/gpt", Some("default")));
        assert_eq!(set("mode", "plan"), Some(Ok(Change::Agent("plan".to_owned()))));
        for (id, value) in [("model", "openai/none"), ("effort", "max"), ("mode", "explore")] {
            assert!(matches!(set(id, value), Some(Err(_))), "{id} {value}");
        }
        assert_eq!(set("theme", "dark"), None);
    }

    #[test]
    fn a_session_opens_on_what_the_user_chose_else_on_what_it_has() {
        let catalog = catalog();
        let opens = |has: &Selection, options: &[(&str, &str)]| {
            opens_on(&catalog, has, &initial(options), None).unwrap()
        };
        let new = Selection::default();
        assert_eq!(opens(&new, &[]), on("openai/gpt", None, "build"));
        // The mode's own model, unless the user chose one.
        assert_eq!(opens(&new, &[("mode", "plan")]), on("gw/org/m1", None, "plan"));
        let chosen = [("mode", "plan"), ("model", "openai/gpt"), ("effort", "low")];
        let selection = opens(&new, &chosen);
        assert_eq!(selection, on("openai/gpt", Some("low"), "plan"));
        let results = outcomes(&initial(&chosen), &selection, false);
        assert!(results.iter().all(|r| r.outcome == InitialOptionOutcome::Confirmed));

        let has = on("openai/gpt", Some("extra_high"), "plan");
        assert_eq!(opens(&has, &[]), has);
        assert_eq!(opens(&has, &[("model", "openai/gpt")]), has, "with its effort");

        // What the folder doesn't have is left out, and said to be.
        let gone = [("model", "old/m0"), ("effort", "max"), ("mode", "own")];
        assert_eq!(opens(&has, &gone), has);
        let results = outcomes(&initial(&gone), &has, false);
        assert!(results.iter().all(|r| r.outcome == InitialOptionOutcome::NotExecuted));
    }

    #[test]
    fn a_session_whose_model_isnt_offered_opens_on_what_a_new_one_would() {
        let catalog = catalog();
        let saved = [("model", "codeg-1/org/m1")];
        for (has, new) in [
            (on("codeg-1/org/m1", Some("low"), "build"), on("openai/gpt", None, "build")),
            // The mode has a model of its own.
            (on("codeg-1/org/m1", None, "plan"), on("gw/org/m1", None, "plan")),
        ] {
            assert!(lacks_its_model(&catalog, &has, &[]));
            for saved in [&[][..], &saved[..]] {
                let saved = initial(saved);
                let opened = opens_on(&catalog, &has, &saved, None).unwrap();
                assert_eq!(opened, new);
                for result in outcomes(&saved, &opened, false) {
                    assert_eq!(result.outcome, InitialOptionOutcome::NotExecuted);
                }
            }
        }

        // The user chose another, or it is there.
        let has = on("codeg-1/org/m1", None, "build");
        let chosen = initial(&[("model", "gw/org/m1")]);
        assert!(!lacks_its_model(&catalog, &has, &chosen));
        let opened = opens_on(&catalog, &has, &chosen, None).unwrap();
        assert_eq!(opened, on("gw/org/m1", None, "build"));
        assert!(!lacks_its_model(&catalog, &on("gw/org/m1", None, "build"), &[]));
        assert!(!lacks_its_model(&catalog, &Selection::default(), &[]));

        // Nothing is offered: the one it had is none to run on either.
        let refused = opens_on(&Catalog::default(), &has, &[], None);
        assert_eq!(refused, Err(NO_MODELS.to_owned()));
    }

    /// A launch that runs on `provider` alone.
    fn limit(provider: &str) -> Limit {
        let limit = json!({
            "provider": provider, "name": "My gateway", "built_in": false, "model": null,
        });
        let env = BTreeMap::from([("CODEG_OPENCODE_LIMIT".to_owned(), limit.to_string())]);
        Limit::of(&env, false).expect("a limit")
    }

    #[test]
    fn a_limited_launch_changes_to_models_of_its_provider_only() {
        let (catalog, now) = (catalog(), on("gw/org/m1", None, "build"));
        let limit = limit("gw");
        let set = |id: &str, value: &str| change(&catalog, &now, id, value, Some(&limit));
        assert!(matches!(set("model", "gw/org/m1"), Some(Ok(_))));
        assert!(matches!(set("mode", "plan"), Some(Ok(_))));
        let refused = set("model", "openai/gpt").unwrap().unwrap_err();
        assert!(refused.contains("My gateway"), "{refused}");
    }

    #[test]
    fn a_limited_launch_opens_on_a_model_of_its_provider_or_not_at_all() {
        let has = on("openai/gpt", Some("low"), "build");
        let saved = initial(&[("model", "other/org/m1")]);
        let opened = opens_on(&catalog(), &has, &saved, Some(&limit("gw"))).unwrap();
        assert_eq!(opened, on("gw/org/m1", None, "build"));
        assert_eq!(
            outcomes(&saved, &opened, true)[0].outcome,
            InitialOptionOutcome::Confirmed,
            "the same model, at this provider"
        );

        // The model it was on, though the other provider isn't there.
        let mut offered = catalog();
        let mini = ModelInfo {
            id: "mini".to_owned(),
            ..offered.models[1].clone()
        };
        offered.models.insert(0, mini);
        offered.default_model = None;
        let has = on("codeg-1/gpt", None, "build");
        let opened = opens_on(&offered, &has, &[], Some(&limit("openai"))).unwrap();
        assert_eq!(opened, on("openai/gpt", None, "build"));

        let refused = opens_on(&catalog(), &has, &saved, Some(&limit("codeg-1"))).unwrap_err();
        assert!(refused.contains("My gateway"), "{refused}");
    }

    #[test]
    fn there_is_no_session_without_a_model() {
        let nothing = Catalog::default();
        let refused = opens_on(&nothing, &Selection::default(), &[], None);
        assert_eq!(refused, Err(NO_MODELS.to_owned()));
    }
}
