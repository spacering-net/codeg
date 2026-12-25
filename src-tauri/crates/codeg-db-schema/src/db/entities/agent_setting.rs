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
    pub model_provider_id: Option<i32>,
    /// The format the bound provider is spoken to in (`ProviderProtocol`).
    pub model_provider_protocol: Option<String>,
    /// The agent's own model settings for the bound provider, in the agent's
    /// format (Claude's slot JSON, Codex's model config, a plain model id).
    pub model_provider_model: Option<String>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
    /// The default instance's "Use as a backup account" (DESIGN §5C); an
    /// added instance has its own on `agent_instance`.
    pub use_as_backup: bool,
    /// The default instance's place in its kind's Accounts list (and backup
    /// order), in one sequence with `agent_instance.backup_order`. Not
    /// `sort_order`, which places the agent among the agents.
    pub backup_order: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
