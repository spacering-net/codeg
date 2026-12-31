//! The questions agents asked the user with `ask_user_question`. One outlives
//! the tool call that asked, the turn and the connection: until the user
//! answers or skips it, or its conversation is stopped or deleted.
//!
//! Every change is made from the state it is allowed from, so of an answer, a
//! skip, a stop and a call that runs out only one counts.

use chrono::Utc;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, Set,
};

use super::collab_service::{self, MessageRow};
use crate::db::begin_write;
use crate::db::entities::pending_question::{ActiveModel, Column, Entity};
use crate::db::error::DbError;

pub use crate::db::entities::pending_question::{Model, QuestionState};

/// What the ids of these questions begin with. The requests an agent makes
/// itself have others, so whoever has an id knows where its answer goes.
/// `src/lib/kept-questions.ts` knows it too.
const ID_PREFIX: &str = "cq-";

pub fn new_id() -> String {
    format!("{ID_PREFIX}{}", uuid::Uuid::new_v4().simple())
}

/// Whether `id` is one of these questions', answered or not.
pub fn is_kept(id: &str) -> bool {
    id.starts_with(ID_PREFIX)
}

/// Keep a question whose call waits for the answer. `questions`: JSON.
pub async fn ask<C: ConnectionTrait>(
    conn: &C,
    id: &str,
    conversation_id: i32,
    questions: String,
    for_input: Option<String>,
) -> Result<Model, DbError> {
    let row = ActiveModel {
        id: Set(id.to_owned()),
        conversation_id: Set(conversation_id),
        state: Set(QuestionState::Attached),
        questions: Set(questions),
        answer: Set(None),
        for_input: Set(for_input),
        created_at: Set(Utc::now()),
        settled_at: Set(None),
    };
    Ok(row.insert(conn).await?)
}

/// [`ask`], unless `conversation_id` was stopped since its
/// `collab_service::stop_epoch` read `epoch`: whether it is kept. In one step,
/// so a stop either closes the question or keeps it from being asked.
pub async fn ask_unless_stopped(
    conn: &DatabaseConnection,
    epoch: i32,
    id: &str,
    conversation_id: i32,
    questions: String,
    for_input: Option<String>,
) -> Result<bool, DbError> {
    let txn = begin_write(conn).await?;
    if collab_service::stop_epoch(&txn, conversation_id).await? != epoch {
        return Ok(false);
    }
    ask(&txn, id, conversation_id, questions, for_input).await?;
    txn.commit().await?;
    Ok(true)
}

pub async fn get<C: ConnectionTrait>(conn: &C, id: &str) -> Result<Option<Model>, DbError> {
    Ok(Entity::find_by_id(id).one(conn).await?)
}

/// What the user hasn't answered yet in `conversation_id`, the oldest first.
pub async fn open_in<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Vec<Model>, DbError> {
    Ok(Entity::find()
        .filter(Column::ConversationId.eq(conversation_id))
        .filter(Column::State.is_in(QuestionState::OPEN))
        .order_by_asc(Column::CreatedAt)
        .all(conn)
        .await?)
}

/// Every question nobody answered yet.
pub async fn all_open<C: ConnectionTrait>(conn: &C) -> Result<Vec<Model>, DbError> {
    Ok(Entity::find()
        .filter(Column::State.is_in(QuestionState::OPEN))
        .order_by_asc(Column::CreatedAt)
        .all(conn)
        .await?)
}

/// The call that asked returned, or is gone; the question stays. Whether it
/// still waited.
pub async fn detach<C: ConnectionTrait>(conn: &C, id: &str) -> Result<bool, DbError> {
    let done = Entity::update_many()
        .col_expr(Column::State, Expr::value(QuestionState::Detached))
        .filter(Column::Id.eq(id))
        .filter(Column::State.eq(QuestionState::Attached))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// The calls of `conversation_id` that asked before `at` are gone. Whether any
/// still waited.
pub async fn detach_asked_before<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    at: chrono::DateTime<Utc>,
) -> Result<bool, DbError> {
    let done = Entity::update_many()
        .col_expr(Column::State, Expr::value(QuestionState::Detached))
        .filter(Column::ConversationId.eq(conversation_id))
        .filter(Column::State.eq(QuestionState::Attached))
        .filter(Column::CreatedAt.lt(at))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// No call of an earlier runtime waits any more. For its start.
pub async fn detach_all_of<C: ConnectionTrait>(
    conn: &C,
    conversation_ids: Vec<i32>,
) -> Result<(), DbError> {
    Entity::update_many()
        .col_expr(Column::State, Expr::value(QuestionState::Detached))
        .filter(Column::ConversationId.is_in(conversation_ids))
        .filter(Column::State.eq(QuestionState::Attached))
        .exec(conn)
        .await?;
    Ok(())
}

/// The user answered: kept together with the message that takes the answer to
/// the agent, so it can't get lost between the two. `body`: that message;
/// `answer`: JSON. `None` when somebody was first.
pub async fn answer(
    conn: &DatabaseConnection,
    id: &str,
    answer: String,
    body: String,
) -> Result<Option<(Model, MessageRow)>, DbError> {
    let txn = begin_write(conn).await?;
    let Some(row) = get(&txn, id)
        .await?
        .filter(|row| QuestionState::OPEN.contains(&row.state))
    else {
        return Ok(None);
    };
    settle(&txn, id, QuestionState::Answered, Some(answer)).await?;
    let returning = row.state == QuestionState::Attached;
    let sent =
        collab_service::put_answer(&txn, row.conversation_id, id, body, returning).await?;
    txn.commit().await?;
    Ok(Some((row, sent)))
}

/// The user skipped it, as `answer` says (JSON). The call that asked gets that,
/// if it still waits; nobody else is told. Whether it was still open.
pub async fn skip<C: ConnectionTrait>(
    conn: &C,
    id: &str,
    answer: String,
) -> Result<bool, DbError> {
    settle(conn, id, QuestionState::Closed, Some(answer)).await
}

/// Over with its conversation. Whether it was still open.
pub async fn close<C: ConnectionTrait>(conn: &C, id: &str) -> Result<bool, DbError> {
    settle(conn, id, QuestionState::Closed, None).await
}

/// [`close`] for every open one of `conversation_id`. Their ids.
pub async fn close_all_in(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Vec<String>, DbError> {
    let mut closed = Vec::new();
    for row in open_in(conn, conversation_id).await? {
        if close(conn, &row.id).await? {
            closed.push(row.id);
        }
    }
    Ok(closed)
}

async fn settle<C: ConnectionTrait>(
    conn: &C,
    id: &str,
    to: QuestionState,
    answer: Option<String>,
) -> Result<bool, DbError> {
    let done = Entity::update_many()
        .col_expr(Column::State, Expr::value(to))
        .col_expr(Column::Answer, Expr::value(answer))
        .col_expr(Column::SettledAt, Expr::value(Utc::now()))
        .filter(Column::Id.eq(id))
        .filter(Column::State.is_in(QuestionState::OPEN))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::entities::collab_message::{Channel, MessageState};
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::models::AgentType;

    async fn asked(id: &str) -> (crate::db::AppDatabase, i32) {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/questions").await;
        let conversation = seed_conversation(&db, folder, AgentType::Codex).await;
        ask(&db.conn, id, conversation, "[]".into(), None).await.unwrap();
        (db, conversation)
    }

    #[tokio::test]
    async fn an_answer_goes_with_the_call_that_waits_for_it() {
        let (db, conversation) = asked("q1").await;
        let (row, sent) = answer(&db.conn, "q1", "{}".into(), "Blue".into())
            .await
            .unwrap()
            .expect("the first answer counts");
        assert_eq!(row.state, QuestionState::Attached);
        assert_eq!(sent.to_id, conversation);
        assert_eq!(sent.state, MessageState::Sending);
        assert_eq!(sent.channel, Some(Channel::ToolResult));
        assert!(sent.delivery_id.is_some());
        assert!(answer(&db.conn, "q1", "{}".into(), "Red".into()).await.unwrap().is_none());
        assert!(!close(&db.conn, "q1").await.unwrap());
    }

    #[tokio::test]
    async fn an_answer_after_the_call_went_waits_as_a_message() {
        let (db, conversation) = asked("q1").await;
        assert!(detach(&db.conn, "q1").await.unwrap());
        assert!(!detach(&db.conn, "q1").await.unwrap());
        assert_eq!(open_in(&db.conn, conversation).await.unwrap().len(), 1);
        let (_, sent) = answer(&db.conn, "q1", "{}".into(), "Blue".into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sent.state, MessageState::Pending);
        assert_eq!(
            collab_service::inbox(&db.conn, conversation).await.unwrap(),
            [sent]
        );
        assert!(open_in(&db.conn, conversation).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_skipped_question_leaves_no_message() {
        let (db, conversation) = asked("q1").await;
        assert!(detach(&db.conn, "q1").await.unwrap());
        assert!(skip(&db.conn, "q1", "{}".into()).await.unwrap());
        assert!(!skip(&db.conn, "q1", "{}".into()).await.unwrap());
        let row = get(&db.conn, "q1").await.unwrap().unwrap();
        assert_eq!(row.state, QuestionState::Closed);
        assert_eq!(row.answer.as_deref(), Some("{}"));
        assert!(collab_service::inbox(&db.conn, conversation).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_turn_that_ends_lets_go_of_the_questions_asked_in_it() {
        let (db, conversation) = asked("q1").await;
        let asked_at = get(&db.conn, "q1").await.unwrap().unwrap().created_at;
        // One asked after it ended is the next turn's.
        assert!(!detach_asked_before(&db.conn, conversation, asked_at).await.unwrap());
        let later = asked_at + chrono::Duration::seconds(1);
        assert!(detach_asked_before(&db.conn, conversation, later).await.unwrap());
        assert!(!detach_asked_before(&db.conn, conversation, later).await.unwrap());
        let row = get(&db.conn, "q1").await.unwrap().unwrap();
        assert_eq!(row.state, QuestionState::Detached);
    }

    #[tokio::test]
    async fn a_question_asked_as_its_conversation_is_stopped_is_not_kept() {
        let (db, conversation) = asked("q1").await;
        let conn = &db.conn;
        let ask = |epoch, id| ask_unless_stopped(conn, epoch, id, conversation, "[]".into(), None);
        let before = collab_service::stop_epoch(conn, conversation).await.unwrap();
        assert!(ask(before, "q2").await.unwrap());
        collab_service::stop_alone(conn, conversation).await.unwrap();
        assert!(!ask(before, "q3").await.unwrap());
        assert!(open_in(conn, conversation).await.unwrap().is_empty());
        // In a conversation that has its row, too.
        let before = collab_service::stop_epoch(conn, conversation).await.unwrap();
        collab_service::pause_root(conn, conversation).await.unwrap();
        assert!(!ask(before, "q4").await.unwrap());
        let now = collab_service::stop_epoch(conn, conversation).await.unwrap();
        assert!(ask(now, "q5").await.unwrap());
    }

    #[test]
    fn an_id_tells_a_kept_question_from_an_agents_own() {
        assert!(is_kept(&new_id()));
        assert!(!is_kept("g1:3"));
        assert!(!is_kept(&uuid::Uuid::new_v4().to_string()));
    }
}
