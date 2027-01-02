//! What the interface asks of the agents that agents start (`acp::collab`): the
//! tree a conversation is in, and stopping one of them. Both runtimes.

use std::path::Path;

use sea_orm::DatabaseConnection;

use crate::acp::collab::view::{AtWork, CollabTree};
use crate::acp::collab::{self, Collab};
use crate::app_error::AppCommandError;
use crate::commands::folders::emit_folder_deleted;
use crate::db::service::{collab_service, conversation_service, folder_service};
use crate::web::event_bridge::EventEmitter;

/// The tree `conversation_id` is in; `None` when it is in none.
pub async fn get_collab_tree_core(
    collab: &Collab,
    conversation_id: i32,
) -> Result<Option<CollabTree>, AppCommandError> {
    // Somebody looks at it: one whose runtime died goes on here.
    collab.opened(conversation_id).await;
    Ok(collab.tree(conversation_id).await?)
}

/// The conversations that have work left with their agents, and those that
/// wait for an answer.
pub async fn get_collab_at_work_core(collab: &Collab) -> Result<AtWork, AppCommandError> {
    Ok(collab.at_work().await?)
}

/// The worktree an agent works in, before its conversation is deleted.
pub struct OwnWorktree {
    folder_id: i32,
    dir: String,
    base: String,
    branch: String,
}

pub async fn own_worktree(conn: &DatabaseConnection, conversation_id: i32) -> Option<OwnWorktree> {
    let row = collab_service::session(conn, conversation_id).await.ok()??;
    let base = row.worktree_base.filter(|base| !base.is_empty())?;
    let there = conversation_service::get_by_id(conn, conversation_id)
        .await
        .ok()?;
    let folder = folder_service::get_folder_by_id(conn, there.folder_id)
        .await
        .ok()??;
    Some(OwnWorktree {
        folder_id: folder.id,
        dir: folder.path,
        base,
        branch: row.worktree_branch?,
    })
}

/// The conversation of the agent that worked in `worktree` is deleted: the
/// worktree goes too, if nothing was changed in it. Where it stayed.
pub async fn clear_worktree(
    emitter: &EventEmitter,
    conn: &DatabaseConnection,
    worktree: OwnWorktree,
) -> Option<String> {
    if !Path::new(&worktree.dir).exists() {
        return None;
    }
    let (dir, base) = (Path::new(&worktree.dir), &worktree.base);
    if !collab::remove_if_untouched(dir, base, &worktree.branch).await {
        return Some(worktree.dir);
    }
    match folder_service::retire_folder_if_unused(conn, worktree.folder_id).await {
        Ok(true) => emit_folder_deleted(emitter, worktree.folder_id),
        Ok(false) => {}
        Err(error) => tracing::warn!(
            folder_id = worktree.folder_id, %error,
            "[collab] the folder of an agent's worktree was not retired"
        ),
    }
    None
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn get_collab_tree(
    collab: tauri::State<'_, Collab>,
    conversation_id: i32,
) -> Result<Option<CollabTree>, AppCommandError> {
    get_collab_tree_core(collab.inner(), conversation_id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn get_collab_at_work(
    collab: tauri::State<'_, Collab>,
) -> Result<AtWork, AppCommandError> {
    get_collab_at_work_core(collab.inner()).await
}

/// The user stops the agent of `conversation_id`, open or not.
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn stop_collab_agent(
    collab: tauri::State<'_, Collab>,
    conversation_id: i32,
) -> Result<(), AppCommandError> {
    collab.user_stops(conversation_id).await;
    Ok(())
}
