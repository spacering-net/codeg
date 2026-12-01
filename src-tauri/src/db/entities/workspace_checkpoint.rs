use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "workspace_checkpoint")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub conversation_id: i32,
    pub folder_id: i32,
    pub turn_index: i32,
    pub client_message_id: Option<String>,
    pub agent_message_id: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub prompt_preview: String,
    #[sea_orm(column_type = "Text")]
    pub workspace_path: String,
    pub tree_hash: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
