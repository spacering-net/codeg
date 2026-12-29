//! Guidance ("引导") for a task that is running: something the user wants the
//! agent to know or correct NOW, sent into the task's own live session rather
//! than through a cancel and a re-queue with a note.
//!
//! Guidance reaches the agent at once, by the first way that exists:
//!
//! 1. **Into the running turn** — the native `_session/steering` push, where
//!    the agent proves it ([`ConnectionManager::submit_feedback`] on a session
//!    whose `native_steering_available` is set). Nothing is interrupted, and
//!    an image rides along. Not into one that waits for its usage limit: it
//!    would lie there until the reset.
//! 2. **As a new turn** — anywhere else. A running turn is stopped
//!    ([`ConnectionManager::interrupt_turn`]) and the guidance goes out as the
//!    next prompt on the same session, in the same generation, the moment that
//!    turn ends; a run held for its agent's background work
//!    ([`super::TurnEndHold`]) gives up the wait for it and takes it as its
//!    next turn right away. The run carries on instead of settling. The pull note an agent reads at its
//!    next `check_user_feedback` is not used: nothing says when that is.
//!
//! The caller waits for the new turn to be sent, so an answer is the truth: a
//! guidance either went out or was refused with the box's text still the
//! user's to resend — never acknowledged and dropped. What is refused is a run
//! with no turn left to take it: settling into review, or gone.
//!
//! Each connection's [`GuideSlot`] is a mutex held by a guidance from its
//! "is the turn's end still to come" check, through its steer or its
//! registration, and by the turn's end for its whole pass, the follow-up
//! prompt's send included. So no guidance can reach the session between a
//! turn's end and its delivery pass: it is either owed by that pass (or
//! steered into the turn it starts) or refused before it went anywhere.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

use super::*;
use crate::acp::error::AcpError;
use crate::acp::feedback::{FeedbackStatus, FeedbackSubmitOutcome, MAX_FEEDBACK_CHARS};
use crate::acp::prompt_admission::{self, PromptSource};
use crate::acp::types::{PromptHandle, PromptSendOutcome};

/// Who sent a guidance: the user, from the board, or an assistant that
/// dispatched the task (`personal_agent`), with the ledger operation it is
/// sent under. The timeline's `guide` entry names it; the operation id lets
/// the assistant's ledger find, after a restart, that the guidance went out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuideFrom {
    User,
    Assistant { bot_id: i32, op_id: String },
}

/// How a guidance reached the agent — the board words its confirmation from
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideDelivery {
    /// Injected into the running turn: the agent has it now.
    Steered,
    /// Sent as a new turn on the session — the running one stopped for it, or
    /// none was running.
    NewTurn,
}

impl GuideDelivery {
    fn as_str(self) -> &'static str {
        match self {
            Self::Steered => "steered",
            Self::NewTurn => "new_turn",
        }
    }
}

/// What the turn-end pass did with the guidance a connection owed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GuidePass {
    /// Sent as the next prompt: the generation runs on.
    Sent,
    /// Nothing was owed, or the turn's end settles the run as it always would.
    NotOwed,
    /// The turn was stopped for guidance that then could not go out. It was
    /// not the user stopping the task, so the run settles as a turn that
    /// ended — into review, where the guidance can follow it up.
    Dropped,
}

/// The answer a waiting guidance gets from the turn-end pass.
type GuideOutcome = Result<(), String>;

/// One guidance waiting for the turn's end, and the request that waits on it.
#[derive(Debug)]
pub(super) struct PendingGuide {
    id: u64,
    text: String,
    attachments: Vec<PromptInputBlock>,
    /// The one-shot handle its steer's admission left when the steer was
    /// rerouted (extensions on, plan §7.3): the turn-end send supersedes it.
    handle: Option<PromptHandle>,
    done: Option<oneshot::Sender<GuideOutcome>>,
}

impl PendingGuide {
    fn resolve(&mut self, outcome: GuideOutcome) {
        if let Some(done) = self.done.take() {
            let _ = done.send(outcome);
        }
    }
}

/// A connection's guidance between the user sending it and its turn ending.
/// Kept behind its own mutex (see the module docs).
#[derive(Debug, Default)]
pub(super) struct GuideSlot {
    /// In the order the user sent them.
    pending: Vec<PendingGuide>,
    /// The running turn was stopped for guidance: its `cancelled` end is the
    /// guidance's, not the task's — even when the guidance that stopped it
    /// was taken back meanwhile. Cleared by the turn-end pass.
    interrupt: bool,
    /// The turn's end has been handled and nothing reopened it (no follow-up
    /// prompt went out): no later turn end of this generation will look here
    /// again, so registering now would strand the guidance.
    pub(super) closed: bool,
}

/// Opens the prompt a guidance is sent in — and, as the `round` marker's
/// head, labels that turn in the task's transcript.
const GUIDE_PROMPT_HEAD: &str =
    "The user sent guidance while you were working on this task — take it into account and carry on:";

/// How long a guidance carrying an image waits for the agent to say what a
/// prompt may carry. The run is live, so its handshake normally landed long
/// ago; this only covers one still starting up.
const GUIDE_CAPABILITY_WAIT: Duration = Duration::from_secs(5);

pub const NOT_RUNNING: &str = "the task is not running — guidance only reaches a running task";

pub const TURN_ENDED: &str =
    "the agent has just finished its turn and the task is settling — guidance no longer reaches it";

pub const HELD_BUSY: &str =
    "the agent is in a turn of its own on the held session — try again once it finishes";

/// Opens the answer of a guidance whose turn ended some other way than for
/// it (refused, failed) before it went out: the run settles as that end.
pub const TURN_ENDED_UNSENT: &str = "the agent's turn ended (";

pub const OTHER_RUN: &str =
    "the task has started a new run since this guidance was written — confirm it is meant for this run";

pub const NOT_STOPPED: &str =
    "the agent did not stop its turn in time — the guidance was not sent; try again";

/// How long the turn-end pass waits for the task lock (see its use).
const TASK_LOCK_WAIT: Duration = Duration::from_secs(2);

/// How long a follow-up prompt after a turn that ended on its own waits for
/// the lifecycle worker to record that end on the conversation row. That
/// write is unconditional: landing after the prompt's own `InProgress`, it
/// would leave a running session marked as awaiting review — and keep it so
/// once the session goes.
#[cfg(not(test))]
const LIFECYCLE_WRITE_WAIT: Duration = Duration::from_secs(2);
#[cfg(test)]
const LIFECYCLE_WRITE_WAIT: Duration = Duration::from_millis(50);

/// How long a guidance waits for the turn it stopped to end and for itself to
/// go out as the next one. An agent normally answers a cancel at once; one
/// still busy after this gets its guidance back, unsent.
#[cfg(not(test))]
const GUIDE_TURN_WAIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const GUIDE_TURN_WAIT: Duration = Duration::from_millis(600);

/// How often a waiting guidance looks at its turn (see [`TaskEngine::guide`]).
const GUIDE_POLL: Duration = Duration::from_millis(50);

static NEXT_GUIDE_ID: AtomicU64 = AtomicU64::new(1);

impl TaskEngine {
    /// Send guidance to task `task_id`'s running agent (see the module docs).
    /// `attachments` are out-of-band prompt blocks (images, pasted bytes) that
    /// ride beside `text`, as on a follow-up. `expect_run_seq`: the run the
    /// user wrote it for — a task run again since is refused rather than
    /// guided with words meant for an earlier run (`None`: the live one).
    pub async fn guide(
        self: &Arc<Self>,
        task_id: i32,
        text: String,
        attachments: Vec<serde_json::Value>,
        expect_run_seq: Option<i32>,
    ) -> Result<GuideDelivery, String> {
        self.guide_from(task_id, text, attachments, expect_run_seq, GuideFrom::User)
            .await
    }

    /// [`Self::guide`], sent by `from`.
    pub async fn guide_from(
        self: &Arc<Self>,
        task_id: i32,
        text: String,
        attachments: Vec<serde_json::Value>,
        expect_run_seq: Option<i32>,
        from: GuideFrom,
    ) -> Result<GuideDelivery, String> {
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err("guidance is required".to_string());
        }
        let task = work_task_service::get_model(&self.db.conn, task_id)
            .await
            .map_err(|e| e.to_string())?;
        if !matches!(
            task.status,
            WorkTaskStatus::Running | WorkTaskStatus::AwaitingInput
        ) {
            return Err(NOT_RUNNING.to_string());
        }
        let run_seq = task.run_seq;
        if expect_run_seq.is_some_and(|seq| seq != run_seq) {
            return Err(OTHER_RUN.to_string());
        }
        let conn_id = {
            self.index
                .lock()
                .await
                .iter()
                .find(|(_, (tid, seq))| *tid == task_id && *seq == run_seq)
                .map(|(conn_id, _)| conn_id.clone())
        }
        .ok_or_else(|| NOT_RUNNING.to_string())?;
        let state = self
            .manager
            .get_state(&conn_id)
            .await
            .ok_or_else(|| NOT_RUNNING.to_string())?;

        let mut attachments = attachment_blocks(&attachments, task_id);
        if attachments.iter().any(carries_image) {
            if let Some(caps) = self
                .manager
                .wait_for_prompt_capabilities(&conn_id, GUIDE_CAPABILITY_WAIT)
                .await
            {
                reencode_images(&mut attachments, &caps);
            }
        }

        // The steer carries the whole draft only when there is more than the
        // text; a text-only one stays the plain note it has always been.
        // Longer than a steer may carry: it goes as a new turn, whole.
        // Nor does a turn that waits for its connection take one.
        let steerable =
            text.chars().count() <= MAX_FEEDBACK_CHARS && !self.stop_rests(Some(&task)).await;
        let wire = (!attachments.is_empty()).then(|| {
            std::iter::once(PromptInputBlock::Text { text: text.clone() })
                .chain(attachments.iter().cloned())
                .collect::<Vec<_>>()
        });

        // Held from here to the steer or the registration below (see the
        // module docs).
        let slot_arc = self.open_slot(&conn_id, task_id, run_seq).await?;
        let mut slot = slot_arc.lock().await;
        if slot.closed {
            // The turn's end was handled. Only a run held for its agent's
            // background work still has a next turn to give.
            let delivery = self
                .guide_held_run(
                    &conn_id,
                    &mut slot,
                    &state,
                    task_id,
                    run_seq,
                    &text,
                    &attachments,
                    wire,
                    steerable,
                )
                .await?;
            drop(slot);
            self.record_guide(task_id, run_seq, &text, attachments.len(), delivery, &from)
                .await;
            return Ok(delivery);
        }

        // The steer's admission handle when the steer was rerouted: the new
        // turn below supersedes it (plan §7.3).
        let mut rerouted_handle = None;
        if steerable
            && state
                .read()
                .await
                .native_steering
                .is_some_and(crate::acp::feedback::NativeSteering::confirms_on_send)
        {
            match self
                .manager
                .submit_feedback_for_turn(&conn_id, text.clone(), wire, None, PromptSource::task())
                .await
            {
                Ok(FeedbackSubmitOutcome::Submitted { item })
                    if item.status == FeedbackStatus::Delivered =>
                {
                    drop(slot);
                    let delivery = GuideDelivery::Steered;
                    self.record_guide(task_id, run_seq, &text, attachments.len(), delivery, &from)
                        .await;
                    return Ok(delivery);
                }
                // No turn to steer into right now (one not started yet, one
                // just ended, a permission card the agent would drop the note
                // on), or the session lost the channel since it was read: a
                // new turn, below. (A note left on the pull channel by that
                // last race is the agent's to read as well.)
                Ok(FeedbackSubmitOutcome::Rerouted(reroute)) => rerouted_handle = reroute.handle,
                Ok(FeedbackSubmitOutcome::Submitted { .. })
                | Err(AcpError::FeedbackDisabled | AcpError::NoActiveTurn) => {}
                // An extension refused it: nothing went anywhere.
                Ok(FeedbackSubmitOutcome::Denied(denial)) => {
                    return Err(AcpError::PromptDenied(denial.reason).to_string())
                }
                Err(AcpError::InvalidFeedback(why)) => return Err(why),
                Err(e) => return Err(e.to_string()),
            }
        }

        // As a new turn. What is registered here needs a turn end still to
        // come on this connection; a cancel's teardown drops the `index` entry
        // before the slot, which would leave this one detached.
        if self.index.lock().await.get(&conn_id).copied() != Some((task_id, run_seq)) {
            if let Some(handle) = rerouted_handle {
                prompt_admission::release_prompt_handles(&[handle]);
            }
            return Err(NOT_RUNNING.to_string());
        }
        let id = NEXT_GUIDE_ID.fetch_add(1, Ordering::Relaxed);
        let (done, answer) = oneshot::channel();
        slot.pending.push(PendingGuide {
            id,
            text: text.clone(),
            attachments: attachments.clone(),
            handle: rerouted_handle,
            done: Some(done),
        });
        let mut stopped = None;
        if let Err(e) = self
            .stop_turn_for(&conn_id, &state, &mut slot, &mut stopped)
            .await
        {
            withdraw(&mut slot, id);
            return Err(e);
        }
        drop(slot);

        self.await_guide_turn(
            &slot_arc, &state, &conn_id, task_id, run_seq, id, answer, stopped,
        )
        .await?;
        let delivery = GuideDelivery::NewTurn;
        self.record_guide(task_id, run_seq, &text, attachments.len(), delivery, &from)
            .await;
        Ok(delivery)
    }

    /// Stop the turn running on `conn_id`, unless it is the one already
    /// stopped (`stopped` holds the turn count it was stopped at), and mark
    /// the slot so that turn's end is read as the guidance's. No turn
    /// running — the last one ended and its end is still to be handled, or
    /// the run's first prompt has not gone out yet — leaves it be.
    async fn stop_turn_for(
        &self,
        conn_id: &str,
        state: &Arc<tokio::sync::RwLock<crate::acp::session_state::SessionState>>,
        slot: &mut GuideSlot,
        stopped: &mut Option<u64>,
    ) -> Result<(), String> {
        let (in_flight, turn) = {
            let s = state.read().await;
            (s.turn_in_flight, s.turns_completed)
        };
        if !in_flight || *stopped == Some(turn) {
            return Ok(());
        }
        self.manager
            .interrupt_turn(conn_id)
            .await
            .map_err(|e| e.to_string())?;
        slot.interrupt = true;
        *stopped = Some(turn);
        Ok(())
    }

    /// Wait for guidance `id`'s turn-end pass: `Ok` once it went out as the
    /// next prompt. While it waits it keeps its turn stopped — a turn that
    /// started meanwhile (the run's first prompt, say) is stopped too — and it
    /// takes itself back, unsent, when the run lets the connection go or the
    /// agent does not stop in time ([`GUIDE_TURN_WAIT`]). The pass resolves
    /// what it took before it lets the slot go, so the slot tells which of the
    /// two happened.
    #[allow(clippy::too_many_arguments)]
    async fn await_guide_turn(
        &self,
        slot: &Arc<Mutex<GuideSlot>>,
        state: &Arc<tokio::sync::RwLock<crate::acp::session_state::SessionState>>,
        conn_id: &str,
        task_id: i32,
        run_seq: i32,
        id: u64,
        mut answer: oneshot::Receiver<GuideOutcome>,
        mut stopped: Option<u64>,
    ) -> GuideOutcome {
        let deadline = tokio::time::Instant::now() + GUIDE_TURN_WAIT;
        loop {
            match tokio::time::timeout(GUIDE_POLL, &mut answer).await {
                Ok(Ok(outcome)) => return outcome,
                Ok(Err(_)) => return Err(NOT_RUNNING.to_string()),
                Err(_) => {}
            }
            let mut slot = slot.lock().await;
            if !slot.pending.iter().any(|g| g.id == id) {
                drop(slot);
                return answer
                    .try_recv()
                    .unwrap_or_else(|_| Err(NOT_RUNNING.to_string()));
            }
            if self.index.lock().await.get(conn_id).copied() != Some((task_id, run_seq)) {
                withdraw(&mut slot, id);
                return Err(NOT_RUNNING.to_string());
            }
            if tokio::time::Instant::now() >= deadline {
                withdraw(&mut slot, id);
                return Err(NOT_STOPPED.to_string());
            }
            if let Err(e) = self
                .stop_turn_for(conn_id, state, &mut slot, &mut stopped)
                .await
            {
                withdraw(&mut slot, id);
                return Err(e);
            }
        }
    }

    /// Guidance for a run whose turn's end was handled. One held for its
    /// agent's background work takes it as its next turn, now: the send goes
    /// out with the hold marked (its waiter does not settle meanwhile), and
    /// one that went out takes the hold away — from there the run's next turn
    /// end is handled like any other round's — while one that did not leaves
    /// the hold as it was. With a turn already going on the held session (one
    /// the agent started to read its work's results, a prompt sent there), it
    /// is steered into that turn where the agent can take it. Any other run is
    /// settling, and refused. Called with the connection's slot held: no
    /// turn-end pass runs meanwhile, and a turn end arriving during the send
    /// waits for it (`await_guide_send`). Lock order slot → task lock → holds.
    #[allow(clippy::too_many_arguments)]
    async fn guide_held_run(
        self: &Arc<Self>,
        conn_id: &str,
        slot: &mut GuideSlot,
        state: &Arc<tokio::sync::RwLock<crate::acp::session_state::SessionState>>,
        task_id: i32,
        run_seq: i32,
        text: &str,
        attachments: &[PromptInputBlock],
        wire: Option<Vec<PromptInputBlock>>,
        steerable: bool,
    ) -> Result<GuideDelivery, String> {
        // Fenced off from a cancel like the pass (see there): a cancel's
        // teardown takes this lock before it takes the hold.
        let task_lock = self.task_lock(task_id).await;
        let Ok(_task_guard) = tokio::time::timeout(TASK_LOCK_WAIT, task_lock.lock()).await else {
            return Err(TURN_ENDED.to_string());
        };
        let task = work_task_service::get_model(&self.db.conn, task_id)
            .await
            .map_err(|e| e.to_string())?;
        if task.run_seq != run_seq
            || !matches!(
                task.status,
                WorkTaskStatus::Running | WorkTaskStatus::AwaitingInput
            )
        {
            return Err(NOT_RUNNING.to_string());
        }
        // This run's hold, its wait still on: not settling, and not stopped —
        // a stop asked for the settle its waiter is about to make.
        let held = |hold: Option<&TurnEndHold>| {
            hold.is_some_and(|h| {
                h.task_id == task_id
                    && h.run_seq == run_seq
                    && !h.settling
                    && !h.stop.is_cancelled()
            })
        };
        let busy = |s: &crate::acp::session_state::SessionState| {
            s.turn_in_flight || s.agent_initiated_turn
        };
        let (busy_now, native) = {
            let s = state.read().await;
            (
                busy(&s),
                s.native_steering
                    .is_some_and(crate::acp::feedback::NativeSteering::confirms_on_send),
            )
        };
        if busy_now {
            if !held(self.holds.lock().await.get(conn_id)) {
                return Err(TURN_ENDED.to_string());
            }
            if native && steerable {
                match self
                    .manager
                    .submit_feedback_for_turn(
                        conn_id,
                        text.to_string(),
                        wire,
                        None,
                        PromptSource::task(),
                    )
                    .await
                {
                    Ok(FeedbackSubmitOutcome::Submitted { item })
                        if item.status == FeedbackStatus::Delivered =>
                    {
                        return Ok(GuideDelivery::Steered);
                    }
                    // Refused as busy below; nothing will send its handle.
                    Ok(FeedbackSubmitOutcome::Rerouted(reroute)) => {
                        if let Some(handle) = reroute.handle {
                            prompt_admission::release_prompt_handles(&[handle]);
                        }
                    }
                    Ok(FeedbackSubmitOutcome::Submitted { .. })
                    | Err(AcpError::FeedbackDisabled | AcpError::NoActiveTurn) => {}
                    Ok(FeedbackSubmitOutcome::Denied(denial)) => {
                        return Err(AcpError::PromptDenied(denial.reason).to_string())
                    }
                    Err(AcpError::InvalidFeedback(why)) => return Err(why),
                    Err(e) => return Err(e.to_string()),
                }
            }
            return Err(HELD_BUSY.to_string());
        }
        let baseline = self.snapshot_diff_stats(task_id).await;
        // Marked for the send (see `run_hold`). This runs detached from its
        // caller (`work_task_guide_core`), so the mark is always taken off —
        // with the hold, or alone.
        let (hold_id, since, held_summary) = {
            let mut holds = self.holds.lock().await;
            if busy(&*state.read().await) {
                return Err(HELD_BUSY.to_string());
            }
            match holds.get_mut(conn_id) {
                Some(hold) if held(Some(&*hold)) => {
                    hold.guiding += 1;
                    (hold.id, hold.since, hold.summary.clone())
                }
                _ => return Err(TURN_ENDED.to_string()),
            }
        };
        let sent = self
            .send_to_held_run(
                conn_id,
                &task,
                text,
                attachments,
                baseline,
                since,
                held_summary,
            )
            .await;
        let hold = {
            let mut holds = self.holds.lock().await;
            let ours = match holds.get_mut(conn_id) {
                Some(hold) if hold.id == hold_id => {
                    hold.guiding = hold.guiding.saturating_sub(1);
                    true
                }
                _ => false,
            };
            if ours && sent.is_ok() {
                holds.remove(conn_id)
            } else {
                None
            }
        };
        sent?;
        // Taken away: its waiter, finding it gone, leaves the generation
        // alone, as it does for a cancel.
        if let Some(hold) = hold {
            hold.stop.cancel();
        }
        slot.closed = false;
        self.emit_upsert(task_id);
        Ok(GuideDelivery::NewTurn)
    }

    /// Wait for guidance being sent on `conn_id` right now to be decided (see
    /// [`Self::guide_held_run`], which holds the connection's guide slot for
    /// the whole send).
    pub(super) async fn await_guide_send(&self, conn_id: &str) {
        let slot = self
            .guides
            .lock()
            .await
            .get(conn_id)
            .map(|(_, slot)| slot.clone());
        if let Some(slot) = slot {
            drop(slot.lock().await);
        }
    }

    /// [`Self::guide_held_run`]'s send, while the hold is marked. Everything a
    /// sent turn needs is in place before it goes out, and put back should
    /// nothing go out:
    /// - a verdict a later turn reported is set aside, so the guide turn's
    ///   end reads that turn's own;
    /// - the wait is recorded as ended, so a restart never settles the run
    ///   from the turn before the guidance (`settle_interrupted_holds`); a
    ///   send that fails records the wait again;
    /// - the guide turn's fresh `TurnSignal` (see [`Self::start_guide_turn`]),
    ///   so an error it reports — on the event loop, as soon as it is out —
    ///   is never overwritten.
    #[allow(clippy::too_many_arguments)]
    async fn send_to_held_run(
        &self,
        conn_id: &str,
        task: &crate::db::entities::work_task::Model,
        text: &str,
        attachments: &[PromptInputBlock],
        baseline: Option<(i32, i32, i32)>,
        since: chrono::DateTime<chrono::Utc>,
        held_summary: Option<String>,
    ) -> Result<(), String> {
        let verdict = task.verdict.clone();
        if verdict.is_some()
            && !work_task_service::clear_verdict(&self.db.conn, task.id, task.run_seq)
                .await
                .unwrap_or(false)
        {
            return Err(NOT_RUNNING.to_string());
        }
        let restore_verdict = || async {
            if let Some(verdict) = &verdict {
                let _ = work_task_service::set_verdict(
                    &self.db.conn,
                    task.id,
                    task.run_seq,
                    verdict,
                    task.result_summary.as_deref(),
                )
                .await;
            }
        };
        if let Err(e) = work_task_service::record_event(
            &self.db.conn,
            task.id,
            "background_wait_end",
            "engine",
            Some(serde_json::json!({
                "run_seq": task.run_seq,
                "outcome": "guided",
                "waited_secs": (chrono::Utc::now() - since).num_seconds().max(0),
            })),
        )
        .await
        {
            restore_verdict().await;
            return Err(e.to_string());
        }
        let previous_signal = self.turn_signals.lock().await.insert(
            conn_id.to_string(),
            TurnSignal {
                error: None,
                baselined: true,
                baseline,
            },
        );
        let guide = PendingGuide {
            id: 0,
            text: text.to_string(),
            attachments: attachments.to_vec(),
            handle: None,
            done: None,
        };
        let Err(e) = self
            .send_guides(conn_id, task, vec![guide], verdict.is_some())
            .await
        else {
            return Ok(());
        };
        // The guide's signal goes. The one it displaced goes back where its
        // next reader will look: to a prompt turn running on the session
        // (what a `TurnInProgress` refusal says), which keeps adding to it —
        // else to the hold, as a later turn's end hands it (see
        // `on_held_turn_complete`), since that end may have come and gone
        // during the send, leaving it alone while the hold was marked.
        {
            let busy = matches!(e, AcpError::TurnInProgress);
            let mut holds = self.holds.lock().await;
            let mut signals = self.turn_signals.lock().await;
            signals.remove(conn_id);
            if let Some(previous) = previous_signal {
                match holds.get_mut(conn_id).filter(|_| !busy) {
                    Some(hold) => match hold.signal.as_mut() {
                        Some(held) => held.error = previous.error,
                        None => hold.signal = Some(previous),
                    },
                    None => {
                        signals.insert(conn_id.to_string(), previous);
                    }
                }
            }
        }
        let _ = work_task_service::record_event(
            &self.db.conn,
            task.id,
            "background_wait",
            "engine",
            Some(serde_json::json!({
                "run_seq": task.run_seq,
                "summary": held_summary,
            })),
        )
        .await;
        restore_verdict().await;
        Err(match e {
            AcpError::TurnInProgress => HELD_BUSY.to_string(),
            e => e.to_string(),
        })
    }

    /// The `guide` timeline entry for guidance that reached the agent.
    async fn record_guide(
        &self,
        task_id: i32,
        run_seq: i32,
        text: &str,
        attachments: usize,
        delivery: GuideDelivery,
        from: &GuideFrom,
    ) {
        let mut payload = serde_json::json!({
            "run_seq": run_seq,
            "text": text,
            "delivery": delivery.as_str(),
        });
        if attachments > 0 {
            payload["attachments"] = serde_json::json!(attachments);
        }
        let actor = match from {
            GuideFrom::User => "user",
            GuideFrom::Assistant { bot_id, op_id } => {
                payload["bot_id"] = serde_json::json!(bot_id);
                payload["op_id"] = serde_json::json!(op_id);
                "assistant"
            }
        };
        let _ =
            work_task_service::record_event(&self.db.conn, task_id, "guide", actor, Some(payload))
                .await;
        self.emit_upsert(task_id);
    }

    /// A guide turn went out on `conn_id`: it starts clean — an error the last
    /// turn reported is not this one's, and "did this turn change anything" is
    /// measured from its own prompt, not the round's (edits an earlier turn
    /// made must not pass off a guide turn that failed empty, #538's rule, as
    /// progress).
    async fn start_guide_turn(
        &self,
        conn_id: &str,
        task_id: i32,
        baseline: Option<(i32, i32, i32)>,
    ) {
        self.turn_signals.lock().await.insert(
            conn_id.to_string(),
            TurnSignal {
                error: None,
                baselined: true,
                baseline,
            },
        );
        self.emit_upsert(task_id);
    }

    /// The guide slot of `conn_id` while the run still holds the connection.
    /// Refused once the run let it go: a slot made afresh then would read as
    /// open and keep guidance for a turn end that never comes. (Lock order
    /// guides → index; nothing takes them the other way, and a connection's
    /// slot is only dropped after its `index` entry.)
    ///
    /// A slot belongs to one generation: a continued session hands the same
    /// connection to the next run, which starts with a fresh slot rather than
    /// the last run's closed one.
    ///
    /// Only generation `run_seq` of `task_id`'s — the one the guidance was
    /// written for. Once the connection is another generation's, guidance for
    /// this one has no turn to go to, and must not reach the next run's.
    pub(super) async fn open_slot(
        &self,
        conn_id: &str,
        task_id: i32,
        run_seq: i32,
    ) -> Result<Arc<Mutex<GuideSlot>>, String> {
        let mut guides = self.guides.lock().await;
        if self.index.lock().await.get(conn_id).copied() != Some((task_id, run_seq)) {
            return Err(NOT_RUNNING.to_string());
        }
        Ok(slot_of(&mut guides, conn_id, run_seq))
    }

    /// The turn on `conn_id` ended: send the guidance waiting for it as the
    /// next prompt on the same session (see [`GuidePass`]).
    ///
    /// A turn that ended normally carries on, and so does one stopped for the
    /// guidance. Any other end — refused, failed, or stopped with no guidance
    /// asking — settles the run as it would have; what it owed goes back to
    /// the requests waiting on it, unsent.
    pub(super) async fn deliver_guides_at_turn_end(
        &self,
        conn_id: &str,
        task_id: i32,
        run_seq: i32,
        stop_reason: &str,
    ) -> GuidePass {
        let slot = {
            let mut guides = self.guides.lock().await;
            // A later generation took the connection over: its slot is not
            // this turn's to close.
            if guides.get(conn_id).is_some_and(|(seq, _)| *seq > run_seq) {
                return GuidePass::NotOwed;
            }
            slot_of(&mut guides, conn_id, run_seq)
        };
        // Held for the whole pass, the send included (see the module docs):
        // guidance arriving meanwhile waits, then steers into the turn this
        // starts, joins it, or is refused when none started.
        let mut slot = slot.lock().await;
        slot.closed = true;
        let ours = std::mem::take(&mut slot.interrupt) && stop_reason == "cancelled";
        let unsent = if ours {
            GuidePass::Dropped
        } else {
            GuidePass::NotOwed
        };
        let mut owed = std::mem::take(&mut slot.pending);
        if owed.is_empty() {
            return unsent;
        }
        let fail = |owed: &mut Vec<PendingGuide>, why: String| {
            for guide in owed.iter_mut() {
                guide.resolve(Err(why.clone()));
            }
        };
        if stop_reason != "end_turn" && !ours {
            tracing::info!(target: "codeg_lib::work_task::engine::guide", 
                "[work_task] task {task_id}: turn ended ({stop_reason}) with {} guidance \
                 unsent; settling",
                owed.len()
            );
            fail(
                &mut owed,
                format!("{TURN_ENDED_UNSENT}{stop_reason}) before the guidance went out"),
            );
            return GuidePass::NotOwed;
        }
        let baseline = self.snapshot_diff_stats(task_id).await;

        // Waited out before the row is read, so the read that decides the
        // send is the last thing ahead of it. A turn stopped for the guidance
        // has no such write coming: the lifecycle worker leaves a cancelled
        // turn alone, and `interrupt_turn` makes none of its own.
        let conversation_id = match work_task_service::get_model(&self.db.conn, task_id).await {
            Ok(task) => task.conversation_id,
            Err(e) => {
                fail(&mut owed, e.to_string());
                return unsent;
            }
        };
        if let (Some(conversation_id), false) = (conversation_id, ours) {
            self.await_turn_status_write(conversation_id).await;
        }
        // Fenced off from a cancel by the task lock its teardown takes before
        // it stops the connection (and that a re-queued launch takes before it
        // reuses it): held from the row read below through the send, so a
        // cancel either landed before the read — nothing is sent — or tears
        // the turn this starts down after it, like any other. Waited on for a
        // bounded time only: this runs on the engine's one event loop. What
        // holds it briefly — the launch finishing its round's bookkeeping
        // after a quick first turn, a teardown — is waited out; what holds it
        // longer is a launch after a cancel, and the guidance has no run left
        // to go to then.
        let task_lock = self.task_lock(task_id).await;
        let Ok(_task_guard) = tokio::time::timeout(TASK_LOCK_WAIT, task_lock.lock()).await else {
            tracing::info!(target: "codeg_lib::work_task::engine::guide", 
                "[work_task] task {task_id}: its run is being torn down; guidance not sent"
            );
            fail(&mut owed, NOT_RUNNING.to_string());
            return unsent;
        };
        let task = match work_task_service::get_model(&self.db.conn, task_id).await {
            Ok(task)
                if task.run_seq == run_seq
                    && matches!(
                        task.status,
                        WorkTaskStatus::Running | WorkTaskStatus::AwaitingInput
                    ) =>
            {
                task
            }
            _ => {
                fail(&mut owed, NOT_RUNNING.to_string());
                return unsent;
            }
        };
        // A verdict the agent already reported predates the guidance: set it
        // aside first, so the new turn's own report (made the moment it can)
        // is never the one cleared. A CAS on this generation still executing.
        let verdict = task.verdict.clone();
        if verdict.is_some()
            && !work_task_service::clear_verdict(&self.db.conn, task_id, run_seq)
                .await
                .unwrap_or(false)
        {
            fail(&mut owed, NOT_RUNNING.to_string());
            return unsent;
        }
        let guides = owed
            .iter()
            .map(|g| PendingGuide {
                id: g.id,
                text: g.text.clone(),
                attachments: g.attachments.clone(),
                handle: g.handle.clone(),
                done: None,
            })
            .collect();
        match self
            .send_guides(conn_id, &task, guides, verdict.is_some())
            .await
        {
            Ok(()) => {
                slot.closed = false;
                self.start_guide_turn(conn_id, task_id, baseline).await;
                for guide in owed.iter_mut() {
                    guide.resolve(Ok(()));
                }
                GuidePass::Sent
            }
            Err(e) => {
                tracing::warn!(target: "codeg_lib::work_task::engine::guide", 
                    "[work_task] task {task_id}: could not send guidance at the turn's end: {e}"
                );
                if let Some(verdict) = verdict {
                    let _ = work_task_service::set_verdict(
                        &self.db.conn,
                        task_id,
                        run_seq,
                        &verdict,
                        task.result_summary.as_deref(),
                    )
                    .await;
                }
                fail(&mut owed, e.to_string());
                unsent
            }
        }
    }

    /// Whether a turn stopped for guidance that then could not go out
    /// ([`GuidePass::Dropped`]) ends the run as a turn that ended — the run
    /// is still this generation's and executing. A user's cancel that landed
    /// meanwhile keeps its `cancelled`: that end is the user's.
    ///
    /// When it does, the conversation row is brought to where an ordinary
    /// `end_turn` leaves it: the lifecycle worker left it as it was for the
    /// `cancelled` end — still running. Written here, where the lifecycle
    /// worker writes an `end_turn`'s, ahead of the settle that disconnects
    /// the session; and only for this run's conversation. (A board cancel
    /// racing it ends like one racing an ordinary turn's end.)
    pub(super) async fn dropped_guide_ends_turn(&self, task_id: i32, run_seq: i32) -> bool {
        let Ok(task) = work_task_service::get_model(&self.db.conn, task_id).await else {
            return false;
        };
        if task.run_seq != run_seq
            || !matches!(
                task.status,
                WorkTaskStatus::Running | WorkTaskStatus::AwaitingInput
            )
        {
            return false;
        }
        if let Some(conversation_id) = task.conversation_id {
            let _ = conversation_service::update_status_if(
                &self.db.conn,
                conversation_id,
                ConversationStatus::InProgress,
                ConversationStatus::PendingReview,
            )
            .await;
        }
        true
    }

    /// Let the lifecycle worker record the turn that just ended on
    /// `conversation_id` before a follow-up prompt marks it `InProgress` (see
    /// [`LIFECYCLE_WRITE_WAIT`]). Bounded: a worker that is far behind — or a
    /// row it does not write — costs the wait, never the delivery.
    async fn await_turn_status_write(&self, conversation_id: i32) {
        let deadline = tokio::time::Instant::now() + LIFECYCLE_WRITE_WAIT;
        while self.conversation_status(conversation_id).await
            == Some(ConversationStatus::InProgress)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Send `guides` to the agent as one prompt on the task's session, marked
    /// on the timeline as a `guide` round. `verdict_set_aside`: the agent had
    /// already reported the task, so it is told that report no longer stands.
    async fn send_guides(
        &self,
        conn_id: &str,
        task: &crate::db::entities::work_task::Model,
        guides: Vec<PendingGuide>,
        verdict_set_aside: bool,
    ) -> Result<(), AcpError> {
        // The guide turn takes the place of the steers that were rerouted
        // into it (plan §7.3): their admissions are released, not resent.
        let superseded: Vec<PromptHandle> =
            guides.iter().filter_map(|g| g.handle.clone()).collect();
        let blocks = guide_prompt(guides, verdict_set_aside);
        let head = prompt_head(&blocks);
        self.manager
            .send_prompt_linked_with_message_id(
                &self.db,
                conn_id,
                blocks,
                // The folder the session runs in — the worktree's, as at
                // launch; a linked conversation needs one named.
                task.worktree_folder_id.or(Some(task.folder_id)),
                task.conversation_id,
                None,
                None,
                PromptSource::task().superseding(superseded),
            )
            .await
            .and_then(PromptSendOutcome::into_result)?;
        let _ = work_task_service::record_event(
            &self.db.conn,
            task.id,
            "round",
            "engine",
            Some(serde_json::json!({
                "kind": "guide",
                "run_seq": task.run_seq,
                "prompt_head": head,
            })),
        )
        .await;
        Ok(())
    }

    /// Guidance for a task whose run ended and that waits to run again (to do,
    /// or queued): kept as a note the next run is given, after the note the
    /// task was re-queued or retried with. Refused once that run is starting —
    /// its prompt may already be composed.
    pub async fn add_run_note(
        &self,
        task_id: i32,
        text: String,
        attachments: Vec<serde_json::Value>,
    ) -> Result<(), String> {
        self.add_run_note_with_op(task_id, text, attachments, None)
            .await
    }

    /// [`Self::add_run_note`] for an assistant's ledger operation `op_id`,
    /// written into the note's record in the same transaction.
    pub async fn add_run_note_with_op(
        &self,
        task_id: i32,
        text: String,
        attachments: Vec<serde_json::Value>,
        op_id: Option<String>,
    ) -> Result<(), String> {
        let text = text.trim().to_string();
        if text.is_empty() && attachments.is_empty() {
            return Err("a note is required".to_string());
        }
        let added = work_task_service::add_run_note_with_op(
            &self.db.conn,
            task_id,
            &text,
            &attachments,
            op_id.as_deref(),
        )
        .await
        .map_err(|e| e.to_string())?;
        if !added {
            return Err("the task is no longer waiting to run".to_string());
        }
        self.emit_upsert(task_id);
        Ok(())
    }
}

/// Take guidance `id` back off the slot, unsent. A turn it stopped stays
/// marked as stopped for guidance (see [`GuideSlot::interrupt`]).
fn withdraw(slot: &mut GuideSlot, id: u64) {
    slot.pending.retain(|g| g.id != id);
}

/// The guide slot generation `run_seq` has on `conn_id` — made fresh when the
/// connection has none, or only an earlier generation's.
fn slot_of(
    guides: &mut HashMap<String, (i32, Arc<Mutex<GuideSlot>>)>,
    conn_id: &str,
    run_seq: i32,
) -> Arc<Mutex<GuideSlot>> {
    match guides.get(conn_id) {
        Some((seq, slot)) if *seq == run_seq => slot.clone(),
        _ => {
            let slot = Arc::new(Mutex::new(GuideSlot::default()));
            guides.insert(conn_id.to_string(), (run_seq, slot.clone()));
            slot
        }
    }
}

/// The prompt guidance is sent in: one text block carrying every guidance in
/// the order the user sent them, then their attachments.
fn guide_prompt(guides: Vec<PendingGuide>, verdict_set_aside: bool) -> Vec<PromptInputBlock> {
    let mut text = String::from(GUIDE_PROMPT_HEAD);
    let mut attachments = Vec::new();
    for (i, guide) in guides.into_iter().enumerate() {
        text.push_str(if i == 0 { "\n\n" } else { "\n\n---\n\n" });
        text.push_str(&guide.text);
        attachments.extend(guide.attachments);
    }
    if verdict_set_aside {
        text.push_str(
            "\n\nYour earlier `task_complete` report no longer stands — report again with \
             `task_complete` when you are done.",
        );
    }
    std::iter::once(PromptInputBlock::Text { text })
        .chain(attachments)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(text: &str, attachments: Vec<PromptInputBlock>) -> PendingGuide {
        PendingGuide {
            id: 0,
            text: text.into(),
            attachments,
            handle: None,
            done: None,
        }
    }

    #[test]
    fn a_guide_prompt_keeps_the_order_and_appends_the_attachments() {
        let image = PromptInputBlock::Image {
            data: "AAAA".into(),
            mime_type: "image/png".into(),
            uri: None,
        };
        let blocks = guide_prompt(
            vec![
                pending("use the v2 API", vec![image.clone()]),
                pending("and keep the old route", Vec::new()),
            ],
            false,
        );
        assert_eq!(blocks.len(), 2);
        let PromptInputBlock::Text { text } = &blocks[0] else {
            panic!("text first");
        };
        assert!(text.starts_with(GUIDE_PROMPT_HEAD));
        let first = text.find("use the v2 API").expect("first guidance");
        let second = text
            .find("and keep the old route")
            .expect("second guidance");
        assert!(first < second);
        assert!(!text.contains("task_complete"));
        assert_eq!(blocks[1], image);

        let blocks = guide_prompt(vec![pending("x", Vec::new())], true);
        let PromptInputBlock::Text { text } = &blocks[0] else {
            panic!("text first");
        };
        assert!(text.contains("task_complete"));
    }
}
