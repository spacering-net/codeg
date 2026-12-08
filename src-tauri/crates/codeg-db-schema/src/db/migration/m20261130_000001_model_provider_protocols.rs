//! Key model providers by wire format instead of by agent type.
//!
//! A provider used to belong to one agent type and to carry that agent's model
//! settings (Claude's slot JSON, Codex's model config, Gemini's model id) in
//! `model`. Now it holds one base URL per format it serves (`endpoints_json`)
//! and the models it lists (`models_json`), and any agent that speaks one of
//! those formats can bind it; the agent's own model settings move to its
//! binding (`agent_setting.model_provider_protocol` / `model_provider_model`).
//!
//! Every row converts one to one — rows that happen to share a name are not
//! merged. A provider's URL becomes the endpoint for the format its agent
//! spoke, and each binding takes the protocol and the model value its provider
//! had, so every bound agent launches exactly as before.
//!
//! The old columns stay: nothing reads `agent_type`, `agent_types_json` or
//! `model` any more, and `api_url` mirrors the first endpoint.

use sea_orm::{ConnectionTrait, DbBackend, Statement, Value};
use sea_orm_migration::prelude::*;


#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // SQLite commits each ALTER on its own, so a run cut short leaves some
        // columns behind with the migration unrecorded; the retry skips them.
        add_column_once(
            manager,
            ModelProvider::Table,
            "endpoints_json",
            ColumnDef::new(ModelProvider::EndpointsJson)
                .text()
                .not_null()
                .default("[]")
                .to_owned(),
        )
        .await?;
        add_column_once(
            manager,
            ModelProvider::Table,
            "models_json",
            ColumnDef::new(ModelProvider::ModelsJson)
                .text()
                .null()
                .to_owned(),
        )
        .await?;
        add_column_once(
            manager,
            ModelProvider::Table,
            "preset_id",
            ColumnDef::new(ModelProvider::PresetId)
                .text()
                .null()
                .to_owned(),
        )
        .await?;
        add_column_once(
            manager,
            AgentSetting::Table,
            "model_provider_protocol",
            ColumnDef::new(AgentSetting::ModelProviderProtocol)
                .text()
                .null()
                .to_owned(),
        )
        .await?;
        add_column_once(
            manager,
            AgentSetting::Table,
            "model_provider_model",
            ColumnDef::new(AgentSetting::ModelProviderModel)
                .text()
                .null()
                .to_owned(),
        )
        .await?;

        // The backfill reads only the legacy columns, so a retry recomputes
        // the same values.
        let db = manager.get_connection();
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT id, api_url, agent_type, agent_types_json, model FROM model_provider"
                    .to_string(),
            ))
            .await?;
        for row in rows {
            let id: i32 = row.try_get("", "id")?;
            let api_url: String = row.try_get("", "api_url")?;
            let agent_type_raw: String = row.try_get("", "agent_type")?;
            let agent_types_json: Option<String> = row.try_get("", "agent_types_json")?;
            let model: Option<String> = row.try_get("", "model")?;

            let agent_type = legacy::agent_type(&agent_type_raw, agent_types_json.as_deref());
            let endpoints = legacy::endpoints(&agent_type, &api_url);
            let models = legacy::model_ids(&agent_type, model.as_deref());
            let endpoints_json =
                serde_json::to_string(&endpoints).map_err(|e| DbErr::Custom(e.to_string()))?;
            let models_json = if models.is_empty() {
                None
            } else {
                Some(serde_json::to_string(&models).map_err(|e| DbErr::Custom(e.to_string()))?)
            };
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE model_provider SET endpoints_json = ?, models_json = ? WHERE id = ?",
                [
                    Value::from(endpoints_json),
                    Value::from(models_json),
                    Value::from(id),
                ],
            ))
            .await?;

            // The bindings keep what their provider had.
            let protocol = legacy::protocol(&agent_type).map(str::to_string);
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE agent_setting SET model_provider_protocol = ?, model_provider_model = ? \
                 WHERE model_provider_id = ?",
                [Value::from(protocol), Value::from(model), Value::from(id)],
            ))
            .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for column in [
            AgentSetting::ModelProviderModel,
            AgentSetting::ModelProviderProtocol,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(AgentSetting::Table)
                        .drop_column(column)
                        .to_owned(),
                )
                .await?;
        }
        for column in [
            ModelProvider::PresetId,
            ModelProvider::ModelsJson,
            ModelProvider::EndpointsJson,
        ] {
            manager
                .alter_table(
                    Table::alter()
                        .table(ModelProvider::Table)
                        .drop_column(column)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}

async fn add_column_once<T: Iden + 'static>(
    manager: &SchemaManager<'_>,
    table: T,
    column: &str,
    def: ColumnDef,
) -> Result<(), DbErr> {
    let table_name = table.to_string();
    if manager.has_column(&table_name, column).await? {
        return Ok(());
    }
    let mut def = def;
    manager
        .alter_table(Table::alter().table(table).add_column(&mut def).to_owned())
        .await
}

#[derive(DeriveIden)]
enum ModelProvider {
    Table,
    EndpointsJson,
    ModelsJson,
    PresetId,
}

#[derive(DeriveIden)]
enum AgentSetting {
    Table,
    ModelProviderProtocol,
    ModelProviderModel,
}

/// Reading a provider row written before providers were keyed by protocol,
/// when each one belonged to a single agent type and kept that agent's model
/// settings: `models::model_provider::legacy`, and the part of
/// `acp::codex_model_catalog::parse_model_config` it reads, as they were
/// when this migration was written, frozen here so what it converts never
/// changes with them. Config sync, which still reads snapshots taken before
/// this, keeps using the live ones; the root crate tests that the two agree.
pub mod legacy {
    use serde::{Deserialize, Serialize};
    use serde_json::{Map, Value};

    /// One format a provider serves, at its base URL, serialised as
    /// `ProviderEndpoint` is (`protocol` is the format's wire name).
    #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct Endpoint {
        pub protocol: &'static str,
        pub base_url: String,
    }

    /// A model the provider serves, serialised as `ProviderModelEntry` with
    /// no name and no context window.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
    pub struct ModelEntry {
        pub id: String,
    }

    /// The agent type a legacy row was for: `agent_type`, else the first of
    /// `agent_types_json` (rows from before the single-type migration).
    pub fn agent_type(agent_type: &str, agent_types_json: Option<&str>) -> String {
        if !agent_type.trim().is_empty() {
            return agent_type.trim().to_string();
        }
        agent_types_json
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .and_then(|list| list.into_iter().next())
            .unwrap_or_default()
    }

    /// The wire name of the format the agent a legacy row was for spoke to
    /// it. Only Claude Code, Codex and Gemini could have a provider.
    pub fn protocol(agent_type: &str) -> Option<&'static str> {
        match agent_type {
            "claude_code" => Some("anthropic_messages"),
            "codex" => Some("openai_responses"),
            "gemini" => Some("gemini"),
            _ => None,
        }
    }

    pub fn endpoints(agent_type: &str, api_url: &str) -> Vec<Endpoint> {
        match protocol(agent_type) {
            Some(protocol) if !api_url.trim().is_empty() => vec![Endpoint {
                protocol,
                base_url: api_url.trim().to_string(),
            }],
            _ => Vec::new(),
        }
    }

    /// The model ids a legacy row's agent-specific model value names, each
    /// once, in order: Claude's slots and picker ids, Codex's custom slugs and
    /// picked list ids, Gemini's model.
    pub fn model_ids(agent_type: &str, model: Option<&str>) -> Vec<ModelEntry> {
        let Some(raw) = model.map(str::trim).filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = Vec::new();
        match agent_type {
            "claude_code" => {
                if let Ok(Value::Object(obj)) = serde_json::from_str(raw) {
                    for key in [
                        "main",
                        "reasoning",
                        "haiku",
                        "sonnet",
                        "opus",
                        "fable",
                        "customOption",
                    ] {
                        if let Some(id) = obj.get(key).and_then(|v| v.as_str()) {
                            ids.push(id.to_string());
                        }
                    }
                    if let Some(list) = obj.get("pickerModels").and_then(|v| v.as_array()) {
                        ids.extend(list.iter().filter_map(|v| v.as_str()).map(str::to_string));
                    }
                }
            }
            "codex" => ids.extend(codex_model_ids(raw)),
            _ => ids.push(raw.to_string()),
        }
        let mut seen = std::collections::HashSet::new();
        ids.into_iter()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty() && seen.insert(id.clone()))
            .map(|id| ModelEntry { id })
            .collect()
    }

    /// A Codex custom model as the compact config stores it. Only `slug` is
    /// read; the other fields are kept so a value of the wrong shape fails
    /// the whole config, as the live parse does.
    #[allow(dead_code)]
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CodexCustomEntry {
        slug: String,
        #[serde(default)]
        display_name: Option<String>,
        #[serde(default)]
        context_window: Option<u64>,
        base: String,
        #[serde(default)]
        overrides: Map<String, Value>,
    }

    /// The compact Codex model config, less its `catalog` (read on its own,
    /// leniently). `excluded_officials` is not read but kept for the same
    /// reason as above.
    #[allow(dead_code)]
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CodexModelConfig {
        #[serde(default)]
        customs: Vec<CodexCustomEntry>,
        #[serde(default)]
        excluded_officials: Vec<String>,
        #[serde(default)]
        default: Option<String>,
    }

    /// The ids a Codex model value names, as `parse_model_config` read it:
    /// the customs' slugs, then the ids picked from the provider's list,
    /// then the default.
    ///
    /// - New shape `{"customs":[…],"excludedOfficials":[…],"default":…,
    ///   "catalog":{…}}` (any one of the keys is enough).
    /// - Legacy `{"models":[…],"default":…}`: each model's slug.
    /// - Any other JSON object: nothing.
    /// - A bare slug (JSON-quoted or not): that slug.
    fn codex_model_ids(raw: &str) -> Vec<String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(raw) {
            Ok(Value::Object(mut obj)) => {
                if obj.contains_key("customs")
                    || obj.contains_key("excludedOfficials")
                    || obj.contains_key("catalog")
                {
                    let selected = obj
                        .remove("catalog")
                        .as_ref()
                        .map(catalog_selected)
                        .unwrap_or_default();
                    let config: CodexModelConfig =
                        serde_json::from_value(Value::Object(obj)).unwrap_or_default();
                    let mut ids: Vec<String> =
                        config.customs.into_iter().map(|c| c.slug).collect();
                    ids.extend(selected);
                    ids.extend(config.default);
                    return ids;
                }
                if let Some(models) = obj.get("models").and_then(Value::as_array) {
                    let mut ids: Vec<String> = models.iter().filter_map(legacy_slug).collect();
                    ids.extend(obj.get("default").and_then(Value::as_str).map(str::to_owned));
                    return ids;
                }
                Vec::new()
            }
            Ok(Value::String(s)) => single_slug(&s),
            _ => single_slug(raw),
        }
    }

    /// The slug of one legacy `{slug,base,…}` entry.
    fn legacy_slug(m: &Value) -> Option<String> {
        m.as_object()?
            .get("slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    /// A bare slug: one custom cloning it, and the default.
    fn single_slug(slug: &str) -> Vec<String> {
        let slug = slug.trim().to_string();
        if slug.is_empty() {
            return Vec::new();
        }
        vec![slug.clone(), slug]
    }

    /// The ids picked from a provider's list (`catalog.selected`), trimmed,
    /// sorted and each once; nothing when `catalog` is not an object.
    fn catalog_selected(value: &Value) -> Vec<String> {
        let Some(obj) = value.as_object() else {
            return Vec::new();
        };
        let mut selected: Vec<String> = obj
            .get("selected")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        selected.sort();
        selected.dedup();
        selected
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    fn sql(s: &str) -> Statement {
        Statement::from_string(DbBackend::Sqlite, s.to_string())
    }

    async fn db_before_this_migration() -> DatabaseConnection {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        let all = Migrator::migrations();
        let before = all
            .iter()
            .position(|m| m.name() == "m20261130_000001_model_provider_protocols")
            .expect("migration listed");
        Migrator::up(&db, Some(before as u32)).await.unwrap();
        db
    }

    async fn one_string(db: &DatabaseConnection, query: &str) -> Option<String> {
        db.query_one_raw(sql(query))
            .await
            .unwrap()
            .and_then(|row| row.try_get::<Option<String>>("", "v").unwrap())
    }

    /// A run cut short after its first column leaves that column behind and
    /// the migration unrecorded; the next start must still get through.
    #[tokio::test]
    async fn a_run_cut_short_is_retried() {
        let db = db_before_this_migration().await;
        db.execute_raw(sql(
            "ALTER TABLE model_provider ADD COLUMN endpoints_json TEXT NOT NULL DEFAULT '[]'",
        ))
        .await
        .unwrap();
        Migrator::up(&db, None).await.unwrap();
        assert_eq!(
            one_string(&db, "SELECT CAST(COUNT(*) AS TEXT) AS v FROM pragma_table_info('agent_setting') WHERE name = 'model_provider_model'").await,
            Some("1".to_string())
        );
    }

    #[tokio::test]
    async fn every_provider_and_binding_converts_one_to_one() {
        let db = db_before_this_migration().await;
        let claude_model = r#"{"main":"glm-5.2","pickerModels":["kimi-k3"]}"#;
        for statement in [
            format!(
                "INSERT INTO model_provider (id, name, api_url, api_key, agent_types_json, agent_type, model, created_at, updated_at) \
                 VALUES (1, 'GW', 'https://gw/anthropic', 'sk-1', '[\"claude_code\"]', 'claude_code', '{claude_model}', '2026-01-01', '2026-01-01')"
            ),
            "INSERT INTO model_provider (id, name, api_url, api_key, agent_types_json, agent_type, model, created_at, updated_at) \
             VALUES (2, 'GW', 'https://gw/v1', 'sk-2', '[\"codex\"]', '', 'gpt-5.5', '2026-01-01', '2026-01-01')"
                .to_string(),
            "INSERT INTO model_provider (id, name, api_url, api_key, agent_types_json, agent_type, model, created_at, updated_at) \
             VALUES (3, 'Unused', 'https://g', 'sk-3', '[]', 'gemini', NULL, '2026-01-01', '2026-01-01')"
                .to_string(),
            "INSERT INTO agent_setting (agent_type, registry_id, enabled, sort_order, model_provider_id, created_at, updated_at) \
             VALUES ('\"claude_code\"', 'claude-code', 1, 0, 1, '2026-01-01', '2026-01-01')"
                .to_string(),
            "INSERT INTO agent_setting (agent_type, registry_id, enabled, sort_order, model_provider_id, created_at, updated_at) \
             VALUES ('\"codex\"', 'codex', 1, 1, 2, '2026-01-01', '2026-01-01')"
                .to_string(),
            "INSERT INTO agent_setting (agent_type, registry_id, enabled, sort_order, model_provider_id, created_at, updated_at) \
             VALUES ('\"gemini\"', 'gemini', 1, 2, NULL, '2026-01-01', '2026-01-01')"
                .to_string(),
        ] {
            db.execute_raw(sql(&statement)).await.unwrap();
        }

        Migrator::up(&db, None).await.unwrap();

        assert_eq!(
            one_string(
                &db,
                "SELECT endpoints_json AS v FROM model_provider WHERE id = 1"
            )
            .await,
            Some(
                r#"[{"protocol":"anthropic_messages","baseUrl":"https://gw/anthropic"}]"#
                    .to_string()
            )
        );
        // An empty agent_type reads the old list.
        assert_eq!(
            one_string(
                &db,
                "SELECT endpoints_json AS v FROM model_provider WHERE id = 2"
            )
            .await,
            Some(r#"[{"protocol":"openai_responses","baseUrl":"https://gw/v1"}]"#.to_string())
        );
        assert_eq!(
            one_string(
                &db,
                "SELECT endpoints_json AS v FROM model_provider WHERE id = 3"
            )
            .await,
            Some(r#"[{"protocol":"gemini","baseUrl":"https://g"}]"#.to_string())
        );
        assert_eq!(
            one_string(
                &db,
                "SELECT models_json AS v FROM model_provider WHERE id = 1"
            )
            .await,
            Some(r#"[{"id":"glm-5.2"},{"id":"kimi-k3"}]"#.to_string())
        );
        assert_eq!(
            one_string(
                &db,
                "SELECT models_json AS v FROM model_provider WHERE id = 3"
            )
            .await,
            None
        );
        // Same-named rows stay two rows.
        assert_eq!(
            one_string(
                &db,
                "SELECT CAST(COUNT(*) AS TEXT) AS v FROM model_provider WHERE name = 'GW'"
            )
            .await,
            Some("2".to_string())
        );

        let binding = |agent: &'static str, column: &'static str| {
            format!("SELECT {column} AS v FROM agent_setting WHERE agent_type = '\"{agent}\"'")
        };
        assert_eq!(
            one_string(&db, &binding("claude_code", "model_provider_protocol")).await,
            Some("anthropic_messages".to_string())
        );
        assert_eq!(
            one_string(&db, &binding("claude_code", "model_provider_model")).await,
            Some(claude_model.to_string())
        );
        assert_eq!(
            one_string(&db, &binding("codex", "model_provider_protocol")).await,
            Some("openai_responses".to_string())
        );
        assert_eq!(
            one_string(&db, &binding("codex", "model_provider_model")).await,
            Some("gpt-5.5".to_string())
        );
        assert_eq!(
            one_string(&db, &binding("gemini", "model_provider_protocol")).await,
            None
        );
    }
}
