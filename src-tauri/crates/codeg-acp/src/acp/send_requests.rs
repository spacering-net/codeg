//! The messages a client sends, and the notes it puts into a turn that runs.
//!
//! A client can lose the answer: the way breaks off after the message went out,
//! and with it the request's handler. So each runs as a task of its own under
//! the id the client gave it. Asked again with that id, the client joins the one
//! that runs, or hears what became of it, instead of having it sent twice. What
//! came to nothing is forgotten: the same id may be tried again.
//!
//! A message is on record (`sent_prompt`) from right before it goes to the
//! agent, which outlives this process. What the agent says of it
//! ([`crate::acp::prompt_receipt`]) and what becomes of its turn confirm it, or
//! take it off again when the agent certainly doesn't have it. Only what a client
//! sends is found here ([`PromptSource::by_client`]), and what has a conversation
//! go on by itself after a restart ([`crate::sources::after_restart`]):
//! assistants, board tasks and turns that go on after a stop keep their own books,
//! and so does the message that takes a conversation to another agent
//! ([`crate::moves`]), in the same table.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::DispatchOutcome;
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

use crate::acp::connection::session_host;
use crate::acp::error::AcpError;
use crate::acp::feedback::FeedbackSubmitOutcome;
use crate::acp::manager::{is_reserved_turn_id, ConnectionManager};
use crate::acp::pa_bridge;
use crate::acp::prompt_admission::PromptSource;
use crate::acp::prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia};
use crate::acp::rewind::RewindTarget;
use crate::acp::types::{PromptHandle, PromptInputBlock, PromptSendOutcome, UserMessageBlock};
use crate::db::entities::sent_prompt;
use crate::db::error::DbError;
use crate::db::service::{conversation_service, conversation_source_service, sent_prompt_service};
use crate::db::AppDatabase;
use crate::driver::turn::{TerminalRecord, TurnController, TurnObserver};
use crate::driver::TurnRef;

/// How long one ask waits before the client is told that its message is still
/// being sent. That can take a minute (its agent is changed for it, an extension
/// asks something), which a client on a bad network can't tell from an answer
/// that got lost.
const ANSWER_WITHIN: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 10_000 });

/// How long the outcome of a call that is written down nowhere is kept: far
/// longer than a client goes on asking for it, since a note that was forgotten
/// goes into the turn once more.
const KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a message stays on record: longer than a page keeps the ones it asks
/// about, so what isn't found was never sent.
const DAYS_ON_RECORD: i64 = 31;

/// A message as a client sends it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientPrompt {
    /// `None`: the conversation's own, by `conversation_id`. That needs none open
    /// when the message takes it to another agent.
    #[serde(default)]
    pub connection_id: Option<String>,
    pub blocks: Vec<PromptInputBlock>,
    pub folder_id: Option<i32>,
    pub conversation_id: Option<i32>,
    /// What the client asks about it by, and knows it by in the transcript.
    #[serde(default)]
    pub client_message_id: Option<String>,
    /// An edited message: cut the session back to just before the message it
    /// replaces, in the same step (see [`crate::acp::rewind`]).
    #[serde(default)]
    pub rewind: Option<RewindTarget>,
    /// A queued prompt sent by the one-shot handle its admission left (plan
    /// §7.3); `blocks` is then ignored.
    #[serde(default)]
    pub prompt_handle: Option<PromptHandle>,
    /// An ordinary message that continues the turn codeg went away in the
    /// middle of: sent only when nobody continued it before.
    #[serde(default)]
    pub continues_cut_off: Option<bool>,
}

impl ClientPrompt {
    /// The id it can be asked about by.
    fn id(&self) -> Option<&str> {
        let id = self.client_message_id.as_deref()?;
        (!id.trim().is_empty() && !is_reserved_turn_id(id)).then_some(id)
    }
}

/// What a client is told that asks for a message to be sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum SendAnswer {
    Done(PromptSendOutcome),
    /// It is still being sent: ask again.
    Sending { sending: bool },
    /// [`AcpError::DeliveryUnknown`].
    Unknown { unknown: bool },
}

/// What is known of a message by its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PromptDelivery {
    /// It went out. What became of it is in its conversation.
    Sent,
    /// It is being sent.
    Sending,
    /// The agent certainly doesn't have it.
    NotSent,
    /// It went out, and nobody knows whether the agent has it.
    Unknown,
}

// ── Calls that run once ─────────────────────────────────────────────────

struct Asked<T> {
    /// `None` while the call runs.
    outcome: watch::Receiver<Option<T>>,
    /// Since when it is known. Then it is only kept for a client that asks again.
    over: Option<Instant>,
}

impl<T> Asked<T> {
    fn runs(&self) -> bool {
        // Closed: the task is gone without an outcome.
        self.outcome.has_changed().is_ok() && self.outcome.borrow().is_none()
    }

    fn is_known(&self) -> bool {
        match self.over {
            Some(over) => over.elapsed() < KEPT,
            None => self.runs(),
        }
    }
}

/// What a call came to.
struct Came<T> {
    outcome: T,
    /// Whether it is kept, for as long as [`KEPT`]. If not, the call may be made
    /// again.
    kept: bool,
}

/// Calls that each run once under the id a client gave them.
struct Once<T>(Mutex<HashMap<String, Asked<T>>>);

impl<T: Clone + Send + Sync + 'static> Once<T> {
    fn asked(&self) -> MutexGuard<'_, HashMap<String, Asked<T>>> {
        let mut asked = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        asked.retain(|_, one| one.is_known());
        asked
    }

    /// The call `id`: the one that runs, the one whose outcome is kept, or else
    /// `work`, on a task of its own.
    fn ask<F>(self: &Arc<Self>, id: &str, work: impl FnOnce() -> F) -> watch::Receiver<Option<T>>
    where
        F: Future<Output = Came<T>> + Send + 'static,
    {
        let mut asked = self.asked();
        if let Some(one) = asked.get(id) {
            return one.outcome.clone();
        }
        let (tell, outcome) = watch::channel(None);
        let one = Asked {
            outcome: outcome.clone(),
            over: None,
        };
        asked.insert(id.to_owned(), one);
        let (once, id, work) = (Arc::clone(self), id.to_owned(), work());
        tokio::spawn(async move {
            let Came { outcome, kept } = work.await;
            // Told under the lock: whoever asks finds the outcome, or that
            // there is none to find.
            let mut asked = once.asked();
            if !kept {
                asked.remove(&id);
            } else if let Some(one) = asked.get_mut(&id) {
                one.over = Some(Instant::now());
            }
            tell.send_replace(Some(outcome));
        });
        outcome
    }

    /// Whether the call `id` is over; `None`: nothing is known of it.
    fn is_over(&self, id: &str) -> Option<bool> {
        self.asked().get(id).map(|one| !one.runs())
    }
}

/// The outcome of a call that was asked for; `None`: it stopped without one.
async fn told<T: Clone>(mut outcome: watch::Receiver<Option<T>>) -> Option<T> {
    let told = outcome.wait_for(Option::is_some).await;
    told.ok().and_then(|outcome| outcome.clone())
}

type Sent = Result<PromptSendOutcome, AcpError>;
type Noted = Result<FeedbackSubmitOutcome, AcpError>;

/// See the module.
pub struct SendRequests {
    /// When this process began: a message on record from before is no longer on
    /// its way.
    since: DateTime<Utc>,
    sends: Arc<Once<Sent>>,
    notes: Arc<Once<Noted>>,
}

impl Default for SendRequests {
    fn default() -> Self {
        Self {
            since: Utc::now(),
            sends: Arc::new(Once(Mutex::default())),
            notes: Arc::new(Once(Mutex::default())),
        }
    }
}

/// Whether the message went out in no conversation, which nothing is on record
/// of: any other is found there, and what came to nothing may be tried again.
fn is_off_record(sent: &Sent) -> bool {
    matches!(
        sent,
        Ok(PromptSendOutcome::Admitted {
            conversation_id: None
        })
    )
}

/// What is kept of what became of a note: a client that asks again has its images.
fn without_images(noted: &Noted) -> Noted {
    let mut noted = noted.clone();
    let shown = match &mut noted {
        Ok(FeedbackSubmitOutcome::Submitted { item }) => {
            item.blocks = None;
            None
        }
        Ok(FeedbackSubmitOutcome::Rerouted(reroute)) => Some(&mut reroute.display),
        Ok(FeedbackSubmitOutcome::Denied(denial)) => denial.original.as_mut(),
        Err(_) => None,
    };
    if let Some(shown) = shown {
        shown
            .blocks
            .retain(|block| !matches!(block, UserMessageBlock::Image { .. }));
    }
    noted
}

fn stopped<T>() -> Result<T, AcpError> {
    Err(AcpError::protocol("sending the message stopped"))
}

fn unreadable(error: DbError) -> AcpError {
    AcpError::protocol(error.to_string())
}

impl ConnectionManager {
    /// Send a client's message. Asked again under the same id, the answer is what
    /// became of that one: a message that went out goes out once, whatever the
    /// client heard of it.
    #[codeg_macros::boxed_async]
    pub async fn send_for_client(
        &self,
        db: &AppDatabase,
        prompt: ClientPrompt,
    ) -> Result<PromptSendOutcome, AcpError> {
        let Some(id) = prompt.id().map(str::to_owned) else {
            return self.send_client_prompt(db, prompt).await;
        };
        let manager = self.clone_ref();
        let db = AppDatabase {
            conn: db.conn.clone(),
        };
        let by = id.clone();
        let send = || async move {
            let outcome = manager.send_unless_sent(&db, &by, prompt).await;
            let kept = is_off_record(&outcome);
            Came { outcome, kept }
        };
        let sent = self.send_requests.sends.ask(&id, send);
        told(sent).await.unwrap_or_else(stopped)
    }

    /// [`Self::send_for_client`] for a client that may lose the answer: it is
    /// told in time that the message is still being sent, and asks again.
    #[codeg_macros::boxed_async]
    pub async fn ask_to_send(
        &self,
        db: &AppDatabase,
        prompt: ClientPrompt,
    ) -> Result<SendAnswer, AcpError> {
        if prompt.id().is_none() {
            return Err(AcpError::protocol(
                "a message that is asked about needs an id of its own",
            ));
        }
        match tokio::time::timeout(ANSWER_WITHIN, self.send_for_client(db, prompt)).await {
            Err(_) => Ok(SendAnswer::Sending { sending: true }),
            Ok(Err(AcpError::DeliveryUnknown)) => Ok(SendAnswer::Unknown { unknown: true }),
            Ok(sent) => sent.map(SendAnswer::Done),
        }
    }

    /// What is known of the messages `ids`. Asking sends nothing.
    #[codeg_macros::boxed_async]
    pub async fn prompts_sent(
        &self,
        db: &AppDatabase,
        ids: Vec<String>,
    ) -> Result<BTreeMap<String, PromptDelivery>, AcpError> {
        let mut known = BTreeMap::new();
        for id in ids {
            let delivery = self.delivery_of(&db.conn, &id).await.map_err(unreadable)?;
            known.insert(id, delivery);
        }
        Ok(known)
    }

    async fn delivery_of(
        &self,
        conn: &DatabaseConnection,
        id: &str,
    ) -> Result<PromptDelivery, DbError> {
        match self.send_requests.sends.is_over(id) {
            Some(false) => return Ok(PromptDelivery::Sending),
            // Only of one that went out the outcome is kept.
            Some(true) => return Ok(PromptDelivery::Sent),
            None => {}
        }
        Ok(match sent_prompt_service::get(conn, id).await? {
            None => PromptDelivery::NotSent,
            Some(sent) if self.is_sent(conn, &sent).await? => PromptDelivery::Sent,
            Some(_) => PromptDelivery::Unknown,
        })
    }

    /// Whether a message on record counts as sent; `false`: nobody knows. That is
    /// one the agent hadn't confirmed when Codeg went away, and one that was to
    /// take its conversation to another agent, which wasn't heard of again.
    async fn is_sent(
        &self,
        conn: &DatabaseConnection,
        sent: &sent_prompt::Model,
    ) -> Result<bool, DbError> {
        if sent.confirmed_at.is_some() {
            return Ok(true);
        }
        if sent.sent_at < self.send_requests.since {
            return Ok(false);
        }
        let id = sent.conversation_id;
        let pending = conversation_source_service::pending_move(conn, id).await?;
        let first = pending.and_then(|pending| pending.first_message_id);
        let changing = self.moves().is_some_and(|moves| moves.is_changing(id));
        Ok(changing || first.as_deref() != Some(sent.client_message_id.as_str()))
    }

    /// Send `message`, which has a conversation go on by itself after a restart,
    /// where it is open now: the same as a person's "Continue", but nothing about
    /// the source is looked at again, and no pick is followed. Under an `id` that
    /// is on record already it isn't sent.
    pub(crate) async fn send_going_on(
        &self,
        db: &AppDatabase,
        id: String,
        connection_id: String,
        message: Vec<PromptInputBlock>,
        folder_id: i32,
        conversation_id: i32,
    ) -> Result<PromptSendOutcome, AcpError> {
        let manager = self.clone_ref();
        let db = AppDatabase {
            conn: db.conn.clone(),
        };
        let by = id.clone();
        let send = || async move {
            let going_on = async move {
                let on_record = sent_prompt_service::get(&db.conn, &by).await;
                if on_record.map_err(unreadable)?.is_some() {
                    return Ok(PromptSendOutcome::AlreadyContinued);
                }
                manager
                    .send_prompt_continuing(
                        &db,
                        &connection_id,
                        message,
                        Some(folder_id),
                        Some(conversation_id),
                        Some(by),
                        PromptSource::user().going_on().by_client(),
                    )
                    .await
            };
            // What went out is on record.
            let (outcome, kept) = (going_on.await, false);
            Came { outcome, kept }
        };
        let sent = self.send_requests.sends.ask(&id, send);
        told(sent).await.unwrap_or_else(stopped)
    }

    /// The record is asked first: before the connection is looked for, which may
    /// be gone by now, and before an edited message cuts the history once more.
    async fn send_unless_sent(
        &self,
        db: &AppDatabase,
        id: &str,
        prompt: ClientPrompt,
    ) -> Result<PromptSendOutcome, AcpError> {
        let conn = &db.conn;
        let on_record = sent_prompt_service::get(conn, id).await;
        let Some(sent) = on_record.map_err(unreadable)? else {
            let before = Utc::now() - chrono::Duration::days(DAYS_ON_RECORD);
            if let Err(error) = sent_prompt_service::forget_before(conn, before).await {
                tracing::warn!(target: "codeg_lib::acp::send_requests",
                    "[ACP] messages nobody asks about any more stay on record: {error}");
            }
            return self.send_client_prompt(db, prompt).await;
        };
        if self.is_sent(conn, &sent).await.map_err(unreadable)? {
            Ok(PromptSendOutcome::admitted(Some(sent.conversation_id)))
        } else {
            Err(AcpError::DeliveryUnknown)
        }
    }

    async fn send_client_prompt(
        &self,
        db: &AppDatabase,
        prompt: ClientPrompt,
    ) -> Result<PromptSendOutcome, AcpError> {
        // One it can't be asked about by names nothing.
        let client_message_id = prompt.id().map(str::to_owned);
        let ClientPrompt {
            connection_id,
            blocks,
            folder_id,
            conversation_id,
            client_message_id: _,
            rewind,
            prompt_handle,
            continues_cut_off,
        } = prompt;
        let folder_id = match (folder_id, conversation_id) {
            (None, Some(id)) => {
                let conversation = conversation_service::get_by_id(&db.conn, id).await;
                Some(conversation.map_err(unreadable)?.folder_id)
            }
            _ => folder_id,
        };
        let connection_id = self.sends_on(connection_id, conversation_id).await?;
        let outcome = match (rewind, prompt_handle) {
            (Some(_), Some(_)) => {
                return Err(AcpError::protocol(
                    "a prompt handle cannot carry an edited message's rewind",
                ));
            }
            (Some(rewind), None) => {
                self.send_prompt_linked_rewinding(
                    db,
                    &connection_id,
                    blocks,
                    folder_id,
                    conversation_id,
                    client_message_id,
                    rewind,
                )
                .await?
            }
            (None, Some(handle)) => {
                self.send_prompt_by_handle(
                    db,
                    &connection_id,
                    handle,
                    folder_id,
                    conversation_id,
                    client_message_id,
                )
                .await?
            }
            (None, None) if continues_cut_off.unwrap_or(false) => {
                self.send_prompt_continuing(
                    db,
                    &connection_id,
                    blocks,
                    folder_id,
                    conversation_id,
                    client_message_id,
                    PromptSource::user().by_client(),
                )
                .await?
            }
            (None, None) => {
                self.send_prompt_linked_with_message_id(
                    db,
                    &connection_id,
                    blocks,
                    folder_id,
                    conversation_id,
                    None,
                    client_message_id,
                    PromptSource::user().by_client(),
                )
                .await?
            }
        };
        // A person typed this in a codeg window: a dispatch they write in is
        // theirs from now on, once it went out.
        if matches!(outcome, PromptSendOutcome::Admitted { .. }) {
            pa_bridge::note_owner_prompt(&connection_id, conversation_id);
        }
        Ok(outcome)
    }

    /// Put a client's note into the turn that runs ([`Self::submit_feedback`]).
    /// Asked again under the same id, the answer is what became of that one: it
    /// belongs to the turn it was written in, and goes into no later one.
    #[codeg_macros::boxed_async]
    pub async fn submit_feedback_for_client(
        &self,
        conn_id: &str,
        text: String,
        blocks: Option<Vec<PromptInputBlock>>,
        request_id: Option<String>,
    ) -> Result<FeedbackSubmitOutcome, AcpError> {
        let (manager, on) = (self.clone_ref(), conn_id.to_owned());
        let submit = async move {
            let outcome = manager.submit_feedback(&on, text, blocks).await?;
            if matches!(outcome, FeedbackSubmitOutcome::Submitted { .. }) {
                // A person steering a dispatched conversation has taken it over.
                pa_bridge::note_owner_prompt(&on, None);
            }
            Ok::<_, AcpError>(outcome)
        };
        let Some(id) = request_id.filter(|id| !id.trim().is_empty()) else {
            return submit.await;
        };
        let (first, whole) = oneshot::channel();
        let submit = || async move {
            let noted = submit.await;
            let outcome = without_images(&noted);
            let _ = first.send(noted);
            Came {
                outcome,
                kept: true,
            }
        };
        let noted = self.send_requests.notes.ask(&id, submit);
        match whole.await {
            Ok(noted) => noted,
            // Not the first to ask.
            Err(_) => told(noted).await.unwrap_or_else(stopped),
        }
    }

    /// Put a client's message `id`, which goes to the agent on `conn_id` now, on
    /// record: from here on its receipt says what becomes of it. On an error
    /// nobody could tell afterwards whether it went out, and it doesn't.
    pub(crate) async fn put_on_record(
        &self,
        conn: &DatabaseConnection,
        conn_id: &str,
        id: &str,
        conversation_id: i32,
    ) -> Result<(PromptReceipt, OnRecord), AcpError> {
        let sent_at = sent_prompt_service::note_sent(conn, id, conversation_id)
            .await
            .map_err(unreadable)?
            .ok_or(AcpError::DeliveryUnknown)?;
        let host = session_host::of(conn_id);
        let turns = host.map(|host| Arc::downgrade(host.shell().turns()));
        let (tell, heard) = watch::channel(Heard::default());
        let hears = Hears {
            heard: tell,
            turns: turns.unwrap_or_default(),
        };
        let receipt = PromptReceipt {
            op_id: id.to_owned(),
            sink: Arc::new(hears),
        };
        let on_record = OnRecord {
            conn: conn.clone(),
            id: id.to_owned(),
            sent_at,
            heard,
        };
        Ok((receipt, on_record))
    }
}

// ── What becomes of a message on record ─────────────────────────────────

/// What was heard of a message so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Heard {
    /// The agent has it.
    has: bool,
    /// The attempts of its turn that may have brought it there: they went to the
    /// agent, and weren't refused.
    maybe: BTreeSet<u32>,
    /// Something came of the first attempt, whatever the agent answers to it.
    worked: bool,
    /// The agent refused it once, busy with a turn of its own.
    put_off: bool,
    /// Its connection closed while someone was asked how to go on: the answer may
    /// still send it.
    rests: bool,
}

/// Where a message's connection says what it hears of it, and its turn what comes
/// of each attempt.
#[derive(Clone)]
struct Hears {
    heard: watch::Sender<Heard>,
    turns: Weak<TurnController>,
}

#[async_trait::async_trait]
impl PromptReceiptSink for Hears {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        self.heard.send_modify(|heard| {
            heard.maybe.insert(1);
        });
        if let Some(turns) = self.turns.upgrade() {
            if let Some(turn) = turns.current() {
                turns.follow(&turn, Arc::new(self.clone()));
            }
        }
        Ok(())
    }

    async fn received(&self, _op_id: &str, via: ReceiptVia) {
        let rejected = via == ReceiptVia::PromptRejected;
        self.heard.send_modify(|heard| {
            if rejected && !heard.worked {
                heard.maybe.remove(&1);
            } else if !rejected || !heard.put_off {
                // What it did before it failed is done. Once it was put off, that
                // may have been about something else.
                heard.has = true;
            }
        });
    }

    fn put_off(&self) {
        self.heard.send_modify(|heard| heard.put_off = true);
    }
}

impl TurnObserver for Hears {
    fn delivery(&self, _op_id: &str, turn: &TurnRef, outcome: &DispatchOutcome) {
        self.heard.send_modify(|heard| match outcome {
            DispatchOutcome::Rejected { .. } => {
                heard.maybe.remove(&turn.attempt);
            }
            // Its receipt says whether that was about the message.
            DispatchOutcome::Accepted | DispatchOutcome::Handled if turn.attempt == 1 => {
                heard.worked = true;
            }
            // A later one brings the message again, or goes on with it.
            DispatchOutcome::Accepted | DispatchOutcome::Handled => heard.has = true,
            _ => {
                heard.maybe.insert(turn.attempt);
            }
        });
    }

    fn turn_settled(&self, record: &TerminalRecord) {
        if record.rested && !record.cancel_requested {
            self.heard.send_modify(|heard| heard.rests = true);
        }
    }
}

/// A message that was put on record.
pub(crate) struct OnRecord {
    conn: DatabaseConnection,
    id: String,
    sent_at: DateTime<Utc>,
    heard: watch::Receiver<Heard>,
}

impl OnRecord {
    /// It is on its way: what is on record follows what is heard of it.
    pub(crate) fn follow(self) {
        tokio::spawn(async move {
            if let Err(error) = self.settle().await {
                tracing::warn!(target: "codeg_lib::acp::send_requests",
                    "[ACP] what became of a sent message wasn't written down: {error}");
            }
        });
    }

    async fn settle(mut self) -> Result<(), DbError> {
        // Fails once its connection and its turn let go of it: nothing more is
        // heard then.
        if self.heard.wait_for(|heard| heard.has).await.is_ok() {
            return sent_prompt_service::note_confirmed(&self.conn, &self.id).await;
        }
        let not_there = {
            let heard = self.heard.borrow();
            heard.maybe.is_empty() && !heard.rests
        };
        if not_there {
            sent_prompt_service::take_back(&self.conn, &self.id, self.sent_at).await?;
        }
        Ok(())
    }

    /// It didn't go out.
    pub(crate) async fn take_back(self) {
        let taken = sent_prompt_service::take_back(&self.conn, &self.id, self.sent_at).await;
        if let Err(error) = taken {
            tracing::warn!(target: "codeg_lib::acp::send_requests",
                "[ACP] a message that wasn't sent stays on record: {error}");
        }
    }
}

#[cfg(test)]
mod tests;
