//! The questions agents ask the user with codeg-mcp's `ask_user_question`.
//!
//! One is kept in the database (`pending_question_service`) and outlives the
//! call that asked, its turn and its connection. The call waits for the answer
//! as long as its agent lets it ([`ConnectionManager::ask_user`]); an answer
//! that comes later goes to the agent as a message (`acp::collab`).
//!
//! What a connection shows follows what is kept
//! ([`ConnectionManager::show_questions`]), however that changed: here, in
//! another runtime, or by a stop. An answer goes by the question's id alone, so
//! it counts with no connection there ([`ConnectionManager::answer_kept`]).

use std::collections::HashMap;
use std::time::Duration;

use chrono::Utc;
use codeg_protocol::acp::delegation::transport::AskAnswer;
use codeg_protocol::agent::{
    AnswerOrigin as ContractOrigin, Request, RequestId, RequestPayload, ResponseRoute,
};
use sea_orm::DatabaseConnection;
use tokio::sync::{Mutex, Notify};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::collab::Collab;
use super::connection::{hosted, session_host};
use super::emit::emit_with_state;
use super::manager::{ConnectionManager, LiveConnection};
use super::mirror::replies;
use super::question::{
    build_outcome, validate_specs, QuestionAnswer, QuestionOutcome, QuestionSpec, REDACTED_SECRET,
};
use super::types::{AcpEvent, AnswerOrigin, AnswerOutcome, AnswerResolution};
use crate::db::entities::collab_message::{Channel, MessageState};
use crate::db::error::DbError;
use crate::db::service::collab_service;
use crate::db::service::pending_question_service::{self as kept, Model, QuestionState};
use crate::driver::broker::ShellCard;
use crate::driver::shell::contract_origin;

/// How often a call that waits looks whether another runtime took the answer.
const LOOK: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(crate) struct KeptQuestions {
    /// The questions that show on a connection, by id.
    shown: Mutex<HashMap<String, Shown>>,
    /// Something became of one: the calls that wait look again.
    moved: Notify,
}

struct Shown {
    conversation_id: i32,
    connection_id: String,
    questions: Vec<QuestionSpec>,
    /// Where a driver hosts the connection; the card goes when this does.
    card: Option<ShellCard>,
}

fn log(what: &str, id: &str, error: &impl std::fmt::Display) {
    tracing::warn!(target: "codeg_lib::acp::kept_questions", question_id = id, %error,
        "[ask] {what}");
}

fn skipped() -> QuestionOutcome {
    QuestionOutcome {
        answers: Vec::new(),
        declined: true,
    }
}

/// Nobody was asked: the agent goes on by its own judgment.
fn not_asked() -> AskAnswer {
    AskAnswer::Answered {
        outcome: serde_json::json!(skipped()),
        delivery_id: None,
    }
}

/// What was asked.
pub fn questions_of(row: &Model) -> Vec<QuestionSpec> {
    serde_json::from_str(&row.questions).unwrap_or_default()
}

/// The request a client draws the card of `row` from, as its connection would
/// open it.
pub fn request_of(row: &Model) -> Request {
    open_request(&row.id, questions_of(row))
}

pub(crate) fn open_request(id: &str, questions: Vec<QuestionSpec>) -> Request {
    Request {
        request_id: RequestId::new(id),
        turn_id: None,
        item_id: None,
        response_route: ResponseRoute::Message,
        outlives_turn: true,
        payload: RequestPayload::Question { questions },
    }
}

/// How `row` was settled, with what was answered as it is; `None` when nobody
/// answered it.
fn answer_of(row: &Model) -> Option<AnswerResolution> {
    serde_json::from_str(row.answer.as_deref()?).ok()
}

/// How `row` was settled, as people and assistants may read it back: withdrawn
/// when it was closed with its conversation.
pub fn settled_as(row: &Model) -> AnswerResolution {
    match answer_of(row) {
        Some(resolution) => told(&questions_of(row), resolution),
        None => AnswerResolution::withdrawn(),
    }
}

/// `resolution` as people and assistants may read it back.
fn told(questions: &[QuestionSpec], mut resolution: AnswerResolution) -> AnswerResolution {
    let outcome = resolution
        .answer
        .take()
        .and_then(|answer| serde_json::from_value::<QuestionOutcome>(answer).ok());
    resolution.answer = outcome.map(|mut outcome| {
        for item in &mut outcome.answers {
            let secret = questions
                .iter()
                .any(|q| q.is_secret && q.question == item.question && q.header == item.header);
            if secret {
                item.selected = vec![REDACTED_SECRET.to_owned()];
            }
        }
        serde_json::json!(outcome)
    });
    resolution
}

/// What an answer to `row`, which was settled before, comes to.
fn too_late(row: &Model) -> AnswerOutcome {
    match answer_of(row) {
        Some(earlier) => AnswerOutcome::AlreadyAnswered(told(&questions_of(row), earlier)),
        None => AnswerOutcome::Withdrawn,
    }
}

/// The answer as the message that takes it to the agent: with the questions,
/// which it may not have before it any more.
fn message_of(outcome: &QuestionOutcome) -> String {
    let mut lines = vec!["The user answered what you asked them earlier.".to_owned()];
    for item in &outcome.answers {
        lines.push(format!(
            "\nQuestion: {}\nAnswer: {}",
            item.question.trim(),
            item.selected.join(", ")
        ));
    }
    lines.join("\n")
}

impl ConnectionManager {
    /// Ask the user `questions` for a call of the agent on `connection_id`, and
    /// wait: until they answer, for `within` at most, or until `gone` says that
    /// nobody waits any more.
    pub(crate) async fn ask_user(
        &self,
        connection_id: &str,
        questions: Vec<QuestionSpec>,
        for_input: Option<String>,
        within: Option<Duration>,
        gone: CancellationToken,
    ) -> AskAnswer {
        let deadline = within.map(|within| Instant::now() + within);
        // A connection of no conversation is one nobody watches (a one-shot
        // run), and has nowhere to send an answer that comes later.
        let conversation_id = match self.live_connection(connection_id).await {
            Some(live) => live.conversation_id,
            None => None,
        };
        let (Some(conversation_id), Some(db), Some(collab)) =
            (conversation_id, self.selection.db(), self.collab())
        else {
            return not_asked();
        };
        if validate_specs(&questions).is_err() {
            return not_asked();
        }
        // As the conversation was found; a stop from here on is one of this call.
        let epoch = match collab_service::stop_epoch(db, conversation_id).await {
            Ok(epoch) => epoch,
            Err(error) => {
                log("a question was not kept", "", &error);
                return not_asked();
            }
        };
        // The tree is this runtime's before the question is in it: what one that
        // died left there is settled first, and doesn't take this one along.
        collab.takes_on(conversation_id).await;
        let id = kept::new_id();
        let asked = serde_json::json!(questions).to_string();
        match kept::ask_unless_stopped(db, epoch, &id, conversation_id, asked, for_input).await {
            Ok(true) => {}
            Ok(false) => return not_asked(),
            Err(error) => {
                log("a question was not kept", &id, &error);
                return not_asked();
            }
        }
        self.show_questions(db, conversation_id).await;
        collab.questions_changed(conversation_id).await;
        self.wait_for_answer(db, collab, conversation_id, &id, deadline, gone)
            .await
    }

    async fn wait_for_answer(
        &self,
        db: &DatabaseConnection,
        collab: &Collab,
        conversation_id: i32,
        id: &str,
        deadline: Option<Instant>,
        gone: CancellationToken,
    ) -> AskAnswer {
        loop {
            let moved = self.kept_questions.moved.notified();
            tokio::pin!(moved);
            // From here on, so that nothing between the look and the wait is
            // missed.
            moved.as_mut().enable();
            match kept::get(db, id).await {
                Ok(Some(row)) => match row.state {
                    QuestionState::Attached => {}
                    QuestionState::Answered => {
                        return self.answer_for_call(db, collab, &row, &gone).await;
                    }
                    QuestionState::Detached => return AskAnswer::Waiting,
                    QuestionState::Closed => return not_asked(),
                },
                Ok(None) => return not_asked(),
                Err(error) => log("a question was not read", id, &error),
            }
            let over = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            let leaves = tokio::select! {
                () = &mut moved => false,
                () = tokio::time::sleep(LOOK) => false,
                () = over => true,
                () = gone.cancelled() => true,
            };
            if !leaves {
                continue;
            }
            match kept::detach(db, id).await {
                Ok(true) => {
                    collab.questions_changed(conversation_id).await;
                    return AskAnswer::Waiting;
                }
                // Settled at the same moment: the next look says how.
                Ok(false) => {}
                Err(error) => {
                    log("a question was not kept for later", id, &error);
                    return AskAnswer::Waiting;
                }
            }
        }
    }

    /// The answer to `row` as the result of the call that asked. It may have
    /// been given up on as such: then it comes as a message.
    async fn answer_for_call(
        &self,
        db: &DatabaseConnection,
        collab: &Collab,
        row: &Model,
        gone: &CancellationToken,
    ) -> AskAnswer {
        let message = match collab_service::answer_to(db, &row.id).await {
            Ok(message) => message,
            Err(error) => {
                log("an answer was not read", &row.id, &error);
                None
            }
        };
        let delivery_id = message
            .filter(|message| {
                message.state == MessageState::Sending
                    && message.channel == Some(Channel::ToolResult)
            })
            .and_then(|message| message.delivery_id);
        let outcome = answer_of(row).and_then(|resolution| resolution.answer);
        let (Some(delivery_id), Some(outcome)) = (delivery_id, outcome) else {
            return AskAnswer::Waiting;
        };
        if gone.is_cancelled() {
            collab.answer_lost(&delivery_id).await;
            return AskAnswer::Waiting;
        }
        AskAnswer::Answered {
            outcome,
            delivery_id: Some(delivery_id),
        }
    }

    /// The user has a word for the agent on `connection_id`, which goes before
    /// what it asked them: a call that waits for their answer returns, or the
    /// agent wouldn't come to read it. The question stays.
    pub async fn let_calls_go(&self, connection_id: &str) {
        let live = self.live_connection(connection_id).await;
        let conversation_id = live.and_then(|live| live.conversation_id);
        if let (Some(collab), Some(id)) = (self.collab(), conversation_id) {
            collab.calls_gone(id, Utc::now()).await;
        }
    }

    /// Answer the kept question `id` (`pending_question_service::is_kept`), or
    /// skip it. The first answer counts, whoever gives it and wherever.
    #[codeg_macros::boxed_async]
    pub async fn answer_kept(
        &self,
        id: &str,
        answer: &QuestionAnswer,
        origin: AnswerOrigin,
    ) -> Result<AnswerOutcome, DbError> {
        let (Some(db), Some(collab)) = (self.selection.db(), self.collab()) else {
            return Ok(AnswerOutcome::Withdrawn);
        };
        let Some(row) = kept::get(db, id).await? else {
            return Ok(AnswerOutcome::Withdrawn);
        };
        if !QuestionState::OPEN.contains(&row.state) {
            return Ok(too_late(&row));
        }
        let questions = questions_of(&row);
        let mut outcome = build_outcome(&questions, answer);
        if outcome.answers.is_empty() {
            outcome = skipped();
        }
        let resolution = AnswerResolution {
            answer: Some(serde_json::json!(outcome)),
            origin: Some(origin),
            at: Utc::now(),
        };
        let written = serde_json::json!(resolution).to_string();
        let counts = if outcome.declined {
            kept::skip(db, id, written).await?
        } else {
            let sent = collab.answered(id, written, message_of(&outcome)).await?;
            sent.is_some()
        };
        if !counts {
            let row = kept::get(db, id).await?;
            return Ok(row.as_ref().map_or(AnswerOutcome::Withdrawn, too_late));
        }
        let resolution = told(&questions, resolution);
        self.record_settled(id, resolution.clone());
        self.show_questions(db, row.conversation_id).await;
        if outcome.declined {
            collab.questions_changed(row.conversation_id).await;
        }
        Ok(AnswerOutcome::Answered(resolution))
    }

    /// Whether a connection shows a kept question of `conversation_id`.
    pub(crate) async fn shows_question(&self, conversation_id: i32) -> bool {
        let shown = self.kept_questions.shown.lock().await;
        shown
            .values()
            .any(|card| card.conversation_id == conversation_id)
    }

    /// Have the connection of `conversation_id` show the questions the user
    /// hasn't answered, and no other of those kept. Does nothing where that is
    /// so already.
    pub(crate) async fn show_questions(&self, db: &DatabaseConnection, conversation_id: i32) {
        self.show_what_is_kept(db, conversation_id).await;
        self.kept_questions.moved.notify_waiters();
    }

    async fn show_what_is_kept(&self, db: &DatabaseConnection, conversation_id: i32) {
        // Held to the end: two at a time would show one twice.
        let mut shown = self.kept_questions.shown.lock().await;
        // Before its session is open a connection takes no cards.
        let live = self
            .connection_of(conversation_id)
            .await
            .filter(|live| session_host::of(&live.id).is_none_or(|host| host.is_open()));
        // Those on a connection that is gone went with it.
        shown.retain(|_, card| {
            card.conversation_id != conversation_id
                || live
                    .as_ref()
                    .is_some_and(|live| live.id == card.connection_id)
        });
        let Some(live) = live else {
            return;
        };
        let open = match kept::open_in(db, conversation_id).await {
            Ok(open) => open,
            Err(error) => return log("the questions were not read", "", &error),
        };
        let settled: Vec<String> = shown
            .iter()
            .filter(|(id, card)| {
                card.conversation_id == conversation_id && open.iter().all(|row| row.id != **id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in settled {
            if let Some(card) = shown.remove(&id) {
                take_away(db, &live, &id, card).await;
            }
        }
        for row in &open {
            if shown.contains_key(&row.id) && is_there(&live, &row.id) {
                continue;
            }
            if let Some(card) = show(&live, row).await {
                shown.insert(row.id.clone(), card);
            }
        }
        // The state has room for one. The transcript of a hosted connection
        // looks after that itself.
        let last = open.iter().rev().find_map(|row| {
            let card = shown.get(&row.id)?;
            Some((row.id.clone(), card.questions.clone()))
        });
        let (Some((question_id, questions)), None) = (last, hosted::of(&live.id)) else {
            return;
        };
        let mut state = live.state.write().await;
        if state.pending_question.is_none() {
            state.apply_event(&AcpEvent::QuestionRequest {
                question_id,
                questions,
            });
        }
    }
}

/// Whether the card of `id` is still on `live`: one goes with the session of a
/// hosted connection when another takes its place.
fn is_there(live: &LiveConnection, id: &str) -> bool {
    hosted::of(&live.id).is_none_or(|hosted| {
        hosted.shell().read_transcript(|transcript| {
            let mut open = transcript.open_requests().iter();
            open.any(|request| request.request_id.as_str() == id)
        })
    })
}

async fn show(live: &LiveConnection, row: &Model) -> Option<Shown> {
    let questions = questions_of(row);
    let card = match hosted::of(&live.id) {
        Some(hosted) => match hosted.shell().ask(&row.id, questions.clone()) {
            Ok(card) => Some(card),
            // Its session is changing; the next look shows it.
            Err(error) => {
                tracing::debug!(target: "codeg_lib::acp::kept_questions",
                    connection_id = %live.id, %error, "[ask] a question could not be shown yet");
                return None;
            }
        },
        None => {
            let event = AcpEvent::QuestionRequest {
                question_id: row.id.clone(),
                questions: questions.clone(),
            };
            emit_with_state(&live.state, &live.emitter, event).await;
            None
        }
    };
    Some(Shown {
        conversation_id: row.conversation_id,
        connection_id: live.id.clone(),
        questions,
        card,
    })
}

/// The question of `card` was settled: its card goes, saying how.
async fn take_away(db: &DatabaseConnection, live: &LiveConnection, id: &str, card: Shown) {
    let row = kept::get(db, id).await.ok().flatten();
    let resolution = match row.as_ref().and_then(answer_of) {
        Some(answered) => told(&card.questions, answered),
        None => AnswerResolution::withdrawn(),
    };
    if let Some(hosted) = hosted::of(&live.id) {
        let shell = hosted.shell();
        let outcome = resolution.answer.clone();
        let outcome =
            outcome.and_then(|answer| serde_json::from_value::<QuestionOutcome>(answer).ok());
        if let Some(outcome) = outcome {
            let origin = resolution
                .origin
                .as_ref()
                .map_or(ContractOrigin::Other, contract_origin);
            // What the card says goes on to the rest of Codeg by itself.
            if shell.settle_card(id, replies(&card.questions, outcome), origin) {
                return;
            }
        }
        // That a card is taken back says nothing of the question: it goes with
        // its session, too.
        drop(card.card);
        shell.told().await;
    }
    let event = AcpEvent::QuestionResolved {
        question_id: id.to_owned(),
        resolution: Some(resolution),
    };
    emit_with_state(&live.state, &live.emitter, event).await;
}

#[cfg(test)]
#[path = "kept_questions_tests.rs"]
mod tests;
