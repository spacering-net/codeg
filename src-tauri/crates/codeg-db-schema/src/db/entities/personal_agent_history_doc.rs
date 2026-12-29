use sea_orm::entity::prelude::*;

/// One thing the time machine finds (8.2): a timeline row, a message between
/// assistants, or a board task. `personal_agent_history_fts` indexes its body.
/// What conversations say is in `conversation_search_doc`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "personal_agent_history_doc")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// `timeline`, `message` or `task`.
    #[sea_orm(column_type = "Text")]
    pub source: String,
    /// The row, message or task.
    pub ref_id: i32,
    /// The piece of a long text, `#1` on; empty for the first.
    #[sea_orm(column_type = "Text")]
    pub part: String,
    /// `owner`, `assistant`, `agent`, `codeg`, `message`, `task`, `title`.
    #[sea_orm(column_type = "Text")]
    pub role: String,
    pub bot_id: Option<i32>,
    pub peer_bot_id: Option<i32>,
    pub folder_id: Option<i32>,
    #[sea_orm(column_type = "Text", nullable)]
    pub agent_type: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub title: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub body: String,
    /// 3 the assistants' own, 2 the rest, 1 what automations, the board and
    /// dispatches made.
    pub weight: i32,
    pub at: DateTimeUtc,
    /// The timeline row a hit opens at.
    pub row_id: Option<i32>,
    /// The conversation a hit opens.
    pub conversation_id: Option<i32>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
