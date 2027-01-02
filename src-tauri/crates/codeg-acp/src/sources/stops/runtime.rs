//! What a stop asks of the live side: the connections, the agents' histories
//! and the change of a source. A seam: the real one ([`super::live`]) starts
//! agents and reads usage.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, CredentialBinding, DispatchOutcome, Failure, SwitchOption,
};

use super::continuation::AttemptFacts;
use crate::db::service::conversation_source_service::NextSource;
use crate::driver::turn::TurnController;
use crate::driver::{Dispatch, TurnRef};
use crate::sources::model_match::ModelInUse;
use crate::sources::picker::ModelsThere;
use crate::sources::switch::{SwitchError, SwitchRequest, Switched};
use crate::usage_limits::Exhaustion;

/// A conversation and the connection that hosts it.
#[derive(Clone)]
pub(crate) struct LiveConversation {
    pub(crate) conversation_id: i32,
    /// The source its session runs on. The conversation says so only once a
    /// switch went through.
    pub(crate) on: AgentInstanceId,
    /// The connection's controller; it lives through a change of the source.
    pub(crate) turns: Arc<TurnController>,
    /// Publish an event on the connection.
    pub(crate) publish: Arc<dyn Fn(AgentEvent) + Send + Sync>,
    /// Nobody sees its card (an assistant, the work board, an automation, a
    /// delegated child, a run of `codeg-cli`): it can't ask anything.
    pub(crate) unattended: bool,
}

#[async_trait]
pub(crate) trait StopRuntime: Send + Sync {
    /// The clock a wait goes by.
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    /// The source the connection's session runs on right now: one that a switch
    /// opened may be gone a moment after it failed.
    fn runs_on(&self, connection_id: &str) -> Option<AgentInstanceId>;

    /// The conversation the connection hosts; `None` while it has none.
    async fn conversation_on(&self, connection_id: &str) -> Option<LiveConversation>;

    /// Whether the conversation is with the connection's agent, or was never with
    /// another one: a message that took it there may still bring it back, which is
    /// waited for.
    async fn is_here(&self, conversation_id: i32, connection_id: &str) -> bool;

    /// Whether the conversation is this process's to go on with: not when
    /// another one, sharing the database, runs its agents (`acp::collab`).
    async fn takes_on(&self, conversation_id: i32) -> bool;

    /// The connection that hosts the conversation now.
    async fn live(&self, conversation_id: i32) -> Option<LiveConversation>;

    /// The model the conversation's session runs on.
    async fn model(&self, conversation_id: i32) -> ModelInUse;

    /// The conversation's model on other sources.
    fn models(&self, conversation_id: i32) -> Box<dyn ModelsThere>;

    /// What the conversation's agent still runs in the background, by name.
    async fn background_tasks(&self, conversation_id: i32) -> Vec<String>;

    /// What became of the prompt of `turn`'s attempt, dispatched as `op_id`.
    /// Reads the native history; a write the agent is still making is waited
    /// for briefly.
    async fn attempt_facts(
        &self,
        conversation_id: i32,
        turn: &TurnRef,
        op_id: &str,
    ) -> AttemptFacts;

    /// Whether anything came of `turn`'s attempt, dispatched as `op_id`.
    async fn worked(&self, conversation_id: i32, turn: &TurnRef, op_id: &str) -> bool;

    /// Have the agent stop the turn it is parked in, which was taken from it.
    async fn interrupt(&self, conversation_id: i32);

    /// One usage read (`usage_limits::confirm`): for an ambiguous failure, for a
    /// limit whose reset the agent didn't name, and once a wait is over.
    async fn confirm_limit(
        &self,
        binding: &CredentialBinding,
        provider: &str,
        model: Option<&str>,
    ) -> Exhaustion;

    /// `sources::switch::options`.
    async fn options(
        &self,
        conversation_id: i32,
        targets: &[AgentInstanceId],
    ) -> Vec<SwitchOption>;

    /// `sources::switch::switch`.
    async fn switch(&self, request: SwitchRequest) -> Result<Switched, SwitchError>;

    /// `sources::switch::carry_less`.
    async fn carry_less(
        &self,
        conversation_id: i32,
        turn: Option<TurnRef>,
        first_message: Option<Vec<PromptInputBlock>>,
        failure: Option<Failure>,
        stop_background: bool,
    ) -> Result<Option<Switched>, SwitchError>;

    /// Hand an attempt to the conversation's session. The caller records the
    /// outcome on the controller.
    async fn prompt(&self, conversation_id: i32, dispatch: Dispatch) -> DispatchOutcome;

    /// Open the conversation on `on`, unless it is open already, and send
    /// `message` as a new turn that goes on with it.
    async fn send(
        &self,
        conversation_id: i32,
        on: &AgentInstanceId,
        message: Vec<PromptInputBlock>,
    ) -> Result<(), String>;

    /// `sources::another_agent::send`: take the conversation to another agent,
    /// picked as `to`, with `message`, unless something else than `picked` is
    /// picked for its next message by now. A turn that is held for the user's word
    /// ends for it, and with `stop_background` what runs in the background now.
    /// On an error the conversation is with its agent, and the message didn't
    /// arrive.
    async fn send_to_agent(
        &self,
        conversation_id: i32,
        to: NextSource,
        picked: Option<NextSource>,
        stop_background: bool,
        message: Vec<PromptInputBlock>,
    ) -> Result<(), String>;
}
