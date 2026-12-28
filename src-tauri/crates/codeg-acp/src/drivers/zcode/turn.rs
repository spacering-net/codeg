//! zcode driver: `turn`. Prompts, steers and turn ends.
//!
//! - **Delivery.** Each message is a command with an id of Codeg's. ZCode's
//!   answer means that it has it (`Admitted`); its row, or the header of the turn
//!   it began, that the agent has (`Accepted`); a refusal that it never will
//!   (`Rejected`). When nobody knows ([`ApiError::Unclear`]), the command's record
//!   does, and it may be sent again under its id.
//! - **A prompt** is sent to be [queued](super::types::Delivery::Queue): when a
//!   turn of the agent's own runs, it waits for that to end and stops nothing.
//! - **A steer** joins the turn that runs ([`Delivery::Guide`]). One that comes
//!   too late begins a turn of its own: nothing is lost, and that is its turn.
//! - **Turns.** A turn of ZCode's is one of Codeg's: that of the prompt that
//!   began it, or one the agent began (background work ended, a goal goes on).
//!   One that ZCode is at while a prompt waits belongs to the prompt's turn,
//!   which ends with its own.
//! - **Stop.** [`Command::Stop`] ends the turn that runs and holds back what
//!   waits. Every message of Codeg's that the agent hasn't is then taken out of
//!   the queue, and has to be gone from there before the next one is sent; what
//!   somebody else queued is kept ([`HeldQueue`]). The turn is over when its
//!   header says so, or no turn runs and none of Codeg's messages waits; ZCode's
//!   answer to the stop says neither. A stop also ends sending again.
//!
//! [`Turns`] keeps the books and does no I/O: the session calls it under its
//! lock and delivers the [`Effect`]s once that is released.
//!
//! [`ApiError::Unclear`]: super::transport::ApiError::Unclear
//! [`Command::Stop`]: super::types::Command::Stop
//! [`Delivery::Guide`]: super::types::Delivery::Guide
//! [`HeldQueue`]: super::types::HeldQueue

use codeg_protocol::agent::{DispatchOutcome, Failure, StopReason};

use super::rows::Turn;
use super::types::TurnState;
use crate::driver::{DispatchUpdate, TurnEnd, TurnRef};

/// What a dispatch became.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// A message, a goal or a compaction.
    Prompt,
    Steer,
}

/// A dispatch that ZCode has, or is being sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub op_id: String,
    pub turn: TurnRef,
    pub kind: OpKind,
    /// The command it is sent as.
    pub command_id: String,
    /// The agent has it.
    pub taken: bool,
}

/// What the session tells the TurnController, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    TurnEnded(TurnEnd),
    DispatchUpdate(DispatchUpdate),
    /// By its op id.
    SteerConsumed(String),
}

/// How a turn that is in this state ended.
pub fn stop_reason(state: TurnState) -> StopReason {
    match state {
        TurnState::CompletedInterrupted => StopReason::Cancelled,
        TurnState::Failed => StopReason::Error,
        TurnState::Running | TurnState::CompletedSuccess | TurnState::Unknown => {
            StopReason::EndTurn
        }
    }
}

/// The dispatches under way and the turn that runs (module docs).
#[derive(Debug, Default)]
pub struct Turns {
    ops: Vec<Op>,
    running: Option<Running>,
}

#[derive(Debug)]
struct Running {
    /// ZCode's name for it.
    zcode_turn: String,
    /// `None` while nobody has said which it is: Codeg has begun a turn whose
    /// prompt isn't here yet.
    turn: Option<TurnRef>,
}

impl Turns {
    /// The turn what comes now belongs to.
    pub fn current(&self) -> Option<&TurnRef> {
        self.running.as_ref()?.turn.as_ref()
    }

    /// Whether ZCode is at a turn.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// `op` is about to be sent.
    pub fn sent(&mut self, op: Op) {
        if let Some(running) = &mut self.running {
            running.turn.get_or_insert_with(|| op.turn.clone());
        }
        self.ops.push(op);
    }

    /// The dispatch sent as the command `command_id`.
    pub fn op_of(&self, command_id: &str) -> Option<&Op> {
        self.ops.iter().find(|op| op.command_id == command_id)
    }

    /// The dispatches the agent hasn't: what a stop takes out of the queue.
    pub fn waiting(&self) -> impl Iterator<Item = &Op> {
        self.ops.iter().filter(|op| !op.taken)
    }

    /// `op_id` is settled otherwise: refused, or taken out of the queue.
    pub fn forget(&mut self, op_id: &str) {
        self.ops.retain(|op| op.op_id != op_id);
    }

    /// Which of Codeg's turns `began` is. `None` when none of the prompts says
    /// so: then it is one the agent began
    /// ([`TurnHandle::agent_turn_started`](crate::driver::TurnHandle::agent_turn_started)).
    pub fn turn_of(&self, began: &Turn) -> Option<TurnRef> {
        let prompts = || self.waiting().filter(|op| op.kind == OpKind::Prompt);
        let command = began.header.source_command_id.as_deref();
        let own = prompts().find(|op| Some(op.command_id.as_str()) == command);
        own.or_else(|| prompts().next()).map(|op| op.turn.clone())
    }

    /// ZCode began a turn, which is Codeg's `turn`. The one that ran before has
    /// [ended](Self::ended): [`Rows`](super::rows::Rows) tells of no other turn
    /// first, also when that end was missed.
    pub fn began(&mut self, began: &Turn, turn: Option<TurnRef>) -> Vec<Effect> {
        debug_assert!(!self.is_running(), "{began:?} began too early");
        self.running = Some(Running {
            zcode_turn: began.id.clone(),
            turn,
        });
        let command = began.header.source_command_id.as_deref();
        command.map_or_else(Vec::new, |command| self.taken(command))
    }

    /// The agent has the message sent as `command_id`.
    pub fn taken(&mut self, command_id: &str) -> Vec<Effect> {
        let mut waiting = self.ops.iter_mut().filter(|op| !op.taken);
        let Some(op) = waiting.find(|op| op.command_id == command_id) else {
            return Vec::new();
        };
        op.taken = true;
        vec![match op.kind {
            OpKind::Steer => Effect::SteerConsumed(op.op_id.clone()),
            OpKind::Prompt => Effect::DispatchUpdate(DispatchUpdate {
                op_id: op.op_id.clone(),
                turn: op.turn.clone(),
                outcome: DispatchOutcome::Accepted,
            }),
        }]
    }

    /// The turn ZCode calls `zcode_turn` is over, and Codeg's with it, unless its
    /// own prompt still waits.
    pub fn ended(
        &mut self,
        zcode_turn: &str,
        stop_reason: StopReason,
        failure: Option<Failure>,
    ) -> Vec<Effect> {
        let is_it = |running: &Running| running.zcode_turn == zcode_turn;
        if !self.running.as_ref().is_some_and(is_it) {
            return Vec::new();
        }
        let Some(turn) = self.running.take().and_then(|running| running.turn) else {
            return Vec::new();
        };
        self.ops.retain(|op| !op.taken || op.turn != turn);
        let is_its_prompt = |op: &Op| op.kind == OpKind::Prompt && op.turn == turn;
        if self.waiting().any(is_its_prompt) {
            return Vec::new();
        }
        vec![Effect::TurnEnded(TurnEnd {
            turn,
            stop_reason,
            failure,
        })]
    }
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::TurnId;
    use serde_json::{json, Value};

    use super::*;
    use crate::drivers::zcode::rows::{Applied, News, Rows};
    use crate::drivers::zcode::types::{topic_of, Frame, RowId, RowsPage, TurnHeader};

    fn turn(id: &str) -> TurnRef {
        TurnRef {
            turn_id: TurnId::new(id),
            attempt: 0,
        }
    }

    fn op(id: &str, turn_id: &str, kind: OpKind) -> Op {
        Op {
            op_id: id.to_owned(),
            turn: turn(turn_id),
            kind,
            command_id: format!("cmd_{id}"),
            taken: false,
        }
    }

    /// ZCode's turn `id`, which the command of the dispatch `op` began.
    fn began(id: &str, op: Option<&str>) -> Turn {
        let command = op.map(|op| format!("cmd_{op}"));
        let header: TurnHeader = serde_json::from_value(json!({
            "origin": "userInput", "sourceCommandId": command, "state": "running",
        }))
        .unwrap();
        Turn {
            id: id.to_owned(),
            header,
        }
    }

    fn accepted(id: &str, turn_id: &str) -> Effect {
        Effect::DispatchUpdate(DispatchUpdate {
            op_id: id.to_owned(),
            turn: turn(turn_id),
            outcome: DispatchOutcome::Accepted,
        })
    }

    fn end(turns: &mut Turns, zcode_turn: &str) -> Vec<Effect> {
        turns.ended(zcode_turn, StopReason::EndTurn, None)
    }

    fn ended(turn_id: &str) -> Effect {
        Effect::TurnEnded(TurnEnd {
            turn: turn(turn_id),
            stop_reason: StopReason::EndTurn,
            failure: None,
        })
    }

    #[test]
    fn a_turn_is_that_of_the_prompt_that_began_it_and_of_its_steers() {
        let mut turns = Turns::default();
        turns.sent(op("a", "t1", OpKind::Prompt));
        let first = began("z1", Some("a"));
        assert_eq!(turns.turn_of(&first), Some(turn("t1")));
        assert_eq!(turns.began(&first, Some(turn("t1"))), [accepted("a", "t1")]);
        assert!(turns.taken("cmd_a").is_empty(), "once is enough");

        turns.sent(op("b", "t1", OpKind::Steer));
        assert_eq!(
            turns.taken("cmd_b"),
            [Effect::SteerConsumed("b".to_owned())]
        );
        assert_eq!(turns.current(), Some(&turn("t1")));
        assert!(end(&mut turns, "z0").is_empty(), "another one's end");
        assert_eq!(end(&mut turns, "z1"), [ended("t1")]);
        assert!(!turns.is_running());
        assert_eq!(turns.op_of("cmd_a"), None);
    }

    #[test]
    fn a_steer_that_comes_too_late_begins_a_turn_of_its_own() {
        let mut turns = Turns::default();
        turns.sent(op("a", "t1", OpKind::Prompt));
        turns.began(&began("z1", Some("a")), Some(turn("t1")));
        turns.sent(op("late", "t1", OpKind::Steer));
        assert_eq!(end(&mut turns, "z1"), [ended("t1")]);

        let own = began("z2", Some("late"));
        assert_eq!(turns.turn_of(&own), None);
        let consumed = [Effect::SteerConsumed("late".to_owned())];
        assert_eq!(turns.began(&own, Some(turn("agent"))), consumed);
        assert_eq!(end(&mut turns, "z2"), [ended("agent")]);
    }

    #[test]
    fn what_the_agent_does_while_a_prompt_waits_is_in_the_prompts_turn() {
        // The prompt comes while the agent is at something of its own, whose
        // turn Codeg couldn't begin any more.
        let mut turns = Turns::default();
        turns.began(&began("z1", None), None);
        assert_eq!(turns.current(), None);
        turns.sent(op("a", "t1", OpKind::Prompt));
        assert_eq!(turns.current(), Some(&turn("t1")));
        assert!(end(&mut turns, "z1").is_empty(), "the prompt still waits");

        let background = began("z2", None);
        assert_eq!(turns.turn_of(&background), Some(turn("t1")));
        turns.began(&background, Some(turn("t1")));
        assert!(end(&mut turns, "z2").is_empty());

        turns.began(&began("z3", Some("a")), Some(turn("t1")));
        assert_eq!(end(&mut turns, "z3"), [ended("t1")]);
    }

    #[test]
    fn a_turn_whose_end_was_missed_is_over_before_the_next_one_begins() {
        let header = |id: RowId, zcode_turn: &str, state: &str| {
            json!({
                "rowId": id, "turnId": zcode_turn, "kind": "turnHeader",
                "origin": "backgroundResult", "state": state,
            })
        };
        let snapshot = |seq: u64, last: Value| -> Frame {
            let rows = json!({ "window": [last], "totalCount": 9, "firstRowId": 1 });
            let snapshot = json!({ "sessionId": "s", "logEpoch": "e", "seq": seq, "rows": rows });
            let payload = json!({ "kind": "snapshot", "snapshot": snapshot });
            let topic = topic_of("s");
            let frame = json!({ "topic": topic, "fromSeq": 0, "toSeq": seq, "payload": payload });
            serde_json::from_value(frame).unwrap()
        };
        let mut rows = Rows::of_conversation("s");
        let mut turns = Turns::default();
        let mut hear = |applied: Applied| -> Vec<Effect> {
            let news = match applied {
                Applied::News(news) => news,
                missing => panic!("nothing is missing: {missing:?}"),
            };
            let effects = news.into_iter().flat_map(|news| match news {
                News::TurnBegan(began) => turns.began(&began, Some(turn(&began.id))),
                News::TurnEnded { turn, .. } => end(&mut turns, &turn.id),
                _ => Vec::new(),
            });
            effects.collect()
        };

        let opening = rows.apply(snapshot(1, header(1, "z1", "running")));
        assert!(hear(opening).is_empty());
        let later = rows.apply(snapshot(9, header(30, "z3", "running")));
        assert_eq!(later, Applied::Hole { before: 30 });
        let missing: RowsPage = serde_json::from_value(json!({
            "rows": [header(1, "z1", "completedSuccess")], "atSeq": 9, "atLogEpoch": "e",
            "hasMore": false,
        }))
        .unwrap();
        assert_eq!(hear(rows.fill(30, missing)), [ended("z1")]);
        assert_eq!(turns.current(), Some(&turn("z3")));
    }

    #[test]
    fn what_was_taken_out_of_the_queue_waits_no_more() {
        let mut turns = Turns::default();
        turns.sent(op("a", "t1", OpKind::Prompt));
        turns.began(&began("z1", Some("a")), Some(turn("t1")));
        turns.sent(op("b", "t2", OpKind::Prompt));
        let waiting: Vec<&str> = turns.waiting().map(|op| op.op_id.as_str()).collect();
        assert_eq!(waiting, ["b"]);
        turns.forget("b");
        assert_eq!(turns.waiting().count(), 0);
        assert_eq!(turns.turn_of(&began("z2", None)), None);
    }
}
