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
//!   [`Command::ResumeGoal`]; ZCode refuses the second while a turn runs. The
//!   goal's next turn is the one of the prompt that resumes it; the agent began
//!   it when nobody typed that ([`Shared::resume_goal`]).
//! - `clear` is a call, [`ZCodeApi::clear_goal`].
//! - Nothing: Codeg says what the goal is ([`told`]).
//! - Anything else is a new goal, [`Command::SendGoalCommand`]; none can be set
//!   in plan mode. ZCode answers it with a turn that ends at once, and only then
//!   has the goal, whose first turn follows.
//!
//! The goal's cards are the projector's, like every item.
//!
//! [`TurnOrigin::GoalContinuation`]: super::types::TurnOrigin::GoalContinuation
//! [`Command::PauseGoal`]: super::types::Command::PauseGoal
//! [`Command::ResumeGoal`]: super::types::Command::ResumeGoal
//! [`Command::SendGoalCommand`]: super::types::Command::SendGoalCommand
//! [`ZCodeApi::clear_goal`]: super::transport::ZCodeApi::clear_goal
//! [`Shared::resume_goal`]: super::session::Shared::resume_goal

use super::types::{Goal, GoalStatus, State};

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

/// Whether there is a goal that waits for the user to resume it.
pub fn is_paused(state: &State) -> bool {
    let is_paused = |goal: &Goal| goal.status == GoalStatus::Paused;
    state.goal.as_ref().is_some_and(is_paused)
}

/// Whether ZCode leaves a queued message where it is because of the goal: it takes
/// none up by itself until that is reached.
pub fn holds_queue(state: &State) -> bool {
    let is_reached = |goal: &Goal| goal.status == GoalStatus::Verified;
    state.goal.as_ref().is_some_and(|goal| !is_reached(goal))
}

/// What the goal is, for somebody who asks.
pub fn told(state: &State) -> String {
    let Some(goal) = &state.goal else {
        return "There is no goal. Set one with /goal <objective>".to_owned();
    };
    let status = match goal.status {
        GoalStatus::Active | GoalStatus::NotSatisfied | GoalStatus::Unknown => "in progress",
        GoalStatus::Verifying => "being checked",
        GoalStatus::Paused => "paused; /goal resume goes on with it",
        GoalStatus::Verified => "reached",
        GoalStatus::Failed => "failed",
    };
    format!("Goal ({status}): {}", goal.objective)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn with(status: &str) -> State {
        let goal = json!({ "objective": "Ship it", "status": status });
        State {
            goal: serde_json::from_value(goal).unwrap(),
            ..State::default()
        }
    }

    #[test]
    fn a_goal_runs_while_it_is_worked_on_or_checked() {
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

    #[test]
    fn a_goal_that_is_not_reached_holds_what_is_queued() {
        assert!(!holds_queue(&State::default()));
        assert!(holds_queue(&with("active")) && holds_queue(&with("paused")));
        assert!(!holds_queue(&with("verified")));
    }

    #[test]
    fn a_goal_is_told_with_where_it_stands() {
        assert!(told(&State::default()).contains("/goal <objective>"));
        let paused = with("paused");
        assert!(is_paused(&paused) && !is_paused(&with("active")));
        assert!(told(&paused).contains("/goal resume"));
        assert!(told(&paused).ends_with("Ship it"));
    }
}
