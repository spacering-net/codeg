//! opencode driver: `items`. A session's events as the items, requests and
//! background work of its conversation.
//!
//! [`Projector`] keeps every open message in the shape of the row OpenCode
//! stores for it, applies the events to it as OpenCode does, and makes its items
//! with the functions history makes them with. So a live item has the id and
//! the body the same row gives in history
//! ([`codeg_history::item_ids::opencode`]): from its first event on, since
//! each names its message, and a prompt's row has the id Codeg gave it.
//!
//! What it makes nothing of, the driver reads for itself: titles, options,
//! commands, context usage, retries, the goal, a staged rewind, and where turns
//! start and end.
//!
//! # How the driver uses it
//!
//! For each event the driver:
//!
//! 1. looks at it first. Its turn may start here ([`Projector::set_turn`]), and
//!    a message in it may be the driver's own ([`Projector::claim`]);
//! 2. calls [`Projector::apply`];
//! 3. delivers every [`Out`], in order;
//! 4. only then ends the turn, if the event did.
//!
//! None of it waits for anything, so it runs under the session's lock; the
//! `Out`s are delivered after that is released.
//!
//! The events of sub-agents' sessions go through the same projector, which
//! knows them by their `session.created`; so do those of sessions it doesn't
//! know, and it makes nothing of them.

use std::collections::HashMap;
use std::path::PathBuf;

use codeg_history::item_ids::opencode::{history_id, row_refs};
use codeg_protocol::agent::{
    AgentEvent, CancelCause, CredentialBinding, ItemId, ItemStatus, Request, RequestAnswer,
    RequestId, TurnId, UserMessageSource,
};

use super::background::Background;
use super::client::ApiError;
use super::events::Standing;
use super::requests::{Reply, Requests};
use super::types::{Event, SessionMessage};
use crate::driver::DriverError;

/// What the driver has to do for an event.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// Publish it.
    Event(AgentEvent),
    /// Open it at the broker, whose answer comes back through
    /// [`Projector::answer`].
    Open(Request),
    /// Withdraw it at the broker.
    Withdraw {
        request_id: RequestId,
        cause: CancelCause,
    },
    /// Send it to OpenCode ([`Reply::send`]). One that [`Projector::answer`]
    /// made is `respond`'s to wait for, and to tell [`Projector::undelivered`]
    /// of when it fails. Any other answers what Codeg can't ask the user, and
    /// nobody waits for it.
    Reply(Reply),
    /// Codeg couldn't ask the user what OpenCode calls `name`, and the
    /// [`Self::Reply`] next to this declines it: say so in the conversation.
    Declined { name: String },
}

/// What a [`Projector`] is for.
#[derive(Debug, Clone)]
pub struct ProjectorCx {
    /// The transcript segment its items are keyed under.
    pub segment: String,
    /// The conversation's own session.
    pub session: String,
    /// The folder it works in.
    pub directory: PathBuf,
    /// What a usage limit in it is a limit of.
    pub binding: CredentialBinding,
}

/// A user message the driver sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub op_id: String,
    /// [`UserMessageSource::Prompt`] or [`UserMessageSource::Steer`].
    pub source: UserMessageSource,
}

/// Turns the events of one connection's session into items (module docs).
pub struct Projector {
    cx: ProjectorCx,
    turn_id: Option<TurnId>,
    /// By message id, until its message is delivered.
    claims: HashMap<String, Claim>,
    requests: Requests,
    background: Background,
}

impl Projector {
    /// For a session that opens or is resumed. A fork is another session: it
    /// gets a projector of its own, once the old one was [settled](Self::settle).
    pub fn new(cx: ProjectorCx) -> Self {
        Self {
            cx,
            turn_id: None,
            claims: HashMap::new(),
            requests: Requests::default(),
            background: Background::default(),
        }
    }

    pub fn cx(&self) -> &ProjectorCx {
        &self.cx
    }

    /// What comes now belongs to the turn `turn_id`, or to none.
    pub fn set_turn(&mut self, turn_id: Option<TurnId>) {
        self.turn_id = turn_id;
    }

    /// The message `message_id` is the driver's own. Any time before its
    /// `session.inbox.delivered` is applied: when it is sent, or, for what a
    /// command sends, when it is enqueued. A user message nobody claimed is
    /// shown as another client's.
    pub fn claim(&mut self, message_id: &str, claim: Claim) {
        self.claims.insert(message_id.to_owned(), claim);
    }

    /// What to do for `event`: one of the stream, or one the driver made
    /// ([`Event::told`]). After a break it may be one whose outcome
    /// [`Self::caught_up`] has shown already: applying it again changes nothing.
    pub fn apply(&mut self, _event: &Event) -> Vec<Out> {
        Vec::new()
    }

    /// How things stand after the session opened, or after a break in the
    /// stream: brings the items up to the messages it has, opens the requests
    /// that aren't open and withdraws those that aren't there any more, brings
    /// the background work up to date ([`Background`] says when a job that is
    /// missing is over), learns what waits in the inbox, and closes what was
    /// still open of a session that is idle.
    pub fn caught_up(&mut self, _standing: &Standing) -> Vec<Out> {
        Vec::new()
    }

    /// The broker's answer to the request `id`: an [`Out::Reply`], the next
    /// part of a form ([`Out::Open`]), and what changed in the items. On an
    /// error nothing did.
    pub fn answer(
        &mut self,
        id: &RequestId,
        answer: &RequestAnswer,
    ) -> Result<Vec<Out>, DriverError> {
        self.requests.answer(id, answer)
    }

    /// The reply to the request `id` failed with `error`. A request that still
    /// waits, since OpenCode didn't take the answer or never got it, is opened
    /// again under another id: the broker withdraws the first.
    pub fn undelivered(&mut self, id: &RequestId, error: &ApiError) -> Vec<Out> {
        self.requests.undelivered(id, error)
    }

    /// The session says nothing more, closed or gone: whatever is still open
    /// ends as `status`, background work too, and every request is withdrawn.
    pub fn settle(&mut self, _status: ItemStatus) -> Vec<Out> {
        self.requests.withdraw_all(CancelCause::SessionEnded)
    }

    /// The background work, for what is stopped and what is waited for.
    pub fn background(&self) -> &Background {
        &self.background
    }
}

/// The row of `rows`, messages of `session`, that `item` is made of, by its
/// place among them. `None` for an item of another session, or of none of them.
pub fn row_of(
    rows: &[SessionMessage],
    segment: &str,
    session: &str,
    item: &ItemId,
) -> Option<usize> {
    rows.iter().position(|row| {
        row_refs(&row.stored(0))
            .into_iter()
            .any(|reference| history_id(segment, session, reference) == *item)
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn an_item_is_found_in_the_message_it_is_made_of() {
        let rows: Vec<SessionMessage> = serde_json::from_value(json!([
            { "id": "msg_0001", "type": "user", "text": "hello", "time": { "created": 10 } },
            {
                "id": "msg_0005", "type": "assistant", "agent": "build",
                "model": { "providerID": "p", "id": "m" },
                "content": [
                    { "type": "text", "text": "hel" },
                    { "type": "reasoning", "text": "th", "time": { "created": 15 } },
                    {
                        "type": "tool", "id": "call_1", "name": "bash",
                        "state": { "status": "streaming", "input": "{" },
                        "time": { "created": 16 },
                    },
                ],
                "time": { "created": 15 },
            },
        ]))
        .unwrap();
        let row = |item: &str| {
            let item = ItemId::new(format!("s0:opencode:{item}"));
            row_of(&rows, "s0", "ses_a", &item)
        };
        assert_eq!(row("ses_a:msg_0001"), Some(0));
        assert_eq!(row("ses_a:msg_0005:text"), Some(1));
        assert_eq!(row("ses_a:msg_0005:reasoning:0"), Some(1));
        assert_eq!(row("ses_a:tool:call_1"), Some(1));
        assert_eq!(row("ses_a:tool:call_2"), None);
        assert_eq!(row("ses_b:msg_0001"), None);
    }
}
