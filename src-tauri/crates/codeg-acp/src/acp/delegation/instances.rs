//! Sources as delegation sees them: which of them `delegate_to_agent` may
//! name, whether one can run a child right now, and which one a child
//! conversation is on (written with the child row itself, from its
//! `DelegationLink`).
//!
//! A target is `kind` (by the rules) or `kind@slug` (a source beside the
//! kind's own settings). The own settings are checked where the kind is (a
//! disabled agent fails to launch); only the others are looked up here.

use std::collections::HashSet;
use std::path::{Component, Path};

use codeg_protocol::agent::{AgentInstanceId, NoSource, PickOutcome, PickReason, Picked};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
};

use crate::acp::manager::launch_dir_matches;
use crate::agents::history_group::lexical_normal;
use crate::db::entities::{conversation, folder};
use crate::db::error::DbError;
use crate::db::service::{agent_instance_service, conversation_source_service};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::models::AgentPick;
use crate::sources::picker::{PickFor, PickRequest};
use crate::sources::start;

/// The source a new child of the conversation `parent_id` starts on: the one
/// fixed for it, else by the rules of its kind, which can follow a parent of
/// the same kind; within what the folder it works in (`working_dir`) allows,
/// or the parent's when that one is no folder of the workspace. While all of
/// them are used up it starts on the one that is back first, and its first
/// turn waits there. Otherwise the reason there is none.
pub async fn source_of_child(
    db: &AppDatabase,
    data_dir: &Path,
    pick: &AgentPick,
    parent_id: i32,
    working_dir: Option<&str>,
) -> Result<Picked, String> {
    let kind = pick.agent;
    let parent = conversation::Entity::find_by_id(parent_id)
        .one(&db.conn)
        .await
        .map_err(|e| e.to_string())?;
    let same_kind = parent
        .as_ref()
        .filter(|parent| parent.agent_type == kind.as_wire());
    let parent_on = match same_kind {
        Some(parent) => {
            let row = conversation_source_service::get(&db.conn, parent.id)
                .await
                .map_err(|e| e.to_string())?;
            let reason = row.as_ref().and_then(conversation_source_service::reason_of);
            Some((
                conversation_instance(kind, parent.agent_instance.as_deref()),
                reason.is_some_and(|reason| reason.by_hand()),
            ))
        }
        None => None,
    };
    let works_in = match working_dir {
        Some(dir) => folder_at(&db.conn, dir).await.map_err(|e| e.to_string())?,
        None => None,
    };
    let works_in = works_in.map(|folder| folder.id);
    let request = PickRequest {
        kind,
        folder_id: works_in.or(parent.map(|parent| parent.folder_id)),
        for_whom: PickFor::Subagent {
            parent: parent_on.as_ref().map(|(on, by_hand)| (on, *by_hand)),
        },
        fixed: pick.fixed.as_ref(),
    };
    let outcome = start::pick(db, data_dir, request)
        .await
        .map_err(|e| e.to_string())?;
    match outcome {
        PickOutcome::Picked(picked) => Ok(picked),
        PickOutcome::NoSource {
            why: NoSource::AllOut {
                instance: Some(instance),
                earliest: Some(_),
            },
        } => Ok(Picked {
            instance,
            model: None,
            reason: match pick.fixed {
                Some(_) => PickReason::Fixed,
                None => PickReason::Unknown,
            },
        }),
        none => Err(start::why_not(&db.conn, kind, &none).await),
    }
}

/// The folder at `path`, however an agent wrote it (a slash at the end, `..`,
/// a link); a removed one too: the child's row brings it back
/// (`ensure_folder_for_path`), with the limits it had.
pub(crate) async fn folder_at(
    conn: &DatabaseConnection,
    path: &str,
) -> Result<Option<folder::Model>, DbErr> {
    let path = Path::new(path);
    // After a link, `..` leads out of what it links to.
    let climbs = path.components().any(|part| part == Component::ParentDir);
    let real = climbs.then(|| std::fs::canonicalize(path).ok()).flatten();
    let dir = real.unwrap_or_else(|| lexical_normal(path));
    let row = folder::Entity::find()
        .filter(folder::Column::Path.eq(dir.to_string_lossy().into_owned()))
        .one(conn)
        .await?;
    if row.is_some() {
        return Ok(row);
    }
    let rows = folder::Entity::find().all(conn).await?;
    Ok(rows
        .into_iter()
        .find(|row| launch_dir_matches(Some(&dir), &row.path)))
}

/// Why `instance` cannot run a delegated child now; `None` when it can. One
/// beside the kind's own settings must exist, be enabled, and not be removed.
/// A read that fails refuses too: running on one that may be switched off is
/// worse than not running.
pub async fn instance_refusal(
    conn: &DatabaseConnection,
    instance: &AgentInstanceId,
) -> Option<String> {
    if instance.is_default() {
        return None;
    }
    match agent_instance_service::get(conn, instance).await {
        Ok(Some(summary)) if summary.removed_at.is_some() => {
            Some(format!("the connection {instance} was removed"))
        }
        Ok(Some(summary)) if !summary.enabled => {
            Some(format!("the connection {instance} is disabled in settings"))
        }
        Ok(Some(_)) => None,
        Ok(None) => Some(format!("there is no connection {instance}")),
        Err(e) => Some(format!("the connection {instance} could not be read: {e}")),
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

/// The sources `delegate_to_agent` may name (`kind@slug`), appended to its
/// `agent_type` enum through `--agent-instances`: enabled and not removed, of
/// a kind that is offered itself — a built-in not in `disabled_wire_slugs`, or
/// a registered custom agent not in it; each kind's in its list's order. A
/// read that fails lists none: the list only narrows what the agent is told,
/// and the spawn-time refusal stays the hard gate.
pub async fn delegate_instance_targets(
    conn: &DatabaseConnection,
    disabled_wire_slugs: &[String],
) -> Vec<String> {
    let rows = match agent_instance_service::list_rows(conn, None, false).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::delegation::instances",
                "[delegation] reading the sources failed ({e}); none offered this launch"
            );
            return Vec::new();
        }
    };
    let disabled: HashSet<&str> = disabled_wire_slugs.iter().map(String::as_str).collect();
    let customs: HashSet<AgentType> = crate::acp::custom_registry::all().into_iter().collect();
    rows.into_iter()
        .filter(|row| row.enabled)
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
    use sea_orm::{ActiveModelTrait, Set};

    use super::*;
    use crate::acp::delegation::spawner::DelegationLink;
    use crate::db::service::agent_instance_service::{InstancePatch, NewInstance};
    use crate::db::service::{conversation_service, folder_service};
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid id")
    }

    async fn add(conn: &DatabaseConnection, kind: AgentType, slug: &str) {
        agent_instance_service::create(conn, NewInstance::login(kind, slug))
            .await
            .expect("added");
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
    async fn only_a_live_enabled_source_may_run() {
        let db = fresh_in_memory_db().await;
        add(&db.conn, AgentType::Codex, "work").await;
        add(&db.conn, AgentType::Codex, "off").await;
        add(&db.conn, AgentType::Codex, "gone").await;
        disable(&db.conn, "codex@off").await;
        agent_instance_service::tombstone(&db.conn, &id("codex@gone"))
            .await
            .expect("tombstoned");

        // The own settings are checked where the kind launches.
        assert_eq!(instance_refusal(&db.conn, &id("codex")).await, None);
        assert_eq!(instance_refusal(&db.conn, &id("codex@work")).await, None);
        let off = instance_refusal(&db.conn, &id("codex@off")).await.unwrap();
        assert!(off.contains("codex@off") && off.contains("disabled"), "{off}");
        let gone = instance_refusal(&db.conn, &id("codex@gone")).await.unwrap();
        assert!(gone.contains("removed"), "{gone}");
        let unknown = instance_refusal(&db.conn, &id("codex@nobody")).await.unwrap();
        assert!(unknown.contains("no connection codex@nobody"), "{unknown}");
    }

    /// A child goes by the rules of its kind, or where it is told to; it
    /// follows a parent that was put on its source by hand; and with nothing
    /// left it waits on the one that is back first.
    #[tokio::test]
    async fn a_child_starts_on_a_picked_source() {
        use crate::sources::testing;

        const KIND: AgentType = AgentType::ClaudeCode;
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = seed_folder(&db, "/work/child-source").await;
        let parent = seed_conversation(&db, folder, KIND).await;
        let start = |pick: AgentPick| {
            let (db, dir) = (&db, dir.path());
            async move { source_of_child(db, dir, &pick, parent, None).await }
        };
        let by_rules = || AgentPick::by_rules(KIND);

        let none = start(by_rules()).await.unwrap_err();
        assert!(none.contains("no connection yet"), "{none}");
        let first = testing::add(&db, KIND, "first").await;
        let second = testing::add(&db, KIND, "second").await;
        assert_eq!(start(by_rules()).await.unwrap().instance, first);
        let named = AgentPick::new(KIND, Some(second.clone()));
        assert_eq!(start(named.clone()).await.unwrap().instance, second);

        let mut row: conversation::ActiveModel = conversation::Entity::find_by_id(parent)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .into();
        row.agent_instance = Set(Some(second.to_string()));
        row.update(&db.conn).await.unwrap();
        assert_eq!(start(by_rules()).await.unwrap().instance, first);
        conversation_source_service::set_reason(&db.conn, parent, Some(&PickReason::ByHand))
            .await
            .unwrap();
        let picked = start(by_rules()).await.unwrap();
        assert_eq!(picked.instance, second);
        assert_eq!(picked.reason, PickReason::AsParent);

        testing::take_down(&db, dir.path(), &first).await;
        testing::take_down(&db, dir.path(), &second).await;
        assert_eq!(start(by_rules()).await.unwrap().instance, first);
        assert_eq!(start(named.clone()).await.unwrap().instance, second);
        testing::turn_off(&db, &second).await;
        let off = start(named).await.unwrap_err();
        assert!(off.contains("(second) is turned off"), "{off}");
    }

    /// What another folder than the parent's allows is what counts for a child
    /// that works there: a worktree goes by its repository, and a path that is
    /// no folder of the workspace by the parent's.
    #[tokio::test]
    async fn a_child_goes_by_the_folder_it_works_in() {
        use crate::sources::testing;

        const KIND: AgentType = AgentType::ClaudeCode;
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let first = testing::add(&db, KIND, "first").await;
        let second = testing::add(&db, KIND, "second").await;
        let home = seed_folder(&db, "/work/child-home").await;
        let parent = seed_conversation(&db, home, KIND).await;
        let repo = seed_folder(&db, "/work/child-repo").await;
        folder_service::set_source_limits(&db.conn, repo, KIND, std::slice::from_ref(&second))
            .await
            .unwrap();
        folder_service::ensure_worktree_folder_closed(&db.conn, "/work/child-tree", repo)
            .await
            .unwrap();

        let by_rules = AgentPick::by_rules(KIND);
        for (works_in, expected) in [
            (None, &first),
            (Some("/work/child-repo"), &second),
            (Some("/work/child-repo/"), &second),
            (Some("/work/child-home/../child-repo"), &second),
            (Some("/work/child-tree"), &second),
            (Some("/work/child-unknown"), &first),
        ] {
            let picked = source_of_child(&db, dir.path(), &by_rules, parent, works_in).await;
            assert_eq!(picked.unwrap().instance, *expected, "{works_in:?}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_folder_named_through_a_link_is_the_one_the_link_leads_to() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        for name in ["real/inner", "real/repo", "repo"] {
            std::fs::create_dir_all(at(name)).unwrap();
        }
        std::os::unix::fs::symlink(at("real/inner"), at("link")).unwrap();
        let beside = seed_folder(&db, &at("repo")).await;
        let real = seed_folder(&db, &at("real/repo")).await;
        for (path, expected) in [("link/../repo", real), ("real/../repo", beside)] {
            let found = folder_at(&db.conn, &at(path)).await.unwrap();
            assert_eq!(found.map(|folder| folder.id), Some(expected), "{path}");
        }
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
    async fn the_offered_sources_skip_disabled_removed_and_those_of_a_disabled_kind() {
        let db = fresh_in_memory_db().await;
        add(&db.conn, AgentType::Codex, "work").await;
        add(&db.conn, AgentType::Codex, "off").await;
        add(&db.conn, AgentType::Codex, "gone").await;
        add(&db.conn, AgentType::ClaudeCode, "team").await;
        disable(&db.conn, "codex@off").await;
        agent_instance_service::tombstone(&db.conn, &id("codex@gone"))
            .await
            .unwrap();

        assert_eq!(
            delegate_instance_targets(&db.conn, &[]).await,
            ["claude_code@team", "codex@work"].map(String::from)
        );
        // Claude Code switched off: its sources go with it.
        assert_eq!(
            delegate_instance_targets(&db.conn, &["claude_code".to_string()]).await,
            ["codex@work".to_string()]
        );
    }

    #[tokio::test]
    async fn an_unregistered_custom_agents_sources_are_not_offered() {
        let db = fresh_in_memory_db().await;
        let kind = AgentType::custom("b3-never-registered").unwrap();
        let alt = NewInstance::key(kind, "alt", Default::default());
        agent_instance_service::create(&db.conn, alt)
            .await
            .expect("added");
        assert!(delegate_instance_targets(&db.conn, &[]).await.is_empty());
    }
}
