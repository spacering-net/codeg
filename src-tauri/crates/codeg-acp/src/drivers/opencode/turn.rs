//! opencode driver: `turn`. Prompts, steers and turn ends.
//!
//! - **Delivery.** Each message has an id of Codeg's, so sending it again after
//!   a lost answer is safe, and what became of it is always known. OpenCode's
//!   answer means it is in the session's inbox (`Admitted`); the event
//!   `session.inbox.delivered` means the agent has it (`Accepted`); a refusal
//!   means it never will (`Rejected`). A compaction is asked for once: it may
//!   join one that waits, whose id it goes by then ([`compact`]).
//! - **Turns.** One execution is one turn, from `session.execution.started` to
//!   its end. A steer joins the one that runs. An execution none of Codeg's
//!   messages started (a background job's end, another client) is a turn the
//!   agent started. One that takes up several prompts is the turn of each, and
//!   ends them all.
//! - **A steer that comes too late** starts an execution of its own: nothing is
//!   lost, and that execution is its turn.
//! - **Stop.** Whatever `interrupt` answers, every message of Codeg's that
//!   isn't delivered yet is taken out of the inbox. The turn is over when the
//!   execution's end arrives, or the session turns out to be idle; the answer
//!   to the call says neither. Nothing is sent again after a stop.
//!
//! [`Turns`] keeps the books and does no I/O: the session calls it under its
//! lock and delivers the [`Effect`]s once that is released.
//!
//! [`compact`]: super::client::OpenCodeApi::compact

use codeg_protocol::agent::{DispatchOutcome, Failure, StopReason};

use crate::driver::{DispatchUpdate, TurnEnd, TurnRef};

/// What a dispatch became.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Prompt,
    Steer,
    /// `/name`, run by OpenCode ([`commands`](super::commands)).
    Command,
    /// `/compact`.
    Compact,
}

/// A dispatch that OpenCode has, or is being sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub op_id: String,
    pub turn: TurnRef,
    pub kind: OpKind,
    /// Its message: Codeg's id, or for a command what OpenCode called the one
    /// it sent, once that is known. Two compactions may share one, and are
    /// both delivered with it.
    pub message_id: Option<String>,
    /// The agent has it.
    pub delivered: bool,
}

/// What the session tells the TurnController, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    TurnEnded(TurnEnd),
    DispatchUpdate(DispatchUpdate),
    /// By its op id.
    SteerConsumed(String),
}

/// The dispatches under way and the execution that runs (module docs).
#[derive(Debug, Default)]
pub struct Turns {
    ops: Vec<Op>,
    /// The turns of the running execution, the last the current one; `None`
    /// when none runs.
    execution: Option<Vec<TurnRef>>,
}

impl Turns {
    /// The turn what comes now belongs to.
    pub fn current(&self) -> Option<&TurnRef> {
        self.execution.as_ref()?.last()
    }

    /// Whether an execution runs.
    pub fn is_running(&self) -> bool {
        self.execution.is_some()
    }

    /// `op` is about to be sent.
    pub fn sent(&mut self, op: Op) {
        self.ops.push(op);
    }

    /// The dispatch whose message is `message_id`.
    pub fn op_of(&self, message_id: &str) -> Option<&Op> {
        self.ops
            .iter()
            .find(|op| op.message_id.as_deref() == Some(message_id))
    }

    /// The dispatches the agent hasn't: what a stop takes out of the inbox.
    pub fn undelivered(&self) -> impl Iterator<Item = &Op> {
        self.ops.iter().filter(|op| !op.delivered)
    }

    /// `op_id` is settled otherwise: refused, answered by Codeg, or taken out
    /// of the inbox.
    pub fn forget(&mut self, op_id: &str) {
        self.ops.retain(|op| op.op_id != op_id);
    }

    /// An execution started: in the turn `turn`, when it is one the agent
    /// started; else what it is for is delivered next.
    pub fn started(&mut self, turn: Option<TurnRef>) {
        self.execution = Some(turn.into_iter().collect());
    }

    /// The agent has the message `message_id`: it goes with the turn that runs,
    /// or gives the execution its turn.
    ///
    /// That is the turn it was sent in, even when it has ended. So a steer that
    /// came too late, and started this execution, has to be given the turn of
    /// this one before, or its old turn is told to end a second time.
    pub fn delivered(&mut self, message_id: &str) -> Vec<Effect> {
        let Some(op) = self
            .ops
            .iter_mut()
            .find(|op| !op.delivered && op.message_id.as_deref() == Some(message_id))
        else {
            return Vec::new();
        };
        op.delivered = true;
        let turns = self.execution.get_or_insert_default();
        if !turns.contains(&op.turn) {
            turns.push(op.turn.clone());
        }
        if op.kind == OpKind::Steer {
            return vec![Effect::SteerConsumed(op.op_id.clone())];
        }
        vec![Effect::DispatchUpdate(DispatchUpdate {
            op_id: op.op_id.clone(),
            turn: op.turn.clone(),
            outcome: DispatchOutcome::Accepted,
        })]
    }

    /// The execution is over, and its turns with it.
    pub fn ended(&mut self, stop_reason: StopReason, failure: Option<Failure>) -> Vec<Effect> {
        self.ops.retain(|op| !op.delivered);
        let turns = self.execution.take().unwrap_or_default();
        turns
            .into_iter()
            .map(|turn| TurnEnd {
                turn,
                stop_reason,
                failure: failure.clone(),
            })
            .map(Effect::TurnEnded)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::TurnId;

    use super::*;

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
            message_id: Some(format!("msg_{id}")),
            delivered: false,
        }
    }

    fn accepted(id: &str, turn_id: &str) -> Effect {
        Effect::DispatchUpdate(DispatchUpdate {
            op_id: id.to_owned(),
            turn: turn(turn_id),
            outcome: DispatchOutcome::Accepted,
        })
    }

    fn end(turn_id: &str) -> Effect {
        Effect::TurnEnded(TurnEnd {
            turn: turn(turn_id),
            stop_reason: StopReason::EndTurn,
            failure: None,
        })
    }

    #[test]
    fn an_execution_is_the_turn_of_the_prompt_it_delivers_and_of_its_steers() {
        let mut turns = Turns::default();
        turns.sent(op("a", "t1", OpKind::Prompt));
        turns.started(None);
        assert_eq!(turns.current(), None);
        assert_eq!(turns.delivered("msg_a"), [accepted("a", "t1")]);
        assert_eq!(turns.current(), Some(&turn("t1")));
        assert!(turns.delivered("msg_a").is_empty(), "once is enough");

        turns.sent(op("b", "t1", OpKind::Steer));
        assert_eq!(turns.undelivered().count(), 1);
        assert_eq!(turns.delivered("msg_b"), [Effect::SteerConsumed("b".to_owned())]);
        assert_eq!(turns.ended(StopReason::EndTurn, None), [end("t1")]);
        assert!(!turns.is_running());
        assert_eq!(turns.op_of("msg_a"), None);
    }

    #[test]
    fn a_prompt_taken_up_by_a_running_execution_ends_with_it() {
        let mut turns = Turns::default();
        turns.started(Some(turn("agent")));
        turns.sent(op("a", "t1", OpKind::Prompt));
        turns.sent(op("late", "t2", OpKind::Prompt));
        turns.delivered("msg_a");
        assert_eq!(turns.current(), Some(&turn("t1")));

        let ended = turns.ended(StopReason::EndTurn, None);
        assert_eq!(ended, [end("agent"), end("t1")]);
        let waiting: Vec<&str> = turns.undelivered().map(|op| op.op_id.as_str()).collect();
        assert_eq!(waiting, ["late"]);
    }
}
