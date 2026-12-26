//! Workspace trust: Cursor's trust marker.

use super::*;

/// Trust `path` for Cursor, which (from 2026.12.14-b001b4d) refuses to open a
/// session in a folder it does not trust — see
/// [`crate::acp::cursor_workspace_trust`].
///
/// Writes the marker Cursor's own interactive trust prompt writes, in the
/// projects directory of the Cursor codeg launches (its `CURSOR_DATA_DIR`, if
/// the agent's settings set one). Runs only from the user's "Trust folder" on
/// the `cursor_workspace_trust_required` notification: codeg never trusts a
/// folder on its own. `path` is the folder Cursor named in its refusal (an
/// absolute path to an existing folder), used exactly as given — not trimmed
/// (a directory name may start or end with a space), and not resolved again
/// (see `trust_workspace_at`). Returns the path now trusted.
#[codeg_macros::boxed_async]
pub async fn acp_cursor_trust_workspace_core(
    db: &AppDatabase,
    path: String,
) -> Result<String, AcpError> {
    let env = agent_setting_service::load_agent_env(&db.conn, AgentType::Cursor).await;
    tokio::task::spawn_blocking(move || {
        let workspace = Path::new(&path);
        let projects = crate::acp::cursor_workspace_trust::projects_dir_for_env(&env, workspace)
            .ok_or_else(|| {
                AcpError::protocol("cannot trust the folder: no home directory for Cursor")
            })?;
        crate::acp::cursor_workspace_trust::trust_workspace_at(&projects, workspace)
    })
    .await
    .map_err(|e| AcpError::protocol(format!("trust write task failed: {e}")))?
}

/// Trust a folder for Cursor (writes Cursor's own trust marker). Only ever
/// called from the user's "Trust folder" on Cursor's trust refusal.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_cursor_trust_workspace(
    db: tauri::State<'_, AppDatabase>,
    path: String,
) -> Result<String, AcpError> {
    acp_cursor_trust_workspace_core(&db, path).await
}
