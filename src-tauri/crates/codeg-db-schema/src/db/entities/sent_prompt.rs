use sea_orm::entity::prelude::*;

/// A message a client sent, by the id the client gave it: what a client that
/// didn't hear the answer asks about. Written only by `sent_prompt_service`;
/// goes with its conversation. See `m20261229_000003_sent_prompt`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "sent_prompt")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
    pub client_message_id: String,
    pub conversation_id: i32,
    /// Written before the message goes to the agent.
    pub sent_at: DateTimeUtc,
    /// When the agent had it. `None`: nobody knows, or it is on its way.
    pub confirmed_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
