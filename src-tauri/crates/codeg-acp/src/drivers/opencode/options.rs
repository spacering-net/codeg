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

use codeg_protocol::agent::ConfigOption;

use super::client::{ApiResult, OpenCodeApi};
use super::types::{AgentInfo, AgentMode, LocationRef, ModelInfo, ModelRef, ProviderInfo};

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
}

/// What a session runs on: `None` is the folder's default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// The variant is the effort.
    pub model: Option<ModelRef>,
    pub agent: Option<String>,
}

/// The options of a session that runs on `selection`.
pub fn options(_catalog: &Catalog, _selection: &Selection) -> Vec<ConfigOption> {
    Vec::new()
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
}
