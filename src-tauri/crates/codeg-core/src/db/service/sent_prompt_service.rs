//! What became of a message a client sent, by the id the client gave it
//! (`client_message_id`): noted before the message goes to the agent, and again
//! once the agent has it. A client that didn't hear the answer asks with the id
//! ([`get`]); noted but not confirmed, and nothing is on its way any more:
//! nobody knows.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set};

use crate::db::entities::sent_prompt::{ActiveModel, Column, Entity, Model};
use crate::db::error::DbError;

/// The message goes to the agent now: since when it is noted, which tells this
/// sending from a later one under the same id ([`take_back`]). `None`: one with
/// this id was noted before, and stays as it is.
pub async fn note_sent<C: ConnectionTrait>(
    conn: &C,
    client_message_id: &str,
    conversation_id: i32,
) -> Result<Option<DateTime<Utc>>, DbError> {
    let sent_at = Utc::now();
    let row = ActiveModel {
        client_message_id: Set(client_message_id.to_owned()),
        conversation_id: Set(conversation_id),
        sent_at: Set(sent_at),
        confirmed_at: Set(None),
    };
    let added = Entity::insert(row)
        .on_conflict(
            OnConflict::column(Column::ClientMessageId)
                .do_nothing()
                .to_owned(),
        )
        .exec_without_returning(conn)
        .await?;
    Ok((added > 0).then_some(sent_at))
}

/// The agent has the message.
pub async fn note_confirmed<C: ConnectionTrait>(
    conn: &C,
    client_message_id: &str,
) -> Result<(), DbError> {
    Entity::update_many()
        .col_expr(Column::ConfirmedAt, Expr::value(Utc::now()))
        .filter(Column::ClientMessageId.eq(client_message_id))
        .filter(Column::ConfirmedAt.is_null())
        .exec(conn)
        .await?;
    Ok(())
}

/// The message certainly didn't reach the agent: it may be sent again under the
/// same id.
pub async fn forget<C: ConnectionTrait>(
    conn: &C,
    client_message_id: &str,
) -> Result<(), DbError> {
    Entity::delete_many()
        .filter(Column::ClientMessageId.eq(client_message_id))
        .filter(Column::ConfirmedAt.is_null())
        .exec(conn)
        .await?;
    Ok(())
}

/// [`forget`] the sending noted at `sent_at`. The message may have been sent again
/// since, under the same id: that one stays.
pub async fn take_back<C: ConnectionTrait>(
    conn: &C,
    client_message_id: &str,
    sent_at: DateTime<Utc>,
) -> Result<(), DbError> {
    Entity::delete_many()
        .filter(Column::ClientMessageId.eq(client_message_id))
        .filter(Column::SentAt.eq(sent_at))
        .filter(Column::ConfirmedAt.is_null())
        .exec(conn)
        .await?;
    Ok(())
}

pub async fn get<C: ConnectionTrait>(
    conn: &C,
    client_message_id: &str,
) -> Result<Option<Model>, DbError> {
    Ok(Entity::find_by_id(client_message_id.to_owned())
        .one(conn)
        .await?)
}

/// Forget what was sent before `before`; how many that were.
pub async fn forget_before<C: ConnectionTrait>(
    conn: &C,
    before: DateTime<Utc>,
) -> Result<u64, DbError> {
    let gone = Entity::delete_many()
        .filter(Column::SentAt.lt(before))
        .exec(conn)
        .await?;
    Ok(gone.rows_affected)
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::models::agent::AgentType;

    #[tokio::test]
    async fn a_message_is_noted_once_and_confirmed_once() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/sent").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        let conn = &db.conn;
        assert_eq!(get(conn, "m-1").await.unwrap(), None);
        let sent_at = note_sent(conn, "m-1", id).await.unwrap();
        assert!(sent_at.is_some());
        assert_eq!(note_sent(conn, "m-1", id).await.unwrap(), None);

        let noted = get(conn, "m-1").await.unwrap().expect("noted");
        assert_eq!((noted.conversation_id, noted.confirmed_at), (id, None));
        assert_eq!(Some(noted.sent_at), sent_at);
        note_confirmed(conn, "m-1").await.unwrap();
        let had = get(conn, "m-1").await.unwrap().unwrap().confirmed_at;
        assert!(had.is_some());
        note_confirmed(conn, "m-1").await.unwrap();
        assert_eq!(get(conn, "m-1").await.unwrap().unwrap().confirmed_at, had);
        // What the agent has isn't forgotten as unsent.
        forget(conn, "m-1").await.unwrap();
        assert!(get(conn, "m-1").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn what_never_went_out_is_forgotten_and_old_ones_go() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/unsent").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        let conn = &db.conn;
        let first = note_sent(conn, "m-1", id).await.unwrap().expect("noted");
        forget(conn, "m-1").await.unwrap();
        let second = note_sent(conn, "m-1", id).await.unwrap().expect("noted");
        // Late news of the first sending is none of the second.
        take_back(conn, "m-1", first).await.unwrap();
        assert!(get(conn, "m-1").await.unwrap().is_some());
        take_back(conn, "m-1", second).await.unwrap();
        assert_eq!(get(conn, "m-1").await.unwrap(), None);
        note_sent(conn, "m-1", id).await.unwrap();

        let now = Utc::now();
        let day = Duration::days(1);
        assert_eq!(forget_before(conn, now - day).await.unwrap(), 0);
        assert_eq!(forget_before(conn, now + day).await.unwrap(), 1);
        assert_eq!(get(conn, "m-1").await.unwrap(), None);
    }
}
