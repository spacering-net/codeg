//! Additions reach the work: what was added to a dispatch's bundle after
//! the version its work has is sent to it, in the engine's tick, once the
//! work is free to take it (a task in review, or failed; a conversation
//! between rounds).
//!
//! A send is a follow-up in the ledger, as codeg's own step. Whether it
//! reached the work is read where it is known: a conversation's from the
//! ledger (the executor's answer to the prompt commits it); a board task's
//! from the run it started (its follow-up is committed when it is queued,
//! which says nothing about the prompt): that run ending in review, merging
//! or done delivered it; failing did not, and that version is not sent
//! again by itself.

use std::sync::Arc;

use serde_json::json;

use super::engine::PersonalAgentEngine;
use super::ledger::{self, FollowupCall, OpOutcome, SendTarget};
use crate::db::entities::personal_agent_action::ActionState;
use crate::db::entities::personal_agent_dispatch::{self as dispatch_entity, DispatchMode, DispatchState};
use crate::db::entities::work_task::WorkTaskStatus;
use crate::db::service::personal_agent_handoff_service::{self as hsvc, AppendOutcome, AppendRefusal, NewSource, Settle};
use crate::db::service::personal_agent_service as svc;
use crate::db::service::personal_agent_service::{LedgerSlot, Ledgered, NewEvent, NewOp};
use crate::models::personal_agent::PersonalAgentChange;

/// Sends failed in a row before the assistant is told (once).
const TELL_AFTER_FAILURES: u32 = 5;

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
                tracing::info!(
                    "pa.handoff: dispatch #{} at version {version} ({} sources added)",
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
                tracing::info!("pa.handoff: addition to dispatch #{} refused: {why:?}", d.id);
                Err(refusal_text(d.id, why))
            }
        }
    }

    /// One pass over this assistant's dispatches with additions: settle the
    /// sends under way, send what the work does not have yet.
    pub(super) async fn handoff_tick(self: &Arc<Self>) {
        let _one = self.handoff_lock.lock().await;
        let bot = self.bot().await;
        let Ok(pending) = hsvc::with_additions(&self.db.conn, bot).await else {
            return;
        };
        for d in pending {
            if d.sending_op.is_some() {
                Box::pin(self.settle_handoff_send(&d)).await;
                continue;
            }
            if !self.free_for_additions(&d).await {
                continue;
            }
            match Box::pin(self.deliver_additions(&d)).await {
                Ok(()) => {
                    self.handoff_failures.lock().unwrap().remove(&d.id);
                }
                Err(e) => {
                    tracing::info!("pa.handoff: dispatch #{}: additions not sent: {e}", d.id);
                    let n = {
                        let mut f = self.handoff_failures.lock().unwrap();
                        let n = f.entry(d.id).or_insert(0);
                        *n += 1;
                        *n
                    };
                    if n == TELL_AFTER_FAILURES {
                        self.tell_handoff(
                            &d,
                            "failing",
                            format!(
                                "The additions to dispatch #{} (\"{}\") could not be sent to its \
                                 work {n} times in a row ({e}); codeg keeps trying.",
                                d.id, d.title
                            ),
                        )
                        .await;
                    }
                }
            }
        }
    }

    /// Whether dispatch `d`'s work can take an addition now: a task in
    /// review, or failed (each version tried once); a conversation between
    /// rounds.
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
                match task.status {
                    WorkTaskStatus::Review => true,
                    WorkTaskStatus::Failed => d.bundle_version != d.send_failed_version,
                    _ => false,
                }
            }
            DispatchMode::Session | DispatchMode::Chat => {
                matches!(
                    d.state,
                    DispatchState::Completed | DispatchState::Failed | DispatchState::Interrupted
                ) && d.conversation_id.is_some()
            }
        }
    }

    /// Send what dispatch `d`'s bundle gained after the version its work
    /// has, with its attachments: a follow-up as codeg's own step. The
    /// tool's checks on a follow-up's text are the tool's: none here.
    pub(super) async fn deliver_additions(
        self: &Arc<Self>,
        d: &dispatch_entity::Model,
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
                // The run the claim starts.
                (intent, Some(task.run_seq + 1))
            }
            _ => (None, None),
        };
        let call = FollowupCall {
            dispatch_id: d.id,
            message,
            intent,
            asking_batch: None,
            blocks,
        };
        let op_id = ledger::fresh_op_id();
        let target = serde_json::to_value(SendTarget {
            dispatch_id: d.id,
            task_id: d.work_task_id,
            conversation_id: d.conversation_id,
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
        hsvc::mark_sending(&self.db.conn, d.id, to, &op_id, run_seq)
            .await
            .map_err(|e| e.to_string())?;
        tracing::info!("pa.handoff: dispatch #{}: sending versions {from}→{to}", d.id);
        match Box::pin(self.run_followup(d, call, op)).await {
            Ok(_) => Ok(()),
            Err(e) => {
                // Not sent: its entry settled so, and the send with it (the
                // ledger's word reaches `after_handoff_op`); here too, in case
                // it never got that far.
                let _ = hsvc::settle_sending(&self.db.conn, d.id, &op_id, Settle::Again).await;
                Err(e)
            }
        }
    }

    /// What the ledger says of follow-up `op_id` is the word on a send of
    /// additions it carries: a conversation's committed send delivered them;
    /// one not sent, or not known to be, is sent again; one waiting for a
    /// slot waits. A task's committed send is judged by its run.
    pub(super) async fn after_handoff_op(&self, op_id: &str, outcome: &OpOutcome) {
        let Ok(Some(d)) = hsvc::sending_by(&self.db.conn, op_id).await else {
            return;
        };
        let how = match outcome {
            OpOutcome::Committed if d.mode == DispatchMode::Task => return,
            OpOutcome::Committed => Settle::Delivered,
            OpOutcome::Pending => return,
            OpOutcome::NotExecuted(_) | OpOutcome::Unknown(_) => Settle::Again,
        };
        if hsvc::settle_sending(&self.db.conn, d.id, op_id, how)
            .await
            .unwrap_or(false)
        {
            tracing::info!("pa.handoff: dispatch #{}: send {op_id} settled {how:?}", d.id);
            self.emit(PersonalAgentChange::Dispatch { id: d.id });
            self.refresh_dispatch_card(d.id).await;
        }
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
        let how = match d.mode {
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
                        Settle::Delivered
                    }
                    WorkTaskStatus::Failed if started => Settle::RunFailed,
                    WorkTaskStatus::Canceled => Settle::Again,
                    // Not taken (still the run before): what the ledger says.
                    _ if !started => match self.op_settled(&op_id).await {
                        Some(OpOutcome::NotExecuted(_) | OpOutcome::Unknown(_)) => Settle::Again,
                        _ => return,
                    },
                    _ => return,
                }
            }
            _ => match self.op_settled(&op_id).await {
                Some(OpOutcome::Committed) => Settle::Delivered,
                Some(OpOutcome::NotExecuted(_) | OpOutcome::Unknown(_)) => Settle::Again,
                _ => return,
            },
        };
        if !hsvc::settle_sending(&self.db.conn, d.id, &op_id, how)
            .await
            .unwrap_or(false)
        {
            return;
        }
        tracing::info!("pa.handoff: dispatch #{}: send {op_id} settled {how:?}", d.id);
        if how == Settle::RunFailed {
            self.tell_handoff(
                d,
                "run_failed",
                format!(
                    "The additions to dispatch #{} (\"{}\") up to version {} reached a run that \
                     failed. codeg does not send them again by itself: follow it up, or tell \
                     the owner.",
                    d.id,
                    d.title,
                    d.sending_version.unwrap_or_default()
                ),
            )
            .await;
        }
        self.emit(PersonalAgentChange::Dispatch { id: d.id });
        self.refresh_dispatch_card(d.id).await;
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
                "What dispatch #{id} was asked, as of the version its result was made on:\n{text}"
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

/// The kind of event an assistant hears about its additions by.
pub const HANDOFF_EVENT: &str = "handoff";

/// What the assistant is told when an addition is turned down.
pub fn refusal_text(id: i32, why: AppendRefusal) -> String {
    match why {
        AppendRefusal::Stopped | AppendRefusal::HandedOver | AppendRefusal::Landed => format!(
            "dispatch #{id} has landed / was stopped / is the owner's now: start new work that \
             names it, or tell the owner"
        ),
        AppendRefusal::Replaced(by) => {
            format!("dispatch #{id} was taken over by #{by}: follow that one up instead")
        }
        AppendRefusal::Missing => format!("dispatch #{id} takes no additions"),
    }
}
