//! What a saved thing (an automation, an assistant, a board task, a chat
//! sender, a setting) says it runs on: an agent, and at most one source fixed
//! for it.

use std::fmt;
use std::str::FromStr;

use codeg_protocol::agent::{AgentInstanceId, InstanceIdError};

use crate::db::service::agent_instance_service::OWN_SLUG;
use crate::models::agent::AgentType;

/// An agent, on the source fixed for it or on one picked by the rules when a
/// run starts.
///
/// Two stored forms. A table with an account column keeps NULL for "by the
/// rules" and the id, the bare kind too, for a fixed one ([`Self::of_columns`],
/// [`Self::instance_column`]). Where one text is all there is, the bare kind
/// is "by the rules", as it was before an agent had several sources, and
/// `<kind>@own` is the kind's own settings (`Display`, `FromStr`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPick {
    pub agent: AgentType,
    /// One of `agent`'s; `None` = by the rules.
    pub fixed: Option<AgentInstanceId>,
}

impl AgentPick {
    /// `agent` on `fixed`; a source of another agent is not one it can run on,
    /// so that one is by the rules.
    pub fn new(agent: AgentType, fixed: Option<AgentInstanceId>) -> Self {
        Self {
            agent,
            fixed: fixed.filter(|id| id.kind() == agent),
        }
    }

    pub fn by_rules(agent: AgentType) -> Self {
        Self { agent, fixed: None }
    }

    /// The pick of an agent column and the account column beside it. An id
    /// that does not parse is by the rules; `None` when codeg does not know
    /// the agent.
    pub fn of_columns(agent_type: &str, instance: Option<&str>) -> Option<Self> {
        let agent = AgentType::from_wire(agent_type)?;
        Some(Self::new(agent, instance.and_then(|id| id.parse().ok())))
    }

    /// What the account column stores.
    pub fn instance_column(&self) -> Option<String> {
        self.fixed.as_ref().map(ToString::to_string)
    }
}

impl fmt::Display for AgentPick {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.fixed {
            None => f.write_str(&self.agent.as_wire()),
            Some(id) if id.is_default() => write!(f, "{}@{OWN_SLUG}", self.agent.as_wire()),
            Some(id) => write!(f, "{id}"),
        }
    }
}

impl FromStr for AgentPick {
    type Err = InstanceIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let id: AgentInstanceId = s.parse()?;
        let agent = id.kind();
        let fixed = match id.slug() {
            None => None,
            Some(OWN_SLUG) => Some(AgentInstanceId::default_for(agent)),
            Some(_) => Some(id),
        };
        Ok(Self { agent, fixed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> AgentInstanceId {
        s.parse().unwrap()
    }

    /// The account column: NULL is by the rules, the bare kind is fixed to the
    /// agent's own settings.
    #[test]
    fn an_account_column_says_by_the_rules_or_which_source() {
        let by_rules = AgentPick::of_columns("codex", None).unwrap();
        assert_eq!(by_rules, AgentPick::by_rules(AgentType::Codex));
        assert_eq!(by_rules.instance_column(), None);

        for stored in ["codex", "codex@work"] {
            let pick = AgentPick::of_columns("codex", Some(stored)).unwrap();
            assert_eq!(pick.fixed, Some(id(stored)));
            assert_eq!(pick.instance_column().as_deref(), Some(stored));
        }
    }

    /// A source of another agent, or a text that is no id, fixes nothing; an
    /// agent codeg does not know is no pick at all.
    #[test]
    fn an_account_column_that_does_not_fit_fixes_nothing() {
        for stored in ["claude_code@work", "codex@", "nope"] {
            assert_eq!(
                AgentPick::of_columns("codex", Some(stored)),
                Some(AgentPick::by_rules(AgentType::Codex)),
                "{stored}"
            );
        }
        assert_eq!(AgentPick::of_columns("nope", Some("codex")), None);
    }

    /// The one-text form: the bare kind is by the rules, so the kind's own
    /// settings need a name.
    #[test]
    fn the_text_form_round_trips() {
        for (text, fixed) in [
            ("codex", None),
            ("codex@own", Some("codex")),
            ("codex@work", Some("codex@work")),
        ] {
            let pick: AgentPick = text.parse().unwrap();
            assert_eq!(pick.agent, AgentType::Codex);
            assert_eq!(pick.fixed, fixed.map(id), "{text}");
            assert_eq!(pick.to_string(), text);
        }
        assert!("nope".parse::<AgentPick>().is_err());
        assert!("codex@".parse::<AgentPick>().is_err());
    }
}
