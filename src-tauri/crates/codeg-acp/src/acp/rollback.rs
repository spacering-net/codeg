//! Unified conversation + workspace rollback engine.
//!
//! Currently enabled exclusively for **Claude Code** and **Antigravity (Agy)**
//! while other agent adapters remain gated off until individually verified.
//!
//! Coordinates two orthogonal rollback planes:
//! 1. **Workspace rollback** (`crate::acp::checkpoint`): restores files from a
//!    shadow-Git checkpoint captured immediately before the target user prompt
//!    (excluding Harness external resources such as Skills, plugins, and MCP
//!    configs).
//! 2. **Conversation context rollback**:
//!    - Rolling back to before the 1st user message (`turn_index == 0`)
//!      disconnects any live process and clears `conversation.external_id` so
//!      the next prompt starts a clean session.
//!    - `ClaudeCode`: resolves `agent_message_id` (falling back to the
//!      persisted transcript if the live turn omitted it) and invokes native
//!      ACP `_session/rewind` on the active connection.
//!    - `Antigravity`: disconnects the agent process, creates an online SQLite
//!      backup, truncates `steps` in `<session_id>.db` using the exact visible
//!      `user_input` boundary, and flushes the WAL before reconnect.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use prost::Message as _;
use serde::{Deserialize, Serialize};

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
use crate::models::message::{ContentBlock, MessageTurn, TurnRole};
use crate::models::AgentType;
use crate::parsers::antigravity::{user_input_text, Step};
use crate::parsers::AgentEnv;
use crate::web::event_bridge::EventEmitter;

/// Agents currently enabled for per-message conversation & workspace rollback.
pub fn supports_rollback_agent(agent_type: AgentType) -> bool {
    matches!(agent_type, AgentType::ClaudeCode | AgentType::Antigravity)
}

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

fn extract_turn_text(turn: &MessageTurn) -> String {
    let mut out = String::new();
    for block in &turn.blocks {
        if let ContentBlock::Text { text } = block {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(text);
        }
    }
    out
}

fn resolve_claude_agent_message_id_from_turns(
    turns: &[MessageTurn],
    turn_index: usize,
    prompt_text: &str,
) -> Option<String> {
    let user_turns: Vec<&MessageTurn> = turns
        .iter()
        .filter(|t| matches!(t.role, TurnRole::User))
        .collect();

    if let Some(id) = user_turns
        .get(turn_index)
        .and_then(|t| t.agent_message_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(id.to_string());
    }

    let wanted = workspace_checkpoint_service::normalize_preview(prompt_text);
    if !wanted.is_empty() {
        let mut best: Option<(&str, usize)> = None;
        for (idx, turn) in user_turns.iter().enumerate() {
            let Some(id) = turn
                .agent_message_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let norm = workspace_checkpoint_service::normalize_preview(&extract_turn_text(turn));
            if !norm.is_empty()
                && (norm == wanted || norm.starts_with(&wanted) || wanted.starts_with(&norm))
            {
                let dist = idx.abs_diff(turn_index);
                if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                    best = Some((id, dist));
                }
            }
        }
        if let Some((id, _)) = best {
            return Some(id.to_string());
        }
    }

    None
}

async fn resolve_claude_agent_message_id(
    db: &AppDatabase,
    conversation_id: i32,
    provided: Option<&str>,
    turn_index: usize,
    prompt_text: &str,
) -> Option<String> {
    if let Some(id) = provided.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(id.to_string());
    }

    let (detail, _) = crate::commands::conversation_ops::get_folder_conversation_with_text(
        &db.conn,
        conversation_id,
        crate::parsers::codex::CodexText::Display,
    )
    .await
    .ok()?;

    resolve_claude_agent_message_id_from_turns(&detail.turns, turn_index, prompt_text)
}

async fn check_conversation_rollback_support(
    agent_type: AgentType,
    external_id: Option<&str>,
    turn_index: usize,
    agent_message_id: Option<&str>,
    connection_id: Option<&str>,
    manager: &ConnectionManager,
) -> (bool, Option<String>) {
    if !supports_rollback_agent(agent_type) {
        return (false, Some("unsupported_agent".to_string()));
    }

    if turn_index == 0 {
        return (true, None);
    }

    if external_id.is_none() {
        return (false, Some("no_session".to_string()));
    }

    match agent_type {
        AgentType::ClaudeCode => {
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
        AgentType::Antigravity => (true, None),
        _ => (false, Some("unsupported_agent".to_string())),
    }
}

#[codeg_macros::boxed_async]
pub async fn preview_rollback_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    req: RollbackPreviewRequest,
) -> Result<RollbackPreviewResponse, String> {
    let conv = conversation_service::get_by_id(&db.conn, req.conversation_id)
        .await
        .map_err(|e| e.to_string())?;
    let agent_type = conv.agent_type;

    if !supports_rollback_agent(agent_type) {
        return Ok(RollbackPreviewResponse {
            can_rollback_conversation: false,
            conversation_reason: Some("unsupported_agent".to_string()),
            can_rollback_workspace: false,
            workspace_reason: Some("unsupported_agent".to_string()),
            checkpoint_id: None,
            checkpoint_created_at: None,
            files: Vec::new(),
            total_files: 0,
            truncated: false,
        });
    }

    let resolved_agent_message_id = if matches!(agent_type, AgentType::ClaudeCode)
        && req.turn_index > 0
    {
        resolve_claude_agent_message_id(
            db,
            req.conversation_id,
            req.agent_message_id.as_deref(),
            req.turn_index,
            &req.prompt_text,
        )
        .await
    } else {
        req.agent_message_id.clone()
    };

    let (can_rollback_conversation, conversation_reason) = check_conversation_rollback_support(
        agent_type,
        conv.external_id.as_deref(),
        req.turn_index,
        resolved_agent_message_id.as_deref(),
        req.connection_id.as_deref(),
        manager,
    )
    .await;

    let checkpoint = workspace_checkpoint_service::find_for_turn(
        &db.conn,
        req.conversation_id,
        req.turn_index as i32,
        req.client_message_id.as_deref(),
        resolved_agent_message_id.as_deref(),
        &req.prompt_text,
    )
    .await
    .map_err(|e| e.to_string())?;

    let (
        can_rollback_workspace,
        workspace_reason,
        checkpoint_id,
        checkpoint_created_at,
        files,
        total_files,
        truncated,
    ) = match checkpoint {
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

#[codeg_macros::boxed_async]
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

    if !supports_rollback_agent(agent_type) {
        return Err(format!(
            "Rollback is currently only enabled for Claude Code and Antigravity (got {:?})",
            agent_type
        ));
    }

    let resolved_agent_message_id = if matches!(agent_type, AgentType::ClaudeCode)
        && req.turn_index > 0
    {
        resolve_claude_agent_message_id(
            db,
            req.conversation_id,
            req.agent_message_id.as_deref(),
            req.turn_index,
            &req.prompt_text,
        )
        .await
    } else {
        req.agent_message_id.clone()
    };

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
            resolved_agent_message_id.as_deref(),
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
                AgentType::ClaudeCode => {
                    let conn_id = req.connection_id.as_deref().ok_or_else(|| {
                        "An active connection is required to rollback Claude Code".to_string()
                    })?;
                    let agent_msg_id = resolved_agent_message_id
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
                    let prompt_text = req.prompt_text.clone();
                    tokio::task::spawn_blocking(move || {
                        rollback_antigravity_session(
                            &agent_env,
                            &sid,
                            &turn_id,
                            turn_index,
                            &prompt_text,
                        )
                    })
                    .await
                    .map_err(|e| format!("antigravity rollback task failed: {e}"))??;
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
                target: "codeg_lib::acp::rollback",
                conversation_id = req.conversation_id,
                error = %err,
                "[rollback] failed to prune discarded workspace checkpoints"
            );
        }
        crate::commands::conversation_ops::emit_conversation_upsert(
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
// Antigravity on-disk SQLite session truncation helpers
// ---------------------------------------------------------------------------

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

/// Mirror `codeg_history::parsers::antigravity`'s visibility filter: a `steps`
/// row only produces a visible user turn when its `user_input` carries either
/// non-empty user text or non-empty `image/*` media.
fn antigravity_visible_user_input_text(step: &Step) -> Option<String> {
    let user_input = step.user_input.as_ref()?;
    let text = user_input_text(user_input);
    let has_image = user_input
        .media
        .iter()
        .any(|m| m.mime_type.starts_with("image/") && !m.data.is_empty());
    if text.is_none() && !has_image {
        return None;
    }
    Some(text.unwrap_or_default())
}

fn rollback_antigravity_session(
    env: &AgentEnv,
    session_id: &str,
    turn_id: &str,
    turn_index: usize,
    prompt_text: &str,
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
    rollback_antigravity_db_file(&db_path, turn_id, turn_index, prompt_text)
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
    prompt_text: &str,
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

    // Fast path: use `agy-<idx>-user` directly when the row exists and decodes
    // as a visible user_input step.
    let mut target_idx: Option<i64> = None;
    if let Some(parsed_idx) = parse_agy_turn_idx(turn_id) {
        if let Ok(payload) = tx.query_row(
            "SELECT step_payload FROM steps WHERE idx = ?1",
            [parsed_idx],
            |row| row.get::<_, Vec<u8>>(0),
        ) {
            if let Ok(step) = Step::decode(payload.as_slice()) {
                if antigravity_visible_user_input_text(&step).is_some() {
                    target_idx = Some(parsed_idx);
                }
            }
        }
    }

    // Fallback (e.g. live turn id before transcript reload): scan `steps` in
    // order using the exact same visible-user filter as the Antigravity parser.
    if target_idx.is_none() {
        let mut visible_user_steps: Vec<(i64, String)> = Vec::new();
        {
            let mut stmt = tx
                .prepare("SELECT idx, step_payload FROM steps ORDER BY idx ASC")
                .map_err(|e| format!("failed to query steps: {e}"))?;
            let mut rows = stmt
                .query([])
                .map_err(|e| format!("failed to iterate steps: {e}"))?;
            while let Ok(Some(row)) = rows.next() {
                let Ok(idx) = row.get::<_, i64>(0) else {
                    continue;
                };
                let Ok(payload) = row.get::<_, Vec<u8>>(1) else {
                    continue;
                };
                if let Ok(step) = Step::decode(payload.as_slice()) {
                    if let Some(text) = antigravity_visible_user_input_text(&step) {
                        visible_user_steps.push((idx, text));
                    }
                }
            }
        }

        let wanted = workspace_checkpoint_service::normalize_preview(prompt_text);
        if !wanted.is_empty() {
            let mut best: Option<(i64, usize)> = None;
            for (ordinal, (idx, text)) in visible_user_steps.iter().enumerate() {
                let norm = workspace_checkpoint_service::normalize_preview(text);
                if !norm.is_empty()
                    && (norm == wanted || norm.starts_with(&wanted) || wanted.starts_with(&norm))
                {
                    let dist = ordinal.abs_diff(turn_index);
                    if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                        best = Some((*idx, dist));
                    }
                }
            }
            if let Some((idx, _)) = best {
                target_idx = Some(idx);
            }
        }

        if target_idx.is_none() {
            target_idx = visible_user_steps.get(turn_index).map(|(idx, _)| *idx);
        }
    }

    let cut_idx = target_idx.ok_or_else(|| {
        format!("Could not locate user turn #{turn_index} (id={turn_id}) in Antigravity DB")
    })?;

    tx.execute("DELETE FROM steps WHERE idx >= ?1", [cut_idx])
        .map_err(|e| format!("failed to truncate Antigravity steps: {e}"))?;

    tx.commit()
        .map_err(|e| format!("failed to commit Antigravity rollback: {e}"))?;

    // Flush WAL (best-effort) so a fresh `agy acp` process observes the exact
    // truncated trajectory immediately upon reconnect.
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsers::antigravity::UserInput;

    fn make_user_turn(id: &str, text: &str, agent_message_id: Option<&str>) -> MessageTurn {
        MessageTurn {
            id: id.to_string(),
            role: TurnRole::User,
            blocks: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            timestamp: Utc::now(),
            usage: None,
            duration_ms: None,
            model: None,
            completed_at: None,
            agent_message_id: agent_message_id.map(str::to_string),
            send_id: None,
            extension_appended: Vec::new(),
        }
    }

    fn make_agy_user_step(query: &str) -> Vec<u8> {
        let step = Step {
            user_input: Some(UserInput {
                query: query.to_string(),
                user_response: String::new(),
                items: Vec::new(),
                media: Vec::new(),
            }),
            ..Default::default()
        };
        step.encode_to_vec()
    }

    #[test]
    fn supports_rollback_agent_only_enables_claude_code_and_antigravity() {
        assert!(supports_rollback_agent(AgentType::ClaudeCode));
        assert!(supports_rollback_agent(AgentType::Antigravity));
        assert!(!supports_rollback_agent(AgentType::Codex));
        assert!(!supports_rollback_agent(AgentType::OpenCode));
        assert!(!supports_rollback_agent(AgentType::Grok));
        assert!(!supports_rollback_agent(AgentType::Gemini));
        assert!(!supports_rollback_agent(AgentType::ZCode));
        assert!(!supports_rollback_agent(AgentType::Cline));
    }

    #[test]
    fn resolve_claude_agent_message_id_matches_index_and_prompt_fallback() {
        let turns = vec![
            make_user_turn("t0", "hello world", Some("uuid-0")),
            make_user_turn("t1", "build feature x", Some("uuid-1")),
            make_user_turn("t2", "fix tests", Some("uuid-2")),
        ];

        assert_eq!(
            resolve_claude_agent_message_id_from_turns(&turns, 1, "ignored").as_deref(),
            Some("uuid-1")
        );
        // Out-of-range index still recovers via normalized prompt text.
        assert_eq!(
            resolve_claude_agent_message_id_from_turns(&turns, 99, "  fix   tests ").as_deref(),
            Some("uuid-2")
        );
    }

    #[test]
    fn antigravity_rollback_truncates_steps_by_turn_id() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("sess-1.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
            [],
        )
        .unwrap();

        let u0 = make_agy_user_step("first prompt");
        let other = Step::default().encode_to_vec();
        let u1 = make_agy_user_step("second prompt");

        conn.execute("INSERT INTO steps VALUES (0, ?1)", [&u0])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (1, ?1)", [&other])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (2, ?1)", [&u1])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (3, ?1)", [&other])
            .unwrap();
        drop(conn);

        rollback_antigravity_db_file(&db_path, "agy-2-user", 1, "second prompt").unwrap();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM steps", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn antigravity_rollback_fallback_skips_empty_user_input_steps() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("sess-2.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
            [],
        )
        .unwrap();

        let u0 = make_agy_user_step("first visible");
        let hidden_empty_user = make_agy_user_step("   ");
        let other = Step::default().encode_to_vec();
        let u1 = make_agy_user_step("second visible");

        conn.execute("INSERT INTO steps VALUES (0, ?1)", [&u0])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (1, ?1)", [&hidden_empty_user])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (2, ?1)", [&other])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (3, ?1)", [&u1])
            .unwrap();
        conn.execute("INSERT INTO steps VALUES (4, ?1)", [&other])
            .unwrap();
        drop(conn);

        // Simulate a live turn id (`user-conn-1`) that misses the `agy-<idx>-user` fast path.
        rollback_antigravity_db_file(&db_path, "user-conn-1", 1, "").unwrap();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let remaining: Vec<i64> = {
            let mut stmt = conn
                .prepare("SELECT idx FROM steps ORDER BY idx ASC")
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(remaining, vec![0, 1, 2]);
    }
}
