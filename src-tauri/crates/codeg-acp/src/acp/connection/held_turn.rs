//! A turn whose end is held back: its prompt failed on something another
//! connection may get past (`driver::shell`, "A turn whose end is held back"), so
//! only the transcript says so until the turn goes on, or ends there after
//! all.

use codeg_protocol::agent::{Failure, FailureClass, StopReason as TurnStop, TurnOrigin};

use super::*;
use crate::driver::shell::HeldEnd;
use crate::driver::turn::TerminalRecord;

/// What it takes to hold the end of a connection's turn, and to tell it.
pub(super) struct HeldTurn<'a> {
    pub(super) shell: &'a ConnectionShell,
    pub(super) state: &'a Arc<RwLock<SessionState>>,
    pub(super) emitter: &'a EventEmitter,
    pub(super) agent_type: AgentType,
    pub(super) delegation: Option<&'a DelegationInjection>,
}

/// How an attempt failed.
pub(super) struct Failed<'a> {
    pub(super) failure: Failure,
    /// The usage limits and the readiness know of it ([`note_rejection`]).
    pub(super) noted: bool,
    pub(super) stop_reason: &'a str,
    pub(super) session_id: &'a str,
    pub(super) started_at_ms: u64,
    /// What tells of the failure, ahead of the turn's end.
    pub(super) events: Vec<AcpEvent>,
}

impl<'a> Failed<'a> {
    /// A rejected prompt's, noted as `failure`. The record that came along
    /// says what the rejection's own code doesn't.
    pub(super) fn of_rejection(
        failure: Failure,
        record: Option<&SessionFailureRecord>,
        launch: Option<&LaunchIdentity>,
        stop_reason: &'a str,
        session_id: &'a str,
        started_at_ms: u64,
        events: Vec<AcpEvent>,
    ) -> Self {
        let recorded = record.filter(|_| failure.class == FailureClass::Other);
        Self {
            noted: recorded.is_none(),
            failure: match recorded {
                Some(record) => classify_record(record, launch),
                None => failure,
            },
            stop_reason,
            session_id,
            started_at_ms,
            events,
        }
    }
}

impl HeldTurn<'_> {
    /// Whether the running turn would be held, ending on `failure`.
    pub(super) fn would_hold(&self, failure: &Failure) -> bool {
        self.shell.serves_swaps() && self.shell.turns().would_defer(failure)
    }

    /// Hold the running turn's end back when `failed` is something to get past:
    /// the turn stays open, for everybody. Handed back, it ends as it always
    /// did, and the caller tells it.
    pub(super) async fn hold(
        &self,
        perms: &PendingPermissions,
        failed: Failed<'_>,
    ) -> Result<(), Vec<AcpEvent>> {
        let Failed {
            failure,
            noted,
            stop_reason,
            session_id,
            started_at_ms,
            events,
        } = failed;
        if !self.would_hold(&failure) {
            return Err(events);
        }
        let mirror = self.state.read().await.mirror.clone();
        let (Some(mirror), Some(turn)) = (mirror, self.shell.turns().current()) else {
            return Err(events);
        };
        if !noted {
            note_rejection(self.agent_type, self.state, self.emitter, &failure).await;
        }
        drain_permissions(perms, self.state, self.emitter).await;
        self.forget_calls().await;
        let failure = mirror.tell_failure(&events, failure);
        let refused = !mirror.worked();
        let end = HeldEnd {
            turn,
            message: failure.message.clone(),
            events,
            stop_reason: stop_reason.to_owned(),
            session_id: session_id.to_owned(),
            started_at_ms,
        };
        self.shell.hold_end(end, failure, refused);
        Ok(())
    }

    /// Nothing of the attempt that ended may answer for the next one: its
    /// questions are declined, its delegations' setup forgotten.
    async fn forget_calls(&self) {
        if let Some(inj) = self.delegation {
            let conn_id = self.shell.connection_id();
            inj.questions.cancel_questions_by_parent(conn_id).await;
            inj.broker.detach_parent_turn(conn_id).await;
        }
    }

    /// The user's stop of the turn that waits: it ends `cancelled`, which
    /// [`Self::settled`] is asked to tell. Nothing happens to a turn it isn't
    /// aimed at.
    pub(super) async fn stop(&self, command: ConnectionCommand) {
        if let ConnectionCommand::CancelTurn {
            expect_turns_completed,
        } = &command
        {
            let mut state = self.state.write().await;
            if state.turns_completed != *expect_turns_completed {
                return;
            }
            state.cancel_applied_for_turn = Some(*expect_turns_completed);
        }
        self.shell.turns().request_cancel(None);
        if let (ConnectionCommand::StopWork, Some(inj)) = (command, self.delegation) {
            inj.broker.cancel_children_of_parent(self.shell.connection_id()).await;
        }
    }

    /// The turn that was held back is over: tell the rest of Codeg, as the end
    /// of any turn. `held` is the attempt whose failure it ended on.
    pub(super) async fn settled(&self, record: TerminalRecord, held: Option<HeldEnd>) {
        let by_agent = record.origin == TurnOrigin::Agent;
        let (told, session_id) = {
            let state = self.state.read().await;
            let open = if by_agent {
                state.agent_initiated_turn
            } else {
                state.turn_in_flight
            };
            (!open, state.external_id.clone().unwrap_or_default())
        };
        if !told {
            let cancelled = record.outcome.stop_reason == TurnStop::Cancelled;
            let (session_id, stop_reason) = match held.filter(|_| !cancelled) {
                Some(held) => {
                    self.tell_failure(&held).await;
                    (held.session_id, held.stop_reason)
                }
                None if cancelled => (session_id, "cancelled".to_owned()),
                None => {
                    if let Some(failure) = &record.outcome.failure {
                        let error = AcpEvent::Error {
                            message: failure.message.clone(),
                            agent_type: self.agent_type.to_string(),
                            code: None,
                            details: None,
                            terminal: false,
                        };
                        emit_with_state(self.state, self.emitter, error).await;
                    }
                    (session_id, "rejected".to_owned())
                }
            };
            let origin = if by_agent {
                TurnCompletionOrigin::AgentInitiated
            } else {
                TurnCompletionOrigin::default()
            };
            let end = AcpEvent::TurnComplete {
                origin,
                agents_at_work: false,
                failure: None,
                session_id,
                stop_reason,
                agent_type: self.agent_type.to_string(),
            };
            emit_with_state(self.state, self.emitter, end).await;
            self.forget_calls().await;
            let status = ConnectionStatus::Connected;
            emit_with_state(self.state, self.emitter, AcpEvent::StatusChanged { status }).await;
        }
        self.shell.turn_told();
    }

    async fn tell_failure(&self, held: &HeldEnd) {
        for event in &held.events {
            emit_with_state(self.state, self.emitter, event.clone()).await;
        }
        let model = current_session_model_id(self.state).await;
        record_turn_end(
            self.agent_type,
            &held.session_id,
            &held.stop_reason,
            held.started_at_ms,
            model,
            None,
            None,
        )
        .await;
    }
}
