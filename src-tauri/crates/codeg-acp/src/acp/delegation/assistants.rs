//! Assistants as the delegation layer sees them: resolving the one a
//! `start_agent` call names. They are the owner's personal assistants: a call
//! names one by its uid (`bot:<uid>`), or — from an old
//! `codeg://assistant/<id>` link — by the collaboration settings' assistant it
//! was converted from (`assistant:<id>`). A child runs on the agent the
//! assistant's work runs on, with its options, and its work's standing
//! instructions as its brief.
//!
//! No agent is told of them ahead of time: a mention says whom to name, and a
//! call that names nobody hears who there is. Hidden assistants, and ones
//! whose work agent is turned off, are not delegated to.

use async_trait::async_trait;
use codeg_protocol::agent::AgentInstanceId;

use crate::acp::delegation::types::{AgentDelegationDefaults, DelegationAssistant};
use crate::models::personal_agent_bots::BotAvatar;
use crate::models::{AgentPick, AgentType};

/// One of the owner's assistants as a delegation may run as it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegatableAssistant {
    /// Its row (`personal_agent.id`).
    pub id: i32,
    pub uid: String,
    pub name: String,
    /// The agent its work runs on, with every option picked.
    pub agent_type: AgentType,
    /// The source of `agent_type` fixed for its work, the bare kind for the
    /// agent's own settings; `None` = by the rules. A delegation that runs as
    /// this assistant runs on a fixed one, and is refused while it is gone.
    pub agent_instance: Option<AgentInstanceId>,
    pub agent_options: AgentDelegationDefaults,
    /// Its work's standing instructions.
    pub instructions: String,
    pub avatar: BotAvatar,
    /// The collaboration settings' assistant it was converted from: what an old
    /// `codeg://assistant/<id>` link names it by.
    pub legacy_id: Option<i32>,
}

impl DelegatableAssistant {
    /// What its work runs on; a source of another agent is by the rules.
    pub fn pick(&self) -> AgentPick {
        AgentPick::new(self.agent_type, self.agent_instance.clone())
    }
}

/// The owner's assistants as agents may start them. A trait, for the personal
/// agent's crate is above this one.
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

    /// What an agent that ran as assistant `uid` was asked for came to an end,
    /// with `completed` as its reply or, `None`, without it: a line in its own
    /// log — who @-mentioned it, on what, how it ended — for its nightly
    /// tidy-up to learn from. Not in its conversation, and no wake
    /// of its brain (D4).
    async fn record_delegation(
        &self,
        _uid: &str,
        _child_conversation_id: i32,
        _completed: Option<&str>,
    ) {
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
