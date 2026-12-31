use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::None)")]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    /// The tool call that asked still waits for the answer.
    #[sea_orm(string_value = "attached")]
    Attached,
    /// The call has returned, or is gone; the answer goes to the agent as a
    /// message.
    #[sea_orm(string_value = "detached")]
    Detached,
    #[sea_orm(string_value = "answered")]
    Answered,
    /// Skipped, or stopped or deleted with its conversation.
    #[sea_orm(string_value = "closed")]
    Closed,
}

impl QuestionState {
    pub const OPEN: [Self; 2] = [Self::Attached, Self::Detached];
}

/// A question an agent asked the user with `ask_user_question`. Written only
/// by `pending_question_service`; goes with its conversation. See
/// `m20261231_000002_agent_collab`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "pending_question")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub id: String,
    pub conversation_id: i32,
    pub state: QuestionState,
    /// JSON `[QuestionSpec]`.
    #[sea_orm(column_type = "Text")]
    pub questions: String,
    /// JSON `AnswerResolution`: what was answered, or that it was skipped, and
    /// by whom. None when it was closed with its conversation.
    #[sea_orm(column_type = "Text", nullable)]
    pub answer: Option<String>,
    /// The input of an assistant's turn it was asked for.
    #[sea_orm(column_type = "Text", nullable)]
    pub for_input: Option<String>,
    pub created_at: DateTimeUtc,
    pub settled_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
