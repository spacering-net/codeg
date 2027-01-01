//! Moving a conversation to another source, of the same agent or of another one,
//! or into another session on its own.
//!
//! `sources::switch` decides that a conversation moves and why; everything it
//! does goes through these:
//!
//! - [`move_eligibility`]: the one eligibility rule.
//! - [`move_plan`]: how a move would go on, from the facts of now. Reads only
//!   (stat, file headers, the provider, the external-writer check).
//! - [`plan_move`]: a pure function of the facts.
//! - [`continue_under`]: takes the conversation's lock, re-checks eligibility
//!   and the facts, then executes the plan. To the source it is on it opens
//!   the session again, on what that source is now.
//! - [`start_over`]: a new session on the same source.
//! - [`commit_pending_handoff_on_send`]: the first message of a new session that
//!   waits for it.
//! - [`settle_pending_handoff`]: the user's word on a message nobody knows
//!   arrived.
//! - [`copy_moves_for_fork`]: the earlier segments of a conversation, for one
//!   that is forked from it.
//!
//! # What goes along
//!
//! One rule, whichever agent, account or platform it is ([`plan_move`]):
//!
//! 1. The session it is in, where it is certain that it goes on: the agent is the
//!    same, both sources read the same folder of sessions, it is there, and what the
//!    agent's server put into it opens for the other source too (`ResumeInGroup`).
//! 2. Else the latest session it left of which the same is certain, with what
//!    happened since as text ahead of the first message (`ResumeWithHandoff`). It has
//!    to be known where that ended (`from_end` of the move that left it, the next
//!    one's `to_start`), it has to be as it was left there
//!    ([`MoveRuntime::is_as_left`]), and no other conversation may have it.
//! 3. Else a new session, with the conversation as text (`FreshWithHandoff`): not
//!    where nothing can be read of what was said.
//!
//! No session is tried on the chance that it opens. What a source turns out not to
//! read of a session it was to go on with (it says so to the first message) starts
//! over in a new one ([`start_over`]), and so does a session that doesn't open after
//! all.
//!
//! # Keeping all of it
//!
//! Where only the folder is in the way of the first, the user may have the session's
//! files copied to the target's ([`MoveOpts::keep_all`], `CopyThenResume`; which
//! agents' they can be is in the catalog, `session_copy`). It is the same session
//! there, with all it remembers, and no new segment. From then on it goes back and
//! forth between the two sources that way without being asked for, and by the rules
//! too: the copy that is behind is brought up to date. No rule makes the first one.
//!
//! [`copy`] says which files, and why one at the destination is only ever replaced
//! by what begins with it. What can't be copied, or doesn't open as the session it
//! was, goes on as if that hadn't been asked for, and the outcome says so
//! ([`MoveOutcome::not_whole`](codeg_protocol::agent::MoveOutcome)).
//!
//! The text is 20,000 tokens at most: which agents had the conversation, what
//! the user asked for first, which files changed, what of the plan is open, and the
//! latest, what was said ahead of what tools returned. Nothing quoted in it can run
//! as a command.
//!
//! # Execution (§5B steps 1–4)
//!
//! 1. A `pending` row in `conversation_instance_move`, with every column:
//!    both stores (`SegmentStore`, [`NativeStore`]), the anchor item, the
//!    settings it leaves and, to another agent, the message that goes first.
//!    What another agent is opened with is the pick for the conversation's next
//!    message from here on: the commit reads its settings there, whoever makes
//!    it, and uses the pick up. A move that fails puts back what was picked
//!    before, one the user takes back leaves nothing picked, and one that is cut
//!    off leaves the pick for the next message.
//! 2. Release A through [`MoveRuntime::release`]: its writer has stopped,
//!    queued prompts are parked and requests that outlive the turn are
//!    withdrawn (cause `moved`). Where the session that is left ended goes on
//!    the row ([`MoveRuntime::saved_end`]).
//!    A session that goes along whole is copied after that, its last words
//!    included.
//! 3. Open it under B ([`MoveRuntime::resume_under`]). A new session with no
//!    first message to send stays `pending` until the conversation's next
//!    message ([`commit_pending_handoff_on_send`]), so moving back before that
//!    costs nothing. One that gets a handoff commits only once that is
//!    `Accepted`.
//! 4. Commit in one transaction: the conversation's instance and external
//!    id, why it is on that one now, the row, and the personal-agent segment /
//!    chat sender rows that carry the instance for this conversation. To another
//!    agent also the conversation's agent and settings; what it spent until then
//!    stays counted for the agent it leaves.
//!
//! A slash command is read only at the start of a message, so as the first one it
//! goes alone. It settles nothing: the message after it brings the conversation.
//!
//! # The first message to another agent
//!
//! Between two sources a message that isn't confirmed takes the move back. That
//! isn't safe with another agent, which may be working on the message by then.
//! `sent_prompt` keeps what is known of it, under the id the row has from when
//! the message goes out, and the send ends in one of three ways:
//!
//! - It has it: committed. When only the commit fails, the row stays pending,
//!   and whatever the engine is asked next for the conversation, or the next
//!   start of Codeg, commits it.
//! - It certainly doesn't have it: rolled back, and the conversation is with the
//!   agent it was with.
//! - Nobody knows, or it was only written: the row stays pending and nothing goes
//!   on by itself, what was parked included, until the user says
//!   ([`settle_pending_handoff`]). After a crash the agent's own session is asked
//!   first: a message with exactly this text, behind the handoff, written down
//!   since it went out is the proof (`files`).
//!
//! Taking a move back that has the other agent open is for the caller to know:
//! when the agent can't be let go of, or the row can't be written, the move is
//! still pending and the error says why.
//!
//! # Rolling back
//!
//! Until the commit the database has the conversation on A, so a move that fails
//! only marks its row, under the lock of B's store like the commit. At startup
//! [`recover_pending_moves`] rolls back every `pending` row between sources of one
//! agent the same way, and [`recover_agent_switches`] settles the other ones by what
//! became of their first message. A copy that was cut off is cleared with its row;
//! one that is in place stays.
//!
//! The runtime side (the live connection, the drivers) is behind
//! [`MoveRuntime`]; `acp::account_moves` implements it on the connection
//! manager. Tests use [`FakeMoveRuntime`].

mod copy;
mod eligibility;
mod engine;
mod files;
mod handoff;
mod history;
mod plan;
mod record;
mod remember;
pub mod runtime;
mod session;
mod store;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{Failure, MoveActor, MoveReason, OutReason, SwitchStart};

use crate::db::service::conversation_source_service::NextSource;
use crate::driver::TurnRef;

pub use self::eligibility::{move_eligibility, ConvState, RowFacts};
pub use self::engine::{
    commit_pending_handoff_on_send, continue_under, move_offer, move_plan,
    recover_agent_switches, recover_pending_moves, settle_pending_handoff, start_over,
    HandoffSend, MoveOffer,
};
pub(crate) use self::engine::{drop_waiting_handoff, waiting_handoff, waits_on};
pub(crate) use self::handoff::{delivered, is_command};
#[cfg(test)]
pub(crate) use self::handoff::FOOTER as HANDOFF_FOOTER;
pub use self::handoff::without_handoff;
pub(crate) use self::history::said_again;
pub use self::plan::plan_move;
pub(crate) use self::record::{
    carried_by, last_boundary, last_left, moved_away_last, was_on_another,
};
pub use self::record::{copy_moves_for_fork, ForkedSession};
#[cfg(any(test, feature = "test-utils"))]
pub use self::runtime::{FakeMoveCall, FakeMoveRuntime, FakeState};
pub use self::runtime::{
    GoOnTurn, InstanceView, LiveState, MoveRuntime, NotOpened, OnModel, Released, ResumePlan,
    Resumed,
};
pub(crate) use self::session::{codex_provider_of, CodexRoute};
pub use self::session::SessionFiles;
pub use self::store::NativeStore;

/// How a move was asked for: why, by whom, what it was offered against, and
/// what the conversation goes on with.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveOpts {
    pub reason: MoveReason,
    pub actor: MoveActor,
    /// The held turn that goes on there. That turn may still be open; another
    /// one is `TurnRunning`, and a different latest turn makes the request
    /// [`Stale`](codeg_protocol::agent::MoveError::Stale). `None`: between
    /// turns.
    pub expected_turn: Option<TurnRef>,
    /// Stop the conversation's background work and report it. Without it a
    /// conversation that has some doesn't move.
    pub stop_background: bool,
    /// What a new session is told first, behind the conversation, which doesn't
    /// say it again: right away, as the next attempt of `expected_turn`, or,
    /// without one, as the next message, which it waits for. Another agent is
    /// told it right away either way, as a turn of its own. `None`: that one
    /// isn't known yet.
    pub first_message: Option<Vec<PromptInputBlock>>,
    /// The id `first_message` is sent to another agent under (`sent_prompt`): on
    /// the row from when it goes out until the move is settled. One of another
    /// conversation is refused. It gets one of its own when this is `None`, or an
    /// agent has a message under it already.
    pub first_message_id: Option<String>,
    /// What the user wrote, where an extension made `first_message` of it for that
    /// agent: kept on the row beside it.
    pub first_written: Option<Vec<PromptInputBlock>>,
    /// A new session that waits on the target already was opened on what the
    /// target isn't any more: open another in its place.
    pub outdated: bool,
    /// What was the matter with the source it leaves, and the failure that
    /// said so: kept on the row.
    pub because: Option<OutReason>,
    pub failure: Option<Failure>,
    /// The model it was on, and the one it is opened with.
    pub from_model: Option<String>,
    pub model: OnModel,
    /// The model it goes on with, when that is another one: kept on the row.
    pub other_model: Option<String>,
    /// What another agent starts with, beside the model.
    pub start: SwitchStart,
    /// What was picked for the next message (`Some(None)`: nothing) when the
    /// move was decided on. Where that is something else by now, the move is
    /// [`Stale`](codeg_protocol::agent::MoveError::Stale). `None`: it moves
    /// whatever is picked.
    pub goes_by: Option<Option<NextSource>>,
    /// Whose connection a new session waits on when nobody has the
    /// conversation open ([`ResumePlan::NewSession`]).
    pub owner: Option<String>,
    /// The user has the whole conversation go along: where the target keeps its
    /// sessions in another folder, the session is copied there, if it can be.
    pub keep_all: bool,
}

impl MoveOpts {
    /// For `reason`, by whoever watches the conversation, between turns, on
    /// the model it was on.
    pub fn new(reason: MoveReason) -> Self {
        Self {
            reason,
            actor: MoveActor::Interactive,
            expected_turn: None,
            stop_background: false,
            first_message: None,
            first_message_id: None,
            first_written: None,
            outdated: false,
            because: None,
            failure: None,
            from_model: None,
            model: OnModel::AsItWas,
            other_model: None,
            start: SwitchStart::default(),
            goes_by: None,
            owner: None,
            keep_all: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Locks
// ---------------------------------------------------------------------------

type AsyncLock = Arc<tokio::sync::Mutex<()>>;

fn lock_for<K: std::hash::Hash + Eq + Clone>(
    locks: &Mutex<HashMap<K, AsyncLock>>,
    key: &K,
) -> AsyncLock {
    let mut locks = locks.lock().unwrap_or_else(PoisonError::into_inner);
    locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    locks.entry(key.clone()).or_default().clone()
}

static CONVERSATION_LOCKS: LazyLock<Mutex<HashMap<i32, AsyncLock>>> =
    LazyLock::new(Default::default);

static STORE_LOCKS: LazyLock<Mutex<HashMap<String, AsyncLock>>> =
    LazyLock::new(Default::default);

/// One move (or handoff send) of a conversation at a time. The runtime takes
/// it to settle the connection, outside its calls from the engine.
pub(crate) fn conversation_lock(conversation_id: i32) -> AsyncLock {
    lock_for(&CONVERSATION_LOCKS, &conversation_id)
}

static DECISION_LOCKS: LazyLock<Mutex<HashMap<i32, AsyncLock>>> =
    LazyLock::new(Default::default);

/// Held from looking at which source a conversation is to go on with until it
/// is on it, so that whoever comes next finds that decided. Taken before
/// [`conversation_lock`].
pub(crate) fn decision_lock(conversation_id: i32) -> AsyncLock {
    lock_for(&DECISION_LOCKS, &conversation_id)
}

/// The moves into one store settle one at a time: committing and rolling back
/// hold it. Keyed by the store's identity
/// (`NativeStore::lock_key`, the history group's `StoreKey`), so two
/// spellings of one directory share it.
fn store_lock(key: &str) -> AsyncLock {
    lock_for(&STORE_LOCKS, &key.to_owned())
}
