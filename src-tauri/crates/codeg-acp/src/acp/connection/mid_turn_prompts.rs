//! Own the responses to concurrent ACP prompts until the last one settles.
//! Devin echoes its client message id. The Antigravity CLI has no early receipt
//! and hands the remaining work to the most recent prompt.

use std::collections::HashMap;

use agent_client_protocol::schema::v1::{
    Meta, PromptRequest, PromptResponse, SessionId, StopReason,
};
use agent_client_protocol::{Agent, ConnectionTo, Dispatch};
use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use futures::FutureExt;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use std::sync::Arc;

use tokio::sync::RwLock;

use super::{
    agent_error_text, map_prompt_blocks, prompt_rejection_is_terminal, record_provisional_steer,
    record_steer, record_steer_rejected, version_at_least, SteerOutcome,
};
use crate::acp::session_state::SessionState;
use crate::acp::emit::emit_with_state_gated;
use crate::web::event_bridge::EventEmitter;
use crate::acp::error::AcpError;
use crate::acp::feedback::{FeedbackStatus, MidTurnAdapter, STEER_REFUSAL_WAIT};
use crate::acp::types::{AcpEvent, ConnectionStatus};
use crate::acp::types::PromptInputBlock;
use crate::models::AgentType;

const CLIENT_MESSAGE_ID: &str = "cognition.ai/clientMessageId";

pub(super) fn adapter(
    capabilities: Option<&Meta>,
    info: Option<&agent_client_protocol::schema::v1::Implementation>,
) -> Option<MidTurnAdapter> {
    if capabilities
        .and_then(|m| m.get("cognition.ai/midTurnPrompts"))
        .and_then(|v| v.as_bool())
        == Some(true)
    {
        Some(MidTurnAdapter::Devin)
    } else if info.is_some_and(|i| {
        i.name == "Antigravity ACP Server" && version_at_least(&i.version, "1.5.0")
    }) {
        // Google added concurrent prompts in `agy acp` 1.5.0. The separately
        // distributed `antigravity-acp` 1.5.0 opens a competing receive_steps stream.
        Some(MidTurnAdapter::AntigravityCli)
    } else {
        None
    }
}

type Response = Result<PromptResponse, agent_client_protocol::Error>;

/// The CLI can explicitly refuse admission while its previous cancellation is
/// unwinding, even after a bounded wait for that turn's outstanding replies.
/// Only this refusal makes sending the same next prompt again unambiguous.
/// `sent` is when the copy still unanswered went out (see [`admitted`]).
pub(super) async fn prompt_after_antigravity_cancel(
    cx: ConnectionTo<Agent>,
    request: PromptRequest,
    stop: tokio_util::sync::CancellationToken,
    sent: watch::Sender<Option<Instant>>,
) -> Response {
    let mut delay = std::time::Duration::from_millis(100);
    loop {
        if stop.is_cancelled() {
            return Ok(PromptResponse::new(StopReason::Cancelled));
        }
        sent.send_replace(Some(Instant::now()));
        let result = cx
            .send_request_to(Agent, request.clone())
            .block_task()
            .await;
        if !result.as_ref().is_err_and(|error| {
            agent_error_text(error)
                .contains("the running prompt is being cancelled; wait for it to finish")
        }) {
            return result;
        }
        sent.send_replace(None);
        tokio::select! {
            _ = stop.cancelled() => return Ok(PromptResponse::new(StopReason::Cancelled)),
            _ = tokio::time::sleep(delay) => {}
        }
        delay = (delay * 2).min(std::time::Duration::from_secs(1));
    }
}

/// Whether the prompt [`prompt_after_antigravity_cancel`] sends was taken: a
/// refusal comes at once, so a copy out this long without one is running.
pub(super) fn admitted(sent: &watch::Receiver<Option<Instant>>) -> bool {
    sent.borrow().is_some_and(|at| at.elapsed() >= STEER_REFUSAL_WAIT)
}

enum Receipt {
    ClientEcho(String),
    Submitted {
        note_id: Option<String>,
        steer_id: String,
    },
}

pub(super) struct Completion {
    ordinal: usize,
    receipt: Receipt,
    response: Response,
}
type SteerReply = oneshot::Sender<Result<SteerOutcome, AcpError>>;

pub(super) struct Submission {
    pub blocks: Vec<PromptInputBlock>,
    /// The steer admission's extension frames (plan §7.3): sent after
    /// `blocks` on the wire only, never recorded as what the user wrote
    /// (see [`crate::acp::prompt_admission::steer_wire_blocks`]).
    pub extension_frames: Vec<PromptInputBlock>,
    pub reply: SteerReply,
    pub recorded: oneshot::Receiver<String>,
}

#[derive(Default)]
pub(super) struct MidTurnPrompts {
    responses: FuturesUnordered<BoxFuture<'static, Completion>>,
    // Keep an acknowledged id until its response so multipart echoes record
    // the original blocks exactly once.
    submissions: HashMap<String, Option<Submission>>,
    issued: usize,
    last_response: Option<(usize, Response)>,
}

impl MidTurnPrompts {
    pub(super) async fn send(
        &mut self,
        adapter: MidTurnAdapter,
        cx: &ConnectionTo<Agent>,
        sid: &SessionId,
        submission: Submission,
        agent_type: AgentType,
    ) {
        let wire = crate::acp::prompt_admission::steer_wire_blocks(
            &submission.blocks,
            submission.extension_frames.clone(),
        );
        let request = PromptRequest::new(sid.clone(), map_prompt_blocks(wire.into_owned()));
        let (response, receipt) = match adapter {
            MidTurnAdapter::Devin => {
                let id = uuid::Uuid::new_v4().to_string();
                let request = request.meta(Meta::from_iter([(
                    CLIENT_MESSAGE_ID.into(),
                    id.clone().into(),
                )]));
                self.submissions.insert(id.clone(), Some(submission));
                (cx.send_request_to(Agent, request), Receipt::ClientEcho(id))
            }
            MidTurnAdapter::AntigravityCli => {
                let response = cx.send_request_to(Agent, request);
                let steer_id = uuid::Uuid::new_v4().to_string();
                // The UI can accept another message while this RPC is open.
                // Custom registrations have no agent-owned store, so record the
                // steer provisionally ahead of any reply frames it triggers and
                // retract it with `record_steer_rejected` if the RPC fails.
                let note_id = submission
                    .publish(
                        SteerOutcome::Submitted,
                        agent_type,
                        sid,
                        Some(&steer_id),
                    )
                    .await;
                (response, Receipt::Submitted { note_id, steer_id })
            }
        };
        self.issued += 1;
        let ordinal = self.issued;
        self.responses.push(
            async move {
                Completion {
                    ordinal,
                    receipt,
                    response: response.block_task().await,
                }
            }
            .boxed(),
        );
    }

    pub(super) fn is_empty(&self) -> bool {
        self.responses.is_empty()
    }

    pub(super) async fn next(&mut self) -> Option<Completion> {
        self.responses.next().await
    }

    pub(super) fn echoed_id<'a>(&self, dispatch: &'a Dispatch, sid: &SessionId) -> Option<&'a str> {
        if self.submissions.is_empty() {
            return None;
        }
        let Dispatch::Notification(msg) = dispatch else {
            return None;
        };
        if msg.method() != "session/update" || msg.params()["sessionId"].as_str() != Some(&sid.0) {
            return None;
        }
        let update = &msg.params()["update"];
        if update["sessionUpdate"] != "user_message_chunk" {
            return None;
        }
        let id = update["_meta"][CLIENT_MESSAGE_ID].as_str()?;
        self.submissions.contains_key(id).then_some(id)
    }

    pub(super) async fn acknowledge(
        &mut self,
        id: &str,
        agent_type: AgentType,
        sid: &SessionId,
    ) {
        if let Some(submission) = self.submissions.get_mut(id).and_then(Option::take) {
            submission
                .publish(SteerOutcome::Injected, agent_type, sid, None)
                .await;
        }
    }

    pub(super) async fn settle(
        &mut self,
        Completion {
            ordinal,
            receipt,
            response,
        }: Completion,
        agent_type: AgentType,
        sid: &SessionId,
    ) -> Option<AcpEvent> {
        let mut event = None;
        match receipt {
            Receipt::Submitted { note_id, steer_id } => {
                if response.is_err() {
                    record_steer_rejected(agent_type, &sid.0, &steer_id);
                }
                event = note_id.and_then(|id| submitted_settlement(id, &response));
                if response.is_err() {
                    return event;
                }
            }
            Receipt::ClientEcho(id) => {
                if let Some(submission) = self.submissions.remove(&id).flatten() {
                    // A peer may omit the echo. Only a successful response can confirm it then.
                    let rejection = match &response {
                        Err(error) => Some(agent_error_text(error)),
                        Ok(r) if r.stop_reason == StopReason::Cancelled => {
                            Some("Devin stopped before acknowledging the message".into())
                        }
                        Ok(_) => None,
                    };
                    if let Some(message) = rejection {
                        let _ = submission.reply.send(Err(AcpError::protocol(message)));
                        return None;
                    }
                    submission
                        .publish(SteerOutcome::Injected, agent_type, sid, None)
                        .await;
                }
            }
        }
        // The latest accepted prompt owns the final stop reason and usage,
        // even when an earlier RPC answers last.
        if self
            .last_response
            .as_ref()
            .is_none_or(|(last, _)| ordinal > *last)
        {
            self.last_response = Some((ordinal, response));
        }
        event
    }

    /// Whether a prompt sent during the turn answered since the turn's last
    /// result was taken ([`Self::turn_result`] will hand back its answer).
    pub(super) fn answered(&self) -> bool {
        self.last_response.is_some()
    }

    pub(super) fn turn_result(&mut self, original: Response) -> Response {
        match (original, self.last_response.take()) {
            // A dead connection stays fatal whatever the later prompts answered.
            (Err(error), _) if prompt_rejection_is_terminal(&error) => Err(error),
            // A turn-scoped rejection of the original prompt does not void a
            // later prompt that the agent accepted and answered.
            (_, Some((_, latest))) => latest,
            (original, None) => original,
        }
    }

    /// Runs detached after Stop, once the turn has already ended for the UI.
    pub(super) async fn drain_cancelled(
        mut self,
        state: Arc<RwLock<SessionState>>,
        emitter: EventEmitter,
        agent_type: AgentType,
        sid: SessionId,
    ) {
        for submission in self.submissions.drain().filter_map(|(_, s)| s) {
            let _ = submission.reply.send(Err(AcpError::protocol(
                "Turn cancelled before Devin acknowledged the message",
            )));
        }
        // session/cancel is already on the wire. Dropping outstanding requests
        // would issue additional request cancellations. Keep settling the
        // submitted notes: the composer already cleared their drafts, so a
        // rejection must still reach the notes list.
        while let Some(Completion {
            receipt, response, ..
        }) = self.responses.next().await
        {
            if let Receipt::Submitted { note_id, steer_id } = receipt {
                if response.is_err() {
                    record_steer_rejected(agent_type, &sid.0, &steer_id);
                }
                if let Some(id) = note_id {
                    let still_sent = |s: &SessionState| {
                        // A delivery is no note, and its sender waits to hear
                        // of a refusal whatever turn it is.
                        s.steer_refusals.contains_key(&id)
                            || (s.status != ConnectionStatus::Prompting
                                && s.feedback
                                    .iter()
                                    .any(|f| f.id == id && f.status == FeedbackStatus::Sent))
                    };
                    if let Some(event) = submitted_settlement(id.clone(), &response) {
                        // Only until the next turn opens (`StatusChanged(Prompting)`,
                        // sequenced under the same lock): from there its events own
                        // the stream and its `UserMessage` clears the notes. A prompt
                        // still held for this drain has not opened its turn yet.
                        emit_with_state_gated(&state, &emitter, event, still_sent).await;
                    }
                }
            }
        }
    }
}

/// Settle a note whose prompt had no early receipt. A cancelled reply is left
/// `Sent`: the agent may or may not have read it, so neither a receipt nor a
/// retry offer would be honest.
fn submitted_settlement(id: String, response: &Response) -> Option<AcpEvent> {
    match response {
        Ok(r) if r.stop_reason != StopReason::Cancelled => Some(AcpEvent::FeedbackConsumed {
            ids: vec![id],
            delivered_at: chrono::Utc::now(),
        }),
        Ok(_) => None,
        Err(error) => Some(AcpEvent::FeedbackFailed {
            id,
            message: AcpError::protocol(agent_error_text(error)).to_string(),
        }),
    }
}

impl Submission {
    async fn publish(
        self,
        outcome: SteerOutcome,
        agent_type: AgentType,
        sid: &SessionId,
        provisional_steer_id: Option<&str>,
    ) -> Option<String> {
        let mapped = map_prompt_blocks(self.blocks);
        if let Some(steer_id) = provisional_steer_id {
            record_provisional_steer(agent_type, &sid.0, steer_id, &mapped).await;
        } else {
            record_steer(agent_type, &sid.0, &mapped).await;
        }
        let _ = self.reply.send(Ok(outcome));
        // Publish the user turn before processing the reply that follows its echo.
        self.recorded.await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol::schema::v1::Implementation;

    #[test]
    fn only_the_antigravity_cli_with_mid_turn_prompt_support_uses_it() {
        for (name, version, expected) in [
            ("Antigravity ACP Server", "1.5.0", true),
            ("Antigravity ACP Server", "1.5.13", true),
            ("Antigravity ACP Server", "1.5.0-preview.1", false),
            ("antigravity-acp", "1.5.0", false),
            ("antigravity-acp", "1.5.2", false),
            ("other", "1.5.13", false),
        ] {
            assert_eq!(
                adapter(None, Some(&Implementation::new(name, version))),
                expected.then_some(MidTurnAdapter::AntigravityCli)
            );
        }
    }

    #[test]
    fn a_later_accepted_prompt_outlives_a_turn_scoped_rejection_of_the_original() {
        let accepted = || Some((1, Ok(PromptResponse::new(StopReason::EndTurn))));
        let mut prompts = MidTurnPrompts {
            last_response: accepted(),
            ..Default::default()
        };
        let rejected = agent_client_protocol::Error::invalid_params().data("busy");
        assert_eq!(
            prompts.turn_result(Err(rejected)).unwrap().stop_reason,
            StopReason::EndTurn
        );
        prompts.last_response = accepted();
        let gone = agent_client_protocol::Error::resource_not_found(None);
        assert!(prompts.turn_result(Err(gone)).is_err(), "a lost session stays fatal");
        assert!(
            prompts.turn_result(Ok(PromptResponse::new(StopReason::Cancelled)))
                .is_ok_and(|r| r.stop_reason == StopReason::Cancelled),
            "without concurrent prompts the original answer stands"
        );
    }

    /// A refusal that comes after Stop, with the next turn open already, gets
    /// to who waits for it.
    #[tokio::test]
    async fn the_sender_of_a_delivery_hears_of_a_refusal_after_stop() {
        let agent = AgentType::Antigravity;
        let mut state = SessionState::new("c1".into(), agent, None, "w".into(), None);
        state.status = ConnectionStatus::Prompting;
        let (refuse, refused) = oneshot::channel();
        state.steer_refusals.insert("cd-1".into(), refuse);
        let prompts = MidTurnPrompts::default();
        let completion = Completion {
            ordinal: 1,
            receipt: Receipt::Submitted {
                note_id: Some("cd-1".into()),
                steer_id: "s1".into(),
            },
            response: Err(agent_client_protocol::Error::invalid_params().data("busy")),
        };
        prompts.responses.push(async { completion }.boxed());
        let state = Arc::new(RwLock::new(state));
        prompts
            .drain_cancelled(state, EventEmitter::Noop, agent, SessionId::new("s"))
            .await;
        refused.await.expect("told");
    }

    #[test]
    fn devin_steering_requires_the_advertised_mid_turn_prompt_capability() {
        let key = "cognition.ai/midTurnPrompts";
        assert_eq!(adapter(None, None), None);
        for (value, enabled) in [
            (serde_json::json!(false), false),
            (serde_json::json!("true"), false),
            (serde_json::json!(true), true),
        ] {
            assert_eq!(
                adapter(Some(&Meta::from_iter([(key.into(), value)])), None).is_some(),
                enabled
            );
        }
    }
}
