//! What a move to another agent does beyond one between two sources of the same:
//! it goes back to a session the conversation had with that agent, tells it what
//! happened, and is only over when it is known whether the message arrived.

use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_history::acp::types::PromptInputBlock;
use codeg_history::segments::segment_label;
use codeg_protocol::agent::{
    DispatchOutcome, Failure, FailureClass, MoveError, MoveMethod, MoveOutcome, RefuseReason,
};
use sea_orm::DatabaseConnection;

use super::{
    blocking, db_failed, failed, first_text, interrupted, is_given, not_taken, refused,
    roll_back_interrupted, target_of, Gathered, Materialize, Parked, Run,
};
use crate::db::begin_write;
use crate::db::error::DbError;
use crate::db::service::sent_prompt_service;
use crate::models::agent::AgentType;
use crate::moves::files::{self, PlannedFile};
use crate::moves::handoff::{estimate_tokens, handoff, is_command, Told};
use crate::moves::plan::below;
use crate::moves::record::{self, Commit, FirstMessage, MoveRow, Pick};
use crate::moves::runtime::{MoveRuntime, ResumePlan};
use crate::moves::store::{row_lock_key, NativeStore};
use crate::moves::{conversation_lock, history, store_lock, MoveOpts};

/// How often, and how far apart, a move whose message its agent has is written
/// down before that is left to the conversation's next step.
const COMMIT_ATTEMPTS: u32 = 3;
const COMMIT_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 300 });

fn new_message_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// All the text of `message`.
fn words_of(message: &[PromptInputBlock]) -> String {
    let texts: Vec<&str> = message
        .iter()
        .filter_map(|block| match block {
            PromptInputBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.join("\n")
}

/// What another agent is told first.
pub(super) struct Opening {
    /// What tells the message from any other ([`super::First::text`]).
    tells: String,
    /// All it says, and the id it is sent under.
    message: FirstMessage,
}

impl Opening {
    /// `text`, under `id`; one of its own when it came without.
    pub(super) fn new(tells: &str, text: String, id: Option<&str>) -> Self {
        let id = id.map_or_else(new_message_id, str::to_owned);
        Self {
            tells: tells.to_owned(),
            message: FirstMessage {
                text,
                id,
                written: None,
            },
        }
    }

    /// The first message of `opts`.
    pub(super) fn of(opts: &MoveOpts) -> Option<Self> {
        let message = opts.first_message.as_deref()?;
        let text = words_of(message);
        let written = opts.first_written.as_deref().map(words_of);
        let written = written.filter(|written| *written != text);
        let mut opening = Self::new(first_text(message), text, opts.first_message_id.as_deref());
        opening.message.written = written;
        Some(opening)
    }

    /// It is for the CLI, which reads it only when nothing is ahead of it.
    fn is_command(&self) -> bool {
        is_command(self.message.text.trim_start())
    }

    /// What the message that settles the move says: a command doesn't.
    pub(super) fn settles(&self) -> Option<&str> {
        (!self.is_command()).then_some(self.message.text.as_str())
    }
}

/// What became of the first message another agent was sent.
pub(super) enum Arrival {
    /// It has it, and the conversation is with it now.
    Committed,
    /// It went there, and the move still waits: the message was a command, which
    /// brought no handoff, or the commit failed and is made up for next.
    Waiting,
    /// It doesn't have it, or it was a command: the move is rolled back.
    RolledBack(DispatchOutcome),
    /// Nobody knows: the move stays pending until the user says
    /// ([`settle_pending_handoff`]).
    Unsettled(DispatchOutcome),
    /// Something else than the agent failed. It doesn't have the message, unless
    /// the error says it may ([`MoveError::NotTaken`]). What was parked waits
    /// when it is the move that couldn't be taken back.
    Failed(MoveError, Parked),
}

impl Arrival {
    /// The move's answer, `outcome` once it is committed; and what becomes of
    /// what was parked.
    pub(super) fn answer(self, outcome: MoveOutcome) -> (Result<MoveOutcome, MoveError>, Parked) {
        match self {
            Self::Committed => (Ok(outcome), Parked::GoOn),
            Self::Waiting => {
                let pending = true;
                (Ok(MoveOutcome { pending, ..outcome }), Parked::GoOn)
            }
            Self::RolledBack(dispatch) => (Err(not_taken(dispatch)), Parked::GoOn),
            Self::Unsettled(dispatch) => (Err(not_taken(dispatch)), Parked::Wait),
            Self::Failed(error, parked) => (Err(error), parked),
        }
    }
}

impl Run<'_> {
    /// Step 4 of a move back to a session the conversation had with the
    /// target's agent before (`store`: its file in the target's store). It waits
    /// for its first message. When it doesn't open, a new one that is told all
    /// of the conversation takes its place.
    async fn return_to(
        &self,
        session_id: String,
        store: Option<PathBuf>,
        planned: &[PlannedFile],
        base: MoveOutcome,
    ) -> Result<MoveOutcome, MoveError> {
        let method = base.method;
        let plan = ResumePlan::Returned {
            session_id,
            store,
            segment: segment_label(Some(self.seq)),
            owner: self.owner.clone(),
        };
        let resumed = self
            .runtime
            .resume_under(self.conversation_id, &self.target, plan, &self.model, &self.start)
            .await;
        let error = match resumed {
            Ok(resumed) => {
                self.opened(&resumed.session_id, planned).await?;
                return Ok(MoveOutcome {
                    pending: true,
                    ..base
                });
            }
            Err(error) => error,
        };
        let Some(next) = below(self.target.kind(), method)
            .filter(|_| matches!(error, MoveError::Failed { .. }))
        else {
            // It says no to how it was to be opened, not to the session.
            self.abandon(planned, "resume_failed").await;
            return Err(error);
        };
        tracing::info!(target: "codeg_lib::moves::engine::other_agent",
            conversation_id = self.conversation_id,
            move_id = self.row_id,
            %error,
            "move: the earlier session didn't open; opening a new one"
        );
        {
            let lock = store_lock(&self.store);
            let _guard = lock.lock().await;
            self.undo_files(planned).await;
        }
        self.open_fresh(next, method, None, base).await
    }

    /// What another agent is told ahead of its first message: the conversation,
    /// or, back in a session it had, what happened since (`row.to_start`).
    async fn handoff(&self, row: &MoveRow, method: MoveMethod, opening: &Opening) -> String {
        if self.is_given(method) {
            return String::new();
        }
        let mut items = self.runtime.transcript_items(self.conversation_id).await;
        // What went on in the session that waits, it knows.
        let own = format!("{}:", segment_label(Some(self.seq)));
        items.retain(|item| !item.id.as_str().starts_with(&own));
        let left = row
            .to_start
            .as_deref()
            .filter(|_| method == MoveMethod::ResumeWithHandoff)
            .and_then(|end| items.iter().position(|item| item.id.as_str() == end));
        if let Some(left) = left {
            items.drain(..=left);
        }
        let by = self.told_by(left.is_some()).await;
        let told = Told {
            by: &by,
            since: left.is_some(),
            look_up: self.look_up().await,
        };
        // Not the message itself, when it is one nobody answered yet.
        let items = history::carried(&items, Some(&opening.tells));
        let reserve = estimate_tokens(&opening.message.text);
        handoff(&items, told, self.room().await.recent, reserve)
    }

    /// The agents that had what the target is told; `since`: since it had the
    /// conversation itself.
    async fn told_by(&self, since: bool) -> Vec<AgentType> {
        let (conn, id, kind) = (self.conn, self.conversation_id, self.target.kind());
        let had = async {
            let left = if since {
                record::last_with(conn, id, kind).await?
            } else {
                None
            };
            record::other_agents(conn, id, self.from, kind, left.map(|row| row.seq)).await
        };
        had.await.unwrap_or_else(|error| {
            tracing::warn!(target: "codeg_lib::moves::engine::other_agent",
                conversation_id = id,
                %error,
                "move: the agents that had the conversation couldn't be read"
            );
            vec![self.from]
        })
    }

    /// The first message of a move that has just been opened (`outcome`), in
    /// answer to whoever asked for it ([`Arrival::answer`]).
    pub(super) async fn settle_opened(
        &self,
        opening: &Opening,
        outcome: MoveOutcome,
    ) -> (Result<MoveOutcome, MoveError>, Parked) {
        let arrival = match record::find(self.conn, self.row_id).await {
            Ok(row) => self.tell(&row, opening).await,
            Err(error) => self.go_back(&[], "record_failed", db_failed(error)).await,
        };
        arrival.answer(MoveOutcome {
            pending: false,
            ..outcome
        })
    }

    /// Send another agent its first message, in the session `row` names. It
    /// commits when the agent has it, and only a message that certainly didn't
    /// arrive takes the move back: the agent may be working on it.
    ///
    /// The message's `sent_prompt` is written down around the sending, and says
    /// after a crash what became of the move ([`recover_agent_switches`]).
    pub(super) async fn tell(&self, row: &MoveRow, opening: &Opening) -> Arrival {
        let planned = record::planned_of(row);
        let (Some(session_id), Some(method)) =
            (row.to_external_id.as_deref(), record::fresh_method_of(row))
        else {
            let error = failed(format!("move {} has no session open", row.id));
            return self.go_back(&planned, "record_failed", error).await;
        };
        let settles = opening.settles().is_some();
        let handoff = if settles {
            self.handoff(row, method, opening).await
        } else {
            String::new()
        };
        let id = match self.goes_out(opening).await {
            Ok(id) => id,
            // Nobody could tell afterwards whether it went: it doesn't.
            Err(error) => return self.go_back(&planned, "record_failed", error).await,
        };
        let dispatch = self
            .runtime
            .send_handoff(self.conversation_id, &handoff, &opening.tells, None)
            .await;
        match dispatch {
            DispatchOutcome::Rejected { .. } => {
                self.settles_nothing(&id, false).await;
                self.not_there(&planned, dispatch).await
            }
            DispatchOutcome::Accepted if settles => {
                self.note(sent_prompt_service::note_confirmed(self.conn, &id).await);
                if self.commit_taken(session_id, method).await {
                    Arrival::Committed
                } else {
                    Arrival::Waiting
                }
            }
            DispatchOutcome::Accepted | DispatchOutcome::Handled => {
                self.settles_nothing(&id, true).await;
                Arrival::Waiting
            }
            // The command was written, and that is all anybody knows.
            DispatchOutcome::Admitted if !settles => Arrival::Waiting,
            // Nothing of the conversation went with a command.
            _ if !settles => self.not_there(&planned, dispatch).await,
            _ => Arrival::Unsettled(dispatch),
        }
    }

    /// The message goes out now: `sent_prompt` has it, and the row when it
    /// settles the move. Returns the id it goes under, which tells this sending
    /// from any other: where an agent had a message under the one it came with
    /// already, that is a new one. Refused when it is another conversation's.
    async fn goes_out(&self, opening: &Opening) -> Result<String, MoveError> {
        let noted = async {
            let mut message = opening.message.clone();
            let txn = begin_write(self.conn).await?;
            if let Some(before) = sent_prompt_service::get(&txn, &message.id).await? {
                if before.conversation_id != self.conversation_id {
                    return Ok(None);
                }
                if before.confirmed_at.is_some() {
                    message.id = new_message_id();
                } else {
                    sent_prompt_service::forget(&txn, &message.id).await?;
                }
            }
            sent_prompt_service::note_sent(&txn, &message.id, self.conversation_id).await?;
            let first = opening.settles().is_some().then_some(&message);
            record::set_first_message(&txn, self.row_id, first).await?;
            txn.commit().await?;
            Ok::<_, DbError>(Some(message.id))
        };
        noted
            .await
            .map_err(db_failed)?
            .ok_or_else(|| refused(RefuseReason::Other))
    }

    /// The message `id` doesn't settle the move, the next one does: the agent
    /// `has` it, without the handoff, or certainly hasn't, and it may be sent
    /// again under its id.
    async fn settles_nothing(&self, id: &str, has: bool) {
        let written = async {
            let txn = begin_write(self.conn).await?;
            record::set_first_message(&txn, self.row_id, None).await?;
            if has {
                sent_prompt_service::note_confirmed(&txn, id).await?;
            } else {
                sent_prompt_service::forget(&txn, id).await?;
            }
            txn.commit().await?;
            Ok::<_, DbError>(())
        };
        self.note(written.await);
    }

    /// What can't be written down here is told by what the agent saved, or by
    /// the user.
    fn note(&self, written: Result<(), DbError>) {
        if let Err(error) = written {
            tracing::warn!(target: "codeg_lib::moves::engine::other_agent",
                move_id = self.row_id,
                %error,
                "move: what became of the first message couldn't be written down"
            );
        }
    }

    /// The message isn't there, or was a command nobody knows the fate of: the
    /// move is taken back. When that fails, the answer is what failed, and still
    /// that the agent may have the command.
    async fn not_there(&self, planned: &[PlannedFile], dispatch: DispatchOutcome) -> Arrival {
        let Err(error) = self.take_back(planned, "handoff_not_accepted").await else {
            return Arrival::RolledBack(dispatch);
        };
        let error = match not_taken(dispatch) {
            MoveError::NotTaken { sent: true, .. } => MoveError::NotTaken {
                failure: Some(Box::new(Failure::new(FailureClass::Other, error.to_string()))),
                sent: true,
            },
            _ => error,
        };
        Arrival::Failed(error, Parked::Wait)
    }

    /// Take the move back for `error`, before the message went out.
    async fn go_back(&self, planned: &[PlannedFile], code: &str, error: MoveError) -> Arrival {
        match self.take_back(planned, code).await {
            Ok(()) => Arrival::Failed(error, Parked::GoOn),
            Err(error) => Arrival::Failed(error, Parked::Wait),
        }
    }

    /// Commit a move whose message its agent has. What fails is tried again, and
    /// in the end left for the conversation's next step ([`waiting`]): the agent
    /// works on the message already.
    async fn commit_taken(&self, session_id: &str, method: MoveMethod) -> bool {
        for attempt in 0..COMMIT_ATTEMPTS {
            if attempt > 0 {
                tokio::time::sleep(COMMIT_INTERVAL).await;
            }
            match self.commit(Some(session_id), method).await {
                Ok(()) => return true,
                Err(error) => tracing::warn!(target: "codeg_lib::moves::engine::other_agent",
                    move_id = self.row_id,
                    attempt,
                    %error,
                    "move: a switch whose message arrived couldn't be committed"
                ),
            }
        }
        false
    }
}

/// Steps 3 and 4 of a move to another agent, up to its first message: the
/// session the conversation had with it, whose files are copied when the target
/// keeps them elsewhere, or a new one.
pub(super) async fn open_other_agent(
    run: &Run<'_>,
    method: MoveMethod,
    gathered: Gathered,
    base: MoveOutcome,
) -> Result<MoveOutcome, MoveError> {
    let Gathered {
        facts,
        collected,
        target_store,
        earlier,
        ..
    } = gathered;
    let earlier = earlier.filter(|_| method == MoveMethod::ResumeWithHandoff);
    let Some(earlier) = earlier else {
        return run.open_fresh(method, method, None, base).await;
    };
    if facts.same_history_group {
        return run.return_to(earlier.id, collected.current, &[], base).await;
    }
    let roots = target_store
        .as_ref()
        .map(NativeStore::write_roots)
        .unwrap_or_default();
    match run.materialize(collected.copies, roots).await {
        Ok(planned) => {
            run.return_to(earlier.id, collected.current_dest, &planned, base)
                .await
        }
        Err(Materialize::Differs) => {
            let next = below(run.target.kind(), method).unwrap_or(MoveMethod::FreshWithHandoff);
            run.open_fresh(next, method, None, base).await
        }
        Err(Materialize::Failed(error)) => Err(error),
    }
}

/// Commit a switch to another agent from its row alone: the message `arrived`, or
/// the user goes on there without knowing.
async fn commit_row(
    conn: &DatabaseConnection,
    row: &MoveRow,
    arrived: bool,
    active_now: bool,
) -> Result<(), MoveError> {
    let to = target_of(row)?;
    let Some(method) = record::fresh_method_of(row) else {
        return Err(failed(format!("move {} opens no segment", row.id)));
    };
    let lock = store_lock(&row_lock_key(&row.to_instance, row.to_store.as_deref()));
    let _guard = lock.lock().await;
    let commit = Commit {
        to: &to,
        external_id: row.to_external_id.as_deref(),
        method,
        pick: &Pick::Found,
        arrived,
        active_now,
    };
    record::commit(conn, row.id, commit).await.map_err(db_failed)?;
    tracing::info!(target: "codeg_lib::moves::engine::other_agent",
        conversation_id = row.conversation_id,
        move_id = row.id,
        to = %to,
        arrived,
        "move committed from its row"
    );
    Ok(())
}

/// What is known of the message that settles a pending row.
enum Fate {
    /// There is none yet, or it never went out: the row has its id only from then
    /// on ([`Run::goes_out`]).
    NotSent,
    Arrived,
    /// It went out, and nobody knows more than when; `None`: not even that.
    Unknown(Option<DateTime<Utc>>),
}

async fn fate_of(conn: &DatabaseConnection, row: &MoveRow) -> Result<Fate, DbError> {
    let Some(id) = row.first_message_id.as_deref() else {
        return Ok(Fate::NotSent);
    };
    let sent = sent_prompt_service::get(conn, id)
        .await?
        .filter(|sent| sent.conversation_id == row.conversation_id);
    Ok(match sent {
        Some(sent) if sent.confirmed_at.is_some() => Fate::Arrived,
        sent => Fate::Unknown(sent.map(|sent| sent.sent_at)),
    })
}

/// The conversation's pending row, as its next step finds it.
pub(super) enum Waiting {
    Nothing,
    /// The session of a new segment waits for its first message.
    Open(MoveRow),
    /// Nobody knows whether another agent has its first message: nothing goes on
    /// by itself.
    Unsettled(MoveRow),
}

/// What waits in the conversation, its lock held. A switch whose message arrived
/// and that only couldn't be written down is committed first.
pub(super) async fn waiting(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Waiting, MoveError> {
    let Some(row) = record::pending_for(conn, conversation_id)
        .await
        .map_err(db_failed)?
    else {
        return Ok(Waiting::Nothing);
    };
    match fate_of(conn, &row).await.map_err(db_failed)? {
        Fate::NotSent => Ok(Waiting::Open(row)),
        Fate::Unknown(_) => Ok(Waiting::Unsettled(row)),
        Fate::Arrived => {
            commit_row(conn, &row, true, true).await?;
            Ok(Waiting::Nothing)
        }
    }
}

/// The user's word on a message nobody knows the fate of
/// ([`super::HandoffSend::Unsettled`]). `goes_on`: the conversation goes on where the
/// message went, and the move is committed; whether the message arrived is as
/// unknown as before. Else the move is rolled back, with what was picked for the
/// other agent, and the message may be sent again. Refused when nothing is
/// unsettled.
///
/// Then [`MoveRuntime::restore_queue`] opens the conversation where its row says
/// and hands on what was parked. On an error the message is unsettled still, what
/// was parked waits, and the user can say it again.
pub async fn settle_pending_handoff(
    conn: &DatabaseConnection,
    runtime: &dyn MoveRuntime,
    conversation_id: i32,
    goes_on: bool,
) -> Result<(), MoveError> {
    let lock = conversation_lock(conversation_id);
    let guard = lock.lock().await;
    let Waiting::Unsettled(row) = waiting(conn, conversation_id).await? else {
        return Err(refused(RefuseReason::Other));
    };
    if goes_on {
        commit_row(conn, &row, false, true).await?;
    } else {
        let run = Run {
            pick: Pick::Dropped,
            ..Run::of_row(conn, runtime, &row)?
        };
        run.take_back(&record::planned_of(&row), "taken_back")
            .await?;
    }
    drop(guard);
    runtime.restore_queue(conversation_id).await;
    Ok(())
}

/// At startup, settle the switches to another agent a run that is over left
/// pending; `alone_since`: when this one began, if no other uses the data
/// (`runtime_lock::alone_since`), else nothing is touched. Returns how many
/// were settled.
///
/// - The agent has the message, by what was written down of it (`sent_prompt`)
///   or by its own saved session: committed. Codeg's own transcript says nothing
///   of it: that is written before the message is sent.
/// - It went out, and there is no proof: the row stays, and the user says
///   ([`settle_pending_handoff`]).
/// - It never went out, or there was none: rolled back.
///
/// Before the turns that were cut off are looked for: those are told by when
/// their conversation was last active, which this doesn't change.
#[codeg_macros::boxed_async]
pub async fn recover_agent_switches(
    conn: &DatabaseConnection,
    alone_since: Option<DateTime<Utc>>,
) -> usize {
    let Some(alone_since) = alone_since else {
        return 0;
    };
    let mut settled = 0;
    for row in interrupted(conn).await {
        if !record::changes_agent(&row) || row.created_at >= alone_since {
            continue;
        }
        let mut fate = fate_of(conn, &row).await;
        if let Ok(Fate::Unknown(Some(sent_at))) = fate {
            if saved_there(&row, sent_at).await {
                fate = Ok(Fate::Arrived);
            }
        }
        let done = match fate {
            Ok(Fate::Arrived) => commit_row(conn, &row, true, false).await.map(|()| true),
            Ok(Fate::NotSent) => Ok(roll_back_interrupted(conn, &row).await),
            Ok(Fate::Unknown(_)) => Ok(false),
            Err(error) => Err(db_failed(error)),
        };
        match done {
            Ok(done) => settled += usize::from(done),
            Err(error) => tracing::warn!(target: "codeg_lib::moves::engine::other_agent",
                move_id = row.id,
                %error,
                "move recovery: a switch to another agent couldn't be settled"
            ),
        }
    }
    if settled > 0 {
        tracing::info!(target: "codeg_lib::moves::engine::other_agent",
            settled,
            "move recovery: settled interrupted switches to another agent"
        );
    }
    settled
}

/// Whether the agent `row` goes to saved the message that went out at `sent_at`
/// in its own session.
async fn saved_there(row: &MoveRow, sent_at: DateTime<Utc>) -> bool {
    let (Ok(to), Some(method), Some(session_id), Some(message)) = (
        target_of(row),
        record::fresh_method_of(row),
        row.to_external_id.clone(),
        row.first_message.clone(),
    ) else {
        return false;
    };
    let kind = to.kind();
    let Some(store) = NativeStore::from_row(kind, row.to_store.as_deref()) else {
        return false;
    };
    let sent = files::SentMessage {
        text: message,
        after: row.to_start.clone(),
        sent_at,
        behind_handoff: !is_given(kind, method, true),
    };
    let segment = segment_label(Some(row.seq));
    blocking(move || sent.is_in(kind, &store.segment, &session_id, &segment))
        .await
        .unwrap_or(false)
}
