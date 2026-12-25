use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// Where a move stands. Startup rolls back every `pending` row (DESIGN §5B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum MoveStatus {
    /// Written before anything moves; the conversation is still on
    /// `from_instance`.
    #[sea_orm(string_value = "pending")]
    Pending,
    /// Committed in the same transaction as `conversation.agent_instance`.
    #[sea_orm(string_value = "committed")]
    Committed,
    #[sea_orm(string_value = "rolled_back")]
    RolledBack,
}

/// One move of a conversation to another instance (§5B): a manual move, a
/// rebind after an instance was deleted, or a usage-limit relay (§5C).
/// Committed rows, folded by `seq`, are the conversation's segments. See
/// `m20261222_000001_agent_instances`; goes with its conversation.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "conversation_instance_move")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub conversation_id: i32,
    /// 1-based, per conversation.
    pub seq: i32,
    /// `AgentInstanceId`s (a bare kind for a default instance).
    #[sea_orm(column_type = "Text")]
    pub from_instance: String,
    #[sea_orm(column_type = "Text")]
    pub to_instance: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub from_external_id: Option<String>,
    /// A fresh session's id once known.
    #[sea_orm(column_type = "Text", nullable)]
    pub to_external_id: Option<String>,
    /// JSON, written by the move engine: where each side's native session
    /// store is, so reading a segment never depends on the instance still
    /// existing.
    #[sea_orm(column_type = "Text", nullable)]
    pub from_store: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub to_store: Option<String>,
    /// `MoveMethod`'s wire form (`resume_in_group`, `transplant`,
    /// `fresh_with_handoff`).
    #[sea_orm(column_type = "Text")]
    pub method: String,
    /// `MoveReason`'s wire form (`manual`, `usage_limit_auto`,
    /// `usage_limit_manual`, `instance_removed`).
    #[sea_orm(column_type = "Text")]
    pub reason: String,
    /// `MoveActor`'s wire form (`interactive`, `unattended`).
    #[sea_orm(column_type = "Text")]
    pub actor: String,
    pub status: MoveStatus,
    /// JSON array: every destination path with whether it existed before,
    /// and the identity and hash of what this move published there — what a
    /// rollback may delete.
    #[sea_orm(column_type = "Text")]
    pub planned_files: String,
    /// The item the move happened after.
    #[sea_orm(column_type = "Text", nullable)]
    pub anchor_item: Option<String>,
    /// A usage-limit relay: the failure that moved it.
    #[sea_orm(column_type = "Text", nullable)]
    pub failure_code: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub window_id: Option<String>,
    pub resets_at: Option<DateTimeUtc>,
    pub created_at: DateTimeUtc,
    pub committed_at: Option<DateTimeUtc>,
    pub rolled_back_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
