//! opencode driver: `goal`. The session's goal (`/goal`), as items.
//!
//! The goal is a plugin's: `goal.changed` tells of it, [`OpenCodeApi::goal`]
//! reads it, and the command `goal` changes it at once, also in the middle of a
//! turn. Its rounds run in one execution, so a goal is one long turn.
//!
//! OpenCode writes nothing about it into the session but the notices its rounds
//! start with (`synthetic`, with `metadata.source = "goal"`), and history makes
//! the goal's cards of those and of its state. [`GoalCards`] says the same
//! live.
//!
//! A server that opens a folder, such as another conversation's, pauses the
//! goals that other servers run in it, also those still at work. Nothing tells
//! them: the round that runs ends and none follows, so the driver reads the goal
//! after every execution. Such a goal is shown as paused, and goes on when the
//! user says so (`/goal resume`), never by itself.
//!
//! [`OpenCodeApi::goal`]: super::client::OpenCodeApi::goal

use codeg_protocol::agent::{AgentEvent, GoalAction, TurnId};

use super::types::{CommandInput, Delivery, GoalState, GoalStatus};

/// The command's name.
pub const COMMAND: &str = "goal";

/// The command that does `action`.
pub fn command(action: GoalAction) -> CommandInput {
    let text = match action {
        GoalAction::Pause => "pause",
        GoalAction::Clear => "clear",
    };
    CommandInput {
        name: COMMAND.to_owned(),
        text: text.to_owned(),
        files: Vec::new(),
        delivery: Delivery::Steer,
    }
}

/// What the driver has said about the goal.
#[derive(Debug, Default)]
pub struct GoalCards {
    goal: Option<GoalState>,
    /// Whether it runs, as last told.
    runs: Option<bool>,
}

impl GoalCards {
    /// The goal is `goal` now (`None`: it was cleared), as the turn `turn_id`
    /// goes, when one does. Its card, if that changed.
    pub fn told(
        &mut self,
        goal: Option<&GoalState>,
        _turn_id: Option<&TurnId>,
    ) -> Option<AgentEvent> {
        self.goal = goal.cloned();
        None
    }

    /// Whether the goal runs, when that isn't what was told last: for
    /// [`EventSink::goal_runs`](crate::driver::EventSink::goal_runs).
    pub fn news(&mut self) -> Option<bool> {
        let active = |goal: &GoalState| goal.status == GoalStatus::Active;
        let runs = self.goal.as_ref().is_some_and(active);
        (self.runs.replace(runs) != Some(runs)).then_some(runs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_goal_is_told_to_run_and_to_stop_once_each() {
        let goal = |status: GoalStatus| GoalState {
            id: "goal_1".to_owned(),
            objective: "Ship it".to_owned(),
            status,
            reason: None,
            rounds: 1,
            max_rounds: 20,
        };
        let mut cards = GoalCards::default();
        cards.told(Some(&goal(GoalStatus::Active)), None);
        assert_eq!(cards.news(), Some(true));
        cards.told(Some(&goal(GoalStatus::Active)), None);
        assert_eq!(cards.news(), None);
        cards.told(Some(&goal(GoalStatus::Paused)), None);
        assert_eq!(cards.news(), Some(false));
        cards.told(None, None);
        assert_eq!(cards.news(), None);
    }
}
