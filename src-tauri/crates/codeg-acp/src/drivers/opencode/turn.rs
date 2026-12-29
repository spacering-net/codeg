//! opencode driver: `turn`. Prompts, steers and turn ends.
//!
//! - **Delivery.** Each message has an id of Codeg's, so sending it again after
//!   a lost answer is safe, and what became of it is always known. OpenCode's
//!   answer means it is in the session's inbox (`Admitted`); the event
//!   `session.inbox.delivered` means the agent has it (`Accepted`); a refusal
//!   means it never will (`Rejected`). The event may come before the call that
//!   sent the message returns, and is what that answers then; only one that
//!   answered `Admitted` is told later. A compaction is asked for once: it may
//!   join one that waits, whose id it goes by then ([`compact`]).
//! - **Turns.** One execution is one turn, from `session.execution.started` to
//!   its end. A steer joins the one that runs. An execution none of Codeg's
//!   prompts started (a background job's end, another client) is a turn the
//!   agent started ([`Turns::needs_turn`]). One that takes up several prompts is
//!   the turn of each, and ends them all.
//! - **A goal that is resumed** goes on with a message OpenCode sends itself.
//!   That has an op like any other ([`OpKind::Resume`]), so that a stop takes it
//!   back; the execution it starts is a turn the agent started.
//! - **A steer that comes too late** starts an execution of its own: nothing is
//!   lost, and that execution is a turn the agent started. The turn the steer
//!   was meant for is over, and isn't told to end again.
//! - **Stop.** Whatever `interrupt` answers, every message of Codeg's that
//!   isn't delivered yet is taken out of the inbox. The turn is over when the
//!   execution's end arrives, or the session turns out to be idle; the answer
//!   to the call says neither. Nothing is sent again after a stop, and nothing
//!   new before what was taken back is known to be out of the inbox, which is
//!   tried until it is. What was on its way to OpenCode when the user stopped
//!   may come in behind it: the call that sent it takes it back, and what it
//!   started is nobody's turn. An execution that began after the stop with
//!   anything else goes on, though it takes up what was stopped.
//! - **An execution that ends without its prompt** (it failed before the agent
//!   got that far, or it was stopped elsewhere) leaves the prompt in the inbox,
//!   and OpenCode doesn't try it again by itself. The session takes it out, and
//!   its turn ends as the execution did, when that failed ([`Turns::left`]).
//!
//! [`Turns`] keeps the books and does no I/O: the session calls it under its
//! lock and delivers the [`Effect`]s once that is released.
//!
//! [`compact`]: super::client::OpenCodeApi::compact

use std::collections::HashSet;

use codeg_protocol::agent::{DispatchOutcome, Failure, StopReason};

use crate::driver::{DispatchUpdate, TurnEnd, TurnRef};

/// What a dispatch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// It has a turn of its own: a message, a command, or `/compact`.
    Prompt,
    /// It joins the turn that runs.
    Steer,
    /// The user has the goal go on.
    Resume,
}

/// How far a dispatch has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Not sent yet.
    Preparing,
    /// Sent, and not answered: OpenCode may have it.
    Sent,
    /// In the session's inbox.
    Waiting,
    /// The agent has it.
    Delivered,
    /// The execution that took it up has ended.
    Over,
    /// It never got to the agent, and won't.
    Withdrawn,
}

/// A dispatch that OpenCode has, or is being sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub op_id: String,
    /// A prompt's own turn, which ends with it. The others have none.
    pub turn: Option<TurnRef>,
    pub kind: OpKind,
    /// Its message: Codeg's id, or for a command what OpenCode called the one
    /// it sent, once that is known. Two compactions may share one, and are
    /// both delivered with it.
    pub message_id: Option<String>,
    pub stage: Stage,
    /// The user stopped it before the agent had it.
    pub stopped: bool,
    /// The call that sends it has returned: nobody asks for it any more once it
    /// is settled.
    returned: bool,
    /// It returned `Admitted`: the delivery goes as `dispatch_update`.
    admitted: bool,
}

impl Op {
    /// One that is about to be sent: a prompt as `turn`, a steer into it.
    pub fn new(op_id: &str, turn: &TurnRef, kind: OpKind, message_id: Option<String>) -> Self {
        Self {
            turn: (kind == OpKind::Prompt).then(|| turn.clone()),
            message_id,
            ..Self::of(op_id, kind)
        }
    }

    /// The goal is about to be resumed. Its message is OpenCode's to name.
    pub fn resume(op_id: &str) -> Self {
        Self::of(op_id, OpKind::Resume)
    }

    fn of(op_id: &str, kind: OpKind) -> Self {
        Self {
            op_id: op_id.to_owned(),
            turn: None,
            kind,
            message_id: None,
            stage: Stage::Preparing,
            stopped: false,
            returned: false,
            admitted: false,
        }
    }

    /// The agent may still get it, and hasn't so far.
    fn is_open(&self) -> bool {
        matches!(self.stage, Stage::Preparing | Stage::Sent | Stage::Waiting)
    }

    fn is(&self, message_id: &str) -> bool {
        self.message_id.as_deref() == Some(message_id)
    }

    /// The user stopped it, and it may still come in: the call that sends it
    /// hasn't returned.
    fn is_late(&self) -> bool {
        self.stopped && !self.returned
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

/// The execution that runs.
#[derive(Debug, Default)]
struct Execution {
    /// The last is the current one.
    turns: Vec<TurnRef>,
    /// The messages it has taken up so far.
    taken: Vec<String>,
    /// The user stopped it.
    stopped: bool,
}

/// The dispatches under way and the execution that runs (module docs).
#[derive(Debug, Default)]
pub struct Turns {
    ops: Vec<Op>,
    execution: Option<Execution>,
    /// The messages that an execution took up after others.
    joined: HashSet<String>,
}

impl Turns {
    /// The turn what comes now belongs to.
    pub fn current(&self) -> Option<&TurnRef> {
        self.execution.as_ref()?.turns.last()
    }

    /// Whether an execution runs.
    pub fn is_running(&self) -> bool {
        self.execution.is_some()
    }

    /// Whether an execution runs, or a prompt is on its way to one.
    pub fn is_busy(&self) -> bool {
        self.is_running() || self.prompts().next().is_some()
    }

    /// Whether a prompt isn't in the inbox yet: what is sent meanwhile would
    /// go ahead of it.
    pub fn is_sending(&self) -> bool {
        self.prompts().any(|op| matches!(op.stage, Stage::Preparing | Stage::Sent))
    }

    /// Whether something the user stopped isn't over yet.
    pub fn is_stopping(&self) -> bool {
        self.is_stopped() || self.ops.iter().any(|op| op.stopped && op.is_open())
    }

    /// Whether the user stopped the execution that runs.
    pub fn is_stopped(&self) -> bool {
        self.execution.as_ref().is_some_and(|execution| execution.stopped)
    }

    /// Whether the execution that runs began with the message `message_id`, which
    /// the user had stopped.
    pub fn began_stopped(&self, message_id: &str) -> bool {
        let first = self.execution.as_ref().and_then(|execution| execution.taken.first());
        self.is_stopped() && first.is_some_and(|id| id == message_id)
    }

    /// Whether an execution that was at work took up the message `message_id`.
    pub fn has_joined(&self, message_id: &str) -> bool {
        self.joined.contains(message_id)
    }

    /// Whether the execution that runs has taken up the message `message_id`.
    fn has_taken(&self, message_id: &str) -> bool {
        let taken = |execution: &Execution| execution.taken.iter().any(|id| id == message_id);
        self.execution.as_ref().is_some_and(taken)
    }

    /// The prompts the agent hasn't.
    fn prompts(&self) -> impl Iterator<Item = &Op> {
        let waits = |op: &&Op| op.kind == OpKind::Prompt && op.is_open();
        self.ops.iter().filter(waits)
    }

    /// `op` is about to be sent.
    pub fn add(&mut self, op: Op) {
        self.ops.push(op);
    }

    pub fn op(&self, op_id: &str) -> Option<&Op> {
        self.ops.iter().find(|op| op.op_id == op_id)
    }

    /// Whether the agent may still get `op_id`, and hasn't so far.
    pub fn is_open(&self, op_id: &str) -> bool {
        self.op(op_id).is_some_and(Op::is_open)
    }

    fn op_mut(&mut self, op_id: &str) -> Option<&mut Op> {
        self.ops.iter_mut().find(|op| op.op_id == op_id)
    }

    /// `op_id` is about to go out as the message `message_id`.
    pub fn name(&mut self, op_id: &str, message_id: &str) {
        if let Some(op) = self.op_mut(op_id) {
            op.message_id = Some(message_id.to_owned());
        }
    }

    /// `op_id` goes out now. `false` when it was stopped before: it never does.
    pub fn send(&mut self, op_id: &str) -> bool {
        match self.op_mut(op_id) {
            Some(op) if op.stage == Stage::Preparing => {
                op.stage = Stage::Sent;
                true
            }
            _ => false,
        }
    }

    /// OpenCode has `op_id` in its inbox, as `message_id`. The agent may have
    /// that one already, when `op_id` joined it.
    pub fn waits(&mut self, op_id: &str, message_id: &str) -> Vec<Effect> {
        let taken = self.has_taken(message_id);
        let Some(op) = self.op_mut(op_id).filter(|op| op.is_open()) else {
            return Vec::new();
        };
        op.stage = Stage::Waiting;
        op.message_id = Some(message_id.to_owned());
        if taken {
            return self.delivered(message_id);
        }
        Vec::new()
    }

    /// The message `message_id` is in the inbox: the dispatch it is of. One
    /// that a command may have sent (`by_command`) and that is nobody's else is
    /// the command's whose answer is still to come.
    pub fn enqueued(&mut self, message_id: &str, by_command: bool) -> Option<&Op> {
        let known = self.ops.iter().position(|op| op.is(message_id));
        let at = known.or_else(|| {
            let sends = |op: &Op| {
                let sent = op.stage == Stage::Sent || op.is_late();
                sent && op.message_id.is_none()
            };
            by_command.then(|| self.ops.iter().position(sends))?
        })?;
        let op = &mut self.ops[at];
        op.message_id = Some(message_id.to_owned());
        if op.stage == Stage::Sent {
            op.stage = Stage::Waiting;
        }
        Some(op)
    }

    /// The call that sent `op_id` returns: what it answers. An op that is still
    /// open is kept, for its delivery and its turn's end.
    pub fn returned(&mut self, op_id: &str) -> DispatchOutcome {
        let Some(op) = self.op_mut(op_id) else {
            return DispatchOutcome::Unknown;
        };
        let outcome = match op.stage {
            Stage::Delivered | Stage::Over => DispatchOutcome::Accepted,
            Stage::Waiting | Stage::Withdrawn => DispatchOutcome::Admitted,
            Stage::Preparing | Stage::Sent => DispatchOutcome::Unknown,
        };
        op.returned = true;
        op.admitted = outcome == DispatchOutcome::Admitted;
        self.sweep();
        outcome
    }

    /// `op_id` is settled otherwise: refused, or answered by Codeg.
    pub fn forget(&mut self, op_id: &str) {
        self.ops.retain(|op| op.op_id != op_id);
    }

    /// Forget the ops that are settled and that nobody asks for any more.
    fn sweep(&mut self) {
        let settled = |op: &Op| matches!(op.stage, Stage::Over | Stage::Withdrawn);
        self.ops.retain(|op| !(op.returned && settled(op)));
    }

    /// An execution started. What it is for is delivered next, unless it
    /// [needs a turn](Self::needs_turn).
    pub fn started(&mut self) {
        self.execution.get_or_insert_default();
    }

    /// Whether the execution that runs is nobody's turn so far, and won't be a
    /// prompt's, one that was stopped included: the agent started it.
    pub fn needs_turn(&self) -> bool {
        let nobodys = self.execution.as_ref().is_some_and(|run| run.turns.is_empty());
        nobodys && !self.prompts().any(|op| !op.stopped) && !self.ops.iter().any(Op::is_late)
    }

    /// The execution that runs is the turn `turn`, which the agent started.
    pub fn adopt(&mut self, turn: TurnRef) {
        if let Some(execution) = self.execution.as_mut() {
            execution.turns.push(turn);
        }
    }

    /// The agent has the message `message_id`: every prompt that goes by it
    /// gives the execution its turn; a steer goes with the turn that runs.
    pub fn delivered(&mut self, message_id: &str) -> Vec<Effect> {
        let execution = self.execution.get_or_insert_default();
        if !execution.taken.iter().any(|id| id == message_id) {
            if !execution.taken.is_empty() {
                self.joined.insert(message_id.to_owned());
            }
            execution.taken.push(message_id.to_owned());
        }
        // One the agent started has its turn by now.
        let begins = execution.turns.is_empty() && execution.taken[0] == message_id;
        let mut effects = Vec::new();
        for op in &mut self.ops {
            if !op.is(message_id) {
                continue;
            }
            // It came in behind the stop: what it started is stopped, too.
            execution.stopped |= op.stopped && begins;
            if !op.is_open() {
                continue;
            }
            op.stage = Stage::Delivered;
            if op.kind == OpKind::Steer {
                effects.push(Effect::SteerConsumed(op.op_id.clone()));
            }
            let Some(turn) = &op.turn else {
                continue;
            };
            if !execution.turns.contains(turn) {
                execution.turns.push(turn.clone());
            }
            if op.admitted {
                effects.push(Effect::DispatchUpdate(DispatchUpdate {
                    op_id: op.op_id.clone(),
                    turn: turn.clone(),
                    outcome: DispatchOutcome::Accepted,
                }));
            }
        }
        effects
    }

    /// The execution is over, and its turns with it: `cancelled` when the user
    /// stopped it, however it ended.
    pub fn ended(&mut self, stop_reason: StopReason, failure: Option<Failure>) -> Vec<Effect> {
        let Some(execution) = self.execution.take() else {
            return Vec::new();
        };
        for op in &mut self.ops {
            if op.stage == Stage::Delivered {
                op.stage = Stage::Over;
            }
        }
        self.sweep();
        let (stop_reason, failure) = match execution.stopped {
            true => (StopReason::Cancelled, None),
            false => (stop_reason, failure),
        };
        let ends = execution.turns.into_iter();
        ends.map(|turn| end(turn, stop_reason, failure.clone())).collect()
    }

    /// The user stops: the execution that runs and all the agent hasn't got.
    /// What wasn't sent never is, and its turn is over.
    pub fn stop(&mut self) -> Vec<Effect> {
        if let Some(execution) = self.execution.as_mut() {
            execution.stopped = true;
        }
        let mut effects = Vec::new();
        for op in self.ops.iter_mut().filter(|op| op.is_open()) {
            op.stopped = true;
            if op.stage == Stage::Preparing {
                op.stage = Stage::Withdrawn;
                if let Some(turn) = &op.turn {
                    effects.push(end(turn.clone(), StopReason::Cancelled, None));
                }
            }
        }
        effects
    }

    /// The messages a stop takes out of the inbox.
    pub fn stopped(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for op in self.ops.iter().filter(|op| op.stopped && op.is_open()) {
            if let Some(id) = op.message_id.as_ref().filter(|id| !ids.contains(id)) {
                ids.push(id.clone());
            }
        }
        ids
    }

    /// The prompts that wait in the inbox with no execution to take them up.
    pub fn left(&self) -> Vec<String> {
        if self.is_running() {
            return Vec::new();
        }
        self.prompts()
            .filter(|op| op.stage == Stage::Waiting)
            .filter_map(|op| op.message_id.clone())
            .collect()
    }

    /// The agent never gets the message `message_id`: it was taken out of the
    /// inbox. A prompt's turn is over with it, `cancelled` when the user
    /// stopped it.
    pub fn withdrawn(
        &mut self,
        message_id: &str,
        stop_reason: StopReason,
        failure: Option<Failure>,
    ) -> Vec<Effect> {
        self.withdraw(|op| op.is(message_id), stop_reason, failure)
    }

    /// The session is idle or gone: the execution, and all that was sent and
    /// that the agent hasn't got, are over.
    pub fn settle(&mut self, stop_reason: StopReason, failure: Option<Failure>) -> Vec<Effect> {
        let mut effects = self.ended(stop_reason, failure.clone());
        effects.extend(self.withdraw(|_| true, stop_reason, failure));
        effects
    }

    /// The session is idle: what the user stopped is over.
    pub fn stop_over(&mut self) -> Vec<Effect> {
        let mut effects = match self.is_stopped() {
            true => self.ended(StopReason::Cancelled, None),
            false => Vec::new(),
        };
        effects.extend(self.withdraw(|op| op.stopped, StopReason::Cancelled, None));
        effects
    }

    fn withdraw(
        &mut self,
        which: impl Fn(&Op) -> bool,
        stop_reason: StopReason,
        failure: Option<Failure>,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        for op in self.ops.iter_mut().filter(|op| op.is_open() && which(op)) {
            op.stage = Stage::Withdrawn;
            let Some(turn) = &op.turn else {
                continue;
            };
            let (stop_reason, failure) = match op.stopped {
                true => (StopReason::Cancelled, None),
                false => (stop_reason, failure.clone()),
            };
            effects.push(end(turn.clone(), stop_reason, failure));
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

    use super::*;

    fn turn(id: &str) -> TurnRef {
        TurnRef {
            turn_id: TurnId::new(id),
            attempt: 1,
        }
    }

    /// One in the inbox, whose call has returned.
    fn waiting(turns: &mut Turns, id: &str, turn_id: &str, kind: OpKind) {
        let message = format!("msg_{id}");
        turns.add(Op::new(id, &turn(turn_id), kind, Some(message.clone())));
        assert!(turns.send(id));
        assert!(turns.waits(id, &message).is_empty());
        assert_eq!(turns.returned(id), DispatchOutcome::Admitted);
    }

    fn accepted(id: &str, turn_id: &str) -> Effect {
        Effect::DispatchUpdate(DispatchUpdate {
            op_id: id.to_owned(),
            turn: turn(turn_id),
            outcome: DispatchOutcome::Accepted,
        })
    }

    fn consumed(id: &str) -> Effect {
        Effect::SteerConsumed(id.to_owned())
    }

    fn over(turn_id: &str, stop_reason: StopReason) -> Effect {
        end(turn(turn_id), stop_reason, None)
    }

    fn done(turns: &mut Turns) -> Vec<Effect> {
        turns.ended(StopReason::EndTurn, None)
    }

    #[test]
    fn an_execution_is_the_turn_of_the_prompt_it_delivers_and_of_its_steers() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        assert!(turns.is_busy());
        turns.started();
        assert_eq!(turns.current(), None);
        assert!(!turns.needs_turn(), "the prompt's turn is to come");
        assert_eq!(turns.delivered("msg_a"), [accepted("a", "t1")]);
        assert_eq!(turns.current(), Some(&turn("t1")));
        assert!(turns.delivered("msg_a").is_empty(), "once is enough");

        waiting(&mut turns, "b", "t1", OpKind::Steer);
        assert_eq!(turns.delivered("msg_b"), [consumed("b")]);
        assert_eq!(done(&mut turns), [over("t1", StopReason::EndTurn)]);
        assert!(!turns.is_busy());
        assert!(done(&mut turns).is_empty(), "it ends once");
    }

    #[test]
    fn a_prompt_taken_up_by_a_running_execution_ends_with_it() {
        let mut turns = Turns::default();
        turns.started();
        assert!(turns.needs_turn());
        turns.adopt(turn("agent"));
        assert!(!turns.needs_turn());
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        waiting(&mut turns, "late", "t2", OpKind::Prompt);
        turns.delivered("msg_a");
        assert_eq!(turns.current(), Some(&turn("t1")));

        assert_eq!(
            done(&mut turns),
            [over("agent", StopReason::EndTurn), over("t1", StopReason::EndTurn)]
        );
        assert_eq!(turns.left(), ["msg_late"]);
    }

    #[test]
    fn a_steer_that_comes_too_late_doesnt_end_its_old_turn_again() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        turns.started();
        turns.delivered("msg_a");
        waiting(&mut turns, "b", "t1", OpKind::Steer);
        assert_eq!(done(&mut turns), [over("t1", StopReason::EndTurn)]);
        assert!(turns.left().is_empty(), "a steer has no turn that would wait");

        turns.started();
        assert!(turns.needs_turn(), "no prompt will give it one");
        turns.adopt(turn("agent"));
        assert_eq!(turns.delivered("msg_b"), [consumed("b")]);
        assert_eq!(turns.current(), Some(&turn("agent")));
        assert_eq!(done(&mut turns), [over("agent", StopReason::EndTurn)]);
    }

    #[test]
    fn a_late_steer_and_the_next_prompt_share_the_prompts_turn() {
        let mut turns = Turns::default();
        waiting(&mut turns, "late", "t1", OpKind::Steer);
        waiting(&mut turns, "b", "t2", OpKind::Prompt);
        turns.started();
        assert!(!turns.needs_turn());
        assert_eq!(turns.delivered("msg_late"), [consumed("late")]);
        assert_eq!(turns.delivered("msg_b"), [accepted("b", "t2")]);
        assert_eq!(done(&mut turns), [over("t2", StopReason::EndTurn)]);
    }

    #[test]
    fn two_compactions_that_share_a_message_are_both_settled() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        // The second one joined the first, and is told so by the answer.
        turns.add(Op::new("b", &turn("t2"), OpKind::Prompt, Some("msg_b".to_owned())));
        assert!(turns.send("b"));
        assert!(turns.waits("b", "msg_a").is_empty());
        turns.started();
        assert_eq!(turns.delivered("msg_a"), [accepted("a", "t1")]);
        assert_eq!(turns.returned("b"), DispatchOutcome::Accepted);
        assert_eq!(
            done(&mut turns),
            [over("t1", StopReason::EndTurn), over("t2", StopReason::EndTurn)]
        );
        assert!(!turns.is_busy());
    }

    #[test]
    fn a_compaction_that_joined_one_the_agent_has_already_is_delivered_with_it() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        turns.add(Op::new("b", &turn("t2"), OpKind::Prompt, Some("msg_b".to_owned())));
        assert!(turns.send("b"));
        turns.started();
        turns.delivered("msg_a");
        // The answer comes after the event.
        assert!(turns.waits("b", "msg_a").is_empty());
        assert_eq!(done(&mut turns).len(), 2);
        assert_eq!(turns.returned("b"), DispatchOutcome::Accepted);
        assert!(turns.op("b").is_none());
    }

    #[test]
    fn both_are_withdrawn_with_the_message_they_share() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        turns.add(Op::new("b", &turn("t2"), OpKind::Prompt, Some("msg_b".to_owned())));
        turns.send("b");
        turns.waits("b", "msg_a");
        assert!(turns.stop().is_empty(), "their turns end once they are out of the inbox");
        assert_eq!(turns.stopped(), ["msg_a"]);
        assert_eq!(
            turns.withdrawn("msg_a", StopReason::Cancelled, None),
            [over("t1", StopReason::Cancelled), over("t2", StopReason::Cancelled)]
        );
    }

    #[test]
    fn a_stop_ends_what_was_not_sent_and_cancels_what_ran_however_it_ends() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        turns.started();
        turns.delivered("msg_a");
        waiting(&mut turns, "b", "t1", OpKind::Steer);
        turns.add(Op::new("c", &turn("t2"), OpKind::Prompt, Some("msg_c".to_owned())));

        assert_eq!(turns.stop(), [over("t2", StopReason::Cancelled)]);
        assert!(!turns.send("c"), "it never goes out");
        assert_eq!(turns.stopped(), ["msg_b"]);
        let failure = Failure::new(FailureClass::Other, "aborted");
        assert_eq!(
            turns.ended(StopReason::Error, Some(failure)),
            [over("t1", StopReason::Cancelled)]
        );
        assert!(turns.withdrawn("msg_b", StopReason::Cancelled, None).is_empty());
        assert!(turns.stopped().is_empty());
    }

    #[test]
    fn a_prompt_that_came_in_behind_the_stop_is_stopped_all_the_same() {
        let mut turns = Turns::default();
        turns.add(Op::new("a", &turn("t1"), OpKind::Prompt, Some("msg_a".to_owned())));
        assert!(turns.send("a"));
        assert!(turns.stop().is_empty(), "OpenCode may have it");
        assert!(turns.op("a").is_some_and(|op| op.stopped));
        turns.started();
        turns.delivered("msg_a");
        assert_eq!(
            turns.ended(StopReason::EndTurn, None),
            [over("t1", StopReason::Cancelled)]
        );
    }

    #[test]
    fn what_comes_in_after_its_turn_was_ended_by_the_stop_is_nobodys_turn() {
        let mut turns = Turns::default();
        turns.add(Op::new("a", &turn("t1"), OpKind::Prompt, None));
        assert!(turns.send("a"), "a command, whose message is OpenCode's to name");
        turns.stop();
        assert_eq!(turns.stop_over(), [over("t1", StopReason::Cancelled)]);

        assert_eq!(turns.enqueued("msg_1", true).unwrap().op_id, "a");
        turns.started();
        assert!(!turns.needs_turn());
        assert!(turns.delivered("msg_1").is_empty());
        assert!(turns.is_stopping() && turns.began_stopped("msg_1"));
        assert_eq!(turns.returned("a"), DispatchOutcome::Admitted);
        assert!(done(&mut turns).is_empty());

        turns.started();
        assert!(turns.needs_turn(), "the next one is the agent's own");
    }

    #[test]
    fn a_stop_is_none_of_an_execution_the_agent_began_after_it() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        turns.started();
        turns.delivered("msg_a");
        waiting(&mut turns, "b", "t1", OpKind::Steer);
        turns.stop();
        assert!(turns.is_stopped() && !turns.began_stopped("msg_b"));
        assert_eq!(done(&mut turns), [over("t1", StopReason::Cancelled)]);
        assert_eq!(turns.stopped(), ["msg_b"]);

        turns.started();
        assert!(turns.needs_turn());
        turns.adopt(turn("agent"));
        assert_eq!(turns.delivered("msg_b"), [consumed("b")]);
        assert!(!turns.is_stopping() && !turns.began_stopped("msg_b"));
        assert_eq!(done(&mut turns), [over("agent", StopReason::EndTurn)]);
    }

    #[test]
    fn what_was_stopped_is_over_once_the_session_is_idle_and_the_rest_isnt() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        turns.started();
        turns.delivered("msg_a");
        assert!(turns.has_taken("msg_a") && !turns.has_taken("msg_b"));
        waiting(&mut turns, "b", "t2", OpKind::Prompt);
        assert!(!turns.is_stopping());
        turns.stop();
        assert!(turns.is_stopping());
        // The next message, sent after the stop.
        turns.add(Op::new("c", &turn("t3"), OpKind::Prompt, Some("msg_c".to_owned())));
        assert!(turns.is_sending());

        assert_eq!(
            turns.stop_over(),
            [over("t1", StopReason::Cancelled), over("t2", StopReason::Cancelled)]
        );
        assert!(!turns.is_stopping());
        assert!(turns.send("c"));
        waiting(&mut turns, "d", "t4", OpKind::Prompt);
        assert!(turns.is_sending(), "the third one isn't answered yet");
        turns.started();
        assert!(turns.stop_over().is_empty(), "nobody stopped this one");
        assert!(turns.is_running());
    }

    #[test]
    fn a_prompt_an_execution_left_behind_ends_as_that_did() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        turns.started();
        let failure = Failure::new(FailureClass::Request, "No such model");
        assert!(turns.ended(StopReason::Error, Some(failure.clone())).is_empty());
        assert_eq!(turns.left(), ["msg_a"]);
        assert_eq!(
            turns.withdrawn("msg_a", StopReason::Error, Some(failure.clone())),
            [end(turn("t1"), StopReason::Error, Some(failure))]
        );
        assert!(!turns.is_busy());
    }

    #[test]
    fn a_command_goes_by_the_message_it_sent() {
        let mut turns = Turns::default();
        waiting(&mut turns, "a", "t0", OpKind::Steer);
        turns.add(Op::new("c", &turn("t1"), OpKind::Prompt, None));
        turns.send("c");
        assert_eq!(turns.enqueued("msg_note", false), None, "a job's note is no command's");
        assert_eq!(turns.enqueued("msg_a", true).unwrap().op_id, "a");
        assert_eq!(turns.enqueued("msg_1", true).unwrap().op_id, "c");
        assert_eq!(turns.enqueued("msg_2", true), None, "it sent one");
        turns.started();
        assert!(turns.delivered("msg_1").is_empty());
        assert_eq!(turns.current(), Some(&turn("t1")));
        assert_eq!(turns.returned("c"), DispatchOutcome::Accepted);
    }

    #[test]
    fn a_delivery_is_told_once_by_the_call_or_after_it() {
        let send = |turns: &mut Turns| {
            turns.add(Op::new("a", &turn("t1"), OpKind::Prompt, Some("msg_a".to_owned())));
            assert!(turns.send("a"));
        };
        let mut before = Turns::default();
        send(&mut before);
        assert!(before.waits("a", "msg_a").is_empty());
        assert!(before.delivered("msg_a").is_empty(), "the call answers it");
        assert_eq!(before.returned("a"), DispatchOutcome::Accepted);

        let mut after = Turns::default();
        waiting(&mut after, "a", "t1", OpKind::Prompt);
        assert_eq!(after.delivered("msg_a"), [accepted("a", "t1")]);

        // Nobody knew whether OpenCode had this one.
        let mut lost = Turns::default();
        send(&mut lost);
        assert_eq!(lost.returned("a"), DispatchOutcome::Unknown);
        assert!(lost.delivered("msg_a").is_empty());
        assert_eq!(done(&mut lost), [over("t1", StopReason::EndTurn)]);
    }

    #[test]
    fn a_resumed_goal_is_the_agents_turn_and_is_taken_back_by_a_stop() {
        let mut turns = Turns::default();
        turns.add(Op::resume("r"));
        assert!(!turns.is_busy(), "it holds no prompt up");
        assert!(turns.send("r"));
        assert_eq!(turns.enqueued("msg_round", true).unwrap().op_id, "r");
        assert_eq!(turns.returned("r"), DispatchOutcome::Admitted);
        turns.started();
        assert!(turns.needs_turn());
        turns.adopt(turn("agent"));
        assert!(turns.delivered("msg_round").is_empty(), "nobody dispatched it");
        assert_eq!(done(&mut turns), [over("agent", StopReason::EndTurn)]);
        assert!(turns.op("r").is_none());

        // One the agent hasn't got when the user stops.
        turns.add(Op::resume("s"));
        assert!(turns.send("s"));
        turns.enqueued("msg_next", true);
        turns.returned("s");
        assert!(turns.stop().is_empty());
        assert_eq!(turns.stopped(), ["msg_next"]);
        assert!(turns.withdrawn("msg_next", StopReason::Cancelled, None).is_empty());
        assert!(!turns.is_stopping());
    }

    #[test]
    fn a_session_that_is_gone_leaves_nothing_open() {
        let mut turns = Turns::default();
        turns.started();
        turns.adopt(turn("agent"));
        waiting(&mut turns, "a", "t1", OpKind::Prompt);
        waiting(&mut turns, "b", "agent", OpKind::Steer);
        assert_eq!(
            turns.settle(StopReason::Cancelled, None),
            [over("agent", StopReason::Cancelled), over("t1", StopReason::Cancelled)]
        );
        assert!(!turns.is_busy());
        assert!(turns.settle(StopReason::Cancelled, None).is_empty());
    }
}
