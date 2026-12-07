use sea_orm::entity::prelude::*;

/// The original of a prompt an extension's `prompt.before` hook rewrote
/// (extensions plan §7.3), one row per (conversation, send id). Written when
/// the rewritten prompt is admitted into a conversation; read when its
/// history reloads, which pairs each row with its turn by the send id in the
/// turn's `send-ref v1` frame — never by text. Read and written only through
/// `codeg_acp::acp::prompt_admission` (`record_prompt_rewrite`,
/// `load_prompt_rewrites`, `load_prompt_rewrite`). See
/// `m20261207_000001_extensions`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "prompt_rewrites")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub conversation_id: i32,
    /// Host-generated: ASCII letters, digits and `-`, at most 64 characters.
    #[sea_orm(column_type = "Text")]
    pub send_id: String,
    /// SHA-256 (64 lowercase hex digits) of the rewritten visible text: the
    /// visible text blocks joined with a blank line. Only checks that a
    /// reloaded turn is the one the send id names.
    #[sea_orm(column_type = "Text")]
    pub rewritten_text_sha256: String,
    /// The person's own visible text, joined the same way.
    #[sea_orm(column_type = "Text")]
    pub original_text: String,
    /// JSON `PromptInputBlock[]`: the whole original draft, kept only when it
    /// carried attachments (uploaded images as their markers, never their
    /// bytes). `None` for a text-only draft.
    #[sea_orm(column_type = "Text", nullable)]
    pub original_blocks: Option<String>,
    /// JSON array of the rewriting extension instances, in chain order
    /// (`["acme.board", "dev:acme.guard"]`).
    #[sea_orm(column_type = "Text")]
    pub extensions: String,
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
