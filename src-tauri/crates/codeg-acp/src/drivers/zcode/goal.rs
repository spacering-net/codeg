//! zcode driver: `goal`. The conversation's goal (`/goal`).
//!
//! ZCode goes on by itself until its goal is reached: when a turn ends, a model
//! reads whether it is ([`GoalStatus::Verifying`], in no turn), and if not, the
//! next turn begins ([`TurnOrigin::GoalContinuation`]). So each round is a turn
//! that the agent started. A stop pauses the goal, and so does the end of its
//! session; it goes on when the user says so, never by itself.
//!
//! What `/goal` does is told by what follows it:
//!
//! - `pause` and `resume` are commands, [`Command::PauseGoal`] and
//!   [`Command::ResumeGoal`]; ZCode refuses the second while a turn runs.
//! - `clear` is a call, [`ZCodeApi::clear_goal`].
//! - Anything else is a new goal, [`Command::SendGoalCommand`]; none can be set
//!   in plan mode.
//!
//! The goal's cards are the projector's, like every item.
//!
//! [`TurnOrigin::GoalContinuation`]: super::types::TurnOrigin::GoalContinuation
//! [`Command::PauseGoal`]: super::types::Command::PauseGoal
//! [`Command::ResumeGoal`]: super::types::Command::ResumeGoal
//! [`Command::SendGoalCommand`]: super::types::Command::SendGoalCommand
//! [`ZCodeApi::clear_goal`]: super::transport::ZCodeApi::clear_goal

use super::types::{GoalStatus, State};

/// Whether ZCode goes on by itself for a goal: for
/// [`EventSink::goal_runs`](crate::driver::EventSink::goal_runs).
pub fn runs(state: &State) -> bool {
    state.goal.as_ref().is_some_and(|goal| {
        matches!(
            goal.status,
            GoalStatus::Active | GoalStatus::Verifying | GoalStatus::NotSatisfied
        )
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_goal_runs_while_it_is_worked_on_or_checked() {
        let with = |status: &str| {
            let goal = json!({ "objective": "Ship it", "status": status });
            State {
                goal: serde_json::from_value(goal).unwrap(),
                ..State::default()
            }
        };
        assert!(!runs(&State::default()));
        for (status, expected) in [
            ("active", true),
            ("verifying", true),
            ("notSatisfied", true),
            ("paused", false),
            ("verified", false),
            ("failed", false),
        ] {
            assert_eq!(runs(&with(status)), expected, "{status}");
        }
    }
}
