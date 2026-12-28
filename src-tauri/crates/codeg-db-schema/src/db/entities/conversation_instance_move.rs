use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// Where a move stands. Startup settles every `pending` row: it is rolled back,
/// but for a switch to another agent whose message went out.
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

/// One move of a conversation to another instance, or into another session on
/// the one it is on: by hand, by the rules, or by the answer to a stop.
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
    /// `fresh_with_history`, `fresh_with_handoff`, `resume_with_handoff`).
    #[sea_orm(column_type = "Text")]
    pub method: String,
    /// `MoveReason`'s wire form (`manual`, `switched`, `answered`, …; what
    /// earlier builds wrote reads as one of these).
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
    /// What was the matter with the source it left (`OutReason`'s wire form);
    /// of a move that was rolled back, what stopped it.
    #[sea_orm(column_type = "Text", nullable)]
    pub failure_code: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub window_id: Option<String>,
    pub resets_at: Option<DateTimeUtc>,
    /// The model it was on, as the source it left calls it; and the one it
    /// goes on with, as the other calls it, when that is another model.
    #[sea_orm(column_type = "Text", nullable)]
    pub from_model: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub to_model: Option<String>,
    /// How much of the conversation went along (`Carried`'s wire form:
    /// `native`, `full`, `recent`, `since_then`). `None` on rows from before it was kept.
    #[sea_orm(column_type = "Text", nullable)]
    pub carried: Option<String>,
    /// JSON `ConversationSelection`: the mode and options it was left with.
    #[sea_orm(column_type = "Text", nullable)]
    pub from_selection: Option<String>,
    /// The same of what another agent was opened with, whatever is picked for the
    /// next message since; `None`: nothing was said, or it is the same agent.
    #[sea_orm(column_type = "Text", nullable)]
    pub to_selection: Option<String>,
    /// The last item the session it leaves had: where that segment ends,
    /// whatever is written into the session later. `None` on rows from before
    /// it was kept: the segment is all of the session.
    #[sea_orm(column_type = "Text", nullable)]
    pub from_end: Option<String>,
    /// The item after which the opened segment begins in its own session;
    /// `None`: at the session's start.
    #[sea_orm(column_type = "Text", nullable)]
    pub to_start: Option<String>,
    /// While the move is pending: the message that carries the handoff, and
    /// the id it is sent under (`sent_prompt`).
    #[sea_orm(column_type = "Text", nullable)]
    pub first_message: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub first_message_id: Option<String>,
    /// What the user wrote, where an extension made `first_message` of it.
    #[sea_orm(column_type = "Text", nullable)]
    pub first_written: Option<String>,
    pub created_at: DateTimeUtc,
    pub committed_at: Option<DateTimeUtc>,
    pub rolled_back_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
