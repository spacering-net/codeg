//! codex driver: `ended`.
//!
//! Going on once a background command ends. Codex tells its model nothing of
//! a command that outlives the turn that ran it: the result waits for the
//! user's next message. So the driver says it, as Claude Code does: into the
//! turn that runs just then, else in a turn the agent starts for it.
//!
//! Only a command that ended by itself counts, not one the user stopped, and
//! never one a sub-agent ran. No turn is started after a stop: what ended
//! since is told with the user's next message. What the model gets is a frame
//! of Codeg's (`agent_mentions`), so neither the conversation nor its history
//! shows a message nobody wrote.

use std::sync::Arc;

use codeg_history::acp::agent_mentions::{
    render_ended_commands_frame, EndedCommand, MAX_ENDED_COMMANDS,
};

use super::types::{
    TurnStart, TurnStartParams, TurnSteer, TurnSteerParams, UserInput,
};
use super::{Inner, State};
use crate::driver::DriverError;

/// The commands that ended in the background and the agent has to hear of.
#[derive(Debug, Default)]
pub struct EndedCommands {
    /// The session goes on by itself: not a question asked once.
    pub wanted: bool,
    waiting: Vec<EndedCommand>,
    /// Some are being told.
    telling: bool,
    /// What didn't take them: the turn that ran, whose end they wait for, or,
    /// with none, the start of one, and they wait for the next turn.
    refused_by: Option<Option<String>>,
}

impl EndedCommands {
    pub fn push(&mut self, ended: EndedCommand) {
        if self.wanted {
            self.waiting.push(ended);
        }
    }

    /// The thread, or what ran in it, is gone.
    pub fn clear(&mut self) {
        self.waiting.clear();
        self.refused_by = None;
    }
}

/// Where the agent can hear of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hears {
    thread: String,
    /// The turn that hears of it; `None` starts one.
    turn: Option<String>,
}

/// Commands on their way to the agent.
struct Telling {
    to: Hears,
    ended: Vec<EndedCommand>,
}

/// What became of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    Arrived,
    /// Something else came first: they are told anew.
    Later,
    Refused,
}

impl State {
    /// The commands to tell of now, and where.
    fn tell_ended(&mut self) -> Option<Telling> {
        if self.ended.waiting.is_empty() || self.ended.telling {
            return None;
        }
        let to = self.hears()?;
        self.ended.telling = true;
        let count = self.ended.waiting.len().min(MAX_ENDED_COMMANDS);
        Some(Telling {
            to,
            ended: self.ended.waiting.drain(..count).collect(),
        })
    }

    /// Where the agent can hear of an ended command now, if it can.
    fn hears(&self) -> Option<Hears> {
        if self.closing || self.closed || self.resuming {
            return None;
        }
        let thread = self.thread.as_ref()?.id.clone();
        // A message is on its way: its turn hears of them.
        if self.turns.dispatching.iter().any(|sent| sent.native.is_none()) {
            return None;
        }
        if self
            .turns
            .latest()
            .is_some_and(|turn| self.items.is_stopped(&thread, &turn.id))
        {
            return None;
        }
        let turn = self.turns.active().map(|turn| turn.id.clone());
        if self.ended.refused_by.as_ref() == Some(&turn) {
            return None;
        }
        // The user is being asked: their answer starts the next turn.
        if turn.is_none() && !self.requests.is_empty() {
            return None;
        }
        Some(Hears { thread, turn })
    }

    fn told_ended(&mut self, telling: Telling, told: Told) {
        self.ended.telling = false;
        let Telling { to, ended } = telling;
        // Forked meanwhile: they are the old thread's.
        let gone = self.thread.as_ref().is_none_or(|thread| thread.id != to.thread);
        if told == Told::Arrived || gone {
            self.ended.refused_by = None;
            return;
        }
        self.ended.waiting.splice(..0, ended);
        if told == Told::Refused {
            // The turn ended meanwhile, or takes nothing in (a review); or
            // Codex can't start one, which would be the same at once.
            self.ended.refused_by = Some(to.turn);
        }
    }
}

impl Inner {
    /// Tell the agent about the background commands that have ended, if it
    /// can hear of them now.
    pub(super) fn tell_ended(self: &Arc<Self>) {
        let Some(telling) = self.state().tell_ended() else {
            return;
        };
        let inner = Arc::clone(self);
        tokio::spawn(async move {
            let told = inner.tell(&telling).await.unwrap_or_else(|error| {
                tracing::info!(
                    target: "codeg_lib::drivers::codex",
                    "[codex] not told that a background command ended: {error}"
                );
                Told::Refused
            });
            inner.state().told_ended(telling, told);
            // Another may have ended, or the turn that didn't take these.
            inner.tell_ended();
        });
    }

    async fn tell(&self, telling: &Telling) -> Result<Told, DriverError> {
        let Some(text) = render_ended_commands_frame(&telling.ended) else {
            return Ok(Told::Arrived);
        };
        let to = &telling.to;
        let thread_id = to.thread.clone();
        let input = vec![UserInput::text(text)];
        // Its own: the message is nobody's prompt.
        let client_user_message_id = Some(uuid::Uuid::new_v4().to_string());
        if let Some(turn) = &to.turn {
            let params = TurnSteerParams {
                thread_id,
                input,
                expected_turn_id: turn.clone(),
                client_user_message_id,
                additional_context: None,
            };
            return self
                .call_ok(self.transport.call::<TurnSteer>(&params))
                .await
                .map(|_| Told::Arrived);
        }
        if let Some(failure) = self.signed_out().await {
            return Err(DriverError::failed(failure));
        }
        self.send_settings(&to.thread).await?;
        let mut params = TurnStartParams {
            thread_id,
            input,
            client_user_message_id,
            ..TurnStartParams::default()
        };
        {
            let mut state = self.state();
            // The user may have sent a message, or stopped everything.
            if state.hears().as_ref() != Some(to) {
                return Ok(Told::Later);
            }
            state.settings().turn_start(&mut params);
            // The user's next message is guessed after this turn, not before.
            state.suggestions.goes_on();
            state.turns.starts_own();
        }
        // Codex takes it into a turn that began meanwhile.
        let started = self.call_ok(self.transport.call::<TurnStart>(&params)).await;
        let native = started.as_ref().ok().map(|started| started.turn.id.as_str());
        self.state().turns.own_started(native);
        started.map(|_| Told::Arrived)
    }
}
