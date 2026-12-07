use sea_orm::entity::prelude::*;

/// A conversation an extension created through the host API
/// (`conversations/create`, extensions plan §6.2 "调用者身份"), and which
/// instance did: the conversation's `origin: extension:<instance>`. One row per
/// conversation, written once with it, never updated; it goes when the
/// conversation row goes. A table of its own rather than a column on
/// `conversation`, whose rows are built field by field all over the app. See
/// `m20261207_000001_extensions`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "extension_conversation_origin")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: i32,
    /// `InstanceId`'s display form: `<publisher>.<name>`, or
    /// `dev:<publisher>.<name>` for a local development link.
    #[sea_orm(column_type = "Text")]
    pub instance_id: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::conversation::Entity",
        from = "Column::ConversationId",
        to = "super::conversation::Column::Id",
        on_delete = "Cascade"
    )]
    Conversation,
}

impl Related<super::conversation::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Conversation.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
