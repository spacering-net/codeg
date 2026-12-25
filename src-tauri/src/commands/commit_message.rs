//! Commands of the commit message generator (`crate::commit_message`): one to
//! write a message, one to stop that, and the settings, global or a project
//! folder's own. The web handlers in `web::handlers::commit_message` call the
//! same core functions.

use std::path::Path;

use crate::acp::manager::ConnectionManager;
use crate::app_error::AppCommandError;
use crate::commit_message::{self, CommitMessageSettings, GenerateRequest, GeneratedCommitMessage};
use crate::db::AppDatabase;

pub async fn git_generate_commit_message_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    request: GenerateRequest,
) -> Result<GeneratedCommitMessage, AppCommandError> {
    commit_message::generate(db, manager, data_dir, request).await
}

pub fn git_generate_commit_message_cancel_core(request_id: &str) {
    commit_message::cancel(request_id);
}

/// A project folder's own settings, `None` while it follows the global ones;
/// without a folder, the global settings (never `None`).
pub async fn get_commit_message_settings_core(
    db: &AppDatabase,
    folder_id: Option<i32>,
) -> Option<CommitMessageSettings> {
    let own = commit_message::load_settings(&db.conn, folder_id).await;
    match folder_id {
        Some(_) => own,
        None => Some(own.unwrap_or_default()),
    }
}

/// Save a project folder's own settings, or without a folder the global ones.
pub async fn set_commit_message_settings_core(
    db: &AppDatabase,
    folder_id: Option<i32>,
    mut settings: CommitMessageSettings,
) -> Result<CommitMessageSettings, AppCommandError> {
    if let Some(agent) = settings.agent.as_mut() {
        let saved = commit_message::load_settings(&db.conn, folder_id).await;
        agent.settle_instance(saved.and_then(|saved| saved.agent).as_ref());
    }
    commit_message::save_settings(&db.conn, folder_id, &settings).await?;
    Ok(settings)
}

/// Drop a project folder's own settings, so it follows the global ones again.
pub async fn delete_commit_message_settings_core(
    db: &AppDatabase,
    folder_id: i32,
) -> Result<(), AppCommandError> {
    commit_message::delete_settings(&db.conn, folder_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn git_generate_commit_message(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    db: tauri::State<'_, AppDatabase>,
    manager: tauri::State<'_, ConnectionManager>,
    request_id: String,
    path: String,
    folder_id: Option<i32>,
    files: Vec<String>,
    draft: Option<String>,
    fallback_agent: Option<String>,
) -> Result<GeneratedCommitMessage, AppCommandError> {
    use tauri::Manager;
    // The same data directory a session launch resolves (see `acp_connect`).
    let data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    // A window that closes mid-generation never sends its cancel (the page is
    // gone before any cleanup of its runs), and a run has no deadline: it
    // stops with the window. The flag keeps a window closed later from
    // cancelling, and so tombstoning, a request that is long over.
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let finished = finished.clone();
        let request_id = request_id.clone();
        window.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Destroyed)
                && !finished.load(std::sync::atomic::Ordering::SeqCst)
            {
                git_generate_commit_message_cancel_core(&request_id);
            }
        });
    }
    let request = GenerateRequest {
        request_id,
        path,
        folder_id,
        files,
        draft,
        fallback_agent: fallback_agent
            .as_deref()
            .and_then(|agent| agent.parse().ok()),
    };
    let result = git_generate_commit_message_core(&db, &manager, &data_dir, request).await;
    finished.store(true, std::sync::atomic::Ordering::SeqCst);
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn git_generate_commit_message_cancel(request_id: String) -> Result<(), AppCommandError> {
    git_generate_commit_message_cancel_core(&request_id);
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn get_commit_message_settings(
    db: tauri::State<'_, AppDatabase>,
    folder_id: Option<i32>,
) -> Result<Option<CommitMessageSettings>, AppCommandError> {
    Ok(get_commit_message_settings_core(&db, folder_id).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn set_commit_message_settings(
    db: tauri::State<'_, AppDatabase>,
    folder_id: Option<i32>,
    settings: CommitMessageSettings,
) -> Result<CommitMessageSettings, AppCommandError> {
    set_commit_message_settings_core(&db, folder_id, settings).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn delete_commit_message_settings(
    db: tauri::State<'_, AppDatabase>,
    folder_id: i32,
) -> Result<(), AppCommandError> {
    delete_commit_message_settings_core(&db, folder_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    /// An editor that knows nothing of accounts keeps the one picked; the
    /// bare kind resets it; one that does not exist is stored as named (it is
    /// refused when it runs).
    #[tokio::test]
    async fn a_save_keeps_the_agents_account_until_it_is_reset() {
        let db = fresh_in_memory_db().await;
        let save = |account: Option<&str>| {
            let mut agent = serde_json::json!({
                "agent_type": "codex",
                "label_snapshot": { "agent": "Codex CLI" },
            });
            if let Some(account) = account {
                agent["agent_instance"] = account.into();
            }
            let settings: CommitMessageSettings =
                serde_json::from_value(serde_json::json!({ "agent": agent })).unwrap();
            set_commit_message_settings_core(&db, None, settings)
        };
        for (named, expected) in [
            (Some("codex@gone"), "codex@gone"),
            (None, "codex@gone"),
            (Some("codex"), "codex"),
            (None, "codex"),
        ] {
            let answered = save(named).await.unwrap();
            let stored = commit_message::load_settings(&db.conn, None).await.unwrap();
            for settings in [answered, stored] {
                assert_eq!(settings.agent.unwrap().instance().to_string(), expected);
            }
        }
    }
}
