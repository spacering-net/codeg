//! zcode driver: `cut`. Forks and rewinds: where they cut the conversation.
//!
//! - **A fork** is a session of its own, with everything up to an answer. ZCode
//!   makes one only at the last text of a turn that ended well
//!   (`RowActions::can_fork`). So a fork at an item is one at the end of its turn,
//!   or, where ZCode can't, at the last such answer above it: never with more
//!   than was asked for.
//! - **A rewind** takes the session itself back to before a message, with the files
//!   ZCode changed since or without. ZCode does it in a turn, which is gone with
//!   the rows it takes away ([`Rewinding`]). Its answer says only that it is at it:
//!   the rows say that it is done. When they don't, nobody knows, and the
//!   connection is [over](Shared::lose): the session as it opens again has the
//!   answer. It takes a turn as a whole, so there is no going back to a message that
//!   joined one.
//!
//! Both are about a message that may be further back than the rows that are here,
//! which is looked for first. For a rewind, so is what comes before it: what is
//! left has to be in sight for anybody to know where the cut is
//! ([`News::CutOutOfSight`](super::rows::News::CutOutOfSight)).

use std::sync::Arc;
use std::time::Duration;

use codeg_protocol::agent::ItemId;

use super::items::row_of;
use super::limits::classify;
use super::session::{failed, request_failure, transport_failure, Conversation, Rewinding, Shared};
use super::transport::{read_ack, ApiError, ApiResult};
use super::types::{new_command_id, Command, CommandResult, RewindScope, Row, RowBody, RowTarget};
use crate::driver::DriverError;

/// How long a rewind may take. It writes files.
const REWIND_WAIT: Duration = Duration::from_secs(20);

impl Conversation {
    /// The row `item` is made of, among those that are here.
    fn row(&self, item: &ItemId) -> Option<&Row> {
        let cx = self.projector.cx();
        row_of(self.rows.iter(), &cx.segment, &cx.session, item)
    }

    /// Where to fork for everything up to the end of the turn of `at`, or of all.
    fn fork_at(&self, at: Option<&Row>) -> Option<RowTarget> {
        let is_before = |row: &&Row| {
            at.is_none_or(|at| row.id <= at.id || row.turn_id == at.turn_id)
        };
        let mut rows = self.rows.iter().rev().filter(is_before);
        rows.find(|row| row.actions.can_fork).and_then(RowTarget::of)
    }

    /// It can't be cut while anything goes on in it.
    pub fn can_be_cut(&self) -> Result<(), DriverError> {
        if self.one_shot {
            return Err(request_failure("There is no session, only a text"));
        }
        match self.turns.is_busy() || self.has_goal() || !self.is_at_rest() {
            true => Err(request_failure("ZCode is still working on this session")),
            false => Ok(()),
        }
    }
}

impl Shared {
    /// Fork the conversation after `at`, or as it is: the fork's id. The
    /// conversation itself doesn't change.
    pub async fn fork(self: &Arc<Self>, at: Option<&ItemId>) -> Result<String, DriverError> {
        if let Some(item) = at {
            let is_here = self.find(|state| state.row(item).map(|_| ())).await;
            if is_here.map_err(failed)?.is_none() {
                return Err(request_failure("ZCode doesn't have this message"));
            }
        }
        let target = self.find(|state| match at {
            Some(item) => state.fork_at(Some(state.row(item)?)),
            None => state.fork_at(None),
        });
        let Some(target) = target.await.map_err(failed)? else {
            let why = "ZCode can fork a session only after an answer, and there is none so far";
            return Err(request_failure(why));
        };
        self.forked(&target).await.map_err(failed)
    }

    async fn forked(&self, target: &RowTarget) -> ApiResult<String> {
        let fork = Command::ForkAssistant {
            target: target.clone(),
        };
        let id = new_command_id();
        let result = match self.on_base(&id, &fork).await {
            // It may be there all the same.
            Err(ApiError::Unclear(why)) => {
                let record = self.api.command_record(&self.session, &id).await?;
                read_ack(record.ack.ok_or(ApiError::Unclear(why))?)?.result
            }
            answer => answer?.result,
        };
        match result {
            Some(CommandResult::ForkAssistant { session_id }) => Ok(session_id),
            _ => Err(ApiError::Unclear("ZCode named no fork".to_owned())),
        }
    }

    /// Take the conversation back to before the message `before`, with the `files`
    /// that changed since or without.
    pub async fn rewind(self: &Arc<Self>, before: &ItemId, files: bool) -> Result<(), DriverError> {
        let row = self.find(|state| state.row(before).cloned()).await.map_err(failed)?;
        let Some(row) = row else {
            return Err(DriverError::NotRecorded);
        };
        let (RowBody::UserInput(input), Some(message)) = (&row.body, &row.entity_id) else {
            return Err(DriverError::NotRecorded);
        };
        if input.guided {
            let why = "This message joined a turn that was running, and ZCode takes back only \
                       whole turns. Rewind to the message the turn began with";
            return Err(request_failure(why));
        }
        let is_there = |state: &Conversation| state.rows.get(row.id).is_some();
        let has_rest = |state: &Conversation| {
            let first = state.rows.iter().next();
            first.filter(|first| first.turn_id != row.turn_id).map(|_| ())
        };
        self.find(has_rest).await.map_err(failed)?;

        // Nothing has begun since it was looked at, and nobody else was first.
        {
            let mut state = self.lock();
            state.can_be_cut()?;
            if !is_there(&state) {
                return Err(DriverError::NotRecorded);
            }
            state.rewinding = Some(Rewinding::default());
        }
        let scope = match files {
            true => RewindScope::Both,
            false => RewindScope::Conversation,
        };
        let answer = self.api.rewind(&self.session, message, scope).await;
        if answer.as_ref().is_err_and(ApiError::did_nothing) {
            self.rewound(false);
            return answer.map_err(failed);
        }
        // Also when nobody knows: it is never asked for again.
        let is_over = |state: &Conversation| {
            let is_over = state.rewinding.as_ref().is_none_or(Rewinding::is_over);
            state.is_gone() || is_over || (!is_there(state) && state.is_at_rest())
        };
        if !self.wait_until(REWIND_WAIT, is_over).await {
            // It may come to it yet, and nobody would know that it was this one.
            self.rewound(true);
            let why = "ZCode didn't say whether it took the session back to this message. Open \
                       the session again to see it as it is now";
            self.lose(why);
            return Err(DriverError::failed(transport_failure(why)));
        }
        let (is_done, error) = {
            let state = self.lock();
            let binding = &state.projector.cx().binding;
            let rewinding = state.rewinding.as_ref();
            let error = rewinding.and_then(Rewinding::error);
            let error = error.map(|error| classify(error, binding));
            // Its turn goes with what it takes away. With one that is left it was
            // somebody else who did, and maybe not with the files.
            let is_ours = match rewinding.and_then(Rewinding::turn) {
                Some(turn) => !state.rows.iter().any(|row| row.turn_id == turn),
                None => answer.is_ok(),
            };
            (is_ours && error.is_none() && !is_there(&state), error)
        };
        self.rewound(is_done);
        if is_done {
            return Ok(());
        }
        if let Some(error) = error {
            return Err(DriverError::failed(error));
        }
        answer.map_err(failed)?;
        let why = "ZCode didn't take the session back to this message";
        Err(DriverError::failed(transport_failure(why)))
    }
}
