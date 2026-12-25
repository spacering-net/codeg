use std::collections::HashMap;

use chrono::Utc;
use sea_orm::sea_query::Expr;
use sea_orm::DatabaseConnection;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, ConnectionTrait, DbBackend, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, Set, Statement,
};

use crate::db::entities::agent_setting;
use crate::db::error::DbError;
use crate::models::agent::AgentType;
use crate::parsers::{AgentEnv, AgentEnvs};

#[derive(Debug, Clone)]
pub struct AgentDefaultInput {
    pub agent_type: AgentType,
    pub registry_id: String,
    pub default_sort_order: i32,
}

/// The model provider an agent is bound to, as its settings row stores it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderBindingColumns {
    pub provider_id: Option<i32>,
    /// `ProviderProtocol` wire name.
    pub protocol: Option<String>,
    /// The agent's own model value for the provider.
    pub model: Option<String>,
}

impl ProviderBindingColumns {
    /// What `setting` holds now — for a write that must leave it as it is.
    pub fn of(setting: &agent_setting::Model) -> Self {
        Self {
            provider_id: setting.model_provider_id,
            protocol: setting.model_provider_protocol.clone(),
            model: setting.model_provider_model.clone(),
        }
    }

    /// No provider bound. A protocol or model left without a provider means
    /// nothing, so they are cleared with it.
    pub fn none() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone)]
pub struct AgentSettingsUpdate {
    pub enabled: bool,
    pub env_json: Option<String>,
    pub binding: ProviderBindingColumns,
}

fn default_enabled(agent_type: AgentType) -> bool {
    matches!(
        agent_type,
        AgentType::ClaudeCode
            | AgentType::Codex
            | AgentType::Gemini
            | AgentType::OpenCode
            | AgentType::OpenClaw
            | AgentType::Cline
            | AgentType::Hermes
            | AgentType::CodeBuddy
            | AgentType::KimiCode
            | AgentType::Pi
            | AgentType::Grok
            | AgentType::Cursor
            | AgentType::DeepSeek
            | AgentType::Qoder
            | AgentType::Antigravity
            | AgentType::Kiro
            | AgentType::ZCode
            | AgentType::Trae
            | AgentType::CommandCode
            | AgentType::MiniMaxCode
            // A user who just registered a custom agent wants to use it.
            | AgentType::Custom(_)
    )
}

pub async fn ensure_defaults(
    conn: &DatabaseConnection,
    defaults: &[AgentDefaultInput],
) -> Result<(), DbError> {
    // One read for all of them, and a write only for a row that is missing or
    // stale: every agent list goes through here, and writes from read paths
    // queue on SQLite's single write lock (Windows users saw the pool time
    // out under a few lists at once).
    let mut existing_rows: HashMap<String, agent_setting::Model> = agent_setting::Entity::find()
        .all(conn)
        .await?
        .into_iter()
        .map(|row| (row.agent_type.clone(), row))
        .collect();
    for default in defaults {
        let agent_type = serde_json::to_string(&default.agent_type)
            .map_err(|e| DbError::Migration(format!("agent_type serialize failed: {e}")))?;
        let existing = existing_rows.remove(&agent_type);

        if let Some(model) = existing {
            if model.registry_id != default.registry_id {
                let mut active = model.into_active_model();
                active.registry_id = Set(default.registry_id.clone());
                active.updated_at = Set(Utc::now());
                active.update(conn).await?;
            }
            continue;
        }

        let now = Utc::now();
        let active = agent_setting::ActiveModel {
            id: NotSet,
            agent_type: Set(agent_type),
            registry_id: Set(default.registry_id.clone()),
            enabled: Set(default_enabled(default.agent_type)),
            sort_order: Set(default.default_sort_order),
            installed_version: Set(None),
            env_json: Set(None),
            model_provider_id: Set(None),
            model_provider_protocol: Set(None),
            model_provider_model: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            use_as_backup: Set(true),
            backup_order: Set(0),
        };
        match active.insert(conn).await {
            Ok(_) => {}
            Err(e) if e.to_string().contains("UNIQUE constraint failed") => {
                // Another concurrent call already inserted this row — safe to ignore.
                continue;
            }
            Err(e) => return Err(e.into()),
        }
    }

    Ok(())
}

pub async fn list(conn: &DatabaseConnection) -> Result<Vec<agent_setting::Model>, DbError> {
    let rows = agent_setting::Entity::find()
        .order_by_asc(agent_setting::Column::SortOrder)
        .all(conn)
        .await?;
    Ok(rows)
}

pub async fn list_map_by_agent_type(
    conn: &DatabaseConnection,
) -> Result<HashMap<AgentType, agent_setting::Model>, DbError> {
    let rows = list(conn).await?;
    let mut map = HashMap::new();
    for row in rows {
        if let Ok(agent_type) = serde_json::from_str::<AgentType>(&row.agent_type) {
            map.insert(agent_type, row);
        }
    }
    Ok(map)
}

pub async fn get_by_agent_type(
    conn: &DatabaseConnection,
    agent_type: AgentType,
) -> Result<Option<agent_setting::Model>, DbError> {
    let agent_type_str = serde_json::to_string(&agent_type)
        .map_err(|e| DbError::Migration(format!("agent_type serialize failed: {e}")))?;
    let model = agent_setting::Entity::find()
        .filter(agent_setting::Column::AgentType.eq(agent_type_str))
        .one(conn)
        .await?;
    Ok(model)
}

/// The environment `agent_type` is launched with, from its saved `env_json` —
/// what a history parser needs to look where the agent actually writes (see
/// [`AgentEnv`]).
///
/// Only `env_json`: the launch also folds in the agent's own config file and
/// provider credentials (`commands::acp::build_session_runtime_env`), but
/// those carry API settings rather than a relocated home, and reading them on
/// every history read would mean reading credential files.
///
/// A settings read that fails costs only the overrides: the caller still gets
/// codeg's own environment, which is where every history read looked before
/// the settings were consulted at all.
pub async fn load_agent_env(conn: &DatabaseConnection, agent_type: AgentType) -> AgentEnv {
    match get_by_agent_type(conn, agent_type).await {
        Ok(row) => AgentEnv::from_env_json(row.as_ref().and_then(|m| m.env_json.as_deref())),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::db::service::agent_setting_service", 
                %agent_type,
                %error,
                "agent env: settings read failed; reading history with codeg's own environment"
            );
            AgentEnv::inherited()
        }
    }
}

/// [`load_agent_env`] for every agent at once, for a caller reading several
/// agents' histories in one pass.
pub async fn load_agent_envs(conn: &DatabaseConnection) -> AgentEnvs {
    let mut envs = AgentEnvs::default();
    match list_map_by_agent_type(conn).await {
        Ok(rows) => {
            for (agent_type, row) in rows {
                envs.insert(agent_type, AgentEnv::from_env_json(row.env_json.as_deref()));
            }
        }
        Err(error) => tracing::warn!(target: "codeg_lib::db::service::agent_setting_service", 
            %error,
            "agent env: settings read failed; reading history with codeg's own environment"
        ),
    }
    envs
}

pub async fn update(
    conn: &DatabaseConnection,
    agent_type: AgentType,
    patch: AgentSettingsUpdate,
) -> Result<(), DbError> {
    let agent_type_str = serde_json::to_string(&agent_type)
        .map_err(|e| DbError::Migration(format!("agent_type serialize failed: {e}")))?;
    let model = agent_setting::Entity::find()
        .filter(agent_setting::Column::AgentType.eq(agent_type_str.clone()))
        .one(conn)
        .await?
        .ok_or_else(|| DbError::Migration(format!("agent setting not found: {agent_type_str}")))?;

    let mut active = model.into_active_model();
    active.enabled = Set(patch.enabled);
    active.env_json = Set(patch.env_json);
    let binding = if patch.binding.provider_id.is_some() {
        patch.binding
    } else {
        ProviderBindingColumns::none()
    };
    active.model_provider_id = Set(binding.provider_id);
    active.model_provider_protocol = Set(binding.protocol);
    active.model_provider_model = Set(binding.model);
    active.updated_at = Set(Utc::now());
    active.update(conn).await?;
    Ok(())
}

/// Update the enabled flag and env alone, in one statement that leaves the
/// model provider column out — a binding made meanwhile is never undone.
pub async fn update_preferences(
    conn: &DatabaseConnection,
    agent_type: AgentType,
    enabled: bool,
    env_json: Option<String>,
) -> Result<(), DbError> {
    let agent_type_str = serde_json::to_string(&agent_type)
        .map_err(|e| DbError::Migration(format!("agent_type serialize failed: {e}")))?;
    let updated = agent_setting::Entity::update_many()
        .col_expr(agent_setting::Column::Enabled, Expr::value(enabled))
        .col_expr(agent_setting::Column::EnvJson, Expr::value(env_json))
        .col_expr(agent_setting::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(agent_setting::Column::AgentType.eq(agent_type_str.clone()))
        .exec(conn)
        .await?;
    if updated.rows_affected == 0 {
        return Err(DbError::Migration(format!(
            "agent setting not found: {agent_type_str}"
        )));
    }
    Ok(())
}

pub async fn set_installed_version(
    conn: &DatabaseConnection,
    agent_type: AgentType,
    installed_version: Option<String>,
) -> Result<(), DbError> {
    let agent_type_str = serde_json::to_string(&agent_type)
        .map_err(|e| DbError::Migration(format!("agent_type serialize failed: {e}")))?;
    if let Some(model) = agent_setting::Entity::find()
        .filter(agent_setting::Column::AgentType.eq(agent_type_str))
        .one(conn)
        .await?
    {
        // Unchanged: no write. The list and status paths mirror every probe
        // here, so an unconditional write would take SQLite's write lock for
        // nothing on each of them.
        if model.installed_version == installed_version {
            return Ok(());
        }
        let mut active = model.into_active_model();
        active.installed_version = Set(installed_version);
        active.updated_at = Set(Utc::now());
        active.update(conn).await?;
    }
    Ok(())
}

pub async fn reorder(conn: &DatabaseConnection, agent_types: &[AgentType]) -> Result<(), DbError> {
    if agent_types.is_empty() {
        return Ok(());
    }

    match reorder_once(conn, agent_types).await {
        Ok(()) => Ok(()),
        Err(err) if is_sqlite_full_error(&err) => {
            // Try truncating WAL once to reclaim space and retry.
            conn.execute_raw(Statement::from_string(
                DbBackend::Sqlite,
                "PRAGMA wal_checkpoint(TRUNCATE);".to_owned(),
            ))
            .await?;
            reorder_once(conn, agent_types).await
        }
        Err(err) => Err(err),
    }
}

async fn reorder_once(conn: &DatabaseConnection, agent_types: &[AgentType]) -> Result<(), DbError> {
    let now = Utc::now();
    for (index, agent_type) in agent_types.iter().enumerate() {
        let agent_type_str = serde_json::to_string(agent_type)
            .map_err(|e| DbError::Migration(format!("agent_type serialize failed: {e}")))?;

        if let Some(model) = agent_setting::Entity::find()
            .filter(agent_setting::Column::AgentType.eq(agent_type_str))
            .one(conn)
            .await?
        {
            // Skip unchanged rows to reduce write pressure when repeatedly dragging.
            if model.sort_order == index as i32 {
                continue;
            }
            let mut active = model.into_active_model();
            active.sort_order = Set(index as i32);
            active.updated_at = Set(now);
            active.update(conn).await?;
        }
    }
    Ok(())
}

pub async fn find_by_model_provider_id(
    conn: &DatabaseConnection,
    model_provider_id: i32,
) -> Result<Vec<agent_setting::Model>, DbError> {
    let rows = agent_setting::Entity::find()
        .filter(agent_setting::Column::ModelProviderId.eq(Some(model_provider_id)))
        .all(conn)
        .await?;
    Ok(rows)
}

fn is_sqlite_full_error(err: &DbError) -> bool {
    let message = err.to_string();
    message.contains("database or disk is full") || message.contains("(code: 13)")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every built-in starts enabled. The match above has no catch-all arm for
    // "the rest", so a newly added agent missing from it silently ships
    // disabled — which is how Kiro would have arrived.
    #[test]
    fn every_builtin_defaults_to_enabled() {
        for agent in crate::models::agent::BUILTIN_AGENT_TYPES {
            assert!(default_enabled(*agent), "{agent:?} defaults to disabled");
        }
    }

    fn default_for(agent_type: AgentType) -> AgentDefaultInput {
        AgentDefaultInput {
            agent_type,
            registry_id: "registry-id".to_string(),
            default_sort_order: 0,
        }
    }

    // Agent lists run these on every call; a write that changes nothing still
    // queues on SQLite's write lock, which is how a few lists at once timed
    // the pool out on Windows. Nothing changed ⇒ the row is left untouched.
    #[tokio::test]
    async fn unchanged_defaults_and_version_do_not_write() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let agent = AgentType::ClaudeCode;
        ensure_defaults(&db.conn, &[default_for(agent)])
            .await
            .unwrap();
        set_installed_version(&db.conn, agent, Some("1.0.0".into()))
            .await
            .unwrap();
        let before = get_by_agent_type(&db.conn, agent).await.unwrap().unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        ensure_defaults(&db.conn, &[default_for(agent)])
            .await
            .unwrap();
        set_installed_version(&db.conn, agent, Some("1.0.0".into()))
            .await
            .unwrap();
        let after = get_by_agent_type(&db.conn, agent).await.unwrap().unwrap();
        assert_eq!(after.updated_at, before.updated_at);

        // A real change is still written.
        set_installed_version(&db.conn, agent, Some("1.0.1".into()))
            .await
            .unwrap();
        let changed = get_by_agent_type(&db.conn, agent).await.unwrap().unwrap();
        assert_eq!(changed.installed_version.as_deref(), Some("1.0.1"));
        assert!(changed.updated_at > before.updated_at);
    }
}
