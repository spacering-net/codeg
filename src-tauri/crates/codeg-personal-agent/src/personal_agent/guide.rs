//! Guidance ("引导") for an assistant's own work while it runs: what
//! `dispatch_followup` does to a dispatch whose work is under way, instead
//! of refusing it until the work is done.
//!
//! - **A board task** running is guided by the board itself
//!   ([`crate::work_task::TaskEngine::guide_from`]); one not started yet
//!   keeps the words as a note its run starts with.
//! - **A dispatched session** (a conversation or a chat) is guided here, by
//!   the first way that exists:
//!   1. *into the running turn* — the agent's native steering, where it
//!      takes and answers what is folded in;
//!   2. *as the next turn* — the running turn is stopped
//!      ([`crate::acp::manager::ConnectionManager::interrupt_turn_if`]) and,
//!      when its end comes, the guidance goes out as the next prompt of the
//!      same session, the dispatch still running, under the guidance's own
//!      operation.
//!
//! A guidance either reached the work, or was refused before it went
//! anywhere — the same bar as an ordinary follow-up's. One refused because
//! the work moved under it (its turn just ended, its task left the run) is
//! told so, with what a follow-up does now: the caller decides again by the
//! new state.
//!
//! Each dispatched session's [`PaGuideSlot`] is a mutex held by a guidance
//! from its "is this round's turn running" check, through its steer or its
//! registration, and by the turn's end for its whole pass, the next
//! prompt's send included. So no guidance reaches the session between a
//! turn's end and that end's handling. One guidance per dispatch is under
//! way at a time ([`gate_of`]).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::{oneshot, Mutex, OwnedMutexGuard};

use super::dispatch::{work_of, RoundOf, NO_TURN};
use super::engine::{enum_str, steering_answers_folded_input, PersonalAgentEngine};
use super::ledger::{self, FollowupDelivery, OpOutcome, SendTarget};
use crate::acp::error::AcpError;
use crate::acp::feedback::{FeedbackStatus, FeedbackSubmitOutcome, MAX_FEEDBACK_CHARS};
use crate::acp::prompt_admission::PromptSource;
use crate::acp::types::{PromptHandle, PromptInputBlock, PromptSendOutcome};
use crate::db::entities::personal_agent_dispatch::{self as dispatch_entity, DispatchMode, DispatchState};
use crate::db::entities::work_task::WorkTaskStatus;
use crate::db::service::personal_agent_service as svc;
use crate::db::service::personal_agent_service::DispatchWrite;
use crate::models::personal_agent::PersonalAgentChange;

/// Opens the prompt a guidance goes out in as the next turn.
pub(super) const PA_GUIDE_HEAD: &str =
    "New guidance came in while you were working — take it into account and carry on:";

/// How long a guidance waits for the turn it stopped to end and for itself
/// to go out as the next one.
#[cfg(not(test))]
const TURN_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const TURN_WAIT: Duration = Duration::from_millis(600);

/// How long a guidance waits for the round's turn to be under way — its
/// prompt just sent, or its end on its way to being handled.
#[cfg(not(test))]
const START_WAIT: Duration = Duration::from_secs(5);
#[cfg(test)]
const START_WAIT: Duration = Duration::from_millis(300);

const POLL: Duration = Duration::from_millis(50);

/// How long a steer waits for the agent's answer.
const STEER_WAIT: Duration = Duration::from_secs(15);

const NOT_STOPPED: &str =
    "the agent did not stop its turn in time, so the guidance was not sent — try again";

/// How a guidance reached the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Guided {
    /// Folded into the running turn: nothing was interrupted.
    Steered,
    /// Sent as the next turn of the same session (a task's, or one stopped
    /// for it).
    NewTurn,
    /// Kept as a note the task's run starts with.
    RunNote,
}

impl Guided {
    /// The follow-up card's word for it.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Steered => "steered",
            Self::NewTurn => "new_turn",
            Self::RunNote => "run_note",
        }
    }
}

/// A guidance refused before it went anywhere.
#[derive(Debug, Clone)]
pub(super) struct Refused {
    pub(super) why: String,
    /// The work moved under it: its answer says what a follow-up does now.
    pub(super) moved: bool,
}

impl Refused {
    pub(super) fn moved(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            moved: true,
        }
    }

    pub(super) fn not_moved(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            moved: false,
        }
    }
}

/// A guidance waiting for the turn it stopped to end.
#[derive(Debug)]
pub(super) struct PendingPaGuide {
    op_id: String,
    text: String,
    blocks: Vec<PromptInputBlock>,
    /// The turn that asked for it: the next turn runs for it, as a follow-up
    /// round would.
    batch: Option<i32>,
    /// The one-shot handle its steer's admission left when the steer was
    /// rerouted (extensions on, plan §7.3): the next turn supersedes it.
    handle: Option<PromptHandle>,
    done: oneshot::Sender<Result<(), Refused>>,
}

impl PendingPaGuide {
    fn answer(self, outcome: Result<(), Refused>) {
        let _ = self.done.send(outcome);
    }

    /// Refused, as the work moved under it.
    pub(super) fn refuse_moved(self, why: &str) {
        self.answer(Err(Refused::moved(why)));
    }
}

/// A dispatched session's guidance, between its registration and the end of
/// the turn it stopped.
#[derive(Debug, Default)]
pub(super) struct PaGuideSlot {
    pending: Option<PendingPaGuide>,
    /// The turn (its `turns_completed`) stopped for a guidance: its
    /// `cancelled` end is the guidance's, not the work's — even when the
    /// guidance was taken back meanwhile.
    interrupt: Option<u64>,
}

impl PaGuideSlot {
    /// A guidance waits here for its turn's end.
    pub(super) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// The turn stopped for a guidance, now handled.
    pub(super) fn take_interrupt(&mut self) -> Option<u64> {
        self.interrupt.take()
    }
}

/// The slots of dispatched sessions with a guidance under way, by
/// connection. Process-wide, as connection ids are: a hand-over between
/// assistants moves the route, not this.
static SLOTS: LazyLock<Mutex<HashMap<String, Arc<Mutex<PaGuideSlot>>>>> =
    LazyLock::new(Default::default);

/// One guidance per dispatch at a time.
static GATES: LazyLock<std::sync::Mutex<HashMap<i32, Arc<Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// Board guidances under way, by dispatch: the dispatch's result is not
/// written from the board meanwhile (see `sync_task_dispatch_now`).
static TASK_GUIDES: LazyLock<std::sync::Mutex<HashMap<i32, u32>>> =
    LazyLock::new(Default::default);

/// Connection `conn_id`'s slot, made when it has none.
async fn slot_of(conn_id: &str) -> Arc<Mutex<PaGuideSlot>> {
    SLOTS
        .lock()
        .await
        .entry(conn_id.to_string())
        .or_default()
        .clone()
}

/// Connection `conn_id`'s slot, when a guidance made one. A guidance makes
/// it before it looks at the turn, so a turn's end it may have reached
/// always finds it.
pub(super) async fn existing_slot(conn_id: &str) -> Option<Arc<Mutex<PaGuideSlot>>> {
    SLOTS.lock().await.get(conn_id).cloned()
}

/// Let connection `conn_id`'s slot go once nothing is in it — called with
/// the slot held, so whoever waits for it finds it gone (see [`hold_slot`])
/// and takes a fresh one.
pub(super) async fn release_slot(conn_id: &str, slot: &Arc<Mutex<PaGuideSlot>>, held: &PaGuideSlot) {
    if held.pending.is_some() || held.interrupt.is_some() {
        return;
    }
    let mut slots = SLOTS.lock().await;
    if slots.get(conn_id).is_some_and(|s| Arc::ptr_eq(s, slot)) {
        slots.remove(conn_id);
    }
}

/// Hold connection `conn_id`'s slot — the one the map has when it is taken
/// (one let go meanwhile by [`release_slot`] is taken afresh), so everyone
/// holding a connection's slot holds the same one. Taken by a guidance, a
/// turn's end, the backstop and a hand-over alike: a guidance that looks at
/// the round meanwhile sees it only once it is handled whole.
pub(super) async fn hold_slot(conn_id: &str) -> (Arc<Mutex<PaGuideSlot>>, OwnedMutexGuard<PaGuideSlot>) {
    loop {
        let slot = slot_of(conn_id).await;
        let held = slot.clone().lock_owned().await;
        if existing_slot(conn_id)
            .await
            .is_some_and(|now| Arc::ptr_eq(&now, &slot))
        {
            return (slot, held);
        }
    }
}

/// [`hold_slot`] when nobody holds it now; `None` otherwise (the backstop,
/// which looks again on its next tick rather than wait).
pub(super) async fn try_hold_slot(
    conn_id: &str,
) -> Option<(Arc<Mutex<PaGuideSlot>>, OwnedMutexGuard<PaGuideSlot>)> {
    let slot = slot_of(conn_id).await;
    let held = slot.clone().try_lock_owned().ok()?;
    existing_slot(conn_id)
        .await
        .is_some_and(|now| Arc::ptr_eq(&now, &slot))
        .then_some((slot, held))
}

fn gate_of(id: i32) -> Arc<Mutex<()>> {
    GATES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(id)
        .or_default()
        .clone()
}

/// Let go of dispatch `id`'s gate once no other guidance holds or waits on
/// it.
fn release_gate(id: i32, gate: Arc<Mutex<()>>) {
    let mut gates = GATES.lock().unwrap_or_else(|e| e.into_inner());
    // The map's and this one.
    if Arc::strong_count(&gate) <= 2 {
        gates.remove(&id);
    }
}

/// Whether a board guidance of dispatch `id` is under way.
pub(super) fn task_guide_live(id: i32) -> bool {
    TASK_GUIDES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .is_some_and(|n| *n > 0)
}

fn task_guide_begin(id: i32) {
    *TASK_GUIDES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(id)
        .or_insert(0) += 1;
}

fn task_guide_end(id: i32) {
    let mut live = TASK_GUIDES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = live.get_mut(&id) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            live.remove(&id);
        }
    }
}

/// What a turn's end does with the guidance its session has.
pub(super) enum TurnEnd {
    /// No guidance concerns it: settled as it always is — and a guidance
    /// owed, refused after that (the round's result is in first, so the
    /// caller's next look sees it).
    Settle(Option<PendingPaGuide>),
    /// Stopped for a guidance that was taken back meanwhile: the round ends
    /// as a turn that ended, not as the work's stop.
    EndTurn,
    /// The guidance went out as the next turn (or failed to, and the round
    /// is settled as failed): nothing more to do.
    Continued,
}

impl PersonalAgentEngine {
    /// Guide dispatched session `d` while its round runs (see the module
    /// docs). The operation's ledger entry is settled before an error is
    /// returned; the error is the assistant's answer.
    pub(super) async fn guide_conversation(
        self: &Arc<Self>,
        d: &dispatch_entity::Model,
        text: String,
        blocks: Vec<PromptInputBlock>,
        op_id: &str,
        batch: Option<i32>,
    ) -> Result<Guided, String> {
        let gate = gate_of(d.id);
        let held = gate.clone().lock_owned().await;
        let out = self.guide_session(d, text, blocks, op_id, batch).await;
        drop(held);
        release_gate(d.id, gate);
        match out {
            Ok(guided) => Ok(guided),
            Err(refused) => Err(self.refuse_op(d.id, op_id, refused).await),
        }
    }

    async fn guide_session(
        self: &Arc<Self>,
        d: &dispatch_entity::Model,
        text: String,
        blocks: Vec<PromptInputBlock>,
        op_id: &str,
        batch: Option<i32>,
    ) -> Result<Guided, Refused> {
        let fresh = svc::get_dispatch(&self.db.conn, d.id)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| Refused::moved("the dispatch is gone"))?;
        if !matches!(fresh.state, DispatchState::Running | DispatchState::WaitingInput) {
            return Err(Refused::moved("its round is over"));
        }
        let conn_id = fresh
            .connection_id
            .clone()
            .ok_or_else(|| Refused::moved("its round is over"))?;
        let state = self
            .manager
            .get_state(&conn_id)
            .await
            .ok_or_else(|| Refused::moved("its session is gone"))?;

        // This round's turn, running: the one its prompt went out as, never
        // a turn the owner started on the session meanwhile. Its prompt just
        // sent, or its end on its way: looked at again shortly.
        let deadline = tokio::time::Instant::now() + START_WAIT;
        let (slot_arc, mut slot, turn) = loop {
            let (slot_arc, slot) = hold_slot(&conn_id).await;
            let reg = self.state.lock().await.dispatch_conns.get(&conn_id).cloned();
            let Some(reg) = reg.filter(|r| {
                r.id == d.id
                    && (r.round_since.is_some() || r.hold.is_some())
                    && r.round_op == fresh.round_op_id
            }) else {
                release_slot(&conn_id, &slot_arc, &slot).await;
                return Err(Refused::moved("its round just ended"));
            };
            if reg.hold.is_some() {
                // On the heap: the next turn's send is a large future, and
                // this one is awaited deep in others.
                return Box::pin(self.guide_held_round(
                    d.id, &conn_id, reg.round_op, text, blocks, op_id, batch, slot_arc, slot,
                ))
                .await;
            }
            let (in_flight, message_id, turns) = {
                let s = state.read().await;
                (
                    s.turn_in_flight,
                    s.pending_user_message.as_ref().map(|m| m.message_id.clone()),
                    s.turns_completed,
                )
            };
            if let (true, Some(message_id)) = (in_flight, message_id) {
                if reg.round_message_id.as_deref() == Some(message_id.as_str()) {
                    break (slot_arc, slot, turns);
                }
                release_slot(&conn_id, &slot_arc, &slot).await;
                return Err(Refused::moved("its session went on to another turn"));
            }
            release_slot(&conn_id, &slot_arc, &slot).await;
            drop(slot);
            if tokio::time::Instant::now() >= deadline {
                return Err(Refused::not_moved(
                    "its turn did not get going in time — try again",
                ));
            }
            tokio::time::sleep(POLL).await;
        };

        // Into the running turn, where the agent takes what is folded in and
        // answers it.
        let work = work_of(&fresh);
        let (native, info, asking) = {
            let s = state.read().await;
            (
                s.native_steering
                    .is_some_and(crate::acp::feedback::NativeSteering::confirms_on_send),
                s.agent_info.clone(),
                s.pending_permission.is_some(),
            )
        };
        let steer = native
            && steering_answers_folded_input(info.as_ref())
            && text.trim().chars().count() <= MAX_FEEDBACK_CHARS
            && !(crate::acp::registry::steering_waits_out_open_permission(work.agent_type) && asking);
        // The steer's admission handle when it was rerouted: the next turn
        // below supersedes it (plan §7.3).
        let mut rerouted_handle = None;
        if steer {
            if !self
                .set_send_target(op_id, |t| t.delivery = Some(FollowupDelivery::Steer))
                .await
            {
                release_slot(&conn_id, &slot_arc, &slot).await;
                return Err(Refused::not_moved("its record is gone — it is being sent again already"));
            }
            if !self.still_round(d.id, &conn_id, &fresh.round_op_id).await {
                release_slot(&conn_id, &slot_arc, &slot).await;
                return Err(Refused::moved("its round just ended"));
            }
            // Always the whole draft: with blocks, a session with no native
            // channel left answers "no turn" rather than leaving a pull note,
            // so the words never both wait in a note and go out as a prompt.
            let wire = std::iter::once(PromptInputBlock::Text { text: text.clone() })
                .chain(blocks.iter().cloned())
                .collect::<Vec<_>>();
            // Bounded: the slot is held meanwhile, and a turn's end and the
            // backstop wait for it.
            let steered = tokio::time::timeout(
                STEER_WAIT,
                self.manager.submit_feedback_for_turn(
                    &conn_id,
                    text.clone(),
                    Some(wire),
                    Some(turn),
                    PromptSource::assistant(),
                ),
            )
            .await
            .unwrap_or_else(|_| Err(AcpError::protocol("the agent did not answer the steer".to_string())));
            match steered {
                Ok(FeedbackSubmitOutcome::Submitted { item })
                    if item.status == FeedbackStatus::Delivered =>
                {
                    let _ = svc::op_received(&self.db.conn, op_id, ledger::observed("steer")).await;
                    self.set_live(op_id, false).await;
                    self.after_op(op_id, &OpOutcome::Committed).await;
                    release_slot(&conn_id, &slot_arc, &slot).await;
                    return Ok(Guided::Steered);
                }
                // Not taken, nothing written: as the next turn, below.
                Ok(FeedbackSubmitOutcome::Rerouted(reroute)) => rerouted_handle = reroute.handle,
                Err(AcpError::NoActiveTurn | AcpError::FeedbackDisabled | AcpError::InvalidFeedback(_)) => {}
                // An extension refused it before it went anywhere.
                Ok(FeedbackSubmitOutcome::Denied(denial)) => {
                    release_slot(&conn_id, &slot_arc, &slot).await;
                    return Err(Refused::not_moved(
                        AcpError::PromptDenied(denial.reason).to_string(),
                    ));
                }
                other => {
                    let why = match other {
                        Err(e) => e.to_string(),
                        Ok(_) => "the agent did not confirm it".to_string(),
                    };
                    self.settle_unknown_op(
                        op_id,
                        &format!("it may have reached the running turn ({why})"),
                    )
                    .await;
                    release_slot(&conn_id, &slot_arc, &slot).await;
                    return Err(Refused::not_moved(format!(
                        "codeg cannot tell whether it reached the running turn ({why})"
                    )));
                }
            }
        }

        // As the next turn: the running one stopped for it — while the
        // round is still the work's, not the owner's who took it over.
        if !self
            .set_send_target(op_id, |t| t.delivery = Some(FollowupDelivery::Guide))
            .await
        {
            release_slot(&conn_id, &slot_arc, &slot).await;
            return Err(Refused::not_moved("its record is gone — it is being sent again already"));
        }
        if !self.still_round(d.id, &conn_id, &fresh.round_op_id).await {
            release_slot(&conn_id, &slot_arc, &slot).await;
            return Err(Refused::moved("its round just ended"));
        }
        let (done, answer) = oneshot::channel();
        slot.pending = Some(PendingPaGuide {
            op_id: op_id.to_string(),
            text,
            blocks,
            batch,
            handle: rerouted_handle,
            done,
        });
        if slot.interrupt != Some(turn) {
            if let Err(e) = self.manager.interrupt_turn_if(&conn_id, turn).await {
                slot.pending = None;
                release_slot(&conn_id, &slot_arc, &slot).await;
                return Err(Refused::not_moved(format!("its turn could not be stopped ({e})")));
            }
            slot.interrupt = Some(turn);
        }
        drop(slot);
        self.await_guide_turn(&slot_arc, &conn_id, d.id, op_id, answer)
            .await
    }

    /// Guidance for a round held open for its agent's background work
    /// (`dispatch::hold_round`): no turn runs to steer into or stop, so it
    /// goes out as the next turn now, the hold ending with it — that turn's
    /// own end holds the round again if the work still runs. Called with the
    /// session's slot held, which it lets go.
    #[allow(clippy::too_many_arguments)]
    async fn guide_held_round(
        self: &Arc<Self>,
        id: i32,
        conn_id: &str,
        round_op: Option<String>,
        text: String,
        blocks: Vec<PromptInputBlock>,
        op_id: &str,
        batch: Option<i32>,
        slot_arc: Arc<Mutex<PaGuideSlot>>,
        slot: OwnedMutexGuard<PaGuideSlot>,
    ) -> Result<Guided, Refused> {
        if !self
            .set_send_target(op_id, |t| t.delivery = Some(FollowupDelivery::Guide))
            .await
        {
            release_slot(conn_id, &slot_arc, &slot).await;
            return Err(Refused::not_moved("its record is gone — it is being sent again already"));
        }
        if self.take_hold(conn_id, None).await.is_none() {
            release_slot(conn_id, &slot_arc, &slot).await;
            return Err(Refused::moved("its round just ended"));
        }
        let (done, answer) = oneshot::channel();
        let g = PendingPaGuide {
            op_id: op_id.to_string(),
            text,
            blocks,
            batch,
            handle: None,
            done,
        };
        let round = RoundOf::Open { op: round_op };
        match self.send_guide_turn(id, conn_id, &round, g).await {
            TurnEnd::Continued => {}
            // Not sent: the held round ends as its turn did.
            TurnEnd::EndTurn => self.settle_turn_ended(id, conn_id, round).await,
            TurnEnd::Settle(owed) => {
                self.settle_turn_ended(id, conn_id, round).await;
                if let Some(g) = owed {
                    g.refuse_moved("its round just ended");
                }
            }
        }
        release_slot(conn_id, &slot_arc, &slot).await;
        match answer.await {
            Ok(outcome) => outcome.map(|()| Guided::NewTurn),
            Err(_) => Err(Refused::moved("its round just ended")),
        }
    }

    /// Whether dispatch `id`'s round on `conn_id` (run for `round_op`) is
    /// still the work's: running, on that connection, routed here — not
    /// stopped, nor taken over by the owner (whose take-over waits for the
    /// slot a guidance holds).
    async fn still_round(&self, id: i32, conn_id: &str, round_op: &Option<String>) -> bool {
        let routed = self
            .state
            .lock()
            .await
            .dispatch_conns
            .get(conn_id)
            .is_some_and(|c| c.id == id && c.round_since.is_some() && &c.round_op == round_op);
        routed
            && svc::get_dispatch(&self.db.conn, id)
                .await
                .ok()
                .flatten()
                .is_some_and(|d| {
                    matches!(d.state, DispatchState::Running | DispatchState::WaitingInput)
                        && d.connection_id.as_deref() == Some(conn_id)
                        && &d.round_op_id == round_op
                })
    }

    /// Wait for guidance `op_id`'s turn end: `Ok` once it went out as the
    /// next turn. Taken back, unsent, when the work is stopped or the owner
    /// takes the session over meanwhile, or the agent does not stop in time
    /// ([`TURN_WAIT`]). A turn that started meanwhile is not stopped too.
    async fn await_guide_turn(
        &self,
        slot_arc: &Arc<Mutex<PaGuideSlot>>,
        conn_id: &str,
        id: i32,
        op_id: &str,
        mut answer: oneshot::Receiver<Result<(), Refused>>,
    ) -> Result<Guided, Refused> {
        let deadline = tokio::time::Instant::now() + TURN_WAIT;
        loop {
            match tokio::time::timeout(POLL, &mut answer).await {
                Ok(Ok(outcome)) => return outcome.map(|()| Guided::NewTurn),
                Ok(Err(_)) => return Err(Refused::moved("its round just ended")),
                Err(_) => {}
            }
            let mut slot = slot_arc.lock().await;
            if !slot.pending.as_ref().is_some_and(|p| p.op_id == op_id) {
                // The turn's end took it, and answered before letting go.
                drop(slot);
                return match answer.try_recv() {
                    Ok(outcome) => outcome.map(|()| Guided::NewTurn),
                    Err(_) => Err(Refused::moved("its round just ended")),
                };
            }
            let row = svc::get_dispatch(&self.db.conn, id).await.ok().flatten();
            let routed = self
                .state
                .lock()
                .await
                .dispatch_conns
                .get(conn_id)
                .is_some_and(|c| c.id == id);
            let still = routed
                && row.is_some_and(|r| {
                    matches!(r.state, DispatchState::Running | DispatchState::WaitingInput)
                        && r.connection_id.as_deref() == Some(conn_id)
                });
            if !still {
                slot.pending = None;
                return Err(Refused::moved("the work was stopped or taken over"));
            }
            if tokio::time::Instant::now() >= deadline {
                slot.pending = None;
                return Err(Refused::not_moved(NOT_STOPPED));
            }
        }
    }

    /// What a turn's end on dispatched session `conn_id` (of dispatch `id`,
    /// its round `round` closed) does with the guidance there — called with
    /// the session's slot held, and the turn's end handled whole under it.
    pub(super) async fn guide_at_turn_end(
        self: &Arc<Self>,
        id: i32,
        conn_id: &str,
        stop_reason: &str,
        round: &RoundOf,
        slot: &mut PaGuideSlot,
    ) -> TurnEnd {
        let owed = slot.pending.take();
        let Some(stopped) = slot.interrupt.take() else {
            return TurnEnd::Settle(owed);
        };
        // Ours only when our stop is what ended it: a stop that came too late
        // for the turn was never taken.
        let applied = match self.manager.get_state(conn_id).await {
            Some(state) => state.read().await.cancel_applied_for_turn,
            None => None,
        };
        if stop_reason != "cancelled" || applied != Some(stopped) {
            return TurnEnd::Settle(owed);
        }
        // Stopped by the owner, or theirs now, meanwhile: their end.
        let live = svc::get_dispatch(&self.db.conn, id)
            .await
            .ok()
            .flatten()
            .is_some_and(|d| {
                matches!(d.state, DispatchState::Running | DispatchState::WaitingInput)
                    && d.connection_id.as_deref() == Some(conn_id)
            });
        if !live {
            return TurnEnd::Settle(owed);
        }
        match owed {
            None => TurnEnd::EndTurn,
            Some(g) => self.send_guide_turn(id, conn_id, round, g).await,
        }
    }

    /// Send guidance `g` as the next turn of dispatched session `conn_id`,
    /// its turn stopped for it: the round goes on under the guidance's
    /// operation, the turn stopped writes no result of its own.
    async fn send_guide_turn(
        self: &Arc<Self>,
        id: i32,
        conn_id: &str,
        round: &RoundOf,
        g: PendingPaGuide,
    ) -> TurnEnd {
        let Some(round_op) = self.round_op_of(id, conn_id, round.clone()).await else {
            return TurnEnd::Settle(Some(g));
        };
        let Ok(Some(d)) = svc::get_dispatch(&self.db.conn, id).await else {
            return TurnEnd::Settle(Some(g));
        };
        let Some(conversation_id) = d.conversation_id else {
            return TurnEnd::Settle(Some(g));
        };
        let Ok(summary) =
            crate::db::service::conversation_service::get_by_id(&self.db.conn, conversation_id).await
        else {
            return TurnEnd::Settle(Some(g));
        };
        let Some(frame) = crate::acp::agent_mentions::render_operation_frame(&g.op_id) else {
            return TurnEnd::Settle(Some(g));
        };
        // The turn stopped: its send settles as any round's that ended.
        if let Some(op) = round_op.as_deref() {
            self.settle_ended_round(op).await;
        }
        // Written before the claim: a restart between the claim and the send
        // puts the round back where it was — running, for the restart to
        // mark interrupted — not as finished.
        let target = SendTarget {
            dispatch_id: id,
            task_id: d.work_task_id,
            conversation_id: d.conversation_id,
            claimed_from: Some(d.state),
            queued: false,
            delivery: Some(FollowupDelivery::Guide),
            moved: false,
        };
        let written = match serde_json::to_value(target) {
            Ok(target) => svc::op_set_target(&self.db.conn, &g.op_id, target).await.is_ok(),
            Err(_) => false,
        };
        if !written {
            g.answer(Err(Refused::not_moved("its record could not be written")));
            // The turn was stopped for it: it ends as a turn that ended.
            self.guide_dropped_turn_row(id).await;
            return TurnEnd::EndTurn;
        }
        let claimed = svc::update_dispatch(
            &self.db.conn,
            id,
            Some(&[DispatchState::Running, DispatchState::WaitingInput]),
            DispatchWrite {
                state: Some(DispatchState::Running),
                round_op_id: Some(Some(g.op_id.clone())),
                expect_round_op_is: Some(round_op.clone()),
                expect_connection: Some(conn_id.to_string()),
                source_batch_id: Some(Some(g.batch.unwrap_or(NO_TURN))),
                ..Default::default()
            },
        )
        .await
        .ok()
        .flatten();
        if claimed.is_none() {
            // Stopped or taken over in between: settled as that.
            return TurnEnd::Settle(Some(g));
        }
        self.open_round_with(conn_id, id, Some(g.op_id.clone())).await;
        let receipt = crate::acp::prompt_receipt::PromptReceipt {
            op_id: g.op_id.clone(),
            sink: self.clone(),
        };
        let head = format!("{PA_GUIDE_HEAD}\n\n{}", g.text);
        let sent = self
            .manager
            .send_prompt_with_receipt(
                &self.db,
                conn_id,
                std::iter::once(PromptInputBlock::Text { text: head })
                    .chain(g.blocks.iter().cloned())
                    .collect(),
                Some(summary.folder_id),
                Some(conversation_id),
                Some(g.op_id.clone()),
                vec![PromptInputBlock::Text { text: frame }],
                receipt,
                PromptSource::assistant().superseding(g.handle.clone()),
            )
            .await
            .and_then(PromptSendOutcome::into_result);
        match sent {
            Ok(_) => {
                self.reopen_item(id, &g.op_id).await;
                self.emit(PersonalAgentChange::Dispatch { id });
                g.answer(Ok(()));
            }
            Err(e) => {
                // Never handed to the connection: certainly not sent. The
                // round fails as a round whose send failed — before the
                // answer, whose caller would put the round back otherwise.
                let why = e.to_string();
                let _ = svc::op_unattempted_to_not_executed(&self.db.conn, &g.op_id, &why).await;
                self.close_round_of(conn_id, None).await;
                if let Ok(Some(updated)) = svc::update_dispatch(
                    &self.db.conn,
                    id,
                    Some(&[DispatchState::Running]),
                    DispatchWrite {
                        state: Some(DispatchState::Failed),
                        result_excerpt: Some(None),
                        error: Some(Some(format!("the guidance could not be sent: {why}"))),
                        bump_turns: true,
                        expect_round_op: Some(g.op_id.clone()),
                        expect_connection: Some(conn_id.to_string()),
                        ..Default::default()
                    },
                )
                .await
                {
                    self.record_progress(&updated, None, Some(why.clone()), "turn")
                        .await;
                }
                self.kick_queue();
                g.answer(Err(Refused::not_moved(format!(
                    "the guidance could not be sent as the next turn ({why})"
                ))));
            }
        }
        TurnEnd::Continued
    }

    /// The round of dispatched session `conn_id` stopped for a guidance
    /// that was taken back ended as a turn does: its conversation row where
    /// an ordinary `end_turn` leaves it. (The lifecycle worker leaves a
    /// `cancelled` end alone, and the guidance's stop wrote nothing.)
    pub(super) async fn guide_dropped_turn_row(&self, id: i32) {
        let Ok(Some(d)) = svc::get_dispatch(&self.db.conn, id).await else {
            return;
        };
        if let Some(conversation_id) = d.conversation_id {
            use crate::db::entities::conversation::ConversationStatus;
            let _ = crate::db::service::conversation_service::update_status_if(
                &self.db.conn,
                conversation_id,
                ConversationStatus::InProgress,
                ConversationStatus::PendingReview,
            )
            .await;
        }
    }

    /// Guide board task `task_id` of dispatch `d`, running, for operation
    /// `op_id` (see the module docs). The entry is settled, the additions it
    /// carries with it, before the dispatch's next look at the board — which
    /// waits for it: a result read meanwhile would be stamped with a version
    /// its run already has the words of.
    pub(super) async fn guide_task(
        &self,
        d: &dispatch_entity::Model,
        task_id: i32,
        run_seq: i32,
        text: String,
        attachments: Vec<serde_json::Value>,
        op_id: &str,
    ) -> Result<Guided, String> {
        let engine = crate::work_task::engine().ok_or("the task engine is not running")?;
        if !self
            .set_send_target(op_id, |t| t.delivery = Some(FollowupDelivery::Guide))
            .await
        {
            return Err("Not delivered: its record is gone — it is being sent again already.".into());
        }
        task_guide_begin(d.id);
        let from = crate::work_task::GuideFrom::Assistant {
            bot_id: self.bot().await,
            op_id: op_id.to_string(),
        };
        let out = engine
            .guide_from(task_id, text, attachments, Some(run_seq), from)
            .await;
        let out = match out {
            Ok(delivery) => {
                let mut seen = ledger::observed("guide");
                if let Some(map) = seen.as_object_mut() {
                    let how = match delivery {
                        crate::work_task::GuideDelivery::Steered => "steered",
                        crate::work_task::GuideDelivery::NewTurn => "new_turn",
                    };
                    map.insert("delivery".into(), how.into());
                }
                let _ = svc::op_settle(
                    &self.db.conn,
                    op_id,
                    &[crate::db::entities::personal_agent_action::ActionState::Prepared],
                    crate::db::entities::personal_agent_action::ActionState::Committed,
                    Some(d.id.to_string()),
                    None,
                    Some(seen),
                )
                .await;
                self.set_live(op_id, false).await;
                self.after_op(op_id, &OpOutcome::Committed).await;
                Ok(match delivery {
                    crate::work_task::GuideDelivery::Steered => Guided::Steered,
                    crate::work_task::GuideDelivery::NewTurn => Guided::NewTurn,
                })
            }
            // The board's word: sent, or refused before it went out.
            Err(why) if crate::work_task::guide_refused_before_sending(&why) => {
                let moved = crate::work_task::guide_refused_as_moved(&why);
                let refused = Refused { why, moved };
                let text = self.refuse_op(d.id, op_id, refused).await;
                self.set_live(op_id, false).await;
                self.after_op(op_id, &OpOutcome::NotExecuted(text.clone())).await;
                Err(text)
            }
            // It may have reached the agent (a steer whose answer was lost,
            // say): never sent again by itself.
            Err(why) => {
                self.set_live(op_id, false).await;
                let outcome = self
                    .settle_unknown_op(op_id, &format!("it may have reached the task ({why})"))
                    .await;
                self.after_op(op_id, &outcome).await;
                Err(format!(
                    "Not confirmed: codeg cannot tell whether the guidance reached task #{task_id} \
                     ({why}). Check it before sending it again."
                ))
            }
        };
        task_guide_end(d.id);
        // Asked for whatever the look under way does: its request is counted.
        self.sync_task_dispatch(d.id).await;
        out
    }

    /// Settle guidance `op_id` of dispatch `id` as refused, and the answer
    /// the assistant gets. One refused as the work moved is marked so (a
    /// send of additions it carried is tried again by the new state).
    pub(super) async fn refuse_op(&self, id: i32, op_id: &str, refused: Refused) -> String {
        // Tried again only where the work still takes a follow-up: work that
        // landed, was stopped or is the owner's now fails it, as it always did.
        if refused.moved && self.takes_followups(id).await {
            self.set_send_target(op_id, |t| t.moved = true).await;
        }
        let _ = svc::op_unattempted_to_not_executed(&self.db.conn, op_id, &refused.why).await;
        if refused.moved {
            self.moved_answer(id).await
        } else {
            format!("Not delivered: {}.", refused.why.trim_end_matches('.'))
        }
    }

    /// Whether dispatch `id`'s work still takes a follow-up of some kind: a
    /// task not merging or done; a conversation not stopped nor the owner's.
    async fn takes_followups(&self, id: i32) -> bool {
        let Ok(Some(d)) = svc::get_dispatch(&self.db.conn, id).await else {
            return false;
        };
        if d.mode != DispatchMode::Task {
            return !matches!(d.state, DispatchState::Canceled | DispatchState::HandedOver);
        }
        let Some(task) = d.work_task_id else {
            return false;
        };
        crate::db::service::work_task_service::get_model(&self.db.conn, task)
            .await
            .is_ok_and(|t| !matches!(t.status, WorkTaskStatus::Merging | WorkTaskStatus::Done))
    }

    /// The answer to a guidance refused because dispatch `id`'s work moved
    /// on: where it is now, and what a follow-up does there.
    pub(super) async fn moved_answer(&self, id: i32) -> String {
        let Ok(Some(d)) = svc::get_dispatch(&self.db.conn, id).await else {
            return format!("Not delivered: dispatch d{id} is gone.");
        };
        if d.mode == DispatchMode::Task {
            let task = match d.work_task_id {
                Some(t) => crate::db::service::work_task_service::get_model(&self.db.conn, t)
                    .await
                    .ok(),
                None => None,
            };
            let Some(task) = task else {
                return format!("Not delivered: dispatch d{id} has no task any more.");
            };
            let next = match task.status {
                WorkTaskStatus::Review => {
                    "call dispatch_followup again to send it as a new round (`intent` says which)"
                }
                WorkTaskStatus::Failed => "call dispatch_followup again to retry the task with it",
                WorkTaskStatus::Preparing | WorkTaskStatus::Running | WorkTaskStatus::AwaitingInput => {
                    "call dispatch_followup again to guide the run going now"
                }
                WorkTaskStatus::Todo | WorkTaskStatus::Queued => {
                    "call dispatch_followup again: it is kept as a note its run starts with"
                }
                _ => "it takes no follow-up now: tell the owner, or start new work",
            };
            return format!(
                "Not delivered: task #{} had just moved on (it is {} now). {next}.",
                task.id,
                enum_str(&task.status)
            );
        }
        let next = match d.state {
            DispatchState::Completed | DispatchState::Failed | DispatchState::Interrupted => {
                "call dispatch_followup again to send it as a new round"
            }
            DispatchState::Running | DispatchState::WaitingInput => {
                "call dispatch_followup again to guide the turn running now"
            }
            DispatchState::Queued => "its round is queued: follow it up once it runs",
            DispatchState::Canceled => {
                "it was stopped: a follow-up resumes it — only if the owner still wants this work"
            }
            DispatchState::HandedOver => "the owner took the conversation over: leave it to them",
            _ => "check it with item_read",
        };
        format!(
            "Not delivered: dispatch d{id}'s round had just ended (it is {} now). {next}.",
            enum_str(&d.state)
        )
    }

    /// Rewrite operation `op_id`'s target with `edit`, while it is still on
    /// record and unsettled. Whether it was written.
    pub(super) async fn set_send_target(&self, op_id: &str, edit: impl FnOnce(&mut SendTarget)) -> bool {
        let Ok(Some(op)) = svc::get_op(&self.db.conn, op_id).await else {
            return false;
        };
        if op.state != crate::db::entities::personal_agent_action::ActionState::Prepared {
            return false;
        }
        let mut target = ledger::parse::<SendTarget>(op.target.as_deref()).unwrap_or_default();
        edit(&mut target);
        match serde_json::to_value(target) {
            Ok(value) => svc::op_set_target(&self.db.conn, op_id, value).await.is_ok(),
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gate_is_let_go_once_nobody_holds_it() {
        let gate = gate_of(-41);
        let other = gate_of(-41);
        release_gate(-41, gate);
        assert!(GATES.lock().unwrap().contains_key(&-41), "still held");
        release_gate(-41, other);
        assert!(!GATES.lock().unwrap().contains_key(&-41));
    }

    #[test]
    fn board_guidances_are_counted_per_dispatch() {
        task_guide_begin(-42);
        task_guide_begin(-42);
        task_guide_end(-42);
        assert!(task_guide_live(-42));
        task_guide_end(-42);
        assert!(!task_guide_live(-42));
    }
}
