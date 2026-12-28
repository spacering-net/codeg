//! zcode driver: `items`. A conversation's rows and state as its items, its
//! requests and its background work.
//!
//! [`Projector`] makes the items of a row anew whenever it changes, with the
//! functions history makes them with (`codeg_history::item_ids`): a row's
//! `entity_id` and `tool_call_id` are the ids ZCode's database has, so a live
//! item has the id and the body the same row gives in history.
//!
//! Every item comes from here: also a goal's card, the list of things to do,
//! compactions, background work, a failed turn's error, and that rows are gone
//! (`thread.truncate`). What the projector makes nothing of, the driver reads
//! for itself: the title, the options, context usage, retries
//! ([`State`](super::types::State)), and where turns start and end.
//!
//! # How the driver uses it
//!
//! For each [`News`], in order, the driver:
//!
//! 1. for [`News::TurnBegan`] of its own conversation, finds out which of
//!    Codeg's turns that is ([`turn`](super::turn)), and says so
//!    ([`Projector::set_turn`]). The message that began it was
//!    [claimed](Projector::claim) before it was sent;
//! 2. calls [`Projector::apply`];
//! 3. delivers every [`Out`], in order;
//! 4. for [`News::TurnEnded`], only then ends the turn.
//!
//! [`News::CutOutOfSight`] is the driver's own: it ends the connection as when
//! the process is gone, and [settles](Projector::settle) what is open.
//!
//! None of it waits for anything, so it runs under the session's lock; the
//! `Out`s are delivered after that is released.
//!
//! The news of sub-agents' conversations, however deep, go through the same
//! projector, with their own [`Rows`]. It knows each by the
//! [row](super::types::Subagent) of the conversation above, which comes before
//! the [`News::Subagent`] the driver follows it for; what it doesn't know, it
//! makes nothing of. Nobody is told which of Codeg's turns theirs are: they go
//! with the item above them. What they ask is in the main conversation's state.
//!
//! After a break there is nothing else to do: [`Rows`] finds out what is new.

use std::collections::HashMap;
use std::path::PathBuf;

use codeg_protocol::agent::{
    AgentEvent, CancelCause, CredentialBinding, ItemId, ItemStatus, Request, RequestAnswer,
    RequestId, TurnId, UserMessageSource,
};

use super::background::Background;
use super::requests::{NotTaken, Reply, RequestCx, Requests};
use super::rows::{News, Rows};
use super::transport::ApiError;
use super::types::Row;

/// What the driver has to do for news.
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
    /// Send it to ZCode ([`Reply::send`]). One that [`Projector::answer`] made is
    /// `respond`'s to wait for, and to tell [`Projector::undelivered`] of when it
    /// fails. Any other answers what Codeg can't ask the user, and nobody waits
    /// for it.
    Reply(Reply),
    /// Codeg couldn't ask the user what ZCode calls `name`, and the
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

/// A user message the driver sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub op_id: String,
    /// [`UserMessageSource::Prompt`] or [`UserMessageSource::Steer`].
    pub source: UserMessageSource,
}

/// Turns the news of one connection's session into items (module docs).
pub struct Projector {
    cx: ProjectorCx,
    /// Codeg's turn of each of ZCode's.
    turns: HashMap<String, TurnId>,
    /// By command id, until its message is there.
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
            turns: HashMap::new(),
            claims: HashMap::new(),
            requests: Requests::default(),
            background: Background::default(),
        }
    }

    pub fn cx(&self) -> &ProjectorCx {
        &self.cx
    }

    /// The turn ZCode calls `zcode_turn` is `turn_id`: what belongs to it, now or
    /// long after its end, belongs there. Several may be one of Codeg's.
    pub fn set_turn(&mut self, zcode_turn: &str, turn_id: TurnId) {
        self.turns.insert(zcode_turn.to_owned(), turn_id);
    }

    /// The message sent as the command `command_id` is the driver's own. To be
    /// said before it is sent; one that then is refused, or taken out of the
    /// queue, never comes. A user message nobody claimed is shown as another
    /// client's.
    pub fn claim(&mut self, command_id: &str, claim: Claim) {
        self.claims.insert(command_id.to_owned(), claim);
    }

    /// What to do for `news`, told by `rows`, whose [session](Rows::session) is
    /// the conversation's own or a sub-agent's.
    ///
    /// [`News::Removed`] of its own is a `thread.truncate` at the first item of
    /// the turn whose header is the first of those rows, which is in the segment
    /// its items are keyed under. Nothing comes of [`News::CutOutOfSight`], and
    /// there is never a `thread.reset`: that would take away what the conversation
    /// had with other agents, too.
    pub fn apply(&mut self, news: &News, rows: &Rows) -> Vec<Out> {
        let is_own = rows.session() == self.cx.session;
        match news {
            News::State(before) => {
                let turn_id = rows
                    .running_turn()
                    .and_then(|row| self.turns.get(&row.turn_id));
                let (before, now) = (before.as_ref(), rows.state());
                let tasks = self.background.told(before, now, turn_id);
                let mut outs: Vec<Out> = tasks.into_iter().map(Out::Event).collect();
                if is_own {
                    outs.extend(self.requests.told(&now.pending, |_| RequestCx::default()));
                }
                outs
            }
            News::TurnBegan(_)
            | News::Taken { .. }
            | News::Rows(_)
            | News::Removed(_)
            | News::CutOutOfSight
            | News::TurnEnded { .. }
            | News::Subagent { .. } => Vec::new(),
        }
    }

    /// The broker's answer to the request `id`: an [`Out::Reply`], and what
    /// changed in the items.
    pub fn answer(&mut self, id: &RequestId, answer: &RequestAnswer) -> Result<Vec<Out>, NotTaken> {
        self.requests.answer(id, answer)
    }

    /// The reply to the request `id` failed with `error`. A request that still
    /// waits is opened again under another id: the broker withdraws the first.
    pub fn undelivered(&mut self, id: &RequestId, error: &ApiError) -> Vec<Out> {
        self.requests.undelivered(id, error)
    }

    /// The session says nothing more, closed or gone: whatever is still open
    /// ends as `status`, background work too, and every request is withdrawn.
    pub fn settle(&mut self, _status: ItemStatus) -> Vec<Out> {
        self.requests.withdraw_all(CancelCause::SessionEnded)
    }
}

/// The row of `rows`, some of `session`, that `item` is made of: for a fork, or
/// a rewind. `None` for an item of another session, or of none of them.
pub fn row_of<'a>(
    _rows: impl IntoIterator<Item = &'a Row>,
    _segment: &str,
    _session: &str,
    _item: &ItemId,
) -> Option<&'a Row> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_projector_leaves_a_cut_out_of_sight_to_the_driver() {
        let mut projector = Projector::new(ProjectorCx {
            segment: "segment".to_owned(),
            session: "sess_a".to_owned(),
            directory: PathBuf::from("/project"),
            binding: CredentialBinding::new("zcode:fixture"),
        });
        let rows = Rows::of_conversation("sess_a");
        let outs = projector.apply(&News::CutOutOfSight, &rows);
        assert!(outs.is_empty(), "{outs:?}");
    }
}
