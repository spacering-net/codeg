use sea_orm::entity::prelude::*;

/// One message as it is searched: something the user sent, or the reply a
/// turn came to. Written only by `conversation_search_service`; triggers keep
/// `conversation_search_fts` in step with it. The agent's own transcript may
/// be gone, so this can be the only copy. See
/// `m20261230_000001_conversation_search`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "conversation_search_doc")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub conversation_id: i32,
    /// The transcript item's id (`<segment>:…`), the first one of a reply made
    /// of several; `old:<part>` for text no read since the migration has found.
    #[sea_orm(column_type = "Text")]
    pub item_id: String,
    /// `user` | `agent`.
    #[sea_orm(column_type = "Text")]
    pub role: String,
    #[sea_orm(column_type = "Text")]
    pub body: String,
    /// Milliseconds since the epoch.
    pub at: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
