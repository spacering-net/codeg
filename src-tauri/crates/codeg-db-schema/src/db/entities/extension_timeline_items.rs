use sea_orm::entity::prelude::*;

/// One item an extension added to a conversation's timeline with
/// `conversations/appendTimelineItem` (extensions plan §8.5, phase two), one
/// row per (conversation, instance, kind, item id). Appending the same item
/// again replaces `data` and `updated_at`; `created_at` is its place in the
/// timeline. The limits (64 items per instance per conversation, 64 KiB of
/// `data`) are checked by the writer. Deleting the conversation deletes its
/// items; uninstalling an extension deletes its instance's. See
/// `m20261208_000001_extension_timeline`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "extension_timeline_items")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub conversation_id: i32,
    /// `InstanceId`'s display form: `<publisher>.<name>`, or
    /// `dev:<publisher>.<name>` for a local development link.
    #[sea_orm(column_type = "Text")]
    pub instance_id: String,
    /// One of the extension's `contributes.timelineItems` ids.
    #[sea_orm(column_type = "Text")]
    pub kind: String,
    /// The extension's own id for the item.
    #[sea_orm(column_type = "Text")]
    pub item_id: String,
    /// The item's JSON data, as text.
    #[sea_orm(column_type = "Text")]
    pub data: String,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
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
