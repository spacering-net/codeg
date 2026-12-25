use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter, Set,
};

use crate::db::entities::chat_channel_sender_context;
use crate::db::error::DbError;
use crate::models::agent::AgentType;
use codeg_protocol::agent::AgentInstanceId;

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

/// Pick (or clear) the sender's agent by its slug. A slug that is an
/// instance id — `kind`, or `kind@slug` — is stored as
/// [`update_agent_instance`] stores it; any other value as given, on no
/// instance.
pub async fn update_agent(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    agent_type: Option<String>,
) -> Result<chat_channel_sender_context::Model, DbError> {
    let (agent_type, instance) = match agent_type {
        Some(raw) => match raw.parse::<AgentInstanceId>() {
            Ok(id) => columns(Some(&id)),
            Err(_) => (Some(raw), None),
        },
        None => (None, None),
    };
    write_agent(conn, channel_id, sender_id, agent_type, instance).await
}

/// Pick (or clear) the sender's agent as an instance: `current_agent_type`
/// is its kind, `current_agent_instance` the instance — NULL for the kind's
/// default one.
pub async fn update_agent_instance(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    agent: Option<&AgentInstanceId>,
) -> Result<chat_channel_sender_context::Model, DbError> {
    let (agent_type, instance) = columns(agent);
    write_agent(conn, channel_id, sender_id, agent_type, instance).await
}

/// The instance the sender's picked agent runs on: its
/// `current_agent_instance` when that names an instance of
/// `current_agent_type`, else that kind's default instance (NULL, and every
/// row from before instances); `None` with no agent picked, or one codeg does
/// not know.
pub fn current_agent_instance(model: &chat_channel_sender_context::Model) -> Option<AgentInstanceId> {
    let kind = AgentType::from_wire(model.current_agent_type.as_deref()?)?;
    Some(
        model
            .current_agent_instance
            .as_deref()
            .and_then(|raw| raw.parse::<AgentInstanceId>().ok())
            .filter(|id| id.kind() == kind)
            .unwrap_or_else(|| AgentInstanceId::default_for(kind)),
    )
}

/// The `(current_agent_type, current_agent_instance)` columns of a pick.
fn columns(agent: Option<&AgentInstanceId>) -> (Option<String>, Option<String>) {
    match agent {
        Some(id) => (
            Some(id.kind().as_wire().into_owned()),
            (!id.is_default()).then(|| id.to_string()),
        ),
        None => (None, None),
    }
}

async fn write_agent(
    conn: &DatabaseConnection,
    channel_id: i32,
    sender_id: &str,
    agent_type: Option<String>,
    instance: Option<String>,
) -> Result<chat_channel_sender_context::Model, DbError> {
    let model = get_or_create(conn, channel_id, sender_id).await?;
    let mut active = model.into_active_model();
    active.current_agent_type = Set(agent_type);
    active.current_agent_instance = Set(instance);
    active.updated_at = Set(Utc::now());
    Ok(active.update(conn).await?)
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

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid instance id")
    }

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
    async fn an_old_row_reads_as_the_default_instance() {
        let db = fresh_in_memory_db().await;
        let channel = channel(&db.conn).await;
        let fresh = get_or_create(&db.conn, channel, "u1").await.unwrap();
        assert_eq!(current_agent_instance(&fresh), None, "no agent picked");
        // Picked by slug, as the `/agent` command does.
        let picked = update_agent(&db.conn, channel, "u1", Some("codex".to_string()))
            .await
            .unwrap();
        assert_eq!(picked.current_agent_type.as_deref(), Some("codex"));
        assert_eq!(picked.current_agent_instance, None);
        assert_eq!(current_agent_instance(&picked), Some(id("codex")));
        // A column naming another agent's account is not run on.
        let crossed = chat_channel_sender_context::Model {
            current_agent_instance: Some("claude_code@team".to_string()),
            ..picked
        };
        assert_eq!(current_agent_instance(&crossed), Some(id("codex")));
    }

    #[tokio::test]
    async fn an_added_instance_is_written_and_read_back() {
        let db = fresh_in_memory_db().await;
        let channel = channel(&db.conn).await;
        let picked = update_agent_instance(&db.conn, channel, "u1", Some(&id("codex@work")))
            .await
            .unwrap();
        assert_eq!(picked.current_agent_type.as_deref(), Some("codex"));
        assert_eq!(picked.current_agent_instance.as_deref(), Some("codex@work"));
        let read = get_or_create(&db.conn, channel, "u1").await.unwrap();
        assert_eq!(current_agent_instance(&read), Some(id("codex@work")));
        // The slug form of an instance id is stored the same way.
        let by_slug = update_agent(
            &db.conn,
            channel,
            "u2",
            Some("claude_code@team".to_string()),
        )
        .await
        .unwrap();
        assert_eq!(by_slug.current_agent_type.as_deref(), Some("claude_code"));
        assert_eq!(current_agent_instance(&by_slug), Some(id("claude_code@team")));
    }

    #[tokio::test]
    async fn a_default_instance_is_written_as_null() {
        let db = fresh_in_memory_db().await;
        let channel = channel(&db.conn).await;
        update_agent_instance(&db.conn, channel, "u1", Some(&id("codex@work")))
            .await
            .unwrap();
        let back = update_agent_instance(&db.conn, channel, "u1", Some(&id("codex")))
            .await
            .unwrap();
        assert_eq!(back.current_agent_type.as_deref(), Some("codex"));
        assert_eq!(back.current_agent_instance, None);
        // Picking another kind by slug drops the account too, and clearing
        // clears both.
        update_agent_instance(&db.conn, channel, "u1", Some(&id("codex@work")))
            .await
            .unwrap();
        let other = update_agent(&db.conn, channel, "u1", Some("gemini".to_string()))
            .await
            .unwrap();
        assert_eq!(other.current_agent_instance, None);
        let cleared = update_agent_instance(&db.conn, channel, "u1", None)
            .await
            .unwrap();
        assert_eq!(cleared.current_agent_type, None);
        assert_eq!(cleared.current_agent_instance, None);
    }
}
