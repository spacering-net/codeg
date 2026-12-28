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
//! them: the round that runs ends and none follows, so the driver reads the
//! goal it takes for running after every execution. Such a goal is shown as
//! paused, and goes on when the user says so (`/goal resume`), never by itself.
//!
//! [`OpenCodeApi::goal`]: super::client::OpenCodeApi::goal

use chrono::Utc;
use codeg_history::acp::codex_goal::{goal_marker, CodexGoalMarker};
use codeg_history::canonical::canonical_tool;
use codeg_history::history_events::NATIVE_CALL_ID_KEY;
use codeg_history::item_ids::opencode::{history_id, HistoryRef};
use codeg_protocol::agent::{
    AgentEvent, GoalAction, Item, ItemBody, ItemId, ItemStatus, ToolCall, TurnId,
};
use codeg_protocol::models::agent::AgentType;
use serde_json::{json, Map, Value};

use super::types::{CommandInput, Delivery, GoalState, GoalStatus, SessionMessage};

/// The command's name.
pub const COMMAND: &str = "goal";

/// The command that does `action`.
pub fn command(action: GoalAction) -> CommandInput {
    let text = match action {
        GoalAction::Pause => "pause",
        GoalAction::Resume => "resume",
        GoalAction::Clear => "clear",
    };
    CommandInput {
        name: COMMAND.to_owned(),
        text: text.to_owned(),
        files: Vec::new(),
        delivery: Delivery::Steer,
    }
}

/// Whether `payload`, a message's or an inbox item's, is one of the goal's
/// notices: what starts a round.
pub fn is_notice(payload: &Map<String, Value>) -> bool {
    notice_of(payload).is_some()
}

/// The goal a notice is of.
fn notice_of(payload: &Map<String, Value>) -> Option<&str> {
    let metadata = payload.get("metadata")?;
    let source = metadata.get("source")?.as_str()?;
    (source == COMMAND).then(|| metadata.get("goalID")?.as_str())?
}

/// The objective a notice quotes, for a goal whose state isn't known.
fn quoted_objective(text: &str) -> Option<String> {
    let (_, quoted) = text.split_once("<untrusted_objective>")?;
    let (objective, _) = quoted.split_once("</untrusted_objective>")?;
    let objective = objective.trim();
    let objective = objective
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    (!objective.is_empty()).then_some(objective)
}

/// The card of a goal's rounds.
#[derive(Debug)]
struct Card {
    goal_id: String,
    objective: String,
    /// Its closing step was told.
    closed: bool,
}

/// What the driver has said about the goal: the cards history makes of the
/// notices and of the goal's state (`V2GoalRuns` in the parser), under the same
/// ids.
///
/// A card opens with a goal's first notice and holds its rounds. The user's next
/// message ends it: a later round opens another. It is closed when the goal is
/// paused or complete, or when it is gone, which reads as complete. A goal that
/// is resumed before the user said anything else goes on in the same card.
#[derive(Debug)]
pub struct GoalCards {
    segment: String,
    session: String,
    goal: Option<GoalState>,
    /// Whether it runs, as last told.
    runs: Option<bool>,
    card: Option<Card>,
    /// The user said nothing since the card opened.
    in_stretch: bool,
    /// How many cards the session has.
    count: usize,
}

impl GoalCards {
    /// Those of `session`, whose items are keyed under `segment`.
    pub fn new(segment: &str, session: &str) -> Self {
        Self {
            segment: segment.to_owned(),
            session: session.to_owned(),
            goal: None,
            runs: None,
            card: None,
            in_stretch: false,
            count: 0,
        }
    }

    /// Start over from the session's messages `rows` and the goal it has now:
    /// the cards history shows for them.
    pub fn read(&mut self, rows: &[SessionMessage], goal: Option<GoalState>) -> Vec<AgentEvent> {
        self.goal = goal;
        self.card = None;
        self.in_stretch = false;
        self.count = 0;
        let mut cards: Vec<AgentEvent> = rows.iter().flat_map(|row| self.row(row, None)).collect();
        cards.extend(self.told(self.goal.clone().as_ref(), None));
        cards
    }

    /// The notice among the session's messages `rows` that the step `item` was
    /// told for, by its place. `None` for one that was told for the goal's state.
    pub fn row_of(&self, rows: &[SessionMessage], item: &ItemId) -> Option<usize> {
        let mut cards = Self::new(&self.segment, &self.session);
        cards.goal = self.goal.clone();
        rows.iter().position(|row| {
            let steps = cards.row(row, None);
            let is_it = |step: &AgentEvent| {
                matches!(step, AgentEvent::ItemUpsert { item: step } if step.id == *item)
            };
            steps.iter().any(is_it)
        })
    }

    /// The goal as last told.
    pub fn state(&self) -> Option<&GoalState> {
        self.goal.as_ref()
    }

    /// Whether the goal is being worked on.
    pub fn is_active(&self) -> bool {
        self.goal.as_ref().is_some_and(|goal| goal.status == GoalStatus::Active)
    }

    /// The session got the message `row` in the turn `turn_id`.
    pub fn row(&mut self, row: &SessionMessage, turn_id: Option<&TurnId>) -> Vec<AgentEvent> {
        match (row.kind.as_str(), row.data.as_object()) {
            ("user", Some(data)) => self.message(true, data, turn_id),
            ("synthetic", Some(data)) => self.message(false, data, turn_id),
            ("shell", _) => {
                self.in_stretch = false;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The agent gets a message in the turn `turn_id`: the user's, or a note of
    /// OpenCode's.
    pub fn message(
        &mut self,
        users: bool,
        payload: &Map<String, Value>,
        turn_id: Option<&TurnId>,
    ) -> Vec<AgentEvent> {
        self.in_stretch &= !users;
        let Some(goal_id) = notice_of(payload) else {
            return Vec::new();
        };
        let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
        let mut events = Vec::new();
        match &self.card {
            Some(card) if card.goal_id == goal_id && self.in_stretch => return events,
            Some(card) if card.goal_id == goal_id => {
                // The user spoke since. Only a pause ends the card there.
                if text.contains("The user resumed the goal.") {
                    events.extend(self.close_as("paused", turn_id));
                }
            }
            _ => events.extend(self.close_as("complete", turn_id)),
        }
        self.in_stretch = true;
        self.card = None;
        let known = self.goal.as_ref().filter(|goal| goal.id == goal_id);
        let objective = known
            .map(|goal| goal.objective.clone())
            .or_else(|| quoted_objective(text));
        let Some((objective, marker)) = objective.and_then(|objective| {
            let marker = step(goal_id, &objective, "active")?;
            Some((objective, marker))
        }) else {
            return events;
        };
        self.count += 1;
        self.card = Some(Card {
            goal_id: goal_id.to_owned(),
            objective,
            closed: false,
        });
        events.push(self.item(&format!("{goal_id}-{}", self.count), &marker, turn_id));
        events
    }

    /// The goal is `goal` now (`None`: it was cleared), as the turn `turn_id`
    /// goes, when one does. What changes about its card.
    pub fn told(
        &mut self,
        goal: Option<&GoalState>,
        turn_id: Option<&TurnId>,
    ) -> Option<AgentEvent> {
        self.goal = goal.cloned();
        let card = self.card.as_mut()?;
        let Some(goal) = goal.filter(|goal| goal.id == card.goal_id) else {
            let closing = self.close_as("complete", turn_id);
            self.card = None;
            return closing;
        };
        if goal.status == GoalStatus::Active {
            // Resumed: in this card, unless the user said something since.
            return (self.in_stretch && std::mem::take(&mut card.closed)).then(|| {
                AgentEvent::ItemClose {
                    item_id: self.item_id(&self.closing_ref()),
                    status: ItemStatus::Retracted,
                }
            });
        }
        card.closed = true;
        let marker = goal_marker(&serde_json::to_value(goal).ok()?)?;
        Some(self.item(&self.closing_ref(), &marker, turn_id))
    }

    /// Whether the goal runs, when that isn't what was told last: for
    /// [`EventSink::goal_runs`](crate::driver::EventSink::goal_runs).
    pub fn news(&mut self) -> Option<bool> {
        let runs = self.is_active();
        (self.runs.replace(runs) != Some(runs)).then_some(runs)
    }

    /// The closing step of the card, when there is one.
    fn close_as(&self, status: &str, turn_id: Option<&TurnId>) -> Option<AgentEvent> {
        let card = self.card.as_ref()?;
        let marker = step(&card.goal_id, &card.objective, status)?;
        Some(self.item(&self.closing_ref(), &marker, turn_id))
    }

    /// What the card's closing step goes by.
    fn closing_ref(&self) -> String {
        let goal_id = self.card.as_ref().map_or("", |card| card.goal_id.as_str());
        format!("{goal_id}-{}-end", self.count)
    }

    fn item_id(&self, reference: &str) -> ItemId {
        let call_id = &call_id(reference);
        history_id(&self.segment, &self.session, HistoryRef::ToolCall { call_id })
    }

    /// The step `marker`, as the tool call history makes of it.
    fn item(
        &self,
        reference: &str,
        marker: &CodexGoalMarker,
        turn_id: Option<&TurnId>,
    ) -> AgentEvent {
        let input: Option<Value> = serde_json::from_str(&marker.input_json).ok();
        let call = ToolCall {
            name: marker.tool_name.to_owned(),
            canonical: canonical_tool(AgentType::OpenCode, marker.tool_name, input.as_ref()),
            title: None,
            kind: None,
            input,
            input_streaming: None,
            output: Some(marker.output_json.clone()),
            images: Vec::new(),
            exit_code: None,
            changes: Vec::new(),
            terminal_ref: None,
            locations: Vec::new(),
            approval: None,
            subagent_ref: None,
            extra: Some(json!({ (NATIVE_CALL_ID_KEY): call_id(reference) })),
        };
        AgentEvent::ItemUpsert {
            item: Item {
                id: self.item_id(reference),
                turn_id: turn_id.cloned(),
                parent_id: None,
                status: ItemStatus::Completed,
                at: Some(Utc::now()),
                body: ItemBody::ToolCall(Box::new(call)),
            },
        }
    }
}

/// The id of the tool call history makes of the step `reference`.
fn call_id(reference: &str) -> String {
    format!("opencode-goal-{reference}")
}

/// A step of a goal whose state OpenCode doesn't have, or not as it was then.
fn step(goal_id: &str, objective: &str, status: &str) -> Option<CodexGoalMarker> {
    goal_marker(&json!({ "id": goal_id, "objective": objective, "status": status }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(id: &str, status: GoalStatus) -> GoalState {
        GoalState {
            id: id.to_owned(),
            objective: "Ship it".to_owned(),
            status,
            reason: None,
            rounds: 1,
            max_rounds: 20,
        }
    }

    fn notice(goal_id: &str, text: &str) -> Map<String, Value> {
        let Value::Object(payload) = json!({
            "text": text, "metadata": { "source": "goal", "goalID": goal_id },
        }) else {
            unreachable!()
        };
        payload
    }

    fn said() -> Map<String, Value> {
        Map::from_iter([("text".to_owned(), json!("How far is it?"))])
    }

    /// Each step as `(id, what it says)`: an item's status, or `-` for one that
    /// is taken back.
    fn steps(events: impl IntoIterator<Item = AgentEvent>) -> Vec<(String, String)> {
        let short = |id: &ItemId| {
            let id = id.as_str().strip_prefix("s0:opencode:ses_a:tool:opencode-goal-");
            id.expect("a goal's step").to_owned()
        };
        let step = |event: AgentEvent| match event {
            AgentEvent::ItemUpsert { item } => {
                let ItemBody::ToolCall(call) = &item.body else {
                    panic!("no tool call: {item:?}");
                };
                let output: Value = serde_json::from_str(call.output.as_ref().unwrap()).unwrap();
                let status = output["goal"]["status"].as_str().unwrap().to_owned();
                (short(&item.id), status)
            }
            AgentEvent::ItemClose { item_id, status } => {
                assert_eq!(status, ItemStatus::Retracted);
                (short(&item_id), "-".to_owned())
            }
            other => panic!("no step: {other:?}"),
        };
        events.into_iter().map(step).collect()
    }

    fn one(id: &str, says: &str) -> Vec<(String, String)> {
        vec![(id.to_owned(), says.to_owned())]
    }

    #[test]
    fn a_goal_is_told_to_run_and_to_stop_once_each() {
        let mut cards = GoalCards::new("s0", "ses_a");
        cards.told(Some(&goal("g1", GoalStatus::Active)), None);
        assert_eq!(cards.news(), Some(true));
        cards.told(Some(&goal("g1", GoalStatus::Active)), None);
        assert_eq!(cards.news(), None);
        cards.told(Some(&goal("g1", GoalStatus::Paused)), None);
        assert_eq!(cards.news(), Some(false));
        cards.told(None, None);
        assert_eq!(cards.news(), None);
    }

    #[test]
    fn a_goals_card_opens_with_its_first_round_and_closes_with_its_state() {
        let mut cards = GoalCards::new("s0", "ses_a");
        assert_eq!(cards.told(Some(&goal("g1", GoalStatus::Active)), None), None);
        let opened = cards.message(false, &notice("g1", "Go"), None);
        assert_eq!(steps(opened), one("g1-1", "active"));
        assert!(cards.message(false, &notice("g1", "Go on"), None).is_empty());

        // Paused and resumed with nothing said in between: the same card.
        let paused = cards.told(Some(&goal("g1", GoalStatus::Paused)), None);
        assert_eq!(steps(paused), one("g1-1-end", "paused"));
        let resumed = cards.told(Some(&goal("g1", GoalStatus::Active)), None);
        assert_eq!(steps(resumed), one("g1-1-end", "-"));
        assert_eq!(cards.told(Some(&goal("g1", GoalStatus::Active)), None), None);
        let notice_of_it = notice("g1", "The user resumed the goal.");
        assert!(cards.message(false, &notice_of_it, None).is_empty());

        let done = cards.told(Some(&goal("g1", GoalStatus::Complete)), None);
        assert_eq!(steps(done), one("g1-1-end", "complete"));
    }

    #[test]
    fn a_message_of_the_users_ends_the_card() {
        let mut cards = GoalCards::new("s0", "ses_a");
        cards.told(Some(&goal("g1", GoalStatus::Active)), None);
        cards.message(false, &notice("g1", "Go"), None);
        assert!(cards.message(true, &said(), None).is_empty());
        let next = cards.message(false, &notice("g1", "Go on"), None);
        assert_eq!(steps(next), one("g1-2", "active"));

        cards.told(Some(&goal("g1", GoalStatus::Paused)), None);
        cards.message(true, &said(), None);
        assert_eq!(cards.told(Some(&goal("g1", GoalStatus::Active)), None), None);
        let resumed = cards.message(false, &notice("g1", "The user resumed the goal."), None);
        assert_eq!(
            steps(resumed),
            [one("g1-2-end", "paused"), one("g1-3", "active")].concat()
        );
    }

    #[test]
    fn a_goal_that_is_replaced_or_cleared_reads_as_complete() {
        let mut cards = GoalCards::new("s0", "ses_a");
        cards.told(Some(&goal("g1", GoalStatus::Active)), None);
        // Set with a file: the user's own message.
        cards.message(true, &notice("g1", "Go"), None);
        let replaced = cards.told(Some(&goal("g2", GoalStatus::Active)), None);
        assert_eq!(steps(replaced), one("g1-1-end", "complete"));
        let next = cards.message(false, &notice("g2", "Go"), None);
        assert_eq!(steps(next), one("g2-2", "active"));
        assert_eq!(steps(cards.told(None, None)), one("g2-2-end", "complete"));
        assert_eq!(cards.told(None, None), None);
    }

    #[test]
    fn a_session_that_is_reopened_counts_on_from_its_messages() {
        let quoted = "<untrusted_objective>\nMake a &lt;b&gt; &amp; c\n</untrusted_objective>";
        let rows: Vec<SessionMessage> = serde_json::from_value(json!([
            {
                "id": "msg_1", "type": "synthetic", "text": quoted,
                "metadata": { "source": "goal", "goalID": "g0" },
            },
            { "id": "msg_2", "type": "user", "text": "And now?" },
            {
                "id": "msg_3", "type": "synthetic", "text": "Go",
                "metadata": { "source": "goal", "goalID": "g1" },
            },
        ]))
        .unwrap();
        let mut cards = GoalCards::new("s0", "ses_a");
        cards.read(&rows, Some(goal("g1", GoalStatus::Paused)));
        assert_eq!(cards.count, 2);
        assert_eq!(cards.news(), Some(false));
        // Resumed: the card history shows as paused goes on.
        let resumed = cards.told(Some(&goal("g1", GoalStatus::Active)), None);
        assert_eq!(steps(resumed), one("g1-2-end", "-"));
        let row_of = |step: &str| cards.row_of(&rows, &cards.item_id(step));
        assert_eq!((row_of("g0-1"), row_of("g1-2")), (Some(0), Some(2)));
        assert_eq!(row_of("g0-1-end"), Some(2), "the next goal's notice ended it");
        assert_eq!((row_of("g1-2-end"), row_of("g1-3")), (None, None));
        assert_eq!(quoted_objective(quoted).as_deref(), Some("Make a <b> & c"));
    }
}
