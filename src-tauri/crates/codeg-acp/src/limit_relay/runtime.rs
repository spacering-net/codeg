//! The seam between LimitRelay and the live side: connections, accounts, the
//! drivers and the move engine. The manager implements [`RelayRuntime`]
//! beside `moves::MoveRuntime`.
//!
//! # How the session is swapped
//!
//! A move keeps the connection: the same id, the same shell, the same
//! TurnController and the same transcript. Only the agent's session under them
//! is replaced, so clients see one turn that takes longer. A second host on the
//! connection's entry would have a controller that never heard of the turn.
//!
//! The move engine works between the two halves of the swap (it copies the
//! native files once the old writer has stopped, and undoes that when the new
//! account doesn't open), so the shell offers them separately: the first ends
//! the session with [`SessionEnd::Continued`], the second opens one with the
//! new launch, segment and options. A half that fails leaves the connection
//! standing without a session, so the old account can be opened again.
//!
//! The transcript is not read again. It holds the whole conversation already,
//! the turn that goes on included: a resumed session keeps its segment and so
//! its item ids, and a fresh one's items come under a new segment.
//!
//! [`SessionEnd::Continued`]: crate::driver::turn::SessionEnd::Continued

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AgentEvent, AgentInstanceId, ConfigChoice, CredentialBinding, DispatchOutcome, Failure,
    MoveError, MoveOutcome, MovePlan,
};

use super::continuation::AttemptFacts;
use super::policy::{AccountState, ModelInUse};
use crate::driver::turn::TurnController;
use crate::driver::{Dispatch, TurnRef};
use crate::moves::{FirstTurnVerdict, MoveOpts};
use crate::usage_limits::Exhaustion;

/// A conversation and the connection that hosts it.
#[derive(Clone)]
pub struct LiveConversation {
    pub conversation_id: i32,
    /// The connection's controller. A move keeps the connection (its shell
    /// starts a new generation), so this one lives through it.
    pub turns: Arc<TurnController>,
    /// Publish an event on the connection under its current generation.
    pub publish: Arc<dyn Fn(AgentEvent) + Send + Sync>,
    /// Nobody watches it (an assistant, the work board, an automation, a
    /// delegated child): no card can ask anything.
    pub unattended: bool,
}

/// What the relay asks about one instance.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountView {
    /// The credential it signs in with.
    pub binding: CredentialBinding,
    /// The provider its usage evidence is kept under.
    pub provider: String,
    /// Its readiness.
    pub state: AccountState,
}

/// The live side of a relay.
#[async_trait]
pub trait RelayRuntime: Send + Sync {
    /// The clock a wait for a reset goes by.
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    /// The conversation the connection hosts; `None` while it has none.
    async fn conversation_on(&self, connection_id: &str) -> Option<LiveConversation>;

    /// The connection that hosts the conversation now.
    async fn live(&self, conversation_id: i32) -> Option<LiveConversation>;

    /// The model the conversation's session runs on.
    async fn model_in_use(&self, conversation_id: i32) -> ModelInUse;

    /// `instance` as an account for `provider` (Pi, whose one login file
    /// holds several; `None`: its own). An error says why it can't be told.
    async fn account(
        &self,
        instance: &AgentInstanceId,
        provider: Option<&str>,
    ) -> Result<AccountView, String>;

    /// `instance`'s model option's choices, each with its resolved id and
    /// context capacity where the agent says them. They may have to be asked
    /// for with a session of their own, so the relay asks only about accounts
    /// that could stand in. Empty when they can't be told.
    async fn models(&self, instance: &AgentInstanceId) -> Vec<ConfigChoice>;

    /// What became of the prompt of `turn`'s attempt, dispatched as `op_id`.
    /// Reads the native history; a write the agent is still making is waited
    /// for briefly.
    async fn attempt_facts(
        &self,
        conversation_id: i32,
        turn: &TurnRef,
        op_id: &str,
    ) -> AttemptFacts;

    /// One usage read (`usage_limits::confirm`): for an ambiguous failure, for a
    /// limit whose reset the agent didn't name, and once the reset a turn
    /// waited for has passed. The relay waits
    /// `usage_limits::evidence::CONFIRM_TIMEOUT` for it.
    async fn confirm_limit(
        &self,
        binding: &CredentialBinding,
        provider: &str,
        model: Option<&str>,
    ) -> Exhaustion;

    /// How a move to `to` would go on (`moves::move_plan`), eligibility aside.
    async fn move_plan(
        &self,
        conversation_id: i32,
        to: &AgentInstanceId,
    ) -> Result<MovePlan, MoveError>;

    /// `moves::continue_under`. Once it returns, the connection is open again:
    /// under `to`, or after an error under the instance it was on. The session
    /// under `to` opens with the model [`super::LimitRelay::model_for`] names;
    /// an automatic move whose session doesn't confirm it fails, so a model is
    /// never changed silently. `MoveRuntime::send_handoff` hands the message
    /// to [`super::LimitRelay::send_handoff`] first.
    async fn continue_under(
        &self,
        conversation_id: i32,
        to: &AgentInstanceId,
        opts: MoveOpts,
    ) -> Result<MoveOutcome, MoveError>;

    /// `moves::fresh_under_current`, under the same rules.
    async fn fresh_under_current(
        &self,
        conversation_id: i32,
        opts: MoveOpts,
    ) -> Result<MoveOutcome, MoveError>;

    /// `moves::first_turn_failed`: the turn the user continued on another
    /// account ended on `failure`, because that account can't read the native
    /// history. The relay asks for the turns it carried on, and, as it
    /// settles, for a turn that was sent after a move from the conversation's
    /// menu.
    async fn first_turn_failed(
        &self,
        conversation_id: i32,
        failure: &Failure,
    ) -> Result<FirstTurnVerdict, MoveError>;

    /// Deliver a prompt to the conversation's driver under its current
    /// generation. The relay records the outcome on the controller.
    async fn prompt(&self, conversation_id: i32, dispatch: Dispatch) -> DispatchOutcome;
}
