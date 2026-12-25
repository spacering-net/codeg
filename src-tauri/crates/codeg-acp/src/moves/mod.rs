//! Moving a conversation to another instance (DESIGN §5B, §16.3, §16.8; task
//! B5).
//!
//! Three entry points share this module: the conversation menu's "Move to
//! account…" (`commands::conversation_move`), rebinding the conversations of
//! a deleted instance ([`rebind_removed_instance`]) and the usage-limit relay
//! (§5C, `limit_relay`). They all go through the same four functions:
//!
//! - [`move_eligibility`]: the one eligibility rule for manual and automatic
//!   moves.
//! - [`move_plan`]: how a move would go on, from the facts of now. Reads only
//!   (stat, file headers, the provider, the CLI versions, what is at each
//!   destination, the external-writer check).
//! - [`plan_move`]: a pure function of the facts.
//! - [`continue_under`]: takes the conversation's lock, re-checks eligibility
//!   and the facts, then executes the plan.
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
//!    replacing anything ([`files`]).
//! 4. Resume under B ([`MoveRuntime::resume_under`]). A `FreshWithHandoff`
//!    with no first message to send (a manual move, a rebind) stays `pending`
//!    until the user's next send ([`commit_pending_handoff_on_send`], §16.8),
//!    so moving back before that costs nothing. A fresh session commits only
//!    once the handoff is `Accepted` **and** B's store holds the new session
//!    with that first message ([`MoveRuntime::confirm_in_store`]).
//! 5. Commit in one transaction: the conversation's instance and external
//!    id, the row, and the personal-agent segment / chat sender rows that
//!    carry the instance for this conversation. A move by hand to another
//!    account also ends "Stay on this account" (`instance_pinned`).
//! 6. The first turn after a native resume is the real check:
//!    [`first_turn_failed`].
//!
//! Anything that fails before the commit rolls back ([`files::rollback`]):
//! only files this move published, that weren't there before, are unchanged
//! since and that no other committed or pending row refers to are deleted;
//! this move's own temp files always go; nothing that existed is ever
//! deleted or overwritten, and the database stays on A. Materializing,
//! committing and rolling back hold the destination store's lock. At
//! startup [`recover_pending_moves`] rolls back every `pending` row the same
//! way.
//!
//! The runtime side (the live connection, the drivers) is behind
//! [`MoveRuntime`]; `acp::account_moves` implements it on the connection
//! manager and installs it with [`set_move_runtime`]. Tests use
//! [`FakeMoveRuntime`].

mod collect;
mod eligibility;
mod engine;
pub mod files;
mod handoff;
mod plan;
mod record;
pub mod runtime;
mod store;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use codeg_protocol::agent::{Failure, MoveActor, MoveError, MoveReason};

use crate::driver::TurnRef;

pub use self::eligibility::{move_eligibility, ConvState, RowFacts};
pub use self::engine::{
    commit_pending_handoff_on_send, continue_under, first_turn_failed, fresh_under_current,
    move_facts_and_plan, move_plan, rebind_removed_instance, recover_pending_moves,
    start_fresh, FirstTurnVerdict, HandoffSend, MoveFactsAndPlan,
};
pub(crate) use self::engine::{drop_waiting_handoff, waiting_handoff};
pub use self::files::{PlannedFile, Published};
pub(crate) use self::handoff::{without_handoff, FOOTER as HANDOFF_FOOTER};
pub use self::handoff::{build_handoff, estimate_tokens, HANDOFF_BUDGET_TOKENS};
pub use self::plan::{history_is_codeg_transcript, plan_move, transplant_supported};
pub(crate) use self::record::{last_boundary, set_stays_on_account, stays_on_account};
#[cfg(any(test, feature = "test-utils"))]
pub use self::runtime::{FakeMoveCall, FakeMoveRuntime, FakeState};
pub use self::runtime::{InstanceView, LiveState, MoveRuntime, Released, ResumePlan, Resumed};
pub use self::store::NativeStore;

/// How a move was asked for: why, by whom, and what it was offered against.
#[derive(Debug, Clone, PartialEq)]
pub struct MoveOpts {
    pub reason: MoveReason,
    pub actor: MoveActor,
    /// The turn the request was made against (a usage-limit card's failed
    /// attempt). That turn may still be running; another one is
    /// `TurnRunning`, and a different latest turn makes the request
    /// [`MoveError::Stale`]. `None`: no turn is expected (the menu).
    pub expected_turn: Option<TurnRef>,
    /// The user agreed to "Stop background work and move?". An automatic
    /// move stops it regardless and reports what it stopped.
    pub stop_background: bool,
    /// What to send right away with a `FreshWithHandoff` (a relay's
    /// continuation). `None`: a fresh plan waits for the next send.
    pub first_message: Option<String>,
    /// The failure behind a usage-limit move, recorded on the row
    /// (`failure_code`, `window_id`, `resets_at`).
    pub failure: Option<Failure>,
}

impl MoveOpts {
    /// The conversation menu's "Move to account…".
    pub fn manual(stop_background: bool) -> Self {
        Self {
            reason: MoveReason::Manual,
            actor: MoveActor::Interactive,
            expected_turn: None,
            stop_background,
            first_message: None,
            failure: None,
        }
    }

    /// Rebinding the conversations of a deleted instance.
    pub fn instance_removed() -> Self {
        Self {
            reason: MoveReason::InstanceRemoved,
            actor: MoveActor::Unattended,
            expected_turn: None,
            stop_background: true,
            first_message: None,
            failure: None,
        }
    }
}

/// Whether `reason` is a move a person asked for (the menu, the usage-limit
/// card). The others (a relay on its own, a rebind) are automatic.
pub fn is_manual(reason: MoveReason) -> bool {
    matches!(reason, MoveReason::Manual | MoveReason::UsageLimitManual)
}

// ---------------------------------------------------------------------------
// The runtime the engine drives
// ---------------------------------------------------------------------------

static RUNTIME: OnceLock<Arc<dyn MoveRuntime>> = OnceLock::new();

/// Install the runtime moves drive (the manager, task W1). The first call
/// wins (one per process).
pub fn set_move_runtime(runtime: Arc<dyn MoveRuntime>) {
    let _ = RUNTIME.set(runtime);
}

/// The installed runtime; moves are refused until there is one.
pub fn move_runtime() -> Result<Arc<dyn MoveRuntime>, MoveError> {
    RUNTIME.get().cloned().ok_or_else(|| MoveError::Failed {
        message: "moving conversations isn't available yet".to_owned(),
    })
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

/// Moves into one store are serialized: materializing, committing and
/// rolling back hold it. Keyed by the store's identity
/// (`NativeStore::lock_key`, the history group's `StoreKey`), so two
/// spellings of one directory share it.
fn store_lock(key: &str) -> AsyncLock {
    lock_for(&STORE_LOCKS, &key.to_owned())
}
