//! Unified conversation + workspace rollback engine.
//!
//! Coordinates two orthogonal rollback planes:
//! 1. **Workspace rollback** (`crate::acp::checkpoint`): restores files from a
//!    shadow-Git checkpoint captured immediately before the target user prompt.
//! 2. **Conversation context rollback**:
//!    - Rolling back to before the 1st user message (`turn_index == 0`) works
//!      universally across every agent by disconnecting any live process and
//!      clearing `conversation.external_id` so the next prompt starts fresh.
//!    - `ClaudeCode` & `Codex`: invokes native ACP `_session/rewind` on the
//!      active connection (without requiring an immediate replacement prompt).
//!    - `OpenCode`: disconnects the agent process and truncates `session_part`
//!      + `session_message` (V2) or `part` + `message` (Legacy) in `opencode.db`.
//!    - `Grok`: disconnects the agent process, backs up, and truncates both
//!      `updates.jsonl` and `chat_history.jsonl` in the session directory.
//!    - `Antigravity`: disconnects the agent process, creates an online SQLite
//!      backup, and truncates `steps` in `<session_id>.db`.
//!    - `AcpNative` (`ZCode`, `Trae`, `CommandCode`, `MiniMaxCode`, `Custom`):
//!      disconnects and truncates Codeg's own JSONL transcript before the
//!      target prompt entry.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use prost::Message as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::acp::checkpoint::{
    preview_workspace_rollback, restore_workspace_snapshot, RollbackFileChange,
};
use crate::acp::error::AcpError;
use crate::acp::manager::ConnectionManager;
use crate::acp::rewind::RewindTarget;
use crate::db::service::{
    agent_setting_service, conversation_service, folder_service, workspace_checkpoint_service,
};
use crate::db::AppDatabase;
use crate::models::AgentType;
use crate::parsers::AgentEnv;
use crate::web::event_bridge::EventEmitter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollbackMode {
    Both,
    Conversation,
    Workspace,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackPreviewRequest {
    pub conversation_id: i32,
    pub folder_id: i32,
    pub turn_id: String,
    pub turn_index: usize,
    #[serde(default)]
    pub agent_message_id: Option<String>,
    #[serde(default)]
    pub client_message_id: Option<String>,
    #[serde(default)]
    pub prompt_text: String,
    #[serde(default)]
    pub connection_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackPreviewResponse {
    pub can_rollback_conversation: bool,
    pub conversation_reason: Option<String>,
    pub can_rollback_workspace: bool,
    pub workspace_reason: Option<String>,
    pub checkpoint_id: Option<i32>,
    pub checkpoint_created_at: Option<String>,
    pub files: Vec<RollbackFileChange>,
    pub total_files: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackExecuteRequest {
    pub conversation_id: i32,
    pub folder_id: i32,
    pub turn_id: String,
    pub turn_index: usize,
    #[serde(default)]
    pub agent_message_id: Option<String>,
    #[serde(default)]
    pub client_message_id: Option<String>,
    #[serde(default)]
    pub prompt_text: String,
    #[serde(default)]
    pub connection_id: Option<String>,
    pub mode: RollbackMode,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackExecuteResponse {
    pub conversation_rolled_back: bool,
    pub workspace_rolled_back: bool,
    pub restored_files: usize,
    pub deleted_files: usize,
    pub cleared_session: bool,
    pub needs_reconnect: bool,
    pub backup_tree_hash: Option<String>,
}

async fn check_conversation_rollback_support(
    agent_type: AgentType,
    external_id: Option<&str>,
    turn_index: usize,
    agent_message_id: Option<&str>,
    connection_id: Option<&str>,
    manager: &ConnectionManager,
) -> (bool, Option<String>) {
    if turn_index == 0 {
        return (true, None);
    }

    if external_id.is_none() {
        return (false, Some("no_session".to_string()));
    }

    match agent_type {
        AgentType::ClaudeCode | AgentType::Codex => {
            if agent_message_id
                .map(|s| s.trim().is_empty())
                .unwrap_or(true)
            {
                return (false, Some("missing_cursor".to_string()));
            }
            if let Some(cid) = connection_id {
                if manager.connection_supports_rewind(cid).await {
                    return (true, None);
                }
            }
            (false, Some("connection_required".to_string()))
        }
        AgentType::OpenCode | AgentType::Grok | AgentType::Antigravity => (true, None),
        other if other.uses_acp_transcript() => (true, None),
        _ => (false, Some("unsupported_agent".to_string())),
    }
}

pub async fn preview_rollback_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    req: RollbackPreviewRequest,
) -> Result<RollbackPreviewResponse, String> {
    let conv = conversation_service::get_by_id(&db.conn, req.conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    let agent_type = conv.agent_type;

    let (can_rollback_conversation, conversation_reason) = check_conversation_rollback_support(
        agent_type,
        conv.external_id.as_deref(),
        req.turn_index,
        req.agent_message_id.as_deref(),
        req.connection_id.as_deref(),
        manager,
    )
    .await;

    let checkpoint = workspace_checkpoint_service::find_for_turn(
        &db.conn,
        req.conversation_id,
        req.turn_index as i32,
        req.client_message_id.as_deref(),
        req.agent_message_id.as_deref(),
        &req.prompt_text,
    )
    .await
    .map_err(|e| e.to_string())?;

    let (can_rollback_workspace, workspace_reason, checkpoint_id, checkpoint_created_at, files, total_files, truncated) =
        match checkpoint {
            None => (
                false,
                Some("no_checkpoint".to_string()),
                None,
                None,
                Vec::new(),
                0,
                false,
            ),
            Some(cp) => {
                let ws_path = PathBuf::from(&cp.workspace_path);
                match preview_workspace_rollback(cp.folder_id, &ws_path, &cp.tree_hash).await {
                    Ok(diff) => (
                        true,
                        None,
                        Some(cp.id),
                        Some(cp.created_at.to_rfc3339()),
                        diff.files,
                        diff.total_files,
                        diff.truncated,
                    ),
                    Err(err) => (
                        false,
                        Some(err),
                        Some(cp.id),
                        Some(cp.created_at.to_rfc3339()),
                        Vec::new(),
                        0,
                        false,
                    ),
                }
            }
        };

    Ok(RollbackPreviewResponse {
        can_rollback_conversation,
        conversation_reason,
        can_rollback_workspace,
        workspace_reason,
        checkpoint_id,
        checkpoint_created_at,
        files,
        total_files,
        truncated,
    })
}

pub async fn execute_rollback_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    manager: &ConnectionManager,
    req: RollbackExecuteRequest,
) -> Result<RollbackExecuteResponse, String> {
    if manager
        .conversation_has_turn_in_flight(req.conversation_id)
        .await
    {
        return Err("Cannot rollback while a turn is in progress".to_string());
    }

    let conv = conversation_service::get_by_id(&db.conn, req.conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    let agent_type = conv.agent_type;

    let want_conv = matches!(req.mode, RollbackMode::Both | RollbackMode::Conversation);
    let want_ws = matches!(req.mode, RollbackMode::Both | RollbackMode::Workspace);

    // Resolve checkpoint up front if workspace rollback is requested so we fail
    // fast before mutating the conversation session.
    let checkpoint = if want_ws {
        let cp = workspace_checkpoint_service::find_for_turn(
            &db.conn,
            req.conversation_id,
            req.turn_index as i32,
            req.client_message_id.as_deref(),
            req.agent_message_id.as_deref(),
            &req.prompt_text,
        )
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "No workspace checkpoint found for this message".to_string())?;
        Some(cp)
    } else {
        None
    };

    let mut conversation_rolled_back = false;
    let mut cleared_session = false;
    let mut needs_reconnect = false;

    if want_conv {
        if req.turn_index == 0 {
            manager
                .disconnect_conversation_and_wait(req.conversation_id)
                .await;
            conversation_service::clear_session_for_rollback(&db.conn, req.conversation_id)
                .await
                .map_err(|e| e.to_string())?;
            conversation_rolled_back = true;
            cleared_session = true;
            needs_reconnect = true;
        } else {
            let external_id = conv
                .external_id
                .as_deref()
                .ok_or_else(|| "Conversation has no external session to rollback".to_string())?;

            match agent_type {
                AgentType::ClaudeCode | AgentType::Codex => {
                    let conn_id = req.connection_id.as_deref().ok_or_else(|| {
                        "An active connection is required to rollback Claude Code or Codex"
                            .to_string()
                    })?;
                    let agent_msg_id = req
                        .agent_message_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| "Missing agent message id for rewind".to_string())?;
                    let target = RewindTarget {
                        agent_message_id: agent_msg_id.to_string(),
                        text: req.prompt_text.clone(),
                    };
                    let outcome = manager
                        .rewind_standalone(db, conn_id, req.conversation_id, &target)
                        .await
                        .map_err(|e| match e {
                            AcpError::RewindRefused(reason) => {
                                format!("Agent refused rollback: {reason}")
                            }
                            other => other.to_string(),
                        })?;
                    if !outcome.rewound {
                        return Err(format!(
                            "Agent refused rollback: {}",
                            outcome.reason.unwrap_or_else(|| "unavailable".to_string())
                        ));
                    }
                    conversation_rolled_back = true;
                }
                AgentType::OpenCode => {
                    manager
                        .disconnect_conversation_and_wait(req.conversation_id)
                        .await;
                    let agent_env =
                        agent_setting_service::load_agent_env(&db.conn, AgentType::OpenCode).await;
                    let sid = external_id.to_string();
                    let turn_index = req.turn_index;
                    tokio::task::spawn_blocking(move || {
                        rollback_opencode_session(&agent_env, &sid, turn_index)
                    })
                    .await
                    .map_err(|e| format!("opencode rollback task failed: {e}"))??;
                    conversation_rolled_back = true;
                    needs_reconnect = true;
                }
                AgentType::Grok => {
                    manager
                        .disconnect_conversation_and_wait(req.conversation_id)
                        .await;
                    let agent_env =
                        agent_setting_service::load_agent_env(&db.conn, AgentType::Grok).await;
                    let sid = external_id.to_string();
                    let turn_index = req.turn_index;
                    let prompt_text = req.prompt_text.clone();
                    tokio::task::spawn_blocking(move || {
                        rollback_grok_session(&agent_env, &sid, turn_index, &prompt_text)
                    })
                    .await
                    .map_err(|e| format!("grok rollback task failed: {e}"))??;
                    conversation_rolled_back = true;
                    needs_reconnect = true;
                }
                AgentType::Antigravity => {
                    manager
                        .disconnect_conversation_and_wait(req.conversation_id)
                        .await;
                    let agent_env =
                        agent_setting_service::load_agent_env(&db.conn, AgentType::Antigravity)
                            .await;
                    let sid = external_id.to_string();
                    let turn_id = req.turn_id.clone();
                    let turn_index = req.turn_index;
                    tokio::task::spawn_blocking(move || {
                        rollback_antigravity_session(&agent_env, &sid, &turn_id, turn_index)
                    })
                    .await
                    .map_err(|e| format!("antigravity rollback task failed: {e}"))??;
                    conversation_rolled_back = true;
                    needs_reconnect = true;
                }
                other if other.uses_acp_transcript() => {
                    manager
                        .disconnect_conversation_and_wait(req.conversation_id)
                        .await;
                    let registry_id = crate::acp::registry::registry_id_for(other).to_string();
                    let sid = external_id.to_string();
                    let turn_index = req.turn_index;
                    tokio::task::spawn_blocking(move || {
                        rollback_acp_native_session(
                            &crate::paths::codeg_acp_transcripts_root(),
                            &registry_id,
                            &sid,
                            turn_index,
                        )
                    })
                    .await
                    .map_err(|e| format!("acp-native rollback task failed: {e}"))??;
                    conversation_rolled_back = true;
                    needs_reconnect = true;
                }
                other => {
                    return Err(format!(
                        "Conversation rollback is not supported for agent {:?}",
                        other
                    ));
                }
            }
        }
    }

    let mut workspace_rolled_back = false;
    let mut restored_files = 0usize;
    let mut deleted_files = 0usize;
    let mut backup_tree_hash = None;

    if let Some(cp) = checkpoint {
        let ws_path = match folder_service::get_folder_by_id(&db.conn, req.folder_id)
            .await
            .ok()
            .flatten()
        {
            Some(folder) => PathBuf::from(folder.path),
            None => PathBuf::from(&cp.workspace_path),
        };
        let restore = restore_workspace_snapshot(cp.folder_id, &ws_path, &cp.tree_hash).await?;
        workspace_rolled_back = true;
        restored_files = restore.restored_files;
        deleted_files = restore.deleted_files;
        backup_tree_hash = Some(restore.backup_tree_hash);
    }

    if conversation_rolled_back {
        // Drop invalidated checkpoints for the discarded turns so subsequent
        // turns re-record clean turn indices.
        if let Err(err) = workspace_checkpoint_service::delete_from_turn(
            &db.conn,
            req.conversation_id,
            req.turn_index as i32,
        )
        .await
        {
            tracing::warn!(
                conversation_id = req.conversation_id,
                error = %err,
                "[rollback] failed to prune discarded workspace checkpoints"
            );
        }
        crate::commands::conversations::emit_conversation_upsert(
            emitter,
            &db.conn,
            req.conversation_id,
        )
        .await;
    }

    Ok(RollbackExecuteResponse {
        conversation_rolled_back,
        workspace_rolled_back,
        restored_files,
        deleted_files,
        cleared_session,
        needs_reconnect,
        backup_tree_hash,
    })
}

// ---------------------------------------------------------------------------
// Per-agent on-disk session truncation helpers
// ---------------------------------------------------------------------------

fn atomic_write_file(target: &Path, content: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("path has no parent: {}", target.display()))?;
    let tmp_name = format!(
        ".{}.rollback-{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file"),
        uuid::Uuid::new_v4()
    );
    let tmp_path = parent.join(tmp_name);
    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("failed to create temp file {}: {e}", tmp_path.display()))?;
        f.write_all(content)
            .map_err(|e| format!("failed to write temp file {}: {e}", tmp_path.display()))?;
        f.sync_all()
            .map_err(|e| format!("failed to sync temp file {}: {e}", tmp_path.display()))?;
    }
    fs::rename(&tmp_path, target).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("failed to replace {}: {e}", target.display())
    })
}

fn backup_sqlite_db(src_path: &Path, backup_dir: &Path, label: &str) -> Result<PathBuf, String> {
    fs::create_dir_all(backup_dir)
        .map_err(|e| format!("failed to create backup dir {}: {e}", backup_dir.display()))?;
    let stamp = Utc::now().format("%Y%m%dT%H%M%S");
    let dst_path = backup_dir.join(format!("{label}-{stamp}.db"));

    let src = rusqlite::Connection::open(src_path)
        .map_err(|e| format!("failed to open sqlite {} for backup: {e}", src_path.display()))?;
    let mut dst = rusqlite::Connection::open(&dst_path)
        .map_err(|e| format!("failed to open backup sqlite {}: {e}", dst_path.display()))?;
    let backup = rusqlite::backup::Backup::new(&src, &mut dst)
        .map_err(|e| format!("failed to initialize sqlite backup: {e}"))?;
    backup
        .run_to_completion(100, Duration::from_millis(10), None)
        .map_err(|e| format!("sqlite backup failed: {e}"))?;
    Ok(dst_path)
}

fn sqlite_table_exists(conn: &rusqlite::Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        [table],
        |_| Ok(()),
    )
    .is_ok()
}

/// OpenCode rollback: truncates `session_part` + `session_message` (V2) or
/// `part` + `message` (Legacy) in `opencode.db` starting at the `turn_index`-th
/// user message.
fn rollback_opencode_session(
    env: &AgentEnv,
    session_id: &str,
    turn_index: usize,
) -> Result<(), String> {
    let db_path = crate::parsers::opencode::resolve_opencode_db_path_for_env(env)
        .ok_or_else(|| "OpenCode is configured with an in-memory database".to_string())?;
    rollback_opencode_db_file(&db_path, session_id, turn_index)
}

fn rollback_opencode_db_file(
    db_path: &Path,
    session_id: &str,
    turn_index: usize,
) -> Result<(), String> {
    if !db_path.is_file() {
        return Err(format!(
            "OpenCode database not found at {}",
            db_path.display()
        ));
    }
    let mut conn = rusqlite::Connection::open(db_path)
        .map_err(|e| format!("failed to open OpenCode DB: {e}"))?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("failed to set busy_timeout: {e}"))?;

    let tx = conn
        .transaction()
        .map_err(|e| format!("failed to start OpenCode transaction: {e}"))?;

    // Try OpenCode 2.x schema (`session_message` + `session_part`) first.
    if sqlite_table_exists(&tx, "session_message") {
        let user_seqs: Vec<i64> = {
            let mut stmt = tx
                .prepare(
                    "SELECT seq FROM session_message \
                     WHERE session_id = ?1 AND type = 'user' \
                     ORDER BY seq ASC",
                )
                .map_err(|e| format!("failed to query session_message: {e}"))?;
            let rows = stmt
                .query_map([session_id], |row| row.get::<_, i64>(0))
                .map_err(|e| format!("failed to map session_message: {e}"))?;
            rows.filter_map(Result::ok).collect()
        };

        if let Some(&target_seq) = user_seqs.get(turn_index) {
            if sqlite_table_exists(&tx, "session_part") {
                tx.execute(
                    "DELETE FROM session_part \
                     WHERE session_id = ?1 \
                       AND message_id IN ( \
                           SELECT id FROM session_message \
                           WHERE session_id = ?1 AND seq >= ?2 \
                       )",
                    rusqlite::params![session_id, target_seq],
                )
                .map_err(|e| format!("failed to delete session_part rows: {e}"))?;
            }
            tx.execute(
                "DELETE FROM session_message WHERE session_id = ?1 AND seq >= ?2",
                rusqlite::params![session_id, target_seq],
            )
            .map_err(|e| format!("failed to delete session_message rows: {e}"))?;

            if sqlite_table_exists(&tx, "session_v2") {
                let now_ms = Utc::now().timestamp_millis();
                let _ = tx.execute(
                    "UPDATE session_v2 SET time_updated = ?1 WHERE id = ?2",
                    rusqlite::params![now_ms, session_id],
                );
            }
            tx.commit()
                .map_err(|e| format!("failed to commit OpenCode V2 rollback: {e}"))?;
            return Ok(());
        }
    }

    // Fallback: OpenCode 1.x legacy schema (`message` + `part`).
    if sqlite_table_exists(&tx, "message") {
        let user_rows: Vec<(String, i64)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT id, time_created, data FROM message \
                     WHERE session_id = ?1 \
                     ORDER BY time_created ASC, id ASC",
                )
                .map_err(|e| format!("failed to query legacy message table: {e}"))?;
            let rows = stmt
                .query_map([session_id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| format!("failed to map legacy message table: {e}"))?;
            let mut out = Vec::new();
            for row in rows.flatten() {
                let is_user = serde_json::from_str::<Value>(&row.2)
                    .ok()
                    .and_then(|v| v.get("role").and_then(Value::as_str).map(String::from))
                    .as_deref()
                    == Some("user");
                if is_user {
                    out.push((row.0, row.1));
                }
            }
            out
        };

        if let Some((target_id, target_tc)) = user_rows.get(turn_index) {
            if sqlite_table_exists(&tx, "part") {
                tx.execute(
                    "DELETE FROM part \
                     WHERE message_id IN ( \
                         SELECT id FROM message \
                         WHERE session_id = ?1 \
                           AND (time_created > ?2 OR (time_created = ?2 AND id >= ?3)) \
                     )",
                    rusqlite::params![session_id, target_tc, target_id],
                )
                .map_err(|e| format!("failed to delete legacy part rows: {e}"))?;
            }
            tx.execute(
                "DELETE FROM message \
                 WHERE session_id = ?1 \
                   AND (time_created > ?2 OR (time_created = ?2 AND id >= ?3))",
                rusqlite::params![session_id, target_tc, target_id],
            )
            .map_err(|e| format!("failed to delete legacy message rows: {e}"))?;
            tx.commit()
                .map_err(|e| format!("failed to commit OpenCode legacy rollback: {e}"))?;
            return Ok(());
        }
    }

    Err(format!(
        "Could not locate user turn #{turn_index} in OpenCode session '{session_id}'"
    ))
}

/// Locate a Grok session directory (`<sessions>/<cwd-slug>/<session_id>`).
fn find_grok_session_dir(sessions_root: &Path, session_id: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(sessions_root).ok()?;
    for cwd_entry in entries.flatten() {
        let cwd_path = cwd_entry.path();
        if !cwd_path.is_dir() {
            continue;
        }
        let candidate = cwd_path.join(session_id);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn rollback_grok_session(
    env: &AgentEnv,
    session_id: &str,
    turn_index: usize,
    prompt_text: &str,
) -> Result<(), String> {
    let sessions_root = crate::parsers::grok::resolve_grok_home_dir_for_env(env).join("sessions");
    let session_dir = find_grok_session_dir(&sessions_root, session_id).ok_or_else(|| {
        format!(
            "Grok session directory '{session_id}' not found under {}",
            sessions_root.display()
        )
    })?;
    rollback_grok_session_dir(&session_dir, turn_index, prompt_text)
}

fn rollback_grok_session_dir(
    session_dir: &Path,
    turn_index: usize,
    prompt_text: &str,
) -> Result<(), String> {
    let updates_path = session_dir.join("updates.jsonl");
    if !updates_path.is_file() {
        return Err(format!(
            "Grok updates.jsonl not found in {}",
            session_dir.display()
        ));
    }

    // Backup existing files before mutating.
    let backup_dir = session_dir.join(".rollback-backup");
    let stamp = Utc::now().format("%Y%m%dT%H%M%S");
    let _ = fs::create_dir_all(&backup_dir);
    let _ = fs::copy(
        &updates_path,
        backup_dir.join(format!("updates-{stamp}.jsonl")),
    );
    let chat_history_path = session_dir.join("chat_history.jsonl");
    if chat_history_path.is_file() {
        let _ = fs::copy(
            &chat_history_path,
            backup_dir.join(format!("chat_history-{stamp}.jsonl")),
        );
    }

    // 1. Truncate updates.jsonl strictly before the target visible user prompt.
    let updates_lines = read_raw_lines(&updates_path)?;
    let cut_updates_idx = find_grok_updates_cut_index(&updates_lines, turn_index)
        .ok_or_else(|| format!("Could not locate user turn #{turn_index} in Grok updates.jsonl"))?;
    let mut kept_updates = String::new();
    for line in &updates_lines[..cut_updates_idx] {
        kept_updates.push_str(line);
        kept_updates.push('\n');
    }
    atomic_write_file(&updates_path, kept_updates.as_bytes())?;

    // 2. Truncate chat_history.jsonl (Grok's model-facing transcript) if present.
    if chat_history_path.is_file() {
        let history_lines = read_raw_lines(&chat_history_path)?;
        if let Some(cut_hist_idx) =
            find_grok_chat_history_cut_index(&history_lines, turn_index, prompt_text)
        {
            let mut kept_history = String::new();
            for line in &history_lines[..cut_hist_idx] {
                kept_history.push_str(line);
                kept_history.push('\n');
            }
            atomic_write_file(&chat_history_path, kept_history.as_bytes())?;
        }
    }

    // 3. Touch summary.json updated_at if present.
    let summary_path = session_dir.join("summary.json");
    if summary_path.is_file() {
        if let Ok(raw) = fs::read_to_string(&summary_path) {
            if let Ok(mut val) = serde_json::from_str::<Value>(&raw) {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "updated_at".to_string(),
                        Value::String(Utc::now().to_rfc3339()),
                    );
                }
                if let Ok(serialized) = serde_json::to_string_pretty(&val) {
                    let _ = atomic_write_file(&summary_path, serialized.as_bytes());
                }
            }
        }
    }

    Ok(())
}

fn read_raw_lines(path: &Path) -> Result<Vec<String>, String> {
    let file =
        fs::File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut lines = Vec::new();
    for line in BufReader::new(file).lines() {
        lines.push(line.map_err(|e| format!("failed to read {}: {e}", path.display()))?);
    }
    Ok(lines)
}

fn find_grok_updates_cut_index(lines: &[String], target_turn_index: usize) -> Option<usize> {
    let mut visible_turn_count: usize = 0;
    let mut last_prompt_index: Option<i64> = None;
    let mut in_unindexed_user_run = false;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let update = v.get("update").unwrap_or(&v);
        let kind = update
            .get("sessionUpdate")
            .or_else(|| update.get("session_update"))
            .and_then(Value::as_str);

        if kind != Some("user_message_chunk") {
            in_unindexed_user_run = false;
            continue;
        }

        let meta = v.get("_meta").or_else(|| update.get("_meta"));
        let hidden = meta
            .and_then(|m| m.get("hideFromScrollback"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if hidden {
            continue;
        }

        let prompt_idx = meta
            .and_then(|m| m.get("promptIndex"))
            .and_then(Value::as_i64);

        let starts_new_turn = match prompt_idx {
            Some(pi) => {
                in_unindexed_user_run = false;
                if last_prompt_index != Some(pi) {
                    last_prompt_index = Some(pi);
                    true
                } else {
                    false
                }
            }
            None => {
                if !in_unindexed_user_run {
                    in_unindexed_user_run = true;
                    true
                } else {
                    false
                }
            }
        };

        if starts_new_turn {
            if visible_turn_count == target_turn_index {
                return Some(idx);
            }
            visible_turn_count += 1;
        }
    }
    None
}

fn extract_json_message_text(v: &Value) -> String {
    if let Some(s) = v.get("content").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(arr) = v.get("content").and_then(Value::as_array) {
        let mut out = String::new();
        for item in arr {
            if let Some(t) = item.get("text").and_then(Value::as_str) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(t);
            }
        }
        return out;
    }
    if let Some(s) = v.get("text").and_then(Value::as_str) {
        return s.to_string();
    }
    String::new()
}

fn find_grok_chat_history_cut_index(
    lines: &[String],
    target_turn_index: usize,
    prompt_text: &str,
) -> Option<usize> {
    let mut user_entries: Vec<(usize, String)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let ty = v.get("type").and_then(Value::as_str);
        let role = v.get("role").and_then(Value::as_str);
        if ty == Some("tool_result") || role == Some("tool") {
            continue;
        }
        if ty == Some("user") || role == Some("user") {
            let text = extract_json_message_text(&v);
            user_entries.push((idx, text));
        }
    }

    if user_entries.is_empty() {
        return None;
    }

    // Prefer exact normalized-text match nearest to `target_turn_index` (handles
    // injected hidden reminder messages inside chat_history.jsonl gracefully).
    let wanted = workspace_checkpoint_service::normalize_preview(prompt_text);
    if !wanted.is_empty() {
        let mut best: Option<(usize, usize)> = None;
        for (ordinal, (line_idx, text)) in user_entries.iter().enumerate() {
            let norm = workspace_checkpoint_service::normalize_preview(text);
            if norm == wanted || norm.starts_with(&wanted) || wanted.starts_with(&norm) {
                let dist = ordinal.abs_diff(target_turn_index);
                if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                    best = Some((*line_idx, dist));
                }
            }
        }
        if let Some((line_idx, _)) = best {
            return Some(line_idx);
        }
    }

    user_entries
        .get(target_turn_index)
        .map(|(line_idx, _)| *line_idx)
}

/// Minimal protobuf projection of `gemini_coder.Step` for identifying user input
/// rows (`tag = 19`) and execution metadata (`tag = 5`) during Antigravity DB
/// rollback without duplicating the full parser schema.
#[derive(Clone, PartialEq, ::prost::Message)]
struct MinimalAgyStep {
    #[prost(bytes = "vec", optional, tag = "19")]
    user_input: Option<Vec<u8>>,
}

fn rollback_antigravity_session(
    env: &AgentEnv,
    session_id: &str,
    turn_id: &str,
    turn_index: usize,
) -> Result<(), String> {
    let primary_dir = crate::parsers::antigravity::resolve_antigravity_sessions_dir_for_env(env);
    let primary_db = primary_dir.join(format!("{session_id}.db"));
    let db_path = if primary_db.is_file() {
        primary_db
    } else {
        let legacy_dir =
            crate::parsers::antigravity::resolve_antigravity_legacy_sessions_dir_for_env(env);
        let legacy_db = legacy_dir.join(format!("{session_id}.db"));
        if legacy_db.is_file() {
            legacy_db
        } else {
            return Err(format!(
                "Antigravity session DB '{session_id}.db' not found under {}",
                primary_dir.display()
            ));
        }
    };
    rollback_antigravity_db_file(&db_path, turn_id, turn_index)
}

fn parse_agy_turn_idx(turn_id: &str) -> Option<i64> {
    let rest = turn_id.strip_prefix("agy-")?;
    let idx_str = rest.strip_suffix("-user")?;
    idx_str.parse::<i64>().ok()
}

fn rollback_antigravity_db_file(
    db_path: &Path,
    turn_id: &str,
    turn_index: usize,
) -> Result<(), String> {
    if !db_path.is_file() {
        return Err(format!(
            "Antigravity DB not found at {}",
            db_path.display()
        ));
    }

    // Create an online SQLite backup before mutating the session DB.
    if let Some(parent) = db_path.parent() {
        let stem = db_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("session");
        let _ = backup_sqlite_db(db_path, &parent.join(".rollback-backup"), stem);
    }

    let mut conn = rusqlite::Connection::open(db_path)
        .map_err(|e| format!("failed to open Antigravity DB: {e}"))?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|e| format!("failed to set busy_timeout: {e}"))?;

    let tx = conn
        .transaction()
        .map_err(|e| format!("failed to start Antigravity transaction: {e}"))?;

    if !sqlite_table_exists(&tx, "steps") {
        return Err("Antigravity DB has no steps table".to_string());
    }

    // Fast path: use `agy-<idx>-user` directly when the row exists and is a user_input step.
    let mut target_idx: Option<i64> = None;
    if let Some(parsed_idx) = parse_agy_turn_idx(turn_id) {
        if let Ok(payload) = tx.query_row(
            "SELECT step_payload FROM steps WHERE idx = ?1",
            [parsed_idx],
            |row| row.get::<_, Vec<u8>>(0),
        ) {
            if let Ok(step) = MinimalAgyStep::decode(payload.as_slice()) {
                if step.user_input.is_some() {
                    target_idx = Some(parsed_idx);
                }
            }
        }
    }

    // Fallback: scan `steps` in order and locate the `turn_index`-th user_input step.
    if target_idx.is_none() {
        let mut stmt = tx
            .prepare("SELECT idx, step_payload FROM steps ORDER BY idx ASC")
            .map_err(|e| format!("failed to query steps: {e}"))?;
        let mut rows = stmt
            .query([])
            .map_err(|e| format!("failed to iterate steps: {e}"))?;
        let mut seen = 0usize;
        while let Ok(Some(row)) = rows.next() {
            let Ok(idx) = row.get::<_, i64>(0) else {
                continue;
            };
            let Ok(payload) = row.get::<_, Vec<u8>>(1) else {
                continue;
            };
            if let Ok(step) = MinimalAgyStep::decode(payload.as_slice()) {
                if step.user_input.is_some() {
                    if seen == turn_index {
                        target_idx = Some(idx);
                        break;
                    }
                    seen += 1;
                }
            }
        }
    }

    let cut_idx = target_idx.ok_or_else(|| {
        format!("Could not locate user turn #{turn_index} (id={turn_id}) in Antigravity DB")
    })?;

    tx.execute("DELETE FROM steps WHERE idx >= ?1", [cut_idx])
        .map_err(|e| format!("failed to truncate Antigravity steps: {e}"))?;

    tx.commit()
        .map_err(|e| format!("failed to commit Antigravity rollback: {e}"))?;

    Ok(())
}

/// Truncate Codeg's own ACP-native JSONL transcript before the `turn_index`-th
/// `"k":"prompt"` entry.
fn rollback_acp_native_session(
    transcripts_root: &Path,
    agent_dir: &str,
    session_id: &str,
    turn_index: usize,
) -> Result<(), String> {
    let path = crate::acp_transcript::transcript_path_in(transcripts_root, agent_dir, session_id)
        .ok_or_else(|| format!("Invalid ACP transcript path for session '{session_id}'"))?;
    if !path.is_file() {
        return Err(format!("ACP transcript not found at {}", path.display()));
    }

    if let Some(parent) = path.parent() {
        let backup_dir = parent.join(".rollback-backup");
        let _ = fs::create_dir_all(&backup_dir);
        let stamp = Utc::now().format("%Y%m%dT%H%M%S");
        let _ = fs::copy(&path, backup_dir.join(format!("{session_id}-{stamp}.jsonl")));
    }

    let lines = read_raw_lines(&path)?;
    let mut prompt_count = 0usize;
    let mut cut_line = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if v.get("k").and_then(Value::as_str) == Some("prompt") {
            if prompt_count == turn_index {
                cut_line = Some(idx);
                break;
            }
            prompt_count += 1;
        }
    }

    let cut_idx = cut_line.ok_or_else(|| {
        format!("Could not locate prompt #{turn_index} in ACP transcript '{session_id}'")
    })?;

    let mut kept = String::new();
    for line in &lines[..cut_idx] {
        kept.push_str(line);
        kept.push('\n');
    }
    atomic_write_file(&path, kept.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_v2_rollback_truncates_messages_and_parts() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("opencode.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, directory TEXT, time_updated INTEGER);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
             CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, data TEXT);
             INSERT INTO session_v2 VALUES ('s1', '/repo', 100);
             INSERT INTO session_message VALUES ('m0', 's1', 'user', 0, 10, '{\"text\":\"first\"}');
             INSERT INTO session_message VALUES ('m1', 's1', 'assistant', 1, 20, '{}');
             INSERT INTO session_part VALUES ('m1', 's1', 0, 'text', '{}');
             INSERT INTO session_message VALUES ('m2', 's1', 'user', 2, 30, '{\"text\":\"second\"}');
             INSERT INTO session_message VALUES ('m3', 's1', 'assistant', 3, 40, '{}');
             INSERT INTO session_part VALUES ('m3', 's1', 0, 'text', '{}');",
        )
        .unwrap();
        drop(conn);

        rollback_opencode_db_file(&db_path, "s1", 1).unwrap();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let remaining_msgs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM session_message WHERE session_id = 's1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let remaining_parts: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM session_part WHERE session_id = 's1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining_msgs, 2);
        assert_eq!(remaining_parts, 1);
    }

    #[test]
    fn grok_rollback_truncates_updates_and_chat_history() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(
            dir.join("updates.jsonl"),
            concat!(
                "{\"update\":{\"sessionUpdate\":\"user_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"first\"}},\"_meta\":{\"promptIndex\":0}}\n",
                "{\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"reply1\"}}}\n",
                "{\"update\":{\"sessionUpdate\":\"user_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"second\"}},\"_meta\":{\"promptIndex\":1}}\n",
                "{\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"reply2\"}}}\n",
            ),
        )
        .unwrap();
        fs::write(
            dir.join("chat_history.jsonl"),
            concat!(
                "{\"type\":\"user\",\"content\":\"first\"}\n",
                "{\"type\":\"assistant\",\"content\":\"reply1\"}\n",
                "{\"type\":\"user\",\"content\":\"second\"}\n",
                "{\"type\":\"assistant\",\"content\":\"reply2\"}\n",
            ),
        )
        .unwrap();

        rollback_grok_session_dir(dir, 1, "second").unwrap();

        let updates = fs::read_to_string(dir.join("updates.jsonl")).unwrap();
        assert_eq!(updates.lines().count(), 2);
        assert!(!updates.contains("second"));

        let hist = fs::read_to_string(dir.join("chat_history.jsonl")).unwrap();
        assert_eq!(hist.lines().count(), 2);
        assert!(!hist.contains("second"));
    }

    #[test]
    fn antigravity_rollback_truncates_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("sess-1.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
            [],
        )
        .unwrap();

        let user_step = MinimalAgyStep {
            user_input: Some(vec![1, 2, 3]),
        };
        let other_step = MinimalAgyStep { user_input: None };
        let user_bytes = user_step.encode_to_vec();
        let other_bytes = other_step.encode_to_vec();

        conn.execute("INSERT INTO steps VALUES (0, ?1)", [&user_bytes])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (1, ?1)", [&other_bytes])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (2, ?1)", [&user_bytes])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (3, ?1)", [&other_bytes])
            .unwrap();
        drop(conn);

        rollback_antigravity_db_file(&db_path, "agy-2-user", 1).unwrap();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM steps", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }
}
