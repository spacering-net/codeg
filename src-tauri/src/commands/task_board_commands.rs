//! The board-task (`commands::work_task`) Tauri commands that take root-package
//! state.
//!
//! Split out of `commands::work_task` for the crate layering: `work_task_update`
//! takes the `ChatChannelManager` from Tauri state, and the chat channels stay in
//! the root package; `work_task_update_core` sees them only as an
//! `acp::chat_bridge::ChatChannelBridge`. The command name is unchanged.

use crate::commands::work_task::work_task_update_core;
use crate::db::error::DbError;
use crate::db::service::work_task_service;
use crate::db::AppDatabase;
use crate::models::{WorkTaskDraft, WorkTaskInfo};
use crate::web::event_bridge::EventEmitter;

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
#[allow(clippy::too_many_arguments)]
pub async fn work_task_update(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    chat_channel_manager: tauri::State<'_, crate::chat_channel::manager::ChatChannelManager>,
    id: i32,
    draft: WorkTaskDraft,
    selection_untouched: Option<bool>,
    selection_reset: Option<bool>,
    selector_only: Option<bool>,
) -> Result<WorkTaskInfo, DbError> {
    work_task_update_core(
        &EventEmitter::from_app(&app),
        &db,
        &*chat_channel_manager,
        id,
        draft,
        work_task_service::WorkTaskUpdateFlags {
            selection_untouched: selection_untouched.unwrap_or(false),
            selection_reset: selection_reset.unwrap_or(false),
            selector_only: selector_only.unwrap_or(false),
        },
    )
    .await
}
