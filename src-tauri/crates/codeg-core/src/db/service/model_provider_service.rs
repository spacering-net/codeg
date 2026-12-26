use chrono::Utc;
use codeg_protocol::agent::Billing;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, ConnectionTrait, DatabaseConnection,
    EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, Set,
};

use crate::db::entities::model_provider;
use crate::db::error::DbError;
use crate::models::model_provider::{parse_endpoints, ProviderEndpoint, ProviderModelEntry};

/// What a provider row holds besides its id and timestamps.
#[derive(Debug, Clone, Default)]
pub struct ProviderFields {
    pub name: String,
    pub api_key: String,
    pub endpoints: Vec<ProviderEndpoint>,
    pub models: Vec<ProviderModelEntry>,
    pub preset_id: Option<String>,
    /// The id another computer knows it by; a new one when `None`.
    pub uid: Option<String>,
    pub billing: Option<Billing>,
    /// The endpoint takes no key.
    pub no_key: bool,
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
    /// `Some(None)`: as its preset says.
    pub billing: Option<Option<Billing>>,
    pub no_key: Option<bool>,
}

/// The id a provider is known by on every computer.
fn new_uid() -> String {
    uuid::Uuid::new_v4().simple().to_string()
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

pub async fn create<C: ConnectionTrait>(
    conn: &C,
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
        uid: Set(fields.uid.unwrap_or_else(new_uid)),
        billing: Set(fields.billing.map(|billing| billing.as_str().to_owned())),
        no_key: Set(fields.no_key),
        created_at: Set(now),
        updated_at: Set(now),
    };
    Ok(active.insert(conn).await?)
}

pub async fn update<C: ConnectionTrait>(
    conn: &C,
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
    if let Some(v) = patch.billing {
        active.billing = Set(v.map(|billing| billing.as_str().to_owned()));
    }
    if let Some(v) = patch.no_key {
        active.no_key = Set(v);
    }
    active.updated_at = Set(Utc::now());
    Ok(active.update(conn).await?)
}

pub async fn delete<C: ConnectionTrait>(conn: &C, id: i32) -> Result<(), DbError> {
    model_provider::Entity::delete_by_id(id).exec(conn).await?;
    Ok(())
}

pub async fn get_by_id<C: ConnectionTrait>(
    conn: &C,
    id: i32,
) -> Result<Option<model_provider::Model>, DbError> {
    Ok(model_provider::Entity::find_by_id(id).one(conn).await?)
}

/// The provider another computer knows as `uid`.
pub async fn get_by_uid(
    conn: &DatabaseConnection,
    uid: &str,
) -> Result<Option<model_provider::Model>, DbError> {
    if uid.is_empty() {
        return Ok(None);
    }
    Ok(model_provider::Entity::find()
        .filter(model_provider::Column::Uid.eq(uid))
        .one(conn)
        .await?)
}

/// The key `provider` is used with, `None` for one without. Whatever sends a
/// provider's key somewhere reads it here.
pub fn key_of(provider: &model_provider::Model) -> Option<&str> {
    let key = provider.api_key.trim();
    (!provider.no_key && !key.is_empty()).then_some(key)
}

/// The stored key for a request to `base_url`, an address out of a form. It
/// goes only where the saved provider is, by scheme, host and port: anywhere
/// else is another service's, or the key could be read on its way. It is empty
/// then, as one still to be typed. `None` for a provider asked without a key.
pub fn key_for<'a>(provider: &'a model_provider::Model, base_url: &str) -> Option<&'a str> {
    if provider.no_key {
        return None;
    }
    let origin = |raw: &str| url::Url::parse(raw.trim()).ok().map(|url| url.origin());
    let asked = origin(base_url);
    let known = asked.is_some()
        && parse_endpoints(&provider.endpoints_json)
            .iter()
            .any(|endpoint| origin(&endpoint.base_url) == asked);
    Some(key_of(provider).filter(|_| known).unwrap_or_default())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::models::model_provider::ProviderProtocol;

    #[tokio::test]
    async fn a_stored_key_goes_only_where_its_provider_is() {
        let db = fresh_in_memory_db().await;
        for (stored, asked, goes) in [
            ("https://gw.test/v1", "https://gw.test/v1", true),
            ("https://gw.test/v1", " https://GW.test:443/other ", true),
            ("https://gw.test/v1", "http://gw.test/v1", false),
            ("https://gw.test/v1", "http://gw.test:443/v1", false),
            ("https://gw.test/v1", "https://gw.test:8443/v1", false),
            ("https://gw.test/v1", "https://other.test/v1", false),
            ("https://gw.test/v1", "gw.test/v1", false),
            // The user has it in the clear.
            ("http://localhost:8080/v1", "http://localhost:8080/v1", true),
        ] {
            let protocol = ProviderProtocol::OpenaiResponses;
            let provider = create_single(&db.conn, "GW", protocol, stored, "sk").await;
            let key = if goes { "sk" } else { "" };
            assert_eq!(key_for(&provider, asked), Some(key), "{stored} {asked}");
        }
    }
}
