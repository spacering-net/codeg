//! Prompts, steers and turn ends over Pi RPC (DESIGN §2.1, §3.2, §16.4).
//!
//! - Every prompt is RPC `prompt`, and always carries `streamingBehavior`
//!   (`followUp` for a prompt, `steer` for a steer): without it a busy Pi
//!   refuses it (`streaming-behavior`). A `!cmd` is text like any other.
//! - Pi answers `prompt` after its preflight (input hooks, skill and template
//!   expansion, a compaction): `handled` (an extension command, nothing ran)
//!   → `Handled`; `started` → the next run is this prompt's; `queued` → it
//!   waits in Pi's queue; `success:false` → `Rejected`. The answers reach the
//!   session in order with Pi's events (`Transport::send_as` with `echo`).
//! - Which user message is whose goes by order, never by text (Pi expands
//!   templates and skills and adds image hints):
//!   - **Ownership.** Codeg's ops written and not yet delivered form a FIFO,
//!     in write order. A user message Pi delivers while it isn't empty is
//!     an op's at once, even before that op's answer: the one Pi just took
//!     off a queue, else the oldest not waiting in a queue, else the head.
//!     A message Pi marks as an extension's is nobody's.
//!   - **Consumption.** `queue_update` shows how many entries Pi took off
//!     the head of each queue; that many ops of that kind leave the FIFO,
//!     their user messages next. A queue clear drops them, and every op
//!     still queued, as cancelled.
//!   - **Turn end.** A delivered prompt's turn ends when the run that
//!     delivered it settles (`agent_settled`, the process's exit), never at
//!     the delivery; Pi's runs are tracked whether or not the controller
//!     gave the run an agent turn.
//! - `prompt` returns `Accepted` on its delivery, `Admitted` while it is
//!   written but undelivered, and keeps the op: later evidence settles it
//!   once, through `dispatch_update` (delivered) or the turn's end (refused,
//!   handled, dropped).
//! - A run ends at `agent_settled`: `aborted` → `cancelled`, else the last
//!   assistant message's `stopReason` (`error` → a failure from
//!   [`limits::classify`], `length` → `max_tokens`). `agent_end` is not the
//!   end: an automatic retry follows it.
//! - A run Codeg didn't start (an extension's message, a steer Pi started a
//!   run with) asks for an agent turn (`agent_turn_started`).
//! - Cancel withdraws what isn't written yet, then `clear_queue`, then
//!   `abort`, which also stops a compaction Pi started during the run, then
//!   `cancelled` for the dialogs Pi waits on.
//!
//! [`TurnState`] is the bookkeeping, without I/O: the session calls it under
//! its lock and delivers the [`Effect`]s after releasing it.

use std::collections::VecDeque;

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    AgentEvent, CredentialBinding, DispatchOutcome, Failure, FailureClass, SteerOutcome,
    StopReason, TurnId, UserMessageSource,
};
use serde_json::{json, Value};

use super::limits::{self, FailureContext};
use crate::driver::{DispatchUpdate, DriverError, TurnEnd, TurnRef};

/// `prompt.streamingBehavior`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamingBehavior {
    /// Deliver after the current run's next turn boundary, as a new message.
    FollowUp,
    /// Deliver into the running run at its next tool boundary.
    Steer,
}

impl StreamingBehavior {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FollowUp => "followUp",
            Self::Steer => "steer",
        }
    }
}

/// A prompt's text and images, the way Pi's `prompt` takes them. Embedded
/// resources are inlined into the text, links named.
pub fn prompt_input(input: &[PromptInputBlock]) -> (String, Vec<Value>) {
    fn push(text: &mut String, part: &str) {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(part);
    }
    let mut text = String::new();
    let mut images = Vec::new();
    for block in input {
        match block {
            PromptInputBlock::Text { text: part } => push(&mut text, part),
            PromptInputBlock::Image {
                data, mime_type, ..
            } => images.push(json!({
                "type": "image",
                "data": data,
                "mimeType": mime_type,
            })),
            PromptInputBlock::Resource {
                uri,
                text: Some(body),
                ..
            } => push(&mut text, &format!("<file uri=\"{uri}\">\n{body}\n</file>")),
            PromptInputBlock::Resource { uri, .. } => push(&mut text, &format!("@{uri}")),
            PromptInputBlock::ResourceLink { uri, name, .. } => {
                push(&mut text, &format!("[{name}]({uri})"))
            }
        }
    }
    (text, images)
}

/// The `prompt` command.
pub fn prompt_command(message: &str, images: &[Value], behavior: StreamingBehavior) -> Value {
    let mut command = json!({
        "type": "prompt",
        "message": message,
        "streamingBehavior": behavior.as_str(),
    });
    if !images.is_empty() {
        command["images"] = Value::Array(images.to_vec());
    }
    command
}

/// What a dispatch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    /// `prompt` with `followUp`.
    Prompt,
    /// `prompt` with `steer`.
    Steer,
}

/// Where a dispatch is, as Pi's frames tell.
#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    /// Registered, not written: held while a compaction runs.
    Waiting,
    /// `cancel` came before the write: it is never written.
    Withdrawn,
    /// Written; not answered yet.
    Written,
    /// Answered `started`: the next run is its.
    Started,
    /// Answered `queued`: it waits in Pi's queue.
    Queued,
    /// Pi took it off its queue: its user message is next.
    Consumed,
    /// Pi delivered it: its user message started.
    Delivered,
    /// Answered `handled`: nothing ran.
    Handled,
    /// Refused.
    Refused(Box<Failure>),
    /// Gone undelivered: its queue was cleared, or the run it started ended
    /// without it.
    Dropped,
    /// The process went away before anything settled it.
    Gone,
}

/// What `prompt` / `steer` returned for the op, once it returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Returned {
    No,
    Admitted,
    Accepted,
}

/// One dispatch in flight.
#[derive(Debug)]
pub struct Op {
    pub op_id: String,
    pub turn: TurnRef,
    pub kind: OpKind,
    /// The command id it was written as.
    pub request: Option<String>,
    pub stage: Stage,
    pub returned: Returned,
    /// `cancel` came while it was on the wire: stop what its answer starts.
    pub cancel_requested: bool,
}

impl Op {
    pub fn new(op_id: &str, turn: &TurnRef, kind: OpKind) -> Self {
        Self {
            op_id: op_id.to_owned(),
            turn: turn.clone(),
            kind,
            request: None,
            stage: Stage::Waiting,
            returned: Returned::No,
            cancel_requested: false,
        }
    }

    fn is_open(&self) -> bool {
        matches!(
            self.stage,
            Stage::Written | Stage::Started | Stage::Queued | Stage::Consumed
        )
    }
}

/// What the session delivers after releasing its lock, in order.
#[derive(Debug)]
pub enum Effect {
    Event(AgentEvent),
    TurnEnded(TurnEnd),
    DispatchUpdate(DispatchUpdate),
    SteerConsumed(String),
    /// A turn completed on this provider / model: clear its limit evidence.
    ClearLimits {
        provider: String,
        model: Option<String>,
    },
}

/// A command the session writes once the answer it follows is handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUp {
    /// A cancelled prompt started a run: stop it.
    Abort,
    /// A cancelled prompt was queued: clear the queue.
    ClearQueue,
}

/// What `cancel` has to send, after withdrawing what wasn't written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CancelPlan {
    pub clear_queue: bool,
    pub abort: bool,
}

/// A run of Pi's, from `agent_start` to `agent_settled`: the turns it holds
/// (the agent's, the prompts it delivered), the last the current one.
#[derive(Debug, Clone, Default)]
struct Run {
    turns: Vec<TurnRef>,
}

/// The last assistant message of the running run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LastAssistant {
    pub stop_reason: Option<String>,
    pub error_message: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

impl LastAssistant {
    pub fn of(message: &Value) -> Self {
        let text = |key: &str| message.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            stop_reason: text("stopReason"),
            error_message: text("errorMessage"),
            provider: text("provider"),
            model: text("model"),
        }
    }
}

/// How a run ended: `aborted` first (a stop is never a failure, §16.9), then
/// the last assistant message.
pub fn settle_reason(
    aborted: bool,
    last: Option<&LastAssistant>,
    binding: &CredentialBinding,
) -> (StopReason, Option<Failure>) {
    if aborted {
        return (StopReason::Cancelled, None);
    }
    let Some(last) = last else {
        return (StopReason::EndTurn, None);
    };
    match last.stop_reason.as_deref() {
        Some("error") => {
            let message = last
                .error_message
                .clone()
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| "pi request failed".to_owned());
            let failure = limits::classify(
                &message,
                &FailureContext {
                    provider: last.provider.as_deref(),
                    model: last.model.as_deref(),
                    binding,
                },
            );
            (StopReason::Error, Some(failure))
        }
        Some("aborted") => (StopReason::Cancelled, None),
        Some("length") => (StopReason::MaxTokens, None),
        _ => (StopReason::EndTurn, None),
    }
}

/// Pi's answer to a `prompt` (echoed in order with its events).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer<'a> {
    /// `success:false`, with Pi's error.
    Refused(&'a str),
    /// `success:true`, with `data.disposition`.
    Disposition(Option<&'a str>),
}

/// Who sent a user message Pi delivered, and the turn it is in.
pub type UserDelivery = (UserMessageSource, Option<String>, Option<TurnId>, Vec<Effect>);

/// Dispatches in flight, Pi's queues and runs (module docs).
#[derive(Debug, Default)]
pub struct TurnState {
    ops: Vec<Op>,
    /// Written and not yet delivered or settled, in write order.
    fifo: VecDeque<String>,
    /// Taken off Pi's queues, in order; their user messages are next.
    consumed: VecDeque<String>,
    /// The op answered `started` last, until its user message or its run's
    /// end.
    starter: Option<String>,
    run: Option<Run>,
    /// Turns Codeg holds open that still need their end.
    owed: Vec<TurnRef>,
    /// Turns already ended: never owed again.
    ended: Vec<TurnRef>,
    last: Option<LastAssistant>,
    /// Pi's queue lengths, as the last `queue_update` showed them.
    steering: usize,
    follow_up: usize,
}

impl TurnState {
    pub fn current(&self) -> Option<&TurnRef> {
        self.run.as_ref().and_then(|run| run.turns.last())
    }

    pub fn current_id(&self) -> Option<&TurnId> {
        self.current().map(|turn| &turn.turn_id)
    }

    /// Whether Pi runs something, or a dispatch of Codeg's is on its way.
    pub fn is_busy(&self) -> bool {
        self.run.is_some() || self.ops.iter().any(Op::is_open)
    }

    /// Whether a run is going or about to start: what `abort` stops.
    pub fn run_in_progress(&self) -> bool {
        self.run.is_some()
            || self.starter.is_some()
            || self
                .ops
                .iter()
                .any(|op| matches!(op.stage, Stage::Written | Stage::Started))
    }

    pub fn op(&self, op_id: &str) -> Option<&Op> {
        self.ops.iter().find(|op| op.op_id == op_id)
    }

    fn position(&self, op_id: &str) -> Option<usize> {
        self.ops.iter().position(|op| op.op_id == op_id)
    }

    pub fn register(&mut self, op: Op) {
        self.ops.push(op);
    }

    /// Whether `op_id` still waits to be written.
    pub fn is_waiting(&self, op_id: &str) -> bool {
        self.op(op_id).is_some_and(|op| op.stage == Stage::Waiting)
    }

    /// `op_id` goes on the wire as the command `request` (the session
    /// queues the frame under the same lock); `false` when `cancel`
    /// withdrew it first.
    pub fn begin_write(&mut self, op_id: &str, request: &str) -> bool {
        match self.position(op_id) {
            Some(at) if self.ops[at].stage == Stage::Waiting => {
                self.ops[at].stage = Stage::Written;
                self.ops[at].request = Some(request.to_owned());
                self.fifo.push_back(op_id.to_owned());
                true
            }
            _ => false,
        }
    }

    /// Writing `op_id` failed: `torn`, it may be half on the wire.
    pub fn write_failed(&mut self, op_id: &str, torn: bool) -> DispatchOutcome {
        self.forget(op_id);
        if let Some(at) = self.position(op_id) {
            self.ops.remove(at);
        }
        if torn {
            DispatchOutcome::Unknown
        } else {
            DispatchOutcome::Rejected {
                failure: limits::transport_failure("pi is not running"),
            }
        }
    }

    /// `cancel`: withdraw what isn't written yet, mark what is on the wire
    /// and say what to send.
    pub fn cancel_pending(&mut self) -> CancelPlan {
        for op in &mut self.ops {
            match op.stage {
                Stage::Waiting => op.stage = Stage::Withdrawn,
                Stage::Written => op.cancel_requested = true,
                _ => {}
            }
        }
        let run = self.run_in_progress();
        let queued = self
            .ops
            .iter()
            .any(|op| matches!(op.stage, Stage::Queued | Stage::Consumed));
        CancelPlan {
            clear_queue: run || queued,
            abort: run,
        }
    }

    /// Whether `cancel` came while Pi still prepares a prompt (an extension's
    /// command or its input hook runs), which it answers only afterwards.
    pub fn is_stopping_a_preflight(&self) -> bool {
        self.ops
            .iter()
            .any(|op| op.stage == Stage::Written && op.cancel_requested)
    }

    /// Pi answered the command `request` (module docs). An op already
    /// delivered or dropped keeps what it learned.
    pub fn on_response(
        &mut self,
        request: &str,
        answer: Answer<'_>,
    ) -> (Vec<Effect>, Option<FollowUp>) {
        let found = self
            .ops
            .iter()
            .position(|op| op.request.as_deref() == Some(request));
        let Some(at) = found else {
            return (Vec::new(), None);
        };
        if self.ops[at].stage != Stage::Written {
            return (Vec::new(), None);
        }
        let op_id = self.ops[at].op_id.clone();
        let cancelled = self.ops[at].cancel_requested;
        match answer {
            Answer::Refused(error) => {
                self.forget(&op_id);
                let failure = limits::command_failure("prompt", error);
                (self.settle_op(at, Stage::Refused(Box::new(failure))), None)
            }
            Answer::Disposition(Some("handled")) => {
                self.forget(&op_id);
                (self.settle_op(at, Stage::Handled), None)
            }
            Answer::Disposition(Some("queued")) => {
                self.ops[at].stage = Stage::Queued;
                (Vec::new(), cancelled.then_some(FollowUp::ClearQueue))
            }
            Answer::Disposition(_) => {
                self.ops[at].stage = Stage::Started;
                self.starter = Some(op_id);
                (Vec::new(), cancelled.then_some(FollowUp::Abort))
            }
        }
    }

    /// The op at `at` settled undelivered with `stage`. Once `prompt`
    /// returned, it is forgotten and its turn ends here; before, `prompt`
    /// reads the stage ([`Self::finish`]).
    fn settle_op(&mut self, at: usize, stage: Stage) -> Vec<Effect> {
        self.ops[at].stage = stage;
        if self.ops[at].returned == Returned::No {
            return Vec::new();
        }
        let op = self.ops.remove(at);
        if op.kind == OpKind::Steer {
            return Vec::new();
        }
        let (stop, failure) = match op.stage {
            Stage::Refused(failure) => (StopReason::Error, Some(*failure)),
            Stage::Handled => (StopReason::EndTurn, None),
            _ => (StopReason::Cancelled, None),
        };
        self.end(&op.turn, stop, failure)
    }

    /// `op_id` leaves the FIFO and the consumed list.
    fn forget(&mut self, op_id: &str) {
        self.fifo.retain(|id| id != op_id);
        self.consumed.retain(|id| id != op_id);
        if self.starter.as_deref() == Some(op_id) {
            self.starter = None;
        }
    }

    /// `queue_update`: Pi's queue lengths. Entries taken off the head of a
    /// queue are that many of Codeg's ops of its kind, oldest first, among
    /// those queued or not answered yet; their user messages come next.
    pub fn on_queue_update(&mut self, steering: usize, follow_up: usize) {
        let taken = [
            (OpKind::Steer, self.steering.saturating_sub(steering)),
            (OpKind::Prompt, self.follow_up.saturating_sub(follow_up)),
        ];
        self.steering = steering;
        self.follow_up = follow_up;
        for (kind, count) in taken {
            for _ in 0..count {
                let found = self.fifo.iter().position(|id| {
                    self.op(id).is_some_and(|op| {
                        op.kind == kind && matches!(op.stage, Stage::Queued | Stage::Written)
                    })
                });
                let Some(index) = found else {
                    break;
                };
                let Some(id) = self.fifo.remove(index) else {
                    break;
                };
                if let Some(at) = self.position(&id) {
                    self.ops[at].stage = Stage::Consumed;
                }
                self.consumed.push_back(id);
            }
        }
    }

    /// The `clear_queue` answer: what Pi took off its queues for it, and
    /// every op still queued, never arrive.
    pub fn on_queue_cleared(&mut self) -> Vec<Effect> {
        let queued: Vec<String> = self
            .fifo
            .iter()
            .filter(|id| self.op(id).is_some_and(|op| op.stage == Stage::Queued))
            .cloned()
            .collect();
        let dropped: Vec<String> = self.consumed.drain(..).chain(queued).collect();
        let mut effects = Vec::new();
        for id in dropped {
            self.forget(&id);
            if let Some(at) = self.position(&id) {
                effects.extend(self.settle_op(at, Stage::Dropped));
            }
        }
        effects
    }

    /// The turn of the prompt answered `started` last, while its run is to
    /// come: that run is Codeg's.
    fn starter_turn(&self) -> Option<TurnRef> {
        self.starter
            .as_deref()
            .and_then(|id| self.op(id))
            .filter(|op| op.kind == OpKind::Prompt && op.stage == Stage::Started)
            .map(|op| op.turn.clone())
    }

    /// Whether an `agent_start` opens a run no prompt of Codeg's started:
    /// then the agent's turn is asked for first.
    pub fn agent_start_is_own(&self) -> bool {
        self.run.is_none() && self.starter_turn().is_none()
    }

    /// `agent_start`: a run, holding the agent's turn when the controller
    /// gave one and the turn of the prompt answered `started` (its items
    /// carry it before its user message). A second `agent_start` in a run
    /// (a retry) changes nothing.
    pub fn on_agent_start(&mut self, agent_turn: Option<TurnRef>) {
        if self.run.is_some() {
            return;
        }
        self.last = None;
        let mut run = Run::default();
        if let Some(turn) = agent_turn {
            self.owe(&turn);
            run.turns.push(turn);
        }
        if let Some(turn) = self.starter_turn() {
            self.owe(&turn);
            run.turns.push(turn);
        }
        self.run = Some(run);
    }

    /// The agent's own turn, as the controller numbered it, for a user
    /// message outside any run.
    pub fn agent_turn(&mut self, turn: TurnRef) {
        self.last = None;
        self.owe(&turn);
        match &mut self.run {
            Some(run) => run.turns.push(turn),
            None => self.run = Some(Run { turns: vec![turn] }),
        }
    }

    /// The op the next user message delivers (ownership, module docs).
    fn next_delivery(&self) -> Option<String> {
        if let Some(id) = self.consumed.front() {
            return Some(id.clone());
        }
        self.fifo
            .iter()
            .find(|id| self.op(id).is_some_and(|op| op.stage != Stage::Queued))
            .or_else(|| self.fifo.front())
            .cloned()
    }

    /// Whether a user message opens an agent turn: no run is going and it
    /// is no op's (`extension`: Pi marks it as an extension's).
    pub fn user_message_is_own(&self, extension: bool) -> bool {
        self.run.is_none() && (extension || self.next_delivery().is_none())
    }

    /// Pi delivered a user message (`extension`: one Pi marks as an
    /// extension's): an op's while Codeg has ops undelivered, else the
    /// agent's.
    pub fn on_user_message(&mut self, extension: bool) -> UserDelivery {
        let next = if extension {
            None
        } else {
            self.next_delivery()
        };
        if let Some(at) = next.and_then(|id| self.position(&id)) {
            return self.deliver(at);
        }
        (
            UserMessageSource::Agent,
            None,
            self.current_id().cloned(),
            Vec::new(),
        )
    }

    /// The op at `at` was delivered. A prompt's turn joins the run, to end
    /// with it.
    fn deliver(&mut self, at: usize) -> UserDelivery {
        let op_id = self.ops[at].op_id.clone();
        self.forget(&op_id);
        self.ops[at].stage = Stage::Delivered;
        let turn = self.ops[at].turn.clone();
        let kind = self.ops[at].kind;
        let returned = self.ops[at].returned;
        if returned != Returned::No {
            self.ops.remove(at);
        }
        let mut effects = Vec::new();
        if kind == OpKind::Steer {
            effects.push(Effect::SteerConsumed(op_id.clone()));
            let turn_id = self.current_id().cloned();
            return (UserMessageSource::Steer, Some(op_id), turn_id, effects);
        }
        if returned == Returned::Admitted {
            effects.push(Effect::DispatchUpdate(DispatchUpdate {
                op_id: op_id.clone(),
                turn: turn.clone(),
                outcome: DispatchOutcome::Accepted,
            }));
        }
        self.owe(&turn);
        let run = self.run.get_or_insert_with(Run::default);
        if !run.turns.contains(&turn) {
            run.turns.push(turn.clone());
        }
        (UserMessageSource::Prompt, Some(op_id), Some(turn.turn_id), effects)
    }

    /// An assistant message ended.
    pub fn on_assistant_end(&mut self, message: &Value) {
        self.last = Some(LastAssistant::of(message));
    }

    /// The last assistant message of the run.
    pub fn last_assistant(&self) -> Option<&LastAssistant> {
        self.last.as_ref()
    }

    /// `agent_settled{aborted}`: the run ends, every turn it holds with it,
    /// and what it left unsettled: the op that started it, if its message
    /// never came, and what Pi took off a queue without delivering.
    pub fn on_settled(&mut self, aborted: bool, binding: &CredentialBinding) -> Vec<Effect> {
        let run = match self.run.take() {
            Some(run) => Some(run),
            // `agent_settled` without `agent_start`: the run a prompt
            // started failed before it began.
            None => self.starter_turn().map(|turn| {
                self.owe(&turn);
                Run { turns: vec![turn] }
            }),
        };
        let mut effects = Vec::new();
        if let Some(id) = self.starter.take() {
            if let Some(at) = self.position(&id) {
                if self.ops[at].stage == Stage::Started {
                    // Its turn is the run's: it ends below.
                    self.forget(&id);
                    self.ops[at].stage = Stage::Dropped;
                    if self.ops[at].returned != Returned::No {
                        self.ops.remove(at);
                    }
                }
            }
        }
        let consumed: Vec<String> = self.consumed.drain(..).collect();
        for id in consumed {
            if let Some(at) = self.position(&id) {
                effects.extend(self.settle_op(at, Stage::Dropped));
            }
        }
        let Some(run) = run else {
            self.last = None;
            return effects;
        };
        let (stop, failure) = settle_reason(aborted, self.last.as_ref(), binding);
        if stop == StopReason::EndTurn {
            if let Some(provider) = self.last.as_ref().and_then(|last| last.provider.clone()) {
                effects.push(Effect::ClearLimits {
                    provider,
                    model: self.last.as_ref().and_then(|last| last.model.clone()),
                });
            }
        }
        self.last = None;
        for turn in &run.turns {
            effects.extend(self.end(turn, stop, failure.clone()));
        }
        effects
    }

    /// What `prompt` returns for `op_id`, now that it stops waiting, and
    /// what that settles. An op still open is kept, `Admitted`: later
    /// evidence settles it.
    pub fn finish(&mut self, op_id: &str) -> (DispatchOutcome, Vec<Effect>) {
        let Some(at) = self.position(op_id) else {
            return (DispatchOutcome::Unknown, Vec::new());
        };
        let turn = self.ops[at].turn.clone();
        if self.ops[at].is_open() {
            self.ops[at].returned = Returned::Admitted;
            self.owe(&turn);
            return (DispatchOutcome::Admitted, Vec::new());
        }
        let op = self.ops.remove(at);
        match op.stage {
            Stage::Delivered => {
                self.owe(&turn);
                (DispatchOutcome::Accepted, Vec::new())
            }
            Stage::Handled => (DispatchOutcome::Handled, Vec::new()),
            Stage::Refused(failure) => (
                DispatchOutcome::Rejected { failure: *failure },
                Vec::new(),
            ),
            Stage::Dropped => {
                self.owe(&turn);
                let effects = self.end(&turn, StopReason::Cancelled, None);
                (DispatchOutcome::Admitted, effects)
            }
            Stage::Gone => (DispatchOutcome::Unknown, Vec::new()),
            _ => (
                DispatchOutcome::Rejected {
                    failure: Failure::new(
                        FailureClass::Request,
                        "the prompt was stopped before it was sent",
                    ),
                },
                Vec::new(),
            ),
        }
    }

    /// What `steer` returns for `op_id`, now that it stops waiting. An op
    /// still open is kept: its delivery reports `steer_consumed`.
    pub fn finish_steer(&mut self, op_id: &str) -> Result<SteerOutcome, DriverError> {
        let Some(at) = self.position(op_id) else {
            return Ok(SteerOutcome::Injected);
        };
        if self.ops[at].is_open() {
            self.ops[at].returned = Returned::Accepted;
            return Ok(SteerOutcome::Injected);
        }
        match self.ops.remove(at).stage {
            Stage::Refused(failure) => Err(DriverError::Failed(failure)),
            Stage::Gone => Err(DriverError::failed(limits::transport_failure(
                "pi exited before it answered the steer",
            ))),
            Stage::Waiting | Stage::Withdrawn => Err(DriverError::failed(Failure::new(
                FailureClass::Request,
                "the steer was stopped before it was sent",
            ))),
            _ => Ok(SteerOutcome::Injected),
        }
    }

    /// The process is gone: every turn Codeg holds open ends. `closing`:
    /// Codeg closed stdin, so the running turn was stopped (§16.9);
    /// otherwise it failed with `failure`. A dispatch `prompt` still waits
    /// on is gone unsettled.
    pub fn on_exit(&mut self, closing: bool, failure: Failure) -> Vec<Effect> {
        let (stop, failure) = if closing {
            (StopReason::Cancelled, None)
        } else {
            (StopReason::Error, Some(failure))
        };
        self.run = None;
        self.ops.retain(|op| op.returned == Returned::No);
        for op in &mut self.ops {
            if op.is_open() {
                op.stage = Stage::Gone;
            }
        }
        let mut effects = Vec::new();
        for turn in std::mem::take(&mut self.owed) {
            self.ended.push(turn.clone());
            effects.push(Effect::TurnEnded(TurnEnd {
                turn,
                stop_reason: stop,
                failure: failure.clone(),
            }));
        }
        self.fifo.clear();
        self.consumed.clear();
        self.starter = None;
        self.last = None;
        self.steering = 0;
        self.follow_up = 0;
        effects
    }

    /// End `turn` once, when Codeg holds it open.
    fn end(&mut self, turn: &TurnRef, stop: StopReason, failure: Option<Failure>) -> Vec<Effect> {
        let Some(at) = self.owed.iter().position(|owed| owed == turn) else {
            return Vec::new();
        };
        self.owed.remove(at);
        self.ended.push(turn.clone());
        vec![Effect::TurnEnded(TurnEnd {
            turn: turn.clone(),
            stop_reason: stop,
            failure,
        })]
    }

    /// Hold `turn` as one Codeg keeps open, unless it already ended.
    fn owe(&mut self, turn: &TurnRef) {
        if !self.owed.contains(turn) && !self.ended.contains(turn) {
            self.owed.push(turn.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(id: &str) -> TurnRef {
        TurnRef {
            turn_id: TurnId::new(id),
            attempt: 1,
        }
    }

    fn binding() -> CredentialBinding {
        CredentialBinding::new("pi:fixture")
    }

    fn ended(effects: &[Effect]) -> Vec<(TurnRef, StopReason)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::TurnEnded(end) => Some((end.turn.clone(), end.stop_reason)),
                _ => None,
            })
            .collect()
    }

    fn updates(effects: &[Effect]) -> Vec<String> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::DispatchUpdate(update) if update.outcome == DispatchOutcome::Accepted => {
                    Some(update.op_id.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// `op_id` registered and written as `req-<op_id>`.
    fn written(state: &mut TurnState, op_id: &str, turn: &TurnRef, kind: OpKind) {
        state.register(Op::new(op_id, turn, kind));
        assert!(state.begin_write(op_id, &format!("req-{op_id}")));
    }

    fn answer(state: &mut TurnState, op_id: &str, disposition: &str) -> Vec<Effect> {
        let request = format!("req-{op_id}");
        state
            .on_response(&request, Answer::Disposition(Some(disposition)))
            .0
    }

    /// A run `op_id` started and delivered, its prompt returned.
    fn running(state: &mut TurnState, op_id: &str, turn: &TurnRef) {
        written(state, op_id, turn, OpKind::Prompt);
        answer(state, op_id, "started");
        state.on_agent_start(None);
        state.on_user_message(false);
        assert_eq!(state.finish(op_id).0, DispatchOutcome::Accepted);
    }

    /// Pi queued `op_id`: a `queue_update` with these lengths, then the
    /// answer.
    fn queued(state: &mut TurnState, op_id: &str, steering: usize, follow_up: usize) {
        state.on_queue_update(steering, follow_up);
        answer(state, op_id, "queued");
    }

    #[test]
    fn every_prompt_carries_a_streaming_behavior() {
        let command = prompt_command("hi", &[], StreamingBehavior::FollowUp);
        assert_eq!(
            command,
            json!({"type": "prompt", "message": "hi", "streamingBehavior": "followUp"})
        );
        let steer = prompt_command("go", &[json!({"type": "image"})], StreamingBehavior::Steer);
        assert_eq!(steer["streamingBehavior"], "steer");
        assert_eq!(steer["images"][0]["type"], "image");
        // A `!cmd` is text like any other.
        let shell = prompt_command("!rm -rf build", &[], StreamingBehavior::FollowUp);
        assert_eq!(shell["type"], "prompt");
        assert_eq!(shell["message"], "!rm -rf build");
    }

    #[test]
    fn prompt_input_inlines_resources_and_collects_images() {
        let (text, images) = prompt_input(&[
            PromptInputBlock::Text {
                text: "Look:".into(),
            },
            PromptInputBlock::Image {
                data: "AAAA".into(),
                mime_type: "image/png".into(),
                uri: None,
            },
            PromptInputBlock::Resource {
                uri: "file:///p/a.rs".into(),
                mime_type: None,
                text: Some("fn main() {}".into()),
                blob: None,
            },
        ]);
        assert_eq!(text, "Look:\n\n<file uri=\"file:///p/a.rs\">\nfn main() {}\n</file>");
        assert_eq!(
            images,
            [json!({"type": "image", "data": "AAAA", "mimeType": "image/png"})]
        );
    }

    #[test]
    fn aborted_wins_over_an_error_message() {
        // `interrupted-stream`: aborted with an errorMessage is a stop.
        let last = LastAssistant {
            stop_reason: Some("aborted".into()),
            error_message: Some(
                "OpenAI Responses stream ended before a terminal response event".into(),
            ),
            provider: Some("gs".into()),
            model: Some("gpt-5.6-sol".into()),
        };
        assert_eq!(
            settle_reason(true, Some(&last), &binding()),
            (StopReason::Cancelled, None)
        );
        let failed = LastAssistant {
            stop_reason: Some("error".into()),
            error_message: Some(r#"gs API error (401): {"code":"INVALID_API_KEY"}"#.into()),
            ..last
        };
        let (stop, failure) = settle_reason(false, Some(&failed), &binding());
        assert_eq!(stop, StopReason::Error);
        assert_eq!(failure.unwrap().class, FailureClass::Auth);
    }

    #[test]
    fn a_started_prompt_is_the_first_user_message_of_its_run_however_expanded() {
        let mut state = TurnState::default();
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        assert!(answer(&mut state, "op-1", "started").is_empty());
        assert!(!state.agent_start_is_own());
        state.on_agent_start(None);
        assert_eq!(state.current(), Some(&turn("t1")));
        // Whatever Pi expanded the template to: no text is compared.
        let (source, op_id, turn_id, _) = state.on_user_message(false);
        assert_eq!(source, UserMessageSource::Prompt);
        assert_eq!(op_id.as_deref(), Some("op-1"));
        assert_eq!(turn_id, Some(TurnId::new("t1")));
        assert_eq!(state.finish("op-1").0, DispatchOutcome::Accepted);
        assert!(state.op("op-1").is_none());
        // With nothing of Codeg's left, a later user message is nobody's.
        let (source, op_id, _, _) = state.on_user_message(false);
        assert_eq!((source, op_id), (UserMessageSource::Agent, None));
        let effects = state.on_settled(false, &binding());
        assert_eq!(ended(&effects), [(turn("t1"), StopReason::EndTurn)]);
        // A repeated `agent_settled` ends nothing.
        assert!(state.on_settled(false, &binding()).is_empty());
    }

    #[test]
    fn an_extension_s_user_message_is_never_an_op_s() {
        let mut state = TurnState::default();
        state.agent_turn(turn("agent-turn-1"));
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        queued(&mut state, "op-1", 0, 1);
        assert_eq!(state.finish("op-1").0, DispatchOutcome::Admitted);
        let (source, op_id, turn_id, effects) = state.on_user_message(true);
        assert_eq!((source, op_id), (UserMessageSource::Agent, None));
        assert_eq!(turn_id, Some(TurnId::new("agent-turn-1")));
        assert!(effects.is_empty());
        assert_eq!(state.op("op-1").map(|op| op.stage.clone()), Some(Stage::Queued));
    }

    #[test]
    fn a_queued_prompt_is_the_one_pi_takes_off_the_queue_and_ends_with_the_run() {
        let mut state = TurnState::default();
        running(&mut state, "op-0", &turn("t0"));
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        queued(&mut state, "op-1", 0, 1);
        assert_eq!(state.finish("op-1").0, DispatchOutcome::Admitted);
        state.on_queue_update(0, 0);
        let (_, op_id, turn_id, effects) = state.on_user_message(false);
        assert_eq!(op_id.as_deref(), Some("op-1"));
        assert_eq!(turn_id, Some(TurnId::new("t1")));
        assert_eq!(updates(&effects), ["op-1"]);
        // Never at the delivery: both turns end with the run.
        assert!(ended(&effects).is_empty());
        assert_eq!(state.current(), Some(&turn("t1")));
        assert_eq!(
            ended(&state.on_settled(false, &binding())),
            [
                (turn("t0"), StopReason::EndTurn),
                (turn("t1"), StopReason::EndTurn)
            ]
        );
    }

    #[test]
    fn a_delivery_before_the_queued_answer_is_the_prompt_s_at_once() {
        let mut state = TurnState::default();
        state.agent_turn(turn("agent-turn-1"));
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        state.on_queue_update(0, 1);
        state.on_queue_update(0, 0);
        // Delivered before the answer reached the session: still op-1's.
        let (source, op_id, turn_id, _) = state.on_user_message(false);
        assert_eq!(source, UserMessageSource::Prompt);
        assert_eq!(op_id.as_deref(), Some("op-1"));
        assert_eq!(turn_id, Some(TurnId::new("t1")));
        // The late answer changes nothing.
        assert!(answer(&mut state, "op-1", "queued").is_empty());
        assert_eq!(state.finish("op-1").0, DispatchOutcome::Accepted);
        assert_eq!(state.current(), Some(&turn("t1")));
    }

    #[test]
    fn a_run_an_extension_started_delivers_and_settles_a_queued_prompt() {
        let mut state = TurnState::default();
        // The extension's run: no agent turn from the controller.
        assert!(state.agent_start_is_own());
        state.on_agent_start(None);
        assert_eq!(state.current(), None);
        let (source, _, _, _) = state.on_user_message(true);
        assert_eq!(source, UserMessageSource::Agent);
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        queued(&mut state, "op-1", 0, 1);
        assert_eq!(state.finish("op-1").0, DispatchOutcome::Admitted);
        state.on_queue_update(0, 0);
        let (_, op_id, _, effects) = state.on_user_message(false);
        assert_eq!(op_id.as_deref(), Some("op-1"));
        assert_eq!(updates(&effects), ["op-1"]);
        assert!(ended(&effects).is_empty());
        let effects = state.on_settled(false, &binding());
        assert_eq!(ended(&effects), [(turn("t1"), StopReason::EndTurn)]);
        assert!(!state.is_busy());
    }

    #[test]
    fn steers_and_follow_ups_leave_by_their_own_queue() {
        let mut state = TurnState::default();
        running(&mut state, "op-0", &turn("t1"));
        written(&mut state, "op-1", &turn("t2"), OpKind::Prompt);
        queued(&mut state, "op-1", 0, 1);
        state.finish("op-1");
        written(&mut state, "op-2", &turn("t1"), OpKind::Steer);
        queued(&mut state, "op-2", 1, 1);
        assert!(matches!(state.finish_steer("op-2"), Ok(SteerOutcome::Injected)));
        // Pi delivers the steer first, although it was written later.
        state.on_queue_update(0, 1);
        let (source, op_id, turn_id, effects) = state.on_user_message(false);
        assert_eq!(source, UserMessageSource::Steer);
        assert_eq!(op_id.as_deref(), Some("op-2"));
        assert_eq!(turn_id, Some(TurnId::new("t1")));
        assert!(matches!(effects.as_slice(), [Effect::SteerConsumed(id)] if id == "op-2"));
        state.on_queue_update(0, 0);
        let (_, op_id, _, _) = state.on_user_message(false);
        assert_eq!(op_id.as_deref(), Some("op-1"));
    }

    #[test]
    fn a_cleared_queue_cancels_the_turns_of_what_it_held_once() {
        let mut state = TurnState::default();
        state.agent_turn(turn("agent-turn-1"));
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        queued(&mut state, "op-1", 0, 1);
        assert_eq!(state.finish("op-1").0, DispatchOutcome::Admitted);
        written(&mut state, "op-2", &turn("t1"), OpKind::Steer);
        queued(&mut state, "op-2", 1, 1);
        assert!(matches!(state.finish_steer("op-2"), Ok(SteerOutcome::Injected)));
        let plan = state.cancel_pending();
        assert!(plan.clear_queue && plan.abort);
        // `clear_queue`: the queues empty, then its answer.
        state.on_queue_update(0, 0);
        let effects = state.on_queue_cleared();
        assert_eq!(ended(&effects), [(turn("t1"), StopReason::Cancelled)]);
        assert!(state.op("op-1").is_none() && state.op("op-2").is_none());
        // The run ends after the abort; nothing ends twice.
        let effects = state.on_settled(true, &binding());
        assert_eq!(
            ended(&effects),
            [(turn("agent-turn-1"), StopReason::Cancelled)]
        );
    }

    #[test]
    fn a_slow_preflight_keeps_the_prompt_until_its_run_delivers_it() {
        let mut state = TurnState::default();
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        // No answer within the wait: admitted, kept.
        assert_eq!(state.finish("op-1").0, DispatchOutcome::Admitted);
        assert!(state.is_busy());
        answer(&mut state, "op-1", "started");
        assert!(!state.agent_start_is_own());
        state.on_agent_start(None);
        let (_, op_id, _, effects) = state.on_user_message(false);
        assert_eq!(op_id.as_deref(), Some("op-1"));
        assert_eq!(updates(&effects), ["op-1"]);
        assert!(state.op("op-1").is_none());
        assert_eq!(
            ended(&state.on_settled(false, &binding())),
            [(turn("t1"), StopReason::EndTurn)]
        );
    }

    #[test]
    fn a_late_refusal_or_handling_ends_an_admitted_turn() {
        let mut state = TurnState::default();
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        assert_eq!(state.finish("op-1").0, DispatchOutcome::Admitted);
        let (effects, _) = state.on_response("req-op-1", Answer::Refused("No API key found"));
        match effects.as_slice() {
            [Effect::TurnEnded(end)] => {
                assert_eq!(end.turn, turn("t1"));
                assert_eq!(end.stop_reason, StopReason::Error);
                assert_eq!(end.failure.as_ref().unwrap().class, FailureClass::Request);
            }
            other => panic!("expected the turn to end, got {other:?}"),
        }
        written(&mut state, "op-2", &turn("t2"), OpKind::Prompt);
        assert_eq!(state.finish("op-2").0, DispatchOutcome::Admitted);
        assert_eq!(
            ended(&answer(&mut state, "op-2", "handled")),
            [(turn("t2"), StopReason::EndTurn)]
        );
        assert!(!state.is_busy());
    }

    #[test]
    fn a_run_that_never_delivered_its_prompt_settles_it_once() {
        let mut state = TurnState::default();
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        answer(&mut state, "op-1", "started");
        // No `agent_start`: the run failed before it began.
        let effects = state.on_settled(false, &binding());
        assert_eq!(ended(&effects), [(turn("t1"), StopReason::EndTurn)]);
        let (outcome, effects) = state.finish("op-1");
        assert_eq!(outcome, DispatchOutcome::Admitted);
        assert!(ended(&effects).is_empty(), "the turn ended already");
    }

    #[test]
    fn cancel_withdraws_what_is_not_written_and_stops_what_is_on_the_wire() {
        let mut state = TurnState::default();
        state.register(Op::new("op-1", &turn("t1"), OpKind::Prompt));
        assert_eq!(state.cancel_pending(), CancelPlan::default());
        assert!(!state.begin_write("op-1", "req-op-1"));
        match state.finish("op-1").0 {
            DispatchOutcome::Rejected { failure } => {
                assert_eq!(failure.class, FailureClass::Request)
            }
            other => panic!("expected a rejection, got {other:?}"),
        }
        written(&mut state, "op-2", &turn("t2"), OpKind::Prompt);
        assert!(state.cancel_pending().abort);
        let (_, follow) = state.on_response("req-op-2", Answer::Disposition(Some("started")));
        assert_eq!(follow, Some(FollowUp::Abort));
    }

    #[test]
    fn the_process_exit_ends_every_turn_held_open() {
        let mut state = TurnState::default();
        written(&mut state, "op-1", &turn("t1"), OpKind::Prompt);
        answer(&mut state, "op-1", "started");
        state.finish("op-1");
        state.on_agent_start(None);
        let closing = state.on_exit(true, limits::transport_failure("gone"));
        assert_eq!(ended(&closing), [(turn("t1"), StopReason::Cancelled)]);

        let mut crashed = TurnState::default();
        crashed.agent_turn(turn("agent-turn-1"));
        written(&mut crashed, "op-2", &turn("t2"), OpKind::Prompt);
        let effects = crashed.on_exit(false, limits::transport_failure("pi exited (1)"));
        match effects.as_slice() {
            [Effect::TurnEnded(end)] => {
                assert_eq!(end.stop_reason, StopReason::Error);
                assert_eq!(end.failure.as_ref().unwrap().class, FailureClass::Transport);
            }
            other => panic!("expected one end, got {other:?}"),
        }
        // The prompt still waiting on its answer learns it is gone.
        assert_eq!(crashed.finish("op-2").0, DispatchOutcome::Unknown);
    }
}
