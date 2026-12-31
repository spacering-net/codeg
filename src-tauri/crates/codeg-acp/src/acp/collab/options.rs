//! The settings the user named for an agent: `model=gpt-6&effort=high`, as a
//! mention's link carries them (`codeg://agent/codex?model=…`).

use std::collections::BTreeMap;

use crate::acp::account_moves::drop_mode;
use crate::acp::types::{SessionConfigKindInfo, SessionConfigOptionInfo};
use crate::models::agent::AgentType;

/// The options `raw` names, decoded, in the order they are to be set: what the
/// others are offered for comes first.
pub fn parse(raw: &str) -> Result<Vec<(String, String)>, String> {
    let decode = |text: &str| {
        urlencoding::decode(&text.replace('+', "%20"))
            .map(|text| text.trim().to_owned())
            .map_err(|_| format!("`options` is not readable: {raw}"))
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in raw.trim().trim_start_matches('?').split('&') {
        if pair.trim().is_empty() {
            continue;
        }
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| format!("`options` must read like `model=…&effort=…`, not: {raw}"))?;
        let (key, value) = (decode(key)?, decode(value)?);
        if key.is_empty() || value.is_empty() {
            return Err(format!("`options` names an empty setting: {raw}"));
        }
        out.retain(|(known, _)| *known != key);
        out.push((key, value));
    }
    out.sort_by_key(|(key, _)| match key.as_str() {
        "provider" => 0,
        "model" => 1,
        _ => 2,
    });
    Ok(out)
}

/// Why `named` can't be given to an agent of `kind`: what it may do without
/// asking isn't for another agent to say.
pub fn refusal(kind: AgentType, named: &[(String, String)]) -> Option<String> {
    let mut left: BTreeMap<String, String> = named.iter().cloned().collect();
    drop_mode(kind, &mut left);
    let asks = ["mode", "permission_mode", "approval_policy", "sandbox"];
    let mode = named
        .iter()
        .find(|(key, _)| !left.contains_key(key) || asks.contains(&key.as_str()))?;
    Some(format!(
        "`{}` can't be set with `options`: what an agent may do without asking follows this \
         conversation and the user's settings.",
        mode.0
    ))
}

/// The option of `offered` that `key` means: the one of that id, or of that
/// kind (`model`, `effort`).
pub fn find<'a>(
    offered: &'a [SessionConfigOptionInfo],
    key: &str,
) -> Option<&'a SessionConfigOptionInfo> {
    let category = match key {
        "model" => Some("model"),
        "effort" | "reasoning_effort" | "thought_level" => Some("thought_level"),
        _ => None,
    };
    let by_id = offered.iter().find(|option| option.id == key);
    by_id.or_else(|| {
        let category = category?;
        offered
            .iter()
            .find(|option| option.category.as_deref() == Some(category))
    })
}

pub fn holds(option: &SessionConfigOptionInfo, value: &str) -> bool {
    match &option.kind {
        SessionConfigKindInfo::Select(select) => select.current_value == value,
        SessionConfigKindInfo::Boolean(boolean) => value == boolean.current_value.to_string(),
    }
}

/// What `option` can be set to.
pub fn values(option: &SessionConfigOptionInfo) -> Vec<String> {
    match &option.kind {
        SessionConfigKindInfo::Select(select) => select
            .options
            .iter()
            .map(|choice| choice.value.clone())
            .chain(
                select
                    .groups
                    .iter()
                    .flat_map(|group| group.options.iter().map(|choice| choice.value.clone())),
            )
            .collect(),
        SessionConfigKindInfo::Boolean(_) => vec!["true".to_owned(), "false".to_owned()],
    }
}

/// How many values an agent is told of.
const TOLD: usize = 40;

/// Why the agent isn't started: it doesn't offer what was named.
pub fn not_offered(
    offered: &[SessionConfigOptionInfo],
    key: &str,
    value: &str,
) -> String {
    let Some(option) = find(offered, key) else {
        let ids: Vec<&str> = offered.iter().map(|option| option.id.as_str()).collect();
        return format!(
            "it has no setting `{key}`. It has: {}.",
            if ids.is_empty() { "none".to_owned() } else { ids.join(", ") }
        );
    };
    let all = values(option);
    let mut told: Vec<&str> = all.iter().take(TOLD).map(String::as_str).collect();
    if all.len() > TOLD {
        told.push("…");
    }
    format!(
        "`{value}` is not available there for `{key}`. Available: {}.",
        told.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_comes_first_and_values_are_decoded() {
        assert_eq!(
            parse("effort=high&model=openai%2Fgpt-6&fast=true").unwrap(),
            [
                ("model".to_owned(), "openai/gpt-6".to_owned()),
                ("effort".to_owned(), "high".to_owned()),
                ("fast".to_owned(), "true".to_owned()),
            ]
        );
        assert_eq!(parse("").unwrap(), []);
        assert!(parse("gpt-6").is_err());
        assert!(parse("model=").is_err());
    }

    #[test]
    fn what_an_agent_may_do_unasked_is_not_an_option() {
        let named = |raw: &str| parse(raw).unwrap();
        for raw in ["mode=bypassPermissions", "model=x&permission_mode=full", "sandbox=off"] {
            assert!(refusal(AgentType::ClaudeCode, &named(raw)).is_some(), "{raw}");
        }
        assert_eq!(refusal(AgentType::Codex, &named("model=x&effort=high")), None);
    }
}
