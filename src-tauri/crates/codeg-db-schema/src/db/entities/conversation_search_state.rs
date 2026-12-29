use sea_orm::entity::prelude::*;

/// How far a conversation was read for the search; no row, not at all.
/// Written only by `conversation_search_service`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "conversation_search_state")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: i32,
    /// The conversation's `updated_at` when it was read; `None`: due again.
    pub read_updated_at: Option<DateTimeUtc>,
    /// The agent session it was read from.
    #[sea_orm(column_type = "Text", nullable)]
    pub read_external_id: Option<String>,
    /// Reads that failed in a row.
    pub failures: i32,
    /// Counts every write to the conversation's text: a read that began
    /// before one is refused.
    pub revision: i32,
    pub reader_version: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
