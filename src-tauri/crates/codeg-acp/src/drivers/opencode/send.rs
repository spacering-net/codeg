//! opencode driver: `send`. A message on its way to OpenCode.
//!
//! What a call answers says only that OpenCode has the message. What became of
//! it comes as events ([`turn`]), so the call waits a moment for those, to tell
//! of the delivery itself, and leaves the rest to them.
//!
//! When no answer came the message may be there all the same, so it is looked
//! for. One that isn't found is `Unknown`, and is never sent again. The client's
//! own tries end with a stop, and once the agent has the message: a later one
//! would put it back after it was taken out of the inbox, or rewound.
//!
//! A goal that is resumed goes the same way, since OpenCode sends a message for
//! it ([`Live::resume_goal`]).

use std::sync::Arc;
use std::time::Duration;

use codeg_protocol::agent::{
    DispatchOutcome, Failure, FailureClass, GoalAction, SteerOutcome, StopReason, TurnId,
};

use super::client::{ApiError, ApiResult, ErrorTag};
use super::commands::{asked, slash, Asked, COMPACT};
use super::limits::api_failure;
use super::open::{failed, request_failure};
use super::session::{
    claim_of, transport_failure, turn_effects, Effect, State, Task, EVENT_WAIT,
};
use super::turn::{self, Op, OpKind, Stage};
use super::types::{new_message_id, CommandInput, Delivery, InboxKind, PromptInput};
use super::{goal, one_shot, prompt, Live};
use crate::driver::{Dispatch, DriverError, OneShot};

/// How long a steer waits for the prompt before it to be in the inbox: it would
/// be read ahead of that.
const PROMPT_WAIT: Duration = Duration::from_secs(10);

/// What a call that sends a message came to.
enum Sent {
    /// OpenCode has it, under this id if it says so.
    Has(Option<String>),
    /// It is done, and this is what there is to say of it.
    Done(String),
    /// It is certain that OpenCode doesn't have it.
    Refused(Failure),
    Lost,
}

impl Sent {
    fn of(answer: ApiResult<Option<String>>) -> Self {
        match answer {
            Ok(id) => Self::Has(id),
            Err(error) if error.tag() == Some(ErrorTag::CommandExecution) => {
                Self::Done(error.to_string())
            }
            Err(error) if error.did_nothing() => Self::Refused(api_failure(&error)),
            Err(error) => {
                lost(&error);
                Self::Lost
            }
        }
    }
}

fn lost(error: &ApiError) {
    tracing::warn!(
        target: "codeg_lib::drivers::opencode",
        %error,
        "it isn't certain that OpenCode has a message"
    );
}

impl Live {
    /// Send `dispatch`: as a turn of its own, or into the one that runs.
    pub(super) async fn send(&self, dispatch: Dispatch, kind: OpKind) -> DispatchOutcome {
        let Dispatch { op_id, turn, input } = dispatch;
        let shared = &self.shared;
        let op = Op::new(&op_id, &turn, kind, None);
        shared.update(|state| {
            // It is a conversation's from here on, though the message may never
            // get to it: that one opens it again.
            state.fresh = false;
            state.turns.add(op);
            Vec::new()
        });
        let message = prompt::message(&input).await;
        self.mount().await;
        if let Err(error) = self.make_way().await {
            return self.refuse(&op_id, failure_of(error));
        }

        let session = shared.session();
        let asked = {
            let state = shared.lock();
            asked(&message.text, &state.commands, &state.skills)
        };
        let is_compaction = asked == Asked::Compact;
        // A command's message is OpenCode's to name.
        let is_command = matches!(asked, Asked::Command { .. });
        let id = new_message_id();
        if !self.goes_out(&op_id, (!is_command).then_some(id.as_str())) {
            let why = "The message was stopped before it was sent";
            return self.refuse(&op_id, Failure::new(FailureClass::Request, why));
        }
        let api = shared.api.as_ref();
        let sent = match asked {
            Asked::Message { skills } => {
                let prompt = PromptInput {
                    id,
                    text: message.text,
                    files: message.files,
                    skills,
                    metadata: None,
                    delivery: Delivery::Steer,
                };
                let is_settled = |state: &State| {
                    let op = state.turns.op(&op_id);
                    !state.turns.is_open(&op_id) || op.is_some_and(|op| op.stopped)
                };
                tokio::select! {
                    biased;
                    answer = api.prompt(&session, &prompt) => {
                        Sent::of(answer.map(|item| Some(item.id)))
                    }
                    _ = shared.wait_until(Duration::MAX, is_settled) => Sent::Lost,
                }
            }
            Asked::Compact => {
                let answer = api.compact(&session, &id, Delivery::Steer).await;
                Sent::of(answer.map(|item| Some(item.id)))
            }
            Asked::Command { name, arguments } => {
                let ran = format!("Ran /{name}.");
                let command = CommandInput {
                    name,
                    text: arguments,
                    files: message.files,
                    delivery: Delivery::Steer,
                };
                let answer = api.command(&session, &command).await;
                match Sent::of(answer.map(|()| None)) {
                    Sent::Has(_) => match self.sent_something(&op_id).await {
                        true => Sent::Has(None),
                        false => Sent::Done(ran),
                    },
                    sent => sent,
                }
            }
        };
        match sent {
            Sent::Has(Some(id)) => {
                shared.update(|state| turn_effects(state.turns.waits(&op_id, &id)).collect());
            }
            Sent::Has(None) => {}
            Sent::Done(text) => return self.answer(&op_id, turn.turn_id, text),
            Sent::Refused(failure) => return self.refuse(&op_id, failure),
            Sent::Lost => self.look_for(&op_id, is_compaction).await,
        }
        self.follow_up(&op_id, kind).await;
        self.returned(&op_id)
    }

    /// `op_id` goes out as the message `id`, or as what its command sends.
    /// `false` when it was stopped before.
    fn goes_out(&self, op_id: &str, id: Option<&str>) -> bool {
        let mut goes = false;
        self.shared.update(|state| {
            goes = state.turns.send(op_id);
            if let Some(id) = id.filter(|_| goes) {
                state.turns.name(op_id, id);
                if let Some(op) = state.turns.op(op_id) {
                    state.projector.claim(id, claim_of(op));
                }
            }
            Vec::new()
        });
        goes
    }

    /// Whether the command `op_id`, which is done, sent a message: that was in
    /// the inbox before the command ended. That is asked for until OpenCode says,
    /// or the user stops: nothing else would end the turn of one that sent none.
    async fn sent_something(&self, op_id: &str) -> bool {
        let shared = &self.shared;
        let sent = |state: &State| {
            let op = state.turns.op(op_id);
            !state.turns.is_open(op_id) || op.is_some_and(|op| op.message_id.is_some())
        };
        while !shared.read_so_far().await && !shared.wait_until(EVENT_WAIT, sent).await {
            // The events are late.
            if let Ok((inbox, rows)) = shared.sent_so_far().await {
                shared.update(|state| {
                    state.sent(&inbox, &rows);
                    Vec::new()
                });
                break;
            }
        }
        let state = shared.lock();
        sent(&state)
    }

    /// No answer came for `op_id`: see whether OpenCode has it. A compaction
    /// may have joined one that waits.
    async fn look_for(&self, op_id: &str, is_compaction: bool) {
        let shared = &self.shared;
        let is_known = |state: &State| {
            let op = state.turns.op(op_id);
            op.is_none_or(|op| op.stage != Stage::Sent)
        };
        if shared.wait_until(EVENT_WAIT, is_known).await {
            return;
        }
        let Ok(inbox) = shared.api.inbox(&shared.session()).await else {
            return;
        };
        shared.update(|state| {
            let op = state.turns.op(op_id);
            let id = op.and_then(|op| op.message_id.as_deref());
            let own = inbox.iter().find(|waiting| Some(waiting.id.as_str()) == id);
            let joined = || {
                let mut items = inbox.iter().filter(|_| is_compaction);
                items.find(|waiting| waiting.item.kind == InboxKind::Compaction)
            };
            match own.or_else(joined) {
                Some(waiting) => turn_effects(state.turns.waits(op_id, &waiting.id)).collect(),
                None => Vec::new(),
            }
        });
    }

    /// `op_id` is OpenCode's now. One the user stopped while it was being sent
    /// is taken back; of any other prompt the delivery is waited for.
    async fn follow_up(&self, op_id: &str, kind: OpKind) {
        let shared = &self.shared;
        let stopped = {
            let state = shared.lock();
            let op = state.turns.op(op_id).filter(|op| op.stopped);
            op.and_then(|op| op.message_id.clone())
        };
        if let Some(id) = stopped {
            shared.take_back(&[id]).await;
            return;
        }
        if kind != OpKind::Prompt {
            return;
        }
        let is_settled = |state: &State| !state.turns.is_open(op_id);
        if !shared.wait_until(EVENT_WAIT, is_settled).await {
            // Nothing may ever take it up: an interrupt that came in between
            // keeps OpenCode from starting for it.
            shared.update(|state| match state.turns.is_running() {
                true => Vec::new(),
                false => vec![Effect::Task(Task::LookAgain)],
            });
        }
    }

    fn returned(&self, op_id: &str) -> DispatchOutcome {
        let mut outcome = DispatchOutcome::Unknown;
        self.shared.update(|state| {
            outcome = state.turns.returned(op_id);
            Vec::new()
        });
        outcome
    }

    /// `op_id` never got to OpenCode.
    fn refuse(&self, op_id: &str, failure: Failure) -> DispatchOutcome {
        self.shared.update(|state| {
            state.turns.forget(op_id);
            Vec::new()
        });
        DispatchOutcome::Rejected { failure }
    }

    /// `op_id` is done without the model: `text` says so in its turn.
    fn answer(&self, op_id: &str, turn_id: TurnId, text: String) -> DispatchOutcome {
        self.shared.update(|state| {
            state.turns.forget(op_id);
            vec![state.reply(turn_id, text)]
        });
        DispatchOutcome::Handled
    }

    /// Send `dispatch` into the turn that runs.
    pub(super) async fn steer(&self, dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        let shared = &self.shared;
        let is_free = |state: &State| !state.turns.is_sending();
        shared.wait_until(PROMPT_WAIT, is_free).await;
        let joins = {
            let state = shared.lock();
            state.turns.is_busy() && !state.one_shot
        };
        // A compaction is a turn of its own.
        let typed = prompt::typed(&dispatch.input);
        if !joins || slash(&typed).is_some_and(|(name, _)| name == COMPACT) {
            return Ok(SteerOutcome::PromptRequired);
        }
        let op_id = dispatch.op_id.clone();
        match self.send(dispatch, OpKind::Steer).await {
            DispatchOutcome::Accepted | DispatchOutcome::Admitted => Ok(SteerOutcome::Injected),
            DispatchOutcome::Handled => {
                let consumed = turn::Effect::SteerConsumed(op_id);
                shared.update(|_| vec![Effect::Turn(consumed)]);
                Ok(SteerOutcome::Injected)
            }
            DispatchOutcome::Rejected { failure } => Err(DriverError::failed(failure)),
            _ => {
                let why = "OpenCode did not say whether it has the message";
                Err(DriverError::failed(transport_failure(why)))
            }
        }
    }

    /// Have the paused goal go on. OpenCode refuses that of any other, and sends
    /// itself a message for it: nothing that was stopped goes with that one, and
    /// a stop takes it back. The turn that starts for it is the agent's own.
    pub(super) async fn resume_goal(&self) -> Result<(), DriverError> {
        let op_id = new_message_id();
        self.shared.update(|state| {
            state.turns.add(Op::resume(&op_id));
            Vec::new()
        });
        let resumed = self.resume_as(&op_id).await;
        self.shared.update(|state| {
            let op = state.turns.op(&op_id);
            // Without its message there is nothing to stop, nor to deliver.
            if op.is_some_and(|op| op.message_id.is_some()) {
                state.turns.returned(&op_id);
            } else {
                state.turns.forget(&op_id);
            }
            Vec::new()
        });
        resumed
    }

    async fn resume_as(&self, op_id: &str) -> Result<(), DriverError> {
        let shared = &self.shared;
        self.mount().await;
        self.make_way().await?;
        if !self.goes_out(op_id, None) {
            return Err(request_failure("The goal was stopped before it went on"));
        }
        let (api, session) = (shared.api.as_ref(), shared.session());
        let lost = match api.command(&session, &goal::command(GoalAction::Resume)).await {
            Ok(()) => {
                self.sent_something(op_id).await;
                None
            }
            Err(error)
                if error.did_nothing() || error.tag() == Some(ErrorTag::CommandExecution) =>
            {
                return Err(failed(error));
            }
            Err(error) => {
                // It may go on all the same, once OpenCode is through with it.
                // Its message has no id of Codeg's to be found by.
                self.look_for(op_id, false).await;
                self.sent_something(op_id).await;
                Some(error)
            }
        };
        let is_stopped = shared.lock().turns.op(op_id).is_some_and(|op| op.stopped);
        self.follow_up(op_id, OpKind::Resume).await;
        if is_stopped {
            // OpenCode would have it run still, with nothing that works on it.
            let _ = api.command(&session, &goal::command(GoalAction::Pause)).await;
        }
        lost.map_or(Ok(()), |error| Err(failed(error)))
    }

    /// Have a text written for `dispatch`, without a session ([`one_shot`]).
    pub(super) async fn write(
        self: &Arc<Self>,
        one_shot: OneShot,
        dispatch: Dispatch,
    ) -> DispatchOutcome {
        let Dispatch { op_id, turn, input } = dispatch;
        let text = prompt::message(&input).await.text;
        let id = new_message_id();
        let mut model = None;
        self.shared.update(|state| {
            model = state.selection.model.clone();
            let op = Op::new(&op_id, &turn, OpKind::Prompt, Some(id.clone()));
            state.turns.add(op);
            state.turns.send(&op_id);
            state.turns.started();
            turn_effects(state.turns.delivered(&id)).collect()
        });
        let live = Arc::clone(self);
        tokio::spawn(async move {
            let shared = &live.shared;
            let over = |state: &State| !state.turns.is_running() || state.turns.is_stopping();
            let api = shared.api.as_ref();
            let answer = tokio::select! {
                biased;
                _ = shared.wait_until(Duration::MAX, over) => None,
                answer = one_shot::write(api, &one_shot, &text, model.as_ref()) => Some(answer),
            };
            shared.update(|state| written(state, answer));
        });
        self.returned(&op_id)
    }
}

/// The turn that had a text written is over: with that text, or `None` when it
/// was stopped.
fn written(state: &mut State, answer: Option<ApiResult<String>>) -> Vec<Effect> {
    let Some(turn) = state.turns.current().cloned() else {
        // The server is gone, and the turn with it.
        return Vec::new();
    };
    match answer {
        Some(Ok(text)) => {
            let mut effects = vec![state.reply(turn.turn_id, text)];
            effects.extend(state.ended(StopReason::EndTurn, None));
            effects
        }
        Some(Err(error)) => state.ended(StopReason::Error, Some(api_failure(&error))),
        None => state.ended(StopReason::Cancelled, None),
    }
}

/// `error` as the failure of a message that wasn't sent.
pub(super) fn failure_of(error: DriverError) -> Failure {
    match error {
        DriverError::Failed(failure) => *failure,
        error => Failure::new(FailureClass::Transport, error.to_string()),
    }
}
