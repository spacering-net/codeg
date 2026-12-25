//! Commands of the pull request text generator (`crate::work_task::pr_text`):
//! one to write a title and description for a task's delivery, one to stop
//! that, and the settings, global or a project folder's own. The web handlers
//! in `web::handlers::pr_text` call the same core functions.

use std::path::Path;

use crate::acp::manager::ConnectionManager;
use crate::app_error::AppCommandError;
use crate::db::AppDatabase;
use crate::work_task::pr_text::{self, GenerateRequest, GeneratedPrText, PrTextSettings};

pub async fn work_task_generate_pr_text_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    request: GenerateRequest,
) -> Result<GeneratedPrText, AppCommandError> {
    pr_text::generate(db, manager, data_dir, request).await
}

pub fn work_task_generate_pr_text_cancel_core(request_id: &str) {
    pr_text::cancel(request_id);
}

/// A project folder's own settings, `None` while it follows the global ones;
/// without a folder, the global settings (never `None`).
pub async fn get_pr_text_settings_core(
    db: &AppDatabase,
    folder_id: Option<i32>,
) -> Option<PrTextSettings> {
    let own = pr_text::load_settings(&db.conn, folder_id).await;
    match folder_id {
        Some(_) => own,
        None => Some(own.unwrap_or_default()),
    }
}

/// Save a project folder's own settings, or without a folder the global ones.
pub async fn set_pr_text_settings_core(
    db: &AppDatabase,
    folder_id: Option<i32>,
    mut settings: PrTextSettings,
) -> Result<PrTextSettings, AppCommandError> {
    if let Some(agent) = settings.agent.as_mut() {
        let saved = pr_text::load_settings(&db.conn, folder_id).await;
        agent.settle_instance(saved.and_then(|saved| saved.agent).as_ref());
    }
    pr_text::save_settings(&db.conn, folder_id, &settings).await?;
    Ok(settings)
}

/// Drop a project folder's own settings, so it follows the global ones again.
pub async fn delete_pr_text_settings_core(
    db: &AppDatabase,
    folder_id: i32,
) -> Result<(), AppCommandError> {
    pr_text::delete_settings(&db.conn, folder_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn work_task_generate_pr_text(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    db: tauri::State<'_, AppDatabase>,
    manager: tauri::State<'_, ConnectionManager>,
    request_id: String,
    task_id: i32,
    expect_run_seq: Option<i32>,
    closes: Option<Vec<i64>>,
    include_uncommitted: Option<bool>,
    draft: Option<bool>,
    title_hint: Option<String>,
    body_hint: Option<String>,
) -> Result<GeneratedPrText, AppCommandError> {
    use tauri::Manager;
    // The same data directory a session launch resolves (see `acp_connect`).
    let data_dir = app
        .path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."));
    // A window that closes mid-generation never sends its cancel, and a run
    // has no deadline: it stops with the window (see
    // `git_generate_commit_message`).
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let finished = finished.clone();
        let request_id = request_id.clone();
        window.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Destroyed)
                && !finished.load(std::sync::atomic::Ordering::SeqCst)
            {
                work_task_generate_pr_text_cancel_core(&request_id);
            }
        });
    }
    let request = GenerateRequest {
        request_id,
        task_id,
        expect_run_seq,
        closes,
        include_uncommitted: include_uncommitted.unwrap_or(false),
        draft: draft.unwrap_or(false),
        title_hint,
        body_hint,
    };
    let result = work_task_generate_pr_text_core(&db, &manager, &data_dir, request).await;
    finished.store(true, std::sync::atomic::Ordering::SeqCst);
    result
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn work_task_generate_pr_text_cancel(request_id: String) -> Result<(), AppCommandError> {
    work_task_generate_pr_text_cancel_core(&request_id);
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn get_pr_text_settings(
    db: tauri::State<'_, AppDatabase>,
    folder_id: Option<i32>,
) -> Result<Option<PrTextSettings>, AppCommandError> {
    Ok(get_pr_text_settings_core(&db, folder_id).await)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn set_pr_text_settings(
    db: tauri::State<'_, AppDatabase>,
    folder_id: Option<i32>,
    settings: PrTextSettings,
) -> Result<PrTextSettings, AppCommandError> {
    set_pr_text_settings_core(&db, folder_id, settings).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn delete_pr_text_settings(
    db: tauri::State<'_, AppDatabase>,
    folder_id: i32,
) -> Result<(), AppCommandError> {
    delete_pr_text_settings_core(&db, folder_id).await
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
            let settings: PrTextSettings =
                serde_json::from_value(serde_json::json!({ "agent": agent })).unwrap();
            set_pr_text_settings_core(&db, None, settings)
        };
        for (named, expected) in [
            (Some("codex@gone"), "codex@gone"),
            (None, "codex@gone"),
            (Some("codex"), "codex"),
            (None, "codex"),
        ] {
            let answered = save(named).await.unwrap();
            let stored = pr_text::load_settings(&db.conn, None).await.unwrap();
            for settings in [answered, stored] {
                assert_eq!(settings.agent.unwrap().instance().to_string(), expected);
            }
        }
    }
}
