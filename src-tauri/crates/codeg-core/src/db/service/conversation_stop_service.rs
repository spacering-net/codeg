//! Conversations stopped because their source can't be used: the card, the
//! wait for a reset, and the push to the phone all read these rows, so a
//! restart loses none of them.
//!
//! At most one a conversation. Whoever acts on one takes it first
//! ([`take`]), which works for one of them only, so an answer on the phone
//! and one on the desktop, or a timer and a cancel, never both go on. The row
//! is gone once the turn that goes on produces output ([`clear`]).

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AgentInstanceId, Failure, OutReason, StopOwner};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::db::entities::conversation_stop::{ActiveModel, Column, Entity};
use crate::db::error::DbError;

pub use crate::db::entities::conversation_stop::{Model, StopState};

/// A conversation that stopped.
#[derive(Debug, Clone)]
pub struct NewStop {
    pub conversation_id: i32,
    /// The turn's attempt that stopped (`<turn>/<attempt>`).
    pub attempt_id: String,
    pub instance: AgentInstanceId,
    pub reason: OutReason,
    /// When the source is expected back, when known.
    pub until: Option<DateTime<Utc>>,
    /// `Taken` when it is acted on right away.
    pub state: StopState,
    pub failure: Option<Failure>,
    /// The message that was on its way.
    pub input: Option<Value>,
    /// Whether the agent got it, and whether it had begun to answer.
    pub evidence: Option<Value>,
    pub owner: Option<StopOwner>,
    /// Nobody is there to ask.
    pub unattended: bool,
}

fn wire<T: Serialize>(what: &str, value: &T) -> Result<String, DbError> {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => Ok(text),
        Ok(other) => Ok(other.to_string()),
        Err(e) => Err(DbError::Validation(format!("{what}: {e}"))),
    }
}

fn read<T: DeserializeOwned>(row: &Model, what: &str, raw: Option<&str>) -> Option<T> {
    let raw = raw?;
    serde_json::from_str(raw)
        .inspect_err(|error| {
            tracing::warn!(target: "codeg_lib::db::service::conversation_stop_service",
                conversation_id = row.conversation_id,
                what,
                %error,
                "conversation stop: unreadable value read as none"
            );
        })
        .ok()
}

/// Why `row` stopped.
pub fn reason_of(row: &Model) -> OutReason {
    serde_json::from_value(Value::String(row.reason.clone())).unwrap_or(OutReason::Other)
}

/// The source `row` stopped on.
pub fn instance_of(row: &Model) -> Option<AgentInstanceId> {
    row.instance.parse().ok()
}

pub fn failure_of(row: &Model) -> Option<Failure> {
    read(row, "failure", row.failure_json.as_deref())
}

pub fn input_of<T: DeserializeOwned>(row: &Model) -> Option<T> {
    read(row, "input", row.input_json.as_deref())
}

pub fn evidence_of<T: DeserializeOwned>(row: &Model) -> Option<T> {
    read(row, "evidence", row.evidence_json.as_deref())
}

/// What `row` belongs to.
pub fn owner_of(row: &Model) -> Option<StopOwner> {
    read(row, "owner", row.task_ref_json.as_deref())
}

/// Record that a conversation stopped, in place of an earlier stop of it.
pub async fn put<C: ConnectionTrait>(conn: &C, stop: NewStop) -> Result<Model, DbError> {
    let now = Utc::now();
    let json = |what: &str, value: Option<Value>| {
        value
            .map(|value| serde_json::to_string(&value))
            .transpose()
            .map_err(|e| DbError::Validation(format!("{what}: {e}")))
    };
    let conversation_id = stop.conversation_id;
    Entity::insert(ActiveModel {
        conversation_id: Set(conversation_id),
        attempt_id: Set(stop.attempt_id),
        instance: Set(stop.instance.to_string()),
        reason: Set(wire("reason", &stop.reason)?),
        until: Set(stop.until),
        state: Set(stop.state),
        failure_json: Set(stop.failure.map(|f| wire("failure", &f)).transpose()?),
        input_json: Set(json("input", stop.input)?),
        evidence_json: Set(json("evidence", stop.evidence)?),
        task_ref_json: Set(stop.owner.map(|o| wire("owner", &o)).transpose()?),
        unattended: Set(stop.unattended),
        created_at: Set(now),
        updated_at: Set(now),
    })
    .on_conflict(
        OnConflict::column(Column::ConversationId)
            .update_columns([
                Column::AttemptId,
                Column::Instance,
                Column::Reason,
                Column::Until,
                Column::State,
                Column::FailureJson,
                Column::InputJson,
                Column::EvidenceJson,
                Column::TaskRefJson,
                Column::Unattended,
                Column::CreatedAt,
                Column::UpdatedAt,
            ])
            .to_owned(),
    )
    .exec_without_returning(conn)
    .await?;
    get(conn, conversation_id)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("stop of conversation {conversation_id}")))
}

pub async fn get<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<Model>, DbError> {
    Ok(Entity::find_by_id(conversation_id).one(conn).await?)
}

/// Whether the conversation waits for its source, or asks: its work goes on
/// later, whatever becomes of the turn that stopped. Not while someone acts on
/// it.
pub async fn rests<C: ConnectionTrait>(conn: &C, conversation_id: i32) -> Result<bool, DbError> {
    let stop = get(conn, conversation_id).await?;
    Ok(stop.is_some_and(|stop| stop.state != StopState::Taken))
}

/// Every stop, the oldest first.
pub async fn list<C: ConnectionTrait>(conn: &C) -> Result<Vec<Model>, DbError> {
    Ok(Entity::find()
        .order_by_asc(Column::CreatedAt)
        .order_by_asc(Column::ConversationId)
        .all(conn)
        .await?)
}

/// The waits, the one due first in front.
pub async fn waiting<C: ConnectionTrait>(conn: &C) -> Result<Vec<Model>, DbError> {
    Ok(Entity::find()
        .filter(Column::State.eq(StopState::Waiting))
        .order_by_asc(Column::Until)
        .all(conn)
        .await?)
}

/// Move the stop `attempt_id` of a conversation from `from` to `to`, with
/// `until` set when one is given. `false` when it isn't there or isn't in
/// `from` any more: someone else acted on it.
pub async fn change<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    attempt_id: &str,
    from: StopState,
    to: StopState,
    until: Option<DateTime<Utc>>,
) -> Result<bool, DbError> {
    let mut update = Entity::update_many()
        .col_expr(Column::State, Expr::value(to))
        .col_expr(Column::UpdatedAt, Expr::value(Utc::now()));
    if let Some(until) = until {
        update = update.col_expr(Column::Until, Expr::value(until));
    }
    let done = update
        .filter(Column::ConversationId.eq(conversation_id))
        .filter(Column::AttemptId.eq(attempt_id))
        .filter(Column::State.eq(from))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// Keep `evidence` with the stop `attempt_id` of a conversation, whatever
/// becomes of it. `false` when it isn't there any more.
pub async fn note<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    attempt_id: &str,
    evidence: &Value,
) -> Result<bool, DbError> {
    let done = Entity::update_many()
        .col_expr(Column::EvidenceJson, Expr::value(evidence.to_string()))
        .col_expr(Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(Column::ConversationId.eq(conversation_id))
        .filter(Column::AttemptId.eq(attempt_id))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// Take a stop to act on it, from the state it was read in.
pub async fn take<C: ConnectionTrait>(conn: &C, stop: &Model) -> Result<bool, DbError> {
    if stop.state == StopState::Taken {
        return Ok(false);
    }
    change(
        conn,
        stop.conversation_id,
        &stop.attempt_id,
        stop.state,
        StopState::Taken,
        None,
    )
    .await
}

/// The stop is over: it went on, the user moved on, or its work ended. With
/// `attempt_id`, only when it is still that one.
pub async fn clear<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    attempt_id: Option<&str>,
) -> Result<bool, DbError> {
    let mut gone = Entity::delete_many().filter(Column::ConversationId.eq(conversation_id));
    if let Some(attempt_id) = attempt_id {
        gone = gone.filter(Column::AttemptId.eq(attempt_id));
    }
    Ok(gone.exec(conn).await?.rows_affected > 0)
}

/// At startup: whatever was being acted on when Codeg ended asks again, as it
/// may have been sent or not.
pub async fn ask_again<C: ConnectionTrait>(conn: &C) -> Result<u64, DbError> {
    let done = Entity::update_many()
        .col_expr(Column::State, Expr::value(StopState::Asking))
        .col_expr(Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(Column::State.eq(StopState::Taken))
        .exec(conn)
        .await?;
    Ok(done.rows_affected)
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::FailureClass;
    use serde_json::json;

    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::models::agent::AgentType;

    fn stop(conversation_id: i32, attempt: &str) -> NewStop {
        NewStop {
            conversation_id,
            attempt_id: attempt.to_owned(),
            instance: "codex@work".parse().expect("an id"),
            reason: OutReason::UsageLimit,
            until: DateTime::from_timestamp(1_800_000_000, 0),
            state: StopState::Asking,
            failure: None,
            input: Some(json!({"text": "go on"})),
            evidence: None,
            owner: Some(StopOwner::WorkTask { task_id: 7 }),
            unattended: false,
        }
    }

    #[tokio::test]
    async fn a_stop_reads_back_as_it_was_put() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/stops").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        let failure: Failure = serde_json::from_value(json!({
            "class": "usage_limit",
            "message": "You've hit your limit",
        }))
        .unwrap();
        let row = put(
            &db.conn,
            NewStop {
                failure: Some(failure.clone()),
                ..stop(id, "t1/1")
            },
        )
        .await
        .unwrap();
        assert_eq!(reason_of(&row), OutReason::UsageLimit);
        assert_eq!(instance_of(&row).unwrap().to_string(), "codex@work");
        assert_eq!(failure_of(&row).unwrap().class, FailureClass::UsageLimit);
        assert_eq!(input_of::<Value>(&row), Some(json!({"text": "go on"})));
        assert_eq!(evidence_of::<Value>(&row), None);
        assert_eq!(owner_of(&row), Some(StopOwner::WorkTask { task_id: 7 }));

        // The next one of the conversation takes its place.
        let next = put(&db.conn, stop(id, "t2/1")).await.unwrap();
        assert_eq!(next.attempt_id, "t2/1");
        assert_eq!(failure_of(&next), None);
        assert_eq!(list(&db.conn).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn only_one_of_two_takes_it() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/twice").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        let row = put(&db.conn, stop(id, "t1/1")).await.unwrap();
        assert!(take(&db.conn, &row).await.unwrap());
        assert!(!take(&db.conn, &row).await.unwrap(), "read before the first");
        let taken = get(&db.conn, id).await.unwrap().unwrap();
        assert!(!take(&db.conn, &taken).await.unwrap(), "someone has it");
        assert!(note(&db.conn, id, "t1/1", &json!({"waits": 1})).await.unwrap());
        assert!(!note(&db.conn, id, "t0/1", &json!({"waits": 2})).await.unwrap());
        let noted = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(noted.state, StopState::Taken);
        assert_eq!(evidence_of::<Value>(&noted), Some(json!({"waits": 1})));

        // An answer meant for an earlier stop does nothing.
        let next = put(&db.conn, stop(id, "t2/1")).await.unwrap();
        assert!(!take(&db.conn, &row).await.unwrap());
        assert!(!clear(&db.conn, id, Some("t1/1")).await.unwrap());
        let until = DateTime::from_timestamp(1_900_000_000, 0);
        let wait = |from| {
            change(
                &db.conn,
                id,
                &next.attempt_id,
                from,
                StopState::Waiting,
                until,
            )
        };
        assert!(wait(StopState::Asking).await.unwrap());
        assert!(!wait(StopState::Asking).await.unwrap());
        let waits = waiting(&db.conn).await.unwrap();
        assert_eq!(waits.len(), 1);
        assert_eq!(waits[0].until, until);
        assert!(clear(&db.conn, id, None).await.unwrap());
        assert_eq!(get(&db.conn, id).await.unwrap(), None);
    }

    #[tokio::test]
    async fn one_taken_when_codeg_ended_asks_again() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/restart").await;
        let taken = seed_conversation(&db, folder, AgentType::Codex).await;
        let waits = seed_conversation(&db, folder, AgentType::Codex).await;
        let row = put(&db.conn, stop(taken, "a/1")).await.unwrap();
        take(&db.conn, &row).await.unwrap();
        put(
            &db.conn,
            NewStop {
                state: StopState::Waiting,
                ..stop(waits, "b/1")
            },
        )
        .await
        .unwrap();
        assert_eq!(ask_again(&db.conn).await.unwrap(), 1);
        let mut states = Vec::new();
        for id in [taken, waits] {
            states.push(get(&db.conn, id).await.unwrap().unwrap().state);
        }
        assert_eq!(states, [StopState::Asking, StopState::Waiting]);
    }
}
