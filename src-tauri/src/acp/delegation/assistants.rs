//! Assistants as the delegation layer sees them: resolving the one a
//! `delegate_to_agent` call names, and the roster the companion lists in the
//! tool's schema. They are the owner's personal assistants: a call names one
//! by its uid (`bot`), or — from an old `codeg://assistant/<id>` link — by
//! the collaboration settings' assistant it was converted from
//! (`assistant_id`). A child runs on the agent the assistant's work runs on,
//! with its options, and its work's standing instructions as its brief.
//!
//! Resolved per call, never frozen at launch: an assistant created or renamed
//! while a session is open is usable from that session at once. The roster in
//! the tool description is only a hint for the delegating agent; a call by uid
//! does not depend on it. Hidden assistants, and ones whose work agent is
//! turned off, are not delegated to.

use async_trait::async_trait;

use crate::acp::delegation::types::{AgentDelegationDefaults, DelegationAssistant};
use crate::models::personal_agent_bots::BotAvatar;
use crate::models::AgentType;

pub use codeg_protocol::acp::delegation::assistants::*;

/// One of the owner's assistants as a delegation may run as it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegatableAssistant {
    /// Its row (`personal_agent.id`).
    pub id: i32,
    pub uid: String,
    pub name: String,
    /// The head of its persona: what it is for, for the delegating agent.
    pub persona: String,
    /// The agent its work runs on, with every option picked.
    pub agent_type: AgentType,
    pub agent_options: AgentDelegationDefaults,
    /// Its work's standing instructions.
    pub instructions: String,
    pub avatar: BotAvatar,
    /// The collaboration settings' assistant it was converted from: what a
    /// companion from before uids, or an old `codeg://assistant/<id>` link,
    /// names it by.
    pub legacy_id: Option<i32>,
}

/// The broker's view of the owner's assistants. A trait so the broker and
/// the listener can be tested without a database.
#[async_trait]
pub trait AssistantLookup: Send + Sync {
    /// The assistant `uid` names, if a delegation may run as it right now:
    /// it exists, is not deleted or hidden, and its work agent is on.
    async fn by_uid(&self, uid: &str) -> Option<DelegatableAssistant>;

    /// The assistant converted from the collaboration settings' assistant
    /// `legacy_id` (an old link), on the same terms.
    async fn by_legacy_id(&self, legacy_id: i32) -> Option<DelegatableAssistant>;

    /// Every assistant a delegation may run as right now, in the roster's
    /// order (the primary first).
    async fn roster(&self) -> Vec<DelegatableAssistant>;

    /// A delegation that ran as assistant `uid` came to an end: a line in
    /// its own log — who @-mentioned it, on what, how it ended — for its
    /// nightly tidy-up to learn from. Not in its conversation, and no wake
    /// of its brain (D4).
    async fn record_delegation(
        &self,
        _uid: &str,
        _child_conversation_id: i32,
        _result: &crate::acp::types::DelegationResultSummary,
    ) {
    }
}

/// No assistants at all — the default for brokers built without a database.
#[derive(Default, Clone)]
pub struct NoAssistants;

#[async_trait]
impl AssistantLookup for NoAssistants {
    async fn by_uid(&self, _uid: &str) -> Option<DelegatableAssistant> {
        None
    }

    async fn by_legacy_id(&self, _legacy_id: i32) -> Option<DelegatableAssistant> {
        None
    }

    async fn roster(&self) -> Vec<DelegatableAssistant> {
        Vec::new()
    }
}

impl From<DelegatableAssistant> for DelegationAssistant {
    fn from(a: DelegatableAssistant) -> Self {
        DelegationAssistant {
            id: a.id,
            bot_uid: Some(a.uid),
            name: a.name,
            agent_options: a.agent_options,
            instructions: a.instructions,
            avatar: Some(a.avatar),
        }
    }
}

impl From<&DelegatableAssistant> for AssistantRosterEntry {
    fn from(a: &DelegatableAssistant) -> Self {
        AssistantRosterEntry {
            id: a.legacy_id.unwrap_or(0),
            uid: a.uid.clone(),
            name: a.name.clone(),
            description: a.persona.clone(),
            agent_type: a.agent_type,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A companion from before uids names an assistant by `assistant_id`,
    /// which resolves through the collaboration settings' id it came from:
    /// it is sent only those, by that id — never a row id, which would name
    /// another assistant there.
    #[test]
    fn a_companion_from_before_uids_is_sent_only_the_assistants_it_can_name() {
        let made = |id: i32, legacy_id: Option<i32>| DelegatableAssistant {
            id,
            uid: format!("u{id}"),
            name: format!("A{id}"),
            persona: String::new(),
            agent_type: AgentType::Codex,
            agent_options: Default::default(),
            instructions: String::new(),
            avatar: BotAvatar::default_for("x"),
            legacy_id,
        };
        let roster: Vec<AssistantRosterEntry> = [made(2, None), made(7, Some(2))]
            .iter()
            .map(AssistantRosterEntry::from)
            .collect();
        assert_eq!(roster[0].id, 0, "a row id is never sent as an id");
        assert_eq!(roster[1].id, 2, "its legacy id");
        let old = roster_for_companion(roster.clone(), false);
        assert_eq!(old.len(), 1);
        assert_eq!((old[0].id, old[0].uid.as_str()), (2, "u7"));
        assert_eq!(roster_for_companion(roster, true).len(), 2);
    }

}
