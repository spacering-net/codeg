//! The message that takes a conversation to another agent.
//!
//! A pick of another agent is only noted: the agent the conversation is with
//! goes on until the user's next message, which every way of sending one asks
//! about first ([`leads_there`]). [`send`] then has it go there, on a task of
//! its own: what could stand in the way is looked at while nothing has changed
//! yet, the extensions' word on the message for that agent among it, and only
//! then does the switch ([`super::switch`]) end the one agent, open the other
//! and send the message. Whoever sent it hears what became of it, as of any
//! other.
//!
//! Nothing else uses the pick: not opening the conversation, not a rule, not a
//! turn that goes on after a stop.

use std::sync::Arc;

use codeg_extension::hooks::Origin;
use codeg_protocol::agent::{AgentInstanceId, MoveError, PickReason};
use tokio::sync::oneshot;

use super::announce_conversation_source;
use super::before::{not_switched, SourceError};
use super::picker::Standing;
use super::stops::{self, GivesWay};
use super::switch::{self, SwitchError, SwitchRequest};
use crate::acp::account_moves::{source_of, tell_stays, wait_until_open, AccountMoves, Handed};
use crate::acp::connection::session_host::SessionHost;
use crate::acp::error::AcpError;
use crate::acp::manager::{is_reserved_turn_id, ConnectionManager, LiveConnection};
use crate::acp::prompt_admission::{
    self, AdmissionDecision, HandleReservation, PromptAdmission, PromptSource,
};
use crate::acp::prompt_receipt::PromptReceipt;
use crate::acp::types::{PromptInputBlock, PromptSendOutcome};
use crate::commands::conversation_ops::emit_conversation_upsert;
use crate::db::entities::conversation::{self, ConversationStatus};
use crate::db::error::DbError;
use crate::db::service::conversation_source_service::{self, NextSource};
use crate::db::service::conversation_service;
use crate::models::agent::AgentType;
use crate::moves;

/// A message on its way into a conversation, with all it is sent with.
#[derive(Clone)]
pub(crate) struct Draft {
    /// As its sender wrote it.
    pub blocks: Vec<PromptInputBlock>,
    pub source: PromptSource,
    /// The id its sender gave it.
    pub message_id: Option<String>,
    pub internal_suffix: Vec<PromptInputBlock>,
    pub reply_token: Option<String>,
    pub receipt: Option<PromptReceipt>,
    pub continues_cut_off: bool,
    /// What the extensions made of it, for the agent it goes to.
    pub admission: Option<PromptAdmission>,
}

impl Draft {
    pub(crate) fn new(blocks: Vec<PromptInputBlock>, source: PromptSource) -> Self {
        Self {
            blocks,
            source,
            message_id: None,
            internal_suffix: Vec::new(),
            reply_token: None,
            receipt: None,
            continues_cut_off: false,
            admission: None,
        }
    }

    /// What its agent is told; and what its sender wrote, where the extensions had
    /// a say in that.
    pub(crate) fn told(&self) -> (Vec<PromptInputBlock>, Option<Vec<PromptInputBlock>>) {
        match &self.admission {
            Some(admitted) => (admitted.visible.clone(), Some(self.blocks.clone())),
            None => (self.blocks.clone(), None),
        }
    }
}

/// Whether what is picked for the next message is for one from `source`: only a
/// person's is that, and no turn that goes on after a stop.
fn takes_the_pick(source: &PromptSource) -> bool {
    let origin = source.origin();
    matches!(origin, Some(Origin::User | Origin::ChatChannel | Origin::Cli)) && !source.goes_on()
}

/// The conversation that a message from `source` on `connection_id` takes to
/// another agent, or that waits at one for it; `None`: it goes out where it is.
/// `conversation_id`: the one the sender names. Refused where the conversation
/// left the connection, is leaving it, or waits for the user's word on the
/// message before.
#[codeg_macros::boxed_async]
pub(crate) async fn leads_there(
    manager: &ConnectionManager,
    connection_id: &str,
    conversation_id: Option<i32>,
    source: &PromptSource,
) -> Result<Option<i32>, AcpError> {
    let Some(asked) = asked_of(manager, connection_id, conversation_id).await? else {
        return Ok(None);
    };
    let Asked { moves, id, .. } = asked;
    if asked.elsewhere {
        return Ok(Some(id));
    }
    if !takes_the_pick(source) {
        return Ok(None);
    }
    let Some(next) = moves.next(id).await else {
        return Ok(None);
    };
    let home = moves.row(id).await.and_then(|row| source_of(&row));
    let leaves = home.is_ok_and(|home| home.kind() != next.instance.kind());
    Ok(leaves.then_some(id))
}

/// Whether a message may be edited on `connection_id`: that needs the session
/// it was sent in, which the conversation is leaving once another agent has it.
/// A pick that still waits is the next message's.
#[codeg_macros::boxed_async]
pub(crate) async fn before_rewind(
    manager: &ConnectionManager,
    connection_id: &str,
    conversation_id: Option<i32>,
) -> Result<(), AcpError> {
    match asked_of(manager, connection_id, conversation_id).await? {
        Some(asked) if asked.elsewhere => Err(AcpError::RewindRefused(
            crate::acp::rewind::REASON_UNAVAILABLE.to_string(),
        )),
        _ => Ok(()),
    }
}

/// The conversation a message is for.
struct Asked {
    moves: Arc<AccountMoves>,
    id: i32,
    /// It waits at another agent than the one it is with.
    elsewhere: bool,
}

/// The conversation of a message on `connection_id`, where nothing keeps it
/// from being sent. Every message asks, so this is one small read unless a move
/// is under way.
async fn asked_of(
    manager: &ConnectionManager,
    connection_id: &str,
    conversation_id: Option<i32>,
) -> Result<Option<Asked>, AcpError> {
    if let Some(conversation_id) = manager.replaced(connection_id) {
        return Err(AcpError::ConnectionReplaced { conversation_id });
    }
    let Some(moves) = manager.moves() else {
        return Ok(None);
    };
    let live = manager.live_connection(connection_id).await;
    let hosted = live.and_then(|live| live.conversation_id);
    let Some(id) = hosted.or(conversation_id) else {
        return Ok(None);
    };
    if moves.is_changing(id) {
        // Its message is the one that is sent first.
        return Err(AcpError::TurnInProgress);
    }
    let conn = &moves.db.conn;
    let unknown = |error: DbError| AcpError::protocol(error.to_string());
    let pending = conversation_source_service::pending_move(conn, id).await;
    let mut elsewhere = false;
    if let Some(pending) = pending.map_err(unknown)? {
        let unsettled = conversation_source_service::unsettled_by(conn, &pending).await;
        if let Some(to) = unsettled.map_err(unknown)? {
            return Err(SourceError::Unsettled { to }.into());
        }
        let from = pending.from_instance.parse::<AgentInstanceId>().ok();
        elsewhere = moves::waits_on(&pending)
            .zip(from)
            .is_some_and(|(to, from)| to.kind() != from.kind());
    }
    Ok(Some(Asked {
        moves,
        id,
        elsewhere,
    }))
}

/// Send `draft` into the conversation, taking it to the agent that is picked for
/// it, or `to` another one, in answer to the conversation's stop; with it goes what
/// was picked for the next message when that was given. `reservation`: the draft
/// came by its handle, which stays good unless it is sent or refused. Needs no
/// connection: a conversation whose agent can't be started any more goes on with
/// another one all the same.
#[codeg_macros::boxed_async]
pub(crate) async fn send(
    manager: &ConnectionManager,
    conversation_id: i32,
    mut draft: Draft,
    to: Option<(NextSource, Option<NextSource>)>,
    reservation: Option<HandleReservation>,
) -> Result<PromptSendOutcome, AcpError> {
    if draft.blocks.is_empty() {
        return Err(AcpError::protocol(
            "prompt must contain at least one content block".to_string(),
        ));
    }
    let moves = manager
        .moves()
        .ok_or_else(|| AcpError::protocol("Codeg is still starting up".to_string()))?;
    // The move and the message go by one id.
    let given = draft.message_id.take();
    let id = given.filter(|id| !id.trim().is_empty() && !is_reserved_turn_id(id));
    draft.message_id = Some(id.unwrap_or_else(|| format!("user-{}", uuid::Uuid::new_v4())));
    let (works, at_work) = oneshot::channel();
    let sending = Sending {
        moves,
        id: conversation_id,
        draft,
        to,
        reservation,
        admitted: None,
        works: Some(works),
        stop: None,
    };
    // On a task of its own: a client that goes away in the middle of the change
    // leaves none half done.
    let mut sending = tokio::spawn(sending.run());
    let sent = tokio::select! {
        biased;
        sent = &mut sending => sent,
        // It went, and the change waits for the agent's answer.
        Ok(()) = at_work => return Ok(PromptSendOutcome::admitted(Some(conversation_id))),
    };
    sent.map_err(|error| AcpError::protocol(format!("sending the message stopped: {error}")))?
}

/// Where a message takes its conversation: to another agent, or on with the one it
/// waits at, or from there back to the one it is with by its row.
#[derive(Clone, PartialEq)]
struct Goes {
    next: NextSource,
    /// [`SwitchRequest::goes_by`].
    by: Option<Option<NextSource>>,
}

struct Sending {
    moves: Arc<AccountMoves>,
    id: i32,
    draft: Draft,
    /// As in [`send`].
    to: Option<(NextSource, Option<NextSource>)>,
    reservation: Option<HandleReservation>,
    /// What the extensions said for this agent.
    admitted: Option<(AgentType, PromptAdmission)>,
    /// [`Handed::works`].
    works: Option<oneshot::Sender<()>>,
    /// The conversation's stop, which is over once the message went.
    stop: Option<GivesWay>,
}

impl Sending {
    async fn run(mut self) -> Result<PromptSendOutcome, AcpError> {
        let outcome = self.go().await;
        // A failure puts the handle back: the queued message can still be sent.
        if let (Ok(_), Some(reservation)) = (&outcome, self.reservation.as_mut()) {
            reservation.consume();
        }
        if matches!(outcome, Ok(PromptSendOutcome::Admitted { .. })) {
            if let Some(stop) = self.stop.take() {
                stop.went();
            }
        }
        outcome
    }

    async fn go(&mut self) -> Result<PromptSendOutcome, AcpError> {
        loop {
            let (row, goes) = self.goes().await?;
            let Some(goes) = goes else {
                return self.stay(&row).await;
            };
            if let Some(outcome) = self.gate(&row, &goes.next).await? {
                return Ok(outcome);
            }
            let lock = moves::decision_lock(self.id);
            let _deciding = lock.lock().await;
            // Another one was picked while this was looked at.
            let (row, now) = self.goes().await?;
            if now.as_ref() != Some(&goes) {
                continue;
            }
            if is_with(&row, goes.next.instance.kind()) {
                self.go_home(&row, goes).await?;
            } else if let Some(outcome) = self.take_there(&row, goes).await? {
                return Ok(outcome);
            }
        }
    }

    /// The conversation's row, and where its next message takes it; `None`: it
    /// stays with its agent.
    async fn goes(&self) -> Result<(conversation::Model, Option<Goes>), AcpError> {
        let unknown = |error: MoveError| AcpError::protocol(error.to_string());
        let row = self.moves.row(self.id).await.map_err(unknown)?;
        let home = source_of(&row).map_err(unknown)?;
        let on = self.moves.in_use(&row).await.map_err(unknown)?;
        let leaves = on.kind() != home.kind();
        let picked = self.moves.next(self.id).await;
        let (next, by) = match &self.to {
            Some((to, picked)) => (Some(to.clone()), Some(picked.clone())),
            None if takes_the_pick(&self.draft.source) => (picked.clone(), Some(picked)),
            // It goes on where the conversation waits, whatever is picked since.
            None => {
                let there = picked.filter(|next| next.instance == on);
                (Some(there.unwrap_or_else(|| NextSource::new(on, None))), None)
            }
        };
        let next = match next {
            Some(next) => (leaves || next.instance.kind() != home.kind()).then_some(next),
            None => leaves.then(|| NextSource::new(home, None)),
        };
        Ok((row, next.map(|next| Goes { next, by })))
    }

    async fn hosting(&self) -> Option<(LiveConnection, Arc<SessionHost>)> {
        self.moves.hosting(self.id).await
    }

    async fn is_busy(&self) -> bool {
        match self.hosting().await {
            Some((live, host)) => host.turn_in_flight(&*live.state.read().await),
            None => false,
        }
    }

    /// It goes out where the conversation is.
    async fn stay(&mut self, row: &conversation::Model) -> Result<PromptSendOutcome, AcpError> {
        let Some((live, host)) = self.hosting().await else {
            return Err(AcpError::ConnectionNotFound(format!(
                "of conversation {}",
                self.id
            )));
        };
        // One that was only just opened for it.
        wait_until_open(&host).await;
        // The send below sees to it.
        self.stop = None;
        let draft = Draft {
            admission: self.admitted_for(host.launch().instance.kind()),
            ..self.draft.clone()
        };
        let manager = &self.moves.manager;
        manager
            .send_draft(&live.id, row.folder_id, self.id, draft, false)
            .await
    }

    /// What the extensions made of the draft for `agent`, where they were asked.
    fn admitted_for(&self, agent: AgentType) -> Option<PromptAdmission> {
        let (of, admission) = self.admitted.as_ref()?;
        (*of == agent).then(|| admission.clone())
    }

    /// What could stand in the way, while nothing has changed yet. `Some`: the
    /// message doesn't go out, and this is what its sender is told.
    async fn gate(
        &mut self,
        row: &conversation::Model,
        next: &NextSource,
    ) -> Result<Option<PromptSendOutcome>, AcpError> {
        let to = &next.instance;
        let refused = |error: SwitchError| refused(to, error);
        // Its own agent it always may go back to.
        if !is_with(row, to.kind()) {
            let conn = &self.moves.db.conn;
            let stays = conversation_source_service::cannot_switch(conn, row).await;
            if stays.map_err(|error| AcpError::protocol(error.to_string()))?.is_some() {
                let message = "the conversation keeps its agent".to_owned();
                return Err(refused(SwitchError::failed(message)));
            }
        }
        self.moves
            .can_take(to, Some(row.folder_id))
            .await
            .map_err(refused)?;
        if self.moves.accounts.readiness(to) == Standing::Blocked {
            let message = format!("{} can't be started", to.kind());
            return Err(refused(SwitchError::failed(message)));
        }
        let hosting = self.hosting().await;
        if let Some((live, host)) = &hosting {
            // A turn that is held for the user's word is over with this message.
            let held = host
                .shell()
                .turn_status()
                .open
                .is_some_and(|open| open.deferred.is_some());
            let running = !held && host.turn_in_flight(&*live.state.read().await);
            let waits_there = host.launch().instance == *to;
            if !running && !waits_there {
                let tasks = self.moves.at_work(self.id).await;
                if !next.may_end(&tasks) {
                    return Err(refused(SwitchError::Busy { tasks }));
                }
            }
        }
        if let Some(outcome) = self.admit(row, to.kind()).await {
            return Ok(Some(outcome));
        }
        let Some((live, host)) = hosting else {
            return Ok(None);
        };
        if self.draft.source.goes_on() {
            // The answer to a stop, which is still to say what came of it.
            let turns = host.shell().turns();
            let held = turns.status().open.filter(|open| open.deferred.is_some());
            if let Some(open) = held {
                turns.release_deferred(&open.turn);
            }
        } else if self.stop.is_none() {
            self.stop = stops::give_way(self.id).await;
        }
        host.end_told().await;
        if self.is_busy().await {
            return self.wait_for_turn(&live.id).map(Some);
        }
        Ok(None)
    }

    /// Ask the extensions about the draft as it was written, for `agent`.
    async fn admit(
        &mut self,
        row: &conversation::Model,
        agent: AgentType,
    ) -> Option<PromptSendOutcome> {
        let asked = prompt_admission::admits_prompts() && self.draft.source.is_admitted();
        if !asked || self.admitted_for(agent).is_some() {
            return None;
        }
        let (source, blocks) = (&self.draft.source, &self.draft.blocks);
        let decision =
            prompt_admission::admit_for_agent(agent, self.id, row.folder_id, source, blocks).await;
        match decision {
            AdmissionDecision::Admit(admitted) => {
                self.admitted = Some((agent, admitted));
                None
            }
            AdmissionDecision::Deny(mut denial) => {
                // Its sender's queue only had what the extensions made of it.
                if self.reservation.is_some() {
                    let original = prompt_admission::denied_original(blocks).await;
                    denial.original = Some(original);
                }
                Some(PromptSendOutcome::Denied(denial))
            }
        }
    }

    /// A turn runs: the message is to be sent again once that is over, and the
    /// extensions' word on it is kept for then.
    fn wait_for_turn(&mut self, connection_id: &str) -> Result<PromptSendOutcome, AcpError> {
        let admission = self.admitted.take().map(|(_, admission)| admission);
        prompt_admission::reroute_prompt(admission, connection_id, Some(self.id))
            .map(PromptSendOutcome::Rerouted)
            .ok_or(AcpError::TurnInProgress)
    }

    /// The conversation goes on with the agent it is with, and not with the one it
    /// waited at. To another source of that agent the message takes it from there,
    /// as it always does.
    async fn go_home(&self, row: &conversation::Model, goes: Goes) -> Result<(), AcpError> {
        let Goes { next, by } = goes;
        let home = source_of(row).map_err(|error| AcpError::protocol(error.to_string()))?;
        let tasks = self.moves.at_work(self.id).await;
        let request = SwitchRequest {
            model: next.model.clone().filter(|_| next.instance == home),
            stop_background: !tasks.is_empty() && next.may_end(&tasks),
            start: next.start.clone(),
            goes_by: by.clone(),
            ..SwitchRequest::new(self.id, home.clone(), PickReason::ByHand)
        };
        match switch::switch(&self.moves.manager, request).await {
            Ok(_) => Ok(()),
            Err(SwitchError::TurnRunning) => Err(AcpError::TurnInProgress),
            Err(SwitchError::Stale) if self.is_picked_anew(&by).await => Ok(()),
            Err(error) => Err(refused(&home, error)),
        }
    }

    /// Whether something else was picked since the message went by `by`, and it goes
    /// there now.
    async fn is_picked_anew(&self, by: &Option<Option<NextSource>>) -> bool {
        self.to.is_none() && by.is_some() && Some(self.moves.next(self.id).await) != *by
    }

    /// Switch the conversation with the message. `None`: it is where it was
    /// picked to be, or something else is picked by now, and the message wasn't
    /// sent yet.
    async fn take_there(
        &mut self,
        row: &conversation::Model,
        goes: Goes,
    ) -> Result<Option<PromptSendOutcome>, AcpError> {
        let Goes { next, by } = goes;
        let to = next.instance.clone();
        let tasks = self.moves.at_work(self.id).await;
        let draft = Draft {
            admission: self.admitted_for(to.kind()),
            ..self.draft.clone()
        };
        let (told, written) = draft.told();
        let request = SwitchRequest {
            model: next.model.clone(),
            first_message: Some(told),
            first_message_id: draft.message_id.clone(),
            first_written: written,
            stop_background: !tasks.is_empty() && next.may_end(&tasks),
            start: next.start.clone(),
            goes_by: by.clone(),
            ..SwitchRequest::new(self.id, to.clone(), PickReason::ByHand)
        };
        let handed = Handed {
            pick: by.is_some().then_some(next),
            draft: Some(draft),
            sent: None,
            works: self.works.take(),
            stop: self.stop.take(),
            word: None,
        };
        self.moves.hand(self.id, handed);
        let switched = switch::switch(&self.moves.manager, request).await;
        let handed = self.moves.take_handed(self.id);
        let (unsent, sent) = match handed {
            Some(handed) => {
                self.works = handed.works;
                self.stop = handed.stop;
                (handed.draft.is_some(), handed.sent)
            }
            None => (true, None),
        };
        let error = match switched {
            Ok(_) => return sent.transpose(),
            Err(error) => error,
        };
        if unsent && self.is_picked_anew(&by).await {
            return Ok(None);
        }
        let conn = &self.moves.db.conn;
        let may_have_arrived = matches!(error, SwitchError::Failed { sent: true, .. });
        if may_have_arrived {
            let unsettled = conversation_source_service::unsettled(conn, self.id).await;
            if !matches!(unsettled, Ok(None)) {
                // It went out, and it is the user's to say what became of it.
                announce_conversation_source(&self.moves.emitter, self.id);
                return Ok(Some(PromptSendOutcome::admitted(Some(self.id))));
            }
        }
        let was_admitted = matches!(sent, Some(Ok(PromptSendOutcome::Admitted { .. })));
        if was_admitted {
            // It said that the conversation was at work already.
            let (now, before) = (ConversationStatus::InProgress, row.status.clone());
            let _ = conversation_service::update_status_if(conn, self.id, now, before).await;
            emit_conversation_upsert(&self.moves.emitter, conn, self.id).await;
        }
        if let Some(told) = sent.filter(|_| !was_admitted) {
            return told.map(Some);
        }
        if may_have_arrived {
            // A command, which settles nothing and may have run: its sender isn't
            // given it back to be sent again.
            if let Some((_, host)) = self.hosting().await {
                tell_stays(&host, &to, error.to_string());
            }
            return Ok(Some(PromptSendOutcome::admitted(Some(self.id))));
        }
        if error == SwitchError::TurnRunning {
            let on = self.hosting().await.map(|(live, _)| live.id);
            return self.wait_for_turn(&on.unwrap_or_default()).map(Some);
        }
        Err(refused(&to, error))
    }
}

/// Whether the conversation of `row` is with `agent`, wherever it waits.
fn is_with(row: &conversation::Model, agent: AgentType) -> bool {
    row.agent_type == agent.as_wire()
}

/// What whoever sent the message is told when the conversation can't go on with
/// `to`.
fn refused(to: &AgentInstanceId, error: SwitchError) -> AcpError {
    let message = error.to_string();
    let refused = match error {
        SwitchError::Busy { tasks } => SourceError::Busy { tasks },
        SwitchError::Mode { mode } => SourceError::Mode {
            to: to.clone(),
            mode,
            message,
        },
        error => not_switched(to.clone(), error),
    };
    refused.into()
}
