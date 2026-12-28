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

use codeg_protocol::agent::ConfigOption;

use super::types::{Config, ModelSelection, SessionInfo};

/// The model option's id.
pub const MODEL_OPTION: &str = "model";
/// The reasoning level option's id.
pub const THOUGHT_OPTION: &str = "thought";
/// The mode option's id.
pub const MODE_OPTION: &str = "mode";
/// The mode that is ZCode's plan mode; the others are [`Config::mode`]'s.
pub const PLAN_MODE: &str = "plan";

/// The value a model has in its option.
pub fn model_value(model: &ModelSelection) -> String {
    format!("{}\\{}", model.provider_id, model.model_id)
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

/// The options of a session that runs on `config`.
pub fn options(_info: &SessionInfo, _config: &Config) -> Vec<ConfigOption> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_is_found_by_the_value_the_bridge_gave_it() {
        let value = "account:bigmodel-individual-coding-plan\\GLM-5.3";
        let model = model_of(value).unwrap();
        assert_eq!(model.provider_id, "account:bigmodel-individual-coding-plan");
        assert_eq!(model.model_id, "GLM-5.3");
        assert_eq!(model_value(&model), value);
        assert_eq!(model_of("GLM-5.3"), None);
    }
}
