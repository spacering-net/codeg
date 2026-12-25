//! The agent list (plan §6.2 `agents:read`, deltas D14).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! Composed from read-only sources only, never `acp_list_agents_core`
//! (which adds `agent_setting` rows and writes probed versions back):
//!
//! - the registry's agents (built-in and the user's custom ones) with their
//!   `agent_setting` rows as stored (no defaults are added);
//! - `available` from `verify_agent_installed`, which only probes;
//! - `version` from the row's recorded `installed_version` (not re-probed);
//! - the agents active extensions contribute, from the extension agent
//!   catalog the root crate installs into the ACP bridge;
//! - `models` from the models Codeg's conversations recorded per agent.
//!
//! Nothing about an agent's configuration (environment, credentials, config
//! files) is exposed.

use std::collections::HashMap;

use codeg_extension::api::agents::{AgentList, AgentModel, AgentSummary, ListAgentsParams};
use codeg_extension::ids::InstanceId;
use codeg_extension::{ExtError, ExtResult};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use crate::acp::registry;
use crate::commands::acp::verify_agent_installed;
use crate::db::entities::conversation;
use crate::db::service::agent_setting_service;
use crate::extensions::gateway::MethodContext;
use crate::models::AgentType;

/// `agents/list`. The installed agents and their models from read-only queries; never `acp_list_agents_core`, which writes (plan deltas D14).
///
/// In the order the user arranged them (the settings' sort order, else the
/// registry's), then by name; extension agents without a settings row come
/// after the registry's agents. Disabled agents only with
/// `includeDisabled`. Errors: `internal` when the database fails.
pub async fn list(cx: &MethodContext<'_>, params: ListAgentsParams) -> ExtResult<AgentList> {
    let conn = &cx.deps.services.db.conn;
    let settings = agent_setting_service::list_map_by_agent_type(conn)
        .await
        .map_err(|error| ExtError::internal(format!("agent settings: {error}")))?;
    let mut models = known_models(conn).await?;

    let registry_agents = registry::all_acp_agents();
    let after_registry = i32::try_from(registry_agents.len()).unwrap_or(i32::MAX);
    let mut rows: Vec<(i32, AgentSummary)> = Vec::new();

    for (index, agent_type) in registry_agents.into_iter().enumerate() {
        let setting = settings.get(&agent_type);
        let enabled = setting.map(|row| row.enabled).unwrap_or(true);
        if !enabled && !params.include_disabled {
            continue;
        }
        let sort_order = setting
            .map(|row| row.sort_order)
            .unwrap_or_else(|| i32::try_from(index).unwrap_or(i32::MAX));
        let version = setting.and_then(|row| row.installed_version.clone());
        let name = registry::get_agent_meta(agent_type).name.to_owned();
        let available = verify_agent_installed(agent_type).await.is_ok();
        let wire = agent_type.as_wire().into_owned();
        let agent_models = models.remove(&wire).unwrap_or_default();
        rows.push((
            sort_order,
            AgentSummary {
                agent: wire,
                name,
                available,
                enabled,
                version,
                extension: None,
                models: agent_models,
            },
        ));
    }

    // The extension agents. Only read once a bridge is installed (the ACP
    // bridge's rule); its catalog lists the agents of active extensions only.
    let contributed: Vec<(String, String, InstanceId)> = if crate::acp::ext_bridge::is_installed() {
        crate::acp::ext_bridge::current()
            .agents
            .snapshot()
            .iter()
            .map(|entry| {
                (
                    entry.id.wire(),
                    entry.name.clone(),
                    entry.activation.instance.clone(),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    for (index, (wire, name, extension)) in contributed.into_iter().enumerate() {
        if rows.iter().any(|(_, summary)| summary.agent == wire) {
            continue;
        }
        let agent_type = AgentType::from_wire(&wire);
        let setting = agent_type.and_then(|agent_type| settings.get(&agent_type));
        let enabled = setting.map(|row| row.enabled).unwrap_or(true);
        if !enabled && !params.include_disabled {
            continue;
        }
        let sort_order = setting.map(|row| row.sort_order).unwrap_or_else(|| {
            after_registry.saturating_add(i32::try_from(index).unwrap_or(i32::MAX))
        });
        let version = setting.and_then(|row| row.installed_version.clone());
        let available = match agent_type {
            Some(agent_type) => verify_agent_installed(agent_type).await.is_ok(),
            None => false,
        };
        let agent_models = models.remove(&wire).unwrap_or_default();
        rows.push((
            sort_order,
            AgentSummary {
                agent: wire,
                name,
                available,
                enabled,
                version,
                extension: Some(extension),
                models: agent_models,
            },
        ));
    }

    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    Ok(AgentList {
        agents: rows.into_iter().map(|(_, summary)| summary).collect(),
    })
}

/// The models each agent's live conversations recorded, by the agent's wire
/// form (`conversation.agent_type`), sorted by model id.
async fn known_models(conn: &DatabaseConnection) -> ExtResult<HashMap<String, Vec<AgentModel>>> {
    let pairs: Vec<(String, Option<String>)> = conversation::Entity::find()
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(conversation::Column::Model.is_not_null())
        .select_only()
        .column(conversation::Column::AgentType)
        .column(conversation::Column::Model)
        .distinct()
        .order_by_asc(conversation::Column::AgentType)
        .order_by_asc(conversation::Column::Model)
        .into_tuple()
        .all(conn)
        .await
        .map_err(|error| ExtError::internal(format!("conversation models: {error}")))?;
    let mut models: HashMap<String, Vec<AgentModel>> = HashMap::new();
    for (agent, model) in pairs {
        let Some(model) = model.filter(|model| !model.trim().is_empty()) else {
            continue;
        };
        models.entry(agent).or_default().push(AgentModel {
            id: model.clone(),
            name: model,
        });
    }
    Ok(models)
}

#[cfg(test)]
mod tests {
    use codeg_extension::api::agents::{AgentModel, ListAgentsParams};
    use codeg_extension::Capability;
    use sea_orm::sea_query::Expr;
    use sea_orm::{ActiveValue, ColumnTrait, EntityTrait, QueryFilter};

    use crate::db::entities::{agent_setting, conversation};
    use crate::db::test_helpers::{seed_conversation, seed_folder};
    use crate::extensions::gateway::testkit::fixture;
    use crate::models::AgentType;

    #[tokio::test]
    async fn methods_agents_list_is_read_only() {
        // agents/list writes no agent_setting row and no installed_version (deltas D14).
        let fx = fixture().await;
        let conn = fx.state.db.conn.clone();

        // One stored row: Codex, disabled, with a recorded version.
        let now = chrono::Utc::now();
        agent_setting::Entity::insert(agent_setting::ActiveModel {
            id: ActiveValue::NotSet,
            agent_type: ActiveValue::Set(
                serde_json::to_string(&AgentType::Codex).expect("agent type"),
            ),
            registry_id: ActiveValue::Set(
                crate::acp::registry::registry_id_for(AgentType::Codex).to_owned(),
            ),
            enabled: ActiveValue::Set(false),
            // Before every registry position (they start at 0).
            sort_order: ActiveValue::Set(-1),
            installed_version: ActiveValue::Set(Some("1.2.3".to_owned())),
            env_json: ActiveValue::Set(Some(r#"{"OPENAI_API_KEY":"sk-secret"}"#.to_owned())),
            model_provider_id: ActiveValue::Set(None),
            model_provider_protocol: ActiveValue::Set(None),
            model_provider_model: ActiveValue::Set(None),
            created_at: ActiveValue::Set(now),
            updated_at: ActiveValue::Set(now),
            use_as_backup: ActiveValue::Set(true),
            backup_order: ActiveValue::Set(0),
        })
        .exec(&conn)
        .await
        .expect("seed the Codex row");

        // A Claude conversation that recorded a model.
        let folder = seed_folder(&fx.state.db, "/tmp/m3-agents").await;
        let conversation_id = seed_conversation(&fx.state.db, folder, AgentType::ClaudeCode).await;
        conversation::Entity::update_many()
            .col_expr(conversation::Column::Model, Expr::value("claude-opus"))
            .filter(conversation::Column::Id.eq(conversation_id))
            .exec(&conn)
            .await
            .expect("record the model");

        let rows_before = agent_setting::Entity::find()
            .all(&conn)
            .await
            .expect("rows");

        let activation = fx.activate("acme.board", &[Capability::AgentsRead]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);

        let enabled_only = super::list(&cx, ListAgentsParams::default())
            .await
            .expect("list");
        assert!(
            enabled_only
                .agents
                .iter()
                .all(|agent| agent.agent != "codex"),
            "the disabled agent is left out"
        );
        let claude = enabled_only
            .agents
            .iter()
            .find(|agent| agent.agent == "claude_code")
            .expect("Claude Code is listed");
        assert!(claude.enabled);
        assert_eq!(claude.extension, None);
        assert_eq!(
            claude.models,
            vec![AgentModel {
                id: "claude-opus".to_owned(),
                name: "claude-opus".to_owned(),
            }]
        );

        let everything = super::list(
            &cx,
            ListAgentsParams {
                include_disabled: true,
            },
        )
        .await
        .expect("list");
        let codex = everything
            .agents
            .iter()
            .find(|agent| agent.agent == "codex")
            .expect("Codex is listed with includeDisabled");
        assert!(!codex.enabled);
        assert_eq!(codex.version.as_deref(), Some("1.2.3"));
        assert_eq!(
            everything.agents.first().map(|agent| agent.agent.as_str()),
            Some("codex"),
            "the stored sort order comes first"
        );
        let wire = serde_json::to_string(&everything).expect("serialize");
        assert!(!wire.contains("sk-secret"), "no configuration is exposed");

        let rows_after = agent_setting::Entity::find()
            .all(&conn)
            .await
            .expect("rows");
        assert_eq!(rows_after, rows_before, "no row added, none changed");
        assert_eq!(rows_after.len(), 1);
    }
}
