use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "agent_setting")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub agent_type: String,
    pub registry_id: String,
    pub enabled: bool,
    pub sort_order: i32,
    pub installed_version: Option<String>,
    pub env_json: Option<String>,
    /// The provider binding of before sources: read once, by
    /// `source_conversion`, and cleared.
    pub model_provider_id: Option<i32>,
    /// The format the bound provider is spoken to in (`ProviderProtocol`).
    pub model_provider_protocol: Option<String>,
    /// The agent's own model settings for the bound provider, in the agent's
    /// format (Claude's slot JSON, Codex's model config, a plain model id).
    pub model_provider_model: Option<String>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    /// JSON `SourcePolicy`: how a source is picked for new sessions, when one
    /// stops working, and for background work. `None` = the defaults.
    pub source_policy_json: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
