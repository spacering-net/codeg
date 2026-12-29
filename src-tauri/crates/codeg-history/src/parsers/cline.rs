use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};
use codeg_protocol::agent::{Failure, FailureClass, StopReason};
use serde::Deserialize;

use crate::history_events::{
    events_from_messages, AgentEvent, BlockCtx, ConvertHooks, ItemId, ItemIdScheme, NativeIds,
    TurnCtx, TurnId,
};
use crate::models::{
    AgentType, ContentBlock, ConversationDetail, ConversationSummary, MessageRole, MessageTurn,
    TurnRole, TurnUsage, UnifiedMessage,
};

use super::{
    add_unplaced_usage_to_total, add_usage_to_turn_current_at, backfill_turn_durations,
    compute_session_stats, folder_name_from_path, title_from_user_text, truncate_str, AgentEnv,
    AgentParser, ParseError,
};

// ---------------------------------------------------------------------------
// On-disk JSON structures — cline 3.x session store
// ---------------------------------------------------------------------------
//
// cline 3.x keeps one directory per session under `~/.cline/data/sessions/`:
//
//   sessions/<id>/<id>.json            the manifest (below)
//   sessions/<id>/<id>.messages.json   the transcript
//   sessions/<id>/<other>.messages.json  one per agent-team teammate
//   sessions/<id>/<id>.compaction.json   compacted history, when one exists
//
// `db/sessions.db` indexes the same records and is the only place a spawned
// SUB-agent is written — those get a row and a sibling messages file, never a
// manifest of their own. Listing manifests therefore yields exactly the root
// sessions, which is what the index's own `rootOnly` filter selects, without
// codeg opening a live SQLite store owned by another process.
//
// The pre-3.x layout (`state/taskHistory.json` + `tasks/<id>/`) is still read
// as a fallback so history written by an older cline does not disappear.

/// `sessions/<id>/<id>.json`. Mirrors the columns of the `sessions` table;
/// only the fields codeg surfaces are declared.
#[derive(Debug, Default, Deserialize)]
struct SessionManifest {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    ended_at: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    metadata: Option<SessionMetadata>,
    #[serde(default)]
    messages_path: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct SessionMetadata {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    git: Option<SessionGit>,
    /// What closed the session, when something other than its own process
    /// did; see [`session_summary`]. Untyped, because a value of any other
    /// type would fail the whole manifest and hide the session.
    #[serde(default)]
    terminal_marker_source: Option<serde_json::Value>,
}

/// The `terminal_marker_source` cline stamps on a session it closed because the
/// process that owned it was gone (`reconcileDeadSessions`).
const STALE_SESSION_RECONCILER: &str = "stale_session_reconciler";

#[derive(Debug, Default, Deserialize)]
struct SessionGit {
    #[serde(default)]
    branch: Option<String>,
}

/// `sessions/<id>/<id>.messages.json`.
#[derive(Debug, Default, Deserialize)]
struct SessionMessagesFile {
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    messages: Vec<SessionMessage>,
}

/// The same file read for its shape alone — how many messages, and when it
/// was last written. Used by the listing, which needs neither the bodies nor
/// the allocations they cost.
#[derive(Debug, Default, Deserialize)]
struct SessionMessagesCount {
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    messages: Vec<serde::de::IgnoredAny>,
}

/// One entry of the transcript's `messages` array. cline stores the model
/// conversation itself, so the content blocks are Anthropic-shaped (`text`,
/// `thinking`, `tool_use`, `tool_result`) and tool results arrive as
/// `role:"user"` messages.
#[derive(Debug, Deserialize)]
struct SessionMessage {
    /// cline's own id for the message (`msg_…`, a uuid, `error_<uuid>` on a
    /// display-only failure). Untyped for the reason `metadata` is: an id of
    /// another type must not fail the whole file.
    #[serde(default)]
    id: serde_json::Value,
    role: String,
    #[serde(default)]
    content: serde_json::Value,
    #[serde(default)]
    ts: Option<i64>,
    #[serde(default, rename = "modelInfo")]
    model_info: Option<SessionModelInfo>,
    #[serde(default)]
    metrics: Option<SessionMetrics>,
    /// Kept untyped: only `displayOnly` and `displayRole` are read, and a shape
    /// change in any other key must not fail the whole file —
    /// `read_messages_as` turns a parse error into an empty transcript.
    #[serde(default)]
    metadata: serde_json::Value,
}

impl SessionMessage {
    /// Whether cline keeps this message out of every transcript it shows.
    ///
    /// cline injects user-role messages that are meant for the model, not the
    /// reader, and flags them `metadata.displayRole: "system"`: hook context
    /// blocks, the compaction summary, and (since 3.0.69) the nudge "Previous
    /// turn ended unexpectedly. Continue from where you left off." that it
    /// sends once when the AI SDK reports a finish reason it does not
    /// recognise. `"status"` is the other role it never shows. Its TUI
    /// hydration skips both (`apps/cli/src/tui/utils/hydrate-messages.ts`),
    /// reading the role trimmed and lowercased like the SDK's
    /// `resolveMessageDisplayRole`. None of these carries a `<user_input>`
    /// wrapper, so without this check they would surface as text the user
    /// typed (the nudge lands between the two halves of one reply).
    fn is_hidden_from_display(&self) -> bool {
        self.metadata
            .get("displayRole")
            .and_then(serde_json::Value::as_str)
            .map(|role| role.trim().to_lowercase())
            .is_some_and(|role| role == "system" || role == "status")
    }

    /// cline 3.0.65+ records a FAILED run as an extra `role:"assistant"`
    /// message whose text is the error (`"API key expired."`), flagged
    /// `metadata: {displayOnly: true, displayRole: "error"}`. It is not part of
    /// the model conversation — cline keeps it out of agent state, compaction
    /// and its own ACP history replay ("do not present display-only failures as
    /// assistant responses"), and a live ACP turn never sends it as a message.
    /// Live, the failure usually comes back as the `session/prompt` error, but
    /// cline only checks for one after the turn's `send()` settles, so an error
    /// event that arrives later is missed and the turn answers `end_turn` (seen
    /// on 3.0.71 and 3.0.72 with a hub daemon an earlier process left running);
    /// this record is written either way. Rendering it would put the error in the
    /// model's mouth on every reopen, the same trap as the `<synthetic>` /
    /// `isApiErrorMessage` records `parsers::claude` and `parsers::qoder` turn
    /// into a failure line instead — which is what [`Self::display_error`]
    /// feeds.
    fn is_display_only(&self) -> bool {
        self.metadata
            .get("displayOnly")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    }

    /// The error a display-only `displayRole: "error"` message reports.
    fn display_error(&self) -> Option<String> {
        if self
            .metadata
            .get("displayRole")
            .and_then(serde_json::Value::as_str)
            != Some("error")
        {
            return None;
        }
        match &self.content {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Array(blocks) => Some(
                blocks
                    .iter()
                    .filter(|block| block.get("type").and_then(|t| t.as_str()) == Some("text"))
                    .filter_map(|block| block.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct SessionModelInfo {
    #[serde(default)]
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionMetrics {
    #[serde(default)]
    input_tokens: Option<u64>,
    /// Excludes reasoning tokens since cline 3.0.66 (upstream #14426 subtracts
    /// them so its own totals stop counting them twice), and neither session
    /// file records the reasoning count, so a reasoning model's output reads
    /// lower here than in older transcripts: a 50-token completion with 30 of
    /// reasoning is stored as 50 by 3.0.65 and as 20 by 3.0.67.
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_read_tokens: Option<u64>,
    #[serde(default)]
    cache_write_tokens: Option<u64>,
}

// ---------------------------------------------------------------------------
// On-disk JSON structures — pre-3.x task store (fallback)
// ---------------------------------------------------------------------------

/// One entry in `~/.cline/data/state/taskHistory.json`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskHistoryEntry {
    id: String,
    ts: i64,
    task: Option<String>,
    #[allow(dead_code)]
    tokens_in: Option<u64>,
    #[allow(dead_code)]
    tokens_out: Option<u64>,
    #[allow(dead_code)]
    total_cost: Option<f64>,
    cwd_on_task_initialization: Option<String>,
    #[serde(default)]
    model_id: Option<String>,
}

/// `task_metadata.json` – we only need `model_usage`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskMetadata {
    #[serde(default)]
    model_usage: Vec<ModelUsageEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelUsageEntry {
    model_id: Option<String>,
    #[allow(dead_code)]
    model_provider_id: Option<String>,
}

/// One message in `api_conversation_history.json`.
#[derive(Debug, Deserialize)]
struct ApiMessage {
    role: String,
    #[serde(default)]
    content: serde_json::Value,
    ts: Option<i64>,
    #[serde(default, rename = "modelInfo")]
    model_info: Option<ApiModelInfo>,
    #[serde(default)]
    metrics: Option<ApiMetrics>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiModelInfo {
    model_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiMetrics {
    tokens: Option<ApiTokenMetrics>,
}

#[derive(Debug, Deserialize)]
struct ApiTokenMetrics {
    #[serde(default)]
    prompt: Option<u64>,
    #[serde(default)]
    completion: Option<u64>,
    #[serde(default)]
    cached: Option<u64>,
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

pub fn cline_data_dir() -> PathBuf {
    cline_data_dir_for_env(&AgentEnv::inherited())
}

/// The data dir of the Cline launched with `env`, by Cline's own rule
/// (`resolveClineDataDir`): `CLINE_DATA_DIR`, else `<CLINE_DIR>/data`, else
/// `~/.cline/data`, each value trimmed.
pub fn cline_data_dir_for_env(env: &AgentEnv) -> PathBuf {
    let set = |key: &str| {
        env.var(key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    if let Some(data_dir) = set("CLINE_DATA_DIR") {
        return PathBuf::from(data_dir);
    }
    set("CLINE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".cline")
        })
        .join("data")
}

fn ts_to_datetime(ts: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ts).single().unwrap_or_default()
}

pub struct ClineParser {
    base_dir: PathBuf,
}

impl Default for ClineParser {
    fn default() -> Self {
        Self::new()
    }
}

impl ClineParser {
    pub fn new() -> Self {
        Self::for_env(&AgentEnv::inherited())
    }

    /// The history of the Cline launched with `env`.
    pub fn for_env(env: &AgentEnv) -> Self {
        Self {
            base_dir: cline_data_dir_for_env(env),
        }
    }

    /// Test-only constructor that lets callers point the parser at a fixture
    /// directory instead of `~/.cline/data`.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        Self { base_dir }
    }

    fn sessions_dir(&self) -> PathBuf {
        self.base_dir.join("sessions")
    }

    fn read_manifest(&self, session_id: &str) -> Option<SessionManifest> {
        let path = self
            .sessions_dir()
            .join(session_id)
            .join(format!("{session_id}.json"));
        let raw = fs::read_to_string(path).ok()?;
        let mut manifest: SessionManifest = serde_json::from_str(&raw).ok()?;
        // A manifest whose `session_id` is missing or disagrees with its own
        // directory is still readable — the directory name is the id every
        // other path is built from, and the id codeg recorded as `external_id`.
        if manifest.session_id != session_id {
            manifest.session_id = session_id.to_string();
        }
        Some(manifest)
    }

    /// The transcript, and the file it was read from (`None` when none read).
    fn read_messages(&self, manifest: &SessionManifest) -> (SessionMessagesFile, Option<PathBuf>) {
        self.read_messages_from(manifest)
    }

    fn read_messages_as<T: Default + serde::de::DeserializeOwned>(
        &self,
        manifest: &SessionManifest,
    ) -> T {
        self.read_messages_from(manifest).0
    }

    fn read_messages_from<T: Default + serde::de::DeserializeOwned>(
        &self,
        manifest: &SessionManifest,
    ) -> (T, Option<PathBuf>) {
        let id = &manifest.session_id;
        // The conventional path wins over the manifest's own `messages_path`:
        // that field records the ABSOLUTE path the writing process saw, which
        // stops being true the moment the store moves — `CLINE_DIR`, a
        // restored backup, a test fixture. The recorded path stays as the
        // fallback, for a layout this convention does not predict.
        let conventional = self
            .sessions_dir()
            .join(id)
            .join(format!("{id}.messages.json"));
        let candidates = [
            Some(conventional),
            manifest
                .messages_path
                .as_deref()
                .map(|p| p.trim())
                .filter(|p| !p.is_empty())
                .map(PathBuf::from),
        ];
        for path in candidates.into_iter().flatten() {
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            if let Ok(parsed) = serde_json::from_str::<T>(&raw) {
                return (parsed, Some(path));
            }
        }
        (T::default(), None)
    }

    /// Every root session in the 3.x store, newest-first ordering left to the
    /// caller. A directory without a readable manifest is skipped rather than
    /// failing the listing — a session being written right now is the common
    /// case, and one unreadable session must not hide the rest.
    fn list_session_store(&self) -> Vec<ConversationSummary> {
        let Ok(entries) = fs::read_dir(self.sessions_dir()) else {
            return Vec::new();
        };

        let mut summaries = Vec::new();
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let Some(session_id) = entry.file_name().to_str().map(String::from) else {
                continue;
            };
            let Some(manifest) = self.read_manifest(&session_id) else {
                continue;
            };
            // Counting, not rendering: `SessionMessagesCount` drops every
            // message body on the floor, so listing a store does not
            // materialize every transcript in it.
            let counted = self.read_messages_as::<SessionMessagesCount>(&manifest);
            summaries.push(session_summary(
                &manifest,
                counted.updated_at.as_deref(),
                counted.messages.len() as u32,
            ));
        }
        summaries
    }

    /// What this session's sub-agents and agent-team teammates spent:
    /// `(when, usage)` per billed reply.
    ///
    /// Each writes its own `sessions/<id>/<agent>.messages.json` beside the
    /// session's transcript (a spawned sub-agent gets a `sessions.db` row and
    /// such a file, never a manifest of its own, so it is never a conversation),
    /// and nothing read their `metrics`. Every sibling transcript counts, read
    /// or referenced or not.
    fn teammate_spend(
        &self,
        manifest: &SessionManifest,
        main_transcript: Option<&std::path::Path>,
    ) -> Vec<(DateTime<Utc>, TurnUsage)> {
        let session_id = &manifest.session_id;
        let dir = self.sessions_dir().join(session_id);
        // The session's own transcript is not a teammate's: the file it was
        // actually read from, and the conventional name either way.
        let own = dir.join(format!("{session_id}.messages.json"));
        let same_file = |a: &std::path::Path, b: &std::path::Path| {
            a == b
                || matches!(
                    (fs::canonicalize(a), fs::canonicalize(b)),
                    (Ok(a), Ok(b)) if a == b
                )
        };
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".messages.json"))
                    && !same_file(path, &own)
                    && !main_transcript.is_some_and(|main| same_file(path, main))
            })
            .collect();
        files.sort();
        let mut spend = Vec::new();
        for file in files {
            let Some(transcript) = fs::read_to_string(&file)
                .ok()
                .and_then(|raw| serde_json::from_str::<SessionMessagesFile>(&raw).ok())
            else {
                continue;
            };
            for msg in &transcript.messages {
                let (Some(metrics), Some(at)) = (
                    &msg.metrics,
                    msg.ts.filter(|ts| *ts > 0).map(ts_to_datetime),
                ) else {
                    continue;
                };
                spend.push((at, session_usage(metrics)));
            }
        }
        spend
    }

    /// The session's transcript as messages, one per turn it renders, keyed
    /// by cline's own message ids ([`record_key`]): what both
    /// [`Self::session_detail`] and `read_events` read.
    fn session_transcript(&self, manifest: &SessionManifest) -> SessionTranscript {
        let (file, main_transcript) = self.read_messages(manifest);
        let manifest_model = non_empty(manifest.model.clone());

        // A message without a usable `ts` inherits the previous one's instead
        // of `now`: stamping the current time mid-transcript reorders a
        // reopened session and makes every gap look like it happened today.
        let mut last_ts = manifest
            .started_at
            .as_deref()
            .and_then(parse_iso8601)
            .unwrap_or_else(Utc::now);

        let mut messages: Vec<UnifiedMessage> = Vec::new();
        let mut keys = HashSet::new();
        // Billed calls no rendered reply carries: `(when, usage)`.
        let mut spend_elsewhere: Vec<(DateTime<Utc>, TurnUsage)> = Vec::new();

        for (index, msg) in file.messages.iter().enumerate() {
            let timestamp = match msg.ts.filter(|ts| *ts > 0).map(ts_to_datetime) {
                Some(ts) => {
                    last_ts = ts;
                    ts
                }
                None => last_ts,
            };
            let key = record_key(msg.id.as_str(), index, &mut keys);
            if msg.is_display_only() {
                // A FAILED run closes its round on the error, as the failure
                // line rather than as the model's reply.
                if let Some(failure) = msg
                    .display_error()
                    .filter(|error| !error.trim().is_empty())
                    .and_then(|error| super::turn_error_message(key, &error, timestamp))
                {
                    messages.push(failure);
                }
                continue;
            }
            if msg.is_hidden_from_display() {
                continue;
            }

            match msg.role.as_str() {
                "assistant" => {
                    let blocks = parse_content_blocks(&msg.content, clean_session_text);
                    if blocks.is_empty() {
                        // Nothing to render, but the call was billed.
                        if let Some(metrics) = &msg.metrics {
                            spend_elsewhere.push((timestamp, session_usage(metrics)));
                        }
                        continue;
                    }
                    let model = msg
                        .model_info
                        .as_ref()
                        .and_then(|info| non_empty(info.id.clone()))
                        .or_else(|| manifest_model.clone());
                    messages.push(UnifiedMessage {
                        usage: msg.metrics.as_ref().map(session_usage),
                        model,
                        ..plain_message(key, MessageRole::Assistant, blocks, timestamp)
                    });
                }
                "user" => push_user_parts(
                    &mut messages,
                    key,
                    parse_session_user_parts(&msg.content),
                    timestamp,
                ),
                _ => continue,
            }
        }

        SessionTranscript {
            messages,
            spend_elsewhere,
            updated_at: file.updated_at,
            main_transcript,
        }
    }

    fn session_detail(&self, manifest: &SessionManifest) -> ConversationDetail {
        let SessionTranscript {
            messages,
            mut spend_elsewhere,
            updated_at,
            main_transcript,
        } = self.session_transcript(manifest);
        let mut turns = turns_from_messages(&manifest.session_id, messages);

        backfill_turn_durations(&mut turns, &[]);
        spend_elsewhere.extend(self.teammate_spend(manifest, main_transcript.as_deref()));
        let mut unplaced = TurnUsage::default();
        for (at, usage) in &spend_elsewhere {
            if !add_usage_to_turn_current_at(&mut turns, Some(*at), usage) {
                unplaced = sum_usage(&unplaced, usage);
            }
        }
        let session_stats = add_unplaced_usage_to_total(compute_session_stats(&turns), &unplaced);
        let summary = session_summary(
            manifest,
            updated_at.as_deref(),
            super::message_turn_count(&turns),
        );

        ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: None,
        }
    }
}

/// A 3.x session's transcript, before it becomes turns.
struct SessionTranscript {
    /// One message per rendered turn, in order.
    messages: Vec<UnifiedMessage>,
    /// Billed calls no message carries: `(when, usage)`.
    spend_elsewhere: Vec<(DateTime<Utc>, TurnUsage)>,
    /// The transcript file's own `updated_at`.
    updated_at: Option<String>,
    /// The file the transcript was read from (`None` when none read).
    main_transcript: Option<PathBuf>,
}

/// A pre-3.x task's transcript (`api_conversation_history.json`), before it
/// becomes turns.
struct LegacyTranscript {
    tasks_dir: PathBuf,
    /// The model `task_metadata.json` names first.
    default_model: Option<String>,
    /// One message per rendered turn, in order.
    messages: Vec<UnifiedMessage>,
}

/// What a transcript record is keyed by: the id of the items it makes in
/// `read_events`, and of the turn it opens there. cline's own message id when
/// the record has one, else its position in the file's `messages` array
/// ([`position_key`]); an id an earlier record already took goes positional
/// too, and so does one spelled like a positional key, so no two records share
/// a key.
fn record_key(native_id: Option<&str>, index: usize, taken: &mut HashSet<String>) -> String {
    match native_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && !id.starts_with(POSITION_KEY_PREFIX))
    {
        Some(id) if taken.insert(id.to_string()) => id.to_string(),
        _ => position_key(index),
    }
}

/// What every positional key starts with, and no native key does.
const POSITION_KEY_PREFIX: &str = "record-";

/// The key of a record cline wrote no id for: the pre-3.x store never does.
fn position_key(index: usize) -> String {
    format!("{POSITION_KEY_PREFIX}{index}")
}

/// The key of the tool results split off a `role:"user"` record keyed `key`,
/// which makes no item of its own (each result settles its call).
const TOOL_RESULTS_KEY_SUFFIX: &str = "/results";

/// A message with nothing but its role, content and time.
fn plain_message(
    id: String,
    role: MessageRole,
    content: Vec<ContentBlock>,
    timestamp: DateTime<Utc>,
) -> UnifiedMessage {
    UnifiedMessage {
        id,
        role,
        content,
        timestamp,
        usage: None,
        duration_ms: None,
        model: None,
        completed_at: Some(timestamp),
        agent_message_id: None,
    }
}

/// A `role:"user"` record as messages: its tool results first, on their own
/// (where the renderer pairs them with the `tool_use` above), then what the
/// user said.
fn push_user_parts(
    messages: &mut Vec<UnifiedMessage>,
    key: String,
    parts: UserMessageParts,
    timestamp: DateTime<Utc>,
) {
    if !parts.tool_results.is_empty() {
        messages.push(plain_message(
            format!("{key}{TOOL_RESULTS_KEY_SUFFIX}"),
            MessageRole::Tool,
            parts.tool_results,
            timestamp,
        ));
    }
    if !parts.user_blocks.is_empty() {
        messages.push(plain_message(
            key,
            MessageRole::User,
            parts.user_blocks,
            timestamp,
        ));
    }
}

/// The rendered turns: one per message, numbered `<conversation>-<n>` from 1.
/// Tool results and failure lines are system turns.
fn turns_from_messages(conversation_id: &str, messages: Vec<UnifiedMessage>) -> Vec<MessageTurn> {
    messages
        .into_iter()
        .enumerate()
        .map(|(index, message)| MessageTurn {
            send_id: None,
            extension_appended: Vec::new(),
            id: format!("{conversation_id}-{}", index + 1),
            role: match message.role {
                MessageRole::User => TurnRole::User,
                MessageRole::Assistant => TurnRole::Assistant,
                MessageRole::System | MessageRole::Tool => TurnRole::System,
            },
            blocks: message.content,
            timestamp: message.timestamp,
            usage: message.usage,
            duration_ms: message.duration_ms,
            model: message.model,
            completed_at: message.completed_at,
            agent_message_id: None,
        })
        .collect()
}

/// Every request a pre-3.x task made, from cline's own `ui_messages.json`:
/// `(when, usage)` per `api_req_started` record carrying token counts, or
/// `None` when the file has none (the transcript's `metrics` then stand).
///
/// The transcript only holds `metrics` on assistant messages that were kept,
/// so a request that produced no stored reply — a retry after "You did not use
/// a tool", a failed stream — vanished from the totals (a real task: three
/// requests, 49,800 tokens in, 0 counted). And its `cached` is cache READS
/// PLUS WRITES, all of which landed in the cache-read column. `api_req_started`
/// is what cline itself sums for a task's totals, one per request, with the
/// four counts apart. See [`reconcile_requests`] for how the two meet.
fn ui_request_spend(path: &std::path::Path) -> Option<Vec<(DateTime<Utc>, Option<TurnUsage>)>> {
    let raw = fs::read_to_string(path).ok()?;
    let messages: Vec<serde_json::Value> = serde_json::from_str(&raw).ok()?;
    let requests: Vec<(DateTime<Utc>, Option<TurnUsage>)> = messages
        .iter()
        .filter(|m| m.get("say").and_then(|s| s.as_str()) == Some("api_req_started"))
        .filter_map(|m| {
            let at = m.get("ts").and_then(|t| t.as_i64()).filter(|t| *t > 0)?;
            // A missing or empty payload is an empty one (cline's own reader
            // treats it so): no counts, but still a request.
            let info: serde_json::Value = m
                .get("text")
                .and_then(|t| t.as_str())
                .filter(|t| !t.trim().is_empty())
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or(serde_json::Value::Null);
            let field = |key: &str| info.get(key).and_then(|v| v.as_u64());
            // A request still in flight (or one cline never metered) has no
            // counts yet — or zeros — and says nothing about what it spent,
            // though it still marks where the previous request's reply ends.
            let counted = ["tokensIn", "tokensOut", "cacheWrites", "cacheReads"]
                .iter()
                .any(|key| field(key).is_some_and(|n| n > 0));
            Some((
                ts_to_datetime(at),
                counted.then(|| TurnUsage {
                    input_tokens: field("tokensIn").unwrap_or(0),
                    output_tokens: field("tokensOut").unwrap_or(0),
                    cache_creation_input_tokens: field("cacheWrites").unwrap_or(0),
                    cache_read_input_tokens: field("cacheReads").unwrap_or(0),
                }),
            ))
        })
        .collect();
    requests
        .iter()
        .any(|(_, usage)| usage.is_some())
        .then_some(requests)
}

/// Reconcile a pre-3.x task's recorded requests with the replies the
/// transcript kept, returning the requests no reply answers: `(when, usage)`.
///
/// A request is answered by the first reply after it and before the next
/// request; that reply's usage becomes the request's counts merged with what
/// the reply's own `metrics` say, field by field, the larger winning — cline
/// can save a request's counters before a deferred usage lookup gives the
/// stored reply more, and the reply's `cached` is reads and writes together,
/// so only a surplus over the request's own split is added (as reads). A
/// reply no request answers keeps its metrics. What answers no reply — a
/// retry, a failed stream — is left for the caller to place.
fn reconcile_requests(
    turns: &mut [MessageTurn],
    requests: &[(DateTime<Utc>, Option<TurnUsage>)],
) -> Vec<(DateTime<Utc>, TurnUsage)> {
    let mut unanswered = Vec::new();
    let mut taken = vec![false; turns.len()];
    for (i, (at, request)) in requests.iter().enumerate() {
        let next = requests.get(i + 1).map(|(next, _)| *next);
        let reply = turns.iter().enumerate().position(|(idx, turn)| {
            !taken[idx]
                && matches!(turn.role, TurnRole::Assistant)
                && turn.timestamp >= *at
                && next.is_none_or(|next| turn.timestamp < next)
        });
        let Some(idx) = reply else {
            unanswered.extend(request.clone().map(|usage| (*at, usage)));
            continue;
        };
        taken[idx] = true;
        // An unmetered request answered by a reply leaves its metrics be.
        let Some(request) = request else {
            continue;
        };
        let recorded = turns[idx].usage.take().unwrap_or_default();
        let request_cache = request
            .cache_read_input_tokens
            .saturating_add(request.cache_creation_input_tokens);
        turns[idx].usage = Some(TurnUsage {
            input_tokens: request.input_tokens.max(recorded.input_tokens),
            output_tokens: request.output_tokens.max(recorded.output_tokens),
            cache_creation_input_tokens: request.cache_creation_input_tokens,
            cache_read_input_tokens: request.cache_read_input_tokens.saturating_add(
                recorded
                    .cache_read_input_tokens
                    .saturating_sub(request_cache),
            ),
        });
    }
    unanswered
}

fn sum_usage(a: &TurnUsage, b: &TurnUsage) -> TurnUsage {
    TurnUsage {
        input_tokens: a.input_tokens.saturating_add(b.input_tokens),
        output_tokens: a.output_tokens.saturating_add(b.output_tokens),
        cache_creation_input_tokens: a
            .cache_creation_input_tokens
            .saturating_add(b.cache_creation_input_tokens),
        cache_read_input_tokens: a
            .cache_read_input_tokens
            .saturating_add(b.cache_read_input_tokens),
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.trim().is_empty())
}

fn parse_iso8601(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn session_usage(metrics: &SessionMetrics) -> TurnUsage {
    TurnUsage {
        input_tokens: metrics.input_tokens.unwrap_or(0),
        output_tokens: metrics.output_tokens.unwrap_or(0),
        cache_creation_input_tokens: metrics.cache_write_tokens.unwrap_or(0),
        cache_read_input_tokens: metrics.cache_read_tokens.unwrap_or(0),
    }
}

fn session_summary(
    manifest: &SessionManifest,
    transcript_updated_at: Option<&str>,
    message_count: u32,
) -> ConversationSummary {
    let folder_path = non_empty(manifest.cwd.clone())
        .or_else(|| non_empty(manifest.workspace_root.clone()));
    let folder_name = folder_path.as_deref().map(folder_name_from_path);

    // `metadata.title` is cline's own summary of the session; the opening
    // prompt (still carrying its `<user_input>` wrapper on disk) is the
    // fallback for a session too young to have been titled.
    let title = non_empty(
        manifest
            .metadata
            .as_ref()
            .and_then(|meta| meta.title.clone()),
    )
    .or_else(|| {
        non_empty(manifest.prompt.clone())
            .map(|prompt| clean_session_text(&prompt))
            .filter(|prompt| !prompt.is_empty())
    })
    .map(|title| title_from_user_text(title.trim()));

    let started_at = manifest
        .started_at
        .as_deref()
        .and_then(parse_iso8601)
        .unwrap_or_else(Utc::now);
    // A `cline --acp` session is still `idle`, with no `ended_at`, after its
    // process exits. The next cline process to open the session store closes
    // every such session whose owner is gone (`reconcileDeadSessions`): it
    // stamps `status: "failed"` and `ended_at` with the moment it noticed, and
    // leaves the transcript alone. codeg runs every Cline session in its own
    // process, so that stamp lands on each of them at the next launch, and it
    // says when that launch happened, not when the session was last used. The
    // transcript's own write time does, so it wins over a stamped end.
    let reconciled = manifest
        .metadata
        .as_ref()
        .and_then(|meta| meta.terminal_marker_source.as_ref())
        .and_then(serde_json::Value::as_str)
        == Some(STALE_SESSION_RECONCILER);
    let manifest_ended_at = manifest.ended_at.as_deref().and_then(parse_iso8601);
    let transcript_ended_at = transcript_updated_at.and_then(parse_iso8601);
    let ended_at = if reconciled {
        transcript_ended_at.or(manifest_ended_at)
    } else {
        manifest_ended_at.or(transcript_ended_at)
    };

    ConversationSummary {
        id: manifest.session_id.clone(),
        agent_type: AgentType::Cline,
        folder_path,
        folder_name,
        title,
        started_at,
        ended_at,
        message_count,
        model: non_empty(manifest.model.clone()),
        git_branch: non_empty(
            manifest
                .metadata
                .as_ref()
                .and_then(|meta| meta.git.as_ref())
                .and_then(|git| git.branch.clone()),
        ),
        parent_id: None,
        parent_tool_use_id: None,
        delegation_call_id: None,
    }
}

impl AgentParser for ClineParser {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let mut summaries = self.list_session_store();
        summaries.extend(self.list_legacy_tasks()?);
        Ok(summaries)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        if let Some(manifest) = self.read_manifest(conversation_id) {
            return Ok(self.session_detail(&manifest));
        }
        self.legacy_conversation(conversation_id)
    }

    /// The messages `get_conversation` renders, as items, plus a pre-3.x
    /// task's native tool results. The session is the conversation id either
    /// way: the 3.x session directory's name, or the pre-3.x task id.
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        let (messages, hooks) = match self.read_manifest(conversation_id) {
            Some(manifest) => (
                self.session_transcript(&manifest).messages,
                ClineHooks::default(),
            ),
            None => {
                let legacy = self.legacy_transcript(conversation_id, true)?;
                let ui = legacy.tasks_dir.join("ui_messages.json");
                let hooks = ClineHooks {
                    stream_failures: ui_stream_failures(&ui),
                };
                (legacy.messages, hooks)
            }
        };
        Ok(events_from_messages(
            AgentType::Cline,
            segment,
            conversation_id,
            &messages,
            &ClineIds(NativeIds {
                kind: AgentType::Cline,
            }),
            &hooks,
        ))
    }
}

/// Item and turn ids for Cline's `read_events`.
///
/// Every record is keyed by cline's own message id, or by its position in the
/// file where it has none ([`record_key`]), and every item it makes is
/// `m:<key>:<block>`, as [`NativeIds`] spells a block's id. A tool call too,
/// rather than [`NativeIds`]' `tool:<tool_use_id>`: the call id is whatever
/// the configured provider sent, and an OpenAI-compatible server can send the
/// same one twice, which would make two calls one item. A turn is named by the
/// key of the prompt that opened it.
struct ClineIds(NativeIds);

impl ItemIdScheme for ClineIds {
    fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId> {
        match cx.block {
            ContentBlock::ToolUse { .. } => Some(ItemId::new(format!(
                "{}:{}:{}:m:{}:{}",
                cx.segment,
                AgentType::Cline.as_wire(),
                cx.session,
                cx.message.id,
                cx.block_index
            ))),
            _ => self.0.block_id(cx),
        }
    }

    fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId {
        match cx.opener {
            Some(prompt) => TurnId::new(prompt.id.clone()),
            None => self.0.turn_id(cx),
        }
    }
}

/// How a Cline turn ended, where the transcript says.
#[derive(Default)]
struct ClineHooks {
    /// A pre-3.x task's failed streams ([`ui_stream_failures`]).
    stream_failures: Vec<(DateTime<Utc>, String)>,
}

/// What a pre-3.x cline appends to the reply it was streaming when the user
/// cancelled the request.
const INTERRUPTED_BY_USER: &str = "[Response interrupted by user]";

/// What a pre-3.x cline appends to the reply it was streaming when the stream
/// failed.
const INTERRUPTED_BY_API_ERROR: &str = "[Response interrupted by API Error]";

/// The `cancelReason` cline records on a request whose stream failed.
const STREAMING_FAILED: &str = "streaming_failed";

impl ConvertHooks for ClineHooks {
    /// A FAILED 3.x run closes its round on cline's display-only error record,
    /// which this parser keeps as a failure line ([`ContentBlock::TurnError`]):
    /// a turn whose last message is one failed. A pre-3.x reply cut short
    /// ends with its marker ([`INTERRUPTED_BY_USER`],
    /// [`INTERRUPTED_BY_API_ERROR`]): a turn whose last reply is one was
    /// cancelled, or failed with the error cline showed. A round that went on
    /// after either (a retry that recovered) did not end there.
    fn turn_end(
        &self,
        _cx: &TurnCtx<'_>,
        messages: &[UnifiedMessage],
    ) -> Option<(StopReason, Option<Failure>)> {
        if let Some(error) = messages.last()?.content.iter().find_map(turn_error) {
            return Some((StopReason::Error, Some(Failure::new(FailureClass::Other, error))));
        }
        let reply = messages
            .iter()
            .rev()
            .find(|message| matches!(message.role, MessageRole::Assistant))?;
        let text = reply.content.iter().rev().find_map(block_text)?.trim_end();
        if text.ends_with(INTERRUPTED_BY_USER) {
            return Some((StopReason::Cancelled, None));
        }
        if text.ends_with(INTERRUPTED_BY_API_ERROR) {
            return Some((StopReason::Error, Some(self.stream_failure(reply.timestamp))));
        }
        None
    }
}

impl ClineHooks {
    /// The failure behind a reply interrupted by an API error at `at`: the
    /// error cline showed for the last failed stream that started by then,
    /// else the marker's own words.
    fn stream_failure(&self, at: DateTime<Utc>) -> Failure {
        let message = self
            .stream_failures
            .iter()
            .rev()
            .find(|(started, _)| *started <= at)
            .map_or("Response interrupted by API Error", |(_, error)| error.as_str());
        Failure {
            native_code: Some(STREAMING_FAILED.to_string()),
            ..Failure::new(FailureClass::Other, message)
        }
    }
}

/// A failure line's message.
fn turn_error(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::TurnError { message } => Some(message.as_str()),
        _ => None,
    }
}

/// A text block's text.
fn block_text(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::Text { text } => Some(text.as_str()),
        _ => None,
    }
}

/// The failed streams a pre-3.x task's `ui_messages.json` records: `(when,
/// error)` for each `api_req_started` request cline cancelled as
/// [`STREAMING_FAILED`], with the error it showed (`streamingFailedMessage`,
/// read by [`stream_error_message`]), in file order. Empty when the file is
/// missing or unreadable.
fn ui_stream_failures(path: &std::path::Path) -> Vec<(DateTime<Utc>, String)> {
    let Some(messages) = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<serde_json::Value>>(&raw).ok())
    else {
        return Vec::new();
    };
    messages
        .iter()
        .filter(|m| m.get("say").and_then(|s| s.as_str()) == Some("api_req_started"))
        .filter_map(|m| {
            let at = m.get("ts").and_then(|t| t.as_i64()).filter(|t| *t > 0)?;
            let info: serde_json::Value = serde_json::from_str(m.get("text")?.as_str()?).ok()?;
            if info.get("cancelReason").and_then(|v| v.as_str()) != Some(STREAMING_FAILED) {
                return None;
            }
            let error = info
                .get("streamingFailedMessage")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|error| !error.is_empty())?;
            Some((ts_to_datetime(at), stream_error_message(error)))
        })
        .collect()
}

/// The words of a `streamingFailedMessage`. Cline 2.18.0 writes it with
/// `ClineError.serialize()`, a JSON object (`message`, `status`,
/// `request_id`, `details`, …) as a string: its non-empty `message`. A value
/// that is not such an object is the error's own text.
fn stream_error_message(error: &str) -> String {
    serde_json::from_str::<serde_json::Value>(error)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|message| !message.is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| error.to_string())
}

impl ClineParser {
    fn list_legacy_tasks(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let history_path = self.base_dir.join("state").join("taskHistory.json");
        if !history_path.exists() {
            return Ok(vec![]);
        }

        let raw = fs::read_to_string(&history_path)?;
        let entries: Vec<TaskHistoryEntry> = serde_json::from_str(&raw)?;

        let mut summaries = Vec::new();
        for entry in entries {
            let tasks_dir = self.base_dir.join("tasks").join(&entry.id);
            if !tasks_dir.exists() {
                continue;
            }

            // Read model from task_metadata.json or taskHistory entry
            let model = entry.model_id.clone().or_else(|| {
                let meta_path = tasks_dir.join("task_metadata.json");
                fs::read_to_string(meta_path)
                    .ok()
                    .and_then(|raw| serde_json::from_str::<TaskMetadata>(&raw).ok())
                    .and_then(|meta| meta.model_usage.first().and_then(|u| u.model_id.clone()))
            });

            let folder_path = entry.cwd_on_task_initialization.clone();
            let folder_name = folder_path.as_deref().map(folder_name_from_path);

            let title = entry.task.as_deref().map(|t| title_from_user_text(t.trim()));

            // Count messages from api_conversation_history.json
            let api_path = tasks_dir.join("api_conversation_history.json");
            let message_count = fs::read_to_string(&api_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<Vec<serde_json::Value>>(&raw).ok())
                .map(|msgs| msgs.len() as u32)
                .unwrap_or(0);

            // started_at from task id (which is a timestamp), ended_at from ts
            let started_at = ts_to_datetime(entry.id.parse::<i64>().unwrap_or(entry.ts));
            let ended_at = if entry.ts > 0 {
                Some(ts_to_datetime(entry.ts))
            } else {
                None
            };

            summaries.push(ConversationSummary {
                id: entry.id,
                agent_type: AgentType::Cline,
                folder_path,
                folder_name,
                title,
                started_at,
                ended_at,
                message_count,
                model,
                git_branch: None,
                parent_id: None,
                parent_tool_use_id: None,
                delegation_call_id: None,
            });
        }

        Ok(summaries)
    }

    /// A pre-3.x task's transcript as messages, one per turn it renders, keyed
    /// by their position in `api_conversation_history.json` (that store writes
    /// no message ids): what both [`Self::legacy_conversation`] and
    /// `read_events` read. With `native_results` (`read_events`), the
    /// `tool_result` blocks answering native `tool_use` calls are kept too, in
    /// the tool-results message ([`native_tool_results`]); the conversation
    /// view has never shown them.
    fn legacy_transcript(
        &self,
        conversation_id: &str,
        native_results: bool,
    ) -> Result<LegacyTranscript, ParseError> {
        let tasks_dir = self.base_dir.join("tasks").join(conversation_id);
        if !tasks_dir.exists() {
            return Err(ParseError::ConversationNotFound(
                conversation_id.to_string(),
            ));
        }

        let api_path = tasks_dir.join("api_conversation_history.json");
        if !api_path.exists() {
            return Err(ParseError::ConversationNotFound(
                conversation_id.to_string(),
            ));
        }

        let raw = fs::read_to_string(&api_path)?;
        let records: Vec<ApiMessage> = serde_json::from_str(&raw)?;

        // Read metadata for model/cwd
        let meta_path = tasks_dir.join("task_metadata.json");
        let metadata = fs::read_to_string(&meta_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<TaskMetadata>(&raw).ok());

        let default_model = metadata
            .as_ref()
            .and_then(|m| m.model_usage.first())
            .and_then(|u| u.model_id.clone());

        let mut messages: Vec<UnifiedMessage> = Vec::new();

        for (index, msg) in records.iter().enumerate() {
            let ts = msg.ts.unwrap_or(0);
            let timestamp = if ts > 0 {
                ts_to_datetime(ts)
            } else {
                Utc::now()
            };
            let key = position_key(index);

            match msg.role.as_str() {
                "assistant" => {
                    let blocks = parse_content_blocks(&msg.content, strip_environment_details);
                    if blocks.is_empty() {
                        continue;
                    }
                    let model = msg
                        .model_info
                        .as_ref()
                        .and_then(|info| info.model_id.clone())
                        .or_else(|| default_model.clone());
                    let usage = msg.metrics.as_ref().and_then(|m| {
                        m.tokens.as_ref().map(|t| TurnUsage {
                            input_tokens: t.prompt.unwrap_or(0),
                            output_tokens: t.completion.unwrap_or(0),
                            cache_creation_input_tokens: 0,
                            cache_read_input_tokens: t.cached.unwrap_or(0),
                        })
                    });
                    messages.push(UnifiedMessage {
                        usage,
                        model,
                        ..plain_message(key, MessageRole::Assistant, blocks, timestamp)
                    });
                }
                // Cline packs tool results, user feedback, and automated
                // messages into role:"user". Split them into proper turns: the
                // tool results attach to the preceding assistant tool_use, the
                // real user text (feedback / initial task) is a user turn.
                "user" => {
                    let mut parts = parse_user_message_parts(&msg.content);
                    if native_results {
                        let mut results = native_tool_results(&msg.content);
                        results.append(&mut parts.tool_results);
                        parts.tool_results = results;
                    }
                    push_user_parts(&mut messages, key, parts, timestamp);
                }
                _ => continue,
            }
        }

        Ok(LegacyTranscript {
            tasks_dir,
            default_model,
            messages,
        })
    }

    fn legacy_conversation(
        &self,
        conversation_id: &str,
    ) -> Result<ConversationDetail, ParseError> {
        let LegacyTranscript {
            tasks_dir,
            default_model,
            messages,
        } = self.legacy_transcript(conversation_id, false)?;

        // Read taskHistory for cwd and title
        let history_path = self.base_dir.join("state").join("taskHistory.json");
        let history_entry = fs::read_to_string(&history_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<TaskHistoryEntry>>(&raw).ok())
            .and_then(|entries| entries.into_iter().find(|e| e.id == conversation_id));

        let folder_path = history_entry
            .as_ref()
            .and_then(|e| e.cwd_on_task_initialization.clone());
        let folder_name = folder_path.as_deref().map(folder_name_from_path);
        let title = history_entry
            .as_ref()
            .and_then(|e| e.task.as_deref())
            .map(|t| title_from_user_text(t.trim()));

        let mut turns = turns_from_messages(conversation_id, messages);

        let started_at = turns.first().map(|t| t.timestamp).unwrap_or_else(Utc::now);
        let ended_at = turns.last().map(|t| t.timestamp);

        backfill_turn_durations(&mut turns, &[]);
        // Cline's own record of every request it made, reconciled with the
        // transcript's `metrics` (see `ui_request_spend`).
        let mut unplaced = TurnUsage::default();
        if let Some(requests) = ui_request_spend(&tasks_dir.join("ui_messages.json")) {
            for (at, usage) in reconcile_requests(&mut turns, &requests) {
                if !add_usage_to_turn_current_at(&mut turns, Some(at), &usage) {
                    unplaced = sum_usage(&unplaced, &usage);
                }
            }
        }
        let session_stats = add_unplaced_usage_to_total(compute_session_stats(&turns), &unplaced);

        let summary = ConversationSummary {
            id: conversation_id.to_string(),
            agent_type: AgentType::Cline,
            folder_path,
            folder_name,
            title,
            started_at,
            ended_at,
            message_count: turns.len() as u32,
            model: default_model,
            git_branch: None,
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        };

        Ok(ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: None,
        })
    }
}

// ---------------------------------------------------------------------------
// Content block parsing
// ---------------------------------------------------------------------------

/// Result of splitting a Cline `role:"user"` message.
struct UserMessageParts {
    /// Tool result blocks (e.g. `[read_file for ...] Result:`)
    tool_results: Vec<ContentBlock>,
    /// Real user content (initial task text or `<feedback>` text)
    user_blocks: Vec<ContentBlock>,
}

/// Cline puts tool results, feedback, and automated prompts all into
/// `role:"user"` messages.  This function splits them apart.
fn parse_user_message_parts(content: &serde_json::Value) -> UserMessageParts {
    let texts = collect_text_parts(content);
    let mut tool_results = Vec::new();
    let mut user_blocks = Vec::new();

    for text in texts {
        let cleaned = strip_environment_details(&text);
        if cleaned.is_empty() {
            continue;
        }

        // Tool result pattern: `[tool_name ...] Result:`
        if is_tool_result_text(&cleaned) {
            let (tool_name, output, is_error) = parse_tool_result_text(&cleaned);
            tool_results.push(ContentBlock::ToolResult {
                tool_use_id: None,
                output_preview: Some(truncate_str(&output, 2000)),
                is_error,
                agent_stats: None,
                images: Vec::new(),
                exit_code: None,
            });

            // If the tool result also contains <feedback>, extract it
            if let Some(feedback) = extract_feedback(&text) {
                let fb = feedback.trim();
                if !fb.is_empty() {
                    user_blocks.push(ContentBlock::Text {
                        text: fb.to_string(),
                    });
                }
            }
            // After extracting tool result, also check for non-feedback user
            // text following the result (e.g. "The user has provided feedback...")
            // — we intentionally skip these automated bridging messages.
            let _ = tool_name;
            continue;
        }

        // Pure feedback without tool result prefix
        if let Some(feedback) = extract_feedback(&cleaned) {
            let fb = feedback.trim();
            if !fb.is_empty() {
                user_blocks.push(ContentBlock::Text {
                    text: fb.to_string(),
                });
            }
            continue;
        }

        // Regular user text (initial task, etc.)
        user_blocks.push(ContentBlock::Text { text: cleaned });
    }

    UserMessageParts {
        tool_results,
        user_blocks,
    }
}

/// Collect all text strings from a content value (string or array of text blocks).
fn collect_text_parts(content: &serde_json::Value) -> Vec<String> {
    match content {
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                let t = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if t == "text" || t.is_empty() {
                    item.get("text")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .or_else(|| {
                            if t.is_empty() {
                                item.as_str().map(String::from)
                            } else {
                                None
                            }
                        })
                } else {
                    None
                }
            })
            .collect(),
        _ => vec![],
    }
}

/// Markers Cline wraps around the parts of a user message.
const ENV_OPEN: &str = "<environment_details>";
const ENV_CLOSE: &str = "</environment_details>";
const TASK_OPEN: &str = "<task>";
const TASK_CLOSE: &str = "</task>";
const FEEDBACK_OPEN: &str = "<feedback>";
const FEEDBACK_CLOSE: &str = "</feedback>";
const TASK_PROGRESS_MARKER: &str = "# task_progress RECOMMENDED";

/// Check if text looks like a Cline tool result: `[tool_name ...] Result:`
fn is_tool_result_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with('[') && trimmed.contains("] Result:")
}

/// Parse `[tool_name for 'arg'] Result:\ncontent` into (tool_name, output, is_error).
fn parse_tool_result_text(text: &str) -> (String, String, bool) {
    let trimmed = text.trim_start();
    // Extract tool name from [tool_name ...] or [tool_name] prefix
    let tool_name = trimmed
        .strip_prefix('[')
        .and_then(|s| s.find([']', ' ']).map(|i| s[..i].to_string()))
        .unwrap_or_default();

    let is_error = trimmed.contains("[ERROR]") || trimmed.contains("Error:");

    // Extract the content after "Result:\n"
    let output = trimmed
        .find("] Result:")
        .map(|i| {
            let after = &trimmed[i + "] Result:".len()..];
            after.trim().to_string()
        })
        .unwrap_or_default();

    // Strip automated bridging text that follows some results
    let output = strip_automated_bridging(&output);

    (tool_name, output, is_error)
}

/// Remove automated bridging messages that Cline appends after tool results.
fn strip_automated_bridging(text: &str) -> String {
    let mut result = text.to_string();

    // Remove "The user has provided feedback..." bridging
    if let Some(pos) = result.find("The user has provided feedback") {
        result = result[..pos].to_string();
    }

    // Remove "(This is an automated message...)" blocks
    if let Some(pos) = result.find("(This is an automated message") {
        result = result[..pos].to_string();
    }

    // Remove "# Next Steps" blocks
    if let Some(pos) = result.find("# Next Steps") {
        result = result[..pos].to_string();
    }

    result.trim().to_string()
}

/// Extract text from `<feedback>...</feedback>` tags.
///
/// The closing tag is searched from after the opening one, for the reason
/// spelled out on [`strip_environment_details`]: a message that quotes
/// `</feedback>` ahead of the real block would otherwise drop the feedback.
fn extract_feedback(text: &str) -> Option<String> {
    let start = text.find(FEEDBACK_OPEN)?;
    let inner_start = start + FEEDBACK_OPEN.len();
    let end = inner_start + text[inner_start..].find(FEEDBACK_CLOSE)?;
    if end > inner_start {
        Some(text[inner_start..end].to_string())
    } else {
        None
    }
}

/// Turn one message's `content` into render blocks.
///
/// `clean` is the store's own text cleanup — the wrappers cline puts around
/// what the user typed differ between the 3.x session store and the pre-3.x
/// task store, and running the wrong one over a message either leaves markup
/// in the bubble or eats text that happens to look like a retired tag.
fn parse_content_blocks(
    content: &serde_json::Value,
    clean: fn(&str) -> String,
) -> Vec<ContentBlock> {
    match content {
        serde_json::Value::String(text) => {
            let cleaned = clean(text);
            if cleaned.is_empty() {
                vec![]
            } else {
                vec![ContentBlock::Text { text: cleaned }]
            }
        }
        serde_json::Value::Array(arr) => {
            let mut blocks = Vec::new();
            for item in arr {
                let block_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match block_type {
                    "text" => {
                        if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                            let cleaned = clean(text);
                            if !cleaned.is_empty() {
                                blocks.push(ContentBlock::Text { text: cleaned });
                            }
                        }
                    }
                    "tool_use" => {
                        let tool_name = item
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let tool_use_id = item.get("id").and_then(|v| v.as_str()).map(String::from);
                        let input_preview = item.get("input").map(|v| {
                            let s = v.to_string();
                            truncate_str(&s, 2000)
                        });
                        blocks.push(ContentBlock::ToolUse {
                            tool_use_id,
                            tool_name,
                            input_preview,
                            status: None,
                            meta: None,
                        });
                    }
                    "tool_result" => {
                        let tool_use_id = item
                            .get("tool_use_id")
                            .and_then(|v| v.as_str())
                            .map(String::from);
                        let is_error = item
                            .get("is_error")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let output_preview = tool_result_output(item.get("content"))
                            .map(|s| truncate_str(&s, 500));
                        blocks.push(ContentBlock::ToolResult {
                            tool_use_id,
                            output_preview,
                            is_error,
                            agent_stats: None,
                            images: Vec::new(),
                            exit_code: None,
                        });
                    }
                    "thinking" => {
                        if let Some(text) = item.get("thinking").and_then(|v| v.as_str()) {
                            if !text.is_empty() {
                                blocks.push(ContentBlock::Thinking {
                                    text: text.to_string(),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            blocks
        }
        _ => vec![],
    }
}

/// A `tool_result` content block, answering the `tool_use` its `tool_use_id`
/// names.
fn tool_result_block(item: &serde_json::Value) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: item
            .get("tool_use_id")
            .and_then(|v| v.as_str())
            .map(String::from),
        output_preview: tool_result_output(item.get("content"))
            .map(|s| truncate_str(&s, 2000)),
        is_error: item
            .get("is_error")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        agent_stats: None,
        images: Vec::new(),
        exit_code: None,
    }
}

/// The `tool_result` blocks of a pre-3.x `role:"user"` record: what answers
/// the native `tool_use` calls a task made with native tool calling on.
/// [`parse_user_message_parts`] reads only text parts, so these are
/// `read_events`' alone.
fn native_tool_results(content: &serde_json::Value) -> Vec<ContentBlock> {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
        .map(tool_result_block)
        .collect()
}

/// A tool result's payload is `string | Array<block>` in cline's own message
/// type. Anything else (an object, a number) has no text to preview.
fn tool_result_output(content: Option<&serde_json::Value>) -> Option<String> {
    match content? {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Array(items) => {
            let joined = items
                .iter()
                .filter_map(|item| item.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

/// Wrappers cline 3.x puts around a user message. `<environment_details>`,
/// `<task>` and the `task_progress` block below belong to the pre-3.x prompt
/// format and are gone from 3.x entirely — these three are what replaced them.
const USER_INPUT_TAG: &str = "user_input";
const USER_COMMAND_TAG: &str = "user_command";
const MODE_NOTICE_TAG: &str = "mode_notice";

/// The prompt cline's interactive runtime sends by itself, wrapped in
/// `<user_input mode="act">` like a typed one, once the user approves
/// `switch_to_act_mode` (`ACT_MODE_CONTINUATION_PROMPT` in
/// `apps/cli/src/runtime/interactive/mode.ts`). It carries no metadata to tell
/// it apart, so cline's TUI hydration and its ACP `session/load` replay both
/// drop it by exact text; so does codeg.
const ACT_MODE_CONTINUATION_PROMPT: &str =
    "The user approved switching to act mode. Continue with the approved plan now.";

/// Replace every `<tag …>inner</tag>` with `inner` (or drop the block whole
/// when `keep_inner` is false).
///
/// The closing tag is searched from AFTER the opening tag's `>`, never from
/// the start of the string. A message that quotes `</user_input>` ahead of the
/// real block would otherwise be rebuilt around that earlier tag, splicing the
/// opening tag back in and making the string LONGER on every pass — the
/// exponential hang this parser already shipped once, in
/// `strip_environment_details`. Each pass here removes one opening and one
/// closing tag, so the string strictly shrinks and the loop always ends.
fn rewrite_wrapper(text: &str, tag: &str, keep_inner: bool) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut result = text.to_string();
    let mut from = 0usize;

    while let Some(rel) = result[from..].find(&open) {
        let start = from + rel;
        let after_name = start + open.len();
        // `<user_input` must be the whole tag name, not a prefix of
        // `<user_inputs>`; the next character is what decides.
        let rest = &result[after_name..];
        let is_tag = rest
            .chars()
            .next()
            .is_some_and(|c| c == '>' || c.is_whitespace());
        if !is_tag {
            from = after_name;
            continue;
        }
        let Some(gt) = rest.find('>') else { break };
        let inner_start = after_name + gt + 1;
        let Some(close_rel) = result[inner_start..].find(&close) else {
            break;
        };
        let inner_end = inner_start + close_rel;
        let inner = if keep_inner {
            result[inner_start..inner_end].to_string()
        } else {
            String::new()
        };
        let tail = result[inner_end + close.len()..].to_string();
        result = format!("{}{}{}", &result[..start], inner, tail);
        // Rescan from the same offset: the tag that was there is gone, and a
        // nested wrapper that moved into its place still has to be unwrapped.
        from = start;
    }

    result
}

/// Text cleanup for the 3.x session store.
fn clean_session_text(text: &str) -> String {
    let unwrapped = rewrite_wrapper(text, USER_INPUT_TAG, true);
    let unwrapped = rewrite_wrapper(&unwrapped, USER_COMMAND_TAG, true);
    rewrite_wrapper(&unwrapped, MODE_NOTICE_TAG, false)
        .trim()
        .to_string()
}

fn has_user_wrapper(text: &str) -> bool {
    text.contains("<user_input") || text.contains("<user_command")
}

/// Split a 3.x `role:"user"` message into tool results and what the user
/// actually typed.
///
/// cline wraps a real prompt in `<user_input>`/`<user_command>`; everything
/// else arriving under this role is machinery — tool results, the synthesized
/// "you skipped a tool result" filler, mode notices. So a wrapper is the
/// signal, and when a message carries one, only the wrapped parts are the
/// user's words. A message with NO wrapper and no tool results is still
/// surfaced verbatim: that is the shape a future cline would use if it stopped
/// wrapping, and dropping it would silently swallow the prompt.
fn parse_session_user_parts(content: &serde_json::Value) -> UserMessageParts {
    let mut tool_results = Vec::new();
    let mut texts: Vec<String> = Vec::new();

    match content {
        serde_json::Value::String(text) => texts.push(text.clone()),
        serde_json::Value::Array(items) => {
            for item in items {
                match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                    "text" => {
                        if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                            texts.push(text.to_string());
                        }
                    }
                    "tool_result" => tool_results.push(tool_result_block(item)),
                    _ => {}
                }
            }
        }
        _ => {}
    }

    let any_wrapped = texts.iter().any(|text| has_user_wrapper(text));
    let user_blocks = texts
        .into_iter()
        .filter(|text| {
            if any_wrapped {
                has_user_wrapper(text)
            } else {
                tool_results.is_empty()
            }
        })
        .filter_map(|text| {
            let cleaned = clean_session_text(&text);
            (!cleaned.is_empty() && cleaned != ACT_MODE_CONTINUATION_PROMPT)
                .then_some(ContentBlock::Text { text: cleaned })
        })
        .collect();

    UserMessageParts {
        tool_results,
        user_blocks,
    }
}

/// Strip Cline's `<environment_details>...</environment_details>` blocks and
/// `<task>...</task>` wrappers from user messages to keep content clean.
///
/// Every closing tag is searched from after the opening tag it belongs to, not
/// from the start of the message. Cline wraps what the user typed, so the
/// user's own words land in the same string as these markers, and a message
/// that quotes `</environment_details>` or `</task>` (asking about the wrapper,
/// or pasting a transcript) puts a closing tag ahead of the block it appears to
/// close. Rebuilding the message around that earlier tag splices the opening
/// tag back in and makes the string longer every pass, and reads a reversed
/// byte range.
fn strip_environment_details(text: &str) -> String {
    let mut result = text.to_string();

    // Remove <environment_details>...</environment_details>
    while let Some(start) = result.find(ENV_OPEN) {
        let before = result.len();
        let inner_start = start + ENV_OPEN.len();
        if let Some(close) = result[inner_start..].find(ENV_CLOSE) {
            let end = inner_start + close + ENV_CLOSE.len();
            result = format!("{}{}", &result[..start], &result[end..]);
        } else {
            // Unclosed tag — remove from start to end
            result = result[..start].to_string();
        }
        // Searching the closing tag from `inner_start` is what keeps every
        // pass strictly shorter, and a pass that does not shrink is a pass
        // this loop repeats forever. Asserted rather than left implied
        // because the regression it guards grew the string exponentially: a
        // test that trips it again would hang the run and exhaust memory
        // instead of failing, and this fails it on the first pass.
        debug_assert!(
            result.len() < before,
            "environment strip must shrink the message on every pass"
        );
    }

    // Remove <task>...</task> wrappers, keeping inner content
    while let Some(start) = result.find(TASK_OPEN) {
        let inner_start = start + TASK_OPEN.len();
        let Some(close) = result[inner_start..]
            .find(TASK_CLOSE)
            .map(|i| inner_start + i)
        else {
            break;
        };
        let inner = result[inner_start..close].to_string();
        let after = &result[close + TASK_CLOSE.len()..];
        result = format!("{}{}{}", &result[..start], inner, after);
    }

    // Remove task_progress RECOMMENDED blocks
    while let Some(start) = result.find(TASK_PROGRESS_MARKER) {
        // Find the end: whichever section boundary comes first, or end of
        // string. A `\n#` heading between the block and the next `\n<` tag
        // starts its own section, so it ends this one.
        let rest = &result[start..];
        let end = match (rest.find("\n<"), rest.find("\n#")) {
            (Some(tag), Some(heading)) => Some(tag.min(heading)),
            (tag, heading) => tag.or(heading),
        }
        .map(|i| start + i)
        .unwrap_or(result.len());
        result = format!("{}{}", &result[..start], &result[end..]);
    }

    // Remove [ERROR] automated retry messages
    if result.contains("[ERROR] You did not use a tool") {
        return String::new();
    }

    result.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_protocol::agent::{Item, ItemBody, ItemStatus};
    use serde_json::json;

    // -----------------------------------------------------------------------
    // cline 3.x session store
    // -----------------------------------------------------------------------

    /// Lay down one `sessions/<id>/` directory the way cline 3.x writes it.
    /// `manifest` and `messages` are the two files verbatim, so a test can
    /// change one field without restating the whole shape.
    fn write_session(
        base: &std::path::Path,
        session_id: &str,
        manifest: serde_json::Value,
        messages: serde_json::Value,
    ) {
        let dir = base.join("sessions").join(session_id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{session_id}.json")),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join(format!("{session_id}.messages.json")),
            serde_json::to_string(&messages).unwrap(),
        )
        .unwrap();
    }

    /// `ContentBlock` is not `PartialEq`, so assertions read the text out
    /// rather than comparing block values.
    fn texts(blocks: &[ContentBlock]) -> Vec<&str> {
        blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The manifest shape observed from cline 3.0.62, trimmed to the fields
    /// codeg reads.
    fn manifest(session_id: &str) -> serde_json::Value {
        json!({
            "version": 1,
            "session_id": session_id,
            "source": "cli",
            "started_at": "2026-09-16T03:01:23.695Z",
            "status": "idle",
            "interactive": true,
            "provider": "deepseek",
            "model": "deepseek-v4-flash",
            "cwd": "/Users/dev/my-app",
            "workspace_root": "/Users/dev/my-app",
            "prompt": "<user_input mode=\"act\">hi</user_input>",
            "metadata": {
                "title": "Fix the parser",
                "git": {"branch": "master"}
            },
            "messages_path": format!(
                "/Users/dev/.cline/data/sessions/{session_id}/{session_id}.messages.json"
            ),
        })
    }

    fn one_exchange() -> serde_json::Value {
        json!({
            "version": 1,
            "updated_at": "2026-09-16T03:01:34.018Z",
            "agent": "lead",
            "messages": [
                {
                    "id": "msg_1",
                    "role": "user",
                    "content": [{"type": "text", "text": "<user_input mode=\"act\">hi</user_input>"}],
                    "ts": 1_789_527_685_143_i64
                },
                {
                    "id": "msg_2",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Hi! How can I help?"}],
                    "ts": 1_789_527_686_646_i64,
                    "modelInfo": {"id": "deepseek-v4-flash", "provider": "deepseek"},
                    "metrics": {
                        "inputTokens": 24806,
                        "outputTokens": 108,
                        "cacheReadTokens": 24576,
                        "cacheWriteTokens": 0,
                        "cost": 0.000173
                    }
                }
            ]
        })
    }

    fn input_total(detail: &ConversationDetail) -> u64 {
        detail
            .turns
            .iter()
            .filter_map(|t| t.usage.as_ref())
            .map(|u| u.input_tokens)
            .sum()
    }

    /// A sub-agent or teammate writes its own transcript beside the session's;
    /// its replies' `metrics` are the session's spend too, as is a reply that
    /// rendered nothing.
    #[test]
    fn teammates_and_empty_replies_count_toward_the_session() {
        let tmp = tempfile::tempdir().unwrap();
        let mut exchange = one_exchange();
        exchange["messages"].as_array_mut().unwrap().push(json!({
            "id": "msg_3", "role": "assistant", "content": [],
            "ts": 1_789_527_687_000_i64,
            "metrics": {"inputTokens": 7, "outputTokens": 1, "cacheReadTokens": 0, "cacheWriteTokens": 0}
        }));
        write_session(tmp.path(), "s1", manifest("s1"), exchange);
        fs::write(
            tmp.path().join("sessions").join("s1").join("teammate-a.messages.json"),
            serde_json::to_string(&json!({
                "version": 1, "agent": "teammate-a",
                "messages": [{
                    "id": "t1", "role": "assistant",
                    "content": [{"type": "text", "text": "done"}],
                    "ts": 1_789_527_686_900_i64,
                    "metrics": {"inputTokens": 300, "outputTokens": 30, "cacheReadTokens": 0, "cacheWriteTokens": 5}
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        let detail = ClineParser::with_base_dir(tmp.path().to_path_buf())
            .get_conversation("s1")
            .expect("detail");
        assert_eq!(input_total(&detail), 24806 + 7 + 300);
    }

    /// A pre-3.x task's spend is the requests cline itself recorded: one that
    /// left no stored reply still counts, and cache writes stay writes.
    #[test]
    fn a_legacy_task_counts_every_request_cline_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let task = tmp.path().join("tasks").join("1774626816453");
        fs::create_dir_all(&task).unwrap();
        fs::write(
            task.join("api_conversation_history.json"),
            serde_json::to_string(&json!([
                {"role": "user", "content": [{"type": "text", "text": "<task>\nhi\n</task>"}], "ts": 1_774_626_816_500_i64},
                {"role": "assistant", "content": [{"type": "text", "text": "Hello"}], "ts": 1_774_626_835_000_i64,
                 "metrics": {"tokens": {"prompt": 74, "completion": 650, "cached": 7717}}}
            ]))
            .unwrap(),
        )
        .unwrap();
        let request = |ts: i64, info: serde_json::Value| json!({"ts": ts, "type": "say", "say": "api_req_started", "text": info.to_string()});
        fs::write(
            task.join("ui_messages.json"),
            serde_json::to_string(&json!([
                request(1_774_626_816_787, json!({"request": "a", "tokensIn": 74, "tokensOut": 650, "cacheWrites": 7717, "cacheReads": 0})),
                // Retried: no stored reply ever carried it.
                request(1_774_626_844_655, json!({"request": "b", "tokensIn": 16957, "tokensOut": 423, "cacheWrites": 0, "cacheReads": 0})),
                // Still in flight: no counts yet.
                request(1_774_626_850_000, json!({"request": "c"})),
            ]))
            .unwrap(),
        )
        .unwrap();

        let detail = ClineParser::with_base_dir(tmp.path().to_path_buf())
            .get_conversation("1774626816453")
            .expect("detail");
        let total = detail
            .turns
            .iter()
            .filter_map(|t| t.usage.as_ref())
            .fold(TurnUsage::default(), |acc, u| sum_usage(&acc, u));
        assert_eq!(
            total,
            TurnUsage {
                input_tokens: 74 + 16957,
                output_tokens: 650 + 423,
                cache_creation_input_tokens: 7717,
                cache_read_input_tokens: 0,
            }
        );
    }

    /// Each request is answered by the reply after it — even one starting
    /// milliseconds after the previous reply — and a request whose counters
    /// were saved short of what its reply recorded keeps the larger reading.
    #[test]
    fn legacy_requests_pair_with_their_own_replies_and_keep_the_larger_count() {
        let tmp = tempfile::tempdir().unwrap();
        let task = tmp.path().join("tasks").join("t2");
        fs::create_dir_all(&task).unwrap();
        let reply = |ts: i64, prompt: u64, completion: u64| {
            json!({"role": "assistant", "content": [{"type": "text", "text": format!("r{ts}")}], "ts": ts,
                   "metrics": {"tokens": {"prompt": prompt, "completion": completion, "cached": 0}}})
        };
        fs::write(
            task.join("api_conversation_history.json"),
            serde_json::to_string(&json!([
                {"role": "user", "content": [{"type": "text", "text": "<task>\nhi\n</task>"}], "ts": 1_000_i64},
                reply(10_000, 100, 10),
                reply(20_000, 300, 30)
            ]))
            .unwrap(),
        )
        .unwrap();
        let request = |ts: i64, input: u64, output: u64| {
            json!({"ts": ts, "type": "say", "say": "api_req_started",
                   "text": json!({"tokensIn": input, "tokensOut": output, "cacheWrites": 0, "cacheReads": 0}).to_string()})
        };
        fs::write(
            task.join("ui_messages.json"),
            serde_json::to_string(&json!([request(9_000, 50, 5), request(10_006, 200, 40)]))
                .unwrap(),
        )
        .unwrap();

        let detail = ClineParser::with_base_dir(tmp.path().to_path_buf())
            .get_conversation("t2")
            .expect("detail");
        let per_reply: Vec<(u64, u64)> = detail
            .turns
            .iter()
            .filter(|t| matches!(t.role, TurnRole::Assistant))
            .map(|t| {
                let u = t.usage.as_ref().expect("usage");
                (u.input_tokens, u.output_tokens)
            })
            .collect();
        assert_eq!(per_reply, vec![(100, 10), (300, 40)]);
    }

    /// A request cline never metered still ends the one before it: that
    /// earlier request's reply is not the unmetered request's.
    #[test]
    fn an_unmetered_request_still_bounds_the_one_before_it() {
        let tmp = tempfile::tempdir().unwrap();
        let task = tmp.path().join("tasks").join("t3");
        fs::create_dir_all(&task).unwrap();
        fs::write(
            task.join("api_conversation_history.json"),
            serde_json::to_string(&json!([
                {"role": "user", "content": [{"type": "text", "text": "<task>\nhi\n</task>"}], "ts": 1_000_i64},
                {"role": "assistant", "content": [{"type": "text", "text": "late"}], "ts": 20_000_i64,
                 "metrics": {"tokens": {"prompt": 200, "completion": 0, "cached": 0}}}
            ]))
            .unwrap(),
        )
        .unwrap();
        let request = |ts: i64, input: u64| {
            json!({"ts": ts, "type": "say", "say": "api_req_started",
                   "text": json!({"tokensIn": input, "tokensOut": 0, "cacheWrites": 0, "cacheReads": 0}).to_string()})
        };
        fs::write(
            task.join("ui_messages.json"),
            serde_json::to_string(&json!([
                request(9_000, 100),
                // No payload at all: still a request.
                {"ts": 15_000_i64, "type": "say", "say": "api_req_started"}
            ]))
            .unwrap(),
        )
        .unwrap();

        let detail = ClineParser::with_base_dir(tmp.path().to_path_buf())
            .get_conversation("t3")
            .expect("detail");
        // The reply keeps its own 200; the first request, answered by nothing,
        // adds its 100 rather than being merged away.
        assert_eq!(input_total(&detail), 300);
    }

    /// The transcript read from the manifest's own path, the conventional one
    /// being absent, is the session's — not a teammate's to add again.
    #[test]
    fn a_main_transcript_read_from_the_recorded_path_is_not_a_teammate() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sessions").join("s1");
        fs::create_dir_all(&dir).unwrap();
        let mut manifest = manifest("s1");
        let main = dir.join("lead.messages.json");
        manifest["messages_path"] = json!(main.to_string_lossy());
        fs::write(
            dir.join("s1.json"),
            serde_json::to_string(&manifest).unwrap(),
        )
        .unwrap();
        fs::write(&main, serde_json::to_string(&one_exchange()).unwrap()).unwrap();

        let detail = ClineParser::with_base_dir(tmp.path().to_path_buf())
            .get_conversation("s1")
            .expect("detail");
        assert_eq!(input_total(&detail), 24806);
    }

    /// The whole point: cline 3.x moved its transcripts from
    /// `tasks/<id>/api_conversation_history.json` to
    /// `sessions/<id>/<id>.messages.json`, and a parser still reading the old
    /// location returns zero turns for every session — which is what the
    /// conversation view renders as "no messages", and what leaves a finished
    /// reply with no model, no tokens and no timestamp under it.
    #[test]
    fn a_3x_session_is_read_from_the_sessions_directory() {
        let tmp = tempfile::tempdir().unwrap();
        write_session(tmp.path(), "s1", manifest("s1"), one_exchange());

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let detail = parser.get_conversation("s1").expect("detail");

        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(detail.turns[0].role, TurnRole::User));
        assert_eq!(texts(&detail.turns[0].blocks), vec!["hi"]);

        let reply = &detail.turns[1];
        assert!(matches!(reply.role, TurnRole::Assistant));
        assert_eq!(reply.model.as_deref(), Some("deepseek-v4-flash"));
        let usage = reply.usage.as_ref().expect("per-reply usage");
        assert_eq!(usage.input_tokens, 24806);
        assert_eq!(usage.output_tokens, 108);
        assert_eq!(usage.cache_read_input_tokens, 24576);
        assert!(reply.completed_at.is_some());

        assert_eq!(detail.summary.title.as_deref(), Some("Fix the parser"));
        assert_eq!(detail.summary.folder_path.as_deref(), Some("/Users/dev/my-app"));
        assert_eq!(detail.summary.git_branch.as_deref(), Some("master"));
        assert_eq!(detail.summary.model.as_deref(), Some("deepseek-v4-flash"));
    }

    /// Listing is what the folder fallback searches when the recorded
    /// `external_id` no longer resolves, so it has to see 3.x sessions too.
    /// One directory is one conversation: an agent-team teammate writes a
    /// SIBLING `<other>.messages.json` into the same directory, and a spawned
    /// sub-agent gets no manifest at all, so neither may become a second row.
    #[test]
    fn listing_reports_one_conversation_per_session_directory() {
        let tmp = tempfile::tempdir().unwrap();
        write_session(tmp.path(), "s1", manifest("s1"), one_exchange());
        fs::write(
            tmp.path()
                .join("sessions")
                .join("s1")
                .join("teammate-7.messages.json"),
            serde_json::to_string(&one_exchange()).unwrap(),
        )
        .unwrap();

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let summaries = parser.list_conversations().expect("list");

        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "s1");
        assert_eq!(summaries[0].message_count, 2);
        assert_eq!(summaries[0].folder_path.as_deref(), Some("/Users/dev/my-app"));
    }

    /// cline closes a session whose process is gone the next time any cline
    /// process opens the store, stamping `ended_at` with that moment. The
    /// stamp here has the shape 3.0.72 and 3.0.73 write, seen live seconds to
    /// minutes after a session's last message. Its end must stay the
    /// transcript's last write, or every session would jump to the top of the
    /// history at the next Cline launch. An end cline recorded itself still
    /// wins.
    #[test]
    fn a_session_closed_for_its_dead_process_ends_at_its_last_write() {
        let last_write = parse_iso8601("2026-09-16T03:01:34.018Z");
        let tmp = tempfile::tempdir().unwrap();
        let mut stamped = manifest("s1");
        stamped["status"] = json!("failed");
        stamped["exit_code"] = json!(1);
        stamped["ended_at"] = json!("2026-09-16T03:06:35.953Z");
        stamped["metadata"]["terminal_marker"] = json!("failed_external_process_exit");
        stamped["metadata"]["terminal_marker_at"] = json!("2026-09-16T03:06:35.953Z");
        stamped["metadata"]["terminal_marker_pid"] = json!(33916);
        stamped["metadata"]["terminal_marker_source"] = json!("stale_session_reconciler");
        write_session(tmp.path(), "s1", stamped.clone(), one_exchange());

        let mut ended = manifest("s2");
        ended["status"] = json!("completed");
        ended["exit_code"] = json!(0);
        ended["ended_at"] = json!("2026-09-16T03:02:00.000Z");
        write_session(tmp.path(), "s2", ended.clone(), one_exchange());

        // A marker of some other type is not the reconciler's, and must not
        // cost the session its place in the listing either.
        let mut odd = ended;
        odd["session_id"] = json!("s3");
        odd["metadata"]["terminal_marker_source"] = json!(7);
        write_session(tmp.path(), "s3", odd, one_exchange());

        // The marker outlives the stamp: a closed session that is continued
        // and later completes keeps it in its metadata (seen live), and its
        // transcript still says when it was last used.
        let mut continued = stamped.clone();
        continued["session_id"] = json!("s4");
        continued["status"] = json!("completed");
        continued["exit_code"] = json!(0);
        continued["ended_at"] = json!("2026-09-16T03:09:00.000Z");
        write_session(tmp.path(), "s4", continued, one_exchange());

        // With no transcript write time to fall back on, the stamp is still
        // better than nothing.
        let mut unwritten = stamped.clone();
        unwritten["session_id"] = json!("s5");
        let mut no_write_time = one_exchange();
        no_write_time.as_object_mut().unwrap().remove("updated_at");
        write_session(tmp.path(), "s5", unwritten, no_write_time);

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let mut summaries = parser.list_conversations().expect("list");
        summaries.sort_by(|a, b| a.id.cmp(&b.id));
        let ends: Vec<_> = summaries
            .iter()
            .map(|s| (s.id.as_str(), s.ended_at))
            .collect();
        let own_end = parse_iso8601("2026-09-16T03:02:00.000Z");
        let stamp = parse_iso8601("2026-09-16T03:06:35.953Z");
        let expected = [
            ("s1", last_write),
            ("s2", own_end),
            ("s3", own_end),
            ("s4", last_write),
            ("s5", stamp),
        ];
        assert_eq!(ends, expected);

        // The open path builds its summary the same way.
        for (id, end) in expected {
            let detail = parser.get_conversation(id).expect("detail");
            assert_eq!(detail.summary.ended_at, end, "{id}");
        }
    }

    /// `messages_path` in the manifest is the absolute path the WRITING
    /// process saw. It stops being true the moment the store moves — a
    /// restored backup, `CLINE_DIR`, a test fixture — so the conventional
    /// path next to the manifest has to win, or a relocated store reads as
    /// empty for every session in it.
    #[test]
    fn a_stale_recorded_messages_path_does_not_hide_the_transcript() {
        let tmp = tempfile::tempdir().unwrap();
        let mut manifest = manifest("s1");
        manifest["messages_path"] =
            json!("/nonexistent/machine/.cline/data/sessions/s1/s1.messages.json");
        write_session(tmp.path(), "s1", manifest, one_exchange());

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let detail = parser.get_conversation("s1").expect("detail");

        assert_eq!(detail.turns.len(), 2);
    }

    /// Tool results arrive as `role:"user"` messages alongside the automated
    /// filler cline writes next to them. The result belongs on its own system
    /// turn (that is where the renderer pairs it with the `tool_use` above);
    /// the filler is not something the user said and must not be painted as a
    /// prompt.
    #[test]
    fn a_tool_result_is_split_off_from_the_message_carrying_it() {
        let tmp = tempfile::tempdir().unwrap();
        let messages = json!({
            "version": 1,
            "messages": [
                {
                    "role": "assistant",
                    "content": [
                        {"type": "tool_use", "id": "call_1", "name": "read_files",
                         "input": {"files": ["src/main.rs"]}}
                    ],
                    "ts": 1_789_527_685_000_i64
                },
                {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "call_1",
                         "content": [{"type": "text", "text": "fn main() {}"}]},
                        {"type": "text", "text": "Continue with the task."}
                    ],
                    "ts": 1_789_527_686_000_i64
                },
                {
                    "role": "user",
                    "content": [{"type": "text", "text": "<user_input mode=\"act\">thanks</user_input>"}],
                    "ts": 1_789_527_687_000_i64
                }
            ]
        });
        write_session(tmp.path(), "s1", manifest("s1"), messages);

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let detail = parser.get_conversation("s1").expect("detail");

        let roles: Vec<_> = detail
            .turns
            .iter()
            .map(|t| format!("{:?}", t.role))
            .collect();
        assert_eq!(roles, vec!["Assistant", "System", "User"]);
        match detail.turns[1].blocks.as_slice() {
            [ContentBlock::ToolResult {
                tool_use_id,
                output_preview,
                is_error,
                ..
            }] => {
                assert_eq!(tool_use_id.as_deref(), Some("call_1"));
                assert_eq!(output_preview.as_deref(), Some("fn main() {}"));
                assert!(!is_error);
            }
            other => panic!("expected exactly one tool result, got {other:?}"),
        }
        assert_eq!(texts(&detail.turns[2].blocks), vec!["thanks"]);
    }

    /// cline 3.0.65 writes a failed run into the transcript as an assistant
    /// message carrying the error text. The record below is verbatim from a
    /// 3.0.65 run against an endpoint that answers 400 — codeg must not show
    /// it as the model's reply but as the failure line closing that round, and
    /// must not swallow the retry and the real answer that follow.
    #[test]
    fn a_display_only_error_is_the_failure_line_not_the_reply() {
        let tmp = tempfile::tempdir().unwrap();
        let messages = json!({
            "version": 1,
            "updated_at": "2026-09-29T00:09:24.543Z",
            "agent": "lead",
            "messages": [
                {
                    "id": "365bf00f-90b7-4c09-a8cc-be9daf5a360d",
                    "role": "user",
                    "content": [{"type": "text", "text": "<user_input mode=\"act\">say hi</user_input>"}],
                    "ts": 1_790_640_564_466_i64
                },
                {
                    "id": "error_29541852-24fa-4a23-aed6-1f09502a5ff2",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "probe: model does not exist"}],
                    "ts": 1_790_640_564_541_i64,
                    "metadata": {"displayOnly": true, "displayRole": "error"},
                    "modelInfo": {"id": "probe-model", "provider": "openai-compatible"}
                },
                {
                    "id": "msg_3",
                    "role": "user",
                    "content": [{"type": "text", "text": "<user_input mode=\"act\">try again</user_input>"}],
                    "ts": 1_790_640_600_000_i64
                },
                {
                    "id": "msg_4",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Hi!"}],
                    "ts": 1_790_640_601_000_i64,
                    "modelInfo": {"id": "deepseek-v4-flash", "provider": "deepseek"},
                    "metadata": {"displayOnly": false}
                }
            ]
        });
        write_session(tmp.path(), "s1", manifest("s1"), messages);

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let detail = parser.get_conversation("s1").expect("detail");

        let turns: Vec<_> = detail
            .turns
            .iter()
            .map(|t| (format!("{:?}", t.role), texts(&t.blocks)))
            .collect();
        assert_eq!(
            turns,
            vec![
                ("User".to_string(), vec!["say hi"]),
                ("System".to_string(), vec![]),
                ("User".to_string(), vec!["try again"]),
                ("Assistant".to_string(), vec!["Hi!"]),
            ]
        );
        assert!(
            matches!(
                detail.turns[1].blocks.as_slice(),
                [ContentBlock::TurnError { message }] if message == "probe: model does not exist"
            ),
            "{:?}",
            detail.turns[1].blocks
        );
        assert_eq!(detail.summary.message_count, 3);
    }

    /// cline 3.0.69+ continues a reply once when the AI SDK reports a finish
    /// reason it does not recognise, and records the nudge it sent as a
    /// `role:"user"` message flagged `displayRole: "system"`. The messages
    /// below are verbatim from a 3.0.70 run against a local endpoint that ended
    /// its first answer with `finish_reason: "eos"`: one prompt, then the two
    /// halves of the reply, never the nudge as a second prompt.
    #[test]
    fn the_continuation_nudge_is_not_a_user_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let messages = json!({
            "version": 1,
            "updated_at": "2026-10-10T11:04:16.611Z",
            "agent": "lead",
            "sessionId": "1791630256400_sSpWj_cli",
            "messages": [
                {
                    "id": "0cecb4f6-490a-4507-8c61-cb3319b5a4e5",
                    "role": "user",
                    "content": [{"type": "text", "text": "<user_input mode=\"act\">say hi</user_input>"}],
                    "ts": 1_791_630_256_581_i64
                },
                {
                    "id": "msg_FT3fR_2P",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Hello part one."}],
                    "ts": 1_791_630_256_604_i64,
                    "modelInfo": {"id": "gpt-4o", "provider": "openai-compatible"},
                    "metrics": {"inputTokens": 90, "outputTokens": 4, "cacheReadTokens": 0, "cacheWriteTokens": 0}
                },
                {
                    "id": "msg_2R86TEh1",
                    "role": "user",
                    "content": [{"type": "text", "text": "Previous turn ended unexpectedly. Continue from where you left off."}],
                    "ts": 1_791_630_256_605_i64,
                    "metadata": {"displayRole": "system", "userRunSpan": 0}
                },
                {
                    "id": "msg_LhhY7b2L",
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Reply number 2."}],
                    "ts": 1_791_630_256_609_i64,
                    "modelInfo": {"id": "gpt-4o", "provider": "openai-compatible"},
                    "metrics": {"inputTokens": 100, "outputTokens": 7, "cacheReadTokens": 0, "cacheWriteTokens": 0}
                }
            ]
        });
        write_session(tmp.path(), "s1", manifest("s1"), messages);

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let detail = parser.get_conversation("s1").expect("detail");

        let turns: Vec<_> = detail
            .turns
            .iter()
            .map(|t| (format!("{:?}", t.role), texts(&t.blocks)))
            .collect();
        assert_eq!(
            turns,
            vec![
                ("User".to_string(), vec!["say hi"]),
                ("Assistant".to_string(), vec!["Hello part one."]),
                ("Assistant".to_string(), vec!["Reply number 2."]),
            ]
        );
    }

    /// Hook context and the compaction summary are the other user-role
    /// messages cline writes for the model alone, and `"status"` is the other
    /// role it never shows. It reads the role trimmed and lowercased, so a
    /// differently cased one is hidden too, and it hides by that role whatever
    /// the message's own role is.
    #[test]
    fn system_and_status_display_roles_are_never_shown() {
        let tmp = tempfile::tempdir().unwrap();
        let messages = json!({
            "version": 1,
            "messages": [
                {
                    "role": "user",
                    "content": [{"type": "text", "text": "<user_input mode=\"act\">go</user_input>"}],
                    "ts": 1_791_630_000_000_i64
                },
                {
                    "role": "user",
                    "content": [{"type": "text", "text": "Hook context: lint passed"}],
                    "ts": 1_791_630_000_100_i64,
                    "metadata": {"userRunSpan": 0, "displayRole": "system"}
                },
                {
                    "role": "user",
                    "content": [{"type": "text", "text": "Context summary:\n\nearlier work"}],
                    "ts": 1_791_630_000_200_i64,
                    "metadata": {
                        "kind": "compaction_summary",
                        "displayRole": "system",
                        "userRunSpan": 1,
                        "summary": "earlier work",
                        "details": {"readFiles": [], "modifiedFiles": []},
                        "tokensBefore": 1000,
                        "generatedAt": 1_791_630_000_200_i64
                    }
                },
                {
                    "role": "user",
                    "content": [{"type": "text", "text": "status line"}],
                    "ts": 1_791_630_000_300_i64,
                    "metadata": {"displayRole": " Status "}
                },
                {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "assistant-role system note"}],
                    "ts": 1_791_630_000_350_i64,
                    "metadata": {"displayRole": "system"}
                },
                {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "done"}],
                    "ts": 1_791_630_000_400_i64
                }
            ]
        });
        write_session(tmp.path(), "s1", manifest("s1"), messages);

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let detail = parser.get_conversation("s1").expect("detail");

        let turns: Vec<_> = detail
            .turns
            .iter()
            .map(|t| (format!("{:?}", t.role), texts(&t.blocks)))
            .collect();
        assert_eq!(
            turns,
            vec![
                ("User".to_string(), vec!["go"]),
                ("Assistant".to_string(), vec!["done"]),
            ]
        );
    }

    /// The prompt cline sends by itself after `switch_to_act_mode` is approved
    /// is wrapped exactly like a typed one and carries no metadata, in either
    /// content shape. Only its exact text gives it away, so the test spells it
    /// out rather than reusing the constant it checks.
    #[test]
    fn the_act_mode_continuation_prompt_is_not_a_user_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let wrapped = "<user_input mode=\"act\">The user approved switching to act mode. \
                       Continue with the approved plan now.</user_input>";
        let messages = json!({
            "version": 1,
            "messages": [
                {
                    "role": "user",
                    "content": [{"type": "text", "text": "<user_input mode=\"plan\">plan it</user_input>"}],
                    "ts": 1_791_630_000_000_i64
                },
                {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Here is the plan."}],
                    "ts": 1_791_630_000_100_i64
                },
                {"role": "user", "content": wrapped, "ts": 1_791_630_000_200_i64},
                {
                    "role": "user",
                    "content": [{"type": "text", "text": wrapped}],
                    "ts": 1_791_630_000_300_i64
                },
                {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "On it."}],
                    "ts": 1_791_630_000_400_i64
                }
            ]
        });
        write_session(tmp.path(), "s1", manifest("s1"), messages);

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let detail = parser.get_conversation("s1").expect("detail");

        let turns: Vec<_> = detail
            .turns
            .iter()
            .map(|t| (format!("{:?}", t.role), texts(&t.blocks)))
            .collect();
        assert_eq!(
            turns,
            vec![
                ("User".to_string(), vec!["plan it"]),
                ("Assistant".to_string(), vec!["Here is the plan."]),
                ("Assistant".to_string(), vec!["On it."]),
            ]
        );
    }

    /// A user message with no wrapper and no tool result is the shape a future
    /// cline would write if it stopped wrapping prompts. Treating the wrapper
    /// as mandatory would swallow the prompt silently, so it is a preference,
    /// not a requirement.
    #[test]
    fn an_unwrapped_lone_prompt_is_still_shown() {
        let tmp = tempfile::tempdir().unwrap();
        let messages = json!({
            "version": 1,
            "messages": [{
                "role": "user",
                "content": [{"type": "text", "text": "plain prompt"}],
                "ts": 1_789_527_685_000_i64
            }]
        });
        write_session(tmp.path(), "s1", manifest("s1"), messages);

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let detail = parser.get_conversation("s1").expect("detail");

        assert_eq!(detail.turns.len(), 1);
        assert_eq!(texts(&detail.turns[0].blocks), vec!["plain prompt"]);
    }

    /// Same trap as the pre-3.x stripper, on the tags that replaced those. A
    /// user quoting `</user_input>` puts a closing tag ahead of the opener it
    /// appears to close; rebuilding the message around that earlier tag
    /// splices the opening tag back in and makes the string LONGER every pass,
    /// so the loop never ends and memory runs out. A regression here HANGS the
    /// run rather than failing it, which is why both shapes are pinned.
    #[test]
    fn a_quoted_closing_tag_does_not_hang_the_session_cleanup() {
        // Quoted ahead of the real block: the prompt has to survive whole.
        assert_eq!(
            clean_session_text(
                "</user_input> is the tag. <user_input mode=\"act\">what does it do?</user_input>"
            ),
            "</user_input> is the tag. what does it do?"
        );

        // Quoted INSIDE its own wrapper is markup cline cannot express and
        // codeg cannot recover: the first closing tag ends the block, and the
        // rest is left as written. Asserted so the ambiguity is a recorded
        // outcome rather than an accident — what matters is that the pass
        // shrinks the string and terminates.
        assert_eq!(
            clean_session_text("<user_input mode=\"act\">why is </user_input> in my logs?"),
            "why is  in my logs?"
        );
    }

    #[test]
    fn session_wrappers_are_unwrapped_and_notices_dropped() {
        assert_eq!(
            clean_session_text("<user_command slash=\"init\">/init</user_command>"),
            "/init"
        );
        assert_eq!(
            clean_session_text(
                "<mode_notice>The user switched from plan mode to act mode</mode_notice>\
                 <user_input mode=\"act\">go</user_input>"
            ),
            "go"
        );
        // A tag name must match whole — `<user_inputs>` is not `<user_input>`.
        assert_eq!(
            clean_session_text("<user_inputs>kept</user_inputs>"),
            "<user_inputs>kept</user_inputs>"
        );
        // Every splice below is a byte offset from `str::find`; a CJK or emoji
        // message has to survive it rather than panic on a char boundary.
        assert_eq!(
            clean_session_text("<user_input mode=\"act\">环境说明 🎉</user_input>"),
            "环境说明 🎉"
        );
    }

    /// An unclosed opener is left alone rather than eating the rest of the
    /// message: the transcript of a session still being written ends mid-tag.
    #[test]
    fn an_unclosed_session_wrapper_keeps_its_text() {
        assert_eq!(
            clean_session_text("<user_input mode=\"act\">half a prompt"),
            "<user_input mode=\"act\">half a prompt"
        );
    }

    // -----------------------------------------------------------------------
    // pre-3.x task store (fallback)
    // -----------------------------------------------------------------------

    /// The whole message Cline writes for one user turn: the wrapper, then the
    /// environment block it appends. Everything here reaches
    /// `strip_environment_details` as a single string.
    fn cline_user_message(task: &str) -> String {
        format!(
            "<task>\n{task}\n</task>\n\n<environment_details>\n# VSCode Visible Files\nsrc/main.rs\n\n# Current Time\n2026-03-01T08:00:00Z\n</environment_details>"
        )
    }

    #[test]
    fn strips_the_wrapper_and_the_environment_block() {
        assert_eq!(
            strip_environment_details(&cline_user_message("Fix the parser")),
            "Fix the parser"
        );
    }

    /// A user asking about the wrapper puts `</environment_details>` in their
    /// own text, ahead of the block Cline appends. Closing the block at that
    /// earlier tag re-splices the opening tag into the result and makes the
    /// string longer on every pass, so the loop never ends: opening the
    /// conversation used to hang the parse and grow memory without bound.
    #[test]
    fn a_quoted_closing_tag_does_not_hang_the_environment_strip() {
        let quoted = "Why do I see </environment_details> in my logs?";
        let cleaned = strip_environment_details(&cline_user_message(quoted));
        assert_eq!(cleaned, quoted);
    }

    /// Same slip in the `<task>` loop reads a reversed byte range instead of
    /// looping, because the close tag ends up before the open tag's inner
    /// start. `&result[23..0]` panics.
    #[test]
    fn a_leading_closing_task_tag_does_not_panic() {
        assert_eq!(
            strip_environment_details("</task> leftover\n<task>real work</task>"),
            "</task> leftover\nreal work"
        );
    }

    /// Nested wrappers must still collapse to their innermost content, which is
    /// the behaviour the first closing tag after the opening one already gave.
    #[test]
    fn nested_task_wrappers_collapse() {
        assert_eq!(
            strip_environment_details("<task>outer <task>inner</task> tail</task>"),
            "outer inner tail"
        );
    }

    /// An unclosed opening tag still truncates at it, and an unclosed `<task>`
    /// still leaves the message alone rather than dropping the rest of it.
    #[test]
    fn unclosed_openers_keep_their_old_behaviour() {
        assert_eq!(
            strip_environment_details("kept\n<environment_details>\nnoise"),
            "kept"
        );
        assert_eq!(
            strip_environment_details("<task>no close"),
            "<task>no close"
        );
    }

    /// `# task_progress RECOMMENDED` runs to the next section. A markdown
    /// heading is a section, so a heading between the block and the next tag
    /// ends it. Preferring `\n<` regardless of position swallowed everything
    /// in between, here the whole `# Notes` section. The tag has to be one the
    /// earlier loops leave alone, which is every Cline tool tag.
    #[test]
    fn the_task_progress_block_ends_at_the_first_boundary() {
        let text = "intro\n# task_progress RECOMMENDED\n- [ ] step one\n# Notes\nkeep this\n<read_file>\n<path>src/main.rs</path>\n</read_file>";
        assert_eq!(
            strip_environment_details(text),
            "intro\n\n# Notes\nkeep this\n<read_file>\n<path>src/main.rs</path>\n</read_file>"
        );
    }

    /// The block Cline really sends, so the boundary above is pinned against
    /// the shape it exists for and not only against the synthetic one. Cline
    /// pushes the focus-chain instructions as their own content part
    /// (`FocusChainManager.generateFocusChainInstructions` →
    /// `userContent.push`), and no line inside them opens with `#` or `<`, so
    /// both searches come back empty and the whole block runs off the end of
    /// the string. Ending at the first boundary therefore changes nothing for
    /// a real transcript. Text mirrors cline's
    /// `src/core/task/focus-chain/prompts.ts`.
    #[test]
    fn the_real_task_progress_block_is_removed_whole() {
        let recommended = "\n\
             # task_progress RECOMMENDED\n\
             \n\
             When starting a new task, it is recommended to include a todo list \
             using the task_progress parameter.\n\
             \n\
             \n\
             1. Include a todo list using the task_progress parameter in your next tool call\n\
             2. Create a comprehensive checklist of all steps needed\n\
             3. Use markdown format: - [ ] for incomplete, - [x] for complete\n\
             \n\
             **Benefits of creating a todo/task_progress list now:**\n\
             \t- Clear roadmap for implementation\n\
             \t- Progress tracking throughout the task\n\
             \t- Nothing gets forgotten or missed\n\
             \t- Users can see, monitor, and edit the plan\n\
             \n\
             **Example structure:**```\n\
             - [ ] Analyze requirements\n\
             - [ ] Set up necessary files\n\
             - [ ] Implement main functionality\n\
             - [ ] Handle edge cases\n\
             - [ ] Test the implementation\n\
             - [ ] Verify results```\n\
             \n\
             Keeping the task_progress list updated helps track progress and \
             ensures nothing is missed.\n";
        assert!(recommended.starts_with("\n# task_progress RECOMMENDED\n"));
        assert_eq!(strip_environment_details(recommended), "");
    }

    /// Every index this file splices on comes from `str::find` and is a byte
    /// offset, so a message in a non-ASCII script has to come through intact:
    /// an offset that lands inside a multi-byte character panics with `byte
    /// index is not a char boundary` on the very next slice.
    #[test]
    fn multibyte_text_around_the_markers_survives() {
        let quoted = "环境说明 </environment_details> 是什么？🎉";
        assert_eq!(
            strip_environment_details(&cline_user_message(quoted)),
            quoted
        );
    }

    /// Feedback quoted ahead of the real block used to come back as `None`,
    /// because the closing tag found first sat before the opening one.
    #[test]
    fn feedback_is_read_from_its_own_closing_tag() {
        assert_eq!(
            extract_feedback("the </feedback> tag: <feedback>looks good</feedback>"),
            Some("looks good".to_string())
        );
        assert_eq!(
            extract_feedback("<feedback>plain</feedback>"),
            Some("plain".to_string())
        );
        assert_eq!(extract_feedback("no tags here"), None);
        assert_eq!(extract_feedback("<feedback>unclosed"), None);
    }

    /// #948: built with an agent's launch env, the parser reads where THAT
    /// env puts the agent's files, not where codeg's own environment does.
    #[test]
    fn for_env_reads_the_data_dir_of_the_launch_env() {
        // Cline's own rule: `<CLINE_DIR>/data`, unless `CLINE_DATA_DIR` names it.
        let env = AgentEnv::with_overrides(&[("CLINE_DIR", "/relocated/cline")]);
        assert_eq!(
            ClineParser::for_env(&env).base_dir,
            PathBuf::from("/relocated/cline/data")
        );
        let env = AgentEnv::with_overrides(&[
            ("CLINE_DIR", "/relocated/cline"),
            ("CLINE_DATA_DIR", " /elsewhere/data "),
        ]);
        assert_eq!(
            ClineParser::for_env(&env).base_dir,
            PathBuf::from("/elsewhere/data")
        );
    }

    // -----------------------------------------------------------------------
    // read_events
    // -----------------------------------------------------------------------

    /// One turn of a `read_events` stream.
    struct EventTurn<'a> {
        id: String,
        items: Vec<&'a Item>,
        stop: StopReason,
        failure: Option<&'a Failure>,
    }

    /// The turns `events` describe, checking the stream's shape on the way:
    /// every `turn.started` is closed by its own `turn.completed` before the
    /// next one opens, every item lies inside a turn and names it, and history
    /// emits nothing else.
    fn event_turns(events: &[AgentEvent]) -> Vec<EventTurn<'_>> {
        let mut turns = Vec::new();
        let mut open: Option<EventTurn<'_>> = None;
        for event in events {
            match event {
                AgentEvent::TurnStarted { turn_id, .. } => {
                    assert!(open.is_none(), "turn {turn_id} opened inside another");
                    open = Some(EventTurn {
                        id: turn_id.to_string(),
                        items: Vec::new(),
                        stop: StopReason::Other,
                        failure: None,
                    });
                }
                AgentEvent::ItemUpsert { item } => {
                    let turn = open.as_mut().expect("an item outside any turn");
                    assert_eq!(
                        item.turn_id.as_ref().map(|id| id.as_str()),
                        Some(turn.id.as_str())
                    );
                    turn.items.push(item);
                }
                AgentEvent::TurnCompleted {
                    turn_id,
                    stop_reason,
                    failure,
                    ..
                } => {
                    let mut turn = open.take().expect("a turn completed that never started");
                    assert_eq!(turn_id.as_str(), turn.id);
                    turn.stop = *stop_reason;
                    turn.failure = failure.as_ref();
                    turns.push(turn);
                }
                other => panic!("history emits turns and items only, got {other:?}"),
            }
        }
        assert!(open.is_none(), "a turn never completed");
        turns
    }

    /// What an item is, in a word.
    fn kind(item: &Item) -> &'static str {
        match &item.body {
            ItemBody::UserMessage { .. } => "user",
            ItemBody::AssistantText { .. } => "text",
            ItemBody::Reasoning { .. } => "reasoning",
            ItemBody::ToolCall(_) => "tool",
            ItemBody::Error { .. } => "error",
            _ => "other",
        }
    }

    fn kinds(turn: &EventTurn<'_>) -> Vec<&'static str> {
        turn.items.iter().copied().map(kind).collect()
    }

    fn turn_ids<'a>(turns: &'a [EventTurn<'_>]) -> Vec<&'a str> {
        turns.iter().map(|turn| turn.id.as_str()).collect()
    }

    /// A prompt, a reply that reads a file, the result, the rest of the reply,
    /// and a second exchange — every record with the id cline gives it.
    fn tool_round() -> serde_json::Value {
        json!({
            "version": 1,
            "messages": [
                {"id": "msg_1", "role": "user", "ts": 1_789_527_685_000_i64,
                 "content": [{"type": "text", "text": "<user_input mode=\"act\">read main</user_input>"}]},
                {"id": "msg_2", "role": "assistant", "ts": 1_789_527_686_000_i64,
                 "content": [
                     {"type": "text", "text": "Reading it."},
                     {"type": "tool_use", "id": "call_1", "name": "read_files",
                      "input": {"files": ["src/main.rs"]}}
                 ]},
                {"id": "msg_3", "role": "user", "ts": 1_789_527_687_000_i64,
                 "content": [
                     {"type": "tool_result", "tool_use_id": "call_1",
                      "content": [{"type": "text", "text": "fn main() {}"}]},
                     {"type": "text", "text": "Continue with the task."}
                 ]},
                {"id": "msg_4", "role": "assistant", "ts": 1_789_527_688_000_i64,
                 "content": [{"type": "text", "text": "It only has an empty main."}]},
                {"id": "msg_5", "role": "user", "ts": 1_789_527_689_000_i64,
                 "content": [{"type": "text", "text": "<user_input mode=\"act\">thanks</user_input>"}]},
                {"id": "msg_6", "role": "assistant", "ts": 1_789_527_690_000_i64,
                 "content": [{"type": "text", "text": "You're welcome."}]}
            ]
        })
    }

    #[test]
    fn read_events_makes_a_turn_per_prompt_and_one_item_per_tool_call() {
        let tmp = tempfile::tempdir().unwrap();
        write_session(tmp.path(), "s1", manifest("s1"), tool_round());
        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let events = parser.read_events("s1", "seg-1").expect("events");

        let turns = event_turns(&events);
        // Each turn is named by its prompt's own id.
        assert_eq!(turn_ids(&turns), ["msg_1", "msg_5"]);
        assert!(turns.iter().all(|turn| turn.stop == StopReason::EndTurn));
        // The tool result (and the filler beside it) makes no item: the result
        // settles the call it answers.
        assert_eq!(kinds(&turns[0]), ["user", "text", "tool", "text"]);
        assert_eq!(kinds(&turns[1]), ["user", "text"]);

        let call = turns[0].items[2];
        assert_eq!(call.status, ItemStatus::Completed);
        match &call.body {
            ItemBody::ToolCall(tool) => {
                assert_eq!(tool.output.as_deref(), Some("fn main() {}"));
                // The provider's call id rides along, for what joins on it.
                assert_eq!(crate::history_events::native_call_id(tool), Some("call_1"));
            }
            other => panic!("expected a tool call, got {other:?}"),
        }
        // Keyed by cline's own message ids — the call by its record, not by
        // the provider's call id.
        assert_eq!(call.id.as_str(), "seg-1:cline:s1:m:msg_2:1");
        let text = turns[0].items[1].id.as_str();
        assert!(text.starts_with("seg-1:") && text.ends_with(":m:msg_2:0"), "{text}");

        // The rendered turns are what they always were.
        let detail = parser.get_conversation("s1").expect("detail");
        let rendered: Vec<(&str, String)> = detail
            .turns
            .iter()
            .map(|turn| (turn.id.as_str(), format!("{:?}", turn.role)))
            .collect();
        assert_eq!(
            rendered,
            [
                ("s1-1", "User".to_string()),
                ("s1-2", "Assistant".to_string()),
                ("s1-3", "System".to_string()),
                ("s1-4", "Assistant".to_string()),
                ("s1-5", "User".to_string()),
                ("s1-6", "Assistant".to_string()),
            ]
        );
    }

    #[test]
    fn read_events_gives_the_same_items_on_every_read() {
        let tmp = tempfile::tempdir().unwrap();
        write_session(tmp.path(), "s1", manifest("s1"), tool_round());
        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let first = parser.read_events("s1", "seg-1").expect("events");
        assert!(!first.is_empty());
        assert_eq!(first, parser.read_events("s1", "seg-1").expect("events"));

        let ids: Vec<&str> = first
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item.id.as_str()),
                _ => None,
            })
            .collect();
        let distinct: HashSet<&str> = ids.iter().copied().collect();
        assert_eq!(distinct.len(), ids.len(), "{ids:?}");
    }

    /// cline's display-only error record ends its round: the turn completes as
    /// failed with cline's words, and the retry after it is a turn of its own.
    #[test]
    fn a_display_only_error_fails_its_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let messages = json!({
            "version": 1,
            "messages": [
                {"id": "365bf00f-90b7-4c09-a8cc-be9daf5a360d", "role": "user",
                 "content": [{"type": "text", "text": "<user_input mode=\"act\">say hi</user_input>"}],
                 "ts": 1_790_640_564_466_i64},
                {"id": "error_29541852-24fa-4a23-aed6-1f09502a5ff2", "role": "assistant",
                 "content": [{"type": "text", "text": "probe: model does not exist"}],
                 "ts": 1_790_640_564_541_i64,
                 "metadata": {"displayOnly": true, "displayRole": "error"}},
                {"id": "msg_3", "role": "user",
                 "content": [{"type": "text", "text": "<user_input mode=\"act\">try again</user_input>"}],
                 "ts": 1_790_640_600_000_i64},
                {"id": "msg_4", "role": "assistant",
                 "content": [{"type": "text", "text": "Hi!"}],
                 "ts": 1_790_640_601_000_i64}
            ]
        });
        write_session(tmp.path(), "s1", manifest("s1"), messages);
        let events = ClineParser::with_base_dir(tmp.path().to_path_buf())
            .read_events("s1", "seg-1")
            .expect("events");

        let turns = event_turns(&events);
        assert_eq!(
            turn_ids(&turns),
            ["365bf00f-90b7-4c09-a8cc-be9daf5a360d", "msg_3"]
        );
        assert_eq!(kinds(&turns[0]), ["user", "error"]);
        assert_eq!(turns[0].stop, StopReason::Error);
        let failure = turns[0].failure.expect("the turn's failure");
        assert_eq!(failure.class, FailureClass::Other);
        assert_eq!(failure.message, "probe: model does not exist");

        assert_eq!(kinds(&turns[1]), ["user", "text"]);
        assert_eq!(turns[1].stop, StopReason::EndTurn);
        assert!(turns[1].failure.is_none());
    }

    /// The nudge cline sends by itself (`displayRole: "system"`) opens no turn
    /// and makes no item; the two halves of the reply stay in the prompt's
    /// turn. A record without an id is keyed by its position.
    #[test]
    fn hidden_records_make_no_item_and_open_no_turn() {
        let tmp = tempfile::tempdir().unwrap();
        let messages = json!({
            "version": 1,
            "messages": [
                {"role": "user", "ts": 1_789_527_685_000_i64,
                 "content": [{"type": "text", "text": "<user_input mode=\"act\">go</user_input>"}]},
                {"role": "assistant", "ts": 1_789_527_686_000_i64,
                 "content": [{"type": "text", "text": "first half"}]},
                {"role": "user", "ts": 1_789_527_687_000_i64,
                 "content": [{"type": "text", "text": "Previous turn ended unexpectedly. Continue from where you left off."}],
                 "metadata": {"displayRole": "system"}},
                {"role": "assistant", "ts": 1_789_527_688_000_i64,
                 "content": [{"type": "text", "text": "second half"}]}
            ]
        });
        write_session(tmp.path(), "s1", manifest("s1"), messages);
        let events = ClineParser::with_base_dir(tmp.path().to_path_buf())
            .read_events("s1", "seg-1")
            .expect("events");

        let turns = event_turns(&events);
        assert_eq!(turn_ids(&turns), ["record-0"]);
        assert_eq!(kinds(&turns[0]), ["user", "text", "text"]);
        let last = turns[0].items[2].id.as_str();
        assert!(last.ends_with(":m:record-3:0"), "{last}");
    }

    /// A pre-3.x task writes no message ids: its records are keyed by their
    /// position in `api_conversation_history.json`.
    #[test]
    fn a_legacy_task_reads_as_items_keyed_by_position() {
        let tmp = tempfile::tempdir().unwrap();
        let task = tmp.path().join("tasks").join("t1");
        fs::create_dir_all(&task).unwrap();
        fs::write(
            task.join("api_conversation_history.json"),
            serde_json::to_string(&json!([
                {"role": "user", "content": [{"type": "text", "text": "<task>\nhi\n</task>"}], "ts": 1_000_i64},
                {"role": "assistant", "content": [{"type": "text", "text": "Hello"}], "ts": 2_000_i64}
            ]))
            .unwrap(),
        )
        .unwrap();

        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());
        let events = parser.read_events("t1", "seg-1").expect("events");
        assert_eq!(events, parser.read_events("t1", "seg-1").expect("events"));
        let turns = event_turns(&events);
        assert_eq!(turn_ids(&turns), ["record-0"]);
        assert_eq!(kinds(&turns[0]), ["user", "text"]);
        let reply = turns[0].items[1].id.as_str();
        assert!(reply.ends_with(":m:record-1:0"), "{reply}");

        assert!(matches!(
            parser.read_events("missing", "seg-1"),
            Err(ParseError::ConversationNotFound(_))
        ));
    }

    #[test]
    fn a_record_key_is_the_records_own_id_once() {
        let mut taken = HashSet::new();
        assert_eq!(record_key(Some("msg_1"), 0, &mut taken), "msg_1");
        // A second record claiming the same id is keyed by its position.
        assert_eq!(record_key(Some("msg_1"), 1, &mut taken), "record-1");
        assert_eq!(record_key(Some("  "), 2, &mut taken), "record-2");
        assert_eq!(record_key(None, 3, &mut taken), "record-3");
        // An id spelled like a positional key is not taken as one: it could
        // be the key of a record further down.
        assert_eq!(record_key(Some("record-9"), 4, &mut taken), "record-4");
        assert_eq!(record_key(None, 9, &mut taken), "record-9");
    }

    /// Writes a pre-3.x task: `records` as its `api_conversation_history.json`
    /// and, when given, `ui` as its `ui_messages.json`.
    fn write_legacy_task(
        root: &std::path::Path,
        id: &str,
        records: serde_json::Value,
        ui: Option<serde_json::Value>,
    ) {
        let task = root.join("tasks").join(id);
        fs::create_dir_all(&task).unwrap();
        fs::write(
            task.join("api_conversation_history.json"),
            serde_json::to_string(&records).unwrap(),
        )
        .unwrap();
        if let Some(ui) = ui {
            fs::write(
                task.join("ui_messages.json"),
                serde_json::to_string(&ui).unwrap(),
            )
            .unwrap();
        }
    }

    /// A pre-3.x reply cut short by the user ends its turn cancelled; one cut
    /// short by an API error ends it failed, with the error cline showed for
    /// that stream (`ui_messages.json`), or the marker's words without one; a
    /// reply that a retry in the same turn followed did not end it.
    #[test]
    fn an_interrupted_legacy_reply_ends_its_turn() {
        let tmp = tempfile::tempdir().unwrap();
        write_legacy_task(
            tmp.path(),
            "t1",
            json!([
                {"role": "user", "content": [{"type": "text", "text": "<task>\nwrite it\n</task>"}], "ts": 1_000_i64},
                {"role": "assistant", "content": [{"type": "text", "text": "Writing\n\n[Response interrupted by user]"}], "ts": 2_000_i64},
                {"role": "user", "content": [{"type": "text", "text": "<feedback>\ntry again\n</feedback>"}], "ts": 3_000_i64},
                {"role": "assistant", "content": [{"type": "text", "text": "Writing\n\n[Response interrupted by API Error]"}], "ts": 4_000_i64},
                {"role": "user", "content": [{"type": "text", "text": "<feedback>\nonce more\n</feedback>"}], "ts": 5_000_i64},
                {"role": "assistant", "content": [{"type": "text", "text": "Writ\n\n[Response interrupted by API Error]"}], "ts": 6_000_i64},
                {"role": "assistant", "content": [{"type": "text", "text": "Written."}], "ts": 7_000_i64}
            ]),
            Some(json!([
                {"ts": 1_500_i64, "type": "say", "say": "api_req_started",
                 "text": "{\"request\":\"first\",\"tokensIn\":10,\"tokensOut\":2,\"cancelReason\":\"user_cancelled\"}"},
                {"ts": 3_500_i64, "type": "say", "say": "api_req_started",
                 "text": serde_json::to_string(&json!({
                     "request": "second", "tokensIn": 10, "cancelReason": "streaming_failed",
                     // What `ClineError.serialize()` writes.
                     "streamingFailedMessage": serde_json::to_string(&json!({
                         "message": "429 Rate limit exceeded",
                         "status": 429,
                         "request_id": "req_011CXk2",
                         "code": "rate_limit_error",
                         "modelId": "claude-sonnet-4-5",
                         "providerId": "anthropic",
                         "details": {"error": {"type": "rate_limit_error", "message": "Rate limit exceeded"}}
                     })).unwrap()
                 })).unwrap()},
                {"ts": 5_500_i64, "type": "say", "say": "api_req_started",
                 "text": "{\"request\":\"third\",\"tokensIn\":10,\"cancelReason\":\"streaming_failed\",\"streamingFailedMessage\":\"502 Bad Gateway\"}"},
                {"ts": 6_500_i64, "type": "say", "say": "api_req_started",
                 "text": "{\"request\":\"retry\",\"tokensIn\":10,\"tokensOut\":3}"}
            ])),
        );
        write_legacy_task(
            tmp.path(),
            "t2",
            json!([
                {"role": "user", "content": [{"type": "text", "text": "<task>\nhi\n</task>"}], "ts": 1_000_i64},
                {"role": "assistant", "content": [{"type": "text", "text": "Hel\n\n[Response interrupted by API Error]"}], "ts": 2_000_i64}
            ]),
            None,
        );
        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());

        let events = parser.read_events("t1", "seg-1").expect("events");
        let turns = event_turns(&events);
        assert_eq!(turn_ids(&turns), ["record-0", "record-2", "record-4"]);
        let stops: Vec<StopReason> = turns.iter().map(|turn| turn.stop).collect();
        assert_eq!(
            stops,
            [StopReason::Cancelled, StopReason::Error, StopReason::EndTurn]
        );
        assert!(turns[0].failure.is_none());
        let failure = turns[1].failure.expect("the failed stream");
        assert_eq!(failure.class, FailureClass::Other);
        assert_eq!(failure.message, "429 Rate limit exceeded");
        assert_eq!(failure.native_code.as_deref(), Some("streaming_failed"));
        assert!(turns[2].failure.is_none());
        // The replies are items as they were.
        assert_eq!(kinds(&turns[2]), ["user", "text", "text"]);

        let events = parser.read_events("t2", "seg-1").expect("events");
        let turns = event_turns(&events);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].stop, StopReason::Error);
        let failure = turns[0].failure.expect("the failed stream");
        assert_eq!(failure.message, "Response interrupted by API Error");
        assert_eq!(failure.native_code.as_deref(), Some("streaming_failed"));
    }

    /// A serialized `ClineError` reads as its `message`; anything else is the
    /// error's own text.
    #[test]
    fn a_stream_error_reads_as_its_message() {
        let serialized = r#"{"message":"Connection error.","status":null,"request_id":null,"details":{"code":"ECONNRESET"}}"#;
        assert_eq!(stream_error_message(serialized), "Connection error.");
        assert_eq!(stream_error_message("502 Bad Gateway"), "502 Bad Gateway");
        assert_eq!(stream_error_message(r#"{"message":"  "}"#), r#"{"message":"  "}"#);
        assert_eq!(stream_error_message("429"), "429");
    }

    /// A pre-3.x task with native tool calling answers a `tool_use` with a
    /// `tool_result` block: it settles that call, by its `tool_use_id`, and
    /// makes no item. The conversation view is what it always was.
    #[test]
    fn a_legacy_native_tool_result_settles_its_call() {
        let tmp = tempfile::tempdir().unwrap();
        write_legacy_task(
            tmp.path(),
            "t1",
            json!([
                {"role": "user", "content": [{"type": "text", "text": "<task>\nread main\n</task>"}], "ts": 1_000_i64},
                {"role": "assistant", "ts": 2_000_i64, "content": [
                    {"type": "text", "text": "Reading it."},
                    {"type": "tool_use", "id": "toolu_1", "name": "read_file",
                     "input": {"path": "src/main.rs"}}
                ]},
                {"role": "user", "ts": 3_000_i64, "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1",
                     "content": [{"type": "text", "text": "fn main() {}"}]},
                    {"type": "text", "text": "<environment_details>\n# Current Time\nnow\n</environment_details>"}
                ]},
                {"role": "assistant", "content": [{"type": "text", "text": "It only has an empty main."}], "ts": 4_000_i64}
            ]),
            None,
        );
        let parser = ClineParser::with_base_dir(tmp.path().to_path_buf());

        let events = parser.read_events("t1", "seg-1").expect("events");
        assert_eq!(events, parser.read_events("t1", "seg-1").expect("events"));
        let turns = event_turns(&events);
        assert_eq!(turn_ids(&turns), ["record-0"]);
        assert_eq!(kinds(&turns[0]), ["user", "text", "tool", "text"]);
        let call = turns[0].items[2];
        assert_eq!(call.id.as_str(), "seg-1:cline:t1:m:record-1:1");
        assert_eq!(call.status, ItemStatus::Completed);
        match &call.body {
            ItemBody::ToolCall(tool) => assert_eq!(tool.output.as_deref(), Some("fn main() {}")),
            other => panic!("expected a tool call, got {other:?}"),
        }

        let detail = parser.get_conversation("t1").expect("detail");
        let roles: Vec<String> = detail
            .turns
            .iter()
            .map(|turn| format!("{:?}", turn.role))
            .collect();
        assert_eq!(roles, ["User", "Assistant", "Assistant"]);
        assert!(detail
            .turns
            .iter()
            .flat_map(|turn| &turn.blocks)
            .all(|block| !matches!(block, ContentBlock::ToolResult { .. })));
    }
}
