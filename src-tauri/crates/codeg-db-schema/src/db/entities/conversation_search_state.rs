use sea_orm::entity::prelude::*;

/// Per-conversation sync watermark for `conversation_search_turn`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "conversation_search_state")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: i32,
    pub source_updated_at: DateTimeUtc,
    #[sea_orm(column_type = "Text")]
    pub content_hash: String,
    pub indexed_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
