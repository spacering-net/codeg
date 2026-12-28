//! Moving a conversation to another source, or into another session on its own.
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
//! # Execution (§5B steps 1–6)
//!
//! 1. A `pending` row in `conversation_instance_move`, with every column:
//!    both stores (`SegmentStore`, [`NativeStore`]), the planned files and the anchor item.
//! 2. Release A through [`MoveRuntime::release`]: its writer has stopped,
//!    queued prompts are parked and requests that outlive the turn are
//!    withdrawn (cause `moved`).
//! 3. `Transplant` only: copy the native files into B (never move them):
//!    each is written as `*.codeg-tmp`, verified, then published without
//!    replacing anything but an earlier version of itself ([`files`]).
//! 4. Resume under B ([`MoveRuntime::resume_under`]). A new session with no
//!    first message to send stays `pending` until the conversation's next
//!    message ([`commit_pending_handoff_on_send`]), so moving back before that
//!    costs nothing. One that gets a handoff commits
//!    only once that is `Accepted` **and** B's store holds the new session
//!    with that first message ([`MoveRuntime::confirm_in_store`]).
//! 5. Commit in one transaction: the conversation's instance and external
//!    id, why it is on that one now, the row, and the personal-agent segment /
//!    chat sender rows that carry the instance for this conversation.
//!
//! Anything that fails before the commit rolls back ([`files::rollback`]):
//! only files this move published, that weren't there before, are unchanged
//! since and that no other committed or pending row refers to are deleted;
//! this move's own temp files always go; what was there before the move stays
//! (an earlier version it brought up to date is still the same session), and
//! the database stays on A. Materializing,
//! committing and rolling back hold the destination store's lock. At
//! startup [`recover_pending_moves`] rolls back every `pending` row the same
//! way.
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

use crate::driver::TurnRef;

pub(crate) use self::collect::codex_provider_of;
pub use self::eligibility::{move_eligibility, ConvState, RowFacts};
pub use self::engine::{
    commit_pending_handoff_on_send, continue_under, move_plan, one_level_down,
    recover_pending_moves, settle_pending_handoff, HandoffSend,
};
pub(crate) use self::engine::{drop_waiting_handoff, waiting_handoff};
pub use self::files::{PlannedFile, Published};
pub(crate) use self::handoff::{without_handoff, FOOTER as HANDOFF_FOOTER};
pub use self::handoff::{build_handoff, estimate_tokens};
pub use self::plan::{history_is_codeg_transcript, plan_move, transplant_supported};
pub(crate) use self::history::said_again;
pub(crate) use self::record::{carried_by, last_boundary, last_left};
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
    /// without one, as the next message, which it waits for. `None`: that one
    /// isn't known yet.
    pub first_message: Option<Vec<PromptInputBlock>>,
    /// The id `first_message` is sent under (`sent_prompt`): kept on the row,
    /// with its text, until the move is settled.
    pub first_message_id: Option<String>,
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
            outdated: false,
            because: None,
            failure: None,
            from_model: None,
            model: OnModel::AsItWas,
            other_model: None,
            start: SwitchStart::default(),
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
