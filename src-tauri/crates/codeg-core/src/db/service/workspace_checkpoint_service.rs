use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};

use crate::db::entities::workspace_checkpoint;
use crate::db::error::DbError;

pub struct NewWorkspaceCheckpoint {
    pub conversation_id: i32,
    pub folder_id: i32,
    pub turn_index: i32,
    pub client_message_id: Option<String>,
    pub agent_message_id: Option<String>,
    pub prompt_preview: String,
    pub workspace_path: String,
    pub tree_hash: String,
}

pub async fn create(
    conn: &DatabaseConnection,
    input: NewWorkspaceCheckpoint,
) -> Result<workspace_checkpoint::Model, DbError> {
    let model = workspace_checkpoint::ActiveModel {
        conversation_id: Set(input.conversation_id),
        folder_id: Set(input.folder_id),
        turn_index: Set(input.turn_index),
        client_message_id: Set(input.client_message_id),
        agent_message_id: Set(input.agent_message_id),
        prompt_preview: Set(input.prompt_preview),
        workspace_path: Set(input.workspace_path),
        tree_hash: Set(input.tree_hash),
        created_at: Set(Utc::now()),
        ..Default::default()
    };
    Ok(model.insert(conn).await?)
}

pub async fn list_by_conversation(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Vec<workspace_checkpoint::Model>, DbError> {
    Ok(workspace_checkpoint::Entity::find()
        .filter(workspace_checkpoint::Column::ConversationId.eq(conversation_id))
        .order_by_asc(workspace_checkpoint::Column::TurnIndex)
        .order_by_asc(workspace_checkpoint::Column::Id)
        .all(conn)
        .await?)
}

/// Find the best matching pre-turn workspace checkpoint for a user message.
///
/// Resolution order:
/// 1. Exact `agent_message_id` match (newest row wins).
/// 2. Exact `client_message_id` match (newest row wins).
/// 3. Exact `turn_index` match — preferring a row whose `prompt_preview` matches
///    the normalized prompt prefix, else the newest row for that `turn_index`.
pub async fn find_for_turn(
    conn: &DatabaseConnection,
    conversation_id: i32,
    turn_index: i32,
    client_message_id: Option<&str>,
    agent_message_id: Option<&str>,
    prompt_preview: &str,
) -> Result<Option<workspace_checkpoint::Model>, DbError> {
    let rows = list_by_conversation(conn, conversation_id).await?;
    if rows.is_empty() {
        return Ok(None);
    }

    if let Some(aid) = agent_message_id.filter(|s| !s.trim().is_empty()) {
        if let Some(found) = rows
            .iter()
            .rev()
            .find(|row| row.agent_message_id.as_deref() == Some(aid))
        {
            return Ok(Some(found.clone()));
        }
    }

    if let Some(cid) = client_message_id.filter(|s| !s.trim().is_empty()) {
        if let Some(found) = rows
            .iter()
            .rev()
            .find(|row| row.client_message_id.as_deref() == Some(cid))
        {
            return Ok(Some(found.clone()));
        }
    }

    let normalized_preview = normalize_preview(prompt_preview);
    if !normalized_preview.is_empty() {
        if let Some(found) = rows.iter().rev().find(|row| {
            row.turn_index == turn_index
                && normalize_preview(&row.prompt_preview) == normalized_preview
        }) {
            return Ok(Some(found.clone()));
        }
    }

    Ok(rows
        .into_iter()
        .rev()
        .find(|row| row.turn_index == turn_index))
}

/// Remove checkpoints at or after `from_turn_index` (after a conversation rollback
/// discards those turns, so subsequent prompts start cleanly from `from_turn_index`).
pub async fn delete_from_turn(
    conn: &DatabaseConnection,
    conversation_id: i32,
    from_turn_index: i32,
) -> Result<u64, DbError> {
    let res = workspace_checkpoint::Entity::delete_many()
        .filter(workspace_checkpoint::Column::ConversationId.eq(conversation_id))
        .filter(workspace_checkpoint::Column::TurnIndex.gte(from_turn_index))
        .exec(conn)
        .await?;
    Ok(res.rows_affected)
}

pub fn normalize_preview(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(160).collect()
}
