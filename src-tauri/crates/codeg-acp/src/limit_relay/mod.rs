//! LimitRelay: what a usage limit does to a turn, from switching accounts to
//! waiting for the reset (DESIGN §5C, §16.2, §16.8).
//!
//! When a turn ends on a usage limit, the TurnController holds its end back
//! and tells the connection's [`ConnectionRelay`]. With "switch accounts
//! automatically" on and an account that can stand in, the relay moves the
//! conversation (`moves::continue_under`) and goes on within the same logical
//! turn: same `turn_id`, `attempt + 1`. Everyone waiting on the turn (a
//! delegating parent, an assistant, the work board, an extension) sees one
//! turn that took longer. Otherwise the turn waits for the reset when that is
//! near, or the original failure goes out, once, and says why nothing was
//! switched ([`NotSwitched`]).
//!
//! - **What counts.** A `usage_limit` end; a `rate_limited` one that one usage
//!   read proves to be a usage limit; and, as the one case in the middle of a
//!   turn, Claude parked on a limit (≥2.1.348): with an account to go on with
//!   it is interrupted and moved, otherwise it waits for the reset. Every hit
//!   is recorded with `usage_limits`, whose exhaustion predicate is the only
//!   latch: confirming, choosing and the check before a launch share it.
//! - **Which account** ([`policy`]): same kind, enabled, a backup, another
//!   account than the source's, not tried in this episode, signed in, with the
//!   same resolved model, not exhausted.
//! - **What is sent** ([`continuation`]): nothing the agent's history already
//!   holds is sent into it again, and what may have got lost is never sent
//!   without the user.
//! - **When a move fails** and was rolled back, the next account is tried, as
//!   long as the turn is still the relay's and it is certain that the failed
//!   one got no message.
//! - **Waiting.** A turn no account takes over waits on its own, for a window
//!   that resets within six hours, when something may be sent then and the
//!   card has no account to offer the person who is there. The session shows
//!   it as `retry`, as it does while Claude waits by itself (which stays
//!   Claude's to end). It goes by the clock, not by a timer: a computer that
//!   slept goes on when it wakes. Then one usage read decides between going on
//!   in the same session with [`RESET_MESSAGE`], another account and one more
//!   wait. A stop, or a conversation or account that is gone, ends the wait;
//!   the gate is free meanwhile.
//! - **Caps.** One relay at a time per conversation (a second one waits for
//!   the first), each `(turn, attempt)` looked at once, every account tried
//!   once, at most [`policy::MAX_HOPS`] switches and two waits per episode: from
//!   the first limit until a turn succeeds. Nothing switches back on its own.
//! - **By hand** ([`LimitRelay::continue_failed_turn`]): the card's "Continue
//!   on …", also with the setting off, as long as the failed attempt is still
//!   the conversation's last turn.
//! - **Before a launch** ([`LimitRelay::preflight`]): an exhausted account
//!   isn't started for nothing. A conversation goes to the account that can
//!   take the prompt first ([`LimitRelay::move_ahead`]).
//! - **A history the new account can't read** (§5B step 6): after an automatic
//!   move the turn goes on there in a fresh session; after the user's, a
//!   notice says so and offers one.
//!
//! All of it is in memory: after a restart the move engine rolls back a move
//! that didn't commit, and the turn that failed, or waited, is simply over.

pub mod continuation;
pub mod policy;
mod relay;
pub mod runtime;

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

use std::sync::{Arc, OnceLock};

use codeg_protocol::agent::MoveError;

pub(crate) use self::continuation::last_text;
pub use self::continuation::{AttemptFacts, CONTINUATION_MESSAGE, RESET_MESSAGE};
pub use self::policy::{AccountState, ModelInUse, NotSwitched};
pub(crate) use self::relay::{delivered, tell_switched};
pub use self::relay::{ConnectionRelay, LaunchCheck, LimitRelay, Preflight, LATCHED_USAGE_LIMIT};
pub use self::runtime::{AccountView, LiveConversation, RelayRuntime};

static RELAY: OnceLock<Arc<LimitRelay>> = OnceLock::new();

/// Install the process's relay, at startup beside `moves::set_move_runtime`.
/// The first call wins.
pub fn install(relay: Arc<LimitRelay>) {
    let _ = RELAY.set(relay);
}

/// The installed relay; until there is one, no turn continues elsewhere.
pub fn limit_relay() -> Result<Arc<LimitRelay>, MoveError> {
    RELAY.get().cloned().ok_or_else(|| MoveError::Failed {
        message: "switching accounts isn't available yet".to_owned(),
    })
}
