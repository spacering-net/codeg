use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "model_provider")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub name: String,
    pub api_url: String,
    pub api_key: String,
    pub agent_types_json: String,
    pub agent_type: String,
    pub model: Option<String>,
    /// `[{protocol, baseUrl}]` — see `models::model_provider::ProviderEndpoint`.
    pub endpoints_json: String,
    /// `[{id, name?, contextWindow?}]` — the provider's models, as suggestions.
    pub models_json: Option<String>,
    pub preset_id: Option<String>,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
