use sea_orm::entity::prelude::*;

/// One searchable user/assistant turn stored for Cmd+K conversation full-text
/// search. Kept in sync with `conversation_search_fts` via SQLite triggers.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "conversation_search_turn")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub conversation_id: i32,
    pub turn_index: i32,
    #[sea_orm(column_type = "Text")]
    pub turn_id: String,
    #[sea_orm(column_type = "Text")]
    pub role: String,
    #[sea_orm(column_type = "Text")]
    pub content: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
