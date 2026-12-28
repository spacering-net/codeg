//! What a conversation remembers about its source beside the one it is on
//! (`conversation.agent_instance`): the one picked for its next message, what
//! its last turn really ran on, and why it is on the one it is on. One row a
//! conversation, made by the first thing there is to remember; it goes with
//! its conversation.
//!
//! A value this build can't read is nothing remembered, never an error: a
//! conversation always opens.

use chrono::Utc;
use codeg_protocol::agent::{AgentInstanceId, LastRoute, PickReason, SwitchStart};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, NotSet, QueryFilter, Set};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::db::entities::conversation_source::{ActiveModel, Column, Entity, Model};
use crate::db::error::DbError;

/// The source the next message goes out on, and what was picked with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSource {
    pub instance: AgentInstanceId,
    pub model: Option<String>,
    /// What another agent starts with.
    pub start: SwitchStart,
    /// The user agreed that the background work ends with the switch.
    pub stops_work: bool,
}

impl NextSource {
    pub fn new(instance: AgentInstanceId, model: Option<String>) -> Self {
        Self {
            instance,
            model,
            start: SwitchStart::default(),
            stops_work: false,
        }
    }
}

pub async fn get<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
) -> Result<Option<Model>, DbError> {
    Ok(Entity::find_by_id(conversation_id).one(conn).await?)
}

/// `raw`, or nothing when it doesn't read.
fn read<T: DeserializeOwned>(conversation_id: i32, what: &str, raw: Option<&str>) -> Option<T> {
    let raw = raw?;
    serde_json::from_str(raw)
        .inspect_err(|error| {
            tracing::warn!(target: "codeg_lib::db::service::conversation_source_service",
                conversation_id,
                what,
                %error,
                "conversation source: unreadable value read as none"
            );
        })
        .ok()
}

fn write<T: Serialize>(what: &str, value: Option<&T>) -> Result<Option<String>, DbError> {
    value
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| DbError::Validation(format!("{what}: {e}")))
}

/// What `row` picked for the next message.
pub fn next_of(row: &Model) -> Option<NextSource> {
    Some(NextSource {
        instance: row.next_instance.as_deref()?.parse().ok()?,
        model: row.next_model.clone(),
        start: read(row.conversation_id, "next settings", row.next_settings.as_deref())
            .unwrap_or_default(),
        stops_work: row.next_stops_work,
    })
}

/// What the conversation's last turn ran on.
pub fn last_route_of(row: &Model) -> Option<LastRoute> {
    read(row.conversation_id, "last route", row.last_route_json.as_deref())
}

/// Why the conversation is on the source it is on.
pub fn reason_of(row: &Model) -> Option<PickReason> {
    read(row.conversation_id, "reason", row.reason_json.as_deref())
}

/// Insert the row with what `row` sets, or change only `columns` of the one
/// there is.
async fn put<C: ConnectionTrait>(
    conn: &C,
    row: ActiveModel,
    columns: impl IntoIterator<Item = Column>,
) -> Result<(), DbError> {
    Entity::insert(row)
        .on_conflict(
            OnConflict::column(Column::ConversationId)
                .update_columns(columns.into_iter().chain([Column::UpdatedAt]))
                .to_owned(),
        )
        .exec_without_returning(conn)
        .await?;
    Ok(())
}

fn blank(conversation_id: i32) -> ActiveModel {
    ActiveModel {
        conversation_id: Set(conversation_id),
        next_instance: NotSet,
        next_model: NotSet,
        next_settings: NotSet,
        next_stops_work: NotSet,
        last_route_json: NotSet,
        reason_json: NotSet,
        updated_at: Set(Utc::now()),
    }
}

/// `start` as it is stored; nothing for one that says nothing.
fn stored_start(start: &SwitchStart) -> Result<Option<String>, DbError> {
    write("next settings", Some(start).filter(|start| !start.is_empty()))
}

/// Pick `next` for the next message; `None` takes a pick back.
pub async fn set_next<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    next: Option<&NextSource>,
) -> Result<(), DbError> {
    let row = ActiveModel {
        next_instance: Set(next.map(|next| next.instance.to_string())),
        next_model: Set(next.and_then(|next| next.model.clone())),
        next_settings: Set(match next {
            Some(next) => stored_start(&next.start)?,
            None => None,
        }),
        next_stops_work: Set(next.is_some_and(|next| next.stops_work)),
        ..blank(conversation_id)
    };
    let columns = [
        Column::NextInstance,
        Column::NextModel,
        Column::NextSettings,
        Column::NextStopsWork,
    ];
    put(conn, row, columns).await
}

/// `next` was used: clear it, unless the user picked something else since.
/// `true` when it was still the pick.
pub async fn clear_next<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    next: &NextSource,
) -> Result<bool, DbError> {
    let model = match &next.model {
        Some(model) => Column::NextModel.eq(model.clone()),
        None => Column::NextModel.is_null(),
    };
    let start = match stored_start(&next.start)? {
        Some(start) => Column::NextSettings.eq(start),
        None => Column::NextSettings.is_null(),
    };
    let done = Entity::update_many()
        .col_expr(Column::NextInstance, Expr::value(None::<String>))
        .col_expr(Column::NextModel, Expr::value(None::<String>))
        .col_expr(Column::NextSettings, Expr::value(None::<String>))
        .col_expr(Column::NextStopsWork, Expr::value(false))
        .col_expr(Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(Column::ConversationId.eq(conversation_id))
        .filter(Column::NextInstance.eq(next.instance.to_string()))
        .filter(model)
        .filter(start)
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// `None`: the conversation is somewhere else now, and had no turn there yet.
pub async fn set_last_route<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    route: Option<&LastRoute>,
) -> Result<(), DbError> {
    let row = ActiveModel {
        last_route_json: Set(write("last route", route)?),
        ..blank(conversation_id)
    };
    put(conn, row, [Column::LastRouteJson]).await
}

pub async fn set_reason<C: ConnectionTrait>(
    conn: &C,
    conversation_id: i32,
    reason: Option<&PickReason>,
) -> Result<(), DbError> {
    let row = ActiveModel {
        reason_json: Set(write("reason", reason)?),
        ..blank(conversation_id)
    };
    put(conn, row, [Column::ReasonJson]).await
}

/// The conversations whose next message was to go out on `instance`.
pub async fn picked_next<C: ConnectionTrait>(
    conn: &C,
    instance: &AgentInstanceId,
) -> Result<Vec<Model>, DbError> {
    Ok(Entity::find()
        .filter(Column::NextInstance.eq(instance.to_string()))
        .all(conn)
        .await?)
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{NewSessionRule, OutReason};

    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::models::agent::AgentType;

    fn next(id: &str, model: Option<&str>) -> NextSource {
        NextSource::new(id.parse().expect("an id"), model.map(str::to_owned))
    }

    #[tokio::test]
    async fn each_value_is_kept_beside_the_others() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/sources").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        assert_eq!(get(&db.conn, id).await.unwrap(), None);

        let reason = PickReason::Rule {
            rule: NewSessionRule::MostLeft,
        };
        set_reason(&db.conn, id, Some(&reason)).await.unwrap();
        let work = next("codex@work", Some("gpt-6"));
        set_next(&db.conn, id, Some(&work)).await.unwrap();
        let route = LastRoute {
            provider: Some("codeg-7".into()),
            base_url: Some("https://gw/v1".into()),
            account: None,
            credential: Some("abc".into()),
        };
        set_last_route(&db.conn, id, Some(&route)).await.unwrap();

        let row = get(&db.conn, id).await.unwrap().expect("remembered");
        assert_eq!(reason_of(&row), Some(reason));
        assert_eq!(next_of(&row), Some(work.clone()));
        assert_eq!(last_route_of(&row), Some(route.clone()));

        // Another pick meanwhile isn't cleared by the one that was used.
        let other = next("codex", None);
        set_next(&db.conn, id, Some(&other)).await.unwrap();
        assert!(!clear_next(&db.conn, id, &work).await.unwrap());
        assert_eq!(
            picked_next(&db.conn, &other.instance).await.unwrap().len(),
            1
        );
        assert!(clear_next(&db.conn, id, &other).await.unwrap());

        // The same source picked again with other settings is another pick.
        let start = SwitchStart {
            mode: Some("auto".into()),
            ..SwitchStart::default()
        };
        let set = NextSource {
            start,
            stops_work: true,
            ..next("claude_code", None)
        };
        set_next(&db.conn, id, Some(&set)).await.unwrap();
        let bare = next("claude_code", None);
        assert!(!clear_next(&db.conn, id, &bare).await.unwrap());
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(next_of(&row), Some(set.clone()));
        assert!(clear_next(&db.conn, id, &set).await.unwrap());
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!((row.next_settings, row.next_stops_work), (None, false));

        let switched = PickReason::Switched {
            from: "codex@work".parse().unwrap(),
            because: OutReason::UsageLimit,
        };
        set_reason(&db.conn, id, Some(&switched)).await.unwrap();
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(next_of(&row), None);
        assert_eq!(reason_of(&row), Some(switched));
        assert_eq!(last_route_of(&row), Some(route), "untouched");
    }

    #[tokio::test]
    async fn what_does_not_read_is_nothing_remembered() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/odd").await;
        let id = seed_conversation(&db, folder, AgentType::Codex).await;
        put(
            &db.conn,
            ActiveModel {
                next_instance: Set(Some("no such agent@x".into())),
                last_route_json: Set(Some("not json".into())),
                reason_json: Set(Some("[]".into())),
                ..blank(id)
            },
            [Column::NextInstance],
        )
        .await
        .unwrap();
        let row = get(&db.conn, id).await.unwrap().unwrap();
        assert_eq!(next_of(&row), None);
        assert_eq!(last_route_of(&row), None);
        assert_eq!(reason_of(&row), None);
    }
}
