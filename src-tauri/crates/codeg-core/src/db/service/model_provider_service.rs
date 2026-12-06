use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, DatabaseConnection, EntityTrait, IntoActiveModel,
    QueryOrder, Set,
};

use crate::db::entities::model_provider;
use crate::db::error::DbError;
use crate::models::model_provider::{ProviderEndpoint, ProviderModelEntry};

/// What a provider row holds besides its id and timestamps.
#[derive(Debug, Clone, Default)]
pub struct ProviderFields {
    pub name: String,
    pub api_key: String,
    pub endpoints: Vec<ProviderEndpoint>,
    pub models: Vec<ProviderModelEntry>,
    pub preset_id: Option<String>,
}

/// A partial update; `None` keeps the stored value.
#[derive(Debug, Clone, Default)]
pub struct ProviderPatch {
    pub name: Option<String>,
    pub api_key: Option<String>,
    pub endpoints: Option<Vec<ProviderEndpoint>>,
    pub models: Option<Vec<ProviderModelEntry>>,
    /// `Some(None)` clears it.
    pub preset_id: Option<Option<String>>,
}

fn endpoints_json(endpoints: &[ProviderEndpoint]) -> String {
    serde_json::to_string(endpoints).unwrap_or_else(|_| "[]".to_string())
}

fn models_json(models: &[ProviderModelEntry]) -> Option<String> {
    if models.is_empty() {
        None
    } else {
        serde_json::to_string(models).ok()
    }
}

/// `api_url` is no longer read; it mirrors the first endpoint so the column
/// still says something to whoever looks at the database.
fn legacy_api_url(endpoints: &[ProviderEndpoint]) -> String {
    endpoints
        .first()
        .map(|e| e.base_url.clone())
        .unwrap_or_default()
}

pub async fn create(
    conn: &DatabaseConnection,
    fields: ProviderFields,
) -> Result<model_provider::Model, DbError> {
    let now = Utc::now();
    let active = model_provider::ActiveModel {
        id: NotSet,
        name: Set(fields.name),
        api_url: Set(legacy_api_url(&fields.endpoints)),
        api_key: Set(fields.api_key),
        agent_types_json: Set("[]".to_string()),
        agent_type: Set(String::new()),
        model: Set(None),
        endpoints_json: Set(endpoints_json(&fields.endpoints)),
        models_json: Set(models_json(&fields.models)),
        preset_id: Set(fields.preset_id),
        created_at: Set(now),
        updated_at: Set(now),
    };
    Ok(active.insert(conn).await?)
}

pub async fn update(
    conn: &DatabaseConnection,
    id: i32,
    patch: ProviderPatch,
) -> Result<model_provider::Model, DbError> {
    let model_row = model_provider::Entity::find_by_id(id)
        .one(conn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("model provider not found: {id}")))?;

    let mut active = model_row.into_active_model();
    if let Some(v) = patch.name {
        active.name = Set(v);
    }
    if let Some(v) = patch.api_key {
        active.api_key = Set(v);
    }
    if let Some(v) = patch.endpoints {
        active.api_url = Set(legacy_api_url(&v));
        active.endpoints_json = Set(endpoints_json(&v));
    }
    if let Some(v) = patch.models {
        active.models_json = Set(models_json(&v));
    }
    if let Some(v) = patch.preset_id {
        active.preset_id = Set(v);
    }
    active.updated_at = Set(Utc::now());
    Ok(active.update(conn).await?)
}

pub async fn delete(conn: &DatabaseConnection, id: i32) -> Result<(), DbError> {
    model_provider::Entity::delete_by_id(id).exec(conn).await?;
    Ok(())
}

pub async fn get_by_id(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<Option<model_provider::Model>, DbError> {
    Ok(model_provider::Entity::find_by_id(id).one(conn).await?)
}

pub async fn list_all(conn: &DatabaseConnection) -> Result<Vec<model_provider::Model>, DbError> {
    Ok(model_provider::Entity::find()
        .order_by_asc(model_provider::Column::Id)
        .all(conn)
        .await?)
}

/// A provider serving one format, for tests (also the tests of the crates
/// above, through `test-utils`).
#[cfg(any(test, feature = "test-utils"))]
pub async fn create_single(
    conn: &DatabaseConnection,
    name: &str,
    protocol: crate::models::model_provider::ProviderProtocol,
    base_url: &str,
    api_key: &str,
) -> model_provider::Model {
    create(
        conn,
        ProviderFields {
            name: name.to_string(),
            api_key: api_key.to_string(),
            endpoints: vec![ProviderEndpoint {
                protocol,
                base_url: base_url.to_string(),
            }],
            ..Default::default()
        },
    )
    .await
    .expect("create provider")
}
