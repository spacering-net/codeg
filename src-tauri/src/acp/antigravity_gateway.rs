//! What an Antigravity binding to a model provider holds beyond the endpoint
//! and key, and what it puts in the `agy acp` launch env.
//!
//! `agy acp` offers a reasoning level (`thought_level`) for a model only when
//! the model list holds it as `<id>-<level>` variants, and then sends the base
//! id with the level (`reasoning_effort` / `thinkingConfig.thinkingLevel`).
//! Gateways list bare ids, so the binding's model value can declare, per
//! model, the levels it takes; the launch then writes the whole list —
//! declared models as their variants, the default level first (the CLI starts
//! a session on the first one), the rest bare — to `AGY_LLM_GATEWAY_MODELS`,
//! which REPLACES the gateway's list (verified against 1.5.20).
//!
//! The model value is this JSON object; a plain string, as an earlier binding
//! stored, is just the default model.

use serde::{Deserialize, Serialize};

/// The level suffixes `agy acp` groups into a `thought_level` option, in its
/// own order (`none` and `minimal` it leaves as models of their own).
pub(crate) const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The launch env key that replaces the gateway's model list.
pub(crate) const GATEWAY_MODELS_ENV: &str = "AGY_LLM_GATEWAY_MODELS";

/// The launch env key that picks the wire format: `openai` (Chat Completions)
/// or `genai` (Gemini `generateContent`, the CLI's default).
pub(crate) const GATEWAY_WIRE_PROTOCOL_ENV: &str = "AGY_LLM_GATEWAY_WIRE_PROTOCOL";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BindingModel {
    /// `AGY_ACP_DEFAULT_MODEL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// The gateway's models as the user listed them; empty when none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelLevels>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelLevels {
    pub id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_level: Option<String>,
}

/// The binding's model value, read leniently: a plain string is the default
/// model, and anything unreadable is nothing.
pub(crate) fn parse(raw: Option<&str>) -> BindingModel {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return BindingModel::default();
    };
    if raw.starts_with('{') {
        return serde_json::from_str(raw).unwrap_or_default();
    }
    BindingModel {
        default: Some(raw.to_string()),
        models: Vec::new(),
    }
}

/// Why a model value cannot be stored, if it cannot.
pub(crate) fn validate(raw: &str) -> Result<(), String> {
    let raw = raw.trim();
    if !raw.starts_with('{') {
        return Ok(());
    }
    let value: BindingModel =
        serde_json::from_str(raw).map_err(|e| format!("Invalid Antigravity model JSON: {e}"))?;
    let mut seen = std::collections::HashSet::new();
    for model in &value.models {
        let id = model.id.trim();
        if id.is_empty() || id.contains(',') || id.chars().any(char::is_whitespace) {
            return Err(format!("Invalid Antigravity model id: {:?}", model.id));
        }
        if !seen.insert(id) {
            return Err(format!("Antigravity model {id} is listed twice"));
        }
        for level in &model.levels {
            if !LEVELS.contains(&level.as_str()) {
                return Err(format!("Unknown reasoning level {level:?} for {id}"));
            }
        }
        if let Some(level) = &model.default_level {
            if !model.levels.contains(level) {
                return Err(format!(
                    "Default reasoning level {level:?} for {id} is not one of its levels"
                ));
            }
        }
    }
    Ok(())
}

/// Where `model` (a bare id, or one of its `<id>-<level>` variants) sits
/// among `models`: the row, and the level when it names one the row declares.
fn locate<'a>(models: &[&'a ModelLevels], model: &str) -> Option<(usize, Option<&'a str>)> {
    models.iter().enumerate().find_map(|(at, row)| {
        let id = row.id.trim();
        if id == model {
            return Some((at, None));
        }
        let level = model.strip_prefix(id)?.strip_prefix('-')?;
        row.levels
            .iter()
            .find(|l| l.as_str() == level)
            .map(|l| (at, Some(l.as_str())))
    })
}

/// The `AGY_LLM_GATEWAY_MODELS` value the binding asks for: `None` unless a
/// model has a level, since the list replaces the gateway's own.
pub(crate) fn gateway_models(value: &BindingModel) -> Option<String> {
    if !value.models.iter().any(|m| !m.levels.is_empty()) {
        return None;
    }
    // The CLI opens a session on the first model listed, whatever
    // `AGY_ACP_DEFAULT_MODEL` says, so the default model leads — at the level
    // it names, when it names one of its variants.
    let default_model = value
        .default
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    let mut models: Vec<&ModelLevels> = value.models.iter().collect();
    let mut lead_level = None;
    let mut ids = Vec::new();
    if let Some(default_model) = default_model {
        match locate(&models, default_model) {
            Some((at, level)) => {
                let first = models.remove(at);
                models.insert(0, first);
                lead_level = level;
            }
            // A default with no row still has to lead, bare: leaving it out
            // would start sessions on another model.
            None => ids.push(default_model.to_string()),
        }
    }
    for (at, model) in models.into_iter().enumerate() {
        let id = model.id.trim();
        if id.is_empty() {
            continue;
        }
        let levels: Vec<&str> = LEVELS
            .iter()
            .copied()
            .filter(|level| model.levels.iter().any(|l| l == level))
            .collect();
        if levels.is_empty() {
            ids.push(id.to_string());
            continue;
        }
        // The default model's named level, else the row's default — high when
        // none is named and it has one: the CLI's own default for its Gemini
        // models, and what the panel shows (`antigravity-model-levels.tsx`).
        let first = lead_level
            .filter(|_| at == 0)
            .or(model.default_level.as_deref())
            .filter(|level| levels.contains(level))
            .unwrap_or(if levels.contains(&"high") {
                "high"
            } else {
                levels[0]
            });
        ids.push(format!("{id}-{first}"));
        for level in levels.iter().filter(|level| **level != first) {
            ids.push(format!("{id}-{level}"));
        }
    }
    Some(ids.join(","))
}

/// The wire format a binding talks: Gemini is the CLI's `genai`, everything
/// else this agent binds is OpenAI Chat Completions.
pub(crate) fn wire_protocol(
    protocol: crate::models::model_provider::ProviderProtocol,
) -> &'static str {
    match protocol {
        crate::models::model_provider::ProviderProtocol::Gemini => "genai",
        _ => "openai",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_string_is_the_default_model() {
        assert_eq!(
            parse(Some(" gemini-3.8-flash ")).default.as_deref(),
            Some("gemini-3.8-flash")
        );
        assert_eq!(parse(None), BindingModel::default());
        assert_eq!(parse(Some("{not json")), BindingModel::default());
    }

    #[test]
    fn declared_levels_become_the_whole_list_default_first() {
        let value = parse(Some(
            r#"{"default":"gemini-4-hydrogen","models":[
                {"id":"gemini-4-hydrogen","levels":["xhigh","low","high","medium"],"defaultLevel":"high"},
                {"id":"gemini-3.8-flash","levels":["low","high"]},
                {"id":"gemini-3.1-pro-preview"}
            ]}"#,
        ));
        assert_eq!(value.default.as_deref(), Some("gemini-4-hydrogen"));
        assert_eq!(
            gateway_models(&value).as_deref(),
            Some(
                "gemini-4-hydrogen-high,gemini-4-hydrogen-low,gemini-4-hydrogen-medium,\
                 gemini-4-hydrogen-xhigh,gemini-3.8-flash-high,gemini-3.8-flash-low,\
                 gemini-3.1-pro-preview"
            )
        );
    }

    /// The CLI opens on the first model listed, so the default model leads;
    /// with no level named, high leads a model's variants when it has one.
    #[test]
    fn the_default_model_and_level_lead() {
        let value = parse(Some(
            r#"{"default":"b","models":[
                {"id":"a","levels":["low","high"]},
                {"id":"b","levels":["low","medium"]}
            ]}"#,
        ));
        assert_eq!(
            gateway_models(&value).as_deref(),
            Some("b-low,b-medium,a-high,a-low")
        );

        // A default with no row of its own still leads, bare.
        let value = parse(Some(
            r#"{"default":"c","models":[{"id":"a","levels":["high"]}]}"#,
        ));
        assert_eq!(gateway_models(&value).as_deref(), Some("c,a-high"));

        // A default naming one of a row's variants leads at that level, and
        // is not listed a second time.
        let value = parse(Some(
            r#"{"default":"b-low","models":[
                {"id":"a","levels":["high"]},
                {"id":"b","levels":["low","high"],"defaultLevel":"high"}
            ]}"#,
        ));
        assert_eq!(
            gateway_models(&value).as_deref(),
            Some("b-low,b-high,a-high")
        );
    }

    #[test]
    fn no_declared_level_leaves_the_gateway_list_alone() {
        let value = parse(Some(r#"{"models":[{"id":"a"},{"id":"b"}]}"#));
        assert_eq!(gateway_models(&value), None);
        assert_eq!(gateway_models(&BindingModel::default()), None);
    }

    #[test]
    fn validation_rejects_what_the_cli_cannot_read() {
        assert!(validate("gemini-3.8-flash").is_ok());
        assert!(
            validate(r#"{"models":[{"id":"a","levels":["low","max"],"defaultLevel":"max"}]}"#)
                .is_ok()
        );
        for bad in [
            r#"{"models":[{"id":"a,b"}]}"#,
            r#"{"models":[{"id":"a b"}]}"#,
            r#"{"models":[{"id":""}]}"#,
            r#"{"models":[{"id":"a"},{"id":"a"}]}"#,
            r#"{"models":[{"id":"a","levels":["minimal"]}]}"#,
            r#"{"models":[{"id":"a","levels":["low"],"defaultLevel":"high"}]}"#,
            r#"{"models":"#,
        ] {
            assert!(validate(bad).is_err(), "{bad}");
        }
    }
}
