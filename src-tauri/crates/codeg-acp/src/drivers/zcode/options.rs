//! zcode driver: `options`. The model, how hard it thinks, and the mode.
//!
//! - The ids and the values are those the `zcode-acp` bridge had, so what a user
//!   saved goes on being theirs: a model is `<provider>\<model>`
//!   ([`model_value`]), and [`PLAN_MODE`] is one of the modes.
//! - A model without reasoning levels has none to choose.
//! - What a session runs on is in its state ([`Config`]), what there is to choose
//!   from in its [`SessionInfo`]. A change is a command
//!   (`switchModelConfig`, `switchCollaborationMode`), and holds from the next
//!   turn on.
//! - A launch for one of Codeg's model providers has that provider's models and
//!   no others: a session that opens on another model gets one of them.

use std::collections::BTreeMap;

use codeg_protocol::agent::{
    ConfigChoice, ConfigOption, InitialOption, InitialOptionOutcome, InitialOptionResult,
    OptionApply, OptionCategory, OptionKind, OptionValue, ValueSource,
};

use super::account::Limit;
use super::types::{
    Command, Config, ModelInfo, ModelSelection, ReasoningLevel, SessionConfig, SessionInfo,
};

/// The model option's id.
pub const MODEL_OPTION: &str = "model";
/// The reasoning level option's id.
pub const THOUGHT_OPTION: &str = "thought";
/// The mode option's id.
pub const MODE_OPTION: &str = "mode";
/// The mode that is ZCode's plan mode; the others are [`Config::mode`]'s.
pub const PLAN_MODE: &str = "plan";

/// The modes, by value and name.
const MODES: [(&str, &str); 5] = [
    (PLAN_MODE, "Plan"),
    ("build", "Build"),
    ("edit", "Edit"),
    ("guarded", "Guarded"),
    ("yolo", "Yolo"),
];

/// The value a model has in its option.
pub fn model_value(model: &ModelSelection) -> String {
    value_of(&model.provider_id, &model.model_id)
}

fn value_of(provider: &str, model: &str) -> String {
    format!("{provider}\\{model}")
}

/// The model a value of the option names.
pub fn model_of(value: &str) -> Option<ModelSelection> {
    let (provider, model) = value.split_once('\\')?;
    Some(ModelSelection {
        provider_id: provider.to_owned(),
        model_id: model.to_owned(),
        options: None,
    })
}

/// The mode a session with `config` is in, as the option has it.
fn mode_of(config: &Config) -> &str {
    match config.plan_enabled {
        true => PLAN_MODE,
        false => &config.mode,
    }
}

/// The models a session can run on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catalog {
    models: Vec<ModelInfo>,
    /// The provider the launch is limited to.
    limit: Option<Limit>,
}

impl Catalog {
    /// Those `info` has, as far as the launch may use them.
    pub fn of(info: &SessionInfo, limit: Option<&Limit>) -> Self {
        let mut models = info.settings.model.available.clone();
        if let Some(limit) = limit {
            models.retain(|model| model.reference.provider_id == limit.provider);
        }
        Self {
            models,
            limit: limit.cloned(),
        }
    }

    fn model(&self, provider: &str, model: &str) -> Option<&ModelInfo> {
        self.models.iter().find(|info| {
            info.reference.provider_id == provider && info.reference.model_id == model
        })
    }

    /// The model `value` names, when it is offered: for a launch that is limited to
    /// a provider also the one that goes by the same name there.
    fn named(&self, value: &str) -> Option<&ModelInfo> {
        let wanted = model_of(value)?;
        let there = |limit: &Limit| self.model(&limit.provider, &wanted.model_id);
        self.model(&wanted.provider_id, &wanted.model_id)
            .or_else(|| self.limit.as_ref().and_then(there))
    }

    /// The one the source has a session start on.
    fn default(&self) -> Option<&ModelInfo> {
        let limit = self.limit.as_ref();
        let chosen = limit.and_then(|limit| {
            let model = limit.model.as_deref()?;
            self.model(&limit.provider, model)
        });
        chosen.or_else(|| self.models.first())
    }
}

/// The reasoning levels of `model`: none when it has no choice of them.
fn levels(model: &ModelInfo) -> &[ReasoningLevel] {
    model.reasoning.as_ref().map_or(&[], |reasoning| reasoning.levels.as_slice())
}

/// The level `model` runs at: `wanted` when it has that, or else its own default,
/// which is also ZCode's word for it when the model doesn't say.
fn level(model: &ModelInfo, wanted: &str) -> String {
    let its = |level: &&ReasoningLevel| level.value == wanted;
    let its = levels(model).iter().find(its).map(|level| level.value.clone());
    let default = || model.reasoning.as_ref()?.default_level.clone();
    its.or_else(default).unwrap_or_default()
}

/// What a new session is asked for: what the user chose (`initial`), as far as that
/// is known before there is one. [`opens_on`] sees to the rest.
pub fn creates(initial: &[InitialOption], limit: Option<&Limit>) -> SessionConfig {
    let saved = chosen(initial, MODEL_OPTION).and_then(model_of);
    let model_selection = match limit {
        None => saved,
        Some(limit) => {
            let has = |id: &&str| limit.models.iter().any(|model| model.id == *id);
            let saved = saved.as_ref().map(|model| model.model_id.as_str()).filter(has);
            let first = || limit.models.first().map(|model| model.id.as_str());
            let model = saved.or(limit.model.as_deref()).or_else(first);
            model.map(|model| ModelSelection {
                provider_id: limit.provider.clone(),
                model_id: model.to_owned(),
                options: None,
            })
        }
    };
    let mode = chosen(initial, MODE_OPTION).filter(|mode| is_mode(mode));
    SessionConfig {
        model_selection,
        mode: mode.filter(|mode| *mode != PLAN_MODE).map(str::to_owned),
        plan_enabled: (mode == Some(PLAN_MODE)).then_some(true),
    }
}

/// What a session that has `now` is to run on: what the user chose (`initial`), as
/// far as that is offered, else what it has, else the source's default. An error
/// says why there is no model to run on.
pub fn opens_on(
    catalog: &Catalog,
    now: &Config,
    initial: &[InitialOption],
) -> Result<Config, String> {
    let mut wanted = now.clone();
    let saved = chosen(initial, MODEL_OPTION).and_then(|model| catalog.named(model));
    let has = || catalog.model(&now.provider, &now.model);
    match (saved.or_else(has).or_else(|| catalog.default()), &catalog.limit) {
        (Some(model), _) => {
            let thought = chosen(initial, THOUGHT_OPTION);
            set_model(&mut wanted, model, thought.unwrap_or(&now.thought));
        }
        (None, Some(limit)) => {
            return Err(format!(
                "ZCode has none of {}'s models. Add one to the provider in Settings",
                limit.name
            ));
        }
        // ZCode says what is missing when it is asked something.
        (None, None) => {}
    }
    if let Some(mode) = chosen(initial, MODE_OPTION).filter(|mode| is_mode(mode)) {
        set_mode(&mut wanted, mode);
    }
    Ok(wanted)
}

fn is_mode(mode: &str) -> bool {
    MODES.iter().any(|(value, _)| *value == mode)
}

fn set_model(config: &mut Config, model: &ModelInfo, thought: &str) {
    config.provider = model.reference.provider_id.clone();
    config.model = model.reference.model_id.clone();
    config.thought = level(model, thought);
    config.thought_levels = levels(model).iter().map(|level| level.value.clone()).collect();
}

fn set_mode(config: &mut Config, mode: &str) {
    config.plan_enabled = mode == PLAN_MODE;
    if !config.plan_enabled {
        config.mode = mode.to_owned();
    }
}

/// What a session with `now` runs on once its option `id` is `value`, or why it
/// can't be. `None` for an option ZCode doesn't have.
pub fn change(
    catalog: &Catalog,
    now: &Config,
    id: &str,
    value: &str,
) -> Option<Result<Config, String>> {
    let mut wanted = now.clone();
    let changed = match id {
        MODEL_OPTION => match model_of(value)
            .and_then(|model| catalog.model(&model.provider_id, &model.model_id))
        {
            Some(model) => {
                set_model(&mut wanted, model, &now.thought);
                Ok(())
            }
            None => Err(format!("ZCode offers no model {value} here")),
        },
        THOUGHT_OPTION => match now.thought_levels.iter().any(|level| level == value) {
            true => {
                wanted.thought = value.to_owned();
                Ok(())
            }
            false => Err(format!("The model has no thought level {value}")),
        },
        MODE_OPTION if is_mode(value) => {
            set_mode(&mut wanted, value);
            Ok(())
        }
        MODE_OPTION => Err(format!("ZCode has no mode {value}")),
        _ => return None,
    };
    Some(changed.map(|()| wanted))
}

/// What a session with `now` runs on, as the choices another one opens with.
pub fn kept(now: &Config) -> Vec<InitialOption> {
    let option = |id: &str, value: String| InitialOption {
        id: id.to_owned(),
        value: OptionValue::String(value),
    };
    vec![
        option(MODEL_OPTION, value_of(&now.provider, &now.model)),
        option(THOUGHT_OPTION, now.thought.clone()),
        option(MODE_OPTION, mode_of(now).to_owned()),
    ]
}

/// Whether a session with `now` runs on what `wanted` says.
pub fn runs_on(now: &Config, wanted: &Config) -> bool {
    commands(now, wanted).is_empty()
}

/// The commands that change a session from `now` to `wanted`.
pub fn commands(now: &Config, wanted: &Config) -> Vec<Command> {
    let model = |config: &Config| (config.provider.clone(), config.model.clone());
    let mut commands = Vec::new();
    // Without a level it takes the model's own.
    let other_level = !wanted.thought.is_empty() && wanted.thought != now.thought;
    if model(now) != model(wanted) || other_level {
        commands.push(Command::SwitchModelConfig {
            provider: wanted.provider.clone(),
            model: wanted.model.clone(),
            thought: wanted.thought.clone(),
        });
    }
    if mode_of(now) != mode_of(wanted) {
        commands.push(Command::SwitchCollaborationMode {
            mode: mode_of(wanted).to_owned(),
        });
    }
    commands
}

/// What became of the options a session opened with, given what it runs on.
pub fn outcomes(
    initial: &[InitialOption],
    catalog: &Catalog,
    config: &Config,
) -> Vec<InitialOptionResult> {
    let runs_on = |value: &str| {
        let named = catalog.named(value).map(|model| &model.reference);
        named.is_some_and(|model| {
            model.provider_id == config.provider && model.model_id == config.model
        })
    };
    let outcome = |option: &InitialOption| {
        let took_effect = match (option.id.as_str(), &option.value) {
            (MODEL_OPTION, OptionValue::String(value)) => runs_on(value),
            (THOUGHT_OPTION, OptionValue::String(value)) => config.thought == *value,
            (MODE_OPTION, OptionValue::String(value)) => mode_of(config) == value,
            _ => false,
        };
        InitialOptionResult {
            id: option.id.clone(),
            outcome: match took_effect {
                true => InitialOptionOutcome::Confirmed,
                false => InitialOptionOutcome::NotExecuted,
            },
        }
    };
    initial.iter().map(outcome).collect()
}

/// The text the option `id` is to open with.
fn chosen<'a>(initial: &'a [InitialOption], id: &str) -> Option<&'a str> {
    let option = initial.iter().find(|option| option.id == id)?;
    match &option.value {
        OptionValue::String(value) => Some(value),
        OptionValue::Bool(_) => None,
    }
}

/// The options of a session that runs on `config`.
pub fn options(catalog: &Catalog, config: &Config) -> Vec<ConfigOption> {
    let current = (!config.model.is_empty()).then(|| value_of(&config.provider, &config.model));
    let mut options = vec![select(
        MODEL_OPTION,
        "Model",
        OptionCategory::Model,
        current,
        models(catalog, config),
    )];
    options.extend(thought(catalog, config));
    let modes = MODES.iter().map(|(value, name)| choice(value, name));
    options.push(select(
        MODE_OPTION,
        "Mode",
        OptionCategory::Mode,
        Some(mode_of(config).to_owned()).filter(|mode| !mode.is_empty()),
        modes.collect(),
    ));
    options
}

/// The models offered, and the one in use when it isn't among them. Their
/// provider's name goes along when there are several.
fn models(catalog: &Catalog, config: &Config) -> Vec<ConfigChoice> {
    let mut providers = catalog.models.iter().map(|model| &model.reference.provider_id);
    let first = providers.next();
    let is_one = providers.all(|provider| Some(provider) == first);
    let is_gone = !config.model.is_empty()
        && catalog.model(&config.provider, &config.model).is_none();
    let gone = is_gone.then(|| ConfigChoice {
        model_id: Some(config.model.clone()),
        ..choice(&value_of(&config.provider, &config.model), &config.model)
    });
    let offered = catalog.models.iter().map(|model| {
        let name = match is_one || model.provider_label.is_empty() {
            true => model.label.clone(),
            false => format!("{} / {}", model.provider_label, model.label),
        };
        ConfigChoice {
            model_id: Some(model.reference.model_id.clone()),
            context_window: model.context_window.filter(|window| *window > 0),
            ..choice(&model_value(&model.reference), &name)
        }
    });
    gone.into_iter().chain(offered).collect()
}

/// The reasoning levels there are to choose from; `None` for a model without any.
fn thought(catalog: &Catalog, config: &Config) -> Option<ConfigOption> {
    let info = catalog.model(&config.provider, &config.model);
    let named = info.map(levels).unwrap_or_default();
    let choices: Vec<ConfigChoice> = match named.is_empty() {
        true => config.thought_levels.iter().map(|level| choice(level, level)).collect(),
        false => named.iter().map(|level| choice(&level.value, &level.label)).collect(),
    };
    if choices.is_empty() {
        return None;
    }
    let with_levels = catalog.models.iter().filter(|model| !levels(model).is_empty());
    let model_levels = with_levels.map(|model| {
        let its = levels(model).iter().map(|level| level.value.clone());
        (model_value(&model.reference), its.collect())
    });
    let current = Some(config.thought.clone()).filter(|level| !level.is_empty());
    Some(ConfigOption {
        model_levels: model_levels.collect(),
        ..select(
            THOUGHT_OPTION,
            "Thought Level",
            OptionCategory::ThoughtLevel,
            current,
            choices,
        )
    })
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
    use crate::models::model_provider::ProviderModelEntry;

    /// The models `a\big`, with two levels, and `a\small` and `b\big` without any.
    fn info() -> SessionInfo {
        let model = |provider: &str, model: &str, reasoning: Value| {
            json!({
                "ref": { "providerId": provider, "modelId": model },
                "label": model.to_uppercase(), "providerLabel": provider.to_uppercase(),
                "contextWindow": 1000, "reasoning": reasoning,
            })
        };
        let levels = json!({
            "levels": [{ "value": "low", "label": "Low" }, { "value": "max", "label": "Max" }],
            "defaultLevel": "max",
        });
        serde_json::from_value(json!({
            "settings": { "model": { "available": [
                model("a", "big", levels),
                model("a", "small", Value::Null),
                model("b", "big", Value::Null),
            ] } },
        }))
        .unwrap()
    }

    fn limit(provider: &str, model: Option<&str>, models: &[&str]) -> Limit {
        let entry = |id: &&str| ProviderModelEntry {
            id: (*id).to_owned(),
            name: None,
            context_window: None,
        };
        Limit {
            provider: provider.to_owned(),
            name: "My provider".to_owned(),
            api: "openai-responses".to_owned(),
            base_url: "https://example.invalid/v1".to_owned(),
            model: model.map(str::to_owned),
            models: models.iter().map(entry).collect(),
        }
    }

    fn config(provider: &str, model: &str, thought: &str, mode: &str) -> Config {
        let thought_levels = match (provider, model) {
            ("a", "big") => vec!["low".to_owned(), "max".to_owned()],
            _ => Vec::new(),
        };
        Config {
            provider: provider.to_owned(),
            model: model.to_owned(),
            thought: thought.to_owned(),
            thought_levels,
            mode: mode.to_owned(),
            plan_enabled: false,
        }
    }

    fn initial(options: &[(&str, &str)]) -> Vec<InitialOption> {
        let option = |(id, value): &(&str, &str)| InitialOption {
            id: (*id).to_owned(),
            value: OptionValue::String((*value).to_owned()),
        };
        options.iter().map(option).collect()
    }

    #[test]
    fn a_model_is_found_by_the_value_the_bridge_gave_it() {
        let value = "account:bigmodel-individual-coding-plan\\GLM-5.3";
        let model = model_of(value).unwrap();
        assert_eq!(model.provider_id, "account:bigmodel-individual-coding-plan");
        assert_eq!(model.model_id, "GLM-5.3");
        assert_eq!(model_value(&model), value);
        assert_eq!(model_of("GLM-5.3"), None);
    }

    #[test]
    fn a_session_opens_on_what_the_user_chose() {
        let catalog = Catalog::of(&info(), None);
        let now = config("b", "big", "", "build");
        let options = initial(&[("model", "a\\big"), ("thought", "low"), ("mode", "plan")]);
        let wanted = opens_on(&catalog, &now, &options).unwrap();
        let expected = Config {
            plan_enabled: true,
            ..config("a", "big", "low", "build")
        };
        assert_eq!(wanted, expected);
        let switches = commands(&now, &wanted);
        let model = Command::SwitchModelConfig {
            provider: "a".to_owned(),
            model: "big".to_owned(),
            thought: "low".to_owned(),
        };
        let mode = Command::SwitchCollaborationMode {
            mode: PLAN_MODE.to_owned(),
        };
        assert_eq!(switches, [model, mode]);
        assert!(runs_on(&wanted, &wanted));
        let outcomes = outcomes(&options, &catalog, &wanted);
        let confirmed = |result: &InitialOptionResult| {
            result.outcome == InitialOptionOutcome::Confirmed
        };
        assert!(outcomes.iter().all(confirmed), "{outcomes:?}");
    }

    #[test]
    fn what_the_source_does_not_offer_is_not_run_on() {
        // The model saved is gone, and so are its level and its mode.
        let options = initial(&[("model", "c\\huge"), ("thought", "high"), ("mode", "auto")]);
        let catalog = Catalog::of(&info(), None);
        let now = config("a", "big", "max", "yolo");
        assert_eq!(opens_on(&catalog, &now, &options), Ok(now.clone()));
        let result = outcomes(&options, &catalog, &now);
        let not_executed = |result: &InitialOptionResult| {
            result.outcome == InitialOptionOutcome::NotExecuted
        };
        assert!(result.iter().all(not_executed), "{result:?}");

        // The session's own, too: it runs on the source's default.
        let gone = config("c", "huge", "high", "yolo");
        let wanted = opens_on(&catalog, &gone, &options).unwrap();
        assert_eq!(wanted, config("a", "big", "max", "yolo"));
    }

    #[test]
    fn a_launch_for_one_provider_runs_on_its_models_alone() {
        let limit = limit("a", Some("small"), &["big", "small"]);
        let catalog = Catalog::of(&info(), Some(&limit));
        // The same model, at the provider the launch is for.
        let elsewhere = initial(&[("model", "b\\big")]);
        let now = config("b", "big", "", "build");
        let wanted = opens_on(&catalog, &now, &elsewhere).unwrap();
        assert_eq!(wanted, config("a", "big", "max", "build"));
        let result = outcomes(&elsewhere, &catalog, &wanted);
        assert_eq!(result[0].outcome, InitialOptionOutcome::Confirmed);
        // Nothing of the user's that fits: what the source starts on.
        let wanted = opens_on(&catalog, &now, &[]).unwrap();
        assert_eq!(wanted, config("a", "small", "", "build"));

        let refused = change(&catalog, &wanted, "model", "b\\big");
        assert!(refused.is_some_and(|change| change.is_err()));
        let none = Catalog::of(&SessionInfo::default(), Some(&limit));
        let why = opens_on(&none, &now, &[]).unwrap_err();
        assert!(why.contains("My provider"), "{why}");
        // Without a limit ZCode says for itself what is missing.
        let none = Catalog::of(&SessionInfo::default(), None);
        assert_eq!(opens_on(&none, &now, &[]), Ok(now));
    }

    #[test]
    fn a_new_session_is_asked_for_with_what_is_known_before() {
        let options = initial(&[("model", "b\\big"), ("mode", "guarded")]);
        let own = creates(&options, None);
        assert_eq!(own.model_selection, model_of("b\\big"));
        assert_eq!(own.mode.as_deref(), Some("guarded"));
        assert_eq!(own.plan_enabled, None);

        let other = limit("a", Some("small"), &["big", "small"]);
        let limited = creates(&options, Some(&other));
        assert_eq!(limited.model_selection, model_of("a\\big"));
        let plan = creates(&initial(&[("mode", "plan")]), Some(&other));
        assert_eq!(plan.model_selection, model_of("a\\small"));
        assert_eq!((plan.mode, plan.plan_enabled), (None, Some(true)));
        let first = creates(&[], Some(&limit("a", None, &["big"])));
        assert_eq!(first.model_selection, model_of("a\\big"));
        assert_eq!(creates(&[], None), SessionConfig::default());
    }

    #[test]
    fn a_change_keeps_what_it_is_not_about() {
        let catalog = Catalog::of(&info(), None);
        let now = config("a", "big", "low", "build");
        let changed = |id: &str, value: &str| change(&catalog, &now, id, value).unwrap();
        assert_eq!(changed("model", "a\\big"), Ok(now.clone()));
        assert_eq!(changed("model", "b\\big"), Ok(config("b", "big", "", "build")));
        assert_eq!(changed("thought", "max"), Ok(config("a", "big", "max", "build")));
        assert!(changed("thought", "high").is_err());
        assert!(changed("model", "GLM-5.3").is_err());
        assert!(changed("mode", "auto").is_err());
        assert_eq!(change(&catalog, &now, "speed", "fast"), None);

        // Out of plan mode, into the mode that is chosen.
        let planning = changed("mode", "plan").unwrap();
        assert_eq!(mode_of(&planning), PLAN_MODE);
        let back = change(&catalog, &planning, "mode", "edit").unwrap().unwrap();
        let edit = Command::SwitchCollaborationMode {
            mode: "edit".to_owned(),
        };
        assert_eq!(commands(&planning, &back), [edit]);
    }

    #[test]
    fn the_options_show_what_there_is_and_what_runs() {
        let catalog = Catalog::of(&info(), None);
        let of = |config: &Config| options(&catalog, config);
        let shown = of(&config("a", "big", "low", "build"));
        let ids: Vec<&str> = shown.iter().map(|option| option.id.as_str()).collect();
        assert_eq!(ids, ["model", "thought", "mode"]);
        let OptionKind::Select { value, choices } = &shown[0].kind else {
            panic!("{shown:?}");
        };
        assert_eq!(value.as_deref(), Some("a\\big"));
        let names: Vec<&str> = choices.iter().map(|choice| choice.name.as_str()).collect();
        assert_eq!(names, ["A / BIG", "A / SMALL", "B / BIG"]);
        assert_eq!(choices[0].context_window, Some(1000));
        let levels = BTreeMap::from([(
            "a\\big".to_owned(),
            vec!["low".to_owned(), "max".to_owned()],
        )]);
        assert_eq!(shown[1].model_levels, levels);

        // One that isn't offered any more is there for as long as it runs.
        let shown = of(&config("c", "huge", "", "build"));
        assert_eq!(shown.len(), 2, "it has no levels");
        let OptionKind::Select { value, choices } = &shown[0].kind else {
            panic!("{shown:?}");
        };
        assert_eq!(value.as_deref(), Some("c\\huge"));
        assert_eq!(choices[0].value, "c\\huge");
    }
}
