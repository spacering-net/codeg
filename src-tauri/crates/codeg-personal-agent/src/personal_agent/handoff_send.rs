//! Additions reach the work: what was added to a dispatch's bundle after
//! the version its work has is sent to it, in the engine's tick — as a new
//! round when the work is free to take one (a task in review, or failed; a
//! conversation between rounds), as guidance at once when it runs
//! (`guide`), and once it starts when it waits to.
//!
//! A guidance's word is its own: it reached the running work, or it did not
//! — and one refused because the work moved under it is tried again by the
//! work's new state.
//!
//! A send is a follow-up in the ledger, as codeg's own step. Whether it
//! reached the work is read where it is known: a conversation's from the
//! ledger (the executor's answer to the prompt commits it); a board task's
//! from the run it started (its follow-up is committed when it is queued,
//! which says nothing about the prompt): that run ending in review, merging
//! or done delivered it. A version that did not reach the work — not sent,
//! not known to be, turned down by the executor, or its run failed — is not
//! sent again by itself: the assistant is told once, and the next addition
//! carries it again.

use std::sync::Arc;

use serde_json::json;

use super::dispatch::FollowupReach;
use super::engine::PersonalAgentEngine;
use super::ledger::{self, FollowupCall, FollowupDelivery, OpOutcome, SendTarget};
use crate::db::entities::personal_agent_action::ActionState;
use crate::db::entities::personal_agent_dispatch::{self as dispatch_entity, DispatchMode, DispatchState};
use crate::db::entities::work_task::WorkTaskStatus;
use crate::db::service::personal_agent_handoff_service::{self as hsvc, AppendOutcome, AppendRefusal, NewSource, Settle};
use crate::db::service::personal_agent_service as svc;
use crate::db::service::personal_agent_service::{LedgerSlot, Ledgered, NewEvent, NewOp};
use crate::models::personal_agent::PersonalAgentChange;

impl PersonalAgentEngine {
    /// Add `sources` to dispatch `d`'s bundle, the rounds of acceptance it
    /// makes stale refreshed, and set the addition going. The version it
    /// is at now.
    pub(super) async fn append_handoff(
        self: &Arc<Self>,
        d: &dispatch_entity::Model,
        sources: &[NewSource],
    ) -> Result<i32, String> {
        let out = hsvc::append_sources(&self.db.conn, d.id, sources)
            .await
            .map_err(|e| e.to_string())?;
        match out {
            AppendOutcome::Appended { version, staled } => {
                tracing::info!(target: "codeg_lib::personal_agent::handoff_send", 
                    "pa.handoff: dispatch d{} at version {version} ({} sources added)",
                    d.id,
                    sources.len()
                );
                for r in &staled {
                    self.refresh_acceptance_card(r).await;
                }
                self.emit(PersonalAgentChange::Dispatch { id: d.id });
                self.refresh_dispatch_card(d.id).await;
                let engine = self.clone();
                tokio::spawn(async move { engine.handoff_tick().await });
                Ok(version)
            }
            AppendOutcome::Unchanged { version } => Ok(version),
            AppendOutcome::Refused(why) => {
                tracing::info!(target: "codeg_lib::personal_agent::handoff_send", "pa.handoff: addition to dispatch d{} refused: {why:?}", d.id);
                Err(refusal_text(d.id, why))
            }
        }
    }

    /// One pass over this assistant's dispatches with additions: settle the
    /// sends under way, send what the work does not have yet. Run off the
    /// engine's loop (a send can resume a session); a pass already under way
    /// takes up what this one would.
    pub(super) async fn handoff_tick(self: &Arc<Self>) {
        let Ok(_one) = self.handoff_lock.try_lock() else {
            return;
        };
        let bot = self.bot().await;
        let Ok(pending) = hsvc::with_additions(&self.db.conn, bot).await else {
            return;
        };
        for d in pending {
            if d.sending_op.is_some() {
                Box::pin(self.settle_handoff_send(&d)).await;
                continue;
            }
            let guide = match self.addition_route(&d).await {
                AdditionRoute::Round => false,
                AdditionRoute::Guide => true,
                AdditionRoute::Wait => continue,
            };
            if let Err(e) = Box::pin(self.deliver_additions(&d, guide)).await {
                tracing::info!(target: "codeg_lib::personal_agent::handoff_send", "pa.handoff: dispatch d{}: additions not sent: {e}", d.id);
            }
        }
    }

    /// How dispatch `d`'s additions reach its work now (see
    /// [`AdditionRoute`]) — each version tried once.
    async fn addition_route(&self, d: &dispatch_entity::Model) -> AdditionRoute {
        if d.bundle_version.is_some() && d.bundle_version == d.send_failed_version {
            return AdditionRoute::Wait;
        }
        match d.mode {
            DispatchMode::Task => {
                let Some(task_id) = d.work_task_id else {
                    return AdditionRoute::Wait;
                };
                let Ok(task) =
                    crate::db::service::work_task_service::get_model(&self.db.conn, task_id).await
                else {
                    return AdditionRoute::Wait;
                };
                match task.status {
                    // Landed meanwhile (a send tried again found it so): the
                    // round's refusal tells the assistant, once.
                    WorkTaskStatus::Review
                    | WorkTaskStatus::Failed
                    | WorkTaskStatus::Merging
                    | WorkTaskStatus::Done => AdditionRoute::Round,
                    WorkTaskStatus::Running | WorkTaskStatus::AwaitingInput => AdditionRoute::Guide,
                    _ => AdditionRoute::Wait,
                }
            }
            DispatchMode::Session | DispatchMode::Chat
                if matches!(d.state, DispatchState::Running | DispatchState::WaitingInput)
                    && d.connection_id.is_some() =>
            {
                AdditionRoute::Guide
            }
            _ if self.free_for_additions(d).await => AdditionRoute::Round,
            _ => AdditionRoute::Wait,
        }
    }

    /// Whether conversation dispatch `d` can take an addition as a new
    /// round now: between rounds with its session idle and a session slot
    /// free (so the send goes out now, judged whole or as an addition by the
    /// connection it finds).
    async fn free_for_additions(&self, d: &dispatch_entity::Model) -> bool {
        match d.mode {
            DispatchMode::Task => {
                let Some(task_id) = d.work_task_id else {
                    return false;
                };
                let Ok(task) =
                    crate::db::service::work_task_service::get_model(&self.db.conn, task_id).await
                else {
                    return false;
                };
                matches!(task.status, WorkTaskStatus::Review | WorkTaskStatus::Failed)
            }
            DispatchMode::Session | DispatchMode::Chat => {
                let Some(conversation_id) = d.conversation_id else {
                    return false;
                };
                if !matches!(
                    d.state,
                    DispatchState::Completed | DispatchState::Failed | DispatchState::Interrupted
                ) {
                    return false;
                }
                let limit = match self.agent_row().await {
                    Some(row) => super::engine::settings_of(&row).dispatch_concurrency,
                    None => crate::models::personal_agent::DEFAULT_DISPATCH_CONCURRENCY,
                };
                let active =
                    svc::count_active_conversation_dispatches(&self.db.conn, self.bot().await)
                        .await
                        .unwrap_or(u64::MAX);
                if limit > 0 && active >= u64::from(limit) {
                    return false;
                }
                // The owner at work in it: not now.
                let conn = match d.connection_id.clone() {
                    Some(c) => Some(c),
                    None => self.manager.find_connection_by_conversation_id(conversation_id).await,
                };
                if let Some(c) = conn {
                    if let Some(state) = self.manager.get_state(&c).await {
                        let s = state.read().await;
                        if s.turn_in_flight
                            || s.pending_permission.is_some()
                            || s.pending_question.is_some()
                            || s.pending_plan_approval.is_some()
                        {
                            return false;
                        }
                    }
                }
                true
            }
        }
    }

    /// Send what dispatch `d`'s bundle gained after the version its work
    /// has, with its attachments: a follow-up as codeg's own step. The
    /// tool's checks on a follow-up's text are the tool's: none here.
    /// `guide`: the work runs, and the send goes as guidance — off the tick,
    /// which it would hold up for as long as a stopped turn takes to end.
    pub(super) async fn deliver_additions(
        self: &Arc<Self>,
        d: &dispatch_entity::Model,
        guide: bool,
    ) -> Result<(), String> {
        let from = d.delivered_version.unwrap_or(1);
        let to = d.bundle_version.unwrap_or(1);
        if to <= from {
            return Ok(());
        }
        let sources = self.bundle_of(d).await;
        let names = self.author_names(&sources).await;
        let header = super::handoff::Header::dispatch(d.id, None);
        // A conversation with no live connection is resumed for it, and an
        // agent that cannot load its session starts a new one: it gets the
        // whole bundle (what it has seen already it knows by its labels).
        let whole = match (d.mode, d.conversation_id) {
            (DispatchMode::Task, _) | (_, None) => false,
            (_, Some(c)) => self.manager.find_connection_by_conversation_id(c).await.is_none(),
        };
        let (message, blocks) = if whole {
            let (mut text, blocks) = self.render_dispatch(d, to).await;
            if let Some(answers) = self.owner_answers(d.id).await {
                text.push_str("\n\n");
                text.push_str(&answers);
            }
            (text, blocks)
        } else {
            (
                super::handoff::render_delta(&header, &sources, from, to, &names),
                super::handoff::attachments(&sources, Some(from), to),
            )
        };
        let (intent, run_seq) = match d.mode {
            DispatchMode::Task => {
                let task_id = d.work_task_id.ok_or("this dispatch has no task yet")?;
                let task = crate::db::service::work_task_service::get_model(&self.db.conn, task_id)
                    .await
                    .map_err(|e| e.to_string())?;
                let intent = (task.status == WorkTaskStatus::Review).then(|| "revise".to_string());
                // The run the claim starts — or the one guided.
                (intent, Some(if guide { task.run_seq } else { task.run_seq + 1 }))
            }
            _ => (None, None),
        };
        let own = format!("bot:{}", self.bot().await);
        let call = FollowupCall {
            dispatch_id: d.id,
            message,
            intent,
            asking_batch: None,
            blocks,
            handoff: super::handoff::delta_card(&sources, from, to, &own),
        };
        let op_id = ledger::fresh_op_id();
        // Guidance from the start, and running before the send is published:
        // no look at the send judges it by the task's run before the
        // guidance has its own word.
        let target = serde_json::to_value(SendTarget {
            dispatch_id: d.id,
            task_id: d.work_task_id,
            conversation_id: d.conversation_id,
            delivery: guide.then_some(FollowupDelivery::Guide),
            ..Default::default()
        })
        .map_err(|e| e.to_string())?;
        let op = match svc::begin_op(
            &self.db.conn,
            NewOp {
                bot_id: self.bot().await,
                slot: LedgerSlot::outside(op_id.clone()),
                kind: "followup",
                payload: serde_json::to_value(&call).map_err(|e| e.to_string())?,
                target: Some(target),
                notice_id: None,
            },
        )
        .await
        .map_err(|e| e.to_string())?
        {
            Ledgered::New(op) => op,
            Ledgered::Earlier(_) => return Err("the send's record collided".into()),
        };
        if guide {
            self.set_live(&op_id, true).await;
        }
        if let Err(e) = hsvc::mark_sending(&self.db.conn, d.id, to, &op_id, run_seq).await {
            self.set_live(&op_id, false).await;
            return Err(e.to_string());
        }
        tracing::info!(target: "codeg_lib::personal_agent::handoff_send", "pa.handoff: dispatch d{}: sending versions {from}→{to}", d.id);
        if guide {
            let engine = self.clone();
            let d = d.clone();
            tokio::spawn(async move {
                let sent = Box::pin(engine.run_followup(&d, call, op, FollowupReach::GuideOnly)).await;
                if let Err(e) = sent {
                    engine.send_not_taken(&d, &op_id, &e).await;
                }
            });
            return Ok(());
        }
        match Box::pin(self.run_followup(d, call, op, FollowupReach::Rounds)).await {
            Ok(_) => Ok(()),
            Err(e) => {
                self.send_not_taken(d, &op_id, &e).await;
                Err(e)
            }
        }
    }

    /// Send `op_id` of dispatch `d` was not taken (`why`): its entry settled
    /// so, and the send with it (the ledger's word reaches
    /// `after_handoff_op`); here too, in case it never got that far. Refused
    /// as the work moved: tried again by its new state.
    async fn send_not_taken(&self, d: &dispatch_entity::Model, op_id: &str, why: &str) {
        // Refused before its run marked it (taken over meanwhile, say).
        self.set_live(op_id, false).await;
        let how = if self.send_moved(op_id).await {
            Settle::Again
        } else {
            Settle::Failed
        };
        self.finish_send(d, op_id, how, Some(why)).await;
    }

    /// What follow-up `op_id` recorded of how it went: its target.
    async fn send_target(&self, op_id: &str) -> SendTarget {
        svc::get_op(&self.db.conn, op_id)
            .await
            .ok()
            .flatten()
            .and_then(|op| ledger::parse::<SendTarget>(op.target.as_deref()))
            .unwrap_or_default()
    }

    /// Whether follow-up `op_id` was refused as its work moved under it.
    async fn send_moved(&self, op_id: &str) -> bool {
        self.send_target(op_id).await.moved
    }

    /// Settle dispatch `d`'s send `op_id` as `how`; one that did not reach
    /// the work is told to the assistant (once per version). `why`: what
    /// went wrong, when it is known.
    async fn finish_send(
        &self,
        d: &dispatch_entity::Model,
        op_id: &str,
        how: Settle,
        why: Option<&str>,
    ) {
        if !hsvc::settle_sending(&self.db.conn, d.id, op_id, how)
            .await
            .unwrap_or(false)
        {
            return;
        }
        tracing::info!(target: "codeg_lib::personal_agent::handoff_send", "pa.handoff: dispatch d{}: send {op_id} settled {how:?}", d.id);
        if how == Settle::Failed {
            let version = d.sending_version.or(d.bundle_version).unwrap_or_default();
            let why = why.map(|w| format!(" ({w})")).unwrap_or_default();
            self.tell_handoff(
                d,
                "not_delivered",
                format!(
                    "The additions to dispatch d{} (\"{}\") up to version {version} did not reach \
                     its work{why}. codeg does not send them again by itself: follow it up, or \
                     tell the owner.",
                    d.id, d.title
                ),
            )
            .await;
        }
        self.emit(PersonalAgentChange::Dispatch { id: d.id });
        self.refresh_dispatch_card(d.id).await;
    }

    /// Whether the executor turned send `op_id` down: it got the prompt and
    /// said no, which the ledger counts as received.
    async fn turned_down(&self, op_id: &str) -> bool {
        svc::get_op(&self.db.conn, op_id)
            .await
            .ok()
            .flatten()
            .and_then(|op| op.observed)
            .and_then(|o| serde_json::from_str::<serde_json::Value>(&o).ok())
            .is_some_and(|o| o["via"] == "prompt_rejected")
    }

    /// What the ledger says of follow-up `op_id` is the word on a send of
    /// additions it carries: a conversation's send the executor took
    /// delivered them; one it turned down, not sent, or not known to be did
    /// not; one waiting for a slot waits. A task's committed send is judged
    /// by its run.
    pub(super) async fn after_handoff_op(&self, op_id: &str, outcome: &OpOutcome) {
        let Ok(Some(d)) = hsvc::sending_by(&self.db.conn, op_id).await else {
            return;
        };
        let target = self.send_target(op_id).await;
        let (how, why) = match outcome {
            // A task's round is judged by its run; its guidance, once the
            // board took it (steered in, or sent as the run's next turn — a
            // turn that fails then fails the run, which the assistant hears
            // of), reached it: the next addition may follow at once.
            OpOutcome::Committed
                if d.mode == DispatchMode::Task && target.delivery != Some(FollowupDelivery::Guide) =>
            {
                return
            }
            // Before anything else: the executor got it and said no, which
            // the ledger counts as received.
            OpOutcome::Committed if self.turned_down(op_id).await => {
                (Settle::Failed, Some("the executor turned it down".to_string()))
            }
            OpOutcome::Committed => (Settle::Delivered, None),
            OpOutcome::Pending => return,
            OpOutcome::NotExecuted(_) if target.moved => (Settle::Again, None),
            OpOutcome::NotExecuted(w) | OpOutcome::Unknown(w) => (Settle::Failed, Some(w.clone())),
        };
        self.finish_send(&d, op_id, how, why.as_deref()).await;
    }

    /// Settle the send under way on dispatch `id`, as far as it is known:
    /// before a result of its work is recorded, the version that result was
    /// made on is the one it had.
    pub(super) async fn settle_handoff(&self, id: i32) {
        if let Ok(Some(d)) = svc::get_dispatch(&self.db.conn, id).await {
            if d.sending_op.is_some() {
                Box::pin(self.settle_handoff_send(&d)).await;
            }
        }
    }

    /// Settle dispatch `d`'s send under way: a task's by the run it started,
    /// a conversation's by its ledger entry once that is settled.
    async fn settle_handoff_send(&self, d: &dispatch_entity::Model) {
        let Some(op_id) = d.sending_op.clone() else {
            return;
        };
        // A guidance still on its way (waiting for its turn's end, say): its
        // own word settles it. A round is judged by its run as always.
        let target = self.send_target(&op_id).await;
        if target.delivery.is_some() && self.is_live(&op_id).await {
            return;
        }
        // Whether it was refused as the work moved is read after how it
        // settled: the refusal marks it before settling it.
        let (how, why) = match d.mode {
            DispatchMode::Task if target.delivery == Some(FollowupDelivery::Guide) => {
                match self.op_settled(&op_id).await {
                    Some(OpOutcome::Committed) => (Settle::Delivered, None),
                    Some(OpOutcome::NotExecuted(_)) if self.send_moved(&op_id).await => {
                        (Settle::Again, None)
                    }
                    Some(OpOutcome::NotExecuted(w) | OpOutcome::Unknown(w)) => (Settle::Failed, Some(w)),
                    _ => return,
                }
            }
            DispatchMode::Task => {
                let Some(task) = (match d.work_task_id {
                    Some(t) => crate::db::service::work_task_service::get_model(&self.db.conn, t)
                        .await
                        .ok(),
                    None => None,
                }) else {
                    return;
                };
                let started = d.sending_run_seq.is_none_or(|s| task.run_seq >= s);
                match task.status {
                    WorkTaskStatus::Review | WorkTaskStatus::Merging | WorkTaskStatus::Done
                        if started =>
                    {
                        (Settle::Delivered, None)
                    }
                    WorkTaskStatus::Failed if started => {
                        (Settle::Failed, Some("the run it started failed".to_string()))
                    }
                    WorkTaskStatus::Canceled => (Settle::Again, None),
                    // Not taken (still the run before): what the ledger says.
                    _ if !started => match self.op_settled(&op_id).await {
                        Some(OpOutcome::NotExecuted(w) | OpOutcome::Unknown(w)) => {
                            (Settle::Failed, Some(w))
                        }
                        _ => return,
                    },
                    _ => return,
                }
            }
            _ => match self.op_settled(&op_id).await {
                Some(OpOutcome::Committed) if self.turned_down(&op_id).await => {
                    (Settle::Failed, Some("the executor turned it down".to_string()))
                }
                Some(OpOutcome::Committed) => (Settle::Delivered, None),
                Some(OpOutcome::NotExecuted(_)) if self.send_moved(&op_id).await => {
                    (Settle::Again, None)
                }
                Some(OpOutcome::NotExecuted(w) | OpOutcome::Unknown(w)) => (Settle::Failed, Some(w)),
                _ => return,
            },
        };
        self.finish_send(d, &op_id, how, why.as_deref()).await;
    }

    /// Ledger entry `op_id` as settled: `None` while it is still on its way.
    async fn op_settled(&self, op_id: &str) -> Option<OpOutcome> {
        let op = svc::get_op(&self.db.conn, op_id).await.ok().flatten()?;
        if op.state == ActionState::Prepared {
            return None;
        }
        Some(self.resolve_op(&op).await)
    }

    /// Tell the assistant that dispatched `d` about its additions, once
    /// per `what` and version.
    async fn tell_handoff(&self, d: &dispatch_entity::Model, what: &str, summary: String) {
        let Some(bot) = d.bot_id else {
            return;
        };
        let version = d.sending_version.or(d.bundle_version).unwrap_or_default();
        let _ = svc::insert_new_event(
            &self.db.conn,
            bot,
            NewEvent {
                kind: HANDOFF_EVENT.into(),
                source_key: format!("handoff:{}:{version}:{what}", d.id),
                coalesce_key: None,
                summary,
                payload: Some(json!({ "dispatch_id": d.id, "version": version })),
                wake: true,
                lineage: svc::Lineage {
                    origin_bot_id: d.origin_bot_id,
                    origin_row_id: d.origin_row_id,
                    thread_id: d.thread_id,
                    for_input: d.for_input.clone(),
                },
            },
        )
        .await;
        self.nudge();
    }

    /// The bundle a result no check judges was made on, for the brain's
    /// turn that reads the result: its text, then its attachments.
    pub(super) async fn unchecked_result_bundle(
        &self,
        e: &crate::db::entities::personal_agent_event::Model,
    ) -> Option<Vec<crate::acp::types::PromptInputBlock>> {
        if e.kind != "dispatch_status" {
            return None;
        }
        let p: serde_json::Value = serde_json::from_str(e.payload.as_deref()?).ok()?;
        if p["with_bundle"].as_bool() != Some(true) {
            return None;
        }
        let version = i32::try_from(p["result_version"].as_i64()?).ok()?;
        let id = i32::try_from(p["dispatch_id"].as_i64()?).ok()?;
        let d = svc::get_dispatch(&self.db.conn, id).await.ok().flatten()?;
        let (text, attachments) = self.render_dispatch(&d, version).await;
        let mut out = vec![crate::acp::types::PromptInputBlock::Text {
            text: format!(
                "What dispatch d{id} was asked, as of the version its result was made on:\n{text}"
            ),
        }];
        out.extend(attachments);
        Some(out)
    }

    /// Dispatch `id`'s card as its bundle stands now.
    pub(super) async fn refresh_dispatch_card(&self, id: i32) {
        let Ok(Some(d)) = svc::get_dispatch(&self.db.conn, id).await else {
            return;
        };
        let Some(handoff) = self.handoff_card_of(&d).await else {
            return;
        };
        let Ok(Some(card)) = svc::dispatch_card_row(&self.db.conn, id).await else {
            return;
        };
        let mut data = card
            .data
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .unwrap_or_else(|| json!({}));
        if let Some(map) = data.as_object_mut() {
            map.insert("handoff".into(), handoff);
        }
        let _ = svc::update_row_data(&self.db.conn, card.id, None, Some(data)).await;
        if let Ok(Some(updated)) = svc::get_row(&self.db.conn, card.id).await {
            self.emit_rows(vec![svc::to_row(updated)]);
        }
    }
}

/// How a dispatch's additions reach its work now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdditionRoute {
    /// As a new round: a task in review or failed, a conversation between
    /// rounds.
    Round,
    /// As guidance, at once: the work runs.
    Guide,
    /// Not now: work not started yet (a guidance goes once it runs), a
    /// session the owner is at, no slot free — or a version that failed.
    Wait,
}

/// The kind of event an assistant hears about its additions by.
pub const HANDOFF_EVENT: &str = "handoff";

/// What the assistant is told when an addition is turned down.
pub fn refusal_text(id: i32, why: AppendRefusal) -> String {
    match why {
        AppendRefusal::Stopped | AppendRefusal::HandedOver | AppendRefusal::Landed => format!(
            "dispatch d{id} has landed / was stopped / is the owner's now: start new work that \
             names it, or tell the owner"
        ),
        AppendRefusal::Replaced(by) => {
            format!("dispatch d{id} was taken over by d{by}: follow that one up instead")
        }
        AppendRefusal::Missing => format!("dispatch d{id} takes no additions"),
    }
}
