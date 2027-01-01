//! The settings the user named for an agent: `model=gpt-6&effort=high`, as a
//! mention's link carries them (`codeg://agent/codex?model=…`).

use std::collections::{BTreeMap, BTreeSet};

use codeg_history::acp::agent_mentions::mentioned_agents;
use codeg_protocol::agent::{Item, ItemBody, UserBlock, UserMessageSource};

use crate::acp::account_moves::drop_mode;
use crate::acp::types::{SessionConfigKindInfo, SessionConfigOptionInfo};
use crate::models::agent::AgentType;
use crate::sources::stops::own_text;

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

/// The settings the user may also name in words: none of them says what an agent
/// does without asking.
const IN_WORDS: [&str; 10] = [
    "provider",
    "model",
    "effort",
    "reasoning_effort",
    "thought_level",
    "thinking",
    "thinking_level",
    "fast",
    "fast-mode",
    "speed",
];

pub type Picks = BTreeSet<(String, String)>;

/// What the user picked for agents of `kind` in the last of their messages that
/// mentions one: `items` are their conversation's, the oldest first.
pub fn picked<'a>(items: impl Iterator<Item = &'a Item>, kind: AgentType) -> Picks {
    let wire = kind.as_wire();
    let mut last = Picks::new();
    for item in items {
        let ItemBody::UserMessage {
            source: UserMessageSource::Prompt | UserMessageSource::Steer,
            content,
            ..
        } = &item.body
        else {
            continue;
        };
        let mentions: Vec<_> = content
            .iter()
            .filter_map(|block| match block {
                UserBlock::Text { text } => own_text(text),
                UserBlock::Image { .. } => None,
            })
            .flat_map(mentioned_agents)
            .filter(|(agent, _)| *agent == wire)
            .collect();
        if !mentions.is_empty() {
            let named = mentions.into_iter().filter_map(|(_, options)| parse(&options?).ok());
            last = named.flatten().collect();
        }
    }
    last
}

/// Why `named` can't be given to an agent: what goes beyond its model is the
/// user's to pick, and isn't in `picked`.
pub fn refusal(named: &[(String, String)], picked: &Picks) -> Option<String> {
    let (key, value) = named
        .iter()
        .find(|pair| !IN_WORDS.contains(&pair.0.as_str()) && !picked.contains(*pair))?;
    Some(format!(
        "`{key}={value}` was not picked by the user. Only what they pick on the agent's mention \
         can set `{key}`: leave it out."
    ))
}

/// Whether one of `named` says what an agent of `kind` may do without asking.
pub fn names_mode(kind: AgentType, named: &[(String, String)]) -> bool {
    let mut left: BTreeMap<String, String> = named.iter().cloned().collect();
    drop_mode(kind, &mut left);
    left.len() < named.len()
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
    use codeg_protocol::agent::ItemStatus;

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

    fn said(source: UserMessageSource, text: &str) -> Item {
        Item {
            id: "u1".into(),
            turn_id: None,
            parent_id: None,
            status: ItemStatus::Completed,
            at: None,
            body: ItemBody::UserMessage {
                source,
                content: vec![UserBlock::Text {
                    text: text.to_owned(),
                }],
                op_id: None,
            },
        }
    }

    #[test]
    fn what_goes_beyond_the_model_is_the_users_to_pick() {
        let codex = |items: &[Item], raw: &str| {
            refusal(&parse(raw).unwrap(), &picked(items.iter(), AgentType::Codex))
        };
        let full = "ask [@Codex](codeg://agent/codex?mode=full-access&effort=high)";
        let by_user = [said(UserMessageSource::Prompt, full)];
        assert_eq!(codex(&by_user, "mode=full-access&effort=high"), None);
        assert_eq!(codex(&[], "model=x&effort=low&fast=true"), None);
        for raw in ["mode=auto", "mode=full-access&web=on"] {
            assert!(codex(&by_user, raw).is_some(), "{raw}");
        }

        // Not what another agent wrote, nor for an agent of another kind, nor
        // what they picked for an earlier one.
        let by_agent = [said(UserMessageSource::Collab, full)];
        assert!(codex(&by_agent, "mode=full-access").is_some());
        let claude = full.replace("agent/codex", "agent/claude_code");
        let other = [said(UserMessageSource::Prompt, &claude)];
        assert!(codex(&other, "mode=full-access").is_some());
        let again = said(UserMessageSource::Steer, "and [@Codex](codeg://agent/codex) too");
        let later = [by_user[0].clone(), again];
        assert!(codex(&later, "mode=full-access").is_some());
    }

    #[test]
    fn a_mode_is_known_by_each_agents_option() {
        let named = |raw: &str| parse(raw).unwrap();
        assert!(names_mode(AgentType::Codex, &named("model=x&mode=auto")));
        assert!(names_mode(AgentType::Copilot, &named("allow_all=on")));
        assert!(!names_mode(AgentType::Codex, &named("model=x&effort=high")));
    }
}
