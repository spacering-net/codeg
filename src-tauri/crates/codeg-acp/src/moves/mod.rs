//! Moving a conversation to another source, of the same agent or of another one,
//! or into another session on its own.
//!
//! `sources::switch` decides that a conversation moves and why; everything it
//! does goes through these:
//!
//! - [`move_eligibility`]: the one eligibility rule.
//! - [`move_plan`]: how a move would go on, from the facts of now. Reads only
//!   (stat, file headers, the provider, the CLI versions, what is at each
//!   destination, the external-writer check).
//! - [`plan_move`]: a pure function of the facts.
//! - [`continue_under`]: takes the conversation's lock, re-checks eligibility
//!   and the facts, then executes the plan. To the source it is on it opens
//!   the session again, on what that source is now.
//! - [`one_level_down`]: another session on the same source, with less.
//! - [`commit_pending_handoff_on_send`]: the first message of a new session that
//!   waits for it.
//! - [`settle_pending_handoff`]: the user's word on a message nobody knows
//!   arrived.
//! - [`copy_moves_for_fork`]: the earlier segments of a conversation, for one
//!   that is forked from it.
//!
//! # What goes along
//!
//! Three levels, the best that fits first ([`plan_move`]):
//!
//! 1. The session itself: resumed where it is (`ResumeInGroup`), or its files
//!    copied (`Transplant`).
//! 2. A new session that is given every message, tool call and result
//!    (`FreshWithHistory`, for a CLI that takes them: Codex).
//! 3. A new session with the latest of it (`FreshWithHandoff`): what fits, as
//!    items or as text ahead of the first message.
//!
//! What the other source can't read (it says so to the first message) or turns
//! out to have another version of goes one level down ([`one_level_down`]).
//!
//! Another agent can't read the session. It starts a new one, at the third level
//! whichever agent it is; or it goes on in the last one it had of the conversation
//! (`ResumeWithHandoff`), told what happened since: when it is known where that
//! ended (`from_end` of the move that left it, the next one's `to_start`), and no
//! other conversation has it. One that doesn't open gives way to a new session.
//! Either is told 20,000 tokens at most: which agents had the conversation, what
//! the user asked for first, which files changed, what of the plan is open, and the
//! latest, what was said ahead of what tools returned. Nothing quoted in it can run
//! as a command.
//!
//! # Execution (§5B steps 1–6)
//!
//! 1. A `pending` row in `conversation_instance_move`, with every column:
//!    both stores (`SegmentStore`, [`NativeStore`]), the planned files, the
//!    anchor item, the settings it leaves and, to another agent, the message
//!    that goes first. What another agent is opened with is the pick for the
//!    conversation's next message from here on: the commit reads its settings
//!    there, whoever makes it, and uses the pick up. A move that fails puts back
//!    what was picked before, one the user takes back leaves nothing picked, and
//!    one that is cut off leaves the pick for the next message.
//! 2. Release A through [`MoveRuntime::release`]: its writer has stopped,
//!    queued prompts are parked and requests that outlive the turn are
//!    withdrawn (cause `moved`). Where the session that is left ended goes on
//!    the row ([`MoveRuntime::saved_end`]).
//! 3. `Transplant`, and an earlier session kept in another store: copy the
//!    native files into B (never move them): each is written as `*.codeg-tmp`,
//!    verified, then published without replacing anything but an earlier version
//!    of itself ([`files`]).
//! 4. Resume under B ([`MoveRuntime::resume_under`]). A new session with no
//!    first message to send stays `pending` until the conversation's next
//!    message ([`commit_pending_handoff_on_send`]), so moving back before that
//!    costs nothing. One that gets a handoff commits
//!    only once that is `Accepted` **and** B's store holds the new session
//!    with that first message ([`MoveRuntime::confirm_in_store`]).
//! 5. Commit in one transaction: the conversation's instance and external
//!    id, why it is on that one now, the row, and the personal-agent segment /
//!    chat sender rows that carry the instance for this conversation. To another
//!    agent also the conversation's agent and settings; what it spent until then
//!    stays counted for the agent it leaves.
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
//!   start of Codeg, commits it. A slash command isn't told anything of the
//!   conversation, so it settles nothing: the message after it does.
//! - It certainly doesn't have it: rolled back, and the conversation is with the
//!   agent it was with.
//! - Nobody knows, or it was only written: the row stays pending and nothing goes
//!   on by itself, what was parked included, until the user says
//!   ([`settle_pending_handoff`]). After a crash the agent's own session is asked
//!   first: a message with exactly this text, behind the handoff, written down
//!   since it went out is the proof ([`files`]).
//!
//! Taking a move back that has the other agent open is for the caller to know:
//! when the agent can't be let go of, or the row can't be written, the move is
//! still pending and the error says why.
//!
//! # Rolling back
//!
//! Anything that fails before the commit rolls back ([`files::rollback`]):
//! only files this move published, that weren't there before, are unchanged
//! since and that no other committed or pending row refers to are deleted;
//! this move's own temp files always go; what was there before the move stays
//! (an earlier version it brought up to date is still the same session), and
//! the database stays on A. Materializing,
//! committing and rolling back hold the destination store's lock. At
//! startup [`recover_pending_moves`] rolls back every `pending` row between
//! sources of one agent the same way, and [`recover_agent_switches`] settles the
//! other ones by what became of their first message.
//!
//! The runtime side (the live connection, the drivers) is behind
//! [`MoveRuntime`]; `acp::account_moves` implements it on the connection
//! manager. Tests use [`FakeMoveRuntime`].

mod collect;
mod eligibility;
mod engine;
pub mod files;
mod handoff;
mod history;
mod plan;
mod record;
mod remember;
pub mod runtime;
mod store;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{Failure, MoveActor, MoveReason, OutReason, SwitchStart};

use crate::db::service::conversation_source_service::NextSource;
use crate::driver::TurnRef;

pub(crate) use self::collect::codex_provider_of;
pub use self::eligibility::{move_eligibility, ConvState, RowFacts};
pub use self::engine::{
    commit_pending_handoff_on_send, continue_under, move_plan, one_level_down,
    recover_agent_switches, recover_pending_moves, settle_pending_handoff, HandoffSend,
};
pub(crate) use self::engine::{drop_waiting_handoff, waiting_handoff, waits_on};
pub use self::files::{PlannedFile, Published};
pub(crate) use self::handoff::{is_command, FOOTER as HANDOFF_FOOTER};
pub use self::handoff::{build_handoff, estimate_tokens, without_handoff};
pub use self::plan::{history_is_codeg_transcript, plan_move, transplant_supported};
pub(crate) use self::history::said_again;
pub(crate) use self::record::{
    carried_by, last_boundary, last_left, moved_away_last, was_on_another,
};
pub use self::record::{copy_moves_for_fork, ForkedSession};
#[cfg(any(test, feature = "test-utils"))]
pub use self::runtime::{FakeMoveCall, FakeMoveRuntime, FakeState};
pub use self::runtime::{
    GoOnTurn, InstanceView, LiveState, MoveRuntime, OnModel, Released, ResumePlan, Resumed,
};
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
    /// What a new session is told first, and so isn't given with the
    /// conversation: right away, as the next attempt of `expected_turn`, or,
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

/// Moves into one store are serialized: materializing, committing and
/// rolling back hold it. Keyed by the store's identity
/// (`NativeStore::lock_key`, the history group's `StoreKey`), so two
/// spellings of one directory share it.
fn store_lock(key: &str) -> AsyncLock {
    lock_for(&STORE_LOCKS, &key.to_owned())
}
