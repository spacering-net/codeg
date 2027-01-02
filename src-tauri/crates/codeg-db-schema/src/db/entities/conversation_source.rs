use sea_orm::entity::prelude::*;

/// What a conversation remembers about its source beside the one it is on
/// (`conversation.agent_instance`). No row = nothing yet. Written only by
/// `conversation_source_service`; goes with its conversation. See
/// `m20261226_000001_sources`.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "conversation_source")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: i32,
    /// The source the next message goes out on (`AgentInstanceId`), picked
    /// while the agent was answering, and the model picked with it.
    #[sea_orm(column_type = "Text", nullable)]
    pub next_instance: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub next_model: Option<String>,
    /// JSON `SwitchStart`: what another agent starts with, picked with it.
    #[sea_orm(column_type = "Text", nullable)]
    pub next_settings: Option<String>,
    /// JSON names: the background work the user agreed ends with the switch.
    #[sea_orm(column_type = "Text", nullable)]
    pub next_stops_work: Option<String>,
    /// The whole conversation is to be copied to the source picked.
    pub next_keep_all: bool,
    /// JSON `LastRoute`: what the last turn really ran on.
    #[sea_orm(column_type = "Text", nullable)]
    pub last_route_json: Option<String>,
    /// JSON `PickReason`: how it came to be on the source it is on.
    #[sea_orm(column_type = "Text", nullable)]
    pub reason_json: Option<String>,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
