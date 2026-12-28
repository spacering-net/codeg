use chrono::Utc;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter, Set,
};

use crate::db::entities::chat_channel_sender_context;
use crate::db::error::DbError;
use crate::models::AgentPick;

#[codeg_macros::boxed_async]
pub async fn get_or_create(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
) -> Result<chat_channel_sender_context::Model, DbError> {
    let existing = chat_channel_sender_context::Entity::find()
        .filter(chat_channel_sender_context::Column::ChannelId.eq(channel_id))
        .filter(chat_channel_sender_context::Column::SenderId.eq(sender_id))
        .one(conn)
        .await?;

    if let Some(model) = existing {
        return Ok(model);
    }

    let now = Utc::now();
    let active = chat_channel_sender_context::ActiveModel {
        id: NotSet,
        channel_id: Set(channel_id),
        sender_id: Set(sender_id.to_string()),
        current_folder_id: Set(None),
        current_agent_type: Set(None),
        current_conversation_id: Set(None),
        current_connection_id: Set(None),
        auto_approve: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
        current_agent_instance: Set(None),
    };
    Ok(active.insert(conn).await?)
}

pub async fn update_folder(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    folder_id: Option<i32>,
) -> Result<chat_channel_sender_context::Model, DbError> {
    let model = get_or_create(conn, channel_id, sender_id).await?;
    let mut active = model.into_active_model();
    active.current_folder_id = Set(folder_id);
    active.updated_at = Set(Utc::now());
    Ok(active.update(conn).await?)
}

/// Pick (or clear) the sender's agent, with the source fixed for it.
pub async fn update_agent(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    agent: Option<&AgentPick>,
) -> Result<chat_channel_sender_context::Model, DbError> {
    let model = get_or_create(conn, channel_id, sender_id).await?;
    let mut active = model.into_active_model();
    active.current_agent_type = Set(agent.map(|pick| pick.agent.as_wire().into_owned()));
    active.current_agent_instance = Set(agent.and_then(AgentPick::instance_column));
    active.updated_at = Set(Utc::now());
    Ok(active.update(conn).await?)
}

/// The agent the sender picked; `None` with none picked, or one codeg does
/// not know.
pub fn current_agent(model: &chat_channel_sender_context::Model) -> Option<AgentPick> {
    AgentPick::of_columns(
        model.current_agent_type.as_deref()?,
        model.current_agent_instance.as_deref(),
    )
}

#[codeg_macros::boxed_async]
pub async fn update_session(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    conversation_id: Option<i32>,
    connection_id: Option<String>,
) -> Result<chat_channel_sender_context::Model, DbError> {
    let model = get_or_create(conn, channel_id, sender_id).await?;
    let mut active = model.into_active_model();
    active.current_conversation_id = Set(conversation_id);
    active.current_connection_id = Set(connection_id);
    active.updated_at = Set(Utc::now());
    Ok(active.update(conn).await?)
}

pub async fn clear_session(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
) -> Result<chat_channel_sender_context::Model, DbError> {
    update_session(conn, channel_id, sender_id, None, None).await
}

/// The conversation the sender is in is open on `to` from now on instead of
/// `from`; with `None` it is on no connection, and still the one they are in.
/// Nothing changes for a sender who has gone to another connection since.
#[codeg_macros::boxed_async]
pub async fn move_connection(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    from: &str,
    to: Option<&str>,
) -> Result<(), DbError> {
    use chat_channel_sender_context::Column;

    chat_channel_sender_context::Entity::update_many()
        .col_expr(Column::CurrentConnectionId, Expr::value(to.map(str::to_owned)))
        .col_expr(Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(Column::ChannelId.eq(channel_id))
        .filter(Column::SenderId.eq(sender_id))
        .filter(Column::CurrentConnectionId.eq(from))
        .exec(conn)
        .await?;
    Ok(())
}

pub async fn update_auto_approve(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    auto_approve: bool,
) -> Result<chat_channel_sender_context::Model, DbError> {
    let model = get_or_create(conn, channel_id, sender_id).await?;
    let mut active = model.into_active_model();
    active.auto_approve = Set(auto_approve);
    active.updated_at = Set(Utc::now());
    Ok(active.update(conn).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::chat_channel_service;
    use crate::db::test_helpers::fresh_in_memory_db;

    async fn channel(conn: &DatabaseConnection) -> i32 {
        chat_channel_service::create(
            conn,
            "Telegram test".to_string(),
            "telegram".to_string(),
            "{}".to_string(),
            true,
            false,
            None,
        )
        .await
        .expect("seed chat channel")
        .id
    }

    #[tokio::test]
    async fn a_picked_agent_is_by_the_rules_unless_a_source_is_fixed() {
        let db = fresh_in_memory_db().await;
        let channel = channel(&db.conn).await;
        let fresh = get_or_create(&db.conn, channel, "u1").await.unwrap();
        assert_eq!(current_agent(&fresh), None, "no agent picked");

        // `codex@own` is fixed to the agent's own settings: the column names
        // it, where NULL is by the rules.
        for (pick, column) in [
            ("codex", None),
            ("codex@own", Some("codex")),
            ("codex@work", Some("codex@work")),
        ] {
            let pick: AgentPick = pick.parse().unwrap();
            let row = update_agent(&db.conn, channel, "u1", Some(&pick))
                .await
                .unwrap();
            assert_eq!(row.current_agent_type.as_deref(), Some("codex"));
            assert_eq!(row.current_agent_instance.as_deref(), column);
            let read = get_or_create(&db.conn, channel, "u1").await.unwrap();
            assert_eq!(current_agent(&read), Some(pick));
        }

        let cleared = update_agent(&db.conn, channel, "u1", None).await.unwrap();
        assert_eq!(cleared.current_agent_type, None);
        assert_eq!(cleared.current_agent_instance, None);
        assert_eq!(current_agent(&cleared), None);
    }

    /// A sender stays in the conversation whichever connection it is on, and
    /// where they are by now when an older connection has its last word.
    #[tokio::test]
    async fn the_senders_conversation_outlives_its_connection() {
        let db = fresh_in_memory_db().await;
        let channel = channel(&db.conn).await;
        let at = || async {
            let row = get_or_create(&db.conn, channel, "u1").await.unwrap();
            (row.current_conversation_id, row.current_connection_id)
        };
        update_session(&db.conn, channel, "u1", Some(7), Some("a".into()))
            .await
            .unwrap();
        for (from, to, ends_on) in [
            ("a", Some("b"), Some("b")),
            ("a", None, Some("b")),
            ("b", None, None),
        ] {
            move_connection(&db.conn, channel, "u1", from, to)
                .await
                .unwrap();
            assert_eq!(at().await, (Some(7), ends_on.map(str::to_owned)));
        }
    }

    /// A column naming another agent's source is not run on.
    #[tokio::test]
    async fn a_source_of_another_agent_fixes_nothing() {
        let db = fresh_in_memory_db().await;
        let channel = channel(&db.conn).await;
        let codex = AgentPick::by_rules(crate::models::AgentType::Codex);
        let row = update_agent(&db.conn, channel, "u1", Some(&codex))
            .await
            .unwrap();
        let crossed = chat_channel_sender_context::Model {
            current_agent_instance: Some("claude_code@team".to_string()),
            ..row
        };
        assert_eq!(current_agent(&crossed), Some(codex));
    }
}
