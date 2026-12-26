//! Transcript reader for Google Antigravity — both the CLI's own `agy acp`
//! sessions (the current backend) and the standalone `agy_acp_server` archives
//! codeg used before.
//!
//! LAYOUT. Everything hangs off the *Gemini home* — `$GEMINI_HOME` when set and
//! non-empty, else `~/.gemini`. Unlike Gemini CLI's `GEMINI_CLI_HOME` (which
//! names the PARENT and gets `.gemini` joined onto it), `GEMINI_HOME` names the
//! `.gemini` directory itself, so setting it relocates the whole tree:
//!
//! ```text
//! <home>/antigravity-cli/                 the CLI's subtree (agy acp writes here)
//! ├── conversation_summaries.db           title / workspace_uris / step_count
//! ├── settings.json                       the CLI's own settings
//! └── conversations/
//!     └── <session id>.db                 SQLite trajectory (no .meta sidecar)
//!
//! <home>/antigravity-acp/                 LEGACY standalone server (read-only)
//! ├── settings.json, acp_token.json, …
//! └── conversations/
//!     ├── <session id>.db
//!     └── <session id>.meta               sidecar JSON (cwd, mode_id, …)
//! ```
//!
//! FORMAT. The `.db` is a plain SQLite file with a single `steps(idx,
//! step_payload)` table; each payload is a serialized `gemini_coder.Step`
//! protobuf. The CLI and the old server use the same schema. A brand-new
//! session's DB is pre-created EMPTY (0 bytes) before the harness writes the
//! schema, so "no such table: steps" is a normal state, not a corruption — it
//! reads as an empty conversation.
//!
//! The CLI keeps no per-session `.meta`; its workspace comes from
//! `conversation_summaries.workspace_uris` (the same column its own
//! `session/list` reads). The legacy `.meta` sidecar still supplies `cwd` (and
//! `mode_id` / `allowed_tool_calls`) for old sessions. The title is the one the
//! CLI generates and keeps in `conversation_summaries.title` — the same string
//! it publishes live as `session_info_update.title` — and the first user
//! prompt only until it has one (`read_summary_title`).
//!
//! WHY A HAND-WRITTEN PROTO SUBSET. The real `Step` has ~130 fields, almost all
//! of them one arm of a `oneof step` over Google-internal `exa.cortex_pb`
//! messages. Only a handful carry anything a transcript reader needs, and
//! protobuf lets a decoder declare just those and skip the rest by wire type —
//! so [`Step`] below mirrors a strict subset of the real schema at the real
//! field numbers rather than vendoring a megabyte of generated code. Fields are
//! declared proto3-style (no explicit presence): a proto2 `optional` scalar and
//! a proto3 singular one are byte-identical on the wire, and nothing here needs
//! to tell "absent" from "default".
//!
//! Dispatch is on WHICH oneof arm is populated, never on the `type` enum: the
//! arm is self-describing, while the enum has 118 values whose numbering is
//! upstream's to change.

mod failure;

pub use failure::{ModelCallRetry, TransientFailure};

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use base64::Engine as _;
use chrono::{DateTime, TimeZone, Utc};
use codeg_protocol::agent::{AgentEvent, Failure, FailureClass, StopReason};
use prost::Message as _;
use rusqlite::{Connection, OpenFlags};

use super::acp_native::{agent_turn_opener, message_from_turn, KnownTurns};
use crate::history_events::{self, NativeIds};
use crate::models::{
    AgentExecutionStats, AgentTimelineEntry, AgentToolCall, AgentType, ContentBlock,
    ConversationDetail, ConversationSummary, MessageTurn, TurnRole, TurnUsage, UnifiedMessage,
};
use crate::parsers::expand_home_prefix;
use crate::parsers::{
    backfill_turn_durations, compute_session_stats, folder_name_from_path,
    infer_context_window_max_tokens, merge_context_window_stats, relocate_orphaned_tool_results,
    structurize_read_tool_output, title_from_user_text, truncate_str, AgentEnv, AgentParser,
    ParseError,
};

/// Bound a single tool output / input preview so one enormous step cannot blow
/// up a conversation payload. Mirrors the Cursor and Grok parsers' caps.
pub const TOOL_OUTPUT_CAP: usize = 16_000;
pub const TOOL_INPUT_CAP: usize = 8_000;
/// Bound assistant/user text too — a `view_file` step can inline a whole file.
pub const TEXT_CAP: usize = 200_000;

pub const SESSIONS_DIR_NAME: &str = "conversations";
pub const BRAIN_DIR_NAME: &str = "brain";
pub const ACP_SUBDIR: &str = "antigravity-acp";
pub const CLI_SUBDIR: &str = "antigravity-cli";
pub const SUMMARY_DB_NAME: &str = "conversation_summaries.db";
pub const METADATA_FILE_SUFFIX: &str = "meta";

// ---------------------------------------------------------------------------
// Path resolution (mirrors the server's own `acp_server/paths.py`)
// ---------------------------------------------------------------------------

/// Resolve the Gemini home the way `paths.gemini_home()` does: `$GEMINI_HOME`
/// when set and non-empty, else `~/.gemini`, with a leading `~` expanded in
/// either case (upstream runs `os.path.expanduser` on the env value too, so
/// `GEMINI_HOME=~/gemini` does not create a literal `~` directory).
///
/// Empty counts as unset — Python treats `""` as falsy at that branch — so a
/// blank override never resolves the home to the process's cwd.
pub fn resolve_gemini_home() -> PathBuf {
    resolve_gemini_home_for_env(&AgentEnv::inherited())
}

/// [`resolve_gemini_home`] for the server launched with `env`.
pub fn resolve_gemini_home_for_env(env: &AgentEnv) -> PathBuf {
    resolve_gemini_home_from(env.var_os("GEMINI_HOME"), dirs::home_dir())
}

/// The same resolution for an EXPLICIT `GEMINI_HOME`, so a caller holding a
/// launch environment does not have to rebuild the rules by hand.
///
/// It exists because rebuilding them by hand once went wrong: a bare
/// `PathBuf::from` drops the `~` expansion above and points a
/// `GEMINI_HOME=~/...` launch at a literal `~` directory beside codeg's
/// working directory. `--gemini-dir` and the migration target both go through
/// here (`acp::connection::antigravity_gemini_dir_arg`).
/// `home_dir` is the home the value's `~` is expanded against, and that the
/// `~/.gemini` default hangs off. A caller holding a launch environment must
/// pass the CHILD's home (`acp::file_system_runtime::child_home_dir`), not
/// codeg's: `merge_agent_env` copies `HOME` into the child like any other
/// variable, so `HOME=/srv/agy GEMINI_HOME=~/profile` means `/srv/agy/profile`
/// to the server and nothing else.
pub fn resolve_gemini_home_from_value(
    value: Option<std::ffi::OsString>,
    home_dir: Option<PathBuf>,
) -> PathBuf {
    resolve_gemini_home_from(value, home_dir)
}

pub fn resolve_gemini_home_from(
    gemini_home_env: Option<std::ffi::OsString>,
    home_dir: Option<PathBuf>,
) -> PathBuf {
    let configured = gemini_home_env
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty());
    match configured {
        Some(value) => expand_home_prefix(&value, home_dir.as_ref()),
        None => home_dir.unwrap_or_default().join(".gemini"),
    }
}

/// `<home>/antigravity-cli/conversations` — the Antigravity CLI's session
/// trajectories, which `agy acp` writes too.
pub fn resolve_antigravity_sessions_dir() -> PathBuf {
    resolve_antigravity_sessions_dir_for_env(&AgentEnv::inherited())
}

/// [`resolve_antigravity_sessions_dir`] for the CLI launched with `env`.
pub fn resolve_antigravity_sessions_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_gemini_home_for_env(env)
        .join(CLI_SUBDIR)
        .join(SESSIONS_DIR_NAME)
}

/// `<home>/antigravity-acp/conversations` — the sessions the standalone
/// `agy_acp_server` wrote, read (and backed up) until each is migrated into the
/// CLI's tree on open.
pub fn resolve_antigravity_legacy_sessions_dir() -> PathBuf {
    resolve_antigravity_legacy_sessions_dir_for_env(&AgentEnv::inherited())
}

/// [`resolve_antigravity_legacy_sessions_dir`] for the CLI launched with `env`.
pub fn resolve_antigravity_legacy_sessions_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_gemini_home_for_env(env)
        .join(ACP_SUBDIR)
        .join(SESSIONS_DIR_NAME)
}

/// `<home>/config` — the config shared with every other Gemini/Antigravity
/// surface on the machine (`hooks.json`, `mcp_config.json`, `skills/`).
pub fn resolve_antigravity_shared_config_dir() -> PathBuf {
    resolve_gemini_home().join("config")
}

/// `<home>/antigravity-cli` — the Antigravity CLI's own subtree. The ACP server
/// reads the user's CLI-installed skills out of it so they need not be
/// installed twice.
pub fn resolve_antigravity_cli_dir() -> PathBuf {
    resolve_gemini_home().join("antigravity-cli")
}

/// 按需将旧版独立 `agy_acp_server` 下的会话迁移到原生 `agy acp` 目录。
///
/// 旧版服务端将会话保存在 `<gemini_home>/antigravity-acp/conversations/<id>.db`
/// （以及可选的 `antigravity-acp/brain/<id>/`），而原生 `agy acp` 仅读写
/// `<gemini_home>/antigravity-cli/`。两者轨迹库表结构完全一致，因此在打开
/// 旧会话前将其按页备份（完整合并 WAL）到新目录即可恢复续聊，同时保留旧目录
/// 原始文件与 `.meta` 侧车文件（供历史解析器回退读取原始工作区路径）。
///
/// 返回值：
/// - `Ok(true)`：本次成功执行了迁移；
/// - `Ok(false)`：无需迁移（目标已存在非空 DB、旧会话不存在/为空、或 id 非法）；
/// - `Err(_)`：迁移过程中发生 SQLite 或文件系统错误。
pub fn migrate_legacy_session_to_cli(
    gemini_home: &Path,
    session_id: &str,
) -> Result<bool, String> {
    if !is_safe_session_id(session_id) {
        return Ok(false);
    }

    let legacy_dir = gemini_home.join(ACP_SUBDIR);
    let cli_dir = gemini_home.join(CLI_SUBDIR);
    let legacy_db = legacy_dir
        .join(SESSIONS_DIR_NAME)
        .join(format!("{session_id}.db"));
    let cli_conversations = cli_dir.join(SESSIONS_DIR_NAME);
    let cli_db = cli_conversations.join(format!("{session_id}.db"));

    // 目标已存在非空轨迹库时不覆盖，避免抹掉新会话中的续聊记录。
    if is_non_empty_file(&cli_db) {
        return Ok(false);
    }
    // 旧目录不存在有效轨迹库则无需迁移。
    if !is_non_empty_file(&legacy_db) {
        return Ok(false);
    }

    std::fs::create_dir_all(&cli_conversations)
        .map_err(|e| format!("创建目标会话目录失败 ({}): {e}", cli_conversations.display()))?;

    let nonce = next_migration_nonce();
    let tmp_db = cli_conversations.join(format!(
        ".{session_id}.migrate-{}-{nonce}.tmp",
        std::process::id()
    ));

    if let Err(err) = copy_legacy_sqlite_db(&legacy_db, &tmp_db) {
        let _ = std::fs::remove_file(&tmp_db);
        return Err(err);
    }

    // 二次确认：若并发启动已写入非空目标文件，放弃覆盖并清理临时文件。
    if is_non_empty_file(&cli_db) {
        let _ = std::fs::remove_file(&tmp_db);
        return Ok(false);
    }

    #[cfg(windows)]
    if cli_db.is_file() {
        let _ = std::fs::remove_file(&cli_db);
    }

    if let Err(err) = std::fs::rename(&tmp_db, &cli_db) {
        let _ = std::fs::remove_file(&tmp_db);
        return Err(format!(
            "原子写入迁移轨迹库失败 ({} -> {}): {err}",
            tmp_db.display(),
            cli_db.display()
        ));
    }

    // 顺带迁移旧会话的 brain 产物目录（best-effort，不阻断主会话加载）。
    migrate_legacy_brain_dir(
        &legacy_dir.join(BRAIN_DIR_NAME).join(session_id),
        &cli_dir.join(BRAIN_DIR_NAME).join(session_id),
        session_id,
    );

    Ok(true)
}

/// 仅允许单个普通路径组件作为会话 ID，防止路径穿越。
pub fn is_safe_session_id(session_id: &str) -> bool {
    if session_id.is_empty() || session_id.contains('/') || session_id.contains('\\') {
        return false;
    }
    let mut components = Path::new(session_id).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

pub fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() > 0)
        .unwrap_or(false)
}

pub fn next_migration_nonce() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// 将旧版 SQLite 轨迹库导出为自包含的单文件副本。
///
/// 优先使用 SQLite Online Backup API（自动合并 `-wal` 中的未 checkpoint 页），
/// 先尝试只读打开，遇 `SQLITE_READONLY_RECOVERY` 时回退读写模式（与解析器一致）。
/// 若源库不存在非空 `-wal` 且 SQLite 备份异常，则回退普通文件拷贝。
pub fn copy_legacy_sqlite_db(src: &Path, dest: &Path) -> Result<(), String> {
    let try_backup = |flags: OpenFlags| -> Result<(), rusqlite::Error> {
        let _ = std::fs::remove_file(dest);
        let conn = Connection::open_with_flags(src, flags)?;
        let _ = conn.busy_timeout(std::time::Duration::from_millis(500));
        conn.backup(rusqlite::MAIN_DB, dest, rusqlite::backup::NO_PROGRESS)
    };

    let backup_err = match try_backup(OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
    {
        Ok(()) => None,
        Err(_) => try_backup(OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .err(),
    };

    if let Some(err) = backup_err {
        let mut wal_os = src.as_os_str().to_os_string();
        wal_os.push("-wal");
        let has_pending_wal = is_non_empty_file(Path::new(&wal_os));
        if has_pending_wal {
            return Err(format!(
                "SQLite 备份旧轨迹库失败且存在未合并 WAL ({}): {err}",
                src.display()
            ));
        }
        let _ = std::fs::remove_file(dest);
        std::fs::copy(src, dest).map_err(|copy_err| {
            format!(
                "复制旧轨迹库失败 ({}): sqlite={err}; copy={copy_err}",
                src.display()
            )
        })?;
    }

    if !is_non_empty_file(dest) {
        return Err(format!(
            "迁移后的轨迹库为空文件 ({})",
            dest.display()
        ));
    }
    Ok(())
}

/// 迁移旧会话的 `brain/<session_id>` 目录（若源存在且目标不存在）。
pub fn migrate_legacy_brain_dir(src: &Path, dest: &Path, session_id: &str) {
    if !src.is_dir() || dest.exists() {
        return;
    }
    let Some(parent) = dest.parent() else {
        return;
    };
    if let Err(err) = std::fs::create_dir_all(parent) {
        tracing::warn!(target: "codeg_lib::parsers::antigravity",
            "[antigravity] 创建目标 brain 父目录失败 ({}): {err}",
            parent.display()
        );
        return;
    }
    let nonce = next_migration_nonce();
    let tmp_dir = parent.join(format!(
        ".{session_id}.brain-migrate-{}-{nonce}.tmp",
        std::process::id()
    ));
    if let Err(err) = copy_dir_recursive(src, &tmp_dir) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        tracing::warn!(target: "codeg_lib::parsers::antigravity",
            "[antigravity] 复制旧 brain 目录失败 ({} -> {}): {err}",
            src.display(),
            dest.display()
        );
        return;
    }
    if dest.exists() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return;
    }
    if let Err(err) = std::fs::rename(&tmp_dir, dest) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        tracing::warn!(target: "codeg_lib::parsers::antigravity",
            "[antigravity] 提交迁移 brain 目录失败 ({} -> {}): {err}",
            tmp_dir.display(),
            dest.display()
        );
    }
}

/// 递归复制普通目录与文件，跳过符号链接以防循环或逃逸目录树。
pub fn copy_dir_recursive(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let meta = std::fs::symlink_metadata(&src_path)?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            continue;
        }
        let dest_path = dest.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dest_path)?;
        } else if file_type.is_file() {
            std::fs::copy(&src_path, &dest_path)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Wire subset of `gemini_coder.Step` and its `exa.cortex_pb` payloads
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Timestamp {
    #[prost(int64, tag = "1")]
    pub seconds: i64,
    #[prost(int32, tag = "2")]
    pub nanos: i32,
}

/// `exa.codeium_common_pb.ChatToolCall` — the model's tool invocation. Present
/// both inside `planner_response.tool_calls` (the announcement) and on the
/// executing step's `metadata.tool_call` (the correlation key).
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ChatToolCall {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub arguments_json: String,
}

/// `exa.codeium_common_pb.ModelUsageStats`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ModelUsageStats {
    #[prost(uint64, tag = "2")]
    pub input_tokens: u64,
    #[prost(uint64, tag = "3")]
    pub output_tokens: u64,
    #[prost(uint64, tag = "4")]
    pub cache_write_tokens: u64,
    #[prost(uint64, tag = "5")]
    pub cache_read_tokens: u64,
    #[prost(string, tag = "7")]
    pub response_id: String,
}

/// `exa.codeium_common_pb.ModelInfo` — only the two human-readable names.
/// Only the standalone server wrote it into step metadata; `agy acp` leaves it
/// out and names the model in `gen_metadata` instead (see [`GenMetadata`]).
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ModelInfo {
    #[prost(string, tag = "8")]
    pub model_name: String,
    #[prost(string, tag = "20")]
    pub display_name: String,
}

/// `exa.cortex_pb.CortexStepMetadata`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct StepMetadata {
    #[prost(message, optional, tag = "1")]
    pub created_at: Option<Timestamp>,
    #[prost(message, optional, tag = "4")]
    pub tool_call: Option<ChatToolCall>,
    #[prost(message, optional, tag = "8")]
    pub completed_at: Option<Timestamp>,
    #[prost(message, optional, tag = "9")]
    pub model_usage: Option<ModelUsageStats>,
    /// `generator_model` — the model ENUM the step was generated with. Not a
    /// display name, but the key that finds one in [`GenMetadata`].
    #[prost(int32, tag = "11")]
    pub generator_model: i32,
    /// The execution (one per prompt) the step belongs to — the
    /// `gen_metadata` rows carry the same id.
    #[prost(string, tag = "12")]
    pub execution_id: String,
    #[prost(message, optional, tag = "24")]
    pub model_info: Option<ModelInfo>,
    /// `modified_tool_call`: the call as a `PreToolUse` hook rewrote it, under
    /// the same id. It is what ran, and what 1.6.2 shows live from the rewrite
    /// on; `tool_call` stays what the model asked for.
    #[prost(message, optional, tag = "29")]
    pub modified_tool_call: Option<ChatToolCall>,
}

/// One `gen_metadata.data` row: what a model call was sent with. Only the
/// model is read — `agy acp` writes no `model_info` into step metadata, so
/// this is where its sessions name the model (`request.model_name`, e.g.
/// `gemini-3.8-flash-low`, the same spelling the old `model_info` used).
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GenMetadata {
    #[prost(message, optional, tag = "3")]
    pub request: Option<GenRequest>,
    #[prost(string, tag = "4")]
    pub execution_id: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GenRequest {
    /// The model enum — the same value as the step's `generator_model`.
    #[prost(int32, tag = "1")]
    pub model: i32,
    #[prost(string, tag = "28")]
    pub model_name: String,
}

/// `exa.codeium_common_pb.TextOrScopeItem` — one chunk of a structured prompt:
/// text, or a context-scope reference.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TextOrScopeItem {
    #[prost(string, tag = "1")]
    pub text: String,
    #[prost(message, optional, tag = "2")]
    pub item: Option<ContextScopeItem>,
}

/// `exa.codeium_common_pb.ContextScopeItem`, the references a prompt sent over
/// ACP leaves: a `resource_link` is a `file` item (an embedded resource leaves
/// one too, beside a `text_block` holding its body), and a slash command is a
/// `slash_command` item, the name taken out of the text around it.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ContextScopeItem {
    #[prost(message, optional, tag = "1")]
    pub file: Option<PathScopeItem>,
    #[prost(message, optional, tag = "2")]
    pub directory: Option<PathScopeItem>,
    /// Its content is left undecoded: the `file` item beside it names it.
    #[prost(message, optional, tag = "11")]
    pub text_block: Option<TextBlockItem>,
    #[prost(message, optional, tag = "27")]
    pub slash_command: Option<SlashCommandScopeItem>,
}

/// `exa.codeium_common_pb.TextBlock`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TextBlockItem {}

/// `exa.codeium_common_pb.PathScopeItem`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct PathScopeItem {
    #[prost(string, tag = "5")]
    pub absolute_uri: String,
}

/// `exa.codeium_common_pb.SlashCommandScopeItem`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct SlashCommandScopeItem {
    #[prost(message, optional, tag = "1")]
    pub info: Option<SlashCommandInfo>,
}

/// `exa.codeium_common_pb.SlashCommandInfo`: a built-in command or a skill.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct SlashCommandInfo {
    #[prost(string, tag = "1")]
    pub name: String,
}

/// `exa.cortex_pb.CortexStepUserInput`. `query` is the plain prompt; `items` is
/// the structured form editors send; `user_response` is the reply to an agent
/// question. All three are decoded because which one is populated depends on
/// how the prompt was submitted.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct UserInput {
    #[prost(string, tag = "1")]
    pub query: String,
    #[prost(string, tag = "2")]
    pub user_response: String,
    #[prost(message, repeated, tag = "3")]
    pub items: Vec<TextOrScopeItem>,
    #[prost(message, repeated, tag = "9")]
    pub media: Vec<UserMedia>,
}

/// `exa.codeium_common_pb.Media`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct UserMedia {
    #[prost(string, tag = "1")]
    pub mime_type: String,
    /// `inline_data`. Left empty from 1.5.32: the bytes are then only in the
    /// file `uri` names ([`read_saved_upload`]).
    #[prost(bytes = "vec", tag = "2")]
    pub data: Vec<u8>,
    /// Where agy saved the upload, a plain absolute path
    /// (`<cli>/brain/<conversation>/.user_uploaded/uploaded_media_<ms>.<ext>`).
    #[prost(string, tag = "5")]
    pub uri: String,
}

/// `exa.cortex_pb.CortexStepPlannerResponse` — one assistant step.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct PlannerResponse {
    #[prost(string, tag = "1")]
    pub response: String,
    #[prost(string, tag = "3")]
    pub thinking: String,
    #[prost(message, repeated, tag = "7")]
    pub tool_calls: Vec<ChatToolCall>,
}

/// `exa.cortex_pb.RunCommandOutput`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct RunCommandOutput {
    #[prost(string, tag = "1")]
    pub full: String,
    #[prost(string, tag = "2")]
    pub truncated: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct RunCommand {
    #[prost(string, tag = "1")]
    pub command: String,
    #[prost(int32, tag = "6")]
    pub exit_code: i32,
    #[prost(string, tag = "23")]
    pub command_line: String,
    #[prost(message, optional, tag = "21")]
    pub combined_output: Option<RunCommandOutput>,
    #[prost(string, tag = "4")]
    pub stdout: String,
    #[prost(string, tag = "5")]
    pub stderr: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ViewFile {
    #[prost(string, tag = "1")]
    pub absolute_path_uri: String,
    #[prost(string, tag = "4")]
    pub content: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct WriteToFile {
    #[prost(string, tag = "1")]
    pub target_file_uri: String,
    #[prost(bool, tag = "4")]
    pub file_created: bool,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct FileChange {
    #[prost(string, tag = "1")]
    pub absolute_path_uri: String,
    #[prost(string, tag = "5")]
    pub instruction: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GrepSearch {
    #[prost(string, tag = "1")]
    pub query: String,
    #[prost(string, tag = "3")]
    pub raw_output: String,
    #[prost(string, tag = "5")]
    pub grep_error: String,
    #[prost(uint32, tag = "7")]
    pub total_results: u32,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ListDirectory {
    #[prost(string, tag = "1")]
    pub directory_path_uri: String,
    #[prost(string, repeated, tag = "2")]
    pub children: Vec<String>,
    #[prost(bool, tag = "4")]
    pub dir_not_found: bool,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct McpTool {
    #[prost(string, tag = "1")]
    pub server_name: String,
    #[prost(message, optional, tag = "2")]
    pub tool_call: Option<ChatToolCall>,
    #[prost(string, tag = "3")]
    pub result_string: String,
    #[prost(bool, tag = "7")]
    pub user_rejected: bool,
}

/// `google.protobuf.Any`. Only the two wire fields — the payload is decoded by
/// hand after checking `type_url`, because the inner messages live in Go-side
/// protos that are not worth mirroring whole.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ProtoAny {
    #[prost(string, tag = "1")]
    pub type_url: String,
    #[prost(bytes = "vec", tag = "2")]
    pub value: Vec<u8>,
}

/// `antigravity.localharness.ToolResponse` — the payload the Go harness packs
/// into [`AgencyToolCall::response_messages`].
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct HarnessToolResponse {
    #[prost(string, tag = "2")]
    pub response_json: String,
    #[prost(string, tag = "5")]
    pub error_message: String,
}

/// The fully-qualified message name that marks a [`ProtoAny`] as a harness tool
/// response.
pub const HARNESS_TOOL_RESPONSE_TYPE: &str = "antigravity.localharness.ToolResponse";

impl ProtoAny {
    /// Whether this `Any` holds `name`.
    ///
    /// A `type_url` is `<prefix>/<fully.qualified.Name>`, so the check is on
    /// the last path segment — NOT a suffix of the whole string, which
    /// `evil.antigravity.localharness.ToolResponse` would also satisfy. The
    /// payload is decoded only after this passes, because prost will happily
    /// read arbitrary bytes as a message of two strings and hand back junk;
    /// the type check, not the decode, is what makes that safe.
    pub fn holds(&self, name: &str) -> bool {
        self.type_url
            .rsplit('/')
            .next()
            .is_some_and(|declared| declared == name)
    }
}

/// `exa.cortex_pb.CortexStepAgencyToolCall` — the generic envelope the Go
/// localharness uses for tools it runs itself rather than through a dedicated
/// step arm. The same tool (`view_file`, …) can therefore arrive EITHER as its
/// own arm or wrapped in here, depending on which side executed it, so this is
/// decoded as well: without it such a step has no body, and a tool call with no
/// result renders as a spinner that never resolves.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AgencyToolCall {
    #[prost(string, tag = "2")]
    pub function_name: String,
    #[prost(message, repeated, tag = "4")]
    pub response_messages: Vec<ProtoAny>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct SearchWeb {
    #[prost(string, tag = "1")]
    pub query: String,
    #[prost(string, tag = "5")]
    pub summary: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ReadUrlContent {
    #[prost(string, tag = "1")]
    pub url: String,
    #[prost(string, tag = "3")]
    pub resolved_url: String,
}

/// `exa.cortex_pb.CortexErrorDetails`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ErrorDetails {
    #[prost(string, tag = "1")]
    pub user_error_message: String,
    #[prost(string, tag = "2")]
    pub short_error: String,
    #[prost(string, tag = "3")]
    pub full_error: String,
}

/// `exa.cortex_pb.AskQuestionOption`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AntigravityAskOption {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub text: String,
}

/// `exa.cortex_pb.AskQuestionEntry`: one question of an `ask_question` step and
/// the user's answer to it. Checked against the 1.4.1, 1.4.3, 1.4.4, 1.4.5,
/// 1.5.0 and 1.5.2 descriptors and live runs: options are numbered `"1"`, `"2"`, …; a
/// question the user dismissed (or never reached, once an earlier one was dismissed) is
/// `skipped` with nothing chosen; a multi-select question is still answered
/// with one option, because the ACP server asks it as a single-choice
/// permission request. From 1.5.2 a dismissed question ends the turn, and the
/// step is stored `CORTEX_STEP_STATUS_CANCELED` with nothing chosen and no
/// `skipped` (a Stop while the question waits stores the same; 1.5.0 stored no
/// step for that).
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AntigravityAskItem {
    #[prost(string, tag = "1")]
    pub question: String,
    #[prost(message, repeated, tag = "2")]
    pub options: Vec<AntigravityAskOption>,
    #[prost(bool, tag = "3")]
    pub is_multi_select: bool,
    /// `selected_option_ids`.
    #[prost(string, repeated, tag = "4")]
    pub chosen_ids: Vec<String>,
    #[prost(string, tag = "5")]
    pub write_in_response: String,
    #[prost(bool, tag = "6")]
    pub skipped: bool,
}

/// `exa.cortex_pb.CortexStepAskQuestion`, carried on `Step` field 154 by
/// antigravity-acp and filled in by [`decode_step`] for `agy acp`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AntigravityAskQuestions {
    #[prost(message, repeated, tag = "1")]
    pub items: Vec<AntigravityAskItem>,
}

/// The message name of the typed payload `agy acp` stores with an answered
/// `ask_question`, whose fields are those of [`AntigravityAskQuestions`].
pub const ASK_QUESTION_RESULT_TYPE: &str = "exa.cortex.core.tools.AskQuestion";

/// Where that payload sits in a step (checked against 1.5.32 and 1.6.1): beside
/// the model-facing text of the generic arm, `Step.140.2.6`. Decoded by
/// [`decode_step`] only, as no other generic tool's payload is read.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AskStepPayload {
    #[prost(message, optional, tag = "140")]
    pub generic_tool: Option<AskGenericTool>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AskGenericTool {
    #[prost(message, optional, tag = "2")]
    pub result: Option<AskGenericResult>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct AskGenericResult {
    #[prost(message, optional, tag = "6")]
    pub payload: Option<ProtoAny>,
}

/// Decode one stored step. `agy acp` runs `ask_question` through the generic
/// arm, whose text ("A1: Beta") the question card cannot read, so the typed
/// answers stored beside it are put where the dedicated arm keeps them.
pub fn decode_step(payload: &[u8]) -> Result<Step, ::prost::DecodeError> {
    let mut step = Step::decode(payload)?;
    let is_ask = step
        .metadata
        .as_ref()
        .and_then(|meta| meta.tool_call.as_ref())
        .is_some_and(|call| call.name == "ask_question");
    if is_ask && step.ask_question.is_none() {
        step.ask_question = AskStepPayload::decode(payload)
            .ok()
            .and_then(|step| step.generic_tool?.result?.payload)
            .filter(|any| any.holds(ASK_QUESTION_RESULT_TYPE))
            .and_then(|any| AntigravityAskQuestions::decode(any.value.as_slice()).ok())
            .filter(|ask| !ask.items.is_empty());
    }
    Ok(step)
}

/// The `CHECKPOINT` step (step type 23) a context compaction leaves: agy
/// 1.5.20 stores one, `DONE`, when `/compact` summarized the conversation (the
/// summary and the prompts it kept ride in fields this parser does not need).
/// A failed summarization stores an `error_message` step instead.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct CheckpointStep {}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ErrorMessageStep {
    #[prost(message, optional, tag = "3")]
    pub error: Option<ErrorDetails>,
    #[prost(bool, tag = "5")]
    pub should_show_user: bool,
    /// `exa.cortex_pb.ErrorEffect` (see [`ErrorMessageStep::retried`]).
    #[prost(int32, tag = "6")]
    pub effect: i32,
}

impl ErrorMessageStep {
    /// An error agy got past on its own, by calling the model again:
    /// `RETRY_FEEDBACK` (2, a malformed answer handed back to the model),
    /// `RETRY_SILENT` (3) and `RETRY_TRANSIENT` (4, "API error (attempt 1): …",
    /// up to eight for one overloaded model call).
    pub fn retried(&self) -> bool {
        !self.should_show_user && matches!(self.effect, 2..=4)
    }

    /// The failed model call agy is about to make again, for a
    /// `RETRY_TRANSIENT` error (see [`Self::retried`]). It waits 4 to 30
    /// seconds first, and says nothing of either on the ACP channel. The step
    /// is on disk as the wait begins (1.6.1 and 1.6.2).
    pub fn retrying(&self) -> Option<ModelCallRetry> {
        const RETRY_TRANSIENT: i32 = 4;
        if self.should_show_user || self.effect != RETRY_TRANSIENT {
            return None;
        }
        Some(failure::model_call_retry(self.error.as_ref()?.raw_error()?))
    }
}

// Native notifications include the original typed message. The sender id is
// independent of the human-readable (and possibly truncated) result text.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct SystemMessage {
    /// The display form of the message (`Message from <Role> (<type>)` plus its
    /// body), checked against 1.5.20. Field 1 of the step is the same text as
    /// one flat `[Message] … content=` line for the model; this keeps the body
    /// apart from that envelope.
    #[prost(message, optional, tag = "2")]
    pub display: Option<SystemMessageDisplay>,
    #[prost(string, tag = "3")]
    pub kind: String,
    #[prost(message, optional, tag = "4")]
    pub message: Option<TaskMessage>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct SystemMessageDisplay {
    #[prost(message, optional, tag = "10")]
    pub body: Option<SystemMessageBody>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct SystemMessageBody {
    #[prost(string, tag = "1")]
    pub text: String,
}

/// `kind` of a message one agent sent another with `send_message` — a
/// sub-agent's report to its parent, or the parent's task to a sub-agent.
pub const AGENT_MESSAGE_KIND: &str = "agent_message";

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TaskMessage {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub recipient: String,
    #[prost(string, tag = "3")]
    pub sender: String,
    #[prost(int32, tag = "5")]
    pub priority: i32,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct NativeTask {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "7")]
    pub title: String,
    #[prost(message, optional, tag = "8")]
    pub moved_to_background_at: Option<Timestamp>,
}

// Antigravity 1.5.13 executes shell and file tools through this generic arm.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GenericTool {
    #[prost(message, optional, tag = "2")]
    pub result: Option<GenericResult>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GenericResult {
    #[prost(string, tag = "1")]
    pub text: String,
    #[prost(message, optional, tag = "3")]
    pub render: Option<GenericRender>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GenericRender {
    /// The card's subject. Several tools write it more than once (a command's
    /// summary line, then its sandbox badge); protobuf merges repeated
    /// occurrences of a singular message, which is harmless here because only
    /// `invoke_subagent` fills field 5.
    #[prost(message, optional, tag = "9")]
    pub subject: Option<GenericRenderSubject>,
    #[prost(message, optional, tag = "10")]
    pub details: Option<GenericRenderDetails>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GenericRenderSubject {
    /// The sub-agent an `invoke_subagent` call created (1.5.20).
    #[prost(message, optional, tag = "5")]
    pub subagent: Option<LaunchedSubagent>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct LaunchedSubagent {
    /// The child's own conversation id — the name of its trajectory `.db`.
    #[prost(string, tag = "1")]
    pub conversation_id: String,
    #[prost(string, tag = "2")]
    pub role: String,
    #[prost(string, tag = "3")]
    pub type_name: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct GenericRenderDetails {
    #[prost(message, optional, tag = "3")]
    pub command: Option<CommandResult>,
    /// Repeated on the wire across multiple tag-10 `details` blocks for
    /// multi-worker `swarm add` (`tasks` / `n`); protobuf merges repeated
    /// occurrences of `GenericRender.details` so every worker lands here.
    #[prost(message, repeated, tag = "4")]
    pub swarm_workers: Vec<SwarmWorker>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct SwarmWorker {
    #[prost(string, tag = "1")]
    pub conversation_id: String,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct CommandResult {
    #[prost(int32, optional, tag = "3")]
    pub exit_code: Option<i32>,
    #[prost(string, tag = "4")]
    pub output: String,
}

/// `gemini_coder.Step`. Every field is one arm of the real `oneof step` (plus
/// the four common fields at the top), decoded as independent optionals — a
/// oneof is just ordinary fields on the wire.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct Step {
    #[prost(int32, tag = "4")]
    pub status: i32,
    #[prost(message, optional, tag = "5")]
    pub metadata: Option<StepMetadata>,
    #[prost(message, optional, tag = "31")]
    pub error: Option<ErrorDetails>,

    #[prost(message, optional, tag = "13")]
    pub grep_search: Option<GrepSearch>,
    #[prost(message, optional, tag = "14")]
    pub view_file: Option<ViewFile>,
    #[prost(message, optional, tag = "15")]
    pub list_directory: Option<ListDirectory>,
    #[prost(message, optional, tag = "19")]
    pub user_input: Option<UserInput>,
    #[prost(message, optional, tag = "20")]
    pub planner_response: Option<PlannerResponse>,
    #[prost(message, optional, tag = "23")]
    pub write_to_file: Option<WriteToFile>,
    #[prost(message, optional, tag = "24")]
    pub error_message: Option<ErrorMessageStep>,
    #[prost(message, optional, tag = "28")]
    pub run_command: Option<RunCommand>,
    #[prost(message, optional, tag = "30")]
    pub checkpoint: Option<CheckpointStep>,
    #[prost(message, optional, tag = "40")]
    pub read_url_content: Option<ReadUrlContent>,
    #[prost(message, optional, tag = "42")]
    pub search_web: Option<SearchWeb>,
    #[prost(message, optional, tag = "47")]
    pub mcp_tool: Option<McpTool>,
    #[prost(message, optional, tag = "98")]
    pub file_change: Option<FileChange>,
    #[prost(message, optional, tag = "114")]
    pub system_message: Option<SystemMessage>,
    #[prost(message, optional, tag = "140")]
    pub generic_tool: Option<GenericTool>,
    #[prost(message, optional, tag = "148")]
    pub task: Option<NativeTask>,
    #[prost(message, optional, tag = "116")]
    pub agency_tool_call: Option<AgencyToolCall>,
    #[prost(message, optional, tag = "154")]
    pub ask_question: Option<AntigravityAskQuestions>,
}

pub const STEP_STATUS_DONE: i32 = 3;
/// `CORTEX_STEP_STATUS_CANCELED`.
pub const STEP_STATUS_CANCELED: i32 = 6;
pub const STEP_STATUS_ERROR: i32 = 7;

impl Step {
    pub fn terminal(&self) -> bool {
        matches!(self.status, 3..=7 | 12)
    }

    pub fn task_message(&self) -> Option<&TaskMessage> {
        let notification = self.system_message.as_ref()?;
        (notification.kind == "task_notification").then_some(notification.message.as_ref()?)
    }

    /// A message delivered to this trajectory that wakes its planner: a native
    /// task's notification, or a sub-agent's `send_message` — the same
    /// envelope, read the same way.
    pub fn delivered_message(&self) -> Option<&TaskMessage> {
        self.task_message().or_else(|| {
            self.agent_message()?;
            self.system_message.as_ref()?.message.as_ref()
        })
    }

    pub fn final_answer(&self) -> bool {
        self.status == STEP_STATUS_DONE
            && self.planner_response.as_ref().is_some_and(|planner| {
                planner.tool_calls.is_empty() && !planner.response.trim().is_empty()
            })
    }

    pub fn generic_result(&self) -> Option<&GenericResult> {
        self.generic_tool.as_ref()?.result.as_ref()
    }

    pub fn command_result(&self) -> Option<&CommandResult> {
        self.generic_result()?
            .render
            .as_ref()?
            .details
            .as_ref()?
            .command
            .as_ref()
    }

    /// The sub-agent this step's `invoke_subagent` call created.
    pub fn launched_subagent(&self) -> Option<&LaunchedSubagent> {
        self.generic_result()?
            .render
            .as_ref()?
            .subject
            .as_ref()?
            .subagent
            .as_ref()
            .filter(|child| crate::parsers::is_safe_subagent_id(&child.conversation_id))
    }

    /// A `send_message` delivered to this trajectory: `(sender, body)`.
    pub fn agent_message(&self) -> Option<(&str, &str)> {
        let notification = self.system_message.as_ref()?;
        if notification.kind != AGENT_MESSAGE_KIND {
            return None;
        }
        let sender = notification.message.as_ref()?.sender.as_str();
        let body = notification.display.as_ref()?.body.as_ref()?.text.as_str();
        (!sender.is_empty() && !body.trim().is_empty()).then_some((sender, body))
    }

    /// Whether this step is a context compaction that went through.
    pub fn compacted(&self) -> bool {
        self.checkpoint.is_some() && self.status == STEP_STATUS_DONE
    }

    pub fn exit_code(&self) -> Option<i64> {
        self.command_result()
            .and_then(|r| r.exit_code)
            .or_else(|| self.run_command.as_ref().map(|r| r.exit_code))
            .map(i64::from)
    }
}

impl Timestamp {
    pub fn to_utc(&self) -> Option<DateTime<Utc>> {
        Utc.timestamp_opt(self.seconds, self.nanos.clamp(0, 999_999_999) as u32)
            .single()
    }
}

impl ErrorDetails {
    /// The most user-facing message this error carries, if any.
    pub fn best_message(&self) -> Option<String> {
        [
            &self.user_error_message,
            &self.short_error,
            &self.full_error,
        ]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .map(|s| truncate_str(s, TOOL_OUTPUT_CAP))
    }

    /// The executor's raw error string, the one the ACP server words its
    /// account from (see [`failure`]).
    pub fn raw_error(&self) -> Option<&str> {
        [&self.short_error, &self.full_error]
            .into_iter()
            .map(|s| s.trim())
            .find(|s| !s.is_empty())
    }
}

/// The `user_error_message` agy stores when it has nothing better to say.
const GENERIC_USER_ERROR: &str = "Agent execution terminated due to error.";

/// A failure that ENDED a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFailure {
    /// The account codeg shows, worded as the retired standalone ACP server
    /// told it (see [`failure`]).
    pub text: String,
    /// What the words of `agy acp`'s reply chunk (`\n⚠ <words>\n`) start with:
    /// the `user_error_message` when it says more than [`GENERIC_USER_ERROR`],
    /// else the raw executor error. After its own sentence agy may add an
    /// appeal link or, since 1.6.3, the raw error in brackets.
    pub told: String,
    /// AIR category (`access|limit|request|service|unknown`).
    pub category: &'static str,
    /// Set when a fresh run is expected to get past it (see
    /// [`TransientFailure`]).
    pub transient: Option<TransientFailure>,
}

/// What codeg asks a live Antigravity session after a [`TransientFailure`]
/// ended its turn (`acp::connection::AntigravityRetry`). The trajectory keeps
/// it as a user prompt, which a reopened transcript leaves out
/// ([`user_input_text`]): the user never typed it.
pub const TRANSIENT_FAILURE_CONTINUE_PROMPT: &str = "Your previous run stopped on a \
     temporary model service error before it finished. Continue the task from where it \
     stopped; do not repeat work that already completed.";

/// The failure the newest round of a trajectory ended on (see
/// [`newest_round_failure`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundFailure {
    /// The step's position among the decoded steps (stable, and unique within
    /// the session).
    pub position: usize,
    pub failure: TurnFailure,
    /// Nothing was stored after the failure: no wake-up, no prompt from
    /// another client, no step of any kind has run since.
    pub last_step: bool,
}

impl Step {
    /// The failure this step records as ending the turn: an `error_message`
    /// step the server marked `should_show_user`. agy 1.5.2 stores one when
    /// the agent executor dies (the model API refused, the quota ran out, …)
    /// and the server then sends the user its account as a plain
    /// `agent_message_chunk` and ends the turn `end_turn`. An `error_message`
    /// WITHOUT the flag is model-facing (an invalid tool call the model is
    /// asked to fix), and the turn goes on.
    pub fn turn_failure(&self) -> Option<TurnFailure> {
        let step = self.error_message.as_ref().filter(|e| e.should_show_user)?;
        let details = step.error.as_ref()?;
        // What agy wrote for the user, when it wrote more than "it failed".
        let own = Some(details.user_error_message.trim())
            .filter(|own| !own.is_empty() && *own != GENERIC_USER_ERROR);
        let (text, category, transient) = match details.raw_error() {
            Some(raw) => (
                own.filter(|_| !failure::says_more_than_agy(raw))
                    .map_or_else(|| failure::turn_failure_text(raw), str::to_string),
                failure::failure_category(raw),
                // A 404 agy has words for is a model that is not there, which
                // no further run gets past.
                own.map_or_else(|| failure::transient_failure(raw), |_| None),
            ),
            None => (
                details.user_error_message.trim().to_string(),
                "unknown",
                None,
            ),
        };
        let told = own.or(details.raw_error()).unwrap_or(&text).to_string();
        (!text.trim().is_empty()).then(|| TurnFailure {
            text: truncate_str(text.trim(), TOOL_OUTPUT_CAP),
            told,
            category,
            transient,
        })
    }
}

/// The failure the newest round of `session_id`'s trajectory ended on, if
/// any: `None` when that round did not end on one, or when its prompt was
/// stored before `since` (the turn that just ended has not reached the
/// trajectory, and the newest round is an earlier one).
///
/// The live counterpart of the failure line [`project_steps`] draws: read when
/// a turn ends, because the server tells the failure as an ordinary reply
/// chunk. Measured on 1.5.2: the step is on disk before the prompt response
/// is sent.
pub fn newest_round_failure(
    sessions_dir: &Path,
    session_id: &str,
    since: DateTime<Utc>,
) -> Option<RoundFailure> {
    let (steps, prompt) = newest_round(sessions_dir, session_id, since)?;
    let mut failure = None;
    for (position, step) in steps.iter().enumerate().skip(prompt + 1) {
        if let Some(found) = step.turn_failure() {
            failure = Some((position, found));
        } else if step.planner_response.as_ref().is_some_and(|planner| {
            !planner.response.trim().is_empty() || !planner.tool_calls.is_empty()
        }) {
            // The model went on after it: that failure did not end the turn.
            failure = None;
        }
    }
    failure.map(|(position, failure)| RoundFailure {
        position,
        failure,
        last_step: position + 1 == steps.len(),
    })
}

/// The position of the context compaction the turn that just ended made, read
/// off the trajectory of `session_id` (see [`newest_round_failure`] for
/// `since`).
///
/// agy 1.5.20 runs `/compact` without a word on the ACP channel: the turn
/// streams one `usage_update` (the summarization call's) and ends `end_turn`.
/// The trajectory's `CHECKPOINT` step, on disk before the prompt response is
/// sent, is the only sign it compacted.
pub fn newest_round_compaction(
    sessions_dir: &Path,
    session_id: &str,
    since: DateTime<Utc>,
) -> Option<usize> {
    let (steps, prompt) = newest_round(sessions_dir, session_id, since)?;
    steps
        .iter()
        .enumerate()
        .skip(prompt + 1)
        .rev()
        .find_map(|(position, step)| step.compacted().then_some(position))
}

/// The steps of `session_id`'s trajectory and the position of its newest
/// prompt, provided that prompt was stored at or after `since` — i.e. it is
/// the turn that just ended, not an earlier one.
pub fn newest_round(
    sessions_dir: &Path,
    session_id: &str,
    since: DateTime<Utc>,
) -> Option<(Vec<Step>, usize)> {
    if !crate::parsers::is_safe_subagent_id(session_id) {
        return None;
    }
    let fallback = default_trajectory_dir();
    // Steps only: neither reader needs a model, so skip `gen_metadata`.
    let db_path = session_db_path(sessions_dir, fallback.as_deref(), session_id);
    let steps = open_trajectory(&db_path)
        .map(|conn| read_steps(&conn, &db_path))
        .unwrap_or_default()
        .steps;
    let prompt = steps.iter().rposition(|step| step.user_input.is_some())?;
    let prompted_at = steps[prompt]
        .metadata
        .as_ref()
        .and_then(|m| m.created_at.as_ref())
        .and_then(Timestamp::to_utc)?;
    (prompted_at >= since).then_some((steps, prompt))
}

/// The shared context-compaction card (`_meta.contextCompaction`, see the
/// frontend's `lib/context-compaction.ts`) for a `CHECKPOINT` step: agy
/// records no token counts on it, so it is the bare marker. The `ToolUse` needs
/// its paired `ToolResult`, or the card reads as still running.
pub fn compaction_blocks(tool_use_id: String) -> Vec<ContentBlock> {
    vec![
        ContentBlock::ToolUse {
            tool_use_id: Some(tool_use_id.clone()),
            tool_name: "context_compaction".to_string(),
            input_preview: None,
            status: None,
            meta: Some(serde_json::json!({ "contextCompaction": { "version": 1 } })),
        },
        ContentBlock::ToolResult {
            tool_use_id: Some(tool_use_id),
            output_preview: None,
            is_error: false,
            agent_stats: None,
            images: Vec::new(),
            exit_code: None,
        },
    ]
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

/// `agy` keeps its tree beneath the OS home unless told otherwise (1.5.13
/// wrote there even with GEMINI_HOME in its environment; codeg now passes
/// `--gemini-dir` instead). Resolve only the requested session there; a
/// different configured profile must not be merged wholesale with the
/// default profile.
pub fn default_trajectory_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| {
        home.join(".gemini")
            .join(CLI_SUBDIR)
            .join(SESSIONS_DIR_NAME)
    })
}

/// Every sub-agent `session_id` has launched so far, as `(invoke_subagent call
/// id, child conversation id)`, read off its trajectory: the live stream names
/// neither side of that link on any one frame (see
/// `acp::connection::antigravity_live_stamps`).
pub fn subagent_launches(sessions_dir: &Path, session_id: &str) -> Vec<(String, String)> {
    if !crate::parsers::is_safe_subagent_id(session_id) {
        return Vec::new();
    }
    let fallback = default_trajectory_dir();
    let db_path = session_db_path(sessions_dir, fallback.as_deref(), session_id);
    let steps = open_trajectory(&db_path)
        .map(|conn| read_steps(&conn, &db_path))
        .unwrap_or_default()
        .steps;
    steps
        .iter()
        .filter_map(|step| {
            let call = correlating_call(step)
                .filter(|call| call.name == INVOKE_SUBAGENT_TOOL_NAME && !call.id.is_empty())?;
            let child = step.launched_subagent()?;
            Some((call.id.clone(), child.conversation_id.clone()))
        })
        .collect()
}

/// Write a trajectory that launched `child` with call `call_id`, as agy 1.5.20
/// records it — for the live path's tests, which cannot build a [`Step`].
#[cfg(any(test, feature = "test-utils"))]
pub fn write_test_subagent_launch(dir: &Path, session_id: &str, call_id: &str, child: &str) {
    let call = ChatToolCall {
        id: call_id.into(),
        name: INVOKE_SUBAGENT_TOOL_NAME.into(),
        arguments_json: String::from("{}"),
    };
    let step = Step {
        status: STEP_STATUS_DONE,
        metadata: Some(StepMetadata {
            tool_call: Some(call),
            ..Default::default()
        }),
        generic_tool: Some(GenericTool {
            result: Some(GenericResult {
                text: String::from("Created the following subagent"),
                render: Some(GenericRender {
                    subject: Some(GenericRenderSubject {
                        subagent: Some(LaunchedSubagent {
                            conversation_id: child.into(),
                            ..Default::default()
                        }),
                    }),
                    details: None,
                }),
            }),
        }),
        ..Default::default()
    };
    let conn = Connection::open(dir.join(format!("{session_id}.db"))).unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO steps (idx, step_payload) VALUES ((SELECT coalesce(max(idx) + 1, 0) FROM steps), ?1)",
        [step.encode_to_vec()],
    )
    .unwrap();
}

/// Write a parent trajectory with a billed `swarm add` turn and a child
/// trajectory billed at a later timestamp (all four token counters non-zero) —
/// for `token_usage` integration tests outside `codeg-history`.
#[cfg(any(test, feature = "test-utils"))]
pub fn write_test_billed_swarm_pair(dir: &Path, parent_id: &str, child_id: &str) {
    let at = |seconds| {
        Some(Timestamp {
            seconds,
            nanos: 0,
        })
    };
    let swarm_call = ChatToolCall {
        id: String::from("sw_test_1"),
        name: SWARM_TOOL_NAME.into(),
        arguments_json: String::from(r#"{"action":"add","brief":"work"}"#),
    };
    let parent_steps = [
        Step {
            metadata: Some(StepMetadata {
                created_at: at(1_700_000_000),
                ..Default::default()
            }),
            user_input: Some(UserInput {
                query: String::from("delegate work"),
                ..Default::default()
            }),
            ..Default::default()
        },
        Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: at(1_700_000_010),
                model_usage: Some(ModelUsageStats {
                    input_tokens: 100,
                    output_tokens: 20,
                    cache_write_tokens: 5,
                    cache_read_tokens: 50,
                    response_id: String::from("p-1"),
                }),
                model_info: Some(ModelInfo {
                    model_name: String::from("gemini-3.8-flash-high"),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            planner_response: Some(PlannerResponse {
                response: String::from("Delegating."),
                tool_calls: vec![swarm_call.clone()],
                ..Default::default()
            }),
            ..Default::default()
        },
        Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: at(1_700_000_012),
                tool_call: Some(swarm_call),
                ..Default::default()
            }),
            generic_tool: Some(GenericTool {
                result: Some(GenericResult {
                    text: String::from("Added worker"),
                    render: Some(GenericRender {
                        subject: None,
                        details: Some(GenericRenderDetails {
                            swarm_workers: vec![SwarmWorker {
                                conversation_id: child_id.into(),
                            }],
                            ..Default::default()
                        }),
                    }),
                }),
            }),
            ..Default::default()
        },
    ];
    append_test_steps(dir, parent_id, &parent_steps);

    let child_steps = [Step {
        status: STEP_STATUS_DONE,
        metadata: Some(StepMetadata {
            created_at: at(1_700_000_090),
            model_usage: Some(ModelUsageStats {
                input_tokens: 300,
                output_tokens: 60,
                cache_write_tokens: 15,
                cache_read_tokens: 400,
                response_id: String::from("c-1"),
            }),
            model_info: Some(ModelInfo {
                model_name: String::from("gemini-3.8-flash-low"),
                ..Default::default()
            }),
            ..Default::default()
        }),
        planner_response: Some(PlannerResponse {
            response: String::from("Worker done."),
            ..Default::default()
        }),
        ..Default::default()
    }];
    append_test_steps(dir, child_id, &child_steps);

    let conn = Connection::open(dir.join(format!("{child_id}.db"))).unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS trajectory_metadata_blob (id TEXT DEFAULT 'main', data BLOB, PRIMARY KEY (id))",
        [],
    )
    .unwrap();
    let meta = TrajectoryMetadata {
        parent_conversation_id: parent_id.into(),
        ..Default::default()
    };
    conn.execute(
        "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
        [meta.encode_to_vec()],
    )
    .unwrap();
}

/// Write a trajectory whose newest round, prompted at `prompted_at` (Unix
/// seconds), is a `/compact` that went through — for the live path's tests.
#[cfg(any(test, feature = "test-utils"))]
pub fn write_test_compaction_round(dir: &Path, session_id: &str, prompted_at: i64) {
    let at = |seconds| {
        Some(StepMetadata {
            created_at: Some(Timestamp { seconds, nanos: 0 }),
            ..Default::default()
        })
    };
    let steps = [
        Step {
            metadata: at(prompted_at),
            user_input: Some(UserInput {
                query: "/compact".into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        Step {
            status: STEP_STATUS_DONE,
            metadata: at(prompted_at + 1),
            checkpoint: Some(CheckpointStep {}),
            ..Default::default()
        },
    ];
    let conn = Connection::open(dir.join(format!("{session_id}.db"))).unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
        [],
    )
    .unwrap();
    for step in steps {
        conn.execute(
            "INSERT INTO steps (idx, step_payload) VALUES ((SELECT coalesce(max(idx) + 1, 0) FROM steps), ?1)",
            [step.encode_to_vec()],
        )
        .unwrap();
    }
}

/// How a round [`append_test_round`] writes ends.
#[cfg(any(test, feature = "test-utils"))]
pub enum TestRoundEnd<'a> {
    /// The model's reply.
    Reply(&'a str),
    /// The step agy 1.5.25 stored when Google answered the model call 404
    /// (2026-12-07, verbatim): a [`TransientFailure`].
    NotFound,
    /// The step agy 1.5.2 stored when Google refused the account's location.
    Refused,
}

/// Append one round to `session_id`'s trajectory, prompted with `query` at
/// `at`, as `agy acp` stores it before it answers the prompt. For the live
/// path's tests, which cannot build a [`Step`].
#[cfg(any(test, feature = "test-utils"))]
pub fn append_test_round(
    dir: &Path,
    session_id: &str,
    at: DateTime<Utc>,
    query: &str,
    end: TestRoundEnd<'_>,
) {
    let metadata = Some(StepMetadata {
        created_at: Some(Timestamp {
            seconds: at.timestamp(),
            nanos: at.timestamp_subsec_nanos() as i32,
        }),
        ..Default::default()
    });
    let failed = |short_error: &str| Step {
        metadata: metadata.clone(),
        error_message: Some(ErrorMessageStep {
            error: Some(ErrorDetails {
                user_error_message: "Agent execution terminated due to error.".into(),
                short_error: short_error.into(),
                full_error: String::new(),
            }),
            should_show_user: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let last = match end {
        TestRoundEnd::Reply(text) => Step {
            status: STEP_STATUS_DONE,
            metadata: metadata.clone(),
            planner_response: Some(PlannerResponse {
                response: text.into(),
                ..Default::default()
            }),
            ..Default::default()
        },
        TestRoundEnd::NotFound => failed("NOT_FOUND (code 404): Requested entity was not found."),
        TestRoundEnd::Refused => failed(
            "agent executor error: Error 403, Message: Your current account is not eligible \
             for Gemini Code Assist for individuals because it is not currently available in \
             your location., Status: PERMISSION_DENIED",
        ),
    };
    let prompt = Step {
        metadata,
        user_input: Some(UserInput {
            query: query.into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    append_test_steps(dir, session_id, &[prompt, last]);
}

/// Append a sub-agent's message to `session_id` (what wakes the session to
/// run again on its own), for the live path's tests.
#[cfg(any(test, feature = "test-utils"))]
pub fn append_test_wake(dir: &Path, session_id: &str, at: DateTime<Utc>) {
    let step = Step {
        status: STEP_STATUS_DONE,
        metadata: Some(StepMetadata {
            created_at: Some(Timestamp {
                seconds: at.timestamp(),
                nanos: at.timestamp_subsec_nanos() as i32,
            }),
            ..Default::default()
        }),
        system_message: Some(SystemMessage {
            display: Some(SystemMessageDisplay {
                body: Some(SystemMessageBody {
                    text: "done".into(),
                }),
            }),
            kind: AGENT_MESSAGE_KIND.into(),
            message: Some(TaskMessage {
                id: "msg-wake".into(),
                recipient: session_id.into(),
                sender: "a-sub-agent".into(),
                priority: 3,
            }),
        }),
        ..Default::default()
    };
    append_test_steps(dir, session_id, &[step]);
}

#[cfg(any(test, feature = "test-utils"))]
fn append_test_steps(dir: &Path, session_id: &str, steps: &[Step]) {
    let conn = Connection::open(dir.join(format!("{session_id}.db"))).unwrap();
    conn.execute(
        "CREATE TABLE IF NOT EXISTS steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
        [],
    )
    .unwrap();
    for step in steps {
        conn.execute(
            "INSERT INTO steps (idx, step_payload) VALUES ((SELECT coalesce(max(idx) + 1, 0) FROM steps), ?1)",
            [step.encode_to_vec()],
        )
        .unwrap();
    }
}

pub fn session_db_path(directory: &Path, fallback: Option<&Path>, id: &str) -> PathBuf {
    let name = format!("{id}.db");
    let configured = directory.join(&name);
    if configured.is_file() {
        return configured;
    }
    fallback
        .map(|dir| dir.join(name))
        .filter(|path| path.is_file())
        .unwrap_or(configured)
}

pub struct AntigravityParser {
    pub base_dir: PathBuf,
    /// Sessions the standalone `agy_acp_server` wrote before codeg switched to
    /// `agy acp`. Still listed so that history does not disappear.
    pub legacy_dir: Option<PathBuf>,
    /// The CLI's default tree under the OS home, consulted only for a session
    /// the caller already identified (see [`default_trajectory_dir`]).
    pub fallback: Option<PathBuf>,
}

impl AntigravityParser {
    pub fn new() -> Self {
        Self::for_env(&AgentEnv::inherited())
    }

    /// The history of the Antigravity CLI launched with `env`.
    pub fn for_env(env: &AgentEnv) -> Self {
        let base_dir = resolve_antigravity_sessions_dir_for_env(env);
        let legacy = resolve_antigravity_legacy_sessions_dir_for_env(env);
        let legacy_dir = (legacy != base_dir).then_some(legacy);
        let fallback = default_trajectory_dir().filter(|dir| *dir != base_dir);
        Self {
            base_dir,
            legacy_dir,
            fallback,
        }
    }

    /// Construct a parser pointed at an explicit `conversations/` directory
    /// (test fixtures).
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self {
            base_dir,
            legacy_dir: None,
            fallback: None,
        }
    }

    pub fn dirs(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.base_dir).chain(self.legacy_dir.iter())
    }

    pub fn resolve_db(&self, conversation_id: &str) -> Option<PathBuf> {
        self.dirs()
            .chain(self.fallback.iter())
            .map(|dir| dir.join(format!("{conversation_id}.db")))
            .find(|path| path.is_file())
    }

    pub fn resolve_meta(&self, conversation_id: &str) -> Option<PathBuf> {
        self.dirs()
            .map(|dir| dir.join(format!("{conversation_id}.{METADATA_FILE_SUFFIX}")))
            .find(|path| path.is_file())
    }

    /// `<cli>/conversation_summaries.db`, the CLI's own index beside the
    /// `conversations/` directory. The standalone server kept no such index;
    /// its cwd came from the `.meta` sidecar.
    pub fn summary_db_path(&self) -> PathBuf {
        self.base_dir
            .parent()
            .map(|parent| parent.join(SUMMARY_DB_NAME))
            .unwrap_or_default()
    }

    pub fn build(
        &self,
        conversation_id: &str,
        db_path: &Path,
        summary_index: Option<&SummaryIndex>,
        depth: TrajectoryRead,
    ) -> SessionParse {
        let read = read_trajectory(db_path, depth);
        let trajectory_meta = read_trajectory_metadata(db_path);
        let parent = trajectory_meta
            .as_ref()
            .and_then(TrajectoryMetadata::parent)
            .filter(|parent| parent != conversation_id);
        let mut parsed = project_steps_in(&read.steps, Some(&read.idx), parent.as_deref());
        parsed.watermark = read.watermark;
        parsed.parent_conversation_id = parent;
        // 优先读与该 `.db` 同目录的 `.meta` sidecar（旧 standalone server 格式），
        // 再读轨迹库自身的 `trajectory_metadata_blob`，然后查
        // `conversation_summaries.db`（新 CLI 格式），最后才回退到旧目录同名
        // `.meta`，避免其意外覆盖新 CLI 会话的工作区。
        let sibling_meta = db_path.with_extension(METADATA_FILE_SUFFIX);
        parsed.cwd = sibling_meta
            .is_file()
            .then(|| read_sidecar_cwd(&sibling_meta))
            .flatten()
            // The CLI's own trajectory records its workspace, so a session
            // restored from a backup (or copied between machines) without the
            // shared `conversation_summaries.db` row still knows its folder.
            .or_else(|| trajectory_meta.as_ref().and_then(TrajectoryMetadata::cwd))
            .or_else(|| {
                if let Some(index) = summary_index {
                    index.cwds.get(conversation_id).cloned()
                } else {
                    read_summary_cwd(&self.summary_db_path(), conversation_id)
                }
            })
            .or_else(|| {
                self.resolve_meta(conversation_id)
                    .and_then(|path| read_sidecar_cwd(&path))
            });
        // The index the listing loaded is the configured tree's, and the
        // listing reads no other CLI tree. A single session may have been
        // resolved from the default tree (`fallback`), whose own summaries
        // index is the one that names it.
        parsed.agent_title = if let Some(index) = summary_index {
            index.titles.get(conversation_id).cloned()
        } else {
            summary_db_beside(db_path)
                .and_then(|summary_db| read_summary_title(&summary_db, conversation_id))
        };
        parsed
    }

    pub fn summary_from(&self, conversation_id: &str, parsed: &SessionParse) -> ConversationSummary {
        ConversationSummary {
            id: conversation_id.to_string(),
            agent_type: AgentType::Antigravity,
            folder_name: parsed.cwd.as_deref().map(folder_name_from_path),
            folder_path: parsed.cwd.clone(),
            title: parsed
                .agent_title
                .clone()
                .or_else(|| parsed.first_user_text.clone()),
            started_at: parsed.first_ts.unwrap_or_else(Utc::now),
            ended_at: parsed.last_ts,
            message_count: parsed.message_count,
            model: parsed.model.clone(),
            git_branch: None,
            // A sub-agent's trajectory sits beside its parent's; naming the
            // parent keeps it out of the import list (it is reached through
            // the parent's Agent card instead), as the Grok / Codex children
            // already are.
            parent_id: parsed.parent_conversation_id.clone(),
            parent_tool_use_id: None,
            delegation_call_id: None,
        }
    }

    /// Fill each direct `invoke_subagent` card with the child's own work and
    /// fold every verified descendant trajectory's spend (`invoke_subagent` and
    /// `swarm add`, across any depth) into `parsed.spend_elsewhere`.
    ///
    /// Only spend needs ownership. A single BFS verifies it against the current
    /// ancestor chain *before* marking a child `seen`, so a borrowed or forged
    /// edge cannot shadow the real parent's edge. Each child DB is opened at
    /// most once per cache miss and skips `gen_metadata` / upload decoding.
    pub fn attach_subagent_stats(&self, parent_id: &str, parsed: &mut SessionParse) {
        let mut card_launches: HashMap<String, Vec<SubagentLaunch>> = HashMap::new();
        let mut pending: VecDeque<(String, Vec<String>)> = VecDeque::new();
        let root_ancestors = vec![parent_id.to_string()];

        for launch in &parsed.subagent_launches {
            card_launches
                .entry(launch.child_id.clone())
                .or_default()
                .push(launch.clone());
            pending.push_back((launch.child_id.clone(), root_ancestors.clone()));
        }
        for child_id in &parsed.launched_children {
            pending.push_back((child_id.clone(), root_ancestors.clone()));
        }

        let mut seen: HashSet<String> = HashSet::from([parent_id.to_string()]);
        let mut seen_response_ids = std::mem::take(&mut parsed.seen_response_ids);

        while let Some((child_id, ancestors)) = pending.pop_front() {
            if seen.contains(&child_id) || !crate::parsers::is_safe_subagent_id(&child_id) {
                continue;
            }
            let Some(db_path) = self.resolve_db(&child_id) else {
                continue;
            };
            let need_card = ancestors.len() == 1 && card_launches.contains_key(&child_id);
            let Some(child) = self.child_trajectory(&child_id, &db_path, need_card) else {
                continue;
            };
            // The card shows the child its launch names, whoever owns it: a
            // forked conversation holds its source's launches, and the
            // children they created declare the source as their parent.
            if need_card {
                if let (Some(launches), Some(Some(base))) =
                    (card_launches.remove(&child_id), child.card_stats.as_ref())
                {
                    for launch in launches {
                        let mut stats = base.clone();
                        stats.agent_type = launch.type_name;
                        for block in parsed.turns.iter_mut().flat_map(|t| t.blocks.iter_mut()) {
                            if let ContentBlock::ToolResult {
                                tool_use_id: Some(id),
                                agent_stats,
                                ..
                            } = block
                            {
                                if *id == launch.call_id {
                                    *agent_stats = Some(stats);
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            // Verify ownership BEFORE inserting into `seen` so an invalid edge
            // cannot shadow the true parent's edge later in the queue.
            let Some(declared_parent) = child.parent.as_deref().filter(|p| *p != child_id) else {
                continue;
            };
            if !ancestors.iter().any(|a| a == declared_parent) {
                continue;
            }
            seen.insert(child_id.clone());

            for (at, rid, usage) in &child.rounds {
                if let Some(rid) = rid {
                    if !seen_response_ids.insert(rid.clone()) {
                        continue;
                    }
                }
                parsed.spend_elsewhere.push((*at, usage.clone()));
            }

            if !child.spawned.is_empty() {
                let mut next_ancestors = ancestors;
                next_ancestors.push(child_id);
                for grand_id in &child.spawned {
                    if !seen.contains(grand_id) {
                        pending.push_back((grand_id.clone(), next_ancestors.clone()));
                    }
                }
            }
        }
    }

    /// The conversation's turns as the detail shows them, and the rest of the
    /// read.
    fn detail_turns(
        &self,
        conversation_id: &str,
    ) -> Result<(SessionParse, Vec<MessageTurn>), ParseError> {
        let db_path = crate::parsers::is_safe_subagent_id(conversation_id)
            .then(|| self.resolve_db(conversation_id))
            .flatten();
        let Some(db_path) = db_path else {
            return Err(ParseError::ConversationNotFound(
                conversation_id.to_string(),
            ));
        };
        let mut parsed = self.build(conversation_id, &db_path, None, TrajectoryRead::Full);
        self.attach_subagent_stats(conversation_id, &mut parsed);

        let mut turns = parsed.turns.clone();
        relocate_orphaned_tool_results(&mut turns);
        structurize_read_tool_output(&mut turns);
        backfill_turn_durations(&mut turns, &[]);
        Ok((parsed, turns))
    }

    fn child_trajectory(
        &self,
        child_id: &str,
        db_path: &Path,
        need_card: bool,
    ) -> Option<Arc<AntigravityChild>> {
        type Cache = HashMap<PathBuf, (ChildCacheStamp, Arc<AntigravityChild>)>;
        static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
        const MAX_ENTRIES: usize = 4096;

        let stamp = (file_stamp(db_path)?, file_stamp(&wal_path(db_path)));
        let cache = CACHE.get_or_init(Default::default);
        if let Ok(guard) = cache.lock() {
            if let Some((cached_stamp, hit)) = guard.get(db_path) {
                if *cached_stamp == stamp && (!need_card || hit.card_stats.is_some()) {
                    return Some(hit.clone());
                }
            }
        }
        let child = Arc::new(read_child_trajectory(child_id, db_path, need_card)?);
        if let Ok(mut guard) = cache.lock() {
            if guard.len() >= MAX_ENTRIES {
                guard.clear();
            }
            // Avoid downgrading a cached entry that already computed card_stats
            // when concurrent sync workers parse the same file stamp.
            if let Some((cached_stamp, existing)) = guard.get(db_path) {
                if *cached_stamp == stamp
                    && existing.card_stats.is_some()
                    && child.card_stats.is_none()
                {
                    return Some(existing.clone());
                }
            }
            guard.insert(db_path.to_path_buf(), (stamp, child.clone()));
        }
        Some(child)
    }
}

type FileStamp = (u64, Option<SystemTime>);
type ChildCacheStamp = (FileStamp, Option<FileStamp>);

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

/// Append `"-wal"` directly to the OS path bytes so filenames containing extra
/// dots resolve to SQLite's actual WAL sidecar (never `with_extension`).
fn wal_path(db_path: &Path) -> PathBuf {
    let mut os = OsString::from(db_path.as_os_str());
    os.push("-wal");
    PathBuf::from(os)
}

struct AntigravityChild {
    parent: Option<String>,
    /// Post-cutoff billed rounds: `(created_or_completed_at, trimmed_non_empty_response_id, usage)`.
    rounds: Vec<(Option<DateTime<Utc>>, Option<String>, TurnUsage)>,
    /// Post-cutoff launched children (`invoke_subagent` + `swarm add`).
    spawned: Vec<String>,
    /// Lazily projected `invoke_subagent` card payload (`agent_type: None`).
    /// `None` = not computed; `Some(stats)` = computed for `need_card == true`.
    card_stats: Option<Option<AgentExecutionStats>>,
}

fn read_child_trajectory(
    child_id: &str,
    db_path: &Path,
    need_card: bool,
) -> Option<AntigravityChild> {
    let conn = open_trajectory(db_path)?;
    let parent = read_trajectory_metadata_from_conn(&conn)
        .and_then(|meta| meta.parent())
        .filter(|p| p != child_id);
    let cutoff = read_fork_cutoff(&conn);
    let read = read_steps(&conn, db_path);
    let start = cutoff.map_or(0, |c| read.idx.partition_point(|&i| i <= c));
    let own_steps = &read.steps[start..];
    let own_idx = &read.idx[start..];

    let mut rounds = Vec::new();
    let mut spawned = Vec::new();
    for step in own_steps {
        if step.user_input.is_some() {
            continue;
        }
        if let Some(meta) = step.metadata.as_ref() {
            if let Some(usage) = meta.model_usage.as_ref().filter(|u| is_nonzero_usage(u)) {
                let at = meta
                    .created_at
                    .as_ref()
                    .and_then(Timestamp::to_utc)
                    .or_else(|| meta.completed_at.as_ref().and_then(Timestamp::to_utc));
                rounds.push((at, non_empty_response_id(usage), usage_from_proto(usage)));
            }
        }
        step_launched_children(step, &mut spawned);
    }

    let card_stats = need_card.then(|| {
        let child_parsed = project_steps_in(own_steps, Some(own_idx), parent.as_deref());
        subagent_stats(&child_parsed.turns)
    });

    Some(AntigravityChild {
        parent,
        rounds,
        spawned,
        card_stats,
    })
}

/// The Agent card's `agent_stats` for one sub-agent, from the child's projected
/// turns: every tool call it made (with its result) and its thinking / text /
/// tool activity in arrival order. `None` when the child did nothing yet.
/// The launch names the agent type, so the caller fills it in.
fn subagent_stats(child_turns: &[MessageTurn]) -> Option<AgentExecutionStats> {
    // Bounds the card, not the child: a long-running sub-agent can make
    // hundreds of calls, and the full transcript is one click away.
    const MAX_CHILD_TEXT: usize = 4_000;
    let results: HashMap<&str, (&Option<String>, bool)> = child_turns
        .iter()
        .flat_map(|turn| turn.blocks.iter())
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id: Some(id),
                output_preview,
                is_error,
                ..
            } => Some((id.as_str(), (output_preview, *is_error))),
            _ => None,
        })
        .collect();
    let mut tool_calls = Vec::new();
    let mut timeline = Vec::new();
    for turn in child_turns.iter().filter(|t| matches!(t.role, TurnRole::Assistant)) {
        for block in &turn.blocks {
            match block {
                ContentBlock::Thinking { text } | ContentBlock::Text { text }
                    if !text.trim().is_empty() =>
                {
                    let entry_type = if matches!(block, ContentBlock::Thinking { .. }) {
                        "thinking"
                    } else {
                        "text"
                    };
                    timeline.push(AgentTimelineEntry {
                        entry_type: entry_type.to_string(),
                        text: Some(truncate_str(text, MAX_CHILD_TEXT)),
                        child_index: None,
                    });
                }
                ContentBlock::ToolUse {
                    tool_use_id,
                    tool_name,
                    input_preview,
                    ..
                } => {
                    let (output_preview, is_error) = tool_use_id
                        .as_deref()
                        .and_then(|id| results.get(id))
                        .map(|(output, is_error)| {
                            (
                                output.as_deref().map(|o| truncate_str(o, MAX_CHILD_TEXT)),
                                *is_error,
                            )
                        })
                        .unwrap_or((None, false));
                    timeline.push(AgentTimelineEntry {
                        entry_type: String::from("tool_call"),
                        text: None,
                        child_index: Some(tool_calls.len()),
                    });
                    tool_calls.push(AgentToolCall {
                        tool_name: tool_name.clone(),
                        input_preview: input_preview.clone(),
                        output_preview,
                        is_error,
                    });
                }
                _ => {}
            }
        }
    }
    if tool_calls.is_empty() && timeline.is_empty() {
        return None;
    }
    Some(AgentExecutionStats {
        total_tool_use_count: u32::try_from(tool_calls.len()).ok().filter(|n| *n > 0),
        tool_calls,
        timeline,
        ..Default::default()
    })
}

impl Default for AntigravityParser {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentParser for AntigravityParser {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let mut conversations = Vec::new();
        let mut seen = HashSet::new();
        // 一次性读取 `conversation_summaries.db` 的工作区索引，避免列表扫描时
        // 为每个会话反复开关 SQLite 连接（N+1 I/O）。
        let summary_index = load_summary_index(&self.summary_db_path());

        for dir in self.dirs() {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };

            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("db") {
                    continue;
                }
                let Some(conversation_id) =
                    path.file_stem().map(|s| s.to_string_lossy().into_owned())
                else {
                    continue;
                };
                // The CLI directory is scanned first; an id present in both
                // trees is the same conversation, and the CLI copy is current.
                if !seen.insert(conversation_id.clone()) {
                    continue;
                }
                let parsed = self.build(
                    &conversation_id,
                    &path,
                    Some(&summary_index),
                    TrajectoryRead::Summary,
                );
                // A session whose DB is still the pre-created empty file (or
                // which was cleared) has no content to show — matching the
                // other parsers' "metadata-only is not listed" rule.
                if parsed.turns.is_empty() {
                    continue;
                }
                conversations.push(self.summary_from(&conversation_id, &parsed));
            }
        }

        conversations.sort_by_key(|c| std::cmp::Reverse(c.started_at));
        Ok(conversations)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        let (parsed, mut turns) = self.detail_turns(conversation_id)?;

        // Context-window occupancy is the LATEST step's input side, never the
        // per-turn sum: usage is recorded per step and every step re-sends the
        // whole prefix, so summing would re-count the cached prompt once per
        // step. Capacity is inferred from the model name — the trajectory
        // records no window size of its own (see `agy_context_window`).
        let mut unplaced = TurnUsage::default();
        for (at, usage) in &parsed.spend_elsewhere {
            if !crate::parsers::add_usage_to_turn_current_at(&mut turns, *at, usage) {
                unplaced = TurnUsage {
                    input_tokens: unplaced.input_tokens.saturating_add(usage.input_tokens),
                    output_tokens: unplaced.output_tokens.saturating_add(usage.output_tokens),
                    cache_creation_input_tokens: unplaced
                        .cache_creation_input_tokens
                        .saturating_add(usage.cache_creation_input_tokens),
                    cache_read_input_tokens: unplaced
                        .cache_read_input_tokens
                        .saturating_add(usage.cache_read_input_tokens),
                };
            }
        }
        let max_tokens = agy_context_window(parsed.model.as_deref());
        let session_stats = merge_context_window_stats(
            crate::parsers::add_unplaced_usage_to_total(compute_session_stats(&turns), &unplaced),
            parsed.last_step_input_side,
            max_tokens,
        );

        Ok(ConversationDetail {
            summary: self.summary_from(conversation_id, &parsed),
            turns,
            session_stats,
            transcript_watermark: parsed.watermark,
        })
    }

    /// The detail's turns as items ([`turn_events`]). The session is the
    /// conversation id, which names the trajectory.
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        let (parsed, turns) = self.detail_turns(conversation_id)?;
        Ok(turn_events(conversation_id, segment, turns, &parsed))
    }
}

/// Projected turns as items. IDs are [`NativeIds`]: a tool call by the
/// trajectory's own call id (a compaction by its step, `agy-<idx>-compaction`),
/// anything else by its turn and position, the turns being keyed by step
/// position (`agy-<idx>-user`, `agy-<idx>-error`) or counted (`agy-<n>`).
///
/// Each wake opens a turn with origin `Agent`, through an event-only marker,
/// also when the turn it opens drew nothing or only a failure line, or through
/// the prompt it delivered (a parent's task to a child that had yielded). A round
/// that ends on a failure line ends `Error` with that failure
/// ([`agy_failure`]); one a cancelled step ended, `Cancelled`.
fn turn_events(
    session: &str,
    segment: &str,
    turns: Vec<MessageTurn>,
    parsed: &SessionParse,
) -> Vec<AgentEvent> {
    let mut hooks = KnownTurns {
        ends: parsed
            .cancelled_turns
            .iter()
            .map(|id| (id.clone(), (StopReason::Cancelled, None)))
            .collect(),
        agent_openers: parsed.woken_prompts.clone(),
        trailing_errors: true,
        failures: parsed.turn_failures.clone(),
    };
    let mut wakes_before: HashMap<&str, Vec<&WakeTurn>> = HashMap::new();
    let mut trailing_wakes = Vec::new();
    for wake in &parsed.wakes {
        match wake.before.as_deref() {
            Some(before) => wakes_before.entry(before).or_default().push(wake),
            None => trailing_wakes.push(wake),
        }
    }
    let mut messages = Vec::with_capacity(turns.len() + parsed.wakes.len());
    let mut open = |messages: &mut Vec<UnifiedMessage>, wake: &WakeTurn| {
        hooks.agent_openers.insert(wake.opener.clone());
        messages.push(agent_turn_opener(wake.opener.clone(), wake.at));
    };
    for turn in turns {
        for wake in wakes_before.remove(turn.id.as_str()).unwrap_or_default() {
            open(&mut messages, wake);
        }
        messages.push(message_from_turn(turn));
    }
    for wake in trailing_wakes {
        open(&mut messages, wake);
    }
    history_events::events_from_messages(
        AgentType::Antigravity,
        segment,
        session,
        &messages,
        &NativeIds {
            kind: AgentType::Antigravity,
        },
        &hooks,
    )
}

/// A failure line's failure, classed by its AIR category and, from the raw
/// executor error, the Google API status it was read off (kept as the native
/// code). `PERMISSION_DENIED` is a refusal of the request (a location or plan
/// the service won't serve), not a sign-out: only `UNAUTHENTICATED`, or a
/// reason naming the credential, is `Auth`. `limit` stays `Other`: a usage
/// limit names the limit it hit, which the trajectory does not.
fn agy_failure(line: &TurnFailure, raw: Option<&str>) -> Failure {
    let status = raw.and_then(failure::api_status);
    let reason = raw.and_then(failure::error_reason);
    let class = match line.category {
        "access" => {
            let credential = reason
                .as_deref()
                .is_some_and(|reason| reason.contains("TOKEN") || reason.contains("CREDENTIAL"));
            if status.as_deref() == Some("UNAUTHENTICATED") || credential {
                FailureClass::Auth
            } else {
                FailureClass::Policy
            }
        }
        "request" => FailureClass::Request,
        "service" => FailureClass::Overloaded,
        _ => FailureClass::Other,
    };
    Failure {
        native_code: Some(status.unwrap_or_else(|| line.category.to_string())),
        retryable: line.transient.is_some(),
        ..Failure::new(class, line.text.clone())
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// How much of `gen_metadata` a read takes in. Its rows carry each model
/// request whole (tens of KB each, several times the steps), and the listing
/// wants only the session's model, so it reads just the latest row naming one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrajectoryRead {
    /// The listing: only the step the session's model is read off is given
    /// its model — the same one [`TrajectoryRead::Full`] gives it.
    Summary,
    /// The conversation itself: every reply its own model (and the token
    /// statistics' per-model split, read from it).
    Full,
}

/// Read every `steps` row in `idx` order. Returns an empty vec — never an
/// error — for the states that are normal rather than broken: the 0-byte DB a
/// brand-new session starts as (no `steps` table yet), a file the ACP server
/// currently holds, or a payload that fails to decode.
pub fn read_trajectory(db_path: &Path, depth: TrajectoryRead) -> TrajectorySteps {
    let Some(conn) = open_trajectory(db_path) else {
        return TrajectorySteps::default();
    };
    let mut read = read_steps(&conn, db_path);
    let steps = &mut read.steps;
    fill_saved_uploads(steps, depth);
    match depth {
        TrajectoryRead::Full => backfill_step_models(steps, &read_gen_models(&conn)),
        TrajectoryRead::Summary => {
            // Its model not found from that step, the full read may still
            // find one on an earlier step: take the full read then.
            if !backfill_last_step_model(steps, &conn) {
                backfill_step_models(steps, &read_gen_models(&conn));
            }
        }
    }
    read
}

/// Give each prompt image agy kept only as the file it saved (1.5.32+) its
/// bytes: read from that file for the conversation ([`read_saved_upload`]),
/// or, for the listing, which keeps no blocks, a stand-in so the image still
/// counts, unread.
fn fill_saved_uploads(steps: &mut [Step], depth: TrajectoryRead) {
    let saved = steps
        .iter_mut()
        .filter_map(|step| step.user_input.as_mut())
        .flat_map(|input| input.media.iter_mut())
        .filter(|media| {
            media.data.is_empty() && !media.uri.is_empty() && media.mime_type.starts_with("image/")
        });
    for media in saved {
        media.data = match depth {
            TrajectoryRead::Full => read_saved_upload(media).unwrap_or_default(),
            TrajectoryRead::Summary => vec![0],
        };
    }
}

/// The listing's half of [`backfill_step_models`]: only the step the
/// session's model is read off — the last one [`project_steps`] takes a model
/// from (not a prompt, not a failure line) that names one or was generated —
/// and, for that step, only the newest `gen_metadata` rows down to the one
/// [`GenModels`] would answer it with. A last step that names its own model
/// (the standalone server's `model_info`) reads none. `false` when that step
/// is left without a model: the session's model is then an earlier step's,
/// if any, which only the full read finds.
pub fn backfill_last_step_model(steps: &mut [Step], conn: &Connection) -> bool {
    let Some(metadata) = steps
        .iter_mut()
        .rev()
        .filter(|step| step.user_input.is_none() && step.turn_failure().is_none())
        .filter_map(|step| step.metadata.as_mut())
        .find(|metadata| {
            metadata.generator_model != 0
                || metadata
                    .model_info
                    .as_ref()
                    .and_then(display_model_name)
                    .is_some()
        })
    else {
        return true;
    };
    if metadata
        .model_info
        .as_ref()
        .and_then(display_model_name)
        .is_some()
    {
        return true;
    }
    let Some(name) = read_call_model(conn, &metadata.execution_id, metadata.generator_model)
    else {
        return false;
    };
    metadata.model_info = Some(ModelInfo {
        model_name: name,
        display_name: String::new(),
    });
    true
}

/// What [`GenModels`] answers `(execution, model)` with, read newest first:
/// the latest row of that call — where the read stops, a few rows from the end
/// — else the latest of that execution, else the latest of that enum (a scan
/// to the start only when the call has no row).
pub fn read_call_model(conn: &Connection, execution: &str, model: i32) -> Option<String> {
    let mut stmt = conn
        .prepare("SELECT data FROM gen_metadata ORDER BY idx DESC")
        .ok()?;
    let mut rows = stmt.query([]).ok()?;
    let mut by_execution = None;
    let mut by_enum = None;
    while let Ok(Some(row)) = rows.next() {
        let Ok(data) = row.get::<_, Vec<u8>>(0) else {
            continue;
        };
        let Ok(gen) = GenMetadata::decode(data.as_slice()) else {
            continue;
        };
        let Some(request) = gen.request else {
            continue;
        };
        let name = request.model_name.trim();
        if name.is_empty() {
            continue;
        }
        let same_execution = !gen.execution_id.is_empty() && gen.execution_id == execution;
        let same_enum = request.model != 0 && request.model == model;
        if same_execution && same_enum {
            return Some(name.to_string());
        }
        if same_execution && by_execution.is_none() {
            by_execution = Some(name.to_string());
        }
        if same_enum && by_enum.is_none() {
            by_enum = Some(name.to_string());
        }
    }
    by_execution.or(by_enum)
}

/// Model names from `gen_metadata`. Several keys because neither half is
/// unique alone: one execution (prompt) can call more than one model, and an
/// enum can be a placeholder that names a different model after a switch.
/// Later rows win, so a key reused across a switch reads as the newer model.
#[derive(Default)]
pub struct GenModels {
    pub by_call: HashMap<(String, i32), String>,
    pub by_execution: HashMap<String, String>,
    pub by_enum: HashMap<i32, String>,
}

/// Read every `gen_metadata` row that names its model. A missing table (the
/// standalone server's older stores) or an undecodable row just yields fewer
/// entries — the model is display data, never a reason to drop the session.
pub fn read_gen_models(conn: &Connection) -> GenModels {
    let mut models = GenModels::default();
    let Ok(mut stmt) = conn.prepare("SELECT data FROM gen_metadata ORDER BY idx") else {
        return models;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0)) else {
        return models;
    };
    for data in rows.flatten() {
        let Ok(gen) = GenMetadata::decode(data.as_slice()) else {
            continue;
        };
        let Some(request) = gen.request else {
            continue;
        };
        let name = request.model_name.trim();
        if name.is_empty() {
            continue;
        }
        if request.model != 0 {
            models.by_enum.insert(request.model, name.to_string());
        }
        if !gen.execution_id.is_empty() {
            if request.model != 0 {
                models
                    .by_call
                    .insert((gen.execution_id.clone(), request.model), name.to_string());
            }
            models
                .by_execution
                .insert(gen.execution_id, name.to_string());
        }
    }
    models
}

/// Give each generated step that carries no `model_info` (every `agy acp`
/// step) the name `gen_metadata` recorded for it — by its execution and model
/// enum together, then by either alone. Only steps with a `generator_model` qualify, which
/// is exactly the set the standalone server stamped `model_info` on.
pub fn backfill_step_models(steps: &mut [Step], models: &GenModels) {
    if models.by_enum.is_empty() && models.by_execution.is_empty() {
        return;
    }
    let lookup = |execution: &str, model: i32| {
        models
            .by_call
            .get(&(execution.to_string(), model))
            .or_else(|| models.by_execution.get(execution))
            .or_else(|| models.by_enum.get(&model))
    };
    for step in steps {
        let Some(metadata) = step.metadata.as_mut() else {
            continue;
        };
        if metadata.generator_model == 0
            || metadata
                .model_info
                .as_ref()
                .and_then(display_model_name)
                .is_some()
        {
            continue;
        }
        if let Some(name) = lookup(&metadata.execution_id, metadata.generator_model) {
            metadata.model_info = Some(ModelInfo {
                model_name: name.clone(),
                display_name: String::new(),
            });
        }
    }
}

/// A trajectory's decodable steps, in `idx` order.
#[derive(Default)]
pub struct TrajectorySteps {
    pub steps: Vec<Step>,
    /// Each step's own `idx` row number, parallel to `steps`. An undecodable
    /// row is skipped, so a step's position in `steps` is not its `idx`, and
    /// `idx` is what `agy acp` names a step by (`step-<idx>`, see
    /// [`PendingAssistant::last_step_idx`]).
    pub idx: Vec<i64>,
    /// Through which `idx` the published replies are covered.
    pub watermark: Option<u64>,
}

pub fn read_steps(conn: &Connection, db_path: &Path) -> TrajectorySteps {
    let Ok(mut stmt) = conn.prepare("SELECT idx, step_payload FROM steps ORDER BY idx") else {
        return TrajectorySteps::default();
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
    }) else {
        return TrajectorySteps::default();
    };

    let mut steps = Vec::new();
    let mut indices = Vec::new();
    let mut watermark = None;
    for (idx, payload) in rows.flatten() {
        match decode_step(payload.as_slice()) {
            Ok(step) => {
                // An in-progress planner row is rewritten at the same index.
                // Only its final content covers a published background reply.
                if step.final_answer()
                    || step
                        .error_message
                        .as_ref()
                        .is_some_and(|e| e.should_show_user)
                {
                    watermark = Some((idx + 1) as u64);
                }
                steps.push(step);
                indices.push(idx);
            }
            // One unreadable step must not sink the conversation; the rest of
            // the trajectory still renders.
            Err(err) => {
                tracing::debug!(target: "codeg_lib::parsers::antigravity",
                    "[antigravity] skipping undecodable step in {}: {err}",
                    db_path.display()
                );
            }
        }
    }
    TrajectorySteps {
        steps,
        idx: indices,
        watermark,
    }
}

pub fn open_trajectory(db_path: &Path) -> Option<Connection> {
    // A brand-new session's DB is pre-created at 0 bytes before the harness
    // writes the schema. Opening it read-only succeeds and then fails on the
    // query; skipping it here keeps the debug log honest.
    if std::fs::metadata(db_path).ok()?.len() == 0 {
        return None;
    }
    // codeg never mutates the server's stores, so ask for a read-only handle;
    // fall back to read-write (no CREATE) exactly as the Cursor parser does,
    // because a live WAL whose index needs recovery cannot be recovered from a
    // read-only connection (SQLITE_READONLY_RECOVERY).
    try_open_trajectory(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .or_else(|| {
        try_open_trajectory(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    })
}

pub fn try_open_trajectory(db_path: &Path, flags: OpenFlags) -> Option<Connection> {
    let conn = Connection::open_with_flags(db_path, flags).ok()?;
    // The server may hold the trajectory open while codeg lists sessions; give
    // reads a short grace period rather than failing on a transient lock.
    let _ = conn.busy_timeout(std::time::Duration::from_millis(200));
    // Opening is lazy — probe so a handle that cannot actually read reports
    // failure here instead of silently yielding no rows.
    conn.query_row("SELECT count(*) FROM steps", [], |row| row.get::<_, i64>(0))
        .ok()?;
    Some(conn)
}

/// The `cwd` the session ran in, from its `.meta` sidecar. Deliberately no
/// fallback to the Gemini home (which is what the server's own `session/list`
/// substitutes): an unknown cwd must read as unknown here, not as a folder the
/// user never worked in.
pub fn read_sidecar_cwd(meta_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(meta_path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    value
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `trajectory_metadata_blob.data` — the per-conversation metadata record, a
/// protobuf in the trajectory `.db` itself. Only the workspace is read.
///
/// Field 7 is REPEATED: `agy acp` (1.5.18) writes the session folder once,
/// while the standalone server wrote the session folder first and then every
/// skill directory it scanned (`…/.gemini/skills`, `…/.agents/skills`, …), so
/// the FIRST entry is the folder — a singular field would keep the last one
/// and name a skills directory instead. Checked against every legacy session
/// on a real machine that has the record: the first entry equalled the
/// `.meta` sidecar's `cwd` in all 27. Field 1 (CLI only) is the workspace set,
/// whose first URI is the same folder; the CLI's values also match
/// `conversation_summaries.workspace_uris`.
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TrajectoryMetadata {
    #[prost(message, optional, tag = "1")]
    pub workspaces: Option<TrajectoryWorkspaces>,
    /// The conversation that launched this one with `invoke_subagent`; empty
    /// for a conversation the user started (1.5.20: a sub-agent's own
    /// trajectory sits beside its parent's in `conversations/`).
    #[prost(string, tag = "5")]
    pub parent_conversation_id: String,
    #[prost(string, repeated, tag = "7")]
    pub workspace_uris: Vec<String>,
}

#[derive(Clone, PartialEq, ::prost::Message)]
pub struct TrajectoryWorkspaces {
    #[prost(string, tag = "1")]
    pub primary_uri: String,
}

/// `CortexTrajectoryReference.reference_type`: a conversation the user forked.
const TRAJECTORY_REFERENCE_FORK: i32 = 2;
/// `CortexTrajectoryReference.reference_type`: a `swarm add` worker launched
/// with `fork`.
const TRAJECTORY_REFERENCE_SUBAGENT_FORK: i32 = 6;

/// `exa.cortex_pb.CortexTrajectoryReference`, the row payload in
/// `parent_references(idx, data)`. For a fork, `cutoff_step_idx` is the
/// inclusive last inherited step index (`0..=cutoff` matches the source
/// trajectory; `cutoff + 1..` are this child's own steps).
#[derive(Clone, PartialEq, ::prost::Message)]
pub struct ParentReference {
    /// Internal trajectory UUID of the source (the source `.db` filename sits in tag 6).
    #[prost(string, tag = "1")]
    pub trajectory_id: String,
    #[prost(int64, tag = "2")]
    pub cutoff_step_idx: i64,
    /// What the reference is for. The same message also describes pruning and
    /// thought rewriting, which say nothing about whose steps these are.
    #[prost(int32, tag = "5")]
    pub reference_type: i32,
}

/// A CLI session's own record of itself, from its open trajectory connection.
pub fn read_trajectory_metadata_from_conn(conn: &Connection) -> Option<TrajectoryMetadata> {
    let data: Vec<u8> = conn
        .query_row(
            "SELECT data FROM trajectory_metadata_blob ORDER BY id = 'main' DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .ok()?;
    TrajectoryMetadata::decode(data.as_slice()).ok()
}

/// A CLI session's own record of itself, from its trajectory `.db`.
pub fn read_trajectory_metadata(db_path: &Path) -> Option<TrajectoryMetadata> {
    let conn = open_trajectory(db_path)?;
    read_trajectory_metadata_from_conn(&conn)
}

/// Highest inclusive inherited step index across the fork rows of
/// `parent_references` (handles fork-of-fork chains). Returns `None` when the
/// table is missing or holds no valid fork reference.
fn read_fork_cutoff(conn: &Connection) -> Option<i64> {
    let mut stmt = conn.prepare("SELECT data FROM parent_references").ok()?;
    let rows = stmt.query_map([], |row| row.get::<_, Vec<u8>>(0)).ok()?;
    rows.flatten()
        .filter_map(|data| ParentReference::decode(data.as_slice()).ok())
        .filter(|pr| {
            matches!(
                pr.reference_type,
                TRAJECTORY_REFERENCE_FORK | TRAJECTORY_REFERENCE_SUBAGENT_FORK
            ) && pr.cutoff_step_idx >= 0
                && (!pr.trajectory_id.is_empty() || pr.cutoff_step_idx > 0)
        })
        .map(|pr| pr.cutoff_step_idx)
        .max()
}

impl TrajectoryMetadata {
    /// The workspace folder the session ran in.
    pub fn cwd(&self) -> Option<String> {
        self.workspace_uris
            .iter()
            .take(1)
            .chain(self.workspaces.as_ref().map(|w| &w.primary_uri))
            .find_map(|uri| file_uri_to_path(uri))
    }

    /// The conversation that launched this one, when it is a sub-agent's.
    pub fn parent(&self) -> Option<String> {
        let parent = self.parent_conversation_id.trim();
        crate::parsers::is_safe_subagent_id(parent).then(|| parent.to_string())
    }
}

/// 打开 CLI 的 `conversation_summaries.db`（表为 `conversation_summaries`，
/// 不存在轨迹库的 `steps` 表，不能复用 `try_open_trajectory`）。
pub fn open_summary_db(summary_db: &Path) -> Option<Connection> {
    if !summary_db.is_file() || std::fs::metadata(summary_db).ok()?.len() == 0 {
        return None;
    }
    try_open_summary_db(
        summary_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .or_else(|| {
        try_open_summary_db(
            summary_db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    })
}

pub fn try_open_summary_db(db_path: &Path, flags: OpenFlags) -> Option<Connection> {
    let conn = Connection::open_with_flags(db_path, flags).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(200));
    conn.prepare("SELECT 1 FROM conversation_summaries LIMIT 1")
        .ok()?;
    Some(conn)
}

/// What `list_conversations` reads from `conversation_summaries.db` up front,
/// over one connection, instead of opening it once per session.
#[derive(Default)]
pub struct SummaryIndex {
    /// Each session's primary workspace folder.
    pub cwds: HashMap<String, String>,
    /// Each session's own title ([`read_summary_title`]).
    pub titles: HashMap<String, String>,
}

/// 批量加载 `conversation_summaries.db` 中所有会话的首个工作区路径和标题，供
/// `list_conversations` 复用单次连接。两列分开查询：一列读不到不影响另一列。
pub fn load_summary_index(summary_db: &Path) -> SummaryIndex {
    let Some(conn) = open_summary_db(summary_db) else {
        return SummaryIndex::default();
    };
    SummaryIndex {
        cwds: load_summary_cwds(&conn),
        titles: load_summary_titles(&conn),
    }
}

pub fn load_summary_cwds(conn: &Connection) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, workspace_uris FROM conversation_summaries WHERE workspace_uris != ''",
    ) else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return map;
    };
    for (id, raw) in rows.flatten() {
        if let Some(path) = parse_primary_workspace_uri(&raw) {
            map.insert(id, path);
        }
    }
    map
}

/// The workspace the CLI session ran in, from `conversation_summaries`.
/// `workspace_uris` is a JSON array of `file://` URIs (the CLI's own
/// `session/list` reads the same column); the first entry is the session's
/// primary folder.
pub fn read_summary_cwd(summary_db: &Path, conversation_id: &str) -> Option<String> {
    let conn = open_summary_db(summary_db)?;
    let raw: String = conn
        .query_row(
            "SELECT workspace_uris FROM conversation_summaries WHERE conversation_id = ?1",
            [conversation_id],
            |row| row.get(0),
        )
        .ok()?;
    parse_primary_workspace_uri(&raw)
}

pub fn load_summary_titles(conn: &Connection) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(mut stmt) =
        conn.prepare("SELECT conversation_id, title FROM conversation_summaries WHERE title != ''")
    else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    }) else {
        return map;
    };
    for (id, raw) in rows.flatten() {
        if let Some(title) = summary_title(&raw) {
            map.insert(id, title);
        }
    }
    map
}

/// The title the CLI gave the session, from `conversation_summaries.title`:
/// the short name agy generates from the conversation (empty until it has
/// one). agy publishes the same string live as `session_info_update.title`,
/// which codeg writes to the row at once, so the history parser has to read
/// it too: titling the session by its first prompt instead had every detail
/// fetch write that prompt back over the generated name (issue #1375).
pub fn read_summary_title(summary_db: &Path, conversation_id: &str) -> Option<String> {
    let conn = open_summary_db(summary_db)?;
    let raw: String = conn
        .query_row(
            "SELECT title FROM conversation_summaries WHERE conversation_id = ?1",
            [conversation_id],
            |row| row.get(0),
        )
        .ok()?;
    summary_title(&raw)
}

/// `<cli>/conversation_summaries.db` beside the `<cli>/conversations/<id>.db`
/// transcript at `db_path`.
pub fn summary_db_beside(db_path: &Path) -> Option<PathBuf> {
    Some(db_path.parent()?.parent()?.join(SUMMARY_DB_NAME))
}

/// A stored title as codeg shows it: normalized the way the wire copy is
/// (`acp::session_title::wire_title`), so the two producers write one string.
pub fn summary_title(raw: &str) -> Option<String> {
    crate::acp::session_title::native_title_from_session_info(Some(raw))
}

pub fn parse_primary_workspace_uri(raw: &str) -> Option<String> {
    let uris: Vec<String> = serde_json::from_str(raw).ok()?;
    uris.into_iter().find_map(|uri| file_uri_to_path(&uri))
}

/// 将 CLI 记录的 `file://` URI（含 `file://localhost/...`、百分号编码、
/// Windows 盘符 `file:///C:/...`）转为本地文件系统路径。
pub fn file_uri_to_path(uri: &str) -> Option<String> {
    let parsed = url::Url::parse(uri).ok()?;
    if parsed.scheme() != "file" {
        return None;
    }
    parsed
        .to_file_path()
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------
// Projection
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
pub struct SessionParse {
    pub watermark: Option<u64>,
    pub turns: Vec<MessageTurn>,
    pub cwd: Option<String>,
    /// First user prompt, already truncated for use as the title when the CLI
    /// has not named the session ([`Self::agent_title`]).
    pub first_user_text: Option<String>,
    /// The CLI's own title for the session (`conversation_summaries.title`).
    pub agent_title: Option<String>,
    /// Latest `metadata.model_info` name.
    pub model: Option<String>,
    /// The latest single step's input side (`input + cache_read`) — the
    /// context-window occupancy. NOT the per-turn sum (see `get_conversation`).
    pub last_step_input_side: Option<u64>,
    pub first_ts: Option<DateTime<Utc>>,
    pub last_ts: Option<DateTime<Utc>>,
    /// User prompts + assistant text messages: the list view's activity count.
    pub message_count: u32,
    /// Spend no turn carries: `(when, usage)` — steps of a turn that rendered
    /// nothing, and a failing step's own call.
    pub spend_elsewhere: Vec<(Option<DateTime<Utc>>, TurnUsage)>,
    /// The conversation that launched this one, when it is a sub-agent's.
    pub parent_conversation_id: Option<String>,
    /// Every `invoke_subagent` call whose child is known, in launch order.
    pub subagent_launches: Vec<SubagentLaunch>,
    /// Every child conversation id launched by `invoke_subagent` or successful
    /// `swarm add` (including compacted `status = 5` steps without result text).
    pub launched_children: Vec<String>,
    /// Trimmed non-empty `response_id` values from billed steps in this session.
    pub seen_response_ids: HashSet<String>,
    /// The failure each failure line in [`Self::turns`] reports, classed
    /// ([`agy_failure`]), by the line's turn id.
    pub turn_failures: HashMap<String, Failure>,
    /// The rounds a cancelled step ended (a Stop, a dismissed question) with
    /// no reply after it, by the id of each round's last turn.
    pub cancelled_turns: HashSet<String>,
    /// Each time the agent was woken into a turn of its own, in order, also
    /// when the turn drew nothing or failed at once.
    pub wakes: Vec<WakeTurn>,
    /// The user turns that are a wake's own opener: a parent's task delivered
    /// to a child that had yielded. Their turn is the agent's, with no marker.
    pub woken_prompts: HashSet<String>,
}

/// A wake: the agent, having yielded, was woken by a message delivered to it
/// and ran a turn of its own.
#[derive(Clone, Debug)]
pub struct WakeTurn {
    /// The id of the event-only message that opens the turn of items
    /// (`agy-<idx>-wake`).
    pub opener: String,
    pub at: DateTime<Utc>,
    /// The turn the wake comes before: its round's first, or the next round's
    /// when its own drew nothing. `None` when no turn comes after it.
    pub before: Option<String>,
}

/// One `invoke_subagent` call and the child conversation it created.
#[derive(Clone, Debug)]
pub struct SubagentLaunch {
    pub call_id: String,
    pub child_id: String,
    pub type_name: Option<String>,
}

/// Accumulator for the assistant turn currently being built.
#[derive(Default)]
pub struct PendingAssistant {
    pub blocks: Vec<ContentBlock>,
    pub usage: TurnUsage,
    pub has_usage: bool,
    pub model: Option<String>,
    pub first_ts: Option<DateTime<Utc>>,
    pub last_ts: Option<DateTime<Utc>>,
    /// The `idx` of the last step that put something in this turn (a reply,
    /// a tool call or its result, a compaction). The finished turn's
    /// `agent_message_id` is `step-<idx>`, the id `agy acp` (1.5.28+) stamps
    /// on its message chunks and resolves a fork point by
    /// (`_meta.jetbrains.air.fork.messageId`): it forks after the turn that
    /// holds that step, so naming the bubble's last step keeps all of it.
    pub last_step_idx: Option<i64>,
}

impl PendingAssistant {
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// The usage of a turn being dropped for having nothing to show: its steps
    /// were billed all the same.
    pub fn unshown_spend(&self) -> Option<(Option<DateTime<Utc>>, TurnUsage)> {
        (self.is_empty() && self.has_usage)
            .then(|| (self.last_ts.or(self.first_ts), self.usage.clone()))
    }

    pub fn finish(&mut self, id: String, fallback_ts: DateTime<Utc>) -> MessageTurn {
        let timestamp = self.first_ts.unwrap_or(fallback_ts);
        MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id,
            role: TurnRole::Assistant,
            blocks: std::mem::take(&mut self.blocks),
            timestamp,
            usage: std::mem::take(&mut self.has_usage).then(|| std::mem::take(&mut self.usage)),
            duration_ms: None,
            model: self.model.take(),
            completed_at: self.last_ts,
            agent_message_id: self.last_step_idx.take().map(|idx| format!("step-{idx}")),
        }
    }
}

/// The `ChatToolCall` a tool step correlates by. `metadata.tool_call` is what
/// the planner announced; an MCP step also repeats it in its own body, which is
/// the fallback for steps the metadata does not carry it on. ONE definition,
/// used both by the projection loop and by the `resolved` sweep it depends on —
/// two walkers that disagreed would settle a call that does get answered.
pub fn correlating_call(step: &Step) -> Option<&ChatToolCall> {
    step.metadata
        .as_ref()
        .and_then(|m| m.tool_call.as_ref())
        .or_else(|| step.mcp_tool.as_ref().and_then(|t| t.tool_call.as_ref()))
}

/// The most of a saved prompt upload read back: agy's own limit for the media
/// one model request carried through 1.6.1. 1.6.2 raises that to 64 MiB on a
/// personal Google account, but codeg sends no image over 20 MiB.
const SAVED_UPLOAD_MAX_BYTES: u64 = 24 * 1024 * 1024;

/// A prompt image agy kept only as the file it saved (1.5.32+: `inline_data`
/// empty, `uri` naming `<cli>/brain/<conversation>/.user_uploaded/…`), read
/// back when `uri` is an absolute path to a non-empty file of at most
/// [`SAVED_UPLOAD_MAX_BYTES`]. Anything else is left out, as an image whose
/// bytes are gone.
fn read_saved_upload(media: &UserMedia) -> Option<Vec<u8>> {
    let path = Path::new(&media.uri);
    if !path.is_absolute() {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > SAVED_UPLOAD_MAX_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

/// Project steps read without their `idx` (a slice of a trajectory): the
/// turns name no step ([`MessageTurn::agent_message_id`] stays `None`).
pub fn project_steps(steps: &[Step]) -> SessionParse {
    project_steps_in(steps, None, None)
}

/// Project a trajectory into turns. `parent` is the conversation that launched
/// this one when it is a sub-agent's: the task that parent sent it (an
/// `agent_message` from the parent) is then the child's user turn.
/// `step_idx` is each step's `idx` (parallel to `steps`, as
/// [`TrajectorySteps::idx`]); with it every assistant turn is named by its
/// last step ([`PendingAssistant::last_step_idx`]).
pub fn project_steps_in(
    steps: &[Step],
    step_idx: Option<&[i64]>,
    parent: Option<&str>,
) -> SessionParse {
    let step_idx = step_idx.filter(|idx| idx.len() == steps.len());
    let mut parsed = SessionParse::default();
    let mut pending = PendingAssistant::default();
    // Every sub-agent this trajectory launched, by the `invoke_subagent` call
    // that launched it, and what each reported back. The launch settles at
    // once (the child runs on asynchronously) and its report arrives later as
    // an `agent_message` from the child — so the report has to be known when
    // the launch's result is projected, which is before the loop reaches it.
    let mut launches: HashMap<&str, &LaunchedSubagent> = HashMap::new();
    for step in steps {
        let Some(call) = correlating_call(step).filter(|call| {
            call.name == INVOKE_SUBAGENT_TOOL_NAME && !call.id.is_empty()
        }) else {
            continue;
        };
        if let Some(child) = step.launched_subagent() {
            launches.insert(call.id.as_str(), child);
        }
    }
    let mut reports: HashMap<&str, Vec<&str>> = HashMap::new();
    if !launches.is_empty() {
        let children: HashSet<&str> = launches
            .values()
            .map(|child| child.conversation_id.as_str())
            .collect();
        for (sender, body) in steps.iter().filter_map(Step::agent_message) {
            if children.contains(sender) {
                reports.entry(sender).or_default().push(body);
            }
        }
    }
    // The calls a `PreToolUse` hook rewrote before they ran, by id. The card
    // shows the call that ran, as the live one does, and the announcement that
    // builds it holds only what the model asked for.
    let rewritten: HashMap<&str, &ChatToolCall> = steps
        .iter()
        .filter_map(|step| step.metadata.as_ref()?.modified_tool_call.as_ref())
        .filter(|call| !call.id.is_empty())
        .map(|call| (call.id.as_str(), call))
        .collect();
    let call_card = |call: &ChatToolCall| {
        tool_use_block(rewritten.get(call.id.as_str()).copied().unwrap_or(call))
    };
    // Tool-call ids already announced by a `planner_response`, so a tool step
    // that repeats its own `metadata.tool_call` does not render a second card.
    let mut announced: std::collections::HashSet<String> = std::collections::HashSet::new();
    // Two facts about every correlated call id, gathered before projecting,
    // because the settling pass below has to know what the REST of the
    // trajectory says about a call it is looking at now:
    //
    //   `resolved` — some step renders a real result for this id, so the
    //     settling pass must stay out of the way. A `tool_call_proposal` and
    //     the execution it proposes share one id, and settling the proposal in
    //     place would give that one card two results.
    //   `failed_unresolved` — for the ids nothing answers, whether ANY of
    //     their steps failed. The single settling result is emitted at the
    //     first occurrence (so it stays adjacent to its call card), which on
    //     its own would report the status of whichever step came first.
    //
    // The predicate is `step_outcome` ITSELF rather than a cheaper mirror of
    // which arms it handles. A mirror is a second source of truth that drifts:
    // "the step has an `error` submessage" is not the same as "`step_outcome`
    // renders something", because an error carrying only fields this parser
    // does not model decodes to a present-but-blank `ErrorDetails` — which the
    // mirror counts as resolved and `step_outcome` does not, suppressing
    // exactly the settling result this sweep exists to emit.
    let mut resolved: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut failed_unresolved: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for step in steps {
        let Some(id) = correlating_call(step)
            .map(|call| call.id.as_str())
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if step_outcome(step).is_some() {
            resolved.insert(id);
        } else if step.status == STEP_STATUS_ERROR {
            failed_unresolved.insert(id);
        }
    }
    // Ids already given a settling result. Several steps can share one id and
    // all be unmodelled (a proposal and its choice, say); each would otherwise
    // append its own result, leaving one call card answered two or three times
    // — and, when their statuses differ, answered both ways.
    let mut settled: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut turn_index = 0_usize;
    let mut background_id = None;
    let mut yielded = false;
    // The round under way (from a prompt or a wake to the next): where its
    // turns begin in `parsed.turns`, and whether a cancelled step ended it.
    let mut round_begin = 0_usize;
    let mut round_cancelled = false;
    // The marker that opens the round when it is a wake's: a round that drew
    // nothing is marked cancelled by it.
    let mut round_wake: Option<String> = None;
    // Each wake: where in `parsed.turns` its round begins, its opener's id
    // and clock (see `SessionParse::wakes`).
    let mut wakes: Vec<(usize, String, DateTime<Utc>)> = Vec::new();

    for (idx, step) in steps.iter().enumerate() {
        let ts = step
            .metadata
            .as_ref()
            .and_then(|m| m.created_at.as_ref())
            .and_then(Timestamp::to_utc);
        if let Some(ts) = ts {
            parsed.first_ts.get_or_insert(ts);
            parsed.last_ts = Some(ts);
        }

        // FLUSH BEFORE ABSORBING. A user step closes the assistant turn before
        // it, so none of this step's clocks may reach that turn: folding the
        // next prompt's timestamp into it would set `completed_at` to whenever
        // the user came back, and `backfill_turn_durations` would then report
        // the idle gap — possibly hours — as the response's duration.
        let wake = step
            .delivered_message()
            .filter(|msg| msg.priority == 3 && yielded && !msg.id.is_empty());
        // A sub-agent's task, sent by the conversation that launched it: in the
        // child's own transcript that is what the user turn is for.
        let parent_task = parent.and_then(|parent| {
            step.agent_message()
                .filter(|(sender, _)| *sender == parent)
                .map(|(_, body)| body)
        });
        if step.user_input.is_some() || wake.is_some() || parent_task.is_some() {
            if !pending.is_empty() {
                let fallback = pending.last_ts.or(ts).unwrap_or_else(Utc::now);
                let id = background_id
                    .take()
                    .unwrap_or_else(|| format!("agy-{turn_index}"));
                parsed.turns.push(pending.finish(id, fallback));
                turn_index += 1;
            }
            parsed.spend_elsewhere.extend(pending.unshown_spend());
            pending = PendingAssistant::default();
            background_id = wake.map(|msg| format!("agy-bg-{}", msg.id));
            yielded = false;
            if round_cancelled {
                note_cancelled_round(&mut parsed, round_begin, round_wake.as_deref());
            }
            round_begin = parsed.turns.len();
            round_cancelled = false;
            round_wake = None;
            // A wake that delivers a prompt (a parent's task to a child that
            // had yielded) is opened by that prompt's own turn, below.
            if wake.is_some() && step.user_input.is_none() && parent_task.is_none() {
                let opener = format!("agy-{idx}-wake");
                wakes.push((
                    round_begin,
                    opener.clone(),
                    ts.or(parsed.last_ts).unwrap_or_default(),
                ));
                round_wake = Some(opener);
            }
        }
        if step.user_input.is_some() || parent_task.is_some() {
            let mut blocks = Vec::new();
            if let Some(user_input) = step.user_input.as_ref() {
                if let Some(text) = user_input_text(user_input) {
                    parsed
                        .first_user_text
                        .get_or_insert_with(|| title_from_user_text(&text));
                    blocks.push(ContentBlock::Text {
                        text: truncate_str(&text, TEXT_CAP),
                    });
                }
                for image in &user_input.media {
                    if image.mime_type.starts_with("image/") && !image.data.is_empty() {
                        blocks.push(ContentBlock::Image {
                            data: base64::engine::general_purpose::STANDARD.encode(&image.data),
                            mime_type: image.mime_type.clone(),
                            uri: None,
                        });
                    }
                }
            } else if let Some(task) = parent_task {
                parsed
                    .first_user_text
                    .get_or_insert_with(|| title_from_user_text(task));
                blocks.push(ContentBlock::Text {
                    text: truncate_str(task, TEXT_CAP),
                });
            }
            if blocks.is_empty() {
                if wake.is_some() {
                    let opener = format!("agy-{idx}-wake");
                    wakes.push((
                        round_begin,
                        opener.clone(),
                        ts.or(parsed.last_ts).unwrap_or_default(),
                    ));
                    round_wake = Some(opener);
                }
                continue;
            }
            if wake.is_some() {
                parsed.woken_prompts.insert(format!("agy-{idx}-user"));
            }
            parsed.turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: format!("agy-{idx}-user"),
                role: TurnRole::User,
                blocks,
                timestamp: ts.unwrap_or_else(Utc::now),
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: None,
            agent_message_id: None,
            });
            parsed.message_count = parsed.message_count.saturating_add(1);
            continue;
        }

        // A cancelled step (a Stop, a dismissed question) ends the round,
        // unless the model is seen going on after it.
        if step.status == STEP_STATUS_CANCELED {
            round_cancelled = true;
        }

        // A failure that ended the turn closes the round as its failure line
        // (`turn_error_message`), never as a reply or a tool result: it is the
        // server's account, not the model's words, and nothing was called.
        // The work before it stays its own assistant turn.
        if let Some(failure) = step.turn_failure() {
            // What the failing call itself cost, should the step report it.
            if let Some(usage) = step.metadata.as_ref().and_then(|m| m.model_usage.as_ref()) {
                if is_nonzero_usage(usage) {
                    if let Some(rid) = non_empty_response_id(usage) {
                        parsed.seen_response_ids.insert(rid);
                    }
                }
                parsed.spend_elsewhere.push((ts, usage_from_proto(usage)));
            }
            if let Some(unshown) = pending.unshown_spend() {
                parsed.spend_elsewhere.push(unshown);
                pending = PendingAssistant::default();
            }
            if !pending.is_empty() {
                let fallback = pending.last_ts.or(ts).unwrap_or_else(Utc::now);
                let id = background_id
                    .take()
                    .unwrap_or_else(|| format!("agy-{turn_index}"));
                parsed.turns.push(pending.finish(id, fallback));
                turn_index += 1;
                pending = PendingAssistant::default();
            }
            if let Some(line) = crate::parsers::turn_error_message(
                format!("agy-{idx}-error"),
                &failure.text,
                ts.unwrap_or_else(Utc::now),
            ) {
                let raw = step
                    .error_message
                    .as_ref()
                    .and_then(|message| message.error.as_ref())
                    .and_then(ErrorDetails::raw_error);
                parsed
                    .turn_failures
                    .insert(line.id.clone(), agy_failure(&failure, raw));
                parsed.turns.push(MessageTurn {
                    send_id: None,
                    extension_appended: Vec::new(),
                    id: line.id,
                    role: TurnRole::System,
                    blocks: line.content,
                    timestamp: line.timestamp,
                    usage: None,
                    duration_ms: None,
                    model: None,
                    completed_at: line.completed_at,
                    agent_message_id: None,
                });
            }
            continue;
        }

        if let Some(model) = step
            .metadata
            .as_ref()
            .and_then(|m| m.model_info.as_ref())
            .and_then(display_model_name)
        {
            if pending.model.is_none() {
                pending.model = Some(model.clone());
            }
            parsed.model = Some(model);
        }

        if let Some(usage) = step.metadata.as_ref().and_then(|m| m.model_usage.as_ref()) {
            if is_nonzero_usage(usage) {
                if let Some(rid) = non_empty_response_id(usage) {
                    parsed.seen_response_ids.insert(rid);
                }
            }
            // Per-step usage SUMS into the turn (cost accounting) while the
            // window gauge tracks only the latest step's input side.
            pending.usage.input_tokens = pending.usage.input_tokens.saturating_add(usage.input_tokens);
            pending.usage.output_tokens = pending
                .usage
                .output_tokens
                .saturating_add(usage.output_tokens);
            pending.usage.cache_read_input_tokens = pending
                .usage
                .cache_read_input_tokens
                .saturating_add(usage.cache_read_tokens);
            pending.usage.cache_creation_input_tokens = pending
                .usage
                .cache_creation_input_tokens
                .saturating_add(usage.cache_write_tokens);
            pending.has_usage = true;
            let input_side = usage.input_tokens.saturating_add(usage.cache_read_tokens);
            if input_side > 0 {
                parsed.last_step_input_side = Some(input_side);
            }
        }

        if let Some(ts) = ts {
            pending.first_ts.get_or_insert(ts);
        }
        // The turn finishes when its LAST step did, which the harness records
        // separately from when that step was created — a long-running command
        // can put minutes between the two. `completed_at` when present, else
        // the step's own clock.
        if let Some(done) = step
            .metadata
            .as_ref()
            .and_then(|m| m.completed_at.as_ref())
            .and_then(Timestamp::to_utc)
            .or(ts)
        {
            pending.last_ts = Some(done);
            // A step that outlived its creation also extends the session.
            parsed.last_ts = Some(match parsed.last_ts {
                Some(previous) if previous > done => previous,
                _ => done,
            });
        }

        let db_idx = step_idx.map(|indices| indices[idx]);
        if let Some(planner) = step.planner_response.as_ref() {
            pending.last_step_idx = db_idx.or(pending.last_step_idx);
            yielded = step.final_answer();
            if step.status != STEP_STATUS_CANCELED
                && (!planner.response.trim().is_empty() || !planner.tool_calls.is_empty())
            {
                round_cancelled = false;
            }
            if !planner.thinking.trim().is_empty() {
                pending.blocks.push(ContentBlock::Thinking {
                    text: truncate_str(&planner.thinking, TEXT_CAP),
                });
            }
            if !planner.response.trim().is_empty() {
                pending.blocks.push(ContentBlock::Text {
                    text: truncate_str(&planner.response, TEXT_CAP),
                });
                parsed.message_count = parsed.message_count.saturating_add(1);
            }
            for call in &planner.tool_calls {
                announced.insert(call.id.clone());
                pending.blocks.push(call_card(call));
            }
            continue;
        }

        // A compaction (`/compact`) closes nothing and says nothing; it is
        // shown as the shared compaction card, in the turn that made it.
        if step.compacted() {
            pending.last_step_idx = db_idx.or(pending.last_step_idx);
            pending
                .blocks
                .extend(compaction_blocks(format!("agy-{idx}-compaction")));
            continue;
        }

        // An error agy retried past by itself: nothing was called, and nothing
        // of it reaches the live reply either.
        if step.error_message.as_ref().is_some_and(ErrorMessageStep::retried)
            && correlating_call(step).is_none()
        {
            continue;
        }

        // Collect launched children (`invoke_subagent` and `swarm add`) BEFORE
        // `step_outcome(step)` so compacted `status = 5` steps whose result
        // text was cleared still keep their descendant edges.
        step_launched_children(step, &mut parsed.launched_children);

        // Everything else is a tool execution. `metadata.tool_call` is the
        // correlation key the planner announced; when it was NOT announced
        // (a server-injected step, or a flow that skips the announcement)
        // synthesize the call card too, or the result would render orphaned.
        let call = correlating_call(step);
        let Some(outcome) = step_outcome(step) else {
            // No recognized body and no error: a bookkeeping step
            // (checkpoints, task boundaries, …) with nothing to render — unless
            // it carries a tool call, in which case it IS a tool execution this
            // parser does not model.
            let Some(call) = call else { continue };
            pending.last_step_idx = db_idx.or(pending.last_step_idx);
            if announced.insert(call.id.clone()) {
                pending.blocks.push(call_card(call));
            }
            // Such a call must still SETTLE. A `ToolUse` with no matching
            // `ToolResult` adapts to `input-available`, which renders as a
            // spinner — and nothing will ever finish it, because a persisted
            // transcript has no live channel behind it. An empty result reads
            // as "no detail we could decode"; a spinner reads as "still
            // running", which is never true of a step already on disk.
            if !call.id.is_empty()
                && !resolved.contains(call.id.as_str())
                && settled.insert(call.id.clone())
            {
                pending.blocks.push(ContentBlock::ToolResult {
                    tool_use_id: Some(call.id.clone()),
                    output_preview: None,
                    is_error: failed_unresolved.contains(call.id.as_str()),
                    agent_stats: None,
                    images: Vec::new(),
                    exit_code: None,
                });
            }
            continue;
        };

        pending.last_step_idx = db_idx.or(pending.last_step_idx);
        if let Some(call) = call {
            if announced.insert(call.id.clone()) {
                pending.blocks.push(call_card(call));
            }
        }
        // A sub-agent launch: the card names the child it created (so it can
        // open the child's transcript) and reads as the child's lifecycle —
        // settled with what it reported, or still pending — not as the
        // harness's "Created the following subagent: {…}" receipt.
        let launch = call
            .and_then(|call| launches.get(call.id.as_str()).map(|child| (call, *child)));
        let output = match launch {
            Some((call, child)) => {
                // The launch's card is normally in this turn; a user prompt or a
                // wake-up between the announcement and its result leaves it in
                // an earlier one.
                if !stamp_subagent_meta(&mut pending.blocks, &call.id, &child.conversation_id) {
                    for turn in parsed.turns.iter_mut().rev() {
                        if stamp_subagent_meta(&mut turn.blocks, &call.id, &child.conversation_id) {
                            break;
                        }
                    }
                }
                parsed.subagent_launches.push(SubagentLaunch {
                    call_id: call.id.clone(),
                    child_id: child.conversation_id.clone(),
                    type_name: Some(child.type_name.trim().to_string())
                        .filter(|name| !name.is_empty()),
                });
                let report = reports
                    .get(child.conversation_id.as_str())
                    .and_then(|bodies| subagent_report(bodies.iter().copied()));
                Some(subagent_lifecycle_marker(
                    &child.conversation_id,
                    report.as_deref(),
                ))
            }
            None => outcome.output,
        };
        pending.blocks.push(ContentBlock::ToolResult {
            tool_use_id: call.map(|c| c.id.clone()).filter(|id| !id.is_empty()),
            output_preview: output,
            is_error: outcome.is_error,
            agent_stats: None,
            images: Vec::new(),
            // A proto3 int: a run that exited 0 leaves it off the wire, which
            // decodes to the same 0.
            exit_code: step.exit_code(),
        });
    }

    parsed.spend_elsewhere.extend(pending.unshown_spend());
    if !pending.is_empty() {
        let fallback = parsed.last_ts.unwrap_or_else(Utc::now);
        let turn = pending.finish(
            background_id.unwrap_or_else(|| format!("agy-{turn_index}")),
            fallback,
        );
        parsed.turns.push(turn);
    }
    if round_cancelled {
        note_cancelled_round(&mut parsed, round_begin, round_wake.as_deref());
    }
    parsed.wakes = wakes
        .into_iter()
        .map(|(at, opener, clock)| WakeTurn {
            opener,
            at: clock,
            before: parsed.turns.get(at).map(|turn| turn.id.clone()),
        })
        .collect();

    parsed
}

/// Mark the round whose turns begin at `round_begin` cancelled, by its last
/// turn ([`SessionParse::cancelled_turns`]); a wake's round that drew nothing,
/// by the `wake` marker that opens it. Any other round that drew nothing has
/// nothing to mark.
fn note_cancelled_round(parsed: &mut SessionParse, round_begin: usize, wake: Option<&str>) {
    let last = parsed
        .turns
        .get(round_begin..)
        .and_then(<[MessageTurn]>::last)
        .map(|turn| turn.id.as_str())
        .or(wake)
        .map(str::to_string);
    if let Some(last) = last {
        parsed.cancelled_turns.insert(last);
    }
}

/// The context window Antigravity serves a model with, for the HISTORY gauge.
///
/// The window is Antigravity's, not the model vendor's: `agy acp` (1.5.19)
/// sends `usage_update {used: 0, size}` on `session/new` and after every model
/// switch, and reports 250000 for both Claude models (Opus 4.6 Thinking,
/// Sonnet 4.6 Thinking) and 131072 for GPT-OSS 120B. Both differ from the
/// generic table (200K Claude, nothing for GPT-OSS), so a reopened session
/// would show a different window than the live one. Gemini's 1048576 already
/// matches the generic table. Matched on the lowercased prefix, because the
/// trajectory may name the model by its id (`claude-opus-4-6-thinking`) or by
/// its display name (`Claude Opus 4.6 (Thinking)`).
pub fn agy_context_window(model: Option<&str>) -> Option<u64> {
    let normalized = model?.trim().to_ascii_lowercase();
    if normalized.starts_with("claude") {
        return Some(250_000);
    }
    if normalized.starts_with("gpt-oss") {
        return Some(131_072);
    }
    infer_context_window_max_tokens(model)
}

pub fn display_model_name(info: &ModelInfo) -> Option<String> {
    [&info.model_name, &info.display_name]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
}

/// The sentinel name the SDK gives EVERY MCP call — the real tool identity
/// lives inside the arguments envelope, not in the call's `name`. Mirrors
/// `acp_server/tools.py::MCP_DISPATCH_TOOL_NAME`.
pub const MCP_DISPATCH_TOOL_NAME: &str = "call_mcp_tool";

/// Keys the server scans, in order, for a human sentence describing an MCP call
/// (`unwrap_mcp_tool_call`'s `prompt_keys`).
pub const MCP_PROMPT_KEYS: [&str; 5] = [
    "prompt",
    "Description",
    "description",
    "toolAction",
    "toolSummary",
];

/// Re-present an MCP dispatch the way the LIVE ACP stream already does.
///
/// Every MCP call reaches the trajectory as the SDK's PascalCase envelope —
/// `{"ServerName": …, "ToolName": …, "Arguments": {…}}` — under the sentinel
/// name `call_mcp_tool`, on BOTH the planner's announcement and the executing
/// step. Projected verbatim, every MCP call in a session is named
/// "call_mcp_tool" and its real identity is buried in a JSON blob, so none of
/// codeg's MCP-aware cards (delegation, ask-question, the workbench
/// companions) can match it.
///
/// The server does not ship that shape to ACP clients either:
/// `tools.py::unwrap_mcp_tool_call` rewrites it to `<server>_<tool>` with
/// `{"arguments": {…}}` before it goes on the wire. This is the same rewrite,
/// so the historical and live views resolve to the same tool. 1.2 also copies
/// the arguments onto the top level and moves the sentence into `_meta`; the
/// live path folds that back into this shape
/// (`acp::connection::fold_antigravity_mcp_raw_input`) rather than this one
/// doubling every input against `TOOL_INPUT_CAP`.
///
/// `None` means "not an MCP envelope" — every native tool, plus any envelope
/// missing `ToolName` or whose `Arguments` is not an object, which is exactly
/// upstream's own no-op condition.
pub fn unwrap_mcp_dispatch(call: &ChatToolCall) -> Option<(String, String)> {
    let parsed: serde_json::Value = serde_json::from_str(call.arguments_json.trim()).ok()?;
    let envelope = parsed.as_object()?;
    // Upstream's guard is `if not mcp_tool`, which a whitespace-only string
    // passes — it would then name the tool `<server>_   `. Deliberately
    // stricter: a blank name is treated as no name at all, leaving the call
    // untouched rather than renaming it to whitespace.
    let mcp_tool = envelope.get("ToolName")?.as_str()?.trim();
    if mcp_tool.is_empty() {
        return None;
    }
    let arguments = envelope.get("Arguments")?.as_object()?;

    // An already-resolved name is kept; the sentinel (and an empty name) is
    // replaced by the MCP tool's own.
    let mut display = call.name.trim().to_string();
    if display.is_empty() || display == MCP_DISPATCH_TOOL_NAME {
        display = mcp_tool.to_string();
    }
    if let Some(server) = envelope.get("ServerName").and_then(|v| v.as_str()) {
        let server = server.trim();
        if !server.is_empty() {
            display = format!("{server}_{display}");
        }
    }

    let mut input = serde_json::Map::new();
    input.insert(
        String::from("arguments"),
        serde_json::Value::Object(arguments.clone()),
    );
    // Upstream's `get_first_present` returns the first key present with a
    // NON-NULL value, and the caller only then rejects a blank one and moves to
    // the next MAP — not to the next key. Same here, so the same sentence is
    // chosen: `null` is skipped like an absent key, but a present blank one
    // ends the scan of that map.
    let prompt = [envelope, arguments].into_iter().find_map(|map| {
        let present = MCP_PROMPT_KEYS
            .iter()
            .filter_map(|key| map.get(*key))
            .find(|value| !value.is_null())?;
        let text = present.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_string())
    });
    if let Some(prompt) = prompt {
        input.insert(String::from("prompt"), serde_json::Value::String(prompt));
    }

    let text = serde_json::Value::Object(input.clone()).to_string();
    if text.chars().count() <= TOOL_INPUT_CAP {
        return Some((display, text));
    }
    // `prompt` is a display convenience, and when it was read from INSIDE
    // `arguments` it is a verbatim copy of a value already in the payload — so
    // a long one can push an envelope that used to fit over the cap and get
    // `truncate_str` to cut the JSON mid-string, leaving every card unable to
    // parse arguments it could read before this rewrite. Drop the derived copy
    // first; only the irreducible `arguments` are then subject to the cap, the
    // same as the raw envelope was.
    input.remove("prompt");
    Some((display, serde_json::Value::Object(input).to_string()))
}

/// Antigravity's native sub-agent launcher.
pub const INVOKE_SUBAGENT_TOOL_NAME: &str = "invoke_subagent";

/// Antigravity's swarm worker launcher (`action == "add"`).
pub const SWARM_TOOL_NAME: &str = "swarm";

#[derive(serde::Deserialize)]
struct SwarmCallAction {
    action: Option<String>,
}

fn usage_from_proto(usage: &ModelUsageStats) -> TurnUsage {
    TurnUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_creation_input_tokens: usage.cache_write_tokens,
        cache_read_input_tokens: usage.cache_read_tokens,
    }
}

fn is_nonzero_usage(usage: &ModelUsageStats) -> bool {
    usage.input_tokens > 0
        || usage.output_tokens > 0
        || usage.cache_write_tokens > 0
        || usage.cache_read_tokens > 0
}

fn non_empty_response_id(usage: &ModelUsageStats) -> Option<String> {
    let rid = usage.response_id.trim();
    (!rid.is_empty()).then(|| rid.to_string())
}

/// Collect child conversation ids launched by `step` (`invoke_subagent` or
/// successful `swarm add`). Failed steps (`STEP_STATUS_ERROR`) are ignored.
fn step_launched_children(step: &Step, out: &mut Vec<String>) {
    if step.status == STEP_STATUS_ERROR {
        return;
    }
    let Some(call) = correlating_call(step) else {
        return;
    };
    if call.name == INVOKE_SUBAGENT_TOOL_NAME {
        if let Some(child) = step.launched_subagent() {
            out.push(child.conversation_id.clone());
        }
        return;
    }
    if call.name == SWARM_TOOL_NAME {
        let Some(workers) = step
            .generic_result()
            .and_then(|r| r.render.as_ref())
            .and_then(|r| r.details.as_ref())
            .map(|d| d.swarm_workers.as_slice())
            .filter(|w| !w.is_empty())
        else {
            return;
        };
        let Ok(parsed) = serde_json::from_str::<SwarmCallAction>(&call.arguments_json) else {
            return;
        };
        if parsed.action.as_deref() != Some("add") {
            return;
        }
        for worker in workers {
            if crate::parsers::is_safe_subagent_id(&worker.conversation_id) {
                out.push(worker.conversation_id.clone());
            }
        }
    }
}

/// The opening of agy's launch receipt (`Created the following subagent:\n{…}`,
/// once its clock lines are off). The live path gives a launch this as its
/// output — agy sends none — and the Agent card reads it, like Claude Code's
/// "Async agent launched successfully", as a sub-agent running in the
/// background (`isAsyncLaunchAckText`, `src/lib/background-agent.ts`).
pub const SUBAGENT_LAUNCH_ACK: &str = "Created the following subagent:";

/// The tool name a sub-agent launch is shown under — the name every Agent card
/// path (`tool-call-normalization`, the activity timeline, the background-task
/// lookup) already keys on, as the Grok and OpenCode parsers rename theirs.
pub const SUBAGENT_DISPLAY_TOOL_NAME: &str = "Agent";

/// `ToolUse.meta` key naming the child conversation an `invoke_subagent` call
/// created: `{"antigravitySubagent": {"childSessionId": "<id>"}}`. The Agent
/// card opens that conversation's transcript from it
/// (`use-agent-call-model.ts::parseChildSessionId`); the live path stamps the
/// same key (`acp::connection`).
pub const SUBAGENT_META_KEY: &str = "antigravitySubagent";

/// The `meta` value for [`SUBAGENT_META_KEY`].
pub fn subagent_meta(child_id: &str) -> serde_json::Value {
    serde_json::json!({ "childSessionId": child_id })
}

/// A sub-agent launch's card output: the background-task lifecycle marker the
/// Agent card reads (`parseBackgroundTaskMarker`, `src/lib/background-agent.ts`)
/// — settled with the child's report once it has sent one, "launched · result
/// pending" before. The launch itself settles at once while the child runs on,
/// so a launch is exactly what the marker describes: an asynchronous sub-agent
/// with a lifecycle of its own. The live watcher
/// (`background::Reader`) settles the same card with the same report, so a card
/// flipped live and one re-read from disk agree.
pub fn subagent_lifecycle_marker(child_id: &str, report: Option<&str>) -> String {
    let payload = serde_json::json!({
        "task_id": child_id,
        "status": report.map(|_| "completed"),
        "summary": serde_json::Value::Null,
        "result": report,
    });
    format!("{}{payload}", crate::parsers::claude::BACKGROUND_TASK_MARKER)
}

/// What a child reported, as its launch card shows it: every message it sent
/// the parent, in order, capped like any tool output.
pub fn subagent_report<'a>(bodies: impl IntoIterator<Item = &'a str>) -> Option<String> {
    non_empty_capped(bodies.into_iter().collect::<Vec<_>>().join("\n\n---\n\n"))
}

/// `invoke_subagent`'s PascalCase arguments in the keys the Agent card reads:
/// `TypeName` (the sub-agent definition, e.g. `research`) is its type, `Role`
/// (a short title the model gives it) its description, `Prompt` its task.
/// `Model` is kept as the card's model chip. `None` for anything that is not
/// that shape, so an unrelated tool is never reshaped.
pub fn canonical_subagent_input(
    input: &serde_json::Value,
) -> Option<serde_json::Value> {
    let object = input.as_object()?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let prompt = text("Prompt");
    let type_name = text("TypeName");
    if prompt.is_none() && type_name.is_none() {
        return None;
    }
    let mut canonical = serde_json::Map::new();
    for (key, value) in [
        ("description", text("Role")),
        ("prompt", prompt),
        ("subagent_type", type_name),
        ("model", text("Model")),
    ] {
        if let Some(value) = value {
            canonical.insert(key.to_string(), serde_json::Value::String(value.to_string()));
        }
    }
    Some(serde_json::Value::Object(canonical))
}

/// agy's native file tools in the keys the Read / Write / Edit cards read.
///
/// agy (1.5.20) names their arguments in PascalCase — `read_file {Path,
/// StartLine, EndLine}`, `write_file {Path, Content}`, `edit_file {Path,
/// Target, Replacement}` — on the wire and in the trajectory alike, so neither
/// path showed the file, the written content or the diff. Keys this does not
/// know are kept as they are. `None` for every other tool (and for an input
/// without a `Path`), which is left untouched.
///
/// 1.5.22 added a multi-site form, `edit_file {Path, Edits: [{Target,
/// Replacement}, …]}`. Its replacements become one `old_string` /
/// `new_string` pair, joined with the line live diffs put between two hunks
/// of one file (`acp::connection::HUNK_SEPARATOR`), so the Edit card draws
/// every replacement with the elision marked between them.
pub fn canonical_file_tool_input(
    name: &str,
    input: &serde_json::Value,
) -> Option<serde_json::Value> {
    let renames: &[(&str, &str)] = match name {
        "read_file" => &[("Path", "file_path")],
        "write_file" => &[("Path", "file_path"), ("Content", "content")],
        "edit_file" => &[
            ("Path", "file_path"),
            ("Target", "old_string"),
            ("Replacement", "new_string"),
            ("ReplaceAll", "replace_all"),
        ],
        _ => return None,
    };
    let object = input.as_object()?;
    object.get("Path")?.as_str()?;
    let mut canonical = serde_json::Map::new();
    for (key, value) in object {
        let key = renames
            .iter()
            .find(|(from, _)| from == key)
            .map_or(key.as_str(), |(_, to)| to);
        canonical.insert(key.to_string(), value.clone());
    }
    // A ranged read in the Read card's terms: `offset` is the first line
    // (1-based, as `StartLine` is), `limit` how many lines from it.
    if name == "read_file" {
        let line = |key: &str| object.get(key).and_then(serde_json::Value::as_u64);
        if let Some(start) = line("StartLine") {
            canonical.insert("offset".into(), start.into());
            if let Some(end) = line("EndLine").filter(|end| *end >= start) {
                canonical.insert("limit".into(), (end - start + 1).into());
            }
        }
    }
    if name == "edit_file" && !canonical.contains_key("old_string") {
        if let Some((old, new)) = object.get("Edits").and_then(joined_edit_hunks) {
            canonical.remove("Edits");
            canonical.insert("old_string".into(), old.into());
            canonical.insert("new_string".into(), new.into());
        }
    }
    Some(serde_json::Value::Object(canonical))
}

/// `edit_file`'s `Edits` as one old/new pair (see
/// [`canonical_file_tool_input`]). `None` unless it is a non-empty list whose
/// every entry has a string `Target` and `Replacement`.
pub fn joined_edit_hunks(edits: &serde_json::Value) -> Option<(String, String)> {
    let hunks = edits.as_array().filter(|hunks| !hunks.is_empty())?;
    let (mut old, mut new) = (String::new(), String::new());
    for (i, hunk) in hunks.iter().enumerate() {
        let target = hunk.get("Target")?.as_str()?;
        let replacement = hunk.get("Replacement")?.as_str()?;
        if i > 0 {
            for side in [&mut old, &mut new] {
                if !side.ends_with('\n') {
                    side.push('\n');
                }
                side.push_str(crate::acp::connection::HUNK_SEPARATOR);
                side.push('\n');
            }
        }
        old.push_str(target);
        new.push_str(replacement);
    }
    Some((old, new))
}

/// Name the child on the launch's `ToolUse`, wherever in `blocks` it is.
/// `false` when the launch's card is not among them.
pub fn stamp_subagent_meta(blocks: &mut [ContentBlock], call_id: &str, child_id: &str) -> bool {
    for block in blocks.iter_mut().rev() {
        if let ContentBlock::ToolUse {
            tool_use_id: Some(id),
            meta,
            ..
        } = block
        {
            if id == call_id {
                let mut object = match meta.take() {
                    Some(serde_json::Value::Object(object)) => object,
                    _ => serde_json::Map::new(),
                };
                object.insert(SUBAGENT_META_KEY.to_string(), subagent_meta(child_id));
                *meta = Some(serde_json::Value::Object(object));
                return true;
            }
        }
    }
    false
}

pub fn tool_use_block(call: &ChatToolCall) -> ContentBlock {
    let raw_input =
        || (!call.arguments_json.trim().is_empty()).then(|| call.arguments_json.clone());
    let parsed_input = || serde_json::from_str::<serde_json::Value>(call.arguments_json.trim()).ok();
    let (name, input) = if call.name == INVOKE_SUBAGENT_TOOL_NAME {
        // The card is the Agent card whatever the arguments hold — as live,
        // where the name alone decides — with the raw ones kept when they are
        // not the shape the card's keys come from.
        (
            SUBAGENT_DISPLAY_TOOL_NAME.to_string(),
            parsed_input()
                .as_ref()
                .and_then(canonical_subagent_input)
                .map(|input| input.to_string())
                .or_else(raw_input),
        )
    } else if let Some((name, input)) = unwrap_mcp_dispatch(call) {
        (name, Some(input))
    } else {
        (
            call.name.clone(),
            parsed_input()
                .and_then(|input| canonical_file_tool_input(&call.name, &input))
                .map(|input| input.to_string())
                .or_else(raw_input),
        )
    };
    ContentBlock::ToolUse {
        tool_use_id: (!call.id.is_empty()).then(|| call.id.clone()),
        tool_name: if name.is_empty() {
            String::from("tool")
        } else {
            name
        },
        input_preview: input.map(|text| truncate_str(&text, TOOL_INPUT_CAP)),
        status: None,
        meta: None,
    }
}

pub fn user_input_text(input: &UserInput) -> Option<String> {
    // A reference this parser has no words for (the CLI's own prompts can hold
    // many kinds): only the spelled-out prompt still names it.
    let unread = input.items.iter().any(|chunk| {
        chunk
            .item
            .as_ref()
            .is_some_and(|item| *item == ContextScopeItem::default())
    });
    let items = prompt_items_text(&input.items);
    let (first, second) = if unread {
        (&input.user_response, &items)
    } else {
        (&items, &input.user_response)
    };
    let text = [&input.query, first, second]
        .into_iter()
        .find(|text| !text.trim().is_empty())?;
    // codeg's own continue after a transient failure: the failure line before
    // it already tells the story, and the user never typed it.
    (text.trim() != TRANSIENT_FAILURE_CONTINUE_PROMPT).then(|| text.clone())
}

/// A structured prompt's `items` as the text the user sent. Text chunks are
/// contiguous slices of one prompt, so they join without a separator; a slash
/// command goes back in as `/name`, and a file reference as the attachment
/// link the live prompt shows (`crate::acp::types::attachment_marker`), set
/// apart from the words around it.
///
/// `user_response` spells the whole prompt out too, but writes a file as
/// `@[/path]` and, through 1.6.1, repeats a command typed after the start of
/// the prompt at its end: those versions left the command in the text as well
/// (`[do it /plan][/plan]`, where 1.6.2 stores `[do it ][/plan]`). That repeat
/// is dropped here.
fn prompt_items_text(items: &[TextOrScopeItem]) -> String {
    let mut text = String::new();
    let mut after_file = false;
    for chunk in items {
        let item = chunk.item.as_ref();
        if let Some(uri) = item
            .and_then(|item| item.file.as_ref().or(item.directory.as_ref()))
            .map(|path| path.absolute_uri.as_str())
            .filter(|uri| !uri.is_empty())
        {
            if text.ends_with(|c: char| !c.is_whitespace()) {
                text.push(' ');
            }
            text.push_str(&crate::acp::types::attachment_marker(
                &crate::acp::types::attachment_display_name(uri),
                uri,
            ));
            after_file = true;
            continue;
        }
        let command = item
            .and_then(|item| item.slash_command.as_ref()?.info.as_ref())
            .map(|info| format!("/{}", info.name.trim_start_matches('/')))
            .filter(|command| command.len() > 1);
        let piece = match &command {
            // A command starts a block or follows whitespace, so one glued to
            // text that already holds it is the old repeat.
            Some(command)
                if text.ends_with(|c: char| !c.is_whitespace())
                    && text.split_whitespace().any(|word| word == command) =>
            {
                continue
            }
            Some(command) => command.as_str(),
            None => chunk.text.as_str(),
        };
        if piece.is_empty() {
            continue;
        }
        if after_file && !piece.starts_with(char::is_whitespace) {
            text.push(' ');
        }
        after_file = false;
        text.push_str(piece);
    }
    text
}

pub struct StepOutcome {
    pub output: Option<String>,
    pub is_error: bool,
}

/// Render one tool step's result, or `None` when the step carries no body this
/// parser understands and no error worth showing.
pub fn step_outcome(step: &Step) -> Option<StepOutcome> {
    let status_error = step.status == STEP_STATUS_ERROR;
    let step_error = step.error.as_ref().and_then(ErrorDetails::best_message);

    // An ask's answers are read from their typed form below, not from the
    // generic arm's text.
    if let Some(result) = step
        .generic_result()
        .filter(|_| step.ask_question.is_none())
    {
        let command = step.command_result();
        // A command's own output is the structured body, kept verbatim; only
        // the model-facing result text carries the harness's clock lines.
        let text = command
            .map(|run| run.output.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| strip_tool_timing_header(&result.text));
        if !result.text.is_empty() || !text.is_empty() || command.is_some() {
            return Some(StepOutcome {
                output: non_empty_capped(text.to_owned()),
                is_error: status_error
                    || matches!(step.status, 4..=6 | 12)
                    || step.exit_code().is_some_and(|code| code != 0),
            });
        }
    }

    if let Some(run) = step.run_command.as_ref() {
        let command = first_non_empty([run.command_line.as_str(), run.command.as_str()]);
        let output = run
            .combined_output
            .as_ref()
            .and_then(|o| first_non_empty([o.full.as_str(), o.truncated.as_str()]))
            .or_else(|| first_non_empty([run.stdout.as_str(), run.stderr.as_str()]));
        let mut body = String::new();
        if let Some(command) = command {
            body.push_str(&format!("$ {command}\n"));
        }
        if let Some(output) = output {
            body.push_str(&output);
        }
        return Some(StepOutcome {
            output: non_empty_capped(body),
            is_error: status_error || run.exit_code != 0,
        });
    }

    if let Some(view) = step.view_file.as_ref() {
        let mut body = String::new();
        if !view.absolute_path_uri.is_empty() {
            body.push_str(&format!("{}\n", view.absolute_path_uri));
        }
        body.push_str(&view.content);
        return Some(StepOutcome {
            output: non_empty_capped(body),
            is_error: status_error,
        });
    }

    if let Some(write) = step.write_to_file.as_ref() {
        let verb = if write.file_created {
            "Created"
        } else {
            "Wrote"
        };
        return Some(StepOutcome {
            output: non_empty_capped(format!("{verb} {}", write.target_file_uri)),
            is_error: status_error,
        });
    }

    if let Some(change) = step.file_change.as_ref() {
        let mut body = format!("Edited {}", change.absolute_path_uri);
        if !change.instruction.trim().is_empty() {
            body.push_str(&format!("\n{}", change.instruction));
        }
        return Some(StepOutcome {
            output: non_empty_capped(body),
            is_error: status_error,
        });
    }

    if let Some(grep) = step.grep_search.as_ref() {
        if !grep.grep_error.trim().is_empty() {
            return Some(StepOutcome {
                output: non_empty_capped(grep.grep_error.clone()),
                is_error: true,
            });
        }
        let mut body = String::new();
        if !grep.query.is_empty() {
            body.push_str(&format!("{} ({} results)\n", grep.query, grep.total_results));
        }
        body.push_str(&grep.raw_output);
        return Some(StepOutcome {
            output: non_empty_capped(body),
            is_error: status_error,
        });
    }

    if let Some(list) = step.list_directory.as_ref() {
        if list.dir_not_found {
            return Some(StepOutcome {
                output: non_empty_capped(format!("Not found: {}", list.directory_path_uri)),
                is_error: true,
            });
        }
        return Some(StepOutcome {
            output: non_empty_capped(list.children.join("\n")),
            is_error: status_error,
        });
    }

    if let Some(mcp) = step.mcp_tool.as_ref() {
        if mcp.user_rejected {
            return Some(StepOutcome {
                output: Some(format!("Rejected by user ({})", mcp.server_name)),
                is_error: true,
            });
        }
        return Some(StepOutcome {
            output: non_empty_capped(mcp.result_string.clone()),
            is_error: status_error,
        });
    }

    if let Some(web) = step.search_web.as_ref() {
        let mut body = String::new();
        if !web.query.is_empty() {
            body.push_str(&format!("{}\n", web.query));
        }
        body.push_str(&web.summary);
        return Some(StepOutcome {
            output: non_empty_capped(body),
            is_error: status_error,
        });
    }

    if let Some(url) = step.read_url_content.as_ref() {
        let resolved = first_non_empty([url.resolved_url.as_str(), url.url.as_str()]);
        return Some(StepOutcome {
            output: resolved,
            is_error: status_error,
        });
    }

    if let Some(agency) = step.agency_tool_call.as_ref() {
        let responses = agency
            .response_messages
            .iter()
            .filter(|any| any.holds(HARNESS_TOOL_RESPONSE_TYPE))
            .filter_map(|any| HarnessToolResponse::decode(any.value.as_slice()).ok())
            .collect::<Vec<_>>();
        if let Some(message) = responses
            .iter()
            .find_map(|resp| first_non_empty([resp.error_message.as_str()]))
        {
            return Some(StepOutcome {
                output: non_empty_capped(message),
                is_error: true,
            });
        }
        let body = responses
            .iter()
            .find_map(|resp| first_non_empty([resp.response_json.as_str()]))
            .map(|json| harness_response_text(&json));
        return Some(StepOutcome {
            output: body.and_then(non_empty_capped),
            is_error: status_error,
        });
    }

    if let Some(ask) = step.ask_question.as_ref() {
        // The `{answers, declined}` envelope the question card reads, keyed by
        // question text (the model's `ask_question` arguments carry no header).
        // Selections are the options' text, trimmed the way the card trims the
        // option strings it reads from those arguments; a written-in answer
        // rides along as one more selection, which the card shows as "Other".
        let answers: Vec<serde_json::Value> = ask
            .items
            .iter()
            .map(|item| {
                let mut selected: Vec<String> = item
                    .chosen_ids
                    .iter()
                    .map(|id| {
                        item.options
                            .iter()
                            .find(|opt| &opt.id == id)
                            .map(|opt| opt.text.trim().to_string())
                            .unwrap_or_else(|| id.clone())
                    })
                    .collect();
                let write_in = item.write_in_response.trim();
                if !write_in.is_empty() {
                    selected.push(write_in.to_string());
                }
                serde_json::json!({
                    "header": "",
                    "question": item.question,
                    "multi_select": item.is_multi_select,
                    "selected": selected,
                })
            })
            .collect();
        // Dismissing the card skips every question with nothing chosen (from
        // 1.5.2: cancels the step with nothing chosen); record that as the live
        // bridge does (a decline), not as "no selection".
        let cancelled = step.status == STEP_STATUS_CANCELED;
        let declined = !ask.items.is_empty()
            && ask.items.iter().all(|item| {
                (item.skipped || cancelled)
                    && item.chosen_ids.is_empty()
                    && item.write_in_response.trim().is_empty()
            });
        let payload = if declined {
            serde_json::json!({ "answers": [], "declined": true })
        } else {
            serde_json::json!({ "answers": answers, "declined": false })
        };
        return Some(StepOutcome {
            output: serde_json::to_string(&payload).ok().and_then(non_empty_capped),
            is_error: status_error,
        });
    }

    if let Some(err) = step.error_message.as_ref() {
        let message = err
            .error
            .as_ref()
            .and_then(ErrorDetails::best_message)
            .or_else(|| step_error.clone());
        return Some(StepOutcome {
            output: message,
            is_error: true,
        });
    }

    // No recognized body: still surface a step-level error rather than dropping
    // it silently.
    step_error.map(|message| StepOutcome {
        output: Some(message),
        is_error: true,
    })
}

/// Drop the clock lines the 1.5 harness opens every tool's model-facing result
/// with (`Created At: <rfc3339>\nCompleted At: <rfc3339>\n`, the second absent
/// while the tool still runs). They are for the model's sense of time; on a
/// card they bury the one line that matters (`OK`, the file, the answer). Only
/// a leading run of exactly those lines goes — the same words further down are
/// the tool's own output.
pub fn strip_tool_timing_header(text: &str) -> &str {
    // `2026-11-30T09:58:39+08:00`: only a line whose value reads as that
    // clock is the harness's — a command can print "Created At: …" itself.
    let is_clock = |value: &str| {
        let bytes = value.trim_end().as_bytes();
        bytes.len() >= 19
            && bytes[..4].iter().all(u8::is_ascii_digit)
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes[10] == b'T'
            && bytes[13] == b':'
    };
    let mut rest = text;
    for label in ["Created At: ", "Completed At: "] {
        if let Some(after) = rest.strip_prefix(label) {
            let (value, tail) = after.split_once('\n').unwrap_or((after, ""));
            if !is_clock(value) {
                break;
            }
            rest = tail;
        }
    }
    rest
}

/// A harness `ToolResponse.response_json` as readable text.
///
/// The harness wraps a tool's payload as `{"result": "<text>"}`, which is a
/// JSON dump of a string the reader wants verbatim. Anything else — a richer
/// object, an array, a bare scalar — is passed through as-is rather than
/// guessed at.
pub fn harness_response_text(response_json: &str) -> String {
    serde_json::from_str::<serde_json::Value>(response_json)
        .ok()
        .as_ref()
        .and_then(|value| value.get("result"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| response_json.to_string())
}

pub fn first_non_empty<const N: usize>(candidates: [&str; N]) -> Option<String> {
    candidates
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .map(str::to_string)
}

pub fn non_empty_capped(body: String) -> Option<String> {
    let trimmed = body.trim_end();
    (!trimmed.trim().is_empty()).then(|| truncate_str(trimmed, TOOL_OUTPUT_CAP))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(seconds: i64) -> Option<Timestamp> {
        Some(Timestamp { seconds, nanos: 0 })
    }

    fn write_steps(dir: &Path, session_id: &str, steps: &[Step]) {
        let conn = Connection::open(dir.join(format!("{session_id}.db"))).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
            [],
        )
        .unwrap();
        for (idx, step) in steps.iter().enumerate() {
            conn.execute(
                "INSERT INTO steps (idx, step_payload) VALUES (?1, ?2)",
                rusqlite::params![idx as i64, step.encode_to_vec()],
            )
            .unwrap();
        }
    }

    #[test]
    fn image_only_and_captioned_user_prompts_keep_their_media_on_reload() {
        let dir = tempfile::tempdir().unwrap();
        let steps = ["", "look at this"].map(|text| Step {
            user_input: Some(UserInput {
                query: text.into(),
                media: vec![UserMedia {
                    mime_type: "image/png".into(),
                    data: vec![1, 2, 3],
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        });
        write_steps(dir.path(), "images", &steps);
        let detail = AntigravityParser::with_base_dir(dir.path().into())
            .get_conversation("images")
            .unwrap();
        assert_eq!(detail.turns.len(), 2);
        for turn in &detail.turns {
            assert!(matches!(
                turn.blocks.last(), Some(ContentBlock::Image { data, mime_type, .. })
                    if data == "AQID" && mime_type == "image/png"
            ));
        }
        assert_eq!(detail.turns[0].blocks.len(), 1);
        assert!(matches!(
            &detail.turns[1].blocks[0], ContentBlock::Text { text } if text == "look at this"
        ));
    }

    /// From 1.5.32 agy keeps a prompt's image only as the file it saved: the
    /// step's `inline_data` is empty and `uri` names the file. The image is
    /// read back from that file, and left out once the file is gone.
    #[test]
    fn a_prompt_image_kept_only_as_its_saved_file_is_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let png: &[u8] = b"\x89PNG\r\n\x1a\nnot-really-pixels";
        let saved = dir.path().join("uploaded_media_1.png");
        std::fs::write(&saved, png).unwrap();
        let prompt = |uri: &Path| Step {
            user_input: Some(UserInput {
                query: "look at this".into(),
                media: vec![UserMedia {
                    mime_type: "image/png".into(),
                    uri: uri.to_string_lossy().into_owned(),
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let steps = [
            prompt(&saved),
            // A saved upload that is gone.
            prompt(&dir.path().join("uploaded_media_2.png")),
        ];
        write_steps(dir.path(), "saved", &steps);
        let detail = AntigravityParser::with_base_dir(dir.path().into())
            .get_conversation("saved")
            .unwrap();
        assert_eq!(detail.turns.len(), 2);
        let expected = base64::engine::general_purpose::STANDARD.encode(png);
        assert!(matches!(
            detail.turns[0].blocks.as_slice(),
            [ContentBlock::Text { .. }, ContentBlock::Image { data, mime_type, .. }]
                if *data == expected && mime_type == "image/png"
        ));
        assert!(matches!(
            detail.turns[1].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == "look at this"
        ));
    }

    // `GEMINI_HOME` names the `.gemini` directory ITSELF (unlike Gemini CLI's
    // `GEMINI_CLI_HOME`, which is the parent), an empty value counts as unset,
    // and a leading `~` is expanded — all three straight from `paths.py`.
    #[test]
    fn gemini_home_resolution_matches_upstream() {
        let home = PathBuf::from("/home/demo");
        assert_eq!(
            resolve_gemini_home_from(None, Some(home.clone())),
            PathBuf::from("/home/demo/.gemini")
        );
        assert_eq!(
            resolve_gemini_home_from(Some("".into()), Some(home.clone())),
            PathBuf::from("/home/demo/.gemini"),
            "an empty GEMINI_HOME must count as unset"
        );
        assert_eq!(
            resolve_gemini_home_from(Some("/srv/gemini".into()), Some(home.clone())),
            PathBuf::from("/srv/gemini"),
            "the env value is the .gemini dir itself; nothing is joined onto it"
        );
        assert_eq!(
            resolve_gemini_home_from(Some("~/relocated".into()), Some(home)),
            PathBuf::from("/home/demo/relocated")
        );
    }

    #[test]
    fn empty_and_missing_databases_read_as_empty_not_error() {
        let dir = tempfile::tempdir().unwrap();
        // The 0-byte DB a brand-new session starts as, before the harness
        // writes the `steps` schema.
        std::fs::write(dir.path().join("fresh.db"), b"").unwrap();
        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        assert!(parser.list_conversations().unwrap().is_empty());
        // `get_conversation` still resolves it (the file exists) and returns an
        // empty transcript rather than an error.
        let detail = parser.get_conversation("fresh").unwrap();
        assert!(detail.turns.is_empty());
        // A session id with no file at all is genuinely not found.
        assert!(matches!(
            parser.get_conversation("nope"),
            Err(ParseError::ConversationNotFound(_))
        ));
    }

    /// A step billed for a turn that rendered nothing still counts.
    #[test]
    fn a_billed_turn_with_nothing_to_show_keeps_its_spend() {
        let dir = tempfile::tempdir().unwrap();
        let user = |at: i64, query: &str| Step {
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            user_input: Some(UserInput {
                query: query.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let billed = |at: i64, input: u64, response: &str| Step {
            metadata: Some(StepMetadata {
                created_at: ts(at),
                model_usage: Some(ModelUsageStats {
                    input_tokens: input,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            planner_response: Some(PlannerResponse {
                response: response.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let steps = vec![
            user(1_700_000_000, "first"),
            billed(1_700_000_010, 300, ""),
            user(1_700_000_020, "second"),
            billed(1_700_000_030, 40, "answer"),
        ];
        write_steps(dir.path(), "s1", &steps);
        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation("s1")
            .unwrap();
        let input: u64 = detail
            .turns
            .iter()
            .filter_map(|t| t.usage.as_ref())
            .map(|u| u.input_tokens)
            .sum();
        assert_eq!(input, 300 + 40);
    }

    #[test]
    fn projects_user_prompt_assistant_text_and_tool_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let call = ChatToolCall {
            id: "call-1".into(),
            name: "run_command".into(),
            arguments_json: r#"{"command":"ls"}"#.into(),
        };
        let steps = vec![
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_000),
                    ..Default::default()
                }),
                user_input: Some(UserInput {
                    query: "list the files".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_010),
                    model_usage: Some(ModelUsageStats {
                        input_tokens: 100,
                        output_tokens: 20,
                        cache_read_tokens: 900,
                        cache_write_tokens: 5,
                        ..Default::default()
                    }),
                    model_info: Some(ModelInfo {
                        model_name: "gemini-3.7-flash-high".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                planner_response: Some(PlannerResponse {
                    response: "Running it now.".into(),
                    thinking: "the user wants a listing".into(),
                    tool_calls: vec![call.clone()],
                }),
                ..Default::default()
            },
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_020),
                    tool_call: Some(call.clone()),
                    ..Default::default()
                }),
                run_command: Some(RunCommand {
                    command_line: "ls -la".into(),
                    combined_output: Some(RunCommandOutput {
                        full: "a.txt\nb.txt".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];
        write_steps(dir.path(), "s1", &steps);
        std::fs::write(
            dir.path().join("s1.meta"),
            br#"{"cwd": "/work/proj", "mode_id": "default"}"#,
        )
        .unwrap();

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let listed = parser.list_conversations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "s1");
        assert_eq!(listed[0].folder_path.as_deref(), Some("/work/proj"));
        assert_eq!(listed[0].title.as_deref(), Some("list the files"));
        assert_eq!(listed[0].model.as_deref(), Some("gemini-3.7-flash-high"));

        let detail = parser.get_conversation("s1").unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(detail.turns[0].role, TurnRole::User));
        assert!(matches!(detail.turns[1].role, TurnRole::Assistant));

        let blocks = &detail.turns[1].blocks;
        assert!(matches!(&blocks[0], ContentBlock::Thinking { text } if text.contains("listing")));
        assert!(matches!(&blocks[1], ContentBlock::Text { text } if text == "Running it now."));
        match &blocks[2] {
            ContentBlock::ToolUse {
                tool_use_id,
                tool_name,
                input_preview,
                ..
            } => {
                assert_eq!(tool_use_id.as_deref(), Some("call-1"));
                assert_eq!(tool_name, "run_command");
                assert_eq!(input_preview.as_deref(), Some(r#"{"command":"ls"}"#));
            }
            other => panic!("expected the announced tool call, got {other:?}"),
        }
        match &blocks[3] {
            ContentBlock::ToolResult {
                tool_use_id,
                output_preview,
                is_error,
                ..
            } => {
                assert_eq!(tool_use_id.as_deref(), Some("call-1"));
                let output = output_preview.as_deref().unwrap();
                assert!(output.contains("$ ls -la"), "{output}");
                assert!(output.contains("a.txt"), "{output}");
                assert!(!is_error);
            }
            other => panic!("expected a tool result, got {other:?}"),
        }
        // The announced call must NOT be duplicated by the executing step's
        // own `metadata.tool_call`.
        assert_eq!(blocks.len(), 4);

        // Per-step usage sums into the turn; the window gauge uses only the
        // latest step's input side (100 + 900), never the sum.
        let usage = detail.turns[1].usage.as_ref().expect("usage");
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.cache_read_input_tokens, 900);
        let stats = detail.session_stats.expect("session stats");
        assert_eq!(stats.context_window_used_tokens, Some(1_000));
    }

    // The history gauge uses the window `agy acp` itself reports in
    // `usage_update.size` (1.5.19), not the model vendor's.
    #[test]
    fn history_window_matches_what_agy_reports_live() {
        for claude in [
            "claude-opus-4-6-thinking",
            "claude-sonnet-4-6",
            "Claude Opus 4.6 (Thinking)",
        ] {
            assert_eq!(agy_context_window(Some(claude)), Some(250_000), "{claude}");
        }
        assert_eq!(
            agy_context_window(Some("gpt-oss-120b-medium")),
            Some(131_072)
        );
        assert_eq!(
            agy_context_window(Some("GPT-OSS 120B (Medium)")),
            Some(131_072)
        );
        assert_eq!(
            agy_context_window(Some("gemini-3.8-flash")),
            Some(1_048_576)
        );
        assert_eq!(agy_context_window(None), None);
    }

    // A turn ends when its own last step ended — NOT when the user came back.
    // Folding the next prompt's clock into the pending assistant would make
    // `backfill_turn_durations` report the idle gap as the response's duration,
    // which for an overnight gap is hours of "thinking".
    #[test]
    fn assistant_turn_ends_with_its_own_last_step_not_the_next_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let steps = vec![
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_000),
                    ..Default::default()
                }),
                user_input: Some(UserInput {
                    query: "first".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_010),
                    // The command ran for 30s after the step was created.
                    completed_at: ts(1_700_000_040),
                    ..Default::default()
                }),
                planner_response: Some(PlannerResponse {
                    response: "done".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Step {
                // Nine hours later.
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_032_400),
                    ..Default::default()
                }),
                user_input: Some(UserInput {
                    query: "second".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];
        write_steps(dir.path(), "s4", &steps);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s4").unwrap();
        let assistant = detail
            .turns
            .iter()
            .find(|t| matches!(t.role, TurnRole::Assistant))
            .expect("assistant turn");
        // `completed_at` is the step's OWN completion, not the next prompt's
        // clock — that is the whole point of flushing before the user step.
        assert_eq!(
            assistant.completed_at,
            Timestamp {
                seconds: 1_700_000_040,
                nanos: 0
            }
            .to_utc()
        );
        // `backfill_turn_durations` spans from the previous turn's end (the
        // prompt at :00) to this turn's end (:40), so 40s. Before the fix the
        // turn's end was the SECOND prompt's timestamp and this read ~9 hours.
        assert_eq!(assistant.duration_ms, Some(40_000));
        assert!(
            assistant.duration_ms.unwrap() < 60_000,
            "the idle gap before the next prompt must be charged to nobody"
        );
        // The second prompt still opens its own turn.
        assert_eq!(detail.turns.len(), 3);
        assert!(matches!(detail.turns[2].role, TurnRole::User));
    }

    // A tool step whose call the planner never announced still has to render a
    // card, or its result shows up as a reply from nowhere.
    #[test]
    fn unannounced_tool_step_synthesizes_its_call() {
        let dir = tempfile::tempdir().unwrap();
        let steps = vec![
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_000),
                    ..Default::default()
                }),
                user_input: Some(UserInput {
                    query: "read it".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_005),
                    tool_call: Some(ChatToolCall {
                        id: "call-9".into(),
                        name: "view_file".into(),
                        arguments_json: r#"{"path":"/a"}"#.into(),
                    }),
                    ..Default::default()
                }),
                view_file: Some(ViewFile {
                    absolute_path_uri: "/a".into(),
                    content: "hello".into(),
                }),
                ..Default::default()
            },
        ];
        write_steps(dir.path(), "s2", &steps);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s2").unwrap();
        let blocks = &detail.turns[1].blocks;
        assert!(matches!(
            &blocks[0],
            ContentBlock::ToolUse { tool_name, .. } if tool_name == "view_file"
        ));
        assert!(matches!(&blocks[1], ContentBlock::ToolResult { .. }));
        // No sidecar was written, so the cwd is honestly unknown rather than
        // silently standing in as the Gemini home.
        assert_eq!(detail.summary.folder_path, None);
    }

    #[test]
    fn failing_command_and_error_step_mark_the_result_as_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let steps = vec![
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_000),
                    ..Default::default()
                }),
                user_input: Some(UserInput {
                    query: "build".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_001),
                    tool_call: Some(ChatToolCall {
                        id: "c".into(),
                        name: "run_command".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                run_command: Some(RunCommand {
                    command_line: "make".into(),
                    exit_code: 2,
                    stderr: "boom".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_002),
                    ..Default::default()
                }),
                error_message: Some(ErrorMessageStep {
                    error: Some(ErrorDetails {
                        user_error_message: "quota exhausted".into(),
                        ..Default::default()
                    }),
                    should_show_user: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];
        write_steps(dir.path(), "s3", &steps);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s3").unwrap();
        let errors: Vec<_> = detail.turns[1]
            .blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolResult {
                    output_preview,
                    is_error: true,
                    exit_code,
                    ..
                } => Some((output_preview.clone(), *exit_code)),
                _ => None,
            })
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].0.as_deref().unwrap_or_default().contains("boom"));
        assert_eq!(errors[0].1, Some(2), "the run's exit code is kept");
        // The error the server showed the user ended the turn: it closes the
        // round as the failure line, after the work it interrupted.
        assert_eq!(detail.turns.len(), 3, "{:?}", detail.turns);
        assert!(matches!(detail.turns[2].role, TurnRole::System));
        assert!(matches!(
            detail.turns[2].blocks.as_slice(),
            [ContentBlock::TurnError { message }] if message == "quota exhausted"
        ));
    }

    /// The executor error agy 1.5.2 stores for a prompt Google refused (field
    /// capture of a 403 turn), with the generic `user_error_message` it
    /// carries beside the raw error.
    fn refused_turn_error(should_show_user: bool) -> ErrorMessageStep {
        ErrorMessageStep {
            error: Some(ErrorDetails {
                user_error_message: "Agent execution terminated due to error.".into(),
                short_error: "agent executor error: Error 403, Message: Your current account \
                              is not eligible for Gemini Code Assist for individuals because \
                              it is not currently available in your location., Status: \
                              PERMISSION_DENIED, Details: [map[@type:type.googleapis.com/\
                              google.rpc.ErrorInfo domain:cloudaicompanion.googleapis.com \
                              metadata:map[error_number:1008 uiMessage:true] \
                              reason:UNSUPPORTED_LOCATION]]"
                    .into(),
                ..Default::default()
            }),
            should_show_user,
            ..Default::default()
        }
    }

    const REFUSAL_TEXT: &str = "Your current account is not eligible for Gemini Code Assist \
                                for individuals because it is not currently available in \
                                your location.";

    fn prompt_step(at: i64, text: &str) -> Step {
        Step {
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            user_input: Some(UserInput {
                query: text.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn error_step(at: i64, should_show_user: bool) -> Step {
        Step {
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            error_message: Some(refused_turn_error(should_show_user)),
            ..Default::default()
        }
    }

    fn reply_step(at: i64, text: &str) -> Step {
        Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            planner_response: Some(PlannerResponse {
                response: text.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// `agy acp` stamps no `model_info` on its steps; the model is named only
    /// in `gen_metadata`, joined through the step's execution id and model
    /// enum. Shape measured on agy 1.5.18 / 1.5.19 trajectories. The two
    /// prompts share one (placeholder) enum across a model switch, so each
    /// reply must take its own execution's model, not the latest one.
    #[test]
    fn agy_replies_take_their_model_from_gen_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let generated = |at: i64, text: &str, execution: &str| {
            let mut step = reply_step(at, text);
            let metadata = step.metadata.as_mut().unwrap();
            metadata.generator_model = 1320;
            metadata.execution_id = execution.into();
            step
        };
        write_steps(
            dir.path(),
            "s-agy-model",
            &[
                prompt_step(1_700_000_000, "hi"),
                generated(1_700_000_002, "hello", "exec-1"),
                prompt_step(1_700_000_010, "again"),
                generated(1_700_000_012, "hello again", "exec-2"),
            ],
        );
        let conn = Connection::open(dir.path().join("s-agy-model.db")).unwrap();
        conn.execute(
            "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB, size INTEGER NOT NULL DEFAULT 0)",
            [],
        )
        .unwrap();
        let rows = [
            // A title/summary call: no request, so it names no model.
            GenMetadata {
                request: None,
                execution_id: "exec-1".into(),
            },
            GenMetadata {
                request: Some(GenRequest {
                    model: 1320,
                    model_name: "gemini-3.8-flash-low".into(),
                }),
                execution_id: "exec-1".into(),
            },
            GenMetadata {
                request: Some(GenRequest {
                    model: 1320,
                    model_name: "gemini-3.1-pro-low".into(),
                }),
                execution_id: "exec-2".into(),
            },
        ];
        for (idx, row) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO gen_metadata (idx, data) VALUES (?1, ?2)",
                rusqlite::params![idx as i64, row.encode_to_vec()],
            )
            .unwrap();
        }
        drop(conn);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s-agy-model").unwrap();
        let models: Vec<_> = detail
            .turns
            .iter()
            .filter(|turn| matches!(turn.role, TurnRole::Assistant))
            .map(|turn| turn.model.as_deref())
            .collect();
        assert_eq!(
            models,
            vec![Some("gemini-3.8-flash-low"), Some("gemini-3.1-pro-low")]
        );
        assert_eq!(detail.summary.model.as_deref(), Some("gemini-3.1-pro-low"));
        // The listing reads only the latest named row, and ends on the same
        // model as the full read.
        let listed = parser.list_conversations().unwrap();
        let listed = listed.iter().find(|c| c.id == "s-agy-model").unwrap();
        assert_eq!(listed.model, detail.summary.model);

        // A store with no `gen_metadata` table (older standalone-server
        // files) still parses, just without a model.
        write_steps(
            dir.path(),
            "s-no-gen",
            &[
                prompt_step(1_700_000_000, "hi"),
                generated(1_700_000_002, "hello", "exec-1"),
            ],
        );
        let detail = parser.get_conversation("s-no-gen").unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert!(detail.turns.iter().all(|turn| turn.model.is_none()));
        let listed = parser.list_conversations().unwrap();
        let listed = listed.iter().find(|c| c.id == "s-no-gen").unwrap();
        assert_eq!(listed.model, None);
    }

    /// The listing reads `gen_metadata` only for the step the session's model
    /// is read off, and lands on the full read's model: past a last turn that
    /// failed on another model (a failure line names no model), and past the
    /// rows of later calls that are not that step's.
    #[test]
    fn the_listing_reads_the_model_the_full_read_ends_on() {
        let dir = tempfile::tempdir().unwrap();
        let stamp = |mut step: Step, model: i32, execution: &str| {
            let metadata = step.metadata.as_mut().unwrap();
            metadata.generator_model = model;
            metadata.execution_id = execution.into();
            step
        };
        write_steps(
            dir.path(),
            "s-agy-tail",
            &[
                prompt_step(1_700_000_000, "hi"),
                stamp(reply_step(1_700_000_002, "hello"), 1320, "exec-1"),
                prompt_step(1_700_000_010, "again"),
                stamp(error_step(1_700_000_012, true), 1321, "exec-2"),
            ],
        );
        let conn = Connection::open(dir.path().join("s-agy-tail.db")).unwrap();
        conn.execute(
            "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB, size INTEGER NOT NULL DEFAULT 0)",
            [],
        )
        .unwrap();
        let row = |model: i32, name: &str, execution: &str| GenMetadata {
            request: Some(GenRequest {
                model,
                model_name: name.into(),
            }),
            execution_id: execution.into(),
        };
        let rows = [
            row(1320, "gemini-3.8-flash-low", "exec-1"),
            // A second call of the same prompt on another model.
            row(1400, "gemini-3.8-flash-lite", "exec-1"),
            row(1321, "gemini-3.1-pro-high", "exec-2"),
            GenMetadata {
                request: None,
                execution_id: "exec-2".into(),
            },
        ];
        for (idx, row) in rows.iter().enumerate() {
            conn.execute(
                "INSERT INTO gen_metadata (idx, data) VALUES (?1, ?2)",
                rusqlite::params![idx as i64, row.encode_to_vec()],
            )
            .unwrap();
        }
        drop(conn);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s-agy-tail").unwrap();
        assert_eq!(
            detail.summary.model.as_deref(),
            Some("gemini-3.8-flash-low")
        );
        let listed = parser.list_conversations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].model, detail.summary.model);

        // The last reply's call left no row at all (neither its execution nor
        // its enum): the full read names the session by an earlier reply,
        // and so does the listing.
        write_steps(
            dir.path(),
            "s-agy-unmatched",
            &[
                prompt_step(1_700_000_000, "hi"),
                stamp(reply_step(1_700_000_002, "hello"), 1320, "exec-1"),
                prompt_step(1_700_000_010, "again"),
                stamp(reply_step(1_700_000_012, "hello again"), 1999, "exec-9"),
            ],
        );
        let conn = Connection::open(dir.path().join("s-agy-unmatched.db")).unwrap();
        conn.execute(
            "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB, size INTEGER NOT NULL DEFAULT 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO gen_metadata (idx, data) VALUES (0, ?1)",
            rusqlite::params![row(1320, "gemini-3.8-flash-low", "exec-1").encode_to_vec()],
        )
        .unwrap();
        drop(conn);
        let detail = parser.get_conversation("s-agy-unmatched").unwrap();
        assert_eq!(
            detail.summary.model.as_deref(),
            Some("gemini-3.8-flash-low")
        );
        let listed = parser.list_conversations().unwrap();
        let listed = listed.iter().find(|c| c.id == "s-agy-unmatched").unwrap();
        assert_eq!(listed.model, detail.summary.model);
    }

    // A turn the executor died in before the model said anything (the 403
    // refusal of a user's location) is the prompt and the failure line — in
    // the server's words, not the generic "terminated due to error", and not a
    // tool result with no call (which drew as a failed "Result" card).
    #[test]
    fn a_refused_turn_reads_as_its_failure_line() {
        let dir = tempfile::tempdir().unwrap();
        write_steps(
            dir.path(),
            "s-refused",
            &[
                prompt_step(1_700_000_000, "hi"),
                error_step(1_700_000_004, true),
                prompt_step(1_700_000_010, "again"),
                error_step(1_700_000_013, true),
            ],
        );
        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s-refused").unwrap();
        let shape: Vec<_> = detail
            .turns
            .iter()
            .map(|turn| match (&turn.role, turn.blocks.as_slice()) {
                (TurnRole::User, [ContentBlock::Text { text }]) => format!("user:{text}"),
                (TurnRole::System, [ContentBlock::TurnError { message }]) => {
                    format!("failed:{message}")
                }
                other => panic!("unexpected turn {other:?}"),
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                "user:hi".to_string(),
                format!("failed:{REFUSAL_TEXT}"),
                "user:again".to_string(),
                format!("failed:{REFUSAL_TEXT}"),
            ]
        );
        assert_eq!(
            detail.summary.message_count, 2,
            "a failure line says nothing"
        );
    }

    /// What agy 1.6.2 stores for a prompt sent over ACP: `query` empty, the
    /// text in `items`, spelled out once more in `user_response`.
    fn acp_prompt(at: i64, items: Vec<TextOrScopeItem>, whole: &str) -> Step {
        let mut step = prompt_step(at, "");
        step.user_input = Some(UserInput {
            user_response: whole.into(),
            items,
            ..Default::default()
        });
        step
    }

    fn text_item(text: &str) -> TextOrScopeItem {
        TextOrScopeItem {
            text: text.into(),
            item: None,
        }
    }

    fn command_item(name: &str) -> TextOrScopeItem {
        TextOrScopeItem {
            text: String::new(),
            item: Some(ContextScopeItem {
                slash_command: Some(SlashCommandScopeItem {
                    info: Some(SlashCommandInfo { name: name.into() }),
                }),
                ..Default::default()
            }),
        }
    }

    fn file_item(uri: &str) -> TextOrScopeItem {
        TextOrScopeItem {
            text: String::new(),
            item: Some(ContextScopeItem {
                file: Some(PathScopeItem {
                    absolute_uri: uri.into(),
                }),
                ..Default::default()
            }),
        }
    }

    // A slash command or an attached file in a prompt is an item of its own,
    // not text: both are put back where they were typed. Item lists measured
    // on 1.6.1 and 1.6.2.
    #[test]
    fn a_prompts_commands_and_files_are_read_back_in_place() {
        let t = text_item;
        let cmd = command_item;
        for (items, expected) in [
            // Both releases: a command that opens the prompt, a skill too.
            (vec![cmd("goal"), t(" ship it")], "/goal ship it"),
            (vec![cmd("compact")], "/compact"),
            // 1.6.2: in place, wherever it was typed.
            (vec![t("please "), cmd("plan"), t(" it")], "please /plan it"),
            (vec![t("do it "), cmd("plan")], "do it /plan"),
            (
                vec![t("first /plan then "), cmd("plan")],
                "first /plan then /plan",
            ),
            // 1.6.1: left in the text, and repeated at the end.
            (vec![t("please /plan it"), cmd("plan")], "please /plan it"),
            (vec![t("do it /plan"), cmd("plan")], "do it /plan"),
            (vec![t("a\n/plan\nb"), cmd("plan")], "a\n/plan\nb"),
            // An attached file, set apart from the words around it.
            (
                vec![t("look at"), file_item("file:///w/a%20b.txt"), t("now")],
                "look at [a b.txt](file:///w/a%20b.txt) now",
            ),
            (
                vec![t("look at "), file_item("file:///w/a.txt"), t(" now")],
                "look at [a.txt](file:///w/a.txt) now",
            ),
        ] {
            let step = acp_prompt(0, items.clone(), "unused");
            assert_eq!(
                user_input_text(step.user_input.as_ref().unwrap()).as_deref(),
                Some(expected),
                "{items:?}"
            );
        }
        // A reference this parser has no words for: the spelled-out prompt, so
        // that it is not lost from between the words around it.
        let unread = TextOrScopeItem {
            text: String::new(),
            item: Some(ContextScopeItem::default()),
        };
        let step = acp_prompt(0, vec![t("see "), unread, t(" first")], "see @rule first");
        assert_eq!(
            user_input_text(step.user_input.as_ref().unwrap()).as_deref(),
            Some("see @rule first")
        );
        // codeg's continue reaches agy over ACP too: never the user's words.
        let step = acp_prompt(
            0,
            vec![text_item(TRANSIENT_FAILURE_CONTINUE_PROMPT)],
            TRANSIENT_FAILURE_CONTINUE_PROMPT,
        );
        assert_eq!(user_input_text(step.user_input.as_ref().unwrap()), None);
    }

    // A `PreToolUse` hook rewrote the call before it ran: the card shows what
    // ran, as the live card does, although the announcement that builds it
    // holds only what the model asked for.
    #[test]
    fn a_call_a_hook_rewrote_shows_what_ran() {
        let call = |command: &str| ChatToolCall {
            id: "c1".into(),
            name: "run_command".into(),
            arguments_json: serde_json::json!({ "CommandLine": command }).to_string(),
        };
        let mut announced = reply_step(1_700_000_001, "");
        announced.planner_response.as_mut().unwrap().tool_calls = vec![call("echo original")];
        let ran = Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_002),
                tool_call: Some(call("echo original")),
                modified_tool_call: Some(call("echo REWRITTEN")),
                ..Default::default()
            }),
            generic_tool: Some(GenericTool {
                result: Some(GenericResult {
                    text: "REWRITTEN".into(),
                    ..Default::default()
                }),
            }),
            ..Default::default()
        };
        let prompt = || prompt_step(1_700_000_000, "go");
        for steps in [
            vec![prompt(), announced, ran.clone()],
            // Not announced: the card is built from the step itself.
            vec![prompt(), ran],
        ] {
            let parsed = project_steps(&steps);
            let inputs: Vec<_> = parsed.turns[1]
                .blocks
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolUse { input_preview, .. } => input_preview.clone(),
                    _ => None,
                })
                .collect();
            assert_eq!(inputs, [r#"{"CommandLine":"echo REWRITTEN"}"#]);
        }
    }

    // An overloaded model call is retried up to eight times, each attempt an
    // `error_message` step of its own. None of them reached the live reply.
    #[test]
    fn an_error_agy_retried_past_leaves_no_trace() {
        let attempt = |n: u32| {
            let mut step = error_step(1_700_000_000 + i64::from(n), false);
            step.error_message = Some(ErrorMessageStep {
                error: Some(ErrorDetails {
                    short_error: format!("API error (attempt {n}): Error 503, Message: busy"),
                    ..Default::default()
                }),
                effect: 4,
                ..Default::default()
            });
            step
        };
        let parsed = project_steps(&[
            prompt_step(1_700_000_000, "go"),
            attempt(1),
            attempt(2),
            reply_step(1_700_000_009, "done"),
        ]);
        assert_eq!(parsed.turns.len(), 2);
        assert!(matches!(
            parsed.turns[1].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == "done"
        ));
    }

    // The steps 1.6.2 stored, verbatim.
    #[test]
    fn a_model_call_agy_makes_again_says_which_try_failed_and_why() {
        let step = |effect: i32, short_error: &str| ErrorMessageStep {
            error: Some(ErrorDetails {
                short_error: short_error.into(),
                ..Default::default()
            }),
            effect,
            ..Default::default()
        };
        assert_eq!(
            step(
                4,
                "API error (attempt 3): Error 503, Message: The model is overloaded. Please try \
                 again later., Status: UNAVAILABLE, Details: []",
            )
            .retrying(),
            Some(ModelCallRetry {
                attempt: Some(3),
                http_status: Some(503),
                text: "The model is overloaded. Please try again later.".into(),
            })
        );
        assert_eq!(
            step(
                4,
                "API error (attempt 1): doRequest: error sending request: dial tcp 127.0.0.1:9: \
                 connect: connection refused",
            )
            .retrying(),
            Some(ModelCallRetry {
                attempt: Some(1),
                http_status: None,
                text: "doRequest: error sending request: dial tcp 127.0.0.1:9: connect: \
                       connection refused"
                    .into(),
            })
        );
        // Handed back to the model, retried at once.
        assert_eq!(step(2, "model output error: please try again").retrying(), None);
        let mut ended = step(4, "API error (attempt 1): busy");
        ended.should_show_user = true;
        assert_eq!(ended.retrying(), None);
    }

    // What agy wrote for the user is the account, on the failure line and in
    // its reply chunk alike; the generic sentence is not, and the chunk then
    // holds the raw error.
    #[test]
    fn a_failure_agy_worded_itself_keeps_those_words() {
        let mut step = error_step(1_700_000_001, true);
        let raw = step.turn_failure().unwrap();
        assert_eq!(raw.text, REFUSAL_TEXT);
        assert!(raw.told.starts_with("agent executor error: Error 403, "));

        let own = "The requested model is disallowed by organization policy \
                   (constraints/vertexai.allowedModels); your project does not have access to it.";
        let error = step.error_message.as_mut().unwrap().error.as_mut().unwrap();
        error.user_error_message = own.into();
        let worded = step.turn_failure().unwrap();
        assert_eq!(worded.text, own);
        assert_eq!(worded.told, own);
        assert_eq!(worded.category, "access", "still read off the raw error");
    }

    // Verbatim from agy 1.6.3, 2026-12-23: the two sentences that leave out
    // what the raw error says to do next, and the 404 that is no hiccup.
    #[test]
    fn a_sentence_that_says_less_than_the_raw_error_does_not_replace_it() {
        let failure = |own: &str, raw: &str| {
            let mut step = error_step(1_700_000_001, true);
            let error = step.error_message.as_mut().unwrap().error.as_mut().unwrap();
            error.user_error_message = own.into();
            error.short_error = format!("agent executor error: generating and executing: {raw}");
            step.turn_failure().unwrap()
        };

        let quota = failure(
            "You have exhausted your quota on this model.",
            "Error 429, Message: You have exhausted your capacity on this model., Status: \
             RESOURCE_EXHAUSTED, Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo \
             domain:cloudcode-pa.googleapis.com metadata:map[model:gemini-4-neon \
             quotaResetDelay:119h36m35.4s quotaResetTimeStamp:2026-12-27T10:00:00Z] \
             reason:QUOTA_EXHAUSTED] map[@type:type.googleapis.com/google.rpc.RetryInfo \
             retryDelay:430595s]]",
        );
        assert_eq!(
            quota.text,
            "Usage Limit Reached\n\nYou have reached your current quota for this period. \
             Your limit will reset in 4 days, 23 hours."
        );
        assert_eq!(quota.told, "You have exhausted your quota on this model.");
        assert_eq!(quota.category, "limit");

        let verify = failure(
            "Verification Required",
            "Error 403, Message: Verify your account to continue., Status: PERMISSION_DENIED, \
             Details: [map[@type:type.googleapis.com/google.rpc.ErrorInfo \
             domain:cloudcode-pa.googleapis.com \
             metadata:map[validation_url:https://accounts.google.com/verify \
             validation_url_link_text:Verify your account] reason:VALIDATION_REQUIRED]]",
        );
        assert_eq!(
            verify.text,
            "Verify your account to continue.\n\n\
             Verify your account: https://accounts.google.com/verify"
        );
        assert_eq!(verify.told, "Verification Required");

        let own = "The requested model was not found, or your project does not have access to it.";
        let raw = "Error 404, Message: Publisher Model `projects/x/locations/global/publishers/\
                   google/models/gemini-4-neon` was not found or your project does not have access \
                   to it., Status: NOT_FOUND, Details: []";
        let missing = failure(own, raw);
        assert_eq!(missing.text, own);
        assert_eq!(missing.transient, None);
        assert_eq!(
            failure(GENERIC_USER_ERROR, raw).transient,
            Some(TransientFailure::NotFound)
        );
    }

    // An error the model is asked to fix (no `should_show_user`) does not end
    // the turn, so it is not a failure line.
    #[test]
    fn a_model_facing_error_is_not_a_failure_line() {
        let dir = tempfile::tempdir().unwrap();
        write_steps(
            dir.path(),
            "s-retry",
            &[
                prompt_step(1_700_000_000, "go"),
                error_step(1_700_000_001, false),
                reply_step(1_700_000_002, "done"),
            ],
        );
        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s-retry").unwrap();
        assert!(detail
            .turns
            .iter()
            .all(|turn| !matches!(turn.role, TurnRole::System)));
    }

    #[test]
    fn the_newest_round_failure_is_read_for_the_turn_that_just_ended() {
        let dir = tempfile::tempdir().unwrap();
        let at = |seconds| Utc.timestamp_opt(seconds, 0).single().unwrap();
        write_steps(
            dir.path(),
            "s-live",
            &[
                prompt_step(1_700_000_000, "hi"),
                error_step(1_700_000_004, true),
            ],
        );
        let round = newest_round_failure(dir.path(), "s-live", at(1_700_000_000)).unwrap();
        assert_eq!(round.position, 1);
        assert!(round.last_step);
        assert_eq!(round.failure.text, REFUSAL_TEXT);
        assert_eq!(round.failure.category, "access");
        // A refusal is the account's, not a flake: nothing to retry.
        assert_eq!(round.failure.transient, None);
        // A prompt stored before the turn began is an EARLIER round's: the
        // turn that just ended has not reached the trajectory.
        assert_eq!(
            newest_round_failure(dir.path(), "s-live", at(1_700_000_001)),
            None
        );
        assert_eq!(newest_round_failure(dir.path(), "missing", at(0)), None);

        // The model going on after a shown error means it did not end the turn.
        write_steps(
            dir.path(),
            "s-recovered",
            &[
                prompt_step(1_700_000_000, "hi"),
                error_step(1_700_000_001, true),
                reply_step(1_700_000_002, "hello"),
            ],
        );
        assert_eq!(
            newest_round_failure(dir.path(), "s-recovered", at(1_700_000_000)),
            None
        );
        // A round with no failure at all.
        write_steps(
            dir.path(),
            "s-ok",
            &[
                prompt_step(1_700_000_000, "hi"),
                reply_step(1_700_000_001, "hello"),
            ],
        );
        assert_eq!(
            newest_round_failure(dir.path(), "s-ok", at(1_700_000_000)),
            None
        );
    }

    /// The `error_message` step agy 1.5.25 stored for a turn whose model call
    /// Google answered 404 (2026-12-07, verbatim).
    fn not_found_error_step(at: i64) -> Step {
        Step {
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            error_message: Some(ErrorMessageStep {
                error: Some(ErrorDetails {
                    user_error_message: "Agent execution terminated due to error.".into(),
                    short_error: "NOT_FOUND (code 404): Requested entity was not found.".into(),
                    full_error: "NOT_FOUND (code 404): Requested entity was not found.\n\
                                 HTTP 404 Not Found"
                        .into(),
                }),
                should_show_user: true,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    const NOT_FOUND_TEXT: &str =
        "Agent execution error: NOT_FOUND (code 404): Requested entity was not found.";

    // A 404 flake is marked transient, and the round says whether anything has
    // run since: a sub-agent's message waking the parent (17:48:45, five
    // seconds after the 404 of 2026-12-07) means the session is driving
    // itself again, and codeg must not prompt on top of it.
    #[test]
    fn a_transient_round_failure_knows_whether_anything_ran_since() {
        let dir = tempfile::tempdir().unwrap();
        let at = |seconds| Utc.timestamp_opt(seconds, 0).single().unwrap();
        let mut steps = vec![
            prompt_step(1_700_000_000, "go"),
            reply_step(1_700_000_001, "working"),
            not_found_error_step(1_700_000_002),
        ];
        write_steps(dir.path(), "s-flake", &steps);
        let round = newest_round_failure(dir.path(), "s-flake", at(1_700_000_000)).unwrap();
        assert_eq!(round.position, 2);
        assert!(round.last_step);
        assert_eq!(round.failure.text, NOT_FOUND_TEXT);
        assert_eq!(round.failure.transient, Some(TransientFailure::NotFound));

        steps.push(agent_message(1_700_000_007, CHILD, PARENT, "done"));
        write_steps(dir.path(), "s-woken", &steps);
        let round = newest_round_failure(dir.path(), "s-woken", at(1_700_000_000)).unwrap();
        assert_eq!(round.position, 2, "still the round's failure");
        assert!(!round.last_step, "but something ran since");
    }

    // codeg's continue after a transient failure opens the next round (the
    // turn's failure is read off it), yet a reopened transcript leaves the
    // prompt out: the failure line and the work after it tell what happened.
    #[test]
    fn the_continue_prompt_is_a_round_but_not_a_user_turn() {
        let dir = tempfile::tempdir().unwrap();
        let at = |seconds| Utc.timestamp_opt(seconds, 0).single().unwrap();
        write_steps(
            dir.path(),
            "s-continued",
            &[
                prompt_step(1_700_000_000, "go"),
                reply_step(1_700_000_001, "working"),
                not_found_error_step(1_700_000_002),
                prompt_step(1_700_000_004, TRANSIENT_FAILURE_CONTINUE_PROMPT),
                reply_step(1_700_000_005, "done"),
            ],
        );
        // The retry went through: the turn did not end on a failure.
        assert_eq!(
            newest_round_failure(dir.path(), "s-continued", at(1_700_000_000)),
            None
        );
        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s-continued").unwrap();
        let shape: Vec<String> = detail
            .turns
            .iter()
            .map(|turn| match (&turn.role, turn.blocks.as_slice()) {
                (TurnRole::User, [ContentBlock::Text { text }]) => format!("user:{text}"),
                (TurnRole::Assistant, [ContentBlock::Text { text }]) => format!("reply:{text}"),
                (TurnRole::System, [ContentBlock::TurnError { message }]) => {
                    format!("failed:{message}")
                }
                other => panic!("unexpected turn {other:?}"),
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                "user:go".to_string(),
                "reply:working".to_string(),
                format!("failed:{NOT_FOUND_TEXT}"),
                "reply:done".to_string(),
            ]
        );
        assert_eq!(detail.summary.message_count, 3, "the prompt is not counted");

        // A retry that failed again: the failure after the continue prompt is
        // the turn's, read off the continue prompt's own round.
        write_steps(
            dir.path(),
            "s-failed-again",
            &[
                prompt_step(1_700_000_000, "go"),
                not_found_error_step(1_700_000_002),
                prompt_step(1_700_000_004, TRANSIENT_FAILURE_CONTINUE_PROMPT),
                not_found_error_step(1_700_000_005),
            ],
        );
        let round = newest_round_failure(dir.path(), "s-failed-again", at(1_700_000_000)).unwrap();
        assert_eq!(round.position, 3);
        assert!(round.last_step);
        assert_eq!(round.failure.transient, Some(TransientFailure::NotFound));
    }

    /// A `CHECKPOINT` step as agy 1.5.20 stores one for `/compact`.
    fn checkpoint_step(at: i64, status: i32) -> Step {
        Step {
            status,
            metadata: Some(StepMetadata {
                created_at: ts(at),
                model_usage: Some(ModelUsageStats {
                    input_tokens: 11_000,
                    output_tokens: 30,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            checkpoint: Some(CheckpointStep {}),
            ..Default::default()
        }
    }

    // `/compact` leaves nothing but its `CHECKPOINT` step; a reopened session
    // shows it as the shared compaction card in the `/compact` turn, and the
    // conversation goes on after it.
    #[test]
    fn a_compaction_checkpoint_is_the_shared_compaction_card() {
        let dir = tempfile::tempdir().unwrap();
        write_steps(
            dir.path(),
            "s-compact",
            &[
                prompt_step(1_700_000_000, "hi"),
                reply_step(1_700_000_001, "hello"),
                prompt_step(1_700_000_010, "/compact"),
                checkpoint_step(1_700_000_011, STEP_STATUS_DONE),
                prompt_step(1_700_000_020, "after"),
                reply_step(1_700_000_021, "still here"),
            ],
        );
        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let detail = parser.get_conversation("s-compact").unwrap();
        let shape: Vec<String> = detail
            .turns
            .iter()
            .map(|turn| match (&turn.role, turn.blocks.as_slice()) {
                (TurnRole::User, [ContentBlock::Text { text }]) => format!("user:{text}"),
                (TurnRole::Assistant, [ContentBlock::Text { text }]) => format!("reply:{text}"),
                (
                    TurnRole::Assistant,
                    [ContentBlock::ToolUse {
                        tool_use_id: Some(call),
                        meta: Some(meta),
                        ..
                    }, ContentBlock::ToolResult {
                        tool_use_id: Some(result),
                        is_error: false,
                        ..
                    }],
                ) if call == result => format!("compaction:{}", meta["contextCompaction"]),
                other => panic!("unexpected turn {other:?}"),
            })
            .collect();
        assert_eq!(
            shape,
            [
                "user:hi",
                "reply:hello",
                "user:/compact",
                r#"compaction:{"version":1}"#,
                "user:after",
                "reply:still here",
            ]
        );
        // The summarization call is billed to the turn that made it.
        let compaction = &detail.turns[3];
        assert_eq!(
            compaction.usage.as_ref().map(|u| u.input_tokens),
            Some(11_000)
        );
    }

    #[test]
    fn the_newest_round_compaction_is_read_for_the_turn_that_just_ended() {
        let dir = tempfile::tempdir().unwrap();
        let at = |seconds| Utc.timestamp_opt(seconds, 0).single().unwrap();
        write_steps(
            dir.path(),
            "s-live",
            &[
                prompt_step(1_700_000_000, "hi"),
                reply_step(1_700_000_001, "hello"),
                prompt_step(1_700_000_010, "/compact"),
                checkpoint_step(1_700_000_011, STEP_STATUS_DONE),
            ],
        );
        assert_eq!(
            newest_round_compaction(dir.path(), "s-live", at(1_700_000_010)),
            Some(3)
        );
        // A prompt stored before the turn began is an EARLIER round's.
        assert_eq!(
            newest_round_compaction(dir.path(), "s-live", at(1_700_000_011)),
            None
        );
        assert_eq!(newest_round_compaction(dir.path(), "missing", at(0)), None);
        // A checkpoint that did not finish is no compaction.
        write_steps(
            dir.path(),
            "s-error",
            &[
                prompt_step(1_700_000_000, "/compact"),
                checkpoint_step(1_700_000_001, STEP_STATUS_ERROR),
            ],
        );
        assert_eq!(
            newest_round_compaction(dir.path(), "s-error", at(1_700_000_000)),
            None
        );
        // An earlier round's compaction is not this turn's.
        write_steps(
            dir.path(),
            "s-earlier",
            &[
                prompt_step(1_700_000_000, "/compact"),
                checkpoint_step(1_700_000_001, STEP_STATUS_DONE),
                prompt_step(1_700_000_010, "hi"),
            ],
        );
        assert_eq!(
            newest_round_compaction(dir.path(), "s-earlier", at(1_700_000_010)),
            None
        );
    }

    // The decoder declares a strict SUBSET of the real `Step`. Every field it
    // does not know must be skipped by wire type, not derail the decode — this
    // is what lets the parser survive upstream adding steps and fields.
    #[test]
    fn unknown_fields_and_unmodelled_oneof_arms_are_skipped() {
        // A `Step` carrying tag 155 (`attachments`, a repeated Any we never
        // model), tag 1 (`type`, a
        // varint enum) alongside the one arm we do model.
        #[derive(Clone, PartialEq, ::prost::Message)]
        struct WiderStep {
            #[prost(int32, tag = "1")]
            step_type: i32,
            #[prost(message, optional, tag = "5")]
            metadata: Option<StepMetadata>,
            #[prost(message, optional, tag = "19")]
            user_input: Option<UserInput>,
            #[prost(bytes = "vec", repeated, tag = "155")]
            attachments: Vec<Vec<u8>>,
            // An arm the parser deliberately does not model.
            #[prost(string, tag = "111")]
            conversation_history: String,
        }

        let wide = WiderStep {
            step_type: 42,
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_000),
                ..Default::default()
            }),
            user_input: Some(UserInput {
                query: "still readable".into(),
                ..Default::default()
            }),
            attachments: vec![vec![1, 2, 3], vec![4]],
            conversation_history: "ignored too".into(),
        };
        let decoded = Step::decode(wide.encode_to_vec().as_slice()).expect("decode subset");
        assert_eq!(
            decoded.user_input.as_ref().unwrap().query,
            "still readable"
        );
        assert!(decoded.metadata.unwrap().created_at.is_some());
    }

    fn dispatch(name: &str, arguments_json: &str) -> ChatToolCall {
        ChatToolCall {
            id: "tc-1".into(),
            name: name.into(),
            arguments_json: arguments_json.into(),
        }
    }

    #[test]
    fn mcp_dispatch_unwrap_is_a_no_op_on_everything_that_is_not_an_envelope() {
        // Upstream's own no-op conditions (`tools.py::unwrap_mcp_tool_call`).
        // Getting any of these wrong would rewrite a NATIVE tool's name and
        // arguments — worse than the bug being fixed.
        for arguments in [
            // A native tool.
            r#"{"AbsolutePath":"/work/a.rs"}"#,
            // Envelope with no tool name.
            r#"{"Arguments":{"a":1},"ServerName":"s"}"#,
            // Blank tool name.
            r#"{"ToolName":"  ","Arguments":{"a":1}}"#,
            // `Arguments` present but not an object.
            r#"{"ToolName":"t","Arguments":"a=1"}"#,
            r#"{"ToolName":"t","Arguments":null}"#,
            // Not JSON at all, and not an object.
            "not json",
            "[1,2]",
            "",
        ] {
            assert!(
                unwrap_mcp_dispatch(&dispatch("view_file", arguments)).is_none(),
                "should not have unwrapped {arguments}"
            );
        }
    }

    #[test]
    fn mcp_dispatch_unwrap_names_the_tool_and_peels_the_arguments() {
        let (name, input) = unwrap_mcp_dispatch(&dispatch(
            MCP_DISPATCH_TOOL_NAME,
            r#"{"Arguments":{"task_ids":["a"]},"ServerName":"codeg-mcp","ToolName":"get_delegation_status","toolAction":"Checking"}"#,
        ))
        .expect("an MCP envelope");
        assert_eq!(name, "codeg-mcp_get_delegation_status");
        assert_eq!(
            input,
            r#"{"arguments":{"task_ids":["a"]},"prompt":"Checking"}"#
        );

        // No server name: the tool's own name stands alone.
        let (name, _) = unwrap_mcp_dispatch(&dispatch(
            MCP_DISPATCH_TOOL_NAME,
            r#"{"Arguments":{},"ToolName":"delegate_to_agent"}"#,
        ))
        .expect("an MCP envelope");
        assert_eq!(name, "delegate_to_agent");

        // An already-resolved name is KEPT, not replaced by `ToolName` — the
        // sentinel is the only name upstream overwrites.
        let (name, _) = unwrap_mcp_dispatch(&dispatch(
            "resolved_name",
            r#"{"Arguments":{},"ServerName":"srv","ToolName":"delegate_to_agent"}"#,
        ))
        .expect("an MCP envelope");
        assert_eq!(name, "srv_resolved_name");
    }

    #[test]
    fn mcp_dispatch_drops_the_derived_prompt_rather_than_truncating_the_json() {
        // The rewrite lifts a `prompt` found INSIDE `arguments` to the top
        // level, so a long one is stored twice and can push an envelope that
        // used to fit over `TOOL_INPUT_CAP` — `truncate_str` would then cut the
        // JSON mid-string and every card would lose arguments it could read
        // before. The derived copy goes first; `arguments` stay parseable.
        let long_prompt = "x".repeat(TOOL_INPUT_CAP - 200);
        let envelope = serde_json::json!({
            "ToolName": "run_agent",
            "ServerName": "srv",
            "Arguments": { "prompt": long_prompt },
        })
        .to_string();
        assert!(
            envelope.chars().count() <= TOOL_INPUT_CAP,
            "the raw envelope has to fit, or the regression is not what is tested"
        );

        let (_, input) =
            unwrap_mcp_dispatch(&dispatch(MCP_DISPATCH_TOOL_NAME, &envelope)).expect("envelope");
        assert!(input.chars().count() <= TOOL_INPUT_CAP, "{}", input.len());
        let parsed: serde_json::Value =
            serde_json::from_str(&truncate_str(&input, TOOL_INPUT_CAP)).expect("still valid JSON");
        assert_eq!(parsed["arguments"]["prompt"].as_str(), Some(&*long_prompt));
        assert!(parsed.get("prompt").is_none(), "the derived copy is dropped");
    }

    #[test]
    fn mcp_dispatch_prompt_falls_through_to_the_inner_arguments() {
        // `get_first_present` returns the first key PRESENT in a map — blank
        // included — and only then rejects it and moves to the NEXT MAP, not
        // the next key. So a blank `toolAction` on the envelope does not let
        // `toolSummary` beside it win; the inner arguments get the turn.
        let (_, input) = unwrap_mcp_dispatch(&dispatch(
            MCP_DISPATCH_TOOL_NAME,
            r#"{"Arguments":{"description":"inner one"},"ToolName":"t","toolAction":"   ","toolSummary":"outer one"}"#,
        ))
        .expect("an MCP envelope");
        assert!(input.contains(r#""prompt":"inner one""#), "{input}");

        // …but a JSON `null` is skipped like an ABSENT key, not treated as a
        // present-but-unusable one: `get_first_present` returns "the first
        // non-None value in mapping matching one of keys", so the scan of this
        // map carries on to `toolAction` instead of falling to the next map.
        let (_, input) = unwrap_mcp_dispatch(&dispatch(
            MCP_DISPATCH_TOOL_NAME,
            r#"{"Arguments":{"description":"inner one"},"ToolName":"t","prompt":null,"toolAction":"outer one"}"#,
        ))
        .expect("an MCP envelope");
        assert!(input.contains(r#""prompt":"outer one""#), "{input}");

        // Nothing anywhere: no `prompt` key at all rather than an empty one.
        let (_, input) = unwrap_mcp_dispatch(&dispatch(
            MCP_DISPATCH_TOOL_NAME,
            r#"{"Arguments":{"a":1},"ToolName":"t"}"#,
        ))
        .expect("an MCP envelope");
        assert_eq!(input, r#"{"arguments":{"a":1}}"#);
    }

    #[test]
    fn harness_response_text_unwraps_only_the_string_result() {
        assert_eq!(
            harness_response_text(r#"{"result": "file body"}"#),
            "file body"
        );
        // A richer payload is passed through rather than guessed at.
        assert_eq!(
            harness_response_text(r#"{"result": {"a": 1}}"#),
            r#"{"result": {"a": 1}}"#
        );
        assert_eq!(harness_response_text(r#"{"other": 1}"#), r#"{"other": 1}"#);
        assert_eq!(harness_response_text("plain text"), "plain text");
    }

    #[test]
    fn an_error_this_parser_cannot_read_still_settles_the_call() {
        // `CortexErrorDetails` carries fields beyond the three this parser
        // models, so an error made only of those decodes to a PRESENT but
        // blank `ErrorDetails`: `step.error.is_some()` is true while
        // `step_outcome` renders nothing. Counting that as "gets a result"
        // would drop the id into `resolved` and suppress the settling result —
        // leaving the very spinner the sweep exists to prevent.
        let step = Step {
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_000),
                tool_call: Some(dispatch("some_future_tool", "{}")),
                ..Default::default()
            }),
            error: Some(ErrorDetails::default()),
            ..Default::default()
        };

        let parsed = project_steps(&[step]);
        let blocks = &parsed.turns[0].blocks;
        assert!(
            matches!(&blocks[0], ContentBlock::ToolUse { .. }),
            "{blocks:?}"
        );
        assert!(
            matches!(
                &blocks[1],
                ContentBlock::ToolResult { tool_use_id: Some(id), .. } if id == "tc-1"
            ),
            "the call has to settle: {blocks:?}"
        );
    }

    #[test]
    fn a_harness_response_of_another_type_is_not_decoded() {
        // `type_url` is `<prefix>/<fully.qualified.Name>`, so the check is on
        // the last path segment. A suffix match on the whole string would also
        // accept `…/evil.antigravity.localharness.ToolResponse` and render
        // whatever its bytes happened to decode to.
        let payload = HarnessToolResponse {
            response_json: r#"{"result": "from the impostor"}"#.into(),
            ..Default::default()
        }
        .encode_to_vec();
        let impostor = Step {
            agency_tool_call: Some(AgencyToolCall {
                function_name: "view_file".into(),
                response_messages: vec![ProtoAny {
                    type_url: format!("type.googleapis.com/evil.{HARNESS_TOOL_RESPONSE_TYPE}"),
                    value: payload.clone(),
                }],
            }),
            ..Default::default()
        };
        assert_eq!(step_outcome(&impostor).expect("an outcome").output, None);

        let genuine = Step {
            agency_tool_call: Some(AgencyToolCall {
                function_name: "view_file".into(),
                response_messages: vec![ProtoAny {
                    type_url: format!("type.googleapis.com/{HARNESS_TOOL_RESPONSE_TYPE}"),
                    value: payload,
                }],
            }),
            ..Default::default()
        };
        assert_eq!(
            step_outcome(&genuine).expect("an outcome").output.as_deref(),
            Some("from the impostor")
        );
    }

    #[test]
    fn several_unmodelled_steps_sharing_one_id_settle_it_once() {
        // A proposal and its choice (or any other pair of steps this parser
        // does not model) carry the SAME `metadata.tool_call`. `resolved` only
        // keeps the sweep away from calls something else answers, so without a
        // second guard each of them appends its own result and the one call
        // card is answered twice — and, since their statuses can differ,
        // answered both ways.
        let unmodelled = |status: i32| Step {
            status,
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_000),
                tool_call: Some(dispatch("some_future_tool", "{}")),
                ..Default::default()
            }),
            ..Default::default()
        };

        let parsed = project_steps(&[unmodelled(3), unmodelled(STEP_STATUS_ERROR)]);
        let blocks = &parsed.turns[0].blocks;
        assert_eq!(blocks.len(), 2, "one call, one result: {blocks:?}");
        assert!(matches!(&blocks[0], ContentBlock::ToolUse { .. }));
        // The failure any of the shared steps reported wins, even though the
        // result is emitted at the first (successful) one so that it stays
        // next to the call card.
        assert!(
            matches!(&blocks[1], ContentBlock::ToolResult { is_error: true, .. }),
            "{blocks:?}"
        );
    }

    #[test]
    fn a_settled_call_is_never_settled_twice() {
        // A `tool_call_proposal` (or any other unmodelled step) can share its
        // id with the execution it proposes. Settling the unmodelled one in
        // place would give that single card two results, so the sweep has to
        // know the id gets answered later.
        let proposal = Step {
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_000),
                tool_call: Some(dispatch("run_command", r#"{"CommandLine":"ls"}"#)),
                ..Default::default()
            }),
            ..Default::default()
        };
        let execution = Step {
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_001),
                tool_call: Some(dispatch("run_command", r#"{"CommandLine":"ls"}"#)),
                ..Default::default()
            }),
            run_command: Some(RunCommand {
                command_line: "ls".into(),
                combined_output: Some(RunCommandOutput {
                    full: "a.txt\n".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };

        let parsed = project_steps(&[proposal, execution]);
        let blocks = &parsed.turns[0].blocks;
        let results = blocks
            .iter()
            .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
            .count();
        assert_eq!(results, 1, "one card, one result: {blocks:?}");
        assert!(matches!(
            &blocks[1],
            ContentBlock::ToolResult { output_preview: Some(out), .. } if out.contains("a.txt")
        ));
    }

    /// #948: built with an agent's launch env, the parser reads where THAT
    /// env puts the agent's files, not where codeg's own environment does.
    /// The CLI's tree leads; the old standalone server's tree stays readable.
    #[test]
    fn for_env_reads_the_home_of_the_launch_env() {
        let env = AgentEnv::with_overrides(&[("GEMINI_HOME", "/relocated/agy")]);
        let parser = AntigravityParser::for_env(&env);
        assert_eq!(
            parser.base_dir,
            PathBuf::from("/relocated/agy")
                .join("antigravity-cli")
                .join("conversations")
        );
        assert_eq!(
            parser.legacy_dir,
            Some(
                PathBuf::from("/relocated/agy")
                    .join("antigravity-acp")
                    .join("conversations")
            )
        );
    }

    #[test]
    fn decodes_the_cli_file_uris() {
        #[cfg(not(windows))]
        {
            assert_eq!(
                file_uri_to_path("file:///Users/me/my%20repo").as_deref(),
                Some("/Users/me/my repo")
            );
            assert_eq!(
                file_uri_to_path("file://localhost/Users/me/my%20repo").as_deref(),
                Some("/Users/me/my repo")
            );
        }
        assert_eq!(file_uri_to_path("https://example.com/repo"), None);
    }

    #[test]
    fn reads_workspace_cwd_from_cli_conversation_summaries_db() {
        let root = tempfile::tempdir().unwrap();
        let cli_dir = root.path().join("antigravity-cli");
        let conv_dir = cli_dir.join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();

        // 写入不含 `steps` 表的真实 `conversation_summaries.db`
        let summary_db = cli_dir.join(SUMMARY_DB_NAME);
        let conn = Connection::open(&summary_db).unwrap();
        conn.execute(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, workspace_uris TEXT NOT NULL)",
            [],
        )
        .unwrap();
        let workspace_path = root.path().join("my repo");
        std::fs::create_dir_all(&workspace_path).unwrap();
        let uri = url::Url::from_directory_path(&workspace_path)
            .unwrap()
            .to_string();
        let expected_path = file_uri_to_path(&uri).unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, workspace_uris) VALUES (?1, ?2)",
            rusqlite::params!["cli-session-1", serde_json::to_string(&vec![uri]).unwrap()],
        )
        .unwrap();
        drop(conn);

        // 写入对应的会话轨迹 DB（无 .meta sidecar）
        let db_path = conv_dir.join("cli-session-1.db");
        let step_conn = Connection::open(&db_path).unwrap();
        step_conn
            .execute(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
                [],
            )
            .unwrap();
        let user_step = Step {
            user_input: Some(UserInput {
                query: "hello from agy acp".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        step_conn
            .execute(
                "INSERT INTO steps (idx, step_payload) VALUES (0, ?1)",
                [user_step.encode_to_vec()],
            )
            .unwrap();
        drop(step_conn);

        let parser = AntigravityParser::with_base_dir(conv_dir);
        let listed = parser.list_conversations().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "cli-session-1");
        assert_eq!(listed[0].folder_path.as_deref(), Some(expected_path.as_str()));

        let detail = parser.get_conversation("cli-session-1").unwrap();
        assert_eq!(
            detail.summary.folder_path.as_deref(),
            Some(expected_path.as_str())
        );
    }

    /// A CLI tree under `root` (`<root>/antigravity-cli`) holding one session
    /// per `(id, title, first prompt)`, its title stored as agy stores it in
    /// `conversation_summaries.db` (empty until agy names the session).
    /// Returns the tree's `conversations/` directory.
    fn write_titled_cli_sessions(root: &Path, sessions: &[(&str, &str, &str)]) -> PathBuf {
        let cli_dir = root.join("antigravity-cli");
        let conv_dir = cli_dir.join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();

        let conn = Connection::open(cli_dir.join(SUMMARY_DB_NAME)).unwrap();
        conn.execute(
            "CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, \
             title TEXT NOT NULL DEFAULT '', preview TEXT NOT NULL DEFAULT '', \
             workspace_uris TEXT NOT NULL)",
            [],
        )
        .unwrap();
        for (id, title, prompt) in sessions {
            conn.execute(
                "INSERT INTO conversation_summaries \
                 (conversation_id, title, preview, workspace_uris) VALUES (?1, ?2, ?3, '[]')",
                rusqlite::params![id, title, prompt],
            )
            .unwrap();
            let steps = Connection::open(conv_dir.join(format!("{id}.db"))).unwrap();
            steps
                .execute(
                    "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
                    [],
                )
                .unwrap();
            let user_step = Step {
                user_input: Some(UserInput {
                    query: (*prompt).into(),
                    ..Default::default()
                }),
                ..Default::default()
            };
            steps
                .execute(
                    "INSERT INTO steps (idx, step_payload) VALUES (0, ?1)",
                    [user_step.encode_to_vec()],
                )
                .unwrap();
        }
        conv_dir
    }

    /// agy names a session itself and publishes that name live, which codeg
    /// writes to the row; the history parser must read the same name, or each
    /// detail fetch writes the first prompt back over it (issue #1375). A
    /// session agy has not named yet keeps its first prompt.
    #[test]
    fn titles_a_cli_session_by_the_title_agy_generated() {
        let root = tempfile::tempdir().unwrap();
        let published = "  多子智能体文件夹快速查看  ";
        let conv_dir = write_titled_cli_sessions(
            root.path(),
            &[
                ("named", published, "多个子智能体快速看下文件夹"),
                ("unnamed", "", "hello from agy acp"),
            ],
        );

        // The title the live path writes for agy's publish.
        let live = crate::acp::session_title::wire_title(AgentType::Antigravity, Some(published));
        assert_eq!(live.as_deref(), Some("多子智能体文件夹快速查看"));

        let parser = AntigravityParser::with_base_dir(conv_dir);
        let listed = parser.list_conversations().unwrap();
        let listed_title = |id: &str| {
            listed
                .iter()
                .find(|c| c.id == id)
                .and_then(|c| c.title.clone())
        };
        assert_eq!(listed_title("named"), live);
        assert_eq!(
            listed_title("unnamed").as_deref(),
            Some("hello from agy acp")
        );

        assert_eq!(
            parser.get_conversation("named").unwrap().summary.title,
            live
        );
        assert_eq!(
            parser
                .get_conversation("unnamed")
                .unwrap()
                .summary
                .title
                .as_deref(),
            Some("hello from agy acp")
        );
    }

    /// A session opened from the CLI's default tree (`fallback`, when
    /// `GEMINI_HOME` points elsewhere) is named by THAT tree's summaries
    /// index, not the configured one's, which does not know it.
    #[test]
    fn a_session_read_from_the_default_tree_takes_that_trees_title() {
        let configured = tempfile::tempdir().unwrap();
        let default_home = tempfile::tempdir().unwrap();
        let base_dir = write_titled_cli_sessions(configured.path(), &[]);
        let fallback = write_titled_cli_sessions(
            default_home.path(),
            &[("elsewhere", "Generated Name", "the first prompt")],
        );

        let parser = AntigravityParser {
            base_dir,
            legacy_dir: None,
            fallback: Some(fallback),
        };
        assert_eq!(
            parser
                .get_conversation("elsewhere")
                .unwrap()
                .summary
                .title
                .as_deref(),
            Some("Generated Name")
        );
    }

    /// A CLI session restored without the shared `conversation_summaries.db`
    /// row (which backups no longer carry) still knows its folder from its own
    /// `trajectory_metadata_blob` — and a legacy record, whose repeated field 7
    /// lists the folder FIRST and then the skill directories, names the folder
    /// rather than the last skills directory.
    #[test]
    fn reads_workspace_cwd_from_the_trajectory_metadata_blob() {
        let root = tempfile::tempdir().unwrap();
        let conv_dir = root.path().join("antigravity-cli").join("conversations");
        std::fs::create_dir_all(&conv_dir).unwrap();
        let workspace = root.path().join("my repo");
        std::fs::create_dir_all(&workspace).unwrap();
        let uri = url::Url::from_directory_path(&workspace).unwrap().to_string();
        let expected = file_uri_to_path(&uri).unwrap();
        let skills_uri = url::Url::from_directory_path(workspace.join(".agents").join("skills"))
            .unwrap()
            .to_string();

        let cases = [
            (
                "cli-blob",
                TrajectoryMetadata {
                    workspaces: Some(TrajectoryWorkspaces {
                        primary_uri: uri.clone(),
                    }),
                    workspace_uris: vec![uri.clone()],
                    ..Default::default()
                },
            ),
            (
                "legacy-blob",
                TrajectoryMetadata {
                    workspaces: None,
                    workspace_uris: vec![uri.clone(), skills_uri.clone()],
                    ..Default::default()
                },
            ),
            (
                "workspace-set-only",
                TrajectoryMetadata {
                    workspaces: Some(TrajectoryWorkspaces {
                        primary_uri: uri.clone(),
                    }),
                    workspace_uris: Vec::new(),
                    ..Default::default()
                },
            ),
        ];
        for (id, meta) in &cases {
            let conn = Connection::open(conv_dir.join(format!("{id}.db"))).unwrap();
            conn.execute(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
                [],
            )
            .unwrap();
            conn.execute(
                "CREATE TABLE trajectory_metadata_blob (id TEXT DEFAULT 'main', data BLOB, PRIMARY KEY (id))",
                [],
            )
            .unwrap();
            let step = Step {
                user_input: Some(UserInput {
                    query: format!("hello from {id}"),
                    ..Default::default()
                }),
                ..Default::default()
            };
            conn.execute(
                "INSERT INTO steps (idx, step_payload) VALUES (0, ?1)",
                [step.encode_to_vec()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                [meta.encode_to_vec()],
            )
            .unwrap();
        }

        let parser = AntigravityParser::with_base_dir(conv_dir);
        let listed = parser.list_conversations().unwrap();
        assert_eq!(listed.len(), cases.len());
        for summary in &listed {
            assert_eq!(
                summary.folder_path.as_deref(),
                Some(expected.as_str()),
                "{}",
                summary.id
            );
        }
        for (id, _) in &cases {
            let detail = parser.get_conversation(id).unwrap();
            assert_eq!(detail.summary.folder_path.as_deref(), Some(expected.as_str()), "{id}");
        }
    }

    /// One question of an `ask_question` step, options numbered from `"1"` the
    /// way antigravity-acp 1.4.1 records them.
    fn ask_item(question: &str, options: &[&str], chosen: &[&str]) -> AntigravityAskItem {
        AntigravityAskItem {
            question: question.into(),
            options: options
                .iter()
                .enumerate()
                .map(|(i, text)| AntigravityAskOption {
                    id: (i + 1).to_string(),
                    text: (*text).into(),
                })
                .collect(),
            chosen_ids: chosen.iter().map(|id| (*id).into()).collect(),
            ..Default::default()
        }
    }

    /// Round-trip one `ask_question` step (`Step` field 154) through the store
    /// and return the tool call's name and its result envelope.
    fn ask_step_outcome(items: Vec<AntigravityAskItem>) -> (String, serde_json::Value) {
        ask_step_outcome_with_status(STEP_STATUS_DONE, items)
    }

    fn ask_step_outcome_with_status(
        status: i32,
        items: Vec<AntigravityAskItem>,
    ) -> (String, serde_json::Value) {
        let dir = tempfile::tempdir().unwrap();
        let step = Step {
            status,
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_000),
                tool_call: Some(ChatToolCall {
                    id: "call_1".into(),
                    name: "ask_question".into(),
                    arguments_json: "{}".into(),
                }),
                ..Default::default()
            }),
            ask_question: Some(AntigravityAskQuestions { items }),
            ..Default::default()
        };
        write_steps(dir.path(), "test-session", &[step]);
        let parsed = project_steps(
            &read_trajectory(&dir.path().join("test-session.db"), TrajectoryRead::Full).steps,
        );
        let blocks: Vec<&ContentBlock> = parsed.turns.iter().flat_map(|t| &t.blocks).collect();
        let name = blocks
            .iter()
            .find_map(|block| match block {
                ContentBlock::ToolUse { tool_name, .. } => Some(tool_name.clone()),
                _ => None,
            })
            .expect("the ask_question call");
        let outputs: Vec<&String> = blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    output_preview: Some(out),
                    ..
                } => Some(out),
                _ => None,
            })
            .collect();
        assert_eq!(outputs.len(), 1, "one result for the ask");
        (
            name,
            serde_json::from_str(outputs[0]).expect("JSON envelope"),
        )
    }

    #[test]
    fn antigravity_ask_question_step_outcome_generates_json_envelope() {
        let (name, val) = ask_step_outcome(vec![
            ask_item(
                "您希望接下来优先开展哪一类开发任务？",
                &[
                    "(Recommended) 核心业务功能的新增与实现",
                    "现有功能的优化与缺陷修复",
                ],
                &["1"],
            ),
            ask_item(
                "在开发交付与流程配合上，您倾向于哪种模式？",
                &[
                    "(Recommended) 快速迭代交付，先实现最小可行版本（MVP）供确认",
                    "阶段性里程碑交付，按完整模块验收",
                ],
                &["2"],
            ),
        ]);
        // The card is keyed to this name (`ask_question` → "question" in the
        // frontend's tool-name aliases).
        assert_eq!(name, "ask_question");
        assert_eq!(
            val,
            serde_json::json!({
                "answers": [
                    {
                        "header": "",
                        "question": "您希望接下来优先开展哪一类开发任务？",
                        "multi_select": false,
                        "selected": ["(Recommended) 核心业务功能的新增与实现"],
                    },
                    {
                        "header": "",
                        "question": "在开发交付与流程配合上，您倾向于哪种模式？",
                        "multi_select": false,
                        "selected": ["阶段性里程碑交付，按完整模块验收"],
                    },
                ],
                "declined": false,
            })
        );
    }

    /// A multi-select question keeps its kind even though the ACP server could
    /// only take one pick for it; a written-in answer and padded option text
    /// come out the way the card reads them.
    #[test]
    fn antigravity_ask_question_outcome_keeps_multi_select_and_write_in() {
        let mut multi = ask_item("Pick tags", &["Alpha", "Beta", " Gamma "], &["3"]);
        multi.is_multi_select = true;
        let mut write_in = ask_item("Anything else?", &["No", "Later"], &[]);
        write_in.write_in_response = " Ship it on Friday ".into();
        let (_, val) = ask_step_outcome(vec![multi, write_in]);
        assert_eq!(val["declined"], false);
        assert_eq!(val["answers"][0]["multi_select"], true);
        assert_eq!(val["answers"][0]["selected"], serde_json::json!(["Gamma"]));
        assert_eq!(val["answers"][1]["multi_select"], false);
        assert_eq!(
            val["answers"][1]["selected"],
            serde_json::json!(["Ship it on Friday"])
        );
    }

    /// `agy acp` stores an ask through the generic arm (1.5.32 and 1.6.1): the
    /// typed answers beside the text are what the reopened card shows.
    #[test]
    fn antigravity_ask_question_outcome_reads_the_generic_arms_typed_answers() {
        let outcome = |text: &str, type_url: &str, items: Vec<AntigravityAskItem>| {
            let step = Step {
                status: STEP_STATUS_DONE,
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_000),
                    tool_call: Some(dispatch("ask_question", "{}")),
                    ..Default::default()
                }),
                generic_tool: Some(GenericTool {
                    result: Some(GenericResult {
                        text: text.into(),
                        render: None,
                    }),
                }),
                ..Default::default()
            };
            let payload = AskStepPayload {
                generic_tool: Some(AskGenericTool {
                    result: Some(AskGenericResult {
                        payload: Some(ProtoAny {
                            type_url: type_url.into(),
                            value: AntigravityAskQuestions { items }.encode_to_vec(),
                        }),
                    }),
                }),
            };
            // Concatenated encodings merge, which puts both on one step.
            let bytes = [step.encode_to_vec(), payload.encode_to_vec()].concat();

            let dir = tempfile::tempdir().unwrap();
            write_steps(dir.path(), "test-session", &[]);
            let db = dir.path().join("test-session.db");
            Connection::open(&db)
                .unwrap()
                .execute(
                    "INSERT INTO steps (idx, step_payload) VALUES (0, ?1)",
                    rusqlite::params![bytes],
                )
                .unwrap();
            let steps = read_trajectory(&db, TrajectoryRead::Full).steps;
            step_outcome(&steps[0])
                .expect("an outcome")
                .output
                .expect("a body")
        };
        const TYPE_URL: &str = "type.googleapis.com/exa.cortex.core.tools.AskQuestion";
        let json = |body: String| serde_json::from_str::<serde_json::Value>(&body).unwrap();

        let mut typed = ask_item("Which strategy?", &["(Recommended) Alpha", "Beta"], &[]);
        typed.write_in_response = "Gamma".into();
        let mut multi = ask_item("Which regions?", &["US", "EU", "APAC"], &["2", "3"]);
        multi.is_multi_select = true;
        multi.write_in_response = "Mars".into();
        let answered = json(outcome(
            "A1: Gamma\nA2: EU, APAC, Mars",
            TYPE_URL,
            vec![typed, multi],
        ));
        assert_eq!(answered["declined"], false);
        assert_eq!(
            answered["answers"][0]["selected"],
            serde_json::json!(["Gamma"])
        );
        assert_eq!(answered["answers"][1]["multi_select"], true);
        assert_eq!(
            answered["answers"][1]["selected"],
            serde_json::json!(["EU", "APAC", "Mars"])
        );

        let mut skipped = ask_item("Which strategy?", &["Alpha", "Beta"], &[]);
        skipped.skipped = true;
        assert_eq!(
            json(outcome("A1: User Skipped", TYPE_URL, vec![skipped])),
            serde_json::json!({ "answers": [], "declined": true })
        );

        // Another payload, or none that decodes to a question, keeps the text.
        assert_eq!(
            outcome(
                "A1: Beta",
                "type.googleapis.com/exa.cortex.core.tools.Other",
                vec![ask_item("Q?", &["Alpha", "Beta"], &["2"])],
            ),
            "A1: Beta"
        );
        assert_eq!(outcome("invalid arguments", TYPE_URL, vec![]), "invalid arguments");
    }

    /// Dismissing the card leaves every question skipped with nothing chosen:
    /// that reads as a decline, as the live bridge records it. Dismissing a
    /// later question keeps the earlier answer.
    #[test]
    fn antigravity_ask_question_outcome_reads_a_dismissed_card_as_declined() {
        let skipped = |mut item: AntigravityAskItem| {
            item.skipped = true;
            item
        };
        let (_, all_skipped) = ask_step_outcome(vec![
            skipped(ask_item("Which area first?", &["Backend", "Frontend"], &[])),
            skipped(ask_item("Pick tags", &["Alpha", "Beta"], &[])),
        ]);
        assert_eq!(
            all_skipped,
            serde_json::json!({ "answers": [], "declined": true })
        );

        let (_, partly) = ask_step_outcome(vec![
            ask_item("Which area first?", &["Backend", "Frontend"], &["2"]),
            skipped(ask_item("Pick tags", &["Alpha", "Beta"], &[])),
        ]);
        assert_eq!(partly["declined"], false);
        assert_eq!(
            partly["answers"][0]["selected"],
            serde_json::json!(["Frontend"])
        );
        assert_eq!(partly["answers"][1]["selected"], serde_json::json!([]));
    }

    #[test]
    fn migrate_legacy_session_copies_db_and_brain_and_stays_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let legacy_conv = root.path().join(ACP_SUBDIR).join(SESSIONS_DIR_NAME);
        let legacy_brain = root
            .path()
            .join(ACP_SUBDIR)
            .join(BRAIN_DIR_NAME)
            .join("legacy-1");
        std::fs::create_dir_all(&legacy_conv).unwrap();
        std::fs::create_dir_all(legacy_brain.join("nested")).unwrap();

        let step = Step {
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_000),
                ..Default::default()
            }),
            user_input: Some(UserInput {
                query: "来自旧版 acp server 的会话".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        write_steps(&legacy_conv, "legacy-1", &[step]);
        std::fs::write(
            legacy_conv.join("legacy-1.meta"),
            r#"{"cwd":"/Users/demo/project","mode_id":"yolo"}"#,
        )
        .unwrap();
        std::fs::write(legacy_brain.join("nested").join("note.md"), "artifact").unwrap();

        // 首次迁移：应将 .db 与 brain 迁移至 antigravity-cli，并保留旧目录原件。
        assert!(migrate_legacy_session_to_cli(root.path(), "legacy-1").unwrap());

        let cli_db = root
            .path()
            .join(CLI_SUBDIR)
            .join(SESSIONS_DIR_NAME)
            .join("legacy-1.db");
        let cli_note = root
            .path()
            .join(CLI_SUBDIR)
            .join(BRAIN_DIR_NAME)
            .join("legacy-1")
            .join("nested")
            .join("note.md");
        assert!(cli_db.is_file());
        assert_eq!(std::fs::read_to_string(&cli_note).unwrap(), "artifact");
        assert!(legacy_conv.join("legacy-1.db").is_file());
        assert!(legacy_conv.join("legacy-1.meta").is_file());

        // 迁移后解析器列表不应去重失败或丢失原始工作区 cwd。
        let env = AgentEnv::with_overrides(&[(
            "GEMINI_HOME",
            root.path().to_string_lossy().as_ref(),
        )]);
        let parser = AntigravityParser::for_env(&env);
        let list = parser.list_conversations().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "legacy-1");
        assert_eq!(list[0].folder_path.as_deref(), Some("/Users/demo/project"));
        assert_eq!(
            list[0].title.as_deref(),
            Some("来自旧版 acp server 的会话")
        );

        // 再次调用应保持幂等，不覆盖新目录中后续追加的新步骤。
        let cli_conn = Connection::open(&cli_db).unwrap();
        let new_step = Step {
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_010),
                ..Default::default()
            }),
            planner_response: Some(PlannerResponse {
                response: "新 acp 续聊回复".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        cli_conn
            .execute(
                "INSERT INTO steps (idx, step_payload) VALUES (1, ?1)",
                rusqlite::params![new_step.encode_to_vec()],
            )
            .unwrap();
        drop(cli_conn);

        assert!(!migrate_legacy_session_to_cli(root.path(), "legacy-1").unwrap());
        let detail = parser.get_conversation("legacy-1").unwrap();
        assert_eq!(detail.turns.len(), 2);
    }

    #[test]
    fn migrate_legacy_session_includes_uncheckpointed_wal_data() {
        let root = tempfile::tempdir().unwrap();
        let legacy_conv = root.path().join(ACP_SUBDIR).join(SESSIONS_DIR_NAME);
        std::fs::create_dir_all(&legacy_conv).unwrap();

        let legacy_db = legacy_conv.join("wal-session.db");
        let conn = Connection::open(&legacy_db).unwrap();
        // 启用 WAL 且关闭自动 checkpoint，确保最新提交留在 -wal 中。
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
            [],
        )
        .unwrap();
        let step = Step {
            metadata: Some(StepMetadata {
                created_at: ts(1_700_000_100),
                ..Default::default()
            }),
            user_input: Some(UserInput {
                query: "WAL 未刷盘的消息".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        conn.execute(
            "INSERT INTO steps (idx, step_payload) VALUES (0, ?1)",
            rusqlite::params![step.encode_to_vec()],
        )
        .unwrap();

        // 保持连接打开（WAL 未 checkpoint），执行迁移后目标库应完整包含该消息。
        assert!(migrate_legacy_session_to_cli(root.path(), "wal-session").unwrap());
        drop(conn);

        let cli_db = root
            .path()
            .join(CLI_SUBDIR)
            .join(SESSIONS_DIR_NAME)
            .join("wal-session.db");
        let steps = read_trajectory(&cli_db, TrajectoryRead::Full).steps;
        assert_eq!(steps.len(), 1);
        assert_eq!(
            steps[0].user_input.as_ref().map(|u| u.query.as_str()),
            Some("WAL 未刷盘的消息")
        );
    }

    #[test]
    fn migrate_legacy_session_replaces_empty_placeholder_and_rejects_unsafe_ids() {
        let root = tempfile::tempdir().unwrap();
        let legacy_conv = root.path().join(ACP_SUBDIR).join(SESSIONS_DIR_NAME);
        let cli_conv = root.path().join(CLI_SUBDIR).join(SESSIONS_DIR_NAME);
        std::fs::create_dir_all(&legacy_conv).unwrap();
        std::fs::create_dir_all(&cli_conv).unwrap();

        // 合法旧会话 + 目标 0 字节占位文件：应允许覆盖。
        let step = Step {
            user_input: Some(UserInput {
                query: "恢复内容".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        write_steps(&legacy_conv, "placeholder-1", &[step]);
        std::fs::write(cli_conv.join("placeholder-1.db"), b"").unwrap();
        assert!(migrate_legacy_session_to_cli(root.path(), "placeholder-1").unwrap());
        assert_eq!(
            read_trajectory(&cli_conv.join("placeholder-1.db"), TrajectoryRead::Full)
                .steps
                .len(),
            1
        );

        // 旧会话不存在或为 0 字节时跳过。
        std::fs::write(legacy_conv.join("empty-old.db"), b"").unwrap();
        assert!(!migrate_legacy_session_to_cli(root.path(), "empty-old").unwrap());
        assert!(!migrate_legacy_session_to_cli(root.path(), "missing").unwrap());

        // 非法路径 ID 直接拒绝，不越界访问。
        for bad in ["", ".", "..", "../escape", "a/b", r"a\b"] {
            assert!(
                !migrate_legacy_session_to_cli(root.path(), bad).unwrap(),
                "非法 session_id 应被忽略: {bad:?}"
            );
        }
    }
    /// 1.5.2 stores a dismissed (or stopped) question as a cancelled step with
    /// nothing chosen and no `skipped`: still a decline, not "no selection". A
    /// cancelled step that kept an earlier answer keeps it.
    #[test]
    fn antigravity_ask_question_outcome_reads_a_cancelled_step_as_declined() {
        let (_, cancelled) = ask_step_outcome_with_status(
            STEP_STATUS_CANCELED,
            vec![ask_item("Which area first?", &["Backend", "Frontend"], &[])],
        );
        assert_eq!(
            cancelled,
            serde_json::json!({ "answers": [], "declined": true })
        );

        let (_, partly) = ask_step_outcome_with_status(
            STEP_STATUS_CANCELED,
            vec![
                ask_item("Which area first?", &["Backend", "Frontend"], &["2"]),
                ask_item("Pick tags", &["Alpha", "Beta"], &[]),
            ],
        );
        assert_eq!(partly["declined"], false);
        assert_eq!(
            partly["answers"][0]["selected"],
            serde_json::json!(["Frontend"])
        );
    }

    // -- 1.5.20 sub-agents and checklists (shapes from a real `agy acp` run) --

    const PARENT: &str = "c639982f-303e-48d9-853a-0dadcc585f7a";
    const CHILD: &str = "bd3cabb7-c298-4ced-ac05-8b72585fd4d4";

    fn agent_message(at: i64, sender: &str, recipient: &str, body: &str) -> Step {
        Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            system_message: Some(SystemMessage {
                display: Some(SystemMessageDisplay {
                    body: Some(SystemMessageBody { text: body.into() }),
                }),
                kind: AGENT_MESSAGE_KIND.into(),
                message: Some(TaskMessage {
                    id: format!("msg-{at}"),
                    recipient: recipient.into(),
                    sender: sender.into(),
                    priority: 3,
                }),
            }),
            ..Default::default()
        }
    }

    fn generic_step(at: i64, call: &ChatToolCall, text: &str, render: Option<GenericRender>) -> Step {
        Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: ts(at),
                tool_call: Some(call.clone()),
                ..Default::default()
            }),
            generic_tool: Some(GenericTool {
                result: Some(GenericResult {
                    text: text.into(),
                    render,
                }),
            }),
            ..Default::default()
        }
    }

    fn planner(at: i64, response: &str, tool_calls: Vec<ChatToolCall>) -> Step {
        Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            planner_response: Some(PlannerResponse {
                response: response.into(),
                tool_calls,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// Each reply is named `step-<idx>` by its last step that shows
    /// something, by the row's own `idx` — which an undecodable row ahead of
    /// it puts out of step with its position — for `agy acp`'s fork point.
    #[test]
    fn replies_are_named_by_their_last_steps_idx() {
        let dir = tempfile::tempdir().unwrap();
        let user = |at: i64, query: &str| Step {
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            user_input: Some(UserInput {
                query: query.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let call = ChatToolCall {
            id: "call-1".into(),
            name: "list_dir".into(),
            arguments_json: "{}".into(),
        };
        let rows: Vec<(i64, Vec<u8>)> = vec![
            (0, user(1, "one").encode_to_vec()),
            (1, vec![0xff, 0xff, 0xff]),
            (2, planner(2, "first", Vec::new()).encode_to_vec()),
            (3, user(3, "two").encode_to_vec()),
            (4, planner(4, "", vec![call]).encode_to_vec()),
            (5, planner(5, "second", Vec::new()).encode_to_vec()),
            // A bookkeeping step with nothing to show names nothing.
            (6, Step::default().encode_to_vec()),
        ];
        let conn = Connection::open(dir.path().join("named.db")).unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
            [],
        )
        .unwrap();
        for (idx, payload) in &rows {
            conn.execute(
                "INSERT INTO steps (idx, step_payload) VALUES (?1, ?2)",
                rusqlite::params![idx, payload],
            )
            .unwrap();
        }
        drop(conn);

        let read = read_trajectory(&dir.path().join("named.db"), TrajectoryRead::Full);
        assert_eq!(read.idx, vec![0, 2, 3, 4, 5, 6]);
        let parsed = project_steps_in(&read.steps, Some(&read.idx), None);
        let named: Vec<(&str, Option<&str>)> = parsed
            .turns
            .iter()
            .map(|turn| (turn.id.as_str(), turn.agent_message_id.as_deref()))
            .collect();
        assert_eq!(
            named,
            vec![
                ("agy-0-user", None),
                ("agy-0", Some("step-2")),
                ("agy-2-user", None),
                ("agy-1", Some("step-5")),
            ]
        );
        // Steps read without their `idx` name nothing.
        assert!(project_steps(&read.steps)
            .turns
            .iter()
            .all(|turn| turn.agent_message_id.is_none()));
    }

    fn write_parent_reference(dir: &Path, session_id: &str, parent: &str) {
        let conn = Connection::open(dir.join(format!("{session_id}.db"))).unwrap();
        conn.execute(
            "CREATE TABLE trajectory_metadata_blob (id TEXT DEFAULT 'main', data BLOB, PRIMARY KEY (id))",
            [],
        )
        .unwrap();
        let meta = TrajectoryMetadata {
            parent_conversation_id: parent.into(),
            workspace_uris: vec!["file:///work/proj".into()],
            ..Default::default()
        };
        conn.execute(
            "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
            [meta.encode_to_vec()],
        )
        .unwrap();
    }

    fn invoke_call() -> ChatToolCall {
        ChatToolCall {
            id: "call_invoke".into(),
            name: INVOKE_SUBAGENT_TOOL_NAME.into(),
            arguments_json: r#"{"Model":"flash","Prompt":"List the files","Role":"File Researcher","TypeName":"research"}"#.into(),
        }
    }

    fn launched(child: &str) -> GenericRender {
        GenericRender {
            subject: Some(GenericRenderSubject {
                subagent: Some(LaunchedSubagent {
                    conversation_id: child.into(),
                    role: "File Researcher".into(),
                    type_name: "research".into(),
                }),
            }),
            details: None,
        }
    }

    /// An `invoke_subagent` call is the Agent card: renamed, its PascalCase
    /// arguments in the card's keys, the child named on its meta, and its
    /// result the child's report — not the harness's launch receipt. The
    /// report's own step renders nothing of its own.
    #[test]
    fn a_subagent_launch_is_an_agent_card_reading_the_childs_report() {
        let dir = tempfile::tempdir().unwrap();
        let call = invoke_call();
        let steps = vec![
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_000),
                    ..Default::default()
                }),
                user_input: Some(UserInput {
                    query: "survey the repo".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            planner(1_700_000_001, "", vec![call.clone()]),
            generic_step(
                1_700_000_002,
                &call,
                "Created At: 2026-11-30T09:58:40+08:00\nCompleted At: 2026-11-30T09:58:43+08:00\nCreated the following subagent:\n{}",
                Some(launched(CHILD)),
            ),
            planner(1_700_000_003, "Waiting for the report.", Vec::new()),
            agent_message(1_700_000_004, CHILD, PARENT, "Two files: README.md, main.py"),
            planner(1_700_000_005, "Done.", Vec::new()),
        ];
        write_steps(dir.path(), PARENT, &steps);
        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        let blocks: Vec<&ContentBlock> = detail.turns.iter().flat_map(|t| &t.blocks).collect();
        let (name, input, meta) = blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolUse {
                    tool_name,
                    input_preview,
                    meta,
                    ..
                } => Some((tool_name, input_preview, meta)),
                _ => None,
            })
            .unwrap();
        assert_eq!(name, "Agent");
        let input: serde_json::Value = serde_json::from_str(input.as_deref().unwrap()).unwrap();
        assert_eq!(
            input,
            serde_json::json!({
                "description": "File Researcher",
                "prompt": "List the files",
                "subagent_type": "research",
                "model": "flash",
            })
        );
        assert_eq!(
            meta.as_ref().unwrap()[SUBAGENT_META_KEY]["childSessionId"],
            CHILD
        );
        let output = blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    is_error,
                    ..
                } if id == "call_invoke" => Some((output_preview.clone(), *is_error)),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            output,
            (
                Some(subagent_lifecycle_marker(CHILD, Some("Two files: README.md, main.py"))),
                false
            )
        );
        let marker: serde_json::Value = serde_json::from_str(
            output
                .0
                .as_deref()
                .unwrap()
                .strip_prefix(crate::parsers::claude::BACKGROUND_TASK_MARKER)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            marker,
            serde_json::json!({
                "task_id": CHILD,
                "status": "completed",
                "summary": null,
                "result": "Two files: README.md, main.py",
            })
        );
        // The report reached the card; it is not repeated as text anywhere.
        let texts: Vec<&str> = blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, ["survey the repo", "Waiting for the report.", "Done."]);
    }

    /// The child's own trajectory: hidden from the listing (it names its
    /// parent), its task from the parent is its user turn, and its work fills
    /// the parent's Agent card.
    #[test]
    fn a_subagent_trajectory_is_listed_under_its_parent_and_fills_the_card() {
        let dir = tempfile::tempdir().unwrap();
        let call = invoke_call();
        write_steps(
            dir.path(),
            PARENT,
            &[
                Step {
                    metadata: Some(StepMetadata {
                        created_at: ts(1_700_000_000),
                        ..Default::default()
                    }),
                    user_input: Some(UserInput {
                        query: "survey the repo".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                planner(1_700_000_001, "", vec![call.clone()]),
                generic_step(1_700_000_002, &call, "Created the following subagent", Some(launched(CHILD))),
            ],
        );
        let ls = ChatToolCall {
            id: "call_ls".into(),
            name: "run_command".into(),
            arguments_json: r#"{"CommandLine":"ls"}"#.into(),
        };
        write_steps(
            dir.path(),
            CHILD,
            &[
                agent_message(1_700_000_003, PARENT, CHILD, "List the files"),
                planner(1_700_000_004, "Listing.", vec![ls.clone()]),
                generic_step(
                    1_700_000_005,
                    &ls,
                    "Created At: 2026-11-30T10:00:01+08:00\nCompleted At: 2026-11-30T10:00:02+08:00\nREADME.md",
                    None,
                ),
                planner(1_700_000_006, "Reported.", Vec::new()),
            ],
        );
        write_parent_reference(dir.path(), CHILD, PARENT);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let listed = parser.list_conversations().unwrap();
        let child = listed.iter().find(|c| c.id == CHILD).unwrap();
        assert_eq!(child.parent_id.as_deref(), Some(PARENT));
        assert_eq!(child.title.as_deref(), Some("List the files"));
        assert_eq!(listed.iter().find(|c| c.id == PARENT).unwrap().parent_id, None);

        let child_detail = parser.get_conversation(CHILD).unwrap();
        assert!(matches!(child_detail.turns[0].role, TurnRole::User));

        let detail = parser.get_conversation(PARENT).unwrap();
        let stats = detail
            .turns
            .iter()
            .flat_map(|t| &t.blocks)
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    agent_stats,
                    ..
                } if id == "call_invoke" => agent_stats.clone(),
                _ => None,
            })
            .expect("the child's work fills the card");
        assert_eq!(stats.agent_type.as_deref(), Some("research"));
        assert_eq!(stats.tool_calls.len(), 1);
        assert_eq!(stats.tool_calls[0].tool_name, "run_command");
        assert_eq!(stats.tool_calls[0].output_preview.as_deref(), Some("README.md"));
        let shape: Vec<&str> = stats.timeline.iter().map(|e| e.entry_type.as_str()).collect();
        assert_eq!(shape, ["text", "tool_call", "text"]);
        // The card opens the child through its meta, which the frontend reads
        // as Antigravity's; grok's stats key stays empty.
        assert_eq!(stats.child_session_id, None);
    }

    /// `update_steps` keeps its own name and arguments — the frontend turns it
    /// into the plan card — and its receipt loses the harness's clock lines.
    #[test]
    fn update_steps_keeps_its_checklist_and_drops_the_clock_lines() {
        let call = ChatToolCall {
            id: "call_steps".into(),
            name: "update_steps".into(),
            arguments_json: r#"{"steps":[{"status":"in_progress","title":"Investigate"}]}"#.into(),
        };
        let parsed = project_steps(&[
            planner(1, "", vec![call.clone()]),
            generic_step(
                2,
                &call,
                "Created At: 2026-11-30T09:58:39+08:00\nCompleted At: 2026-11-30T09:58:43+08:00\nOK",
                None,
            ),
        ]);
        let blocks = &parsed.turns[0].blocks;
        assert!(matches!(
            &blocks[0],
            ContentBlock::ToolUse { tool_name, input_preview: Some(input), .. }
                if tool_name == "update_steps" && input.contains("\"steps\"")
        ));
        assert!(matches!(
            &blocks[1],
            ContentBlock::ToolResult { output_preview: Some(out), .. } if out == "OK"
        ));
    }

    /// agy's file tools name their arguments in PascalCase; the cards read
    /// Claude's keys.
    #[test]
    fn native_file_tools_take_the_cards_keys() {
        let parsed = project_steps(&[planner(
            1,
            "",
            vec![
                ChatToolCall {
                    id: "r".into(),
                    name: "read_file".into(),
                    arguments_json: r#"{"Path":"/w/a.ts","StartLine":5,"EndLine":9}"#.into(),
                },
                ChatToolCall {
                    id: "w".into(),
                    name: "write_file".into(),
                    arguments_json: r#"{"Path":"/w/n.txt","Content":"hello"}"#.into(),
                },
                ChatToolCall {
                    id: "e".into(),
                    name: "edit_file".into(),
                    arguments_json: r#"{"Path":"/w/n.txt","Target":"hello","Replacement":"hi"}"#.into(),
                },
                // 1.5.22's multi-site form.
                ChatToolCall {
                    id: "m".into(),
                    name: "edit_file".into(),
                    arguments_json: r#"{"Path":"/w/n.txt","Edits":[{"Target":"a","Replacement":"A"},{"Target":"z","Replacement":"Z"}]}"#.into(),
                },
            ],
        )]);
        let inputs: Vec<serde_json::Value> = parsed.turns[0]
            .blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolUse { input_preview, .. } => {
                    serde_json::from_str(input_preview.as_deref()?).ok()
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            inputs,
            [
                serde_json::json!({"file_path":"/w/a.ts","StartLine":5,"EndLine":9,"offset":5,"limit":5}),
                serde_json::json!({"file_path":"/w/n.txt","content":"hello"}),
                serde_json::json!({"file_path":"/w/n.txt","old_string":"hello","new_string":"hi"}),
                serde_json::json!({"file_path":"/w/n.txt","old_string":"a\n⋯\nz","new_string":"A\n⋯\nZ"}),
            ]
        );
        // An `Edits` list it cannot read whole is left as it is.
        let broken = serde_json::json!({"Path": "/w/n.txt", "Edits": [{"Target": "a"}]});
        assert_eq!(
            canonical_file_tool_input("edit_file", &broken),
            Some(serde_json::json!({"file_path": "/w/n.txt", "Edits": [{"Target": "a"}]}))
        );
        assert_eq!(
            canonical_file_tool_input("run_command", &serde_json::json!({"Path": "/x"})),
            None
        );
    }

    /// A turn boundary between the launch's announcement and its result still
    /// names the child on the launch's card.
    #[test]
    fn a_launch_settled_in_a_later_turn_still_names_its_child() {
        let call = invoke_call();
        let parsed = project_steps(&[
            planner(1, "", vec![call.clone()]),
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(2),
                    ..Default::default()
                }),
                user_input: Some(UserInput {
                    query: "and then?".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            generic_step(3, &call, "Created", Some(launched(CHILD))),
        ]);
        let meta = parsed.turns[0]
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolUse { meta, .. } => meta.clone(),
                _ => None,
            })
            .expect("the launch's card carries the child");
        assert_eq!(meta[SUBAGENT_META_KEY]["childSessionId"], CHILD);
        // No report yet: launched, its result pending — never "done".
        let pending = parsed
            .turns
            .iter()
            .flat_map(|t| &t.blocks)
            .find_map(|b| match b {
                ContentBlock::ToolResult { output_preview, .. } => output_preview.clone(),
                _ => None,
            })
            .unwrap();
        assert_eq!(pending, subagent_lifecycle_marker(CHILD, None));
        assert!(pending.contains(r#""status":null"#));
    }

    #[test]
    fn the_timing_header_strip_takes_only_a_leading_run() {
        const A: &str = "2026-11-30T09:58:39+08:00";
        assert_eq!(
            strip_tool_timing_header(&format!("Created At: {A}\nCompleted At: {A}\nbody")),
            "body"
        );
        assert_eq!(
            strip_tool_timing_header(&format!("Created At: {A}\nstill running")),
            "still running"
        );
        assert_eq!(strip_tool_timing_header(&format!("Created At: {A}")), "");
        assert_eq!(
            strip_tool_timing_header(&format!("body\nCreated At: {A}\n")),
            format!("body\nCreated At: {A}\n")
        );
        assert_eq!(strip_tool_timing_header(&format!("Completed At: {A}\nx")), "x");
        // A command's own output that happens to start the same way stays.
        assert_eq!(
            strip_tool_timing_header("Created At: the dawn of time\nx"),
            "Created At: the dawn of time\nx"
        );
    }

    #[test]
    fn subagent_launches_pair_each_call_with_the_child_it_created() {
        let dir = tempfile::tempdir().unwrap();
        let call = invoke_call();
        write_steps(
            dir.path(),
            PARENT,
            &[
                planner(1, "", vec![call.clone()]),
                generic_step(2, &call, "Created", Some(launched(CHILD))),
            ],
        );
        assert_eq!(
            subagent_launches(dir.path(), PARENT),
            vec![("call_invoke".to_string(), CHILD.to_string())]
        );
        assert!(subagent_launches(dir.path(), "../escape").is_empty());
    }

    // --- items (`read_events`) ----------------------------------------------

    fn events_of(steps: &[Step]) -> Vec<AgentEvent> {
        let parsed = project_steps(steps);
        turn_events("sess", "seg", parsed.turns.clone(), &parsed)
    }

    fn turn_ends(events: &[AgentEvent]) -> Vec<(StopReason, Option<Failure>)> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted {
                    stop_reason,
                    failure,
                    ..
                } => Some((*stop_reason, failure.clone())),
                _ => None,
            })
            .collect()
    }

    fn a_tool_round_trip() -> Vec<Step> {
        let call = ChatToolCall {
            id: "call-1".into(),
            name: "run_command".into(),
            arguments_json: r#"{"command":"ls"}"#.into(),
        };
        vec![
            prompt_step(1_700_000_000, "list the files"),
            planner(1_700_000_001, "Running it now.", vec![call.clone()]),
            Step {
                metadata: Some(StepMetadata {
                    created_at: ts(1_700_000_002),
                    tool_call: Some(call),
                    ..Default::default()
                }),
                run_command: Some(RunCommand {
                    command_line: "ls -la".into(),
                    combined_output: Some(RunCommandOutput {
                        full: "a.txt\nb.txt".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ]
    }

    #[test]
    fn a_tool_round_trip_is_one_turn_with_the_call_whole() {
        use codeg_protocol::agent::ItemBody;

        let events = events_of(&a_tool_round_trip());
        let started = events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnStarted { .. }))
            .count();
        assert_eq!(started, 1);
        assert_eq!(turn_ends(&events), [(StopReason::EndTurn, None)]);
        let calls: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => match &item.body {
                    ItemBody::ToolCall(call) => Some((item.id.as_str(), call)),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1, "the result is the call's, not an item");
        assert!(calls[0].0.ends_with(":sess:tool:call-1"), "{}", calls[0].0);
        assert!(calls[0]
            .1
            .output
            .as_deref()
            .is_some_and(|output| output.contains("a.txt")));
        // The prompt, the reply and the call.
        let items = events
            .iter()
            .filter(|event| matches!(event, AgentEvent::ItemUpsert { .. }))
            .count();
        assert_eq!(items, 3);
    }

    #[test]
    fn items_are_the_same_on_every_read() {
        assert_eq!(
            events_of(&a_tool_round_trip()),
            events_of(&a_tool_round_trip())
        );
    }

    #[test]
    fn a_round_that_ends_on_a_failure_line_ends_in_its_failure() {
        let events = events_of(&[
            prompt_step(1_700_000_000, "hi"),
            error_step(1_700_000_004, true),
            prompt_step(1_700_000_010, "again"),
            reply_step(1_700_000_011, "Hello."),
        ]);
        let ends = turn_ends(&events);
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[0].0, StopReason::Error);
        let failure = ends[0].1.as_ref().expect("failure");
        // A location the service won't serve is a refusal, not a sign-out.
        assert_eq!(failure.class, FailureClass::Policy);
        assert_eq!(failure.message, REFUSAL_TEXT);
        assert_eq!(failure.native_code.as_deref(), Some("PERMISSION_DENIED"));
        assert_eq!(ends[1], (StopReason::EndTurn, None));
    }

    /// A prompt that reads as nothing leaves the round with no opener: the
    /// leading turn still ends in the failure it ended on.
    #[test]
    fn a_leading_round_ends_in_its_failure() {
        let events = events_of(&[prompt_step(1_700_000_000, ""), error_step(1_700_000_004, true)]);
        let ends = turn_ends(&events);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, StopReason::Error);
        assert_eq!(
            ends[0].1.as_ref().map(|failure| failure.class),
            Some(FailureClass::Policy)
        );
    }

    fn cancelled_reply(at: i64, text: &str) -> Step {
        Step {
            status: STEP_STATUS_CANCELED,
            ..reply_step(at, text)
        }
    }

    #[test]
    fn a_cancelled_step_ends_its_round_unless_the_model_went_on() {
        let stopped = events_of(&[
            prompt_step(1_700_000_000, "go"),
            cancelled_reply(1_700_000_001, "Working on"),
            prompt_step(1_700_000_010, "again"),
            reply_step(1_700_000_011, "Done."),
        ]);
        assert_eq!(
            turn_ends(&stopped),
            [(StopReason::Cancelled, None), (StopReason::EndTurn, None)]
        );

        let went_on = events_of(&[
            prompt_step(1_700_000_000, "go"),
            cancelled_reply(1_700_000_001, "Working on"),
            reply_step(1_700_000_002, "Picked it up again."),
        ]);
        assert_eq!(turn_ends(&went_on), [(StopReason::EndTurn, None)]);
    }

    #[test]
    fn a_turn_the_agent_is_woken_into_is_an_agent_turn() {
        use codeg_protocol::agent::TurnOrigin;

        let events = events_of(&[
            prompt_step(1_700_000_000, "start the child"),
            reply_step(1_700_000_001, "Started."),
            agent_message(1_700_000_002, CHILD, PARENT, "done"),
            reply_step(1_700_000_003, "The child finished."),
        ]);
        let origins: Vec<TurnOrigin> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnStarted { origin, .. } => Some(*origin),
                _ => None,
            })
            .collect();
        assert_eq!(origins, [TurnOrigin::Prompt, TurnOrigin::Agent]);
        assert_eq!(turn_ends(&events).len(), 2);
    }

    fn origins_of(events: &[AgentEvent]) -> Vec<codeg_protocol::agent::TurnOrigin> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnStarted { origin, .. } => Some(*origin),
                _ => None,
            })
            .collect()
    }

    /// A wake is a turn of the agent's own also when it fails at once or draws
    /// nothing before the next prompt.
    #[test]
    fn a_wake_opens_its_turn_whatever_the_turn_drew() {
        use codeg_protocol::agent::TurnOrigin;

        let failed = events_of(&[
            prompt_step(1_700_000_000, "start the child"),
            reply_step(1_700_000_001, "Started."),
            agent_message(1_700_000_002, CHILD, PARENT, "done"),
            error_step(1_700_000_003, true),
        ]);
        assert_eq!(origins_of(&failed), [TurnOrigin::Prompt, TurnOrigin::Agent]);
        let ends = turn_ends(&failed);
        assert_eq!(ends[0], (StopReason::EndTurn, None));
        assert_eq!(ends[1].0, StopReason::Error);

        let empty = events_of(&[
            prompt_step(1_700_000_000, "start the child"),
            reply_step(1_700_000_001, "Started."),
            agent_message(1_700_000_002, CHILD, PARENT, "done"),
            prompt_step(1_700_000_010, "and now?"),
            reply_step(1_700_000_011, "All done."),
        ]);
        assert_eq!(
            origins_of(&empty),
            [TurnOrigin::Prompt, TurnOrigin::Agent, TurnOrigin::Prompt]
        );
    }

    /// A wake whose round a cancelled step ended before it drew anything still
    /// ends cancelled: the marker that opens it carries the cancel.
    #[test]
    fn a_wake_cancelled_before_it_drew_anything_ends_cancelled() {
        use codeg_protocol::agent::TurnOrigin;

        let events = events_of(&[
            prompt_step(1_700_000_000, "start the child"),
            reply_step(1_700_000_001, "Started."),
            agent_message(1_700_000_002, CHILD, PARENT, "done"),
            cancelled_reply(1_700_000_003, ""),
        ]);
        assert_eq!(origins_of(&events), [TurnOrigin::Prompt, TurnOrigin::Agent]);
        assert_eq!(
            turn_ends(&events),
            [(StopReason::EndTurn, None), (StopReason::Cancelled, None)]
        );
    }

    /// In a child that had yielded, its parent's next task is both a wake and
    /// a prompt: it opens one turn, the agent's, with the task as its message.
    #[test]
    fn a_task_that_wakes_a_child_opens_one_agent_turn() {
        use codeg_protocol::agent::{ItemBody, TurnOrigin, UserMessageSource};

        let parsed = project_steps_in(
            &[
                agent_message(1_700_000_000, PARENT, CHILD, "do the task"),
                reply_step(1_700_000_001, "Done."),
                agent_message(1_700_000_002, PARENT, CHILD, "now this"),
                reply_step(1_700_000_003, "Also done."),
            ],
            None,
            Some(PARENT),
        );
        let events = turn_events("sess", "seg", parsed.turns.clone(), &parsed);
        assert_eq!(origins_of(&events), [TurnOrigin::Prompt, TurnOrigin::Agent]);
        let sources: Vec<UserMessageSource> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => match &item.body {
                    ItemBody::UserMessage { source, .. } => Some(*source),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(sources, [UserMessageSource::Prompt, UserMessageSource::Agent]);
    }

    fn user_step(at: i64, query: &str) -> Step {
        Step {
            metadata: Some(StepMetadata {
                created_at: ts(at),
                ..Default::default()
            }),
            user_input: Some(UserInput {
                query: query.into(),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn billed_planner(
        at: i64,
        response: &str,
        usage: (u64, u64, u64, u64),
        response_id: &str,
        tool_calls: Vec<ChatToolCall>,
    ) -> Step {
        let (input, output, cache_read, cache_write) = usage;
        Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: ts(at),
                model_usage: Some(ModelUsageStats {
                    input_tokens: input,
                    output_tokens: output,
                    cache_read_tokens: cache_read,
                    cache_write_tokens: cache_write,
                    response_id: response_id.into(),
                }),
                model_info: Some(ModelInfo {
                    model_name: "gemini-3.8-flash-high".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            planner_response: Some(PlannerResponse {
                response: response.into(),
                tool_calls,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn swarm_call(id: &str, action: &str) -> ChatToolCall {
        ChatToolCall {
            id: id.into(),
            name: SWARM_TOOL_NAME.into(),
            arguments_json: format!(r#"{{"action":"{action}","brief":"do work"}}"#),
        }
    }

    fn swarm_step(at: i64, status: i32, call: &ChatToolCall, workers: &[&str]) -> Step {
        Step {
            status,
            metadata: Some(StepMetadata {
                created_at: ts(at),
                tool_call: Some(call.clone()),
                ..Default::default()
            }),
            generic_tool: Some(GenericTool {
                result: Some(GenericResult {
                    text: "Added worker".into(),
                    render: Some(GenericRender {
                        subject: None,
                        details: Some(GenericRenderDetails {
                            swarm_workers: workers
                                .iter()
                                .map(|id| SwarmWorker {
                                    conversation_id: (*id).into(),
                                })
                                .collect(),
                            ..Default::default()
                        }),
                    }),
                }),
            }),
            ..Default::default()
        }
    }

    /// Encode a `GenericResult` containing one separate tag-10 `details` block
    /// per worker id, matching agy's wire format for multi-worker `swarm add`.
    fn swarm_step_split_details(at: i64, call: &ChatToolCall, workers: &[&str]) -> Step {
        let mut render_bytes = Vec::new();
        for id in workers {
            let details = GenericRenderDetails {
                swarm_workers: vec![SwarmWorker {
                    conversation_id: (*id).into(),
                }],
                ..Default::default()
            };
            prost::encoding::message::encode(10, &details, &mut render_bytes);
        }
        let merged_render = GenericRender::decode(render_bytes.as_slice()).unwrap();
        Step {
            status: STEP_STATUS_DONE,
            metadata: Some(StepMetadata {
                created_at: ts(at),
                tool_call: Some(call.clone()),
                ..Default::default()
            }),
            generic_tool: Some(GenericTool {
                result: Some(GenericResult {
                    text: "Spawned workers".into(),
                    render: Some(merged_render),
                }),
            }),
            ..Default::default()
        }
    }

    fn write_fork_refs(dir: &Path, session_id: &str, refs: &[(&str, i64)]) {
        let conn = Connection::open(dir.join(format!("{session_id}.db"))).unwrap();
        conn.execute(
            "CREATE TABLE IF NOT EXISTS parent_references (idx INTEGER PRIMARY KEY, data BLOB)",
            [],
        )
        .unwrap();
        for (idx, (traj_id, cutoff)) in refs.iter().enumerate() {
            let pr = ParentReference {
                trajectory_id: (*traj_id).into(),
                cutoff_step_idx: *cutoff,
                reference_type: TRAJECTORY_REFERENCE_SUBAGENT_FORK,
            };
            conn.execute(
                "INSERT INTO parent_references (idx, data) VALUES (?1, ?2)",
                rusqlite::params![idx as i64, pr.encode_to_vec()],
            )
            .unwrap();
        }
    }

    fn total_input_output(detail: &ConversationDetail) -> (u64, u64) {
        let u = detail
            .session_stats
            .as_ref()
            .and_then(|s| s.total_usage.as_ref())
            .cloned()
            .unwrap_or_default();
        (u.input_tokens, u.output_tokens)
    }

    fn invoke_launch_call(id: &str) -> ChatToolCall {
        ChatToolCall {
            id: id.into(),
            name: INVOKE_SUBAGENT_TOOL_NAME.into(),
            arguments_json: r#"{"TypeName":"research","Role":"Helper","Prompt":"go"}"#.into(),
        }
    }

    fn invoke_launch_step(at: i64, status: i32, call: &ChatToolCall, child: &str, text: &str) -> Step {
        generic_step(at, call, text, Some(launched(child))).tap_status(status)
    }

    trait StepTestExt: Sized {
        fn tap_status(mut self, status: i32) -> Self {
            self.set_status(status);
            self
        }
        fn set_status(&mut self, status: i32);
    }

    impl StepTestExt for Step {
        fn set_status(&mut self, status: i32) {
            self.status = status;
        }
    }

    #[test]
    fn direct_invoke_subagent_reuses_child_read_for_card_and_usage() {
        let dir = tempfile::tempdir().unwrap();
        let call = invoke_launch_call("call_inv");
        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "investigate"),
                billed_planner(1_700_000_001, "Launching.", (100, 20, 50, 0), "p-1", vec![call.clone()]),
                invoke_launch_step(1_700_000_002, STEP_STATUS_DONE, &call, CHILD, "Created"),
            ],
        );
        let cmd = ChatToolCall {
            id: "cmd_1".into(),
            name: "run_command".into(),
            arguments_json: r#"{"CommandLine":"echo hi"}"#.into(),
        };
        write_steps(
            dir.path(),
            CHILD,
            &[
                agent_message(1_700_000_003, PARENT, CHILD, "Run check"),
                billed_planner(1_700_000_004, "Checking.", (400, 80, 900, 10), "c-1", vec![cmd.clone()]),
                generic_step(1_700_000_005, &cmd, "hi", None),
                billed_planner(1_700_000_010, "Done.", (50, 15, 0, 0), "c-2", vec![]),
            ],
        );
        write_parent_reference(dir.path(), CHILD, PARENT);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let listed = parser.list_conversations().unwrap();
        let parent_summary = listed.iter().find(|c| c.id == PARENT).unwrap();
        // `ended_at` stays at parent's own latest step (1_700_000_002), not child's (1_700_000_010).
        assert_eq!(parent_summary.ended_at, ts(1_700_000_002).unwrap().to_utc());

        let detail = parser.get_conversation(PARENT).unwrap();
        // Parent's assistant turn absorbs child's billed rounds (all four counters).
        let usage = detail
            .session_stats
            .as_ref()
            .and_then(|s| s.total_usage.as_ref())
            .expect("total_usage");
        assert_eq!(usage.input_tokens, 550);
        assert_eq!(usage.output_tokens, 115);
        assert_eq!(usage.cache_read_input_tokens, 950);
        assert_eq!(usage.cache_creation_input_tokens, 10);
        // Context window occupancy stays strictly parent's own latest step (100 + 50 = 150).
        assert_eq!(
            detail.session_stats.as_ref().unwrap().context_window_used_tokens,
            Some(150)
        );
        // Card `agent_stats` is populated from the same single child read.
        let stats = detail
            .turns
            .iter()
            .flat_map(|t| &t.blocks)
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    agent_stats,
                    ..
                } if id == "call_inv" => agent_stats.clone(),
                _ => None,
            })
            .expect("agent_stats populated");
        assert_eq!(stats.agent_type.as_deref(), Some("research"));
        assert_eq!(stats.tool_calls.len(), 1);
    }

    /// A forked conversation repeats its source's steps, launches included; the
    /// children stay the source's. Their cards still fill, their spend is not
    /// the fork's.
    #[test]
    fn a_forked_conversation_keeps_the_cards_of_inherited_launches() {
        let dir = tempfile::tempdir().unwrap();
        let call = invoke_launch_call("call_inherited");
        let steps = [
            user_step(1_700_000_000, "investigate"),
            billed_planner(1_700_000_001, "Launching.", (100, 20, 0, 0), "p-1", vec![call.clone()]),
            invoke_launch_step(1_700_000_002, STEP_STATUS_DONE, &call, CHILD, "Created"),
        ];
        write_steps(dir.path(), PARENT, &steps);
        write_steps(dir.path(), "fork-of-parent", &steps);
        write_steps(
            dir.path(),
            CHILD,
            &[billed_planner(1_700_000_004, "Done.", (400, 80, 0, 0), "c-1", vec![])],
        );
        write_parent_reference(dir.path(), CHILD, PARENT);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        for (id, expected) in [(PARENT, (500, 100)), ("fork-of-parent", (100, 20))] {
            let detail = parser.get_conversation(id).unwrap();
            assert_eq!(total_input_output(&detail), expected, "{id}");
            let stats = detail
                .turns
                .iter()
                .flat_map(|t| &t.blocks)
                .find_map(|b| match b {
                    ContentBlock::ToolResult { agent_stats, .. } => agent_stats.clone(),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{id}: the launch card reads its child"));
            assert_eq!(stats.agent_type.as_deref(), Some("research"));
            assert_eq!(stats.timeline.len(), 1);
        }
    }

    #[test]
    fn swarm_add_variants_and_non_add_guards() {
        let dir = tempfile::tempdir().unwrap();
        let c_single = swarm_call("sw_single", "add");
        let c_tasks = swarm_call("sw_tasks", "add");
        let c_fork = swarm_call("sw_fork", "add");
        let c_kill = swarm_call("sw_kill", "kill");
        let c_model = swarm_call("sw_model", "model");
        let c_manage = ChatToolCall {
            id: "sw_manage".into(),
            name: "manage_subagents".into(),
            arguments_json: r#"{"action":"add"}"#.into(),
        };
        let c_fail = swarm_call("sw_fail", "add");

        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "fan out"),
                billed_planner(
                    1_700_000_001,
                    "Adding workers.",
                    (10, 5, 0, 0),
                    "p-1",
                    vec![
                        c_single.clone(),
                        c_tasks.clone(),
                        c_fork.clone(),
                        c_kill.clone(),
                        c_model.clone(),
                        c_manage.clone(),
                        c_fail.clone(),
                    ],
                ),
                swarm_step(1_700_000_002, STEP_STATUS_DONE, &c_single, &["w-single"]),
                swarm_step_split_details(1_700_000_003, &c_tasks, &["w-t1", "w-t2"]),
                swarm_step(1_700_000_004, STEP_STATUS_DONE, &c_fork, &["w-fork"]),
                swarm_step(1_700_000_005, STEP_STATUS_DONE, &c_kill, &["w-killed"]),
                swarm_step(1_700_000_006, STEP_STATUS_DONE, &c_model, &["w-modeled"]),
                swarm_step(1_700_000_007, STEP_STATUS_DONE, &c_manage, &["w-managed"]),
                swarm_step(1_700_000_008, STEP_STATUS_ERROR, &c_fail, &["w-failed"]),
            ],
        );

        let write_child = |id: &str, input: u64, rid: &str| {
            write_steps(
                dir.path(),
                id,
                &[billed_planner(1_700_000_010, "ok", (input, 1, 0, 0), rid, vec![])],
            );
            write_parent_reference(dir.path(), id, PARENT);
        };
        write_child("w-single", 100, "r-s");
        write_child("w-t1", 200, "r-t1");
        write_child("w-t2", 300, "r-t2");
        write_child("w-fork", 400, "r-f");
        write_child("w-killed", 9000, "r-k");
        write_child("w-modeled", 9000, "r-m");
        write_child("w-managed", 9000, "r-mg");
        write_child("w-failed", 9000, "r-fl");

        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        assert_eq!(total_input_output(&detail), (10 + 100 + 200 + 300 + 400, 5 + 4));
        // None of the swarm / manage calls produce `agent_stats`.
        assert!(detail
            .turns
            .iter()
            .flat_map(|t| &t.blocks)
            .all(|b| !matches!(
                b,
                ContentBlock::ToolResult {
                    agent_stats: Some(_),
                    ..
                }
            )));
    }

    #[test]
    fn nested_swarm_add_and_invoke_subagent_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let sw_root = swarm_call("sw_root", "add");
        let inv_root = invoke_launch_call("inv_root");
        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "root"),
                billed_planner(1_700_000_001, "go", (10, 1, 0, 0), "p-0", vec![sw_root.clone(), inv_root.clone()]),
                swarm_step(1_700_000_002, STEP_STATUS_DONE, &sw_root, &["w1"]),
                invoke_launch_step(1_700_000_003, STEP_STATUS_DONE, &inv_root, "inv1", "ok"),
            ],
        );

        // root -> w1 -> h1 (h1.parent == root)
        let sw_w1 = swarm_call("sw_w1", "add");
        write_steps(
            dir.path(),
            "w1",
            &[
                billed_planner(1_700_000_004, "spawning", (20, 2, 0, 0), "w1-0", vec![sw_w1.clone()]),
                swarm_step(1_700_000_005, STEP_STATUS_DONE, &sw_w1, &["h1"]),
            ],
        );
        write_parent_reference(dir.path(), "w1", PARENT);
        write_steps(
            dir.path(),
            "h1",
            &[billed_planner(1_700_000_006, "done", (30, 3, 0, 0), "h1-0", vec![])],
        );
        write_parent_reference(dir.path(), "h1", PARENT);

        // root -> inv1 -> w2 -> h2 (h2.parent == inv1)
        let sw_inv1 = swarm_call("sw_inv1", "add");
        write_steps(
            dir.path(),
            "inv1",
            &[
                billed_planner(1_700_000_007, "spawning", (40, 4, 0, 0), "i1-0", vec![sw_inv1.clone()]),
                swarm_step(1_700_000_008, STEP_STATUS_DONE, &sw_inv1, &["w2"]),
            ],
        );
        write_parent_reference(dir.path(), "inv1", PARENT);
        let sw_w2 = swarm_call("sw_w2", "add");
        write_steps(
            dir.path(),
            "w2",
            &[
                billed_planner(1_700_000_009, "spawning", (50, 5, 0, 0), "w2-0", vec![sw_w2.clone()]),
                swarm_step(1_700_000_010, STEP_STATUS_DONE, &sw_w2, &["h2"]),
            ],
        );
        write_parent_reference(dir.path(), "w2", "inv1");
        write_steps(
            dir.path(),
            "h2",
            &[billed_planner(1_700_000_011, "done", (60, 6, 0, 0), "h2-0", vec![])],
        );
        write_parent_reference(dir.path(), "h2", "inv1");

        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        assert_eq!(total_input_output(&detail), (210, 21));
    }

    #[test]
    fn ownership_checks_and_borrowed_edge_does_not_shadow_true_parent() {
        let dir = tempfile::tempdir().unwrap();
        let sw_s1 = swarm_call("sw_s1", "add");
        let sw_s2 = swarm_call("sw_s2", "add");
        let sw_orphan = swarm_call("sw_orphan", "add");
        let sw_foreign = swarm_call("sw_foreign", "add");
        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "root"),
                billed_planner(
                    1_700_000_001,
                    "go",
                    (1, 0, 0, 0),
                    "p-0",
                    vec![sw_s1.clone(), sw_s2.clone(), sw_orphan.clone(), sw_foreign.clone()],
                ),
                swarm_step(1_700_000_002, STEP_STATUS_DONE, &sw_s1, &["s1"]),
                swarm_step(1_700_000_003, STEP_STATUS_DONE, &sw_s2, &["s2"]),
                swarm_step(1_700_000_004, STEP_STATUS_DONE, &sw_orphan, &["orphan"]),
                swarm_step(1_700_000_005, STEP_STATUS_DONE, &sw_foreign, &["foreign"]),
            ],
        );

        // Standalone (no parent_conversation_id) and foreign-parented sessions are rejected.
        write_steps(
            dir.path(),
            "orphan",
            &[billed_planner(1_700_000_006, "no", (5000, 0, 0, 0), "o-0", vec![])],
        );
        write_steps(
            dir.path(),
            "foreign",
            &[billed_planner(1_700_000_007, "no", (6000, 0, 0, 0), "f-0", vec![])],
        );
        write_parent_reference(dir.path(), "foreign", "unrelated-root");

        // `s1` carries a borrowed edge to `s2`'s child `g` (`g.parent == s2`).
        let sw_borrow = swarm_call("sw_borrow", "add");
        write_steps(
            dir.path(),
            "s1",
            &[
                billed_planner(1_700_000_008, "s1", (10, 0, 0, 0), "s1-0", vec![sw_borrow.clone()]),
                swarm_step(1_700_000_009, STEP_STATUS_DONE, &sw_borrow, &["g"]),
            ],
        );
        write_parent_reference(dir.path(), "s1", PARENT);

        let inv_real = invoke_launch_call("inv_real");
        write_steps(
            dir.path(),
            "s2",
            &[
                billed_planner(1_700_000_010, "s2", (20, 0, 0, 0), "s2-0", vec![inv_real.clone()]),
                invoke_launch_step(1_700_000_011, STEP_STATUS_DONE, &inv_real, "g", "ok"),
            ],
        );
        write_parent_reference(dir.path(), "s2", PARENT);

        write_steps(
            dir.path(),
            "g",
            &[billed_planner(1_700_000_012, "g", (30, 0, 0, 0), "g-0", vec![])],
        );
        write_parent_reference(dir.path(), "g", "s2");

        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        assert_eq!(total_input_output(&detail), (1 + 10 + 20 + 30, 0));
    }

    #[test]
    fn cycles_terminate_and_deep_chains_have_no_hard_cap() {
        // Cycle: root -> a -> b -> a, and a -> root
        let cycle_dir = tempfile::tempdir().unwrap();
        let sw_r = swarm_call("sw_r", "add");
        write_steps(
            cycle_dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "cycle"),
                billed_planner(1_700_000_001, "go", (1, 0, 0, 0), "r-0", vec![sw_r.clone()]),
                swarm_step(1_700_000_002, STEP_STATUS_DONE, &sw_r, &["a"]),
            ],
        );
        let sw_a = swarm_call("sw_a", "add");
        let sw_a_back = swarm_call("sw_a_back", "add");
        write_steps(
            cycle_dir.path(),
            "a",
            &[
                billed_planner(1_700_000_003, "a", (10, 0, 0, 0), "a-0", vec![sw_a.clone(), sw_a_back.clone()]),
                swarm_step(1_700_000_004, STEP_STATUS_DONE, &sw_a, &["b"]),
                swarm_step(1_700_000_005, STEP_STATUS_DONE, &sw_a_back, &[PARENT]),
            ],
        );
        write_parent_reference(cycle_dir.path(), "a", PARENT);
        let sw_b = swarm_call("sw_b", "add");
        write_steps(
            cycle_dir.path(),
            "b",
            &[
                billed_planner(1_700_000_006, "b", (20, 0, 0, 0), "b-0", vec![sw_b.clone()]),
                swarm_step(1_700_000_007, STEP_STATUS_DONE, &sw_b, &["a"]),
            ],
        );
        write_parent_reference(cycle_dir.path(), "b", "a");
        let detail = AntigravityParser::with_base_dir(cycle_dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        assert_eq!(total_input_output(&detail), (31, 0));

        // 20-level deep chain (> 16): zero silent truncation
        let deep_dir = tempfile::tempdir().unwrap();
        let depth = 20usize;
        let ids: Vec<String> = (0..=depth).map(|i| format!("n{i}")).collect();
        for i in 0..=depth {
            let mut steps = Vec::new();
            if i == 0 {
                steps.push(user_step(1_700_000_000, "deep"));
            }
            if i < depth {
                let c = swarm_call(&format!("sw_{i}"), "add");
                steps.push(billed_planner(
                    1_700_000_001 + i as i64 * 2,
                    "next",
                    (10, 0, 0, 0),
                    &format!("rid-{i}"),
                    vec![c.clone()],
                ));
                steps.push(swarm_step(
                    1_700_000_002 + i as i64 * 2,
                    STEP_STATUS_DONE,
                    &c,
                    &[ids[i + 1].as_str()],
                ));
            } else {
                steps.push(billed_planner(
                    1_700_000_001 + i as i64 * 2,
                    "leaf",
                    (10, 0, 0, 0),
                    &format!("rid-{i}"),
                    vec![],
                ));
            }
            write_steps(deep_dir.path(), &ids[i], &steps);
            if i > 0 {
                write_parent_reference(deep_dir.path(), &ids[i], &ids[i - 1]);
            }
        }
        let deep_detail = AntigravityParser::with_base_dir(deep_dir.path().to_path_buf())
            .get_conversation(&ids[0])
            .unwrap();
        assert_eq!(total_input_output(&deep_detail), ((depth as u64 + 1) * 10, 0));
    }

    #[test]
    fn fork_parent_references_cutoff_dedup_and_card_slice() {
        let dir = tempfile::tempdir().unwrap();
        let inv_fork = invoke_launch_call("inv_fork");
        let sw_legacy = swarm_call("sw_legacy", "add");
        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "root"),
                billed_planner(1_700_000_001, "go", (5, 0, 0, 0), "", vec![inv_fork.clone()]),
                invoke_launch_step(1_700_000_002, STEP_STATUS_DONE, &inv_fork, "forked", "ok"),
            ],
        );

        let inherited_cmd = ChatToolCall {
            id: "old_cmd".into(),
            name: "run_command".into(),
            arguments_json: r#"{"CommandLine":"old"}"#.into(),
        };
        let own_cmd = ChatToolCall {
            id: "new_cmd".into(),
            name: "run_command".into(),
            arguments_json: r#"{"CommandLine":"new"}"#.into(),
        };
        // Steps 0..=5 are inherited (cutoff max = 5 across rows [2, 5]).
        // Even with empty response_id, steps <= 5 are skipped for billing,
        // launch edges, and card stats; steps > 5 with empty response_id count.
        write_steps(
            dir.path(),
            "forked",
            &[
                user_step(1_700_000_000, "inherited"),                                     // 0
                billed_planner(1_700_000_001, "old1", (1000, 0, 0, 0), "", vec![inherited_cmd.clone()]), // 1
                generic_step(1_700_000_002, &inherited_cmd, "old out", None),              // 2
                billed_planner(1_700_000_003, "old2", (2000, 0, 0, 0), "", vec![sw_legacy.clone()]),     // 3
                swarm_step(1_700_000_004, STEP_STATUS_DONE, &sw_legacy, &["legacy_child"]), // 4
                Step::default(),                                                           // 5
                billed_planner(1_700_000_006, "own", (77, 7, 0, 0), "", vec![own_cmd.clone()]),          // 6
                generic_step(1_700_000_007, &own_cmd, "new out", None),                    // 7
            ],
        );
        write_parent_reference(dir.path(), "forked", PARENT);
        write_fork_refs(dir.path(), "forked", &[("traj-a", 2), ("traj-b", 5)]);

        // `legacy_child` must not be traversed because its launch edge was at idx 4 <= cutoff 5.
        write_steps(
            dir.path(),
            "legacy_child",
            &[billed_planner(1_700_000_008, "skip", (9999, 0, 0, 0), "", vec![])],
        );
        write_parent_reference(dir.path(), "legacy_child", PARENT);

        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        assert_eq!(total_input_output(&detail), (5 + 77, 7));

        let stats = detail
            .turns
            .iter()
            .flat_map(|t| &t.blocks)
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    agent_stats,
                    ..
                } if id == "inv_fork" => agent_stats.clone(),
                _ => None,
            })
            .expect("forked card stats");
        assert_eq!(stats.tool_calls.len(), 1);
        assert_eq!(stats.tool_calls[0].output_preview.as_deref(), Some("new out"));

        // Verify missing `parent_references` table degrades cleanly to None.
        let conn = Connection::open(dir.path().join("legacy_child.db")).unwrap();
        assert_eq!(read_fork_cutoff(&conn), None);

        // Directly verify `read_fork_cutoff` edge cases:
        // cutoff == 0 with non-empty trajectory_id => Some(0);
        // empty proto3 blob => None;
        // negative cutoff_step_idx => None.
        let edge_db = dir.path().join("cutoff_edges.db");
        let econn = Connection::open(&edge_db).unwrap();
        econn
            .execute(
                "CREATE TABLE parent_references (idx INTEGER PRIMARY KEY, data BLOB)",
                [],
            )
            .unwrap();
        econn
            .execute(
                "INSERT INTO parent_references (idx, data) VALUES (0, ?1)",
                [ParentReference {
                    trajectory_id: "src".into(),
                    cutoff_step_idx: 0,
                    reference_type: TRAJECTORY_REFERENCE_FORK,
                }
                .encode_to_vec()],
            )
            .unwrap();
        assert_eq!(read_fork_cutoff(&econn), Some(0));
        econn.execute("DELETE FROM parent_references", []).unwrap();
        econn
            .execute(
                "INSERT INTO parent_references (idx, data) VALUES (0, ?1)",
                [Vec::<u8>::new()],
            )
            .unwrap();
        assert_eq!(read_fork_cutoff(&econn), None);
        econn.execute("DELETE FROM parent_references", []).unwrap();
        econn
            .execute(
                "INSERT INTO parent_references (idx, data) VALUES (0, ?1)",
                [ParentReference {
                    trajectory_id: "src".into(),
                    cutoff_step_idx: -1,
                    reference_type: TRAJECTORY_REFERENCE_FORK,
                }
                .encode_to_vec()],
            )
            .unwrap();
        assert_eq!(read_fork_cutoff(&econn), None);
        // A reference that is not a fork (1 = prune) inherits nothing.
        econn.execute("DELETE FROM parent_references", []).unwrap();
        econn
            .execute(
                "INSERT INTO parent_references (idx, data) VALUES (0, ?1)",
                [ParentReference {
                    trajectory_id: "src".into(),
                    cutoff_step_idx: 4,
                    reference_type: 1,
                }
                .encode_to_vec()],
            )
            .unwrap();
        assert_eq!(read_fork_cutoff(&econn), None);

        // Non-contiguous step indices with cutoff = 5 skip idx <= 5 and keep idx > 5.
        let sparse_path = dir.path().join("sparse_fork.db");
        let sconn = Connection::open(&sparse_path).unwrap();
        sconn
            .execute(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
                [],
            )
            .unwrap();
        for (idx, input) in [(2_i64, 1000_u64), (5, 2000), (10, 44), (14, 55)] {
            sconn
                .execute(
                    "INSERT INTO steps (idx, step_payload) VALUES (?1, ?2)",
                    rusqlite::params![
                        idx,
                        billed_planner(1_700_000_000 + idx, "s", (input, 0, 0, 0), "", vec![])
                            .encode_to_vec()
                    ],
                )
                .unwrap();
        }
        drop(sconn);
        write_fork_refs(dir.path(), "sparse_fork", &[("traj-sparse", 5)]);
        write_parent_reference(dir.path(), "sparse_fork", PARENT);
        let sparse = read_child_trajectory("sparse_fork", &sparse_path, false).unwrap();
        let sparse_inputs: Vec<u64> = sparse.rounds.iter().map(|(_, _, u)| u.input_tokens).collect();
        assert_eq!(sparse_inputs, vec![44, 55]);
    }

    #[test]
    fn non_empty_response_id_dedup_across_parent_children_and_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let sw1 = swarm_call("sw1", "add");
        let sw2 = swarm_call("sw2", "add");
        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "root"),
                billed_planner(1_700_000_001, "go", (10, 0, 0, 0), " shared-root ", vec![sw1.clone(), sw2.clone()]),
                swarm_step(1_700_000_002, STEP_STATUS_DONE, &sw1, &["c1"]),
                swarm_step(1_700_000_003, STEP_STATUS_DONE, &sw2, &["c2"]),
            ],
        );
        write_steps(
            dir.path(),
            "c1",
            &[
                billed_planner(1_700_000_004, "dup-root", (1000, 0, 0, 0), "shared-root", vec![]),
                billed_planner(1_700_000_005, "sib", (20, 0, 0, 0), "shared-sib", vec![]),
                billed_planner(1_700_000_006, "empty-a", (30, 0, 0, 0), "", vec![]),
            ],
        );
        write_parent_reference(dir.path(), "c1", PARENT);
        write_steps(
            dir.path(),
            "c2",
            &[
                billed_planner(1_700_000_007, "dup-sib", (2000, 0, 0, 0), " shared-sib ", vec![]),
                billed_planner(1_700_000_008, "empty-b", (40, 0, 0, 0), "", vec![]),
                billed_planner(1_700_000_009, "uniq", (50, 0, 0, 0), "uniq-c2", vec![]),
            ],
        );
        write_parent_reference(dir.path(), "c2", PARENT);

        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        assert_eq!(total_input_output(&detail), (10 + 20 + 30 + 40 + 50, 0));
    }

    #[test]
    fn parent_with_no_assistant_turn_folds_child_spend_to_session_total() {
        let dir = tempfile::tempdir().unwrap();
        write_steps(
            dir.path(),
            "c_only",
            &[billed_planner(1_700_000_002, "spent", (123, 45, 0, 0), "only-1", vec![])],
        );
        write_parent_reference(dir.path(), "c_only", PARENT);

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let mut parsed = SessionParse {
            turns: vec![MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: "agy-0-user".into(),
                role: TurnRole::User,
                blocks: vec![ContentBlock::Text {
                    text: "prompt".into(),
                }],
                timestamp: ts(1_700_000_000).unwrap().to_utc().unwrap(),
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: None,
                agent_message_id: None,
            }],
            launched_children: vec!["c_only".into()],
            ..Default::default()
        };
        parser.attach_subagent_stats(PARENT, &mut parsed);
        let mut unplaced = TurnUsage::default();
        for (at, usage) in &parsed.spend_elsewhere {
            if !crate::parsers::add_usage_to_turn_current_at(&mut parsed.turns, *at, usage) {
                unplaced.input_tokens += usage.input_tokens;
                unplaced.output_tokens += usage.output_tokens;
            }
        }
        let stats = crate::parsers::add_unplaced_usage_to_total(
            compute_session_stats(&parsed.turns),
            &unplaced,
        )
        .unwrap();
        assert_eq!(stats.total_usage.as_ref().unwrap().input_tokens, 123);
        assert_eq!(stats.total_usage.as_ref().unwrap().output_tokens, 45);
        assert_eq!(stats.total_tokens, Some(168));
    }

    #[test]
    fn child_cache_invalidates_on_wal_growth() {
        let dir = tempfile::tempdir().unwrap();
        let sw = swarm_call("sw_wal", "add");
        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "wal test"),
                billed_planner(1_700_000_001, "go", (1, 0, 0, 0), "p-wal", vec![sw.clone()]),
                swarm_step(1_700_000_002, STEP_STATUS_DONE, &sw, &["wal_child"]),
            ],
        );

        let child_db = dir.path().join("wal_child.db");
        let writer = Connection::open(&child_db).unwrap();
        writer
            .pragma_update(None, "journal_mode", "WAL")
            .unwrap();
        writer
            .pragma_update(None, "wal_autocheckpoint", 0i64)
            .unwrap();
        writer
            .execute(
                "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_payload BLOB)",
                [],
            )
            .unwrap();
        writer
            .execute(
                "CREATE TABLE trajectory_metadata_blob (id TEXT DEFAULT 'main', data BLOB, PRIMARY KEY (id))",
                [],
            )
            .unwrap();
        let meta = TrajectoryMetadata {
            parent_conversation_id: PARENT.into(),
            ..Default::default()
        };
        writer
            .execute(
                "INSERT INTO trajectory_metadata_blob (id, data) VALUES ('main', ?1)",
                [meta.encode_to_vec()],
            )
            .unwrap();
        writer
            .execute(
                "INSERT INTO steps (idx, step_payload) VALUES (0, ?1)",
                [billed_planner(1_700_000_003, "one", (100, 10, 0, 0), "w-1", vec![]).encode_to_vec()],
            )
            .unwrap();

        let parser = AntigravityParser::with_base_dir(dir.path().to_path_buf());
        let first = parser.get_conversation(PARENT).unwrap();
        assert_eq!(total_input_output(&first), (101, 10));

        // Append a second billed step into the WAL sidecar without checkpointing `.db`.
        writer
            .execute(
                "INSERT INTO steps (idx, step_payload) VALUES (1, ?1)",
                [billed_planner(1_700_000_004, "two", (200, 20, 0, 0), "w-2", vec![]).encode_to_vec()],
            )
            .unwrap();

        let second = parser.get_conversation(PARENT).unwrap();
        assert_eq!(total_input_output(&second), (301, 30));
    }

    #[test]
    fn missing_empty_and_traversal_child_dbs_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let sw_missing = swarm_call("sw_missing", "add");
        let sw_empty = swarm_call("sw_empty", "add");
        let sw_traversal = swarm_call("sw_traversal", "add");
        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "robust"),
                billed_planner(
                    1_700_000_001,
                    "go",
                    (42, 8, 0, 0),
                    "p-r",
                    vec![sw_missing.clone(), sw_empty.clone(), sw_traversal.clone()],
                ),
                swarm_step(1_700_000_002, STEP_STATUS_DONE, &sw_missing, &["does-not-exist"]),
                swarm_step(1_700_000_003, STEP_STATUS_DONE, &sw_empty, &["zero-byte"]),
                swarm_step(1_700_000_004, STEP_STATUS_DONE, &sw_traversal, &["../escape"]),
            ],
        );
        std::fs::write(dir.path().join("zero-byte.db"), []).unwrap();

        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        assert_eq!(total_input_output(&detail), (42, 8));
    }

    #[test]
    fn compacted_status_5_launch_with_empty_result_text_still_attributes_usage() {
        let dir = tempfile::tempdir().unwrap();
        let inv = invoke_launch_call("inv_compact");
        let sw = swarm_call("sw_compact", "add");
        let mut compacted_swarm = swarm_step(1_700_000_003, 5, &sw, &["sw_child"]);
        compacted_swarm
            .generic_tool
            .as_mut()
            .unwrap()
            .result
            .as_mut()
            .unwrap()
            .text
            .clear();
        write_steps(
            dir.path(),
            PARENT,
            &[
                user_step(1_700_000_000, "compacted"),
                billed_planner(1_700_000_001, "launching", (10, 2, 0, 0), "p-c", vec![inv.clone(), sw.clone()]),
                // Status 5 (compacted) with empty `result.text` — `step_outcome` returns None.
                invoke_launch_step(1_700_000_002, 5, &inv, "inv_child", ""),
                compacted_swarm,
            ],
        );
        write_steps(
            dir.path(),
            "inv_child",
            &[billed_planner(1_700_000_004, "inv done", (300, 30, 0, 0), "ic-1", vec![])],
        );
        write_parent_reference(dir.path(), "inv_child", PARENT);
        write_steps(
            dir.path(),
            "sw_child",
            &[billed_planner(1_700_000_005, "sw done", (400, 40, 0, 0), "sc-1", vec![])],
        );
        write_parent_reference(dir.path(), "sw_child", PARENT);

        let detail = AntigravityParser::with_base_dir(dir.path().to_path_buf())
            .get_conversation(PARENT)
            .unwrap();
        assert_eq!(total_input_output(&detail), (710, 72));
    }
}
