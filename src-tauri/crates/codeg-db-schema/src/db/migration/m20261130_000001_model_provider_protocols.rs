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

use crate::models::model_provider::legacy;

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
            .query_all(Statement::from_string(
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
            db.execute(Statement::from_sql_and_values(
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
            let protocol = legacy::protocol(&agent_type).map(|p| p.as_str().to_string());
            db.execute(Statement::from_sql_and_values(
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
        db.query_one(sql(query))
            .await
            .unwrap()
            .and_then(|row| row.try_get::<Option<String>>("", "v").unwrap())
    }

    /// A run cut short after its first column leaves that column behind and
    /// the migration unrecorded; the next start must still get through.
    #[tokio::test]
    async fn a_run_cut_short_is_retried() {
        let db = db_before_this_migration().await;
        db.execute(sql(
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
            db.execute(sql(&statement)).await.unwrap();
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
