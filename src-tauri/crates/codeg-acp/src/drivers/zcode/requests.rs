//! zcode driver: `requests`. What ZCode asks the user.
//!
//! Everything it asks is in the main conversation's state
//! ([`State::pending`](super::types::State::pending)), a sub-agent's requests at
//! any depth too, and is answered there. An entry goes when it has its answer,
//! whoever gave it, or needs none any more; that, and not ZCode's answer to the
//! reply, says that a request is over.
//!
//! - A permission is an approval of the tool call it names. ZCode's options go
//!   along as they are, `full_access_option` too. A refusal with the user's words
//!   lets the agent go on.
//! - A user input is a question, or the agent's plan (`ExitPlanMode`): that is an
//!   approval, whose refusal with words asks for another plan and whose refusal
//!   without ends the turn.
//! - What waits for nobody (`workspaceHookReview`) isn't shown. Anything else
//!   Codeg doesn't know is declined, so that the turn goes on.
//!
//! A request's id is ZCode's: the same whenever the state is told again, so what
//! waits already is known. One that is asked again, since the answer to it
//! didn't fit or didn't arrive, has an id of its own: the broker still holds the
//! request whose answer is being delivered.

use codeg_protocol::agent::{CancelCause, ItemId, RequestAnswer, RequestId, TurnId};

use super::items::Out;
use super::transport::{ApiError, ApiResult, ZCodeApi};
use super::types::{new_command_id, Command, InteractionAnswer, PendingInteraction};
use crate::driver::DriverError;

/// An answer on its way to ZCode.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// Its command's id: sent again, it is still the same answer.
    pub command_id: String,
    pub interaction_id: String,
    pub answer: InteractionAnswer,
}

impl Reply {
    pub fn new(interaction_id: &str, answer: InteractionAnswer) -> Self {
        Self {
            command_id: new_command_id(),
            interaction_id: interaction_id.to_owned(),
            answer,
        }
    }

    /// Send it to `session`, the conversation's own.
    pub async fn send(&self, api: &dyn ZCodeApi, session: &str) -> ApiResult<()> {
        let resolve = Command::ResolveInteraction {
            interaction_id: self.interaction_id.clone(),
            answer: self.answer.clone(),
        };
        api.command(Some(session), &self.command_id, &resolve, None)
            .await?;
        Ok(())
    }
}

/// An answer that isn't taken. The broker has to hear of the `error`: it takes
/// any other for delivered, and publishes and keeps what it said.
#[derive(Debug)]
pub struct NotTaken {
    pub error: DriverError,
    /// The same is asked again, under another id: nothing when the request
    /// doesn't wait for an answer.
    pub again: Vec<Out>,
}

/// Where in the conversation a request belongs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestCx {
    pub turn_id: Option<TurnId>,
    /// The tool call that asks, in whatever conversation.
    pub item_id: Option<ItemId>,
    /// The end of the turn doesn't withdraw it: background work asks.
    pub outlives_turn: bool,
}

/// The requests that wait for an answer.
#[derive(Debug, Default)]
pub struct Requests {
    waiting: Vec<PendingInteraction>,
}

impl Requests {
    /// `pending` is what ZCode asks now, all of it: those that are new are opened,
    /// each with its `cx`, and those that are gone withdrawn, unless Codeg's
    /// answer is why.
    pub fn told(
        &mut self,
        pending: &[PendingInteraction],
        _cx: impl Fn(&PendingInteraction) -> RequestCx,
    ) -> Vec<Out> {
        self.waiting = pending.to_vec();
        Vec::new()
    }

    /// The user's answer: the reply to send. One that doesn't fit is asked for
    /// again.
    pub fn answer(
        &mut self,
        id: &RequestId,
        _answer: &RequestAnswer,
    ) -> Result<Vec<Out>, NotTaken> {
        Err(NotTaken {
            error: DriverError::UnknownRequest(id.clone()),
            again: Vec::new(),
        })
    }

    /// The reply to `id` failed with `error`: asked again when it still waits.
    pub fn undelivered(&mut self, _id: &RequestId, _error: &ApiError) -> Vec<Out> {
        Vec::new()
    }

    /// None of them can be answered any more.
    pub fn withdraw_all(&mut self, _cause: CancelCause) -> Vec<Out> {
        self.waiting.clear();
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::drivers::zcode::scripted::ScriptedServer;

    #[tokio::test]
    async fn a_reply_that_is_sent_again_is_the_same_command() {
        let server = Arc::new(ScriptedServer::new());
        let lease = server.lease();
        let api = lease.api.as_ref();
        let refusal = InteractionAnswer {
            option_id: Some("deny".to_owned()),
            free_text: Some("Use rg".to_owned()),
            ..InteractionAnswer::default()
        };
        let reply = Reply::new("perm_1", refusal);
        server.fail(
            "resolveInteraction",
            ApiError::Unclear("timed out".to_owned()),
        );
        assert!(reply.send(api, "sess_a").await.is_err());
        reply.send(api, "sess_a").await.unwrap();

        let sent = json!({
            "session": "sess_a",
            "id": reply.command_id,
            "payload": {
                "interactionId": "perm_1",
                "answer": { "optionId": "deny", "freeText": "Use rg" },
            },
        });
        assert_eq!(server.calls_of("resolveInteraction"), [sent.clone(), sent]);
    }
}
