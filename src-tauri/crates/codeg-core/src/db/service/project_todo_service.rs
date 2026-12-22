//! The project checklist: a paper-thin list of things to do in one project,
//! stored per project root folder (the same key project knowledge uses, so a
//! worktree shares its repo's list). It is not the work-task board — an item
//! checked off here is simply gone from the list; work that earns a run gets
//! a `work_task` and the todo carries it to the board dialog.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
};
use serde_json::{json, Value};

use crate::db::entities::project_todo;
use crate::db::service::folder_service;

pub use codeg_protocol::acp::delegation::transport::TodoRequest as Request;

/// Resolve a folder (any of a repo's worktrees) to its project root, the way
/// project knowledge does.
async fn project_id(db: &DatabaseConnection, folder_id: i32) -> Result<i32, String> {
    let folder = folder_service::get_folder_by_id(db, folder_id)
        .await
        .map_err(|error| error.to_string())?
        .ok_or("Project folder no longer exists")?;
    if folder.kind != crate::db::entities::folder::FolderKind::Regular {
        return Err("This conversation has no project folder".into());
    }
    let project_id = folder.parent_id.unwrap_or(folder.id);
    if project_id != folder.id {
        folder_service::get_folder_by_id(db, project_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or("Project folder no longer exists")?;
    }
    Ok(project_id)
}

fn info(row: &project_todo::Model, blocked: bool) -> Value {
    json!({
        "id": row.id,
        "text": row.text,
        "done": row.done,
        "sortOrder": row.sort_order,
        "planId": row.plan_id,
        "blockedBy": row.blockers(),
        "blocked": blocked,
    })
}

/// The whole list in board order, each item answered with whether its
/// blockers still hold it (`blocked`), ready to dispatch or done.
#[codeg_macros::boxed_async]
pub async fn run(
    db: &DatabaseConnection,
    folder_id: i32,
    request: Request,
) -> Result<Value, String> {
    let project_id = project_id(db, folder_id).await?;
    let transaction = db.begin().await.map_err(|error| error.to_string())?;
    let result = execute(&transaction, project_id, request).await?;
    transaction
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    Ok(result)
}

async fn execute(
    db: &DatabaseTransaction,
    project_id: i32,
    request: Request,
) -> Result<Value, String> {
    let all = project_todo::Entity::find()
        .filter(project_todo::Column::ProjectId.eq(project_id))
        .order_by_asc(project_todo::Column::SortOrder)
        .order_by_asc(project_todo::Column::Id)
        .all(db)
        .await
        .map_err(|error| error.to_string())?;
    // A dangling blocker id reads as done: removing an item must never
    // strand what waited for it.
    let pending_ids: HashSet<_> = all
        .iter()
        .filter(|row| !row.done)
        .map(|row| row.id)
        .collect();
    let is_blocked =
        |row: &project_todo::Model| row.blockers().iter().any(|id| pending_ids.contains(id));
    match request {
        Request::List { id } => {
            let rows: Vec<_> = match id {
                Some(id) => all.iter().filter(|row| row.id == id).collect(),
                None => all.iter().collect(),
            };
            let entries: Vec<_> = rows.iter().map(|row| info(row, is_blocked(row))).collect();
            Ok(json!({ "entries": entries }))
        }
        Request::Add { text, plan_id } => {
            let text = text.trim();
            if text.is_empty() || text.chars().count() > 500 {
                return Err("Text must be one to 500 characters".into());
            }
            let next_order = all
                .last()
                .map_or(0, |row| row.sort_order)
                .checked_add(1)
                .ok_or("Project todo order is full")?;
            let now = Utc::now();
            let row = project_todo::ActiveModel {
                id: NotSet,
                project_id: Set(project_id),
                text: Set(text.to_string()),
                done: Set(false),
                sort_order: Set(next_order),
                plan_id: Set(plan_id.map(|id| id.to_string())),
                blocked_by: Set("[]".to_string()),
                created_at: Set(now),
                updated_at: Set(now),
            }
            .insert(db)
            .await
            .map_err(|error| error.to_string())?;
            Ok(info(&row, false))
        }
        Request::Update {
            id,
            text,
            done,
            blocked_by,
        } => {
            let row = all.iter().find(|row| row.id == id).ok_or("No such item")?;
            let mut active: project_todo::ActiveModel = row.clone().into();
            if let Some(text) = text {
                let text = text.trim();
                if text.is_empty() || text.chars().count() > 500 {
                    return Err("Text must be one to 500 characters".into());
                }
                active.text = Set(text.to_string());
            }
            if let Some(done) = done {
                active.done = Set(done);
            }
            if let Some(blocked_by) = blocked_by {
                if creates_cycle(&all, id, &blocked_by) {
                    return Err("Project todo dependencies cannot form a cycle".into());
                }
                active.blocked_by =
                    Set(serde_json::to_string(&blocked_by).map_err(|error| error.to_string())?);
            }
            active.updated_at = Set(Utc::now());
            let row = active.update(db).await.map_err(|error| error.to_string())?;
            Ok(info(&row, is_blocked(&row)))
        }
        Request::Delete { id } => {
            if !all.iter().any(|row| row.id == id) {
                return Err("No such item".into());
            }
            // Removing a blocker must not strand what waited for it, and the
            // read above already treats a dangling id as done — so no rewrite
            // of the dependents is needed here.
            project_todo::Entity::delete_by_id(id)
                .exec(db)
                .await
                .map_err(|error| error.to_string())?;
            Ok(json!({ "deleted": true }))
        }
        Request::Reorder { ids } => {
            let current: HashMap<_, _> = all.iter().map(|row| (row.id, row.sort_order)).collect();
            let mut seen = HashSet::new();
            for id in &ids {
                if !current.contains_key(id) {
                    return Err("No such item".into());
                }
                if !seen.insert(*id) {
                    return Err("Duplicate item in project todo order".into());
                }
            }
            if !ids.is_empty() {
                let remaining = all.iter().map(|row| row.id).filter(|id| !seen.contains(id));
                for (order, id) in (1..).zip(ids.into_iter().chain(remaining)) {
                    if current[&id] != order {
                        project_todo::Entity::update_many()
                            .col_expr(
                                project_todo::Column::SortOrder,
                                sea_orm::sea_query::Expr::value(order),
                            )
                            .filter(project_todo::Column::Id.eq(id))
                            .filter(project_todo::Column::ProjectId.eq(project_id))
                            .exec(db)
                            .await
                            .map_err(|error| error.to_string())?;
                    }
                }
            }
            Ok(json!({ "reordered": true }))
        }
    }
}

fn creates_cycle(rows: &[project_todo::Model], id: i32, blockers: &[i32]) -> bool {
    let rows: HashMap<_, _> = rows.iter().map(|row| (row.id, row)).collect();
    let mut seen = HashSet::new();
    let mut pending = blockers.to_vec();
    while let Some(blocker) = pending.pop() {
        if blocker == id {
            return true;
        }
        if seen.insert(blocker) {
            if let Some(row) = rows.get(&blocker) {
                pending.extend(row.blockers());
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::entities::folder;
    use crate::db::test_helpers::fresh_in_memory_db;
    use sea_orm::{ActiveValue::NotSet, ConnectionTrait};

    async fn seed_project(db: &DatabaseConnection) -> i32 {
        let now = Utc::now();
        folder::ActiveModel {
            id: NotSet,
            name: Set("/repo".to_string()),
            path: Set("/repo".to_string()),
            git_branch: Set(None),
            default_agent_type: Set(None),
            last_opened_at: Set(now),
            created_at: Set(now),
            updated_at: Set(now),
            deleted_at: Set(None),
            is_open: Set(true),
            sort_order: Set(1),
            color: Set("inherit".to_string()),
            parent_id: Set(None),
            kind: Set(folder::FolderKind::Regular),
            alias: Set(None),
            group_id: Set(None),
        }
        .insert(db)
        .await
        .expect("folder")
        .id
    }

    async fn add(db: &DatabaseConnection, folder_id: i32, text: &str) -> i32 {
        let value = run(
            db,
            folder_id,
            Request::Add {
                text: text.into(),
                plan_id: None,
            },
        )
        .await
        .unwrap();
        value["id"].as_i64().unwrap() as i32
    }

    #[tokio::test]
    async fn items_list_in_append_order_with_ready_then_blocked() {
        let store = fresh_in_memory_db().await;
        let db = &store.conn;
        let folder_id = seed_project(db).await;
        let blocker = add(db, folder_id, "land the migration").await;
        let _second = add(db, folder_id, "then the page").await;
        run(
            db,
            folder_id,
            Request::Update {
                id: _second,
                text: None,
                done: None,
                blocked_by: Some(vec![blocker]),
            },
        )
        .await
        .unwrap();

        let listed = run(db, folder_id, Request::List { id: None })
            .await
            .unwrap();
        let entries = listed["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["blocked"], false);
        assert_eq!(entries[1]["blocked"], true);

        run(
            db,
            folder_id,
            Request::Update {
                id: blocker,
                text: None,
                done: Some(true),
                blocked_by: None,
            },
        )
        .await
        .unwrap();
        let listed = run(db, folder_id, Request::List { id: None })
            .await
            .unwrap();
        assert_eq!(
            listed["entries"].as_array().unwrap()[1]["blocked"],
            false,
            "a finished blocker frees what it held"
        );
    }

    #[tokio::test]
    async fn rejects_self_and_transitive_dependencies() {
        let store = fresh_in_memory_db().await;
        let db = &store.conn;
        let folder_id = seed_project(db).await;
        let first = add(db, folder_id, "first").await;
        let second = add(db, folder_id, "second").await;
        let third = add(db, folder_id, "third").await;
        let update = |id, blocker| {
            run(
                db,
                folder_id,
                Request::Update {
                    id,
                    text: None,
                    done: None,
                    blocked_by: Some(vec![blocker]),
                },
            )
        };
        update(second, first).await.unwrap();
        update(third, second).await.unwrap();
        assert!(update(first, third).await.is_err());
        assert!(update(first, first).await.is_err());
        let first = run(db, folder_id, Request::List { id: Some(first) })
            .await
            .unwrap();
        assert_eq!(first["entries"][0]["blockedBy"], json!([]));
    }

    #[tokio::test]
    async fn reorder_rolls_back_and_keeps_unlisted_items_in_order() {
        let store = fresh_in_memory_db().await;
        let db = &store.conn;
        let folder_id = seed_project(db).await;
        let first = add(db, folder_id, "first").await;
        let second = add(db, folder_id, "second").await;
        let third = add(db, folder_id, "third").await;
        let reorder = |ids| run(db, folder_id, Request::Reorder { ids });
        assert!(reorder(vec![third, third]).await.is_err());
        assert!(reorder(vec![third, i32::MAX]).await.is_err());

        db.execute_unprepared(&format!(
            "CREATE TRIGGER fail_reorder BEFORE UPDATE OF sort_order ON project_todo \
             WHEN OLD.id = {first} BEGIN SELECT RAISE(ABORT, 'test'); END"
        ))
        .await
        .unwrap();
        assert!(reorder(vec![third]).await.is_err());
        let list = || run(db, folder_id, Request::List { id: None });
        let unchanged = list().await.unwrap();
        assert_eq!(unchanged["entries"][2]["sortOrder"], 3);

        db.execute_unprepared("DROP TRIGGER fail_reorder")
            .await
            .unwrap();
        reorder(vec![third]).await.unwrap();
        let listed = list().await.unwrap();
        let ids: Vec<_> = listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].clone())
            .collect();
        assert_eq!(json!(ids), json!([third, first, second]));
    }

    #[tokio::test]
    async fn deleting_a_blocker_frees_what_waited_on_it() {
        let store = fresh_in_memory_db().await;
        let db = &store.conn;
        let folder_id = seed_project(db).await;
        let blocker = add(db, folder_id, "shared library").await;
        let waiting = add(db, folder_id, "docs").await;
        run(
            db,
            folder_id,
            Request::Update {
                id: waiting,
                text: None,
                done: None,
                blocked_by: Some(vec![blocker]),
            },
        )
        .await
        .unwrap();
        run(db, folder_id, Request::Delete { id: blocker })
            .await
            .unwrap();
        let listed = run(db, folder_id, Request::List { id: None })
            .await
            .unwrap();
        assert_eq!(
            listed["entries"].as_array().unwrap()[0]["blocked"],
            false,
            "a deleted blocker reads as done"
        );
    }
}
