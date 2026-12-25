//! Agent instances as delegation sees them (DESIGN §5): which added
//! instances `delegate_to_agent` may name, whether one can run a child right
//! now, and which instance a child conversation is bound to (written with the
//! child row itself, from its `DelegationLink`).
//!
//! A target is `kind` (the kind's default instance) or `kind@slug` (an added
//! one). A default instance is its kind's settings row, so everything about it
//! is checked where the kind is (a disabled agent fails to launch); only added
//! instances are looked up here.

use std::collections::HashSet;

use codeg_protocol::agent::AgentInstanceId;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
};

use crate::db::entities::conversation;
use crate::db::error::DbError;
use crate::db::service::agent_instance_service;
use crate::models::agent::AgentType;

/// Why `instance` cannot run a delegated child now; `None` when it can. An
/// added instance must exist, be enabled, and not be deleted. A read that
/// fails refuses too: running on an account that may be switched off is worse
/// than not running.
pub async fn instance_refusal(
    conn: &DatabaseConnection,
    instance: &AgentInstanceId,
) -> Option<String> {
    if instance.is_default() {
        return None;
    }
    match agent_instance_service::get(conn, instance).await {
        Ok(Some(summary)) if summary.removed_at.is_some() => {
            Some(format!("the account {instance} was deleted"))
        }
        Ok(Some(summary)) if !summary.enabled => {
            Some(format!("the account {instance} is disabled in settings"))
        }
        Ok(Some(_)) => None,
        Ok(None) => Some(format!("there is no account {instance}")),
        Err(e) => Some(format!("the account {instance} could not be read: {e}")),
    }
}

/// The instance a conversation row runs on: its `agent_instance` column when
/// that names an instance of `agent_type`, else `agent_type`'s default (every
/// row from before instances, and NULL).
pub fn conversation_instance(agent_type: AgentType, column: Option<&str>) -> AgentInstanceId {
    column
        .and_then(|raw| raw.parse::<AgentInstanceId>().ok())
        .filter(|id| id.kind() == agent_type)
        .unwrap_or_else(|| AgentInstanceId::default_for(agent_type))
}

/// The conversation's `agent_instance` column as stored (`None`: NULL, or no
/// such row).
pub async fn conversation_column(
    conn: &DatabaseConnection,
    conversation_id: i32,
) -> Result<Option<String>, DbError> {
    Ok(conversation::Entity::find_by_id(conversation_id)
        .one(conn)
        .await?
        .and_then(|row| row.agent_instance))
}

/// The live conversation of `kind` that holds the native session
/// `session_id`. Several accounts can each hold a copy of one: `instance`'s
/// when it has one, else the one used last.
pub async fn conversation_of_session<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    session_id: &str,
    instance: Option<&AgentInstanceId>,
) -> Result<Option<conversation::Model>, DbErr> {
    let rows = conversation::Entity::find()
        .filter(conversation::Column::ExternalId.eq(session_id))
        .filter(conversation::Column::AgentType.eq(kind.as_wire().into_owned()))
        .filter(conversation::Column::DeletedAt.is_null())
        .order_by_desc(conversation::Column::UpdatedAt)
        .all(conn)
        .await?;
    let own = instance.and_then(|instance| {
        rows.iter()
            .position(|row| conversation_instance(kind, row.agent_instance.as_deref()) == *instance)
    });
    Ok(rows.into_iter().nth(own.unwrap_or(0)))
}

/// The added instances `delegate_to_agent` may name (`kind@slug`), appended
/// to its `agent_type` enum through `--agent-instances`: enabled and not
/// deleted, of a kind that is offered itself — a built-in not in
/// `disabled_wire_slugs`, or a registered custom agent not in it; each kind's
/// in its Accounts order. A read that fails lists none: the list only narrows
/// what the agent is told, and the spawn-time refusal stays the hard gate.
pub async fn delegate_instance_targets(
    conn: &DatabaseConnection,
    disabled_wire_slugs: &[String],
) -> Vec<String> {
    let rows = match agent_instance_service::list_rows(conn, None, false).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::delegation::instances",
                "[delegation] reading agent instances failed ({e}); none offered this launch"
            );
            return Vec::new();
        }
    };
    let disabled: HashSet<&str> = disabled_wire_slugs.iter().map(String::as_str).collect();
    let customs: HashSet<AgentType> = crate::acp::custom_registry::all().into_iter().collect();
    rows.into_iter()
        .filter(|row| row.enabled && row.removed_at.is_none())
        .filter_map(|row| row.id.parse::<AgentInstanceId>().ok())
        .filter(|id| !id.is_default())
        .filter(|id| {
            let kind = id.kind();
            !disabled.contains(&*kind.as_wire())
                && (!kind.is_custom() || customs.contains(&kind))
        })
        .map(|id| id.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use codeg_protocol::agent::AccountMode;

    use super::*;
    use crate::acp::delegation::spawner::DelegationLink;
    use crate::db::service::agent_instance_service::{InstancePatch, NewInstance};
    use crate::db::service::conversation_service;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid id")
    }

    async fn add(conn: &DatabaseConnection, kind: AgentType, slug: &str, mode: AccountMode) {
        agent_instance_service::create(
            conn,
            NewInstance {
                kind,
                slug: slug.to_owned(),
                name: format!("Account {slug}"),
                color: None,
                account_mode: mode,
                home_dir: None,
                share_with: None,
                env: BTreeMap::new(),
            },
        )
        .await
        .expect("instance created");
    }

    async fn disable(conn: &DatabaseConnection, raw: &str) {
        agent_instance_service::update(
            conn,
            &id(raw),
            InstancePatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("disabled");
    }

    #[tokio::test]
    async fn only_a_live_enabled_added_instance_may_run() {
        let db = fresh_in_memory_db().await;
        add(&db.conn, AgentType::Codex, "work", AccountMode::SeparateFolder).await;
        add(&db.conn, AgentType::Codex, "off", AccountMode::SeparateFolder).await;
        add(&db.conn, AgentType::Codex, "gone", AccountMode::SeparateFolder).await;
        disable(&db.conn, "codex@off").await;
        agent_instance_service::tombstone(&db.conn, &id("codex@gone"))
            .await
            .expect("tombstoned");

        // A default instance is its kind: checked where the kind launches.
        assert_eq!(instance_refusal(&db.conn, &id("codex")).await, None);
        assert_eq!(instance_refusal(&db.conn, &id("codex@work")).await, None);
        let off = instance_refusal(&db.conn, &id("codex@off")).await.unwrap();
        assert!(off.contains("codex@off") && off.contains("disabled"), "{off}");
        let gone = instance_refusal(&db.conn, &id("codex@gone")).await.unwrap();
        assert!(gone.contains("deleted"), "{gone}");
        let unknown = instance_refusal(&db.conn, &id("codex@nobody")).await.unwrap();
        assert!(unknown.contains("no account codex@nobody"), "{unknown}");
    }

    /// A child row is written on its instance with the rest of its
    /// delegation link: an added instance is stored, a default one (or none)
    /// is NULL, and one of another agent is never stored on this agent's row.
    #[tokio::test]
    async fn a_child_row_stores_an_added_instance_and_null_for_a_default_one() {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/work/b3-bind").await;
        let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        // An old row: NULL, read as the default instance.
        assert_eq!(conversation_column(&db.conn, parent).await.unwrap(), None);
        assert!(conversation_instance(AgentType::ClaudeCode, None).is_default());

        async fn child(
            conn: &DatabaseConnection,
            folder: i32,
            parent: i32,
            call: &str,
            agent_instance: Option<AgentInstanceId>,
        ) -> i32 {
            conversation_service::create_with_delegation(
                conn,
                folder,
                AgentType::Codex,
                None,
                None,
                Some(DelegationLink {
                    parent_conversation_id: parent,
                    parent_tool_use_id: format!("pt-{call}"),
                    delegation_call_id: call.to_string(),
                    assistant: None,
                    agent_instance,
                }),
            )
            .await
            .expect("child row")
            .id
        }

        let added = child(&db.conn, folder, parent, "call-added", Some(id("codex@work"))).await;
        let stored = conversation_column(&db.conn, added).await.unwrap();
        assert_eq!(stored.as_deref(), Some("codex@work"));
        assert_eq!(
            conversation_instance(AgentType::Codex, stored.as_deref()),
            id("codex@work")
        );
        for (call, agent_instance) in [
            ("call-default", Some(id("codex"))),
            ("call-none", None),
            ("call-crossed", Some(id("claude_code@team"))),
        ] {
            let row = child(&db.conn, folder, parent, call, agent_instance).await;
            assert_eq!(conversation_column(&db.conn, row).await.unwrap(), None, "{call}");
        }
    }

    #[test]
    fn a_column_of_another_kind_or_unreadable_reads_as_the_default() {
        assert!(conversation_instance(AgentType::Codex, Some("claude_code@work")).is_default());
        assert!(conversation_instance(AgentType::Codex, Some("codex@Not Valid")).is_default());
        assert_eq!(
            conversation_instance(AgentType::Codex, Some("codex@work")),
            id("codex@work")
        );
    }

    #[tokio::test]
    async fn the_offered_instances_skip_disabled_deleted_and_those_of_a_disabled_kind() {
        let db = fresh_in_memory_db().await;
        add(&db.conn, AgentType::Codex, "work", AccountMode::SeparateFolder).await;
        add(&db.conn, AgentType::Codex, "off", AccountMode::SeparateFolder).await;
        add(&db.conn, AgentType::Codex, "gone", AccountMode::SeparateFolder).await;
        add(&db.conn, AgentType::ClaudeCode, "team", AccountMode::SeparateFolder).await;
        disable(&db.conn, "codex@off").await;
        agent_instance_service::tombstone(&db.conn, &id("codex@gone"))
            .await
            .unwrap();

        assert_eq!(
            delegate_instance_targets(&db.conn, &[]).await,
            ["claude_code@team", "codex@work"].map(String::from)
        );
        // Claude Code switched off: its accounts go with it.
        assert_eq!(
            delegate_instance_targets(&db.conn, &["claude_code".to_string()]).await,
            ["codex@work".to_string()]
        );
    }

    #[tokio::test]
    async fn an_unregistered_custom_agents_accounts_are_not_offered() {
        let db = fresh_in_memory_db().await;
        let kind = AgentType::custom("b3-never-registered").unwrap();
        add(&db.conn, kind, "alt", AccountMode::Preset).await;
        assert!(delegate_instance_targets(&db.conn, &[]).await.is_empty());
    }
}
