//! zcode driver: `stop`. The stop, and what no row tells the end of.
//!
//! ZCode's stop ends the turn that runs and pauses the goal. What waited then
//! waits on, and would hold up every message after it: Codeg takes its own out,
//! and only the state says that one is gone ([`Shared::look_again`]). What was on
//! its way to ZCode may begin after the stop all the same, and is stopped then.
//!
//! Others are left behind without a stop. ZCode starts nothing that waits after a
//! turn that failed, nor for as long as there is a goal that isn't reached; and a
//! message that was to join a turn waits for the next one when that ends first.
//! These are taken out and sent anew: it is certain then that they aren't there
//! any more.
//!
//! What runs in the background goes on after a stop, unless the user stops
//! everything ([`Shared::halt_all`]).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use codeg_protocol::agent::{Failure, FailureClass, StopReason};
use tokio::time::Instant;

use super::goal;
use super::limits::{api_failure, classify, unexplained};
use super::rows::{News, Turn};
use super::send::Sent;
use super::session::{failed, transport_failure, turn_effects, Conversation, Effect, Shared, Task};
use super::transport::{read_ack, ApiError, ApiResult};
use super::turn::{stop_reason, Op, Stage};
use super::types::{
    new_command_id, Ack, AckStatus, Command, CommandRecord, Delivery, QueueItem, Row, TurnState,
};
use crate::driver::DriverError;

/// How long the state may take to follow what ZCode answered.
pub const STATE_WAIT: Duration = Duration::from_secs(2);
/// How often to look at what is left. What has to be so twice is so for that
/// long: a frame may be on its way.
const LOOK_PAUSE: Duration = Duration::from_millis(500);
/// How long a command is sent again that was about an older state.
const BASE_WAIT: Duration = Duration::from_secs(3);
const BASE_PAUSE: Duration = Duration::from_millis(200);
/// How long the next message waits for what was stopped to be gone.
const WAY_WAIT: Duration = Duration::from_secs(4);
/// How long the goal's turn may take to end once it is paused.
const GOAL_WAIT: Duration = Duration::from_secs(5);

/// What there is to do about something that is left.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Todo {
    /// The message of `op_id` waits as `item`, and is not to.
    TakeOut { op_id: String, item: String },
    /// It waits nowhere, and the agent hasn't got it: find out why.
    AskFor { op_id: String },
    /// This turn runs, by its header, and ZCode is at nothing.
    End { zcode_turn: String },
}

impl Conversation {
    /// Whether something is left that no row may ever tell the end of.
    pub fn has_left(&self) -> bool {
        if self.is_gone() || self.one_shot {
            return false;
        }
        let turns = &self.turns;
        let is_cut_off = turns.is_running() && self.is_at_rest();
        turns.is_stopping() || is_cut_off || turns.waiting().any(Op::is_left)
    }

    /// The message of `op` in the queue.
    fn item(&self, op: &Op) -> Option<&QueueItem> {
        let mut items = self.state().queue.items.iter();
        items.find(|item| item.source_command_id == op.command_id)
    }

    /// Whether ZCode has yet to do something with the message of `op`. Nobody
    /// waits for that once the user has stopped it.
    fn is_accepted(&self, op: &Op) -> bool {
        let mut accepted = self.state().accepted.iter();
        !op.stopped && accepted.any(|command| command.command_id == op.command_id)
    }

    /// Whether the message of `op` waits nowhere.
    fn is_nowhere(&self, op: &Op) -> bool {
        self.item(op).is_none() && !self.is_accepted(op)
    }

    /// The dispatch `op_id`, when its message, sent as `id`, waits nowhere while
    /// ZCode is at nothing.
    fn left(&self, op_id: &str, id: &str) -> Option<&Op> {
        let is_left = |op: &&Op| op.is_open() && op.command_id == id && self.is_nowhere(op);
        self.turns.op(op_id).filter(is_left).filter(|_| self.is_idle())
    }

    /// Whether nothing starts the message of `op`, which waits as `item`.
    fn is_stuck(&self, op: &Op, item: &QueueItem) -> bool {
        let state = self.state();
        if self.is_idle() {
            return !state.queue.auto_drain || goal::holds_queue(state);
        }
        // The goal goes on turn after turn. One with files can't join any.
        let can_join = matches!(&op.command, Some(Command::SendText(sent))
            if sent.attachments.is_empty());
        let joins = item.delivery.is_none_or(|delivery| delivery.admitted == Delivery::Guide);
        goal::runs(state) && self.turns.is_running() && can_join && !joins
    }

    /// What there is to do. `true` for what is certain at once; the rest may only
    /// seem so.
    fn todo(&self) -> Vec<(Todo, bool)> {
        let mut todo = Vec::new();
        for op in self.turns.waiting().filter(|op| op.is_left()) {
            let op_id = op.op_id.clone();
            match self.item(op) {
                Some(item) if op.stopped || self.is_stuck(op, item) => {
                    let item = item.queue_item_id.clone();
                    todo.push((Todo::TakeOut { op_id, item }, op.stopped));
                }
                None if op.stage != Stage::Preparing && self.is_idle() && self.is_nowhere(op) => {
                    todo.push((Todo::AskFor { op_id }, false));
                }
                _ => {}
            }
        }
        if self.is_at_rest() {
            let ends = self.turns.zcode_turn().map(|turn| Todo::End {
                zcode_turn: turn.to_owned(),
            });
            todo.extend(ends.map(|ends| (ends, false)));
        }
        todo
    }
}

fn tell(error: &ApiError, what: &str) {
    tracing::warn!(target: "codeg_lib::drivers::zcode::stop", %error, "{what}");
}

impl Shared {
    /// Stop what runs, and take out what the agent hasn't got. Nothing is sent
    /// again after it.
    pub async fn halt(self: &Arc<Self>) -> ApiResult<()> {
        self.stop_answered.store(false, Ordering::Release);
        self.update(Conversation::stop);
        if self.lock().one_shot {
            self.stop_answered.store(true, Ordering::Release);
            return Ok(());
        }
        let answer = self.send_stop().await;
        let is_answered = !matches!(answer, Err(ApiError::Unclear(_)));
        self.stop_answered.store(is_answered, Ordering::Release);
        answer
    }

    /// Stop the turn, and all that runs in the background. ZCode tells the agent
    /// what became of that in a turn of its own, which is stopped as it begins.
    pub async fn halt_all(self: &Arc<Self>) -> ApiResult<()> {
        self.lock().hushed = true;
        let halted = self.halt().await;
        self.stop_all_work().await;
        if self.wait_until(STATE_WAIT, Conversation::is_idle).await {
            // What the turn left as it ended.
            self.stop_all_work().await;
        }
        halted
    }

    async fn stop_all_work(&self) {
        if let Err(error) = self.stop_work(None).await {
            tell(&error, "ZCode didn't stop all that runs in the background");
        }
    }

    /// End what runs in the background, all of it or only `task_id`: whether there
    /// was anything.
    pub async fn stop_work(&self, task_id: Option<&str>) -> ApiResult<bool> {
        let stops = self.lock().stops(task_id);
        let is_over = |error: &ApiError| {
            let reason = error.reason().unwrap_or_default();
            reason.ends_with(".not_found") || reason.ends_with(".not_running")
        };
        let mut stopped = Ok(false);
        for (session, stop) in stops {
            match self.api.command(Some(&session), &new_command_id(), &stop, None).await {
                Ok(_) => stopped = stopped.map(|_| true),
                Err(error) if is_over(&error) => {}
                Err(error) => stopped = Err(error),
            }
        }
        stopped
    }

    async fn send_stop(&self) -> ApiResult<()> {
        let stop = Command::Stop {
            expected_foreground_execution_id: self.lock().execution(),
        };
        let id = new_command_id();
        self.api.command(Some(&self.session), &id, &stop, None).await.map(|_| ())
    }

    /// Stop a turn that began with something the user had stopped by then.
    pub async fn stop_again(&self) {
        if self.lock().turns.is_stopped() {
            if let Err(error) = self.send_stop().await {
                tell(&error, "ZCode didn't stop a turn that began after its stop");
            }
        }
    }

    /// Have ZCode do `command`, sent under `id`, which is about the state there is
    /// now: again when that was another one by the time ZCode read it.
    pub async fn on_base(&self, id: &str, command: &Command) -> ApiResult<Ack> {
        let until = Instant::now() + BASE_WAIT;
        loop {
            let base = self.lock().rows.base();
            let answer = self.api.command(Some(&self.session), id, command, base.as_ref()).await;
            let is_late = |error: &ApiError| {
                let reason = error.reason();
                matches!(reason, Some("proto.staleRevision" | "proto.staleLogEpoch"))
            };
            match answer {
                Err(error) if is_late(&error) && Instant::now() < until => {}
                answer => return answer,
            }
            self.wait_until(BASE_PAUSE, |state| state.rows.base() != base).await;
        }
    }

    /// See to it that nothing the user stopped is left at ZCode, which would start
    /// it after the next message.
    pub async fn make_way(&self) -> Result<(), DriverError> {
        let is_free = |state: &Conversation| !state.turns.waiting().any(|op| op.stopped);
        if self.wait_until(WAY_WAIT, is_free).await {
            return Ok(());
        }
        let why = "ZCode still has a message that was stopped, and would answer it after the \
                   next one. Try again in a moment";
        Err(DriverError::failed(Failure::new(FailureClass::Request, why)))
    }

    /// Do what is left to do, until there is nothing.
    pub async fn look_again(self: &Arc<Self>) {
        let mut seen: Vec<Todo> = Vec::new();
        loop {
            let is_due = |state: &Conversation| {
                let is_new = |(todo, at_once): &(Todo, bool)| *at_once && !seen.contains(todo);
                !state.has_left() || state.todo().iter().any(is_new)
            };
            let is_early = self.wait_until(LOOK_PAUSE, is_due).await;
            let todo = {
                let mut state = self.lock();
                if !state.has_left() {
                    state.looking = false;
                    return;
                }
                state.todo()
            };
            let mut now = Vec::new();
            for (todo, at_once) in todo {
                let is_known = seen.contains(&todo);
                if at_once || (is_known && !is_early) {
                    self.see_to(&todo).await;
                }
                if at_once || is_known || !is_early {
                    now.push(todo);
                }
            }
            seen = now;
        }
    }

    async fn see_to(self: &Arc<Self>, todo: &Todo) {
        match todo {
            Todo::TakeOut { op_id, item } => self.take_out(op_id, item).await,
            Todo::AskFor { op_id } => self.ask_for(op_id).await,
            Todo::End { zcode_turn } => self.end(zcode_turn),
        }
    }

    /// Take the message of `op_id` out of the queue, where it is `item`. One that
    /// isn't there any more has its turn, or will be asked for.
    async fn take_out(self: &Arc<Self>, op_id: &str, item: &str) {
        let delete = Command::DeleteQueueItem {
            queue_item_id: item.to_owned(),
        };
        match self.on_base(&new_command_id(), &delete).await {
            // It was somebody else, or the agent.
            Ok(ack) if ack.status == AckStatus::Noop => return,
            Ok(_) => self.lock().turns.takes_out(op_id),
            Err(error) => return tell(&error, "ZCode didn't take a message out of its queue"),
        }
        let is_out = |state: &Conversation| {
            !state.state().queue.items.iter().any(|waiting| waiting.queue_item_id == item)
        };
        if self.wait_until(STATE_WAIT, is_out).await {
            self.taken_out(op_id).await;
        }
    }

    /// The message of `op_id` is certainly not at ZCode any more: it was stopped,
    /// or it is sent anew.
    async fn taken_out(self: &Arc<Self>, op_id: &str) {
        let mut goes = false;
        self.update(|state| {
            if !state.turns.op(op_id).is_some_and(|op| op.stopped) {
                goes = state.goes_anew(op_id);
                return Vec::new();
            }
            turn_effects(state.turns.withdrawn(op_id, StopReason::Cancelled, None)).collect()
        });
        if !goes {
            return;
        }
        if let Sent::Refused(failure) = self.transmit(op_id).await {
            self.update(|state| {
                let failure = Some(failure);
                turn_effects(state.turns.withdrawn(op_id, StopReason::Error, failure)).collect()
            });
        }
    }

    /// The message of `op_id` waits nowhere: ZCode's record of it says why.
    async fn ask_for(self: &Arc<Self>, op_id: &str) {
        let Some(id) = self.lock().turns.op(op_id).map(|op| op.command_id.clone()) else {
            return;
        };
        let record = match self.api.command_record(&self.session, &id).await {
            Ok(record) => record,
            Err(error) => return tell(&error, "ZCode didn't say what became of a message"),
        };
        let mut is_out = false;
        self.update(|state| {
            let op = state.left(op_id, &id);
            is_out = op.is_some_and(|op| op.taken_out) && record.turn.is_none();
            match is_out {
                true => Vec::new(),
                false => state.found(op_id, &id, record),
            }
        });
        if is_out {
            self.taken_out(op_id).await;
        }
    }

    /// The turn `zcode_turn` is over, whatever its header says.
    fn end(self: &Arc<Self>, zcode_turn: &str) {
        self.update(|state| {
            let row = state.rows.running_turn().filter(|row| row.turn_id == zcode_turn);
            let Some(mut header) = row.and_then(Row::header).cloned() else {
                return Vec::new();
            };
            if !state.is_at_rest() || state.turns.zcode_turn() != Some(zcode_turn) {
                return Vec::new();
            }
            let error = state.state().control.last_error.clone();
            header.state = match error {
                Some(_) => TurnState::Failed,
                None => TurnState::CompletedInterrupted,
            };
            let turn = Turn {
                id: zcode_turn.to_owned(),
                header,
            };
            let error = error.map(Box::new);
            state.told_of(&News::TurnEnded { turn, error })
        });
    }

    // -- the goal

    /// Pause the goal: its turn ends, too. Nothing happens when none is worked on.
    pub async fn pause_goal(&self) -> ApiResult<()> {
        self.on_base(&new_command_id(), &Command::PauseGoal {}).await.map(|_| ())
    }

    /// Have the paused goal go on, in a turn the agent begins. A stop that comes
    /// before ZCode is at it pauses it again.
    pub async fn resume_goal(self: &Arc<Self>) -> Result<(), DriverError> {
        self.make_way().await?;
        self.update(Conversation::goal_goes_on);
        let resumed = self.on_base(&new_command_id(), &Command::ResumeGoal {}).await;
        let is_refused = resumed.as_ref().is_err_and(ApiError::did_nothing);
        self.update(|state| match is_refused {
            true => state.goal_settled().into_iter().collect(),
            false => vec![Effect::Task(Task::AwaitGoal)],
        });
        resumed.map(|_| ()).map_err(failed)
    }

    /// Pause the goal, and wait for the end of its turn.
    pub async fn end_goal(&self) -> ApiResult<()> {
        if self.lock().has_goal() {
            self.pause_goal().await?;
            let is_over = |state: &Conversation| !state.has_goal() && state.is_idle();
            self.wait_until(GOAL_WAIT, is_over).await;
        }
        Ok(())
    }

    /// Drop the goal.
    pub async fn clear_goal(&self) -> ApiResult<()> {
        self.end_goal().await?;
        self.api.clear_goal(&self.session).await
    }
}

impl Conversation {
    /// What ZCode was at when the user stopped it, as far as it says so: a stop
    /// that comes late ends nothing else then. It pauses no goal either, so while
    /// there is one the stop is for whatever runs.
    fn execution(&self) -> Option<String> {
        if self.has_goal() {
            return None;
        }
        let mut works = self.state().control.active_works.iter();
        works.find_map(|work| work.foreground_execution_id.clone())
    }

    /// What `record` says of the message of `op_id`, sent as `id`. Nothing any
    /// more when that has begun by now, or waits again.
    pub fn found(&mut self, op_id: &str, id: &str, record: CommandRecord) -> Vec<Effect> {
        let Some(op) = self.left(op_id, id).cloned() else {
            return Vec::new();
        };
        let is_text = matches!(op.command, Some(Command::SendText(_)));
        let turn = record.turn.map(|turn| turn.state);
        let why = match (turn, record.ack.map(read_ack)) {
            // Its rows are on their way.
            (Some(TurnState::Running | TurnState::Unknown), _) => return Vec::new(),
            (Some(state), _) => return self.was_had(&op, state),
            // There was nothing to do.
            (None, Some(Ok(_))) if !is_text => {
                return self.was_had(&op, TurnState::CompletedSuccess);
            }
            (None, Some(Ok(_))) => {
                let why = "ZCode dropped the message before the agent had it";
                Failure::new(FailureClass::Request, why)
            }
            (None, Some(Err(error))) => api_failure(&error),
            (None, None) => transport_failure("ZCode never got the message"),
        };
        let effects = self.turns.withdrawn(&op.op_id, StopReason::Error, Some(why));
        turn_effects(effects).collect()
    }

    /// The agent had the message of `op`, in a turn that ended as `state` and that
    /// no row tells of.
    fn was_had(&mut self, op: &Op, state: TurnState) -> Vec<Effect> {
        let stop_reason = stop_reason(state);
        let mut effects = match stop_reason {
            StopReason::EndTurn => self.agent_has(&op.command_id),
            // No goal comes of it.
            _ => Vec::new(),
        };
        let failure = (stop_reason == StopReason::Error).then(|| {
            let binding = &self.projector.cx().binding;
            let error = self.state().control.last_error.as_ref();
            error.map_or_else(unexplained, |error| classify(error, binding))
        });
        effects.extend(turn_effects(self.turns.done(&op.op_id, stop_reason, failure)));
        effects
    }
}
