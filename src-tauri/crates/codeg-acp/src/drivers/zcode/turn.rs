//! zcode driver: `turn`. Prompts, steers and turn ends.
//!
//! - **Delivery.** Each message is a command with an id of Codeg's. ZCode's
//!   answer means that it has it (`Admitted`); its row, or the header of the turn
//!   it began, that the agent has (`Accepted`); a refusal that it never will
//!   (`Rejected`). When nobody knows ([`ApiError::Unclear`]), the command's record
//!   does, and it may be sent again under its id.
//! - **A prompt** is sent to be [queued](super::types::Delivery::Queue): when a
//!   turn of the agent's own runs, it waits for that to end and stops nothing.
//!   Only while a goal is worked on it is sent to join that ([`goal`]).
//! - **A steer** joins the turn that runs ([`Delivery::Guide`]). One that comes
//!   too late begins a turn of its own: nothing is lost, and that is its turn.
//! - **Turns.** A turn of ZCode's is one of Codeg's: that of the prompt that
//!   began it or joined it, or one the agent began (background work ended, a goal
//!   goes on). One that ZCode is at while a prompt waits belongs to the prompt's
//!   turn, which ends with its own.
//! - **Stop.** [`Command::Stop`] ends the turn that runs and holds back what
//!   waits. Every message of Codeg's that the agent hasn't is then taken out of
//!   the queue, and has to be gone from there before the next one is sent; what
//!   somebody else queued is kept ([`HeldQueue`]). The turn is over when the
//!   header of the one that runs says so, whoever began it, and no prompt waits;
//!   ZCode's answer to the stop says neither. A stop also ends sending again.
//!
//! [`Turns`] keeps the books and does no I/O: the session calls it under its
//! lock and delivers the [`Effect`]s once that is released.
//!
//! [`ApiError::Unclear`]: super::transport::ApiError::Unclear
//! [`Command::Stop`]: super::types::Command::Stop
//! [`Delivery::Guide`]: super::types::Delivery::Guide
//! [`HeldQueue`]: super::types::HeldQueue
//! [`goal`]: super::goal

use codeg_history::parsers::zcode::rows::PictureRow;
use codeg_protocol::agent::{DispatchOutcome, Failure, StopReason};

use super::rows::Turn;
use super::types::{new_command_id, Command, TurnState};
use crate::driver::{DispatchUpdate, TurnEnd, TurnRef};

/// What a dispatch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// It has a turn of its own: a message, a goal or a compaction.
    Prompt,
    /// It joins the turn that runs.
    Steer,
}

/// How far a dispatch has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Not sent yet.
    Preparing,
    /// Sent, and not answered: ZCode may have it.
    Sent,
    /// ZCode has it, and the agent hasn't.
    Waiting,
    /// The agent has it.
    Taken,
    /// The turn it was taken up in has ended.
    Over,
    /// It never got to the agent, and won't.
    Withdrawn,
}

/// A dispatch that ZCode has, or is being sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Op {
    pub op_id: String,
    pub turn: TurnRef,
    pub kind: OpKind,
    /// What it is sent as; another id when it has to be sent anew
    /// ([`Turns::anew`]).
    pub command_id: String,
    /// `None` until it goes out.
    pub command: Option<Command>,
    /// The pictures that go along.
    pub pictures: Vec<PictureRow>,
    pub stage: Stage,
    /// The user stopped it before the agent had it.
    pub stopped: bool,
    /// ZCode took it out of the queue for Codeg: when it is gone there, that is
    /// why.
    pub taken_out: bool,
    /// What the call that sends it has answered. Nobody asks for it any more
    /// once it is settled.
    returned: Option<DispatchOutcome>,
}

impl Op {
    /// One that is about to be sent.
    pub fn new(op_id: &str, turn: &TurnRef, kind: OpKind) -> Self {
        Self {
            op_id: op_id.to_owned(),
            turn: turn.clone(),
            kind,
            command_id: new_command_id(),
            command: None,
            pictures: Vec::new(),
            stage: Stage::Preparing,
            stopped: false,
            taken_out: false,
            returned: None,
        }
    }

    /// The agent may still get it, and hasn't so far.
    pub fn is_open(&self) -> bool {
        matches!(self.stage, Stage::Preparing | Stage::Sent | Stage::Waiting)
    }

    /// Nobody else sees to it: the call that sends it has returned, or gives up
    /// on it since the user stopped it.
    pub fn is_left(&self) -> bool {
        self.stopped || self.returned.is_some()
    }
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
    /// The user stopped it.
    stopped: bool,
}

impl Turns {
    /// The turn what comes now belongs to.
    pub fn current(&self) -> Option<&TurnRef> {
        self.running.as_ref()?.turn.as_ref()
    }

    /// ZCode's name for the turn that runs.
    pub fn zcode_turn(&self) -> Option<&str> {
        self.running.as_ref().map(|running| running.zcode_turn.as_str())
    }

    /// Whether ZCode is at a turn.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Whether ZCode is at a turn, or a prompt is on its way to one.
    pub fn is_busy(&self) -> bool {
        self.is_running() || self.prompts().next().is_some()
    }

    /// Whether a prompt is on its way to ZCode.
    pub fn is_sending(&self) -> bool {
        self.prompts().any(|op| !op.stopped && op.stage != Stage::Waiting)
    }

    /// Whether something the user stopped isn't over yet.
    pub fn is_stopping(&self) -> bool {
        self.is_stopped() || self.waiting().any(|op| op.stopped)
    }

    /// Whether the user stopped the turn that runs.
    pub fn is_stopped(&self) -> bool {
        self.running.as_ref().is_some_and(|running| running.stopped)
    }

    /// The prompts the agent hasn't.
    fn prompts(&self) -> impl Iterator<Item = &Op> {
        self.waiting().filter(|op| op.kind == OpKind::Prompt)
    }

    /// The dispatches the agent hasn't: what a stop takes out of the queue.
    pub fn waiting(&self) -> impl Iterator<Item = &Op> {
        self.ops.iter().filter(|op| op.is_open())
    }

    pub fn op(&self, op_id: &str) -> Option<&Op> {
        self.ops.iter().find(|op| op.op_id == op_id)
    }

    fn op_mut(&mut self, op_id: &str) -> Option<&mut Op> {
        self.ops.iter_mut().find(|op| op.op_id == op_id)
    }

    /// Whether the agent may still get `op_id`, and hasn't so far.
    pub fn is_open(&self, op_id: &str) -> bool {
        self.op(op_id).is_some_and(Op::is_open)
    }

    /// `op` is about to be sent.
    pub fn add(&mut self, op: Op) {
        if let Some(running) = &mut self.running {
            running.turn.get_or_insert_with(|| op.turn.clone());
        }
        self.ops.push(op);
    }

    /// `op_id` goes out now as `command`. `None` when it was stopped before: it
    /// never does.
    pub fn goes_out(&mut self, op_id: &str, command: Command) -> Option<&Op> {
        let op = self.op_mut(op_id).filter(|op| op.stage == Stage::Preparing)?;
        op.stage = Stage::Sent;
        op.command = Some(command);
        Some(op)
    }

    /// `op_id`, which certainly isn't at ZCode any more, goes out once more as
    /// `command`, under an id of its own. `None` when it is stopped, or settled.
    pub fn anew(&mut self, op_id: &str, command: Command) -> Option<&Op> {
        let can_go = |op: &&mut Op| op.is_open() && !op.stopped;
        let op = self.op_mut(op_id).filter(can_go)?;
        op.stage = Stage::Sent;
        op.command_id = new_command_id();
        op.command = Some(command);
        op.taken_out = false;
        Some(op)
    }

    /// ZCode takes `op_id` out of the queue for Codeg.
    pub fn takes_out(&mut self, op_id: &str) {
        if let Some(op) = self.op_mut(op_id) {
            op.taken_out = true;
        }
    }

    /// ZCode has `op_id`.
    pub fn has(&mut self, op_id: &str) {
        if let Some(op) = self.op_mut(op_id).filter(|op| op.stage == Stage::Sent) {
            op.stage = Stage::Waiting;
        }
    }

    /// The call that sent `op_id` returns: what it answers. One that is still
    /// open is kept, for its delivery and its turn's end.
    pub fn returned(&mut self, op_id: &str) -> DispatchOutcome {
        let Some(op) = self.op_mut(op_id) else {
            return DispatchOutcome::Unknown;
        };
        let outcome = match op.stage {
            Stage::Taken | Stage::Over => DispatchOutcome::Accepted,
            Stage::Waiting | Stage::Withdrawn => DispatchOutcome::Admitted,
            Stage::Preparing | Stage::Sent => DispatchOutcome::Unknown,
        };
        op.returned = Some(outcome.clone());
        self.sweep();
        outcome
    }

    /// `op_id` is settled otherwise: refused, or answered by Codeg. What ZCode is
    /// at isn't in its turn, then.
    pub fn forget(&mut self, op_id: &str) {
        let Some(at) = self.ops.iter().position(|op| op.op_id == op_id) else {
            return;
        };
        let op = self.ops.remove(at);
        let has_its = |running: &&mut Running| {
            op.kind == OpKind::Prompt && !running.stopped && running.turn.as_ref() == Some(&op.turn)
        };
        if let Some(running) = self.running.as_mut().filter(has_its) {
            running.turn = None;
        }
    }

    /// Forget the dispatches that are settled and that nobody asks for any more.
    fn sweep(&mut self) {
        let is_settled = |op: &Op| matches!(op.stage, Stage::Over | Stage::Withdrawn);
        self.ops.retain(|op| op.returned.is_none() || !is_settled(op));
    }

    /// Which of Codeg's turns `began` is. `None` when none of the prompts says
    /// so: then it is one the agent began
    /// ([`TurnHandle::agent_turn_started`](crate::driver::TurnHandle::agent_turn_started)).
    pub fn turn_of(&self, began: &Turn) -> Option<TurnRef> {
        let command = began.header.source_command_id.as_deref();
        let own = self.prompts().find(|op| Some(op.command_id.as_str()) == command);
        own.or_else(|| self.prompts().find(|op| !op.stopped))
            .map(|op| op.turn.clone())
    }

    /// ZCode began a turn, which is Codeg's `turn`. The one that ran before has
    /// [ended](Self::ended): [`Rows`](super::rows::Rows) tells of no other turn
    /// first, also when that end was missed. It is over with what the user stopped
    /// when it began with that: a message may overtake the stop behind it.
    pub fn began(&mut self, began: &Turn, turn: Option<TurnRef>) -> Vec<Effect> {
        debug_assert!(!self.is_running(), "{began:?} began too early");
        let command = began.header.source_command_id.as_deref();
        let mut sent = self.ops.iter().filter(|op| op.is_open());
        let stopped = sent.any(|op| op.stopped && Some(op.command_id.as_str()) == command);
        self.running = Some(Running {
            zcode_turn: began.id.clone(),
            turn,
            stopped,
        });
        command.map_or_else(Vec::new, |command| self.taken(command))
    }

    /// Whether the turn that runs is nobody's so far, and won't be a prompt's: the
    /// agent began it.
    pub fn needs_turn(&self) -> bool {
        let is_nobodys = |running: &Running| running.turn.is_none();
        self.running.as_ref().is_some_and(is_nobodys) && !self.prompts().any(|op| !op.stopped)
    }

    /// The turn that runs is `turn`, which the agent began.
    pub fn adopt(&mut self, turn: TurnRef) {
        if let Some(running) = &mut self.running {
            running.turn = Some(turn);
        }
    }

    /// The agent has the message sent as `command_id`. A prompt that joined the
    /// turn that runs goes on with that as its own.
    pub fn taken(&mut self, command_id: &str) -> Vec<Effect> {
        let mut waiting = self.ops.iter_mut().filter(|op| op.is_open());
        let Some(op) = waiting.find(|op| op.command_id == command_id) else {
            return Vec::new();
        };
        op.stage = Stage::Taken;
        if op.kind == OpKind::Steer {
            return vec![Effect::SteerConsumed(op.op_id.clone())];
        }
        if let Some(running) = &mut self.running {
            running.turn = Some(op.turn.clone());
        }
        // Only what was said to be admitted is told to be more by now.
        if op.returned != Some(DispatchOutcome::Admitted) {
            return Vec::new();
        }
        vec![Effect::DispatchUpdate(DispatchUpdate {
            op_id: op.op_id.clone(),
            turn: op.turn.clone(),
            outcome: DispatchOutcome::Accepted,
        })]
    }

    /// The turn ZCode calls `zcode_turn` is over, and Codeg's with it, unless its
    /// own prompt still waits. It is `cancelled` when the user stopped it, however
    /// it ended.
    pub fn ended(
        &mut self,
        zcode_turn: &str,
        stop_reason: StopReason,
        failure: Option<Failure>,
    ) -> Vec<Effect> {
        let is_it = |running: &mut Running| running.zcode_turn == zcode_turn;
        let Some(running) = self.running.take_if(is_it) else {
            return Vec::new();
        };
        for op in &mut self.ops {
            if op.stage == Stage::Taken {
                op.stage = Stage::Over;
            }
        }
        self.sweep();
        let Some(turn) = running.turn else {
            return Vec::new();
        };
        if self.prompts().any(|op| op.turn == turn) {
            return Vec::new();
        }
        vec![match running.stopped {
            true => end(turn, StopReason::Cancelled, None),
            false => end(turn, stop_reason, failure),
        }]
    }

    /// The user stops: the turn that runs and all the agent hasn't got. What
    /// wasn't sent never is, and its turn is over.
    pub fn stop(&mut self) -> Vec<Effect> {
        if let Some(running) = &mut self.running {
            running.stopped = true;
        }
        for op in self.ops.iter_mut().filter(|op| op.is_open()) {
            op.stopped = true;
        }
        self.withdraw(|op| op.stage == Stage::Preparing, StopReason::Cancelled, None)
    }

    /// The agent never gets `op_id`: it was taken out of the queue, or got lost.
    /// A prompt's turn is over with it, `cancelled` when the user stopped it.
    pub fn withdrawn(
        &mut self,
        op_id: &str,
        stop_reason: StopReason,
        failure: Option<Failure>,
    ) -> Vec<Effect> {
        self.withdraw(|op| op.op_id == op_id, stop_reason, failure)
    }

    /// The agent had `op_id` and is done with it, though no row tells of that, and
    /// is at nothing now: as if the rows had told of its turn.
    pub fn done(
        &mut self,
        op_id: &str,
        stop_reason: StopReason,
        failure: Option<Failure>,
    ) -> Vec<Effect> {
        debug_assert!(!self.is_running(), "{op_id} is done while a turn runs");
        let Some(op) = self.op(op_id).filter(|op| op.is_open()) else {
            return Vec::new();
        };
        let (command_id, stopped) = (op.command_id.clone(), op.stopped);
        self.running = Some(Running {
            zcode_turn: String::new(),
            turn: None,
            stopped,
        });
        let mut effects = self.taken(&command_id);
        effects.extend(self.ended("", stop_reason, failure));
        effects
    }

    /// The session says nothing more: the turn that runs, and all that was sent
    /// and that the agent hasn't got, are over.
    pub fn settle(&mut self, stop_reason: StopReason, failure: Option<Failure>) -> Vec<Effect> {
        let mut effects = self.withdraw(|_| true, stop_reason, failure.clone());
        if let Some(zcode_turn) = self.zcode_turn().map(str::to_owned) {
            effects.extend(self.ended(&zcode_turn, stop_reason, failure));
        }
        effects
    }

    fn withdraw(
        &mut self,
        which: impl Fn(&Op) -> bool,
        stop_reason: StopReason,
        failure: Option<Failure>,
    ) -> Vec<Effect> {
        let mut prompts = self.ops.iter().filter(|op| op.kind == OpKind::Prompt);
        // Whether what runs is in a turn the agent began.
        let mut is_agents =
            self.current().is_some_and(|turn| prompts.all(|op| op.turn != *turn));
        let mut effects = Vec::new();
        for op in self.ops.iter_mut().filter(|op| op.is_open() && which(op)) {
            op.stage = Stage::Withdrawn;
            if op.kind == OpKind::Steer {
                continue;
            }
            if let Some(running) = &mut self.running {
                let is_both = running.stopped && op.stopped;
                if is_both && std::mem::take(&mut is_agents) {
                    // Nobody has the agent's turn open since there is a prompt, and
                    // the stop is over when that, too, has ended.
                    running.turn = Some(op.turn.clone());
                }
                if running.turn.as_ref() == Some(&op.turn) {
                    // What runs in its turn, and is stopped too, ends that.
                    if running.stopped {
                        continue;
                    }
                    running.turn = None;
                }
            }
            effects.push(match op.stopped {
                true => end(op.turn.clone(), StopReason::Cancelled, None),
                false => end(op.turn.clone(), stop_reason, failure.clone()),
            });
        }
        self.sweep();
        effects
    }
}

fn end(turn: TurnRef, stop_reason: StopReason, failure: Option<Failure>) -> Effect {
    Effect::TurnEnded(TurnEnd {
        turn,
        stop_reason,
        failure,
    })
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{FailureClass, TurnId};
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

    /// Add the dispatch `id` of the turn `turn_id`, and send it as `cmd_<id>`.
    fn send(turns: &mut Turns, id: &str, turn_id: &str, kind: OpKind) {
        turns.add(Op {
            command_id: format!("cmd_{id}"),
            ..Op::new(id, &turn(turn_id), kind)
        });
        let command = Command::Compact {
            model_selection: None,
        };
        assert!(turns.goes_out(id, command).is_some());
        turns.has(id);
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
        ended_as(turn_id, StopReason::EndTurn)
    }

    fn ended_as(turn_id: &str, stop_reason: StopReason) -> Effect {
        super::end(turn(turn_id), stop_reason, None)
    }

    #[test]
    fn a_turn_is_that_of_the_prompt_that_began_it_and_of_its_steers() {
        let mut turns = Turns::default();
        send(&mut turns, "a", "t1", OpKind::Prompt);
        assert_eq!(turns.returned("a"), DispatchOutcome::Admitted);
        let first = began("z1", Some("a"));
        assert_eq!(turns.turn_of(&first), Some(turn("t1")));
        assert_eq!(turns.began(&first, Some(turn("t1"))), [accepted("a", "t1")]);
        assert!(turns.taken("cmd_a").is_empty(), "once is enough");

        send(&mut turns, "b", "t1", OpKind::Steer);
        assert_eq!(
            turns.taken("cmd_b"),
            [Effect::SteerConsumed("b".to_owned())]
        );
        assert_eq!(turns.current(), Some(&turn("t1")));
        assert!(end(&mut turns, "z0").is_empty(), "another one's end");
        assert_eq!(end(&mut turns, "z1"), [ended("t1")]);
        assert!(!turns.is_running());
        assert_eq!(turns.op("a"), None);
        assert_eq!(turns.returned("b"), DispatchOutcome::Accepted);
        assert_eq!(turns.op("b"), None);
    }

    #[test]
    fn only_what_was_said_to_be_admitted_is_told_to_be_accepted() {
        let mut turns = Turns::default();
        // The row comes before the call has returned: its answer says it.
        send(&mut turns, "a", "t1", OpKind::Prompt);
        assert!(turns.began(&began("z1", Some("a")), Some(turn("t1"))).is_empty());
        assert_eq!(end(&mut turns, "z1"), [ended("t1")]);
        assert_eq!(turns.returned("a"), DispatchOutcome::Accepted);

        // Nobody knew, and that has been said.
        turns.add(Op::new("b", &turn("t2"), OpKind::Prompt));
        assert_eq!(turns.returned("b"), DispatchOutcome::Unknown);
        let id = turns.op("b").unwrap().command_id.clone();
        assert!(turns.taken(&id).is_empty());
    }

    #[test]
    fn a_steer_that_comes_too_late_begins_a_turn_of_its_own() {
        let mut turns = Turns::default();
        send(&mut turns, "a", "t1", OpKind::Prompt);
        turns.began(&began("z1", Some("a")), Some(turn("t1")));
        send(&mut turns, "late", "t1", OpKind::Steer);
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
        assert!(turns.needs_turn());
        send(&mut turns, "a", "t1", OpKind::Prompt);
        assert!(!turns.needs_turn());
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
    fn a_prompt_that_joins_what_the_agent_does_has_that_turn() {
        let mut turns = Turns::default();
        turns.began(&began("z1", None), Some(turn("agent")));
        send(&mut turns, "a", "t1", OpKind::Prompt);
        assert_eq!(turns.current(), Some(&turn("agent")));
        turns.taken("cmd_a");
        assert_eq!(turns.current(), Some(&turn("t1")));
        assert_eq!(end(&mut turns, "z1"), [ended("t1")]);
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
    fn a_stop_ends_what_runs_and_what_waits() {
        let mut turns = Turns::default();
        send(&mut turns, "a", "t1", OpKind::Prompt);
        turns.began(&began("z1", Some("a")), Some(turn("t1")));
        send(&mut turns, "b", "t2", OpKind::Prompt);
        turns.add(Op::new("c", &turn("t3"), OpKind::Prompt));

        // What wasn't sent never is.
        let cancelled = |id: &str| ended_as(id, StopReason::Cancelled);
        assert_eq!(turns.stop(), [cancelled("t3")]);
        let command = Command::PauseGoal {};
        assert!(turns.goes_out("c", command.clone()).is_none());
        let waiting: Vec<&str> = turns.waiting().map(|op| op.op_id.as_str()).collect();
        assert_eq!(waiting, ["b"]);
        assert!(turns.anew("b", command).is_none(), "nothing is sent again");

        // However it says it ended.
        assert_eq!(end(&mut turns, "z1"), [cancelled("t1")]);
        assert!(turns.is_stopping());
        let failure = Some(Failure::new(FailureClass::Other, "gone"));
        assert_eq!(
            turns.withdrawn("b", StopReason::Error, failure),
            [cancelled("t2")]
        );
        assert!(!turns.is_stopping());
        assert_eq!(turns.turn_of(&began("z2", None)), None);
    }

    #[test]
    fn a_stop_is_over_when_the_agents_turn_and_the_prompt_behind_it_are() {
        let cancelled = |id: &str| ended_as(id, StopReason::Cancelled);
        let is_out = |turns: &mut Turns| turns.withdrawn("a", StopReason::Cancelled, None);
        for is_out_first in [true, false] {
            let mut turns = Turns::default();
            turns.began(&began("z1", None), Some(turn("agent")));
            send(&mut turns, "a", "t1", OpKind::Prompt);
            assert!(turns.stop().is_empty());
            if is_out_first {
                assert!(is_out(&mut turns).is_empty(), "the agent is still at it");
                assert!(turns.is_stopping());
                assert_eq!(end(&mut turns, "z1"), [cancelled("t1")]);
            } else {
                assert_eq!(end(&mut turns, "z1"), [cancelled("agent")]);
                assert!(turns.is_stopping());
                assert_eq!(is_out(&mut turns), [cancelled("t1")]);
            }
            assert!(!turns.is_stopping());
        }
    }

    #[test]
    fn what_no_row_tells_of_was_delivered_all_the_same() {
        let mut turns = Turns::default();
        send(&mut turns, "a", "t1", OpKind::Prompt);
        assert_eq!(turns.returned("a"), DispatchOutcome::Admitted);
        let told = [accepted("a", "t1"), ended("t1")];
        assert_eq!(turns.done("a", StopReason::EndTurn, None), told);
        assert!(turns.done("a", StopReason::EndTurn, None).is_empty());
        assert!(!turns.is_busy());

        send(&mut turns, "b", "t2", OpKind::Steer);
        let consumed = [Effect::SteerConsumed("b".to_owned())];
        assert_eq!(turns.done("b", StopReason::EndTurn, None), consumed);
    }

    #[test]
    fn a_message_that_overtakes_the_stop_begins_a_stopped_turn() {
        let mut turns = Turns::default();
        send(&mut turns, "a", "t1", OpKind::Prompt);
        assert!(turns.stop().is_empty());
        let own = began("z1", Some("a"));
        assert_eq!(turns.turn_of(&own), Some(turn("t1")));
        turns.began(&own, Some(turn("t1")));
        assert!(turns.is_stopped());
        let cancelled = [ended_as("t1", StopReason::Cancelled)];
        assert_eq!(end(&mut turns, "z1"), cancelled);

        // What the agent begins after that goes on.
        turns.began(&began("z2", None), Some(turn("agent")));
        assert!(!turns.is_stopped());
    }

    #[test]
    fn a_turn_ends_once() {
        // What the agent is at goes on in the prompt's turn, until the prompt is
        // lost: that ends its turn, and what runs is the agent's own.
        let lost = Failure::new(FailureClass::Transport, "lost");
        let mut turns = Turns::default();
        turns.began(&began("z1", None), None);
        send(&mut turns, "a", "t1", OpKind::Prompt);
        let over = super::end(turn("t1"), StopReason::Error, Some(lost.clone()));
        let gone = || Some(lost.clone());
        assert_eq!(turns.withdrawn("a", StopReason::Error, gone()), [over]);
        assert!(turns.needs_turn());
        assert!(end(&mut turns, "z1").is_empty());

        // Both stopped: what runs is the last of it.
        turns.began(&began("z2", None), None);
        send(&mut turns, "b", "t2", OpKind::Prompt);
        turns.stop();
        assert!(turns.withdrawn("b", StopReason::Cancelled, None).is_empty());
        let cancelled = [ended_as("t2", StopReason::Cancelled)];
        assert_eq!(end(&mut turns, "z2"), cancelled);

        // The same when the session is gone.
        turns.began(&began("z3", None), None);
        send(&mut turns, "c", "t3", OpKind::Prompt);
        let over = super::end(turn("t3"), StopReason::Error, gone());
        assert_eq!(turns.settle(StopReason::Error, gone()), [over]);
        assert!(turns.settle(StopReason::Error, gone()).is_empty());
    }

    #[test]
    fn a_refused_prompt_leaves_what_runs_to_the_agent() {
        let mut turns = Turns::default();
        turns.began(&began("z1", None), None);
        send(&mut turns, "a", "t1", OpKind::Prompt);
        turns.forget("a");
        assert!(turns.needs_turn());
        turns.adopt(turn("agent"));
        assert_eq!(end(&mut turns, "z1"), [ended("agent")]);
    }
}
