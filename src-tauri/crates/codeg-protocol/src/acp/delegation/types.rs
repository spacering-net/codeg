//! What an agent names to be started, what it is started with, and what one
//! waits for the user about.
//!
//! DB ids are `i32` to match the actual `conversation.id` / `conversation.parent_id`
//! column types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::agent::AgentInstanceId;

/// Follows a source (`kind@slug`) handed to codeg-mcp in `--agent-instances`
/// that is paid by use, which its tool then says.
pub const METERED_TARGET: &str = "=metered";

/// Per-agent defaults applied to an agent that `start_agent` starts. Mirrors the
/// two knobs `ConnectionManager::spawn_agent` already accepts:
///   * `mode_id` → forwarded as `preferred_mode_id`
///   * `config_values` → forwarded as `preferred_config_values`
///
/// All fields are optional / may be empty; an absent entry means "no override —
/// use whatever the agent advertises as the default."
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDelegationDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub config_values: BTreeMap<String, String>,
}

impl AgentDelegationDefaults {
    pub fn is_empty(&self) -> bool {
        self.mode_id.is_none() && self.config_values.is_empty()
    }
}

/// One agent's entry in the `delegation.agent_defaults` setting: the options a
/// child of that agent starts with, and the source fixed for it when the call
/// names the agent alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationAgentDefaults {
    /// A source of the agent (`<agent_type>@<slug>`, or the bare
    /// `<agent_type>` for the agent's own settings); absent = picked by the
    /// rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_instance: Option<AgentInstanceId>,
    #[serde(flatten)]
    pub options: AgentDelegationDefaults,
}

impl DelegationAgentDefaults {
    pub fn is_empty(&self) -> bool {
        self.agent_instance.is_none() && self.options.is_empty()
    }
}

/// Options alone: by the rules.
impl From<AgentDelegationDefaults> for DelegationAgentDefaults {
    fn from(options: AgentDelegationDefaults) -> Self {
        Self {
            agent_instance: None,
            options,
        }
    }
}

/// The assistant a `start_agent` call targets — one of the owner's
/// personal assistants, named by its uid (`bot`) or, from an old link, by
/// the collaboration settings' assistant it was converted from
/// (`assistant_id`) — read from the database once when the call arrives and
/// kept with the child: an edit made while it works changes the next one, never
/// this one.
///
/// `agent_options` is the complete selection of the agent its work runs on.
/// It REPLACES the per-agent `agent_defaults` for this child rather than
/// layering over them — an assistant runs exactly as it was configured;
/// `instructions` are its work's standing instructions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationAssistant {
    /// The assistant's row (`personal_agent.id`).
    pub id: i32,
    /// Its uid: who the child ran as, for good.
    #[serde(default)]
    pub bot_uid: Option<String>,
    pub name: String,
    #[serde(default)]
    pub agent_options: AgentDelegationDefaults,
    #[serde(default)]
    pub instructions: String,
    /// Its face, kept with the child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<crate::models::personal_agent_bots::BotAvatar>,
}

impl DelegationAssistant {
    /// What the child row keeps of this assistant (`conversation.assistant_snapshot`).
    pub fn run_snapshot(&self) -> crate::models::AssistantRunSnapshot {
        crate::models::AssistantRunSnapshot {
            name: self.name.clone(),
            agent_options: self.agent_options.clone(),
            instructions: self.instructions.clone(),
            avatar: self.avatar.clone(),
        }
    }
}

/// What a `start_agent` call names as its target, as its arguments
/// name it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DelegationTarget {
    /// An agent instance: `kind` (the kind's default instance — every
    /// `agent_type` value from before instances) or `kind@slug` (an added
    /// one).
    Agent(AgentInstanceId),
    /// One of the owner's assistants, by uid (`bot`). Wins over everything
    /// else the call carries: the assistant decides which agent runs.
    Bot(String),
    /// An old link's assistant (`assistant_id`): the collaboration settings'
    /// assistant, now the owner's assistant converted from it. Wins over any
    /// `agent_type`.
    Assistant(i32),
}

/// Why a call's arguments name no usable target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegationTargetError {
    /// `bot` is present but not a uid. Carries the raw value.
    InvalidBot(String),
    /// `assistant_id` is present but not a positive 32-bit integer (or a
    /// string of digits). Carries the raw value, for the refusal message.
    InvalidAssistantId(String),
    /// No `bot` or `assistant_id`, and `agent_type` is not an agent instance
    /// id (`kind` or `kind@slug`): an unknown kind or a malformed slug.
    InvalidAgentType(String),
    /// Neither field is present.
    Missing,
}

/// Read the target out of `start_agent` arguments. THE one parser: the app uses
/// it to start the agent, and the companion to tell an assistant call from an
/// agent one — so the two can never disagree about which kind a call is.
///
/// `bot` first, then `assistant_id`, then `agent_type`. Either of the first
/// two decides, valid or not, unless it is null or blank (some models fill in
/// every field of a call, `""` in those they have nothing for): falling through
/// would quietly run a call meant for an assistant on a bare agent. `assistant_id`
/// may be an integer or a string of digits (some hosts stringify every
/// argument). `agent_type` names an agent instance: `kind` for the kind's
/// default (so every value from before instances still parses as what it
/// meant) or `kind@slug` for an added one, `custom:<id>` kinds included.
pub fn delegation_target_from_args(
    args: &serde_json::Value,
) -> Result<DelegationTarget, DelegationTargetError> {
    let given = |key: &str| {
        args.get(key).filter(|value| match value {
            serde_json::Value::Null => false,
            serde_json::Value::String(text) => !text.trim().is_empty(),
            _ => true,
        })
    };
    match given("bot") {
        None => {}
        Some(serde_json::Value::String(raw)) if bot_uid_ok(raw.trim()) => {
            return Ok(DelegationTarget::Bot(raw.trim().to_string()));
        }
        Some(serde_json::Value::String(raw)) => {
            return Err(DelegationTargetError::InvalidBot(raw.clone()));
        }
        Some(other) => return Err(DelegationTargetError::InvalidBot(other.to_string())),
    }
    match given("assistant_id") {
        None => {}
        Some(raw) => return assistant_id_from_value(raw).map(DelegationTarget::Assistant),
    }
    match given("agent_type") {
        None => Err(DelegationTargetError::Missing),
        Some(serde_json::Value::String(raw)) => raw
            .parse::<AgentInstanceId>()
            .map(DelegationTarget::Agent)
            .map_err(|_| DelegationTargetError::InvalidAgentType(raw.clone())),
        Some(other) => Err(DelegationTargetError::InvalidAgentType(other.to_string())),
    }
}

/// An assistant's uid as codeg writes one (`[0-9a-z]`, at most 64): what a
/// `bot` argument may be.
fn bot_uid_ok(uid: &str) -> bool {
    !uid.is_empty()
        && uid.len() <= 64
        && uid
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-' || b == b'_')
}

fn assistant_id_from_value(raw: &serde_json::Value) -> Result<i32, DelegationTargetError> {
    let parsed = match raw {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(s) => {
            let s = s.trim();
            if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
                s.parse::<i64>().ok()
            } else {
                None
            }
        }
        _ => None,
    };
    parsed
        .filter(|id| *id >= 1)
        .and_then(|id| i32::try_from(id).ok())
        .ok_or_else(|| {
            DelegationTargetError::InvalidAssistantId(match raw {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
        })
}

/// What a session is parked on until the USER decides: materially different
/// from working, and not to be told apart from the outside otherwise (#447).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedKind {
    /// `session/request_permission` — allow/deny a tool call.
    Permission,
    /// `ask_user_question` — a multiple-choice question.
    Question,
    /// Plan-mode approval (Grok's `exit_plan_mode` and friends).
    PlanApproval,
}

/// The blocking prompt itself: what kind, and a short label for the thing that
/// needs a decision (a tool title, the first question, the plan's heading).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedOn {
    pub kind: BlockedKind,
    /// Stable id of the blocking request.
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[cfg(test)]
mod target_tests {
    use super::*;
    use crate::models::AgentType;
    use serde_json::json;

    #[test]
    fn an_assistant_id_wins_over_any_agent_type() {
        assert_eq!(
            delegation_target_from_args(&json!({"assistant_id": 3, "agent_type": "codex"})),
            Ok(DelegationTarget::Assistant(3))
        );
        assert_eq!(
            delegation_target_from_args(&json!({"assistant_id": " 12 ", "agent_type": "nonsense"})),
            Ok(DelegationTarget::Assistant(12))
        );
    }

    #[test]
    fn a_present_but_invalid_assistant_id_never_falls_back_to_the_agent() {
        for bad in [json!(0), json!(-1), json!(1.5), json!("abc"), json!("3a"), json!(true), json!(3_000_000_000_i64)] {
            assert!(
                matches!(
                    delegation_target_from_args(&json!({"assistant_id": bad, "agent_type": "codex"})),
                    Err(DelegationTargetError::InvalidAssistantId(_))
                ),
                "{bad} must not resolve"
            );
        }
    }

    #[test]
    fn what_is_left_blank_was_left_out() {
        for blank in [json!(""), json!("  "), json!(null)] {
            assert_eq!(
                delegation_target_from_args(
                    &json!({"bot": blank, "assistant_id": blank, "agent_type": "codex"})
                ),
                Ok(default_of(AgentType::Codex))
            );
            assert_eq!(
                delegation_target_from_args(&json!({"bot": blank, "agent_type": blank})),
                Err(DelegationTargetError::Missing)
            );
        }
    }

    fn default_of(kind: AgentType) -> DelegationTarget {
        DelegationTarget::Agent(AgentInstanceId::default_for(kind))
    }

    #[test]
    fn without_an_assistant_the_agent_type_decides() {
        assert_eq!(
            delegation_target_from_args(&json!({"agent_type": "codex", "assistant_id": null})),
            Ok(default_of(AgentType::Codex))
        );
        assert_eq!(
            delegation_target_from_args(&json!({"agent_type": "custom:goose"})),
            Ok(default_of(AgentType::custom("goose").unwrap()))
        );
        assert_eq!(
            delegation_target_from_args(&json!({"agent_type": "nope"})),
            Err(DelegationTargetError::InvalidAgentType("nope".into()))
        );
        assert_eq!(
            delegation_target_from_args(&json!({"task": "x"})),
            Err(DelegationTargetError::Missing)
        );
    }

    /// Every `agent_type` value from before instances is a plain kind, and it
    /// still means what it meant: that kind's default instance.
    #[test]
    fn old_plain_values_parse_as_the_default_instance() {
        for kind in crate::models::agent::BUILTIN_AGENT_TYPES {
            let raw = kind.as_wire().into_owned();
            let Ok(DelegationTarget::Agent(id)) =
                delegation_target_from_args(&json!({ "agent_type": raw }))
            else {
                panic!("{raw} must parse as an agent");
            };
            assert!(id.is_default(), "{raw}");
            assert_eq!(id.kind(), *kind, "{raw}");
        }
    }

    #[test]
    fn an_added_instance_round_trips() {
        for raw in ["codex@work", "claude_code@personal-2", "custom:goose@alt"] {
            let Ok(DelegationTarget::Agent(id)) =
                delegation_target_from_args(&json!({ "agent_type": raw }))
            else {
                panic!("{raw} must parse as an agent");
            };
            assert!(!id.is_default(), "{raw}");
            assert_eq!(id.to_string(), raw);
        }
        assert_eq!(
            delegation_target_from_args(&json!({"agent_type": "codex@work"})),
            Ok(DelegationTarget::Agent(
                AgentInstanceId::new(AgentType::Codex, "work").unwrap()
            ))
        );
    }

    #[test]
    fn invalid_instance_forms_are_refused() {
        for raw in [
            "codex@",
            "codex@Work",
            "codex@-a",
            "codex@a b",
            "codex@a@b",
            "nope@work",
            "@work",
            "custom:@alt",
            "custom:../x@alt",
        ] {
            assert_eq!(
                delegation_target_from_args(&json!({ "agent_type": raw })),
                Err(DelegationTargetError::InvalidAgentType(raw.into())),
                "{raw} must be refused"
            );
        }
        // Not a string at all.
        assert!(matches!(
            delegation_target_from_args(&json!({"agent_type": 3})),
            Err(DelegationTargetError::InvalidAgentType(_))
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry of options alone names no source, and is written as it always
    /// was.
    #[test]
    fn delegation_defaults_name_a_source_beside_the_options() {
        let old = serde_json::json!({
            "mode_id": "auto",
            "config_values": { "model": "gpt-5.5" }
        });
        let read: DelegationAgentDefaults = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(read.agent_instance, None);
        assert_eq!(read.options.mode_id.as_deref(), Some("auto"));
        assert_eq!(serde_json::to_value(&read).unwrap(), old);

        // The bare kind is a source too: the agent's own settings.
        for source in ["codex@work", "codex"] {
            let fixed = serde_json::json!({ "agent_instance": source });
            let read: DelegationAgentDefaults = serde_json::from_value(fixed.clone()).unwrap();
            assert!(read.options.is_empty());
            assert!(!read.is_empty(), "a source alone is a default worth keeping");
            assert_eq!(read.agent_instance, Some(source.parse().unwrap()));
            assert_eq!(serde_json::to_value(&read).unwrap(), fixed);
        }

        assert!(DelegationAgentDefaults::default().is_empty());
        assert!(serde_json::from_value::<DelegationAgentDefaults>(
            serde_json::json!({ "agent_instance": "codex@No Slug" })
        )
        .is_err());
    }
}
