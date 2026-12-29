//! zcode driver: `send`. A message on its way to ZCode.
//!
//! ZCode's answer says only that it has the message. That the agent has it, a row
//! says ([`turn`](super::turn)), so the call waits a moment for that, to tell of
//! the delivery itself, and leaves the rest to the rows.
//!
//! When no answer came, ZCode may have it all the same: it is looked for in the
//! queue and in the rows, then ZCode's record of the command says. One that ZCode
//! certainly never got is sent again under its id, once. When ZCode doesn't say,
//! nobody knows, and nothing is sent again.
//!
//! What somebody else left in the queue, which a stop holds back, stays there: the
//! message says so ([`HeldQueue`]), and is sent anew when that has changed by the
//! time ZCode reads it.

use std::sync::Arc;
use std::time::Duration;

use codeg_history::acp::types::PromptInputBlock;
use codeg_protocol::agent::{
    DispatchOutcome, Failure, FailureClass, SteerOutcome, StopReason, TurnId,
};

use super::commands::{asked, is_command, Asked, GoalCommand};
use super::goal;
use super::items::Projector;
use super::limits::api_failure;
use super::one_shot;
use super::prompt;
use super::session::{
    claim_of, failed, failure_of, request_failure, transport_failure, turn_effects, Conversation,
    Effect, Shared,
};
use super::stop::STATE_WAIT;
use super::transport::{read_ack, ApiError, ApiResult, HELD_QUEUE};
use super::turn::{self, Op, OpKind, Stage};
use super::types::{
    new_command_id, Ack, Command, Delivery, HeldQueue, HeldQueueDisposition, ModelOptions,
    ModelSelection, SendGoalCommand, SendText,
};
use crate::driver::{Dispatch, DriverError, OneShot};

/// How often a message is sent anew when the queue it was about has changed.
const QUEUE_TRIES: usize = 3;
/// How long the state may take to tell of such a change.
const QUEUE_WAIT: Duration = Duration::from_millis(200);
/// How long a steer waits for the prompt before it to be at ZCode: it would
/// begin a turn of its own ahead of that.
const PROMPT_WAIT: Duration = Duration::from_secs(4);

/// What became of a message on its way.
#[derive(Debug)]
pub enum Sent {
    /// ZCode has it.
    Has,
    /// It certainly never will.
    Refused(Failure),
    /// Nobody knows, or nobody has to any more: the agent has it already, or the
    /// user stopped it.
    Lost,
}

/// What there is to do for a message.
enum Ask {
    Send(Command),
    /// It is done, and this is what there is to say of it.
    Done(String),
}

/// `op`, which is about to go out, is Codeg's own message.
fn claim(projector: &mut Projector, op: &Op) {
    projector.claim(&op.command_id, claim_of(op));
    // A row has only their names.
    if !op.pictures.is_empty() {
        projector.attach(&op.command_id, op.pictures.clone());
    }
}

fn lost(error: &ApiError) {
    tracing::warn!(
        target: "codeg_lib::drivers::zcode::send",
        %error,
        "it isn't certain that ZCode has a message"
    );
}

impl Conversation {
    /// What is to become of what waits in the queue and isn't started any more: a
    /// message has to say.
    fn held_queue(&self) -> Option<HeldQueue> {
        let queue = &self.state().queue;
        if queue.auto_drain || queue.items.is_empty() {
            return None;
        }
        Some(HeldQueue {
            disposition: HeldQueueDisposition::KeepQueueAndSend,
            expected: queue.items.iter().map(|item| item.queue_item_id.clone()).collect(),
        })
    }

    /// `command`, as it is to be sent now.
    fn as_of_now(&self, command: Command, kind: OpKind) -> Command {
        let held_queue = self.held_queue();
        match command {
            Command::SendText(sent) => Command::SendText(SendText {
                // One that waited would wait for the goal to be reached.
                requested_delivery: match kind == OpKind::Steer || self.has_goal() {
                    true => Delivery::Guide,
                    false => Delivery::Queue,
                },
                held_queue,
                ..sent
            }),
            Command::SendGoalCommand(sent) => {
                Command::SendGoalCommand(SendGoalCommand { held_queue, ..sent })
            }
            command => command,
        }
    }

    /// `op_id` goes out as `command`. `false` when it was stopped before.
    fn goes_out(&mut self, op_id: &str, command: Command) -> bool {
        let Some(kind) = self.turns.op(op_id).map(|op| op.kind) else {
            return false;
        };
        let mut command = self.as_of_now(command, kind);
        if let Command::SendText(sent) = &mut command {
            // ZCode puts the text of a command in its place.
            if !is_command(&sent.text, &self.commands) {
                sent.text.push_str(&self.instructions.concat());
            }
        }
        let Some(op) = self.turns.goes_out(op_id, command) else {
            return false;
        };
        claim(&mut self.projector, op);
        true
    }

    /// `op_id`, which certainly isn't at ZCode, goes out once more, under another
    /// id. `false` when it is stopped, or settled.
    pub fn goes_anew(&mut self, op_id: &str) -> bool {
        let op = self.turns.op(op_id);
        let Some((kind, command)) = op.and_then(|op| Some((op.kind, op.command.clone()?))) else {
            return false;
        };
        let command = self.as_of_now(command, kind);
        let Some(op) = self.turns.anew(op_id, command) else {
            return false;
        };
        claim(&mut self.projector, op);
        true
    }

    /// The model a text is written by, as the session would run on it.
    fn model(&self) -> ModelSelection {
        let config = &self.state().config;
        let level = Some(config.thought.clone()).filter(|level| !level.is_empty());
        ModelSelection {
            provider_id: config.provider.clone(),
            model_id: config.model.clone(),
            options: level.map(|level| ModelOptions {
                reasoning_level: Some(level),
            }),
        }
    }
}

impl Shared {
    /// Send `dispatch`: as a turn of its own, or into the one that runs.
    pub async fn send(self: &Arc<Self>, dispatch: Dispatch, kind: OpKind) -> DispatchOutcome {
        let Dispatch { op_id, turn, input } = dispatch;
        let mut op = Op::new(&op_id, &turn, kind);
        op.pictures = prompt::pictures(&input);
        self.update(|state| {
            state.hushed = false;
            state.turns.add(op);
            state.name_turn();
            Vec::new()
        });
        let command = match self.read(&input).await {
            Ok(Ask::Send(command)) => command,
            Ok(Ask::Done(text)) => return self.answer(&op_id, turn.turn_id, text),
            Err(error) => return self.refuse(&op_id, failure_of(error)),
        };
        if let Err(error) = self.make_way().await {
            return self.refuse(&op_id, failure_of(error));
        }
        let mut goes = false;
        self.update(|state| {
            goes = state.goes_out(&op_id, command);
            Vec::new()
        });
        if !goes {
            let why = "The message was stopped before it was sent";
            return self.refuse(&op_id, Failure::new(FailureClass::Request, why));
        }
        match self.transmit(&op_id).await {
            Sent::Refused(failure) => return self.refuse(&op_id, failure),
            Sent::Has if kind == OpKind::Prompt => {
                self.wait_until(STATE_WAIT, |state| state.is_settled(&op_id)).await;
            }
            Sent::Has | Sent::Lost => {}
        }
        self.returned(&op_id)
    }

    /// What `input` asks for. What Codeg does itself for it is done by the time
    /// this returns.
    async fn read(&self, input: &[PromptInputBlock]) -> Result<Ask, DriverError> {
        let message = prompt::message(input).map_err(request_failure)?;
        match asked(&message.text) {
            Asked::Compact => Ok(Ask::Send(Command::Compact {
                model_selection: None,
            })),
            Asked::Goal(GoalCommand::Set(_)) if !message.files.is_empty() => {
                let why = "ZCode takes a goal without files. Send them in a message before it";
                Err(request_failure(why))
            }
            Asked::Goal(command) => self.goal(command).await,
            Asked::Message => {
                let mut attachments = Vec::new();
                for file in &message.files {
                    let (name, mime) = (&file.name, &file.mime);
                    let sent = self.api.upload(&self.session, name, mime, &file.bytes).await;
                    attachments.push(sent.map_err(failed)?);
                }
                Ok(Ask::Send(Command::SendText(SendText {
                    text: message.text,
                    attachments,
                    requested_delivery: Delivery::Queue,
                    held_queue: None,
                })))
            }
        }
    }

    /// `/goal`, and what follows it.
    async fn goal(&self, command: GoalCommand) -> Result<Ask, DriverError> {
        let (has_goal, is_paused, told) = {
            let state = self.lock();
            let state = state.state();
            (state.goal.is_some(), goal::is_paused(state), goal::told(state))
        };
        let said = match command {
            GoalCommand::Set(text) => {
                // Two goals would go on beside each other's turns.
                self.end_goal().await.map_err(failed)?;
                let held_queue = None;
                let set = SendGoalCommand { text, held_queue };
                return Ok(Ask::Send(Command::SendGoalCommand(set)));
            }
            GoalCommand::Resume if is_paused => return Ok(Ask::Send(Command::ResumeGoal {})),
            GoalCommand::Pause if has_goal && !is_paused => {
                self.pause_goal().await.map_err(failed)?;
                "The goal is paused. /goal resume goes on with it".to_owned()
            }
            GoalCommand::Clear if has_goal => {
                self.clear_goal().await.map_err(failed)?;
                "The goal is cleared".to_owned()
            }
            _ => told,
        };
        Ok(Ask::Done(said))
    }

    /// Have ZCode do `command`, sent under `id`.
    async fn order(&self, id: &str, command: &Command) -> ApiResult<Ack> {
        match command.needs_base() {
            true => self.on_base(id, command).await,
            false => self.api.command(Some(&self.session), id, command, None).await,
        }
    }

    /// Send the message of `op_id`, which goes out, and find out whether ZCode has
    /// it. That ends when the agent has it, or the user stops it.
    pub async fn transmit(self: &Arc<Self>, op_id: &str) -> Sent {
        let is_settled = |state: &Conversation| state.is_settled(op_id);
        let mut tries = 0;
        let mut was_repeated = false;
        loop {
            let (id, command, held) = {
                let state = self.lock();
                let goes = |op: &&Op| op.stage == Stage::Sent && !op.stopped;
                let op = state.turns.op(op_id).filter(goes);
                match op.and_then(|op| Some((op.command_id.clone(), op.command.clone()?))) {
                    Some((id, command)) => (id, command, state.held_queue()),
                    None => return Sent::Lost,
                }
            };
            let answer = tokio::select! {
                biased;
                answer = self.order(&id, &command) => answer,
                _ = self.wait_until(Duration::MAX, is_settled) => return Sent::Lost,
            };
            let error = match answer {
                Ok(_) => {
                    self.lock().turns.has(op_id);
                    return Sent::Has;
                }
                Err(error) => error,
            };
            let is_about_queue = matches!(
                error.reason(),
                Some(HELD_QUEUE | "guard.heldQueueConfirmationStale")
            );
            if is_about_queue && tries < QUEUE_TRIES {
                tries += 1;
                self.wait_until(QUEUE_WAIT, |state| state.held_queue() != held).await;
                let mut goes = false;
                self.update(|state| {
                    goes = state.goes_anew(op_id);
                    Vec::new()
                });
                if goes {
                    continue;
                }
                return Sent::Lost;
            }
            if error.did_nothing() {
                return Sent::Refused(api_failure(&error));
            }
            lost(&error);
            match self.look_for(op_id, &id).await {
                Some(sent) => return sent,
                None if was_repeated => return Sent::Lost,
                None => was_repeated = true,
            }
        }
    }

    /// No answer came for the message of `op_id`, sent as `id`: what became of it.
    /// `None` when ZCode never got it.
    async fn look_for(self: &Arc<Self>, op_id: &str, id: &str) -> Option<Sent> {
        let is_queued = |state: &Conversation| {
            state.state().queue.items.iter().any(|item| item.source_command_id == id)
        };
        let is_settled = |state: &Conversation| state.is_settled(op_id);
        let has = || {
            self.lock().turns.has(op_id);
            Some(Sent::Has)
        };
        if self.wait_until(STATE_WAIT, |state| is_queued(state) || is_settled(state)).await {
            let is_settled = is_settled(&self.lock());
            return if is_settled { Some(Sent::Lost) } else { has() };
        }
        let record = tokio::select! {
            biased;
            record = self.api.command_record(&self.session, id) => record,
            _ = self.wait_until(Duration::MAX, is_settled) => return Some(Sent::Lost),
        };
        match record {
            Err(_) => Some(Sent::Lost),
            Ok(record) if record.turn.is_some() => {
                // It may have had its turn by now.
                self.update(|state| state.found(op_id, id, record));
                has()
            }
            Ok(record) => match read_ack(record.ack?) {
                Ok(_) => has(),
                Err(error) if error.did_nothing() => Some(Sent::Refused(api_failure(&error))),
                Err(_) => Some(Sent::Lost),
            },
        }
    }

    /// What the call that sent `op_id` answers. From here on somebody else looks
    /// after it.
    fn returned(self: &Arc<Self>, op_id: &str) -> DispatchOutcome {
        let mut outcome = DispatchOutcome::Unknown;
        self.update(|state| {
            outcome = state.turns.returned(op_id);
            state.look().into_iter().collect()
        });
        outcome
    }

    /// `op_id` never got to ZCode.
    fn refuse(self: &Arc<Self>, op_id: &str, failure: Failure) -> DispatchOutcome {
        self.update(|state| {
            if let Some(op) = state.turns.op(op_id) {
                state.projector.unclaim(&op.command_id);
            }
            state.turns.forget(op_id);
            Vec::new()
        });
        DispatchOutcome::Rejected { failure }
    }

    /// `op_id` is done without the model: `text` says so in its turn.
    fn answer(self: &Arc<Self>, op_id: &str, turn_id: TurnId, text: String) -> DispatchOutcome {
        self.update(|state| {
            state.turns.forget(op_id);
            vec![state.reply(turn_id, text)]
        });
        DispatchOutcome::Handled
    }

    /// Send `dispatch` into the turn that runs.
    pub async fn steer(self: &Arc<Self>, dispatch: Dispatch) -> Result<SteerOutcome, DriverError> {
        let is_sent = |state: &Conversation| !state.turns.is_sending();
        let is_sent = self.wait_until(PROMPT_WAIT, is_sent).await;
        let joins = {
            let state = self.lock();
            let typed = prompt::typed(&dispatch.input);
            // These are turns of their own.
            let is_turn = match asked(&typed) {
                Asked::Compact | Asked::Goal(GoalCommand::Set(_) | GoalCommand::Resume) => true,
                Asked::Goal(_) => false,
                Asked::Message => is_command(&typed, &state.commands),
            };
            state.turns.is_busy() && !state.one_shot && !is_turn
        };
        if !joins || !is_sent {
            return Ok(SteerOutcome::PromptRequired);
        }
        let op_id = dispatch.op_id.clone();
        match self.send(dispatch, OpKind::Steer).await {
            DispatchOutcome::Accepted | DispatchOutcome::Admitted => Ok(SteerOutcome::Injected),
            DispatchOutcome::Handled => {
                let consumed = turn::Effect::SteerConsumed(op_id);
                self.update(|_| vec![Effect::Turn(consumed)]);
                Ok(SteerOutcome::Injected)
            }
            DispatchOutcome::Rejected { failure } => Err(DriverError::failed(failure)),
            _ => {
                let why = "ZCode did not say whether it has the message";
                Err(DriverError::failed(transport_failure(why)))
            }
        }
    }

    /// Have the conversation compacted, in a turn of the agent's.
    pub async fn compact(&self) -> Result<(), DriverError> {
        self.make_way().await?;
        let compact = Command::Compact {
            model_selection: None,
        };
        self.order(&new_command_id(), &compact).await.map(|_| ()).map_err(failed)
    }

    /// Have a text written for `dispatch`, without a session ([`one_shot`]).
    pub fn write(self: &Arc<Self>, ask: OneShot, dispatch: Dispatch) -> DispatchOutcome {
        let Dispatch { op_id, turn, input } = dispatch;
        let text = match prompt::message(&input) {
            Ok(message) => message.text,
            Err(why) => {
                return DispatchOutcome::Rejected {
                    failure: Failure::new(FailureClass::Request, why),
                }
            }
        };
        let model = self.lock().model();
        self.update(|state| {
            state.turns.add(Op::new(&op_id, &turn, OpKind::Prompt));
            // It is a call and no command, but on its way like one.
            let sent = Command::SendText(SendText {
                text: text.clone(),
                attachments: Vec::new(),
                requested_delivery: Delivery::StartNow,
                held_queue: None,
            });
            state.turns.goes_out(&op_id, sent);
            state.turns.has(&op_id);
            Vec::new()
        });
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            let operation = new_command_id();
            let api = shared.api.as_ref();
            let is_over = |state: &Conversation| state.is_settled(&op_id);
            let answer = tokio::select! {
                biased;
                _ = shared.wait_until(Duration::MAX, is_over) => None,
                answer = one_shot::write(api, &ask, &text, &model, &operation) => Some(answer),
            };
            if answer.is_none() {
                // It is no loss when it goes on: nobody reads it.
                let _ = api.cancel_generate_text(&operation).await;
            }
            shared.update(|state| written(state, &op_id, turn.turn_id, answer));
        });
        DispatchOutcome::Accepted
    }
}

/// The turn that had a text written is over: with that text, or `None` when it
/// was stopped.
fn written(
    state: &mut Conversation,
    op_id: &str,
    turn_id: TurnId,
    answer: Option<ApiResult<String>>,
) -> Vec<Effect> {
    if !state.turns.is_open(op_id) {
        // The server is gone, and the turn with it.
        return Vec::new();
    }
    let mut effects = Vec::new();
    let (stop_reason, failure) = match answer {
        Some(Ok(text)) => {
            effects.push(state.reply(turn_id, text));
            (StopReason::EndTurn, None)
        }
        Some(Err(error)) => (StopReason::Error, Some(api_failure(&error))),
        None => (StopReason::Cancelled, None),
    };
    effects.extend(turn_effects(state.turns.done(op_id, stop_reason, failure)));
    // The call has said that it is accepted.
    state.turns.returned(op_id);
    effects
}
