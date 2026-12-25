//! codex driver: `goal` (task D15). The thread's goal (`/goal`) as items.
//!
//! No item of Codex's is the goal, and the contract's session view has no
//! field for it: history shows each step of one as a `create_goal` or
//! `update_goal` tool call (`codeg_history::acp::codex_goal`), which the
//! clients group into the goal's card. [`GoalCards`] says the same live, from
//! `thread/goal/updated` and `thread/goal/cleared`.
//!
//! Codex repeats an unchanged goal after every tool call, with new token
//! counts: that updates the turn's card in place. It also says a resumed
//! thread's goal, or that it has none, once after `thread/resume`, so nothing
//! has to ask for it. The history on screen has that goal's card already,
//! under an id only the parser can count, so it makes none of its own; the
//! session is told apart from the cards that the goal runs
//! ([`GoalCards::news`]).

use chrono::{DateTime, Utc};
use codeg_history::acp::codex_goal::next_goal_marker;
use codeg_history::item_ids::codex::PROVIDER;
use codeg_protocol::agent::{AgentEvent, Item, ItemBody, ItemId, ItemStatus, TurnId};
use serde_json::Value;

use super::items::tool_call;
use super::types::ThreadGoal;

/// The card a goal's last step made.
#[derive(Debug)]
struct Card {
    id: ItemId,
    turn_id: Option<TurnId>,
    at: DateTime<Utc>,
    /// The step: the goal's status and objective.
    title: String,
    body: ItemBody,
    /// History's, not an item of the driver's.
    in_history: bool,
}

/// What the driver has said about the root thread's goal.
#[derive(Debug, Default)]
pub struct GoalCards {
    /// The objective of the goal that runs.
    open: Option<String>,
    last: Option<Card>,
    count: u64,
    /// The thread was resumed: its goal as it stands is still to come.
    resumed: bool,
    /// Whether the goal runs, as last told.
    runs: Option<bool>,
}

impl GoalCards {
    /// The thread is about to be resumed under a transcript that shows its
    /// history.
    pub fn resumed(&mut self) {
        self.resumed = true;
    }

    /// Whether the goal runs, when that isn't what was told last.
    pub fn news(&mut self) -> Option<bool> {
        let runs = self.open.is_some();
        (self.runs.replace(runs) != Some(runs)).then_some(runs)
    }

    /// The thread's goal is `goal` now (`None`: it was cleared), as the turn
    /// `turn_id` goes, when one does.
    pub fn told(
        &mut self,
        segment: &str,
        thread: &str,
        turn_id: Option<TurnId>,
        goal: Option<&ThreadGoal>,
    ) -> Option<AgentEvent> {
        let goal = goal.map_or(Value::Null, |goal| {
            serde_json::to_value(goal).unwrap_or(Value::Null)
        });
        let in_history = std::mem::take(&mut self.resumed) && turn_id.is_none();
        let marker = next_goal_marker(&mut self.open, &goal)?;
        if self.last.is_none() && self.open.is_none() && !in_history {
            // A goal that had ended or was paused before the thread opened:
            // history has its card.
            return None;
        }
        let input = serde_json::from_str(&marker.input_json).unwrap_or(Value::Null);
        let mut call = tool_call(marker.tool_name, input, None);
        call.title = Some(marker.title.clone());
        call.output = Some(marker.output_json);
        let body = ItemBody::ToolCall(Box::new(call));

        let same = self.last.take().filter(|card| {
            card.title == marker.title && (turn_id.is_none() || card.turn_id == turn_id)
        });
        let changed = same.as_ref().is_none_or(|card| card.body != body);
        let card = match same {
            Some(card) => Card { body, ..card },
            None => {
                self.count += 1;
                let at = Utc::now();
                // With the time: after a reconnect, the transcript still has
                // the cards of the driver before.
                let step = format!("{}.{}", at.timestamp_millis(), self.count);
                let id = format!("{segment}:{PROVIDER}:{thread}:~goal@{step}");
                Card {
                    id: ItemId::new(id),
                    turn_id,
                    at,
                    title: marker.title,
                    body,
                    in_history,
                }
            }
        };
        let card = self.last.insert(card);
        (changed && !card.in_history).then(|| AgentEvent::ItemUpsert {
            item: Item {
                id: card.id.clone(),
                turn_id: card.turn_id.clone(),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(card.at),
                body: card.body.clone(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::ThreadGoalStatus;
    use super::*;
    use codeg_protocol::agent::{ToolCall, ToolCanonical};
    use serde_json::json;

    fn goal(objective: &str, status: ThreadGoalStatus, tokens_used: i64) -> ThreadGoal {
        ThreadGoal {
            thread_id: "t".to_owned(),
            objective: objective.to_owned(),
            status,
            token_budget: None,
            tokens_used,
            time_used_seconds: 0,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn told(
        cards: &mut GoalCards,
        turn: Option<&str>,
        goal: Option<&ThreadGoal>,
    ) -> Option<(Item, ToolCall)> {
        match cards.told("s0", "t", turn.map(TurnId::new), goal)? {
            AgentEvent::ItemUpsert { item } => match item.body.clone() {
                ItemBody::ToolCall(call) => Some((item, *call)),
                other => panic!("not a tool call: {other:?}"),
            },
            other => panic!("not an item: {other:?}"),
        }
    }

    #[test]
    fn a_goals_steps_are_the_tool_calls_history_has() {
        let mut cards = GoalCards::default();
        let active = goal(" ship it ", ThreadGoalStatus::Active, 0);
        let (opened, call) = told(&mut cards, Some("t1"), Some(&active)).expect("a card");
        assert_eq!(opened.status, ItemStatus::Completed);
        assert_eq!(call.name, "create_goal");
        assert_eq!(call.canonical, ToolCanonical::Goal);
        assert_eq!(call.input, Some(json!({ "objective": "ship it" })));

        // The same goal, with more tokens: the turn's card, in place.
        let counted = goal("ship it", ThreadGoalStatus::Active, 900);
        let (updated, call) = told(&mut cards, Some("t1"), Some(&counted)).expect("an update");
        assert_eq!((&updated.id, updated.at), (&opened.id, opened.at));
        let output: Value = serde_json::from_str(&call.output.expect("an output")).unwrap();
        assert_eq!(output["goal"]["tokensUsed"], 900);
        assert!(told(&mut cards, Some("t1"), Some(&counted)).is_none(), "nothing new");
        assert!(told(&mut cards, None, Some(&counted)).is_none(), "nor between turns");

        // The next turn has its own card.
        let (next, _) = told(&mut cards, Some("t2"), Some(&counted)).expect("a card");
        assert_ne!(next.id, opened.id);

        let limited = goal("ship it", ThreadGoalStatus::BudgetLimited, 900);
        let (ended, call) = told(&mut cards, Some("t2"), Some(&limited)).expect("a card");
        assert_ne!(ended.id, next.id);
        assert_eq!(call.name, "update_goal");
        assert_eq!(
            call.input,
            Some(json!({ "status": "budget_limited", "objective": "ship it" }))
        );
        assert!(told(&mut cards, None, None).is_none(), "it had ended already");
    }

    #[test]
    fn a_cleared_goal_closes_its_card() {
        let mut cards = GoalCards::default();
        let active = goal("ship it", ThreadGoalStatus::Active, 0);
        told(&mut cards, Some("t1"), Some(&active)).expect("a card");
        let (cleared, call) = told(&mut cards, None, None).expect("a card");
        assert_eq!(cleared.turn_id, None);
        assert_eq!(call.name, "update_goal");
        assert_eq!(
            call.input,
            Some(json!({ "status": "complete", "objective": "ship it" }))
        );
    }

    #[test]
    fn the_goal_a_thread_is_resumed_with_is_historys() {
        let mut cards = GoalCards::default();
        cards.resumed();
        let active = goal("ship it", ThreadGoalStatus::Active, 5);
        assert!(told(&mut cards, None, Some(&active)).is_none());
        assert_eq!(cards.news(), Some(true));
        // Said again, with new counts.
        let counted = goal("ship it", ThreadGoalStatus::Active, 9);
        assert!(told(&mut cards, None, Some(&counted)).is_none());
        assert_eq!(cards.news(), None);

        // What becomes of it shows: a turn on it, and its end.
        let (_, call) = told(&mut cards, Some("t1"), Some(&counted)).expect("a card");
        assert_eq!(call.name, "create_goal");
        let paused = goal("ship it", ThreadGoalStatus::Paused, 9);
        let (_, call) = told(&mut cards, None, Some(&paused)).expect("a card");
        assert_eq!(call.name, "update_goal");
        assert_eq!(cards.news(), Some(false));

        // Resumed with none: history may still show one that was cleared.
        let mut cards = GoalCards::default();
        cards.resumed();
        assert!(told(&mut cards, None, None).is_none());
        assert_eq!(cards.news(), Some(false));
        assert!(told(&mut cards, None, Some(&active)).is_some(), "a new one");

        // Resumed with one that rests, which goes on.
        let mut cards = GoalCards::default();
        cards.resumed();
        assert!(told(&mut cards, None, Some(&paused)).is_none());
        assert_eq!(cards.news(), Some(false));
        assert!(told(&mut cards, None, Some(&active)).is_some());
        assert_eq!(cards.news(), Some(true));
    }

    #[test]
    fn a_goal_that_had_ended_when_the_thread_opened_is_historys() {
        let mut cards = GoalCards::default();
        for status in [ThreadGoalStatus::Complete, ThreadGoalStatus::Paused] {
            assert!(told(&mut cards, None, Some(&goal("ship it", status, 5))).is_none());
        }
        assert!(told(&mut cards, None, None).is_none());
        let active = goal("ship it", ThreadGoalStatus::Active, 5);
        let (_, call) = told(&mut cards, None, Some(&active)).expect("one that runs shows");
        assert_eq!(call.name, "create_goal");
    }
}
