//! What became of a prompt or steer (DESIGN §2.1), and goal control.

use serde::{Deserialize, Serialize};

use super::failure::Failure;

/// A dispatch's outcome, graded by delivery evidence for this one operation.
/// It decides what may be sent again. Open: an unknown value reads
/// as [`DispatchOutcome::Unknown`], which is never resent automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DispatchOutcome {
    /// Proven not consumed (a stale fence, a refused `turn/start`).
    Rejected { failure: Failure },
    /// Delivery confirmed by evidence specific to this operation: Claude's
    /// uuid echo, a correlated Codex user-message echo, Pi's `message_start`
    /// for this input.
    Accepted,
    /// Written or queued, delivery not confirmed yet (a Codex `turn/start`
    /// response). May be upgraded to `Accepted` later with the same
    /// `op_id` / `turn_id` / `attempt`.
    Admitted,
    /// Handled locally (Pi `disposition: handled`, a slash command); the turn
    /// settles without the model.
    Handled,
    /// Delivery unknown. Never resent automatically.
    #[serde(other)]
    Unknown,
}

/// How a steer was disposed of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerOutcome {
    /// Pushed into the running turn: consumed, never resend.
    Injected,
    /// The turn settled first and the steer was not consumed; send it as a
    /// prompt.
    PromptRequired,
}

/// The controls a goal offers (starting one is a prompt).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAction {
    Pause,
    /// Go on with a paused one.
    Resume,
    Clear,
}
