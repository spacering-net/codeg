use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::acp_native::{agent_turn_opener, message_from_turn, KnownTurns};
use crate::history_events::{events_from_messages, AgentEvent, NativeIds};
use crate::models::{
    AgentType, ContentBlock, ConversationDetail, ConversationSummary, MessageTurn, TurnRole,
};
use crate::parsers::{
    compute_session_stats, folder_name_from_path, merge_context_window_stats, message_turn_count,
    relocate_orphaned_tool_results, structurize_read_tool_output, title_from_user_text,
    truncate_str, visible_user_text_without_internal_frames, AgentEnv, AgentParser, ParseError,
};

/// Caps mirroring the Grok parser: bound a single tool output / input preview
/// so one noisy command can't bloat a conversation detail payload.
const CURSOR_TOOL_OUTPUT_CAP: usize = 100_000;
const CURSOR_TOOL_INPUT_CAP: usize = 8_000;

/// The id given to a tool call the store recorded without its own
/// `tool_call_id` (field 57), for the call and its result: this prefix, the
/// turn's place in the store, the step's place in the turn and the call's
/// block index in the turn, `cursor-tool-<turn>-<step>-<block>`. The turn keeps
/// two turns' calls apart, so `relocate_orphaned_tool_results` never takes one
/// turn's result for another's.
const CURSOR_SYNTHETIC_TOOL_ID_PREFIX: &str = "cursor-tool-";

/// `agent.v1.SimulatedMsgReason` value for background task completion wake-ups
/// (`cursor-agent` 2026.12.23-045d656). Other simulated reasons (such as
/// `PLAN_EXECUTION = 1`, IDE quick actions, or unknown future values) stay
/// conservatively visible until audited against real stores.
const SIMULATED_REASON_BACKGROUND_TASK_COMPLETION: u64 = 3;

/// `agent.v1.TurnRunStatus` terminal variants (`2 = COMPLETED`, `3 = FAILED`,
/// `4 = INTERRUPTED`). Non-terminal runs (`0 = UNSPECIFIED`, `1 = RUNNING`)
/// only supply a start timestamp, never a finished duration.
const TURN_RUN_STATUS_COMPLETED: u64 = 2;
const TURN_RUN_STATUS_FAILED: u64 = 3;
const TURN_RUN_STATUS_INTERRUPTED: u64 = 4;

/// Allowed flush skew between ACP `end_turn` (which closes codeg's timing
/// journal entry) and Cursor's asynchronous `TurnRunRecord.finished_at_ms`
/// write to `store.db` (measured ~182 ms on real sessions). Only applied when
/// a turn's start is already proven inside the journal window.
const RUN_RECORD_END_SLOP_MS: u64 = 1_000;

/// How far Cursor's message/step/run stamps may sit outside the journal window
/// of the prompt they belong to. The CLI never writes those stamps itself (they
/// arrive in the server's blobs), while the journal is stamped by this
/// machine's clock, so an ordinary turn on a machine whose clock is a second or
/// two off falls slightly outside its own window. The check only has to tell a
/// turn from an OLDER identical prompt, which this margin does not blur.
///
/// Background continuations are placed by their raw stamps, since a skew cannot
/// be told from network latency. A skewed clock can therefore move a split
/// between two replies of one request (their sum stays exact), or count one
/// that ran in the request's last moments on top of it, by at most the skew.
const SERVER_CLOCK_SKEW_MS: u64 = 5_000;

/// Resolve Cursor's config home, mirroring the CLI's own chain:
/// `CURSOR_CONFIG_DIR`, else `$XDG_CONFIG_HOME/cursor`, else `~/.cursor`.
/// The CLI's chat store (`chats/`) and `cli-config.json` live under this path;
/// the user-level `mcp.json` does NOT (the CLI hardcodes `~/.cursor/mcp.json`).
pub fn resolve_cursor_config_dir() -> PathBuf {
    resolve_cursor_config_dir_for_env(&AgentEnv::inherited())
}

/// The config home of the Cursor CLI launched with `env`.
pub fn resolve_cursor_config_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_cursor_config_from(
        env.var_os("CURSOR_CONFIG_DIR"),
        env.var_os("XDG_CONFIG_HOME"),
        dirs::home_dir(),
    )
}

fn resolve_cursor_config_from(
    config_env: Option<OsString>,
    xdg_env: Option<OsString>,
    home_dir: Option<PathBuf>,
) -> PathBuf {
    if let Some(dir) = config_env.filter(|value| !value.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(xdg) = xdg_env.filter(|value| !value.is_empty()) {
        return PathBuf::from(xdg).join("cursor");
    }
    home_dir.unwrap_or_default().join(".cursor")
}

/// Cursor (cursor-agent CLI) stores each conversation as a **SQLite blob
/// store**. Interactive CLI/IDE chats — and the sub-agent children spawned by
/// `task` tool calls — are grouped by the MD5 of the resolved working
/// directory, while ACP sessions (what codeg drives) live under a flat
/// per-session root with a JSON sidecar:
///
/// ```text
/// $CURSOR_CONFIG_DIR/                (default ~/.cursor)
/// ├── chats/
/// │   └── <md5-hex-of-cwd>/          # createHash("md5").update(resolve(cwd))
/// │       └── <chat-uuid>/
/// │           └── store.db           # blobs(id TEXT, data BLOB) + meta(key, value)
/// └── acp-sessions/
///     └── <session-uuid>/
///         ├── meta.json              # {schemaVersion, cwd, title}
///         └── store.db               # same blob-store format
/// ```
///
/// `meta` key `"0"` holds the chat metadata as **hex-encoded UTF-8 JSON**:
/// `{agentId, latestRootBlobId (hex), name, createdAt, mode, isRunEverything,
/// approvalMode, lastUsedModel, subagentInfo, …}` (legacy `mode:"auto-run"`
/// maps to `default`). `blobs` is a content-addressed DAG of protobuf
/// (`agent.v1.*`) messages, ids stored as lowercase hex:
///
/// ```text
/// latestRootBlobId → ConversationStateStructure
///   .turns[] (blob ids) → ConversationTurnStructure
///     .agent_conversation_turn:
///        .user_message (blob id) → UserMessage{text, rich_text, text_blob_id}
///        .steps[] (blob ids) → ConversationStep (oneof assistant_message /
///                              thinking_message / tool_call{ToolCall oneof})
///     .shell_conversation_turn:  user-typed `!` commands
///        .shell_command / .shell_output (blob ids)
///   .token_details {used_tokens, max_tokens}
///   .turn_timings[] {duration_ms, timestamp_ms}   (aligned with .turns)
///   .tracked_git_repo_branches[] {repo_path, branch_name}
/// ```
///
/// The schema was extracted from the CLI's own protobuf-es runtime field
/// tables (2026.07.16 bundle); every decode below is defensive — unknown
/// fields are skipped and unknown tool variants degrade to a generic tool
/// card — so an upstream schema drift renders less detail instead of failing.
pub struct CursorParser {
    chats_dir: PathBuf,
    acp_sessions_dir: PathBuf,
    /// Root of codeg's own per-turn timing journal (`crate::turn_timings`) —
    /// overlays full prompt → `end_turn` wall spans on ACP turns whose store
    /// lacks root `turn_timings` or complete native run spans.
    turn_timings_root: PathBuf,
}

impl CursorParser {
    pub fn new() -> Self {
        Self::for_env(&AgentEnv::inherited())
    }

    /// The history of the Cursor CLI launched with `env`. The turn-timing
    /// journal is codeg's own and does not move with it.
    pub fn for_env(env: &AgentEnv) -> Self {
        let config_dir = resolve_cursor_config_dir_for_env(env);
        Self {
            chats_dir: config_dir.join("chats"),
            acp_sessions_dir: config_dir.join("acp-sessions"),
            turn_timings_root: codeg_base::paths::codeg_turn_timings_root(),
        }
    }

    /// Construct a parser pointed at an explicit `chats` directory (tests).
    /// The ACP-session root is derived as its `acp-sessions` sibling, and the
    /// timing journal as its `turn-timings` sibling.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_base_dir(chats_dir: PathBuf) -> Self {
        let sibling = |name: &str| {
            chats_dir
                .parent()
                .map(|p| p.join(name))
                .unwrap_or_else(|| PathBuf::from(name))
        };
        let acp_sessions_dir = sibling("acp-sessions");
        let turn_timings_root = sibling("turn-timings");
        Self {
            chats_dir,
            acp_sessions_dir,
            turn_timings_root,
        }
    }

    fn build_summary(&self, chat_dir: &Path, chat_id: &str) -> Option<ConversationSummary> {
        let conn = BlobStore::open(&chat_dir.join("store.db"), &CURSOR_LAYOUT)?;
        let meta = read_chat_meta(&conn)?;
        // Sub-agent transcripts are children of a main chat; only top-level
        // chats are listed (mirrors the other parsers).
        if meta.is_subagent {
            return None;
        }
        let state = meta
            .latest_root_blob_id
            .as_deref()
            .and_then(|id| read_blob(&conn, id))
            .map(|bytes| decode_state(&bytes))?;
        // A chat that never got a turn (e.g. `create-chat`, or an ACP session
        // opened without a prompt) is metadata-only — not listed.
        if state.turn_blob_ids.is_empty() {
            return None;
        }
        let header = scan_turn_headers(&conn, &state);
        if header.message_count == 0 {
            return None;
        }
        let sidecar = read_sidecar_meta(chat_dir);
        let title = meta
            .name
            .clone()
            .or_else(|| sidecar.title.clone())
            .or_else(|| header.first_user_text.as_deref().map(title_from_user_text));
        Some(summary_from(
            chat_id,
            &meta,
            &state,
            &sidecar,
            title,
            header.message_count,
        ))
    }

    /// The conversation, and the ids of the assistant turns in it that answer a
    /// background task's completion: turns Cursor started by itself, whose
    /// simulated user message is hidden (see [`classify_user_message`]).
    /// `None` when the store holds no conversation. One that lacks a blob it
    /// has is an error: its turns go by their position, so a turn left out
    /// would give the ones after it other ids.
    fn build_detail(
        &self,
        chat_dir: &Path,
        chat_id: &str,
    ) -> Result<Option<(ConversationDetail, HashSet<String>)>, ParseError> {
        let Some(conn) = BlobStore::open(&chat_dir.join("store.db"), &CURSOR_LAYOUT) else {
            return Ok(None);
        };
        let Some(meta) = read_chat_meta(&conn) else {
            return Ok(None);
        };
        let state = meta
            .latest_root_blob_id
            .as_deref()
            .and_then(|id| read_blob(&conn, id))
            .map(|bytes| decode_state(&bytes))
            .unwrap_or_default();

        let BuiltTurns { mut turns, sources } = build_turns(&conn, &state, &meta);
        conn.all_read()?;
        // Overlay codeg's own turn-span journal — recorded live by the ACP
        // connection layer. It fills turns the store left without a full span
        // and upgrades partial tool/step fallback clocks to the observed
        // prompt → `end_turn` wall span (partitioned across any in-request
        // background continuations so durations never double-count). CLI-native
        // chats simply have no journal file (empty vec, no-op).
        //
        // Deliberately NO unbounded `backfill_turn_durations(&mut turns, &[])`
        // after this: Cursor carries per-message and per-step clocks (and
        // background continuations can arrive minutes after a prompt ended), so
        // tiling gaps across unrelated turns would turn idle time into fake
        // reply duration and undo journal deduplication.
        apply_turn_timing_journal(
            &mut turns,
            &sources,
            &crate::turn_timings::read_turn_timings_in(
                &self.turn_timings_root,
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                chat_id,
            ),
        );
        relocate_orphaned_tool_results(&mut turns);
        structurize_read_tool_output(&mut turns);

        // Cursor records only a session-level context meter (token_details);
        // pair it with the turns' aggregate stats so the status bar shows the
        // context ring.
        let session_stats = merge_context_window_stats(
            compute_session_stats(&turns),
            state.used_tokens,
            state.max_tokens,
        );

        let title = sources
            .iter()
            .filter(|s| !s.is_simulated)
            .filter_map(|s| s.user_idx)
            .find_map(|u_idx| {
                turns[u_idx].blocks.iter().find_map(|b| match b {
                    ContentBlock::Text { text } => visible_user_text_without_internal_frames(text)
                        .map(|clean| title_from_user_text(&clean)),
                    _ => None,
                })
            });
        let sidecar = read_sidecar_meta(chat_dir);
        let title = meta.name.clone().or_else(|| sidecar.title.clone()).or(title);
        let summary = summary_from(
            chat_id,
            &meta,
            &state,
            &sidecar,
            title,
            message_turn_count(&turns),
        );

        let continuations = sources
            .iter()
            .filter(|s| s.kind == CursorTurnKind::BackgroundCompletion)
            .filter_map(|s| s.assistant_idx)
            .map(|a_idx| turns[a_idx].id.clone())
            .collect();
        let detail = ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: None,
        };
        Ok(Some((detail, continuations)))
    }

    /// [`Self::build_detail`] of a conversation id.
    fn detail_of(
        &self,
        conversation_id: &str,
    ) -> Result<(ConversationDetail, HashSet<String>), ParseError> {
        let found = match self.find_chat_dir(conversation_id) {
            Some(chat_dir) => self.build_detail(&chat_dir, conversation_id)?,
            None => None,
        };
        found.ok_or_else(|| ParseError::ConversationNotFound(conversation_id.to_string()))
    }

    /// Locate the directory matching `conversation_id`: the flat
    /// `acp-sessions/<uuid>/` root first (direct hit), then the
    /// `chats/<md5>/<uuid>/` buckets (two shallow levels).
    fn find_chat_dir(&self, conversation_id: &str) -> Option<PathBuf> {
        let acp_candidate = self.acp_sessions_dir.join(conversation_id);
        if acp_candidate.join("store.db").is_file() {
            return Some(acp_candidate);
        }
        for group in read_subdirs(&self.chats_dir) {
            let candidate = group.join(conversation_id);
            if candidate.join("store.db").is_file() {
                return Some(candidate);
            }
        }
        None
    }

    /// Append `chat_dir`'s summary to `out` when it holds a listable store.
    fn collect_summary(&self, chat_dir: &Path, out: &mut Vec<ConversationSummary>) {
        let Some(chat_id) = chat_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        if !chat_dir.join("store.db").is_file() {
            return;
        }
        if let Some(summary) = self.build_summary(chat_dir, &chat_id) {
            out.push(summary);
        }
    }
}

impl Default for CursorParser {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentParser for CursorParser {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let mut conversations = Vec::new();
        for group in read_subdirs(&self.chats_dir) {
            for chat_dir in read_subdirs(&group) {
                self.collect_summary(&chat_dir, &mut conversations);
            }
        }
        // ACP sessions (codeg-driven) live under the flat per-uuid root.
        for chat_dir in read_subdirs(&self.acp_sessions_dir) {
            self.collect_summary(&chat_dir, &mut conversations);
        }
        conversations.sort_by_key(|c| std::cmp::Reverse(c.started_at));
        Ok(conversations)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        self.detail_of(conversation_id).map(|(detail, _)| detail)
    }

    /// The turns `get_conversation` builds from the store's records, one
    /// message each (the blob DAG has no flat message list to expose), named
    /// by [`NativeIds`]: a tool call goes by its `tool_call_id` (field 57), the
    /// `cursor-tool-<turn>-<step>-<block>` id given to one stored without it, or
    /// the `cursor-shell-<n>` id of a `!` shell turn's card, all unique;
    /// anything else by its position, `m:cursor-turn-<n>:<block>` (blobs are
    /// content-addressed, so two identical steps share a blob id and it names
    /// no single item). The store keeps no stop reason, so every turn ends the
    /// default way. The reply to a background task's completion is a turn of
    /// the agent's own (origin `Agent`), opened by an event-only marker in place
    /// of the hidden notification.
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        let (detail, continuations) = self.detail_of(conversation_id)?;
        let mut hooks = KnownTurns::default();
        let mut messages = Vec::with_capacity(detail.turns.len() + continuations.len());
        for turn in detail.turns {
            if continuations.contains(&turn.id) {
                let opener = format!("{}-wake", turn.id);
                hooks.agent_openers.insert(opener.clone());
                messages.push(agent_turn_opener(opener, turn.timestamp));
            }
            messages.push(message_from_turn(turn));
        }
        Ok(events_from_messages(
            AgentType::Cursor,
            segment,
            conversation_id,
            &messages,
            &NativeIds {
                kind: AgentType::Cursor,
            },
            &hooks,
        ))
    }
}

fn summary_from(
    chat_id: &str,
    meta: &ChatMeta,
    state: &DecodedState,
    sidecar: &SidecarMeta,
    title: Option<String>,
    message_count: u32,
) -> ConversationSummary {
    // The sidecar cwd is authoritative for ACP sessions: their stores are
    // keyed by session uuid (no md5(cwd) bucket), and the workspace refs
    // inside the DAG only appear once a turn ran.
    let folder_path = sidecar.cwd.clone().or_else(|| state.workspace_path());
    let folder_name = folder_path.as_deref().map(folder_name_from_path);
    let started_at = meta
        .created_at_ms
        .or(state.started_ms)
        .or_else(|| state.timings.first().and_then(|t| t.timestamp_ms))
        .and_then(ms_to_utc)
        .unwrap_or_else(Utc::now);
    let ended_at = state
        .timings
        .last()
        .and_then(|t| Some(t.timestamp_ms? + t.duration_ms.unwrap_or(0)))
        .and_then(ms_to_utc);
    ConversationSummary {
        id: chat_id.to_string(),
        agent_type: AgentType::Cursor,
        folder_path,
        folder_name,
        title,
        started_at,
        ended_at,
        message_count,
        model: meta.last_used_model.clone(),
        git_branch: state.git_branch.clone(),
        parent_id: None,
        parent_tool_use_id: None,
        delegation_call_id: None,
    }
}

pub(super) fn ms_to_utc(ms: u64) -> Option<DateTime<Utc>> {
    Utc.timestamp_millis_opt(i64::try_from(ms).ok()?).single()
}

/// Lightweight summary of a session's turn headers: visible message count plus
/// the first real user prompt's text for the title fallback. Mirrors
/// [`build_turns`]'s visibility rules without decoding tool payloads or
/// base64-encoding images, and stops probing a turn's steps as soon as one
/// renderable step is found.
pub(super) struct TurnHeaderSummary {
    pub(super) message_count: u32,
    pub(super) first_user_text: Option<String>,
}

pub(super) fn scan_turn_headers(conn: &BlobStore, state: &DecodedState) -> TurnHeaderSummary {
    let mut message_count = 0u32;
    let mut first_user_text: Option<String> = None;

    for turn_id in &state.turn_blob_ids {
        let Some(turn_bytes) = read_blob(conn, turn_id) else {
            continue;
        };
        if let Some(agent_turn) = wire::first_message(&turn_bytes, 1) {
            if let Some(user_ref) = wire::first_bytes(&agent_turn, 1) {
                let msg = read_user_message(conn, &user_ref);
                let user_meta = decode_user_meta(&msg);
                if conn.classify(&user_meta) == CursorTurnKind::UserPrompt {
                    let visible_text = decode_user_text(conn, &msg)
                        .as_deref()
                        .and_then(visible_user_text_without_internal_frames);
                    if let Some(clean) = visible_text {
                        message_count += 1;
                        if user_meta.is_simulated_msg != Some(true) && first_user_text.is_none() {
                            first_user_text = Some(clean);
                        }
                    } else if has_user_images(conn, &msg) {
                        message_count += 1;
                    }
                }
            }
            if agent_turn_has_visible_steps(conn, &agent_turn) {
                message_count += 1;
            }
        } else if let Some(shell_turn) = wire::first_message(&turn_bytes, 2) {
            let command = wire::first_bytes(&shell_turn, 1)
                .and_then(|id| {
                    let msg = read_blob(conn, &id).unwrap_or(id);
                    wire::first_str(&msg, 1)
                })
                .unwrap_or_default();
            if !command.trim().is_empty() {
                message_count += 2;
                if first_user_text.is_none() {
                    first_user_text = Some(format!("! {command}"));
                }
            }
        }
    }

    TurnHeaderSummary {
        message_count,
        first_user_text,
    }
}

fn blob_is_non_empty(conn: &BlobStore, id: &[u8]) -> bool {
    conn.db
        .query_row(conn.layout.blob_len, [conn.blob_key(id)], |row| {
            row.get::<_, i64>(0)
        })
        .is_ok_and(|len| len > 0)
}

/// Lightweight mirror of [`decode_user_images`] for list summaries: checks
/// whether any image attachment resolves to a non-empty blob without reading
/// or base64-encoding the image bytes.
fn has_user_images(conn: &BlobStore, msg: &[u8]) -> bool {
    for (no, val) in wire::Fields::new(msg) {
        if no != 3 {
            continue;
        }
        let Some(attachment) = val.bytes() else {
            continue;
        };
        let Some(image) = wire::first_message(attachment, 1) else {
            continue;
        };
        if wire::first_str(&image, 7)
            .filter(|m| m.starts_with("image/"))
            .is_none()
        {
            continue;
        }
        if wire::first_bytes(&image, 1).is_some_and(|id| blob_is_non_empty(conn, &id)) {
            return true;
        }
    }
    false
}

/// True when `agent_turn` holds at least one step [`decode_step`] would project
/// into a visible `ContentBlock`. Stops at the first hit so listing does not
/// walk hundreds of steps per turn.
fn agent_turn_has_visible_steps(conn: &BlobStore, agent_turn: &[u8]) -> bool {
    for (no, val) in wire::Fields::new(agent_turn) {
        if no != 2 {
            continue;
        }
        let Some(step_ref) = val.bytes() else {
            continue;
        };
        let step = read_blob(conn, step_ref).unwrap_or_else(|| step_ref.to_vec());
        if step_has_visible_content(&step) {
            return true;
        }
    }
    false
}

fn step_has_visible_content(step: &[u8]) -> bool {
    for (no, val) in wire::Fields::new(step) {
        let Some(body) = val.bytes() else { continue };
        let visible = match no {
            1 | 3 => wire::first_str(body, 1).is_some_and(|t| !t.is_empty()),
            2 => wire::Fields::new(body).any(|(fno, v)| {
                fno != 57 && tool_name_for_field(fno).is_some() && v.bytes().is_some()
            }),
            _ => false,
        };
        if visible {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// store.db access
// ---------------------------------------------------------------------------

/// Chat metadata from `meta["0"]` (hex-encoded UTF-8 JSON).
#[derive(Default)]
pub(super) struct ChatMeta {
    pub(super) name: Option<String>,
    pub(super) created_at_ms: Option<u64>,
    pub(super) last_used_model: Option<String>,
    pub(super) latest_root_blob_id: Option<Vec<u8>>,
    pub(super) is_subagent: bool,
}

/// Where a blob store keeps things. Grok 2.x runs on Cursor's agent host and
/// writes the same `agent.v1` DAG into tables of its own
/// (`parsers::grok::agent_host`), so the decoding below serves both.
pub(super) struct StoreLayout {
    /// Fails on a handle that cannot read this layout.
    probe: &'static str,
    /// The blob with key `?1`, and its length.
    blob: &'static str,
    blob_len: &'static str,
    /// What comes before the hex id in a blob's key.
    key_prefix: &'static str,
    /// Whether every simulated user message is hidden, whatever its reason
    /// (see [`BlobStore::classify`]).
    hides_every_simulated_message: bool,
}

/// `store.db` of cursor-agent.
const CURSOR_LAYOUT: StoreLayout = StoreLayout {
    probe: "SELECT count(*) FROM meta",
    blob: "SELECT data FROM blobs WHERE id = ?1",
    blob_len: "SELECT length(data) FROM blobs WHERE id = ?1 AND typeof(data) = 'blob'",
    key_prefix: "",
    hides_every_simulated_message: false,
};

/// `session.sqlite` of the agent host Grok 2.x runs on. Grok marks each prompt
/// it wrote itself `hideFromScrollback` on the wire, whatever the reason (3 for
/// a finished background task, 31 for a goal it goes on with).
pub(super) const AGENT_HOST_LAYOUT: StoreLayout = StoreLayout {
    probe: "SELECT count(*) FROM ItemTable",
    blob: "SELECT value FROM cursorDiskKV WHERE key = ?1",
    blob_len: "SELECT length(value) FROM cursorDiskKV WHERE key = ?1 AND typeof(value) = 'blob'",
    key_prefix: "agentKv:blob:",
    hides_every_simulated_message: true,
};

/// An open blob store.
pub(super) struct BlobStore {
    pub(super) db: Connection,
    layout: &'static StoreLayout,
    /// What kept [`read_blob`] from a blob, the first time.
    unread: RefCell<Option<rusqlite::Error>>,
}

impl BlobStore {
    pub(super) fn open(path: &Path, layout: &'static StoreLayout) -> Option<Self> {
        // Prefer a read-only handle — codeg never mutates the CLI's stores.
        // The CLI keeps live stores in WAL mode with most data in `-wal`; after a
        // CLI crash the wal-index can need recovery, which a read-only connection
        // is not allowed to run (SQLITE_READONLY_RECOVERY). Fall back to a
        // read-write handle (no CREATE) — recovery rebuilds the index without
        // altering database content, exactly as the CLI's own next open would.
        Self::try_open(path, layout, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .or_else(|| Self::try_open(path, layout, OpenFlags::SQLITE_OPEN_READ_WRITE))
    }

    fn try_open(path: &Path, layout: &'static StoreLayout, access: OpenFlags) -> Option<Self> {
        let db =
            Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
        // The CLI may hold the store open while codeg lists sessions; give reads a
        // short grace period instead of failing on a transient lock.
        let _ = db.busy_timeout(std::time::Duration::from_millis(200));
        // Opening is lazy — probe so a handle that cannot actually read (stale WAL
        // index, foreign schema) reports failure here instead of yielding no rows.
        db.query_row(layout.probe, [], |row| row.get::<_, i64>(0))
            .ok()?;
        Some(Self {
            db,
            layout,
            unread: RefCell::default(),
        })
    }

    /// Whether every blob asked for since the last call was read, or isn't
    /// there. What was built without one that is lacks a part.
    pub(super) fn all_read(&self) -> Result<(), ParseError> {
        match self.unread.take() {
            Some(error) => Err(ParseError::Db(sea_orm::DbErr::Custom(format!(
                "a blob can't be read: {error}"
            )))),
            None => Ok(()),
        }
    }

    fn blob_key(&self, id: &[u8]) -> String {
        format!("{}{}", self.layout.key_prefix, hex_encode(id))
    }

    /// [`classify_user_message`] by this store's rule.
    fn classify(&self, meta: &UserMessageMeta) -> CursorTurnKind {
        if self.layout.hides_every_simulated_message && meta.is_simulated_msg == Some(true) {
            return CursorTurnKind::BackgroundCompletion;
        }
        classify_user_message(meta)
    }
}

/// Sidecar `meta.json` beside an ACP session's `store.db`
/// (`acp-sessions/<uuid>/meta.json`): `{schemaVersion, cwd, title}`. Absent
/// for `chats/` stores — every field degrades to `None`.
#[derive(Default)]
struct SidecarMeta {
    cwd: Option<String>,
    title: Option<String>,
}

fn read_sidecar_meta(chat_dir: &Path) -> SidecarMeta {
    let Ok(raw) = std::fs::read_to_string(chat_dir.join("meta.json")) else {
        return SidecarMeta::default();
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return SidecarMeta::default();
    };
    let non_empty = |field: &str| {
        v.get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    SidecarMeta {
        cwd: non_empty("cwd"),
        title: non_empty("title"),
    }
}

fn read_chat_meta(conn: &BlobStore) -> Option<ChatMeta> {
    let raw: String = conn
        .db
        .query_row("SELECT value FROM meta WHERE key = '0'", [], |row| {
            row.get(0)
        })
        .ok()?;
    // The value is hex-encoded UTF-8 JSON; tolerate a plain-JSON variant
    // defensively (older stores).
    let json_text = if raw.trim_start().starts_with('{') {
        raw
    } else {
        String::from_utf8(hex_decode(raw.trim())?).ok()?
    };
    let v: Value = serde_json::from_str(&json_text).ok()?;

    let non_empty = |s: &str| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_string())
    };
    Some(ChatMeta {
        name: v.get("name").and_then(Value::as_str).and_then(non_empty),
        created_at_ms: json_ms(v.get("createdAt")),
        last_used_model: v
            .get("lastUsedModel")
            .and_then(Value::as_str)
            .and_then(non_empty),
        latest_root_blob_id: v
            .get("latestRootBlobId")
            .and_then(Value::as_str)
            .and_then(hex_decode),
        is_subagent: v
            .get("subagentInfo")
            .is_some_and(|s| !s.is_null()),
    })
}

/// Accept `createdAt` as epoch-ms number or RFC3339 string.
fn json_ms(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let s = v.as_str()?;
    DateTime::parse_from_rfc3339(s)
        .ok()
        .and_then(|dt| u64::try_from(dt.timestamp_millis()).ok())
}

/// The blob `id`; `None` when the store has none (a message or a step may be
/// written where its id would be). One that can't be read now, the CLI holding
/// the store, is `None` as well, and [`BlobStore::all_read`] tells.
pub(super) fn read_blob(conn: &BlobStore, id: &[u8]) -> Option<Vec<u8>> {
    let read = conn
        .db
        .query_row(conn.layout.blob, [conn.blob_key(id)], |row| {
            row.get::<_, Vec<u8>>(0)
        });
    match read {
        Ok(blob) => Some(blob),
        // No row, or one that holds no blob.
        Err(rusqlite::Error::QueryReturnedNoRows | rusqlite::Error::InvalidColumnType(..)) => None,
        Err(error) => {
            let mut unread = conn.unread.borrow_mut();
            if unread.is_none() {
                *unread = Some(error);
            }
            None
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub(super) fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || s.is_empty() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

// ---------------------------------------------------------------------------
// Minimal protobuf wire-format reader (varint / length-delimited / fixed).
// ---------------------------------------------------------------------------

pub(super) mod wire {
    pub enum Val<'a> {
        Varint(u64),
        Fixed64(u64),
        Bytes(&'a [u8]),
        /// 32-bit scalars (float/fixed32) — parsed to keep the field stream
        /// aligned; no cursor message we decode carries one we read.
        Fixed32,
    }

    impl<'a> Val<'a> {
        pub fn bytes(&self) -> Option<&'a [u8]> {
            match self {
                Val::Bytes(b) => Some(b),
                _ => None,
            }
        }
        pub fn str(&self) -> Option<&'a str> {
            std::str::from_utf8(self.bytes()?).ok()
        }
        pub fn u64(&self) -> Option<u64> {
            match self {
                Val::Varint(v) => Some(*v),
                _ => None,
            }
        }
        pub fn i32(&self) -> Option<i32> {
            // int32/int64/enum are varint-encoded (negatives use 10 bytes).
            self.u64().map(|v| v as i64 as i32)
        }
        pub fn f64(&self) -> Option<f64> {
            match self {
                Val::Fixed64(v) => Some(f64::from_bits(*v)),
                _ => None,
            }
        }
    }

    /// Iterate `(field_number, value)` pairs; stops silently at malformed
    /// input (truncated varint, out-of-bounds length, group wire types).
    pub struct Fields<'a> {
        buf: &'a [u8],
        pos: usize,
        malformed: bool,
    }

    impl<'a> Fields<'a> {
        pub fn new(buf: &'a [u8]) -> Self {
            Self {
                buf,
                pos: 0,
                malformed: false,
            }
        }

        /// Bytes consumed so far.
        pub fn consumed(&self) -> usize {
            self.pos
        }

        /// Whether iteration stopped on malformed input rather than a clean
        /// end-of-buffer. A failed parse may still have advanced `pos` (even
        /// to the buffer end, e.g. a truncated trailing varint), so
        /// `consumed()` alone cannot distinguish the two.
        pub fn is_malformed(&self) -> bool {
            self.malformed
        }

        fn varint(&mut self) -> Option<u64> {
            let mut out: u64 = 0;
            for i in 0..10 {
                let b = *self.buf.get(self.pos)?;
                self.pos += 1;
                out |= u64::from(b & 0x7f) << (7 * i);
                if b & 0x80 == 0 {
                    return Some(out);
                }
            }
            None
        }
    }

    impl<'a> Fields<'a> {
        fn parse_next(&mut self) -> Option<(u32, Val<'a>)> {
            let key = self.varint()?;
            let field_no = u32::try_from(key >> 3).ok()?;
            match key & 0x7 {
                0 => Some((field_no, Val::Varint(self.varint()?))),
                1 => {
                    let end = self.pos.checked_add(8)?;
                    let raw = self.buf.get(self.pos..end)?;
                    self.pos = end;
                    Some((field_no, Val::Fixed64(u64::from_le_bytes(raw.try_into().ok()?))))
                }
                2 => {
                    let len = usize::try_from(self.varint()?).ok()?;
                    let end = self.pos.checked_add(len)?;
                    let raw = self.buf.get(self.pos..end)?;
                    self.pos = end;
                    Some((field_no, Val::Bytes(raw)))
                }
                5 => {
                    let end = self.pos.checked_add(4)?;
                    self.buf.get(self.pos..end)?;
                    self.pos = end;
                    Some((field_no, Val::Fixed32))
                }
                _ => None, // groups (3/4) / invalid: stop
            }
        }
    }

    impl<'a> Iterator for Fields<'a> {
        type Item = (u32, Val<'a>);

        fn next(&mut self) -> Option<Self::Item> {
            if self.pos >= self.buf.len() {
                return None; // clean end
            }
            let item = self.parse_next();
            if item.is_none() {
                self.malformed = true;
            }
            item
        }
    }

    /// First occurrence of length-delimited `field` as raw bytes.
    pub fn first_bytes(buf: &[u8], field: u32) -> Option<Vec<u8>> {
        Fields::new(buf)
            .find(|(no, v)| *no == field && v.bytes().is_some())
            .and_then(|(_, v)| v.bytes().map(<[u8]>::to_vec))
    }

    /// First occurrence of `field` as an embedded message (same wire type as
    /// bytes — the caller decides how to interpret it).
    pub fn first_message(buf: &[u8], field: u32) -> Option<Vec<u8>> {
        first_bytes(buf, field)
    }

    /// First occurrence of `field` as a UTF-8 string.
    pub fn first_str(buf: &[u8], field: u32) -> Option<String> {
        Fields::new(buf)
            .find(|(no, v)| *no == field && v.str().is_some())
            .and_then(|(_, v)| v.str().map(str::to_string))
    }

    /// Whether `buf` decodes as a well-formed field stream to its exact end.
    /// Distinguishes a genuine message wrapper from a text payload whose
    /// leading bytes merely *look* like a field frame (those either fail to
    /// parse — flagged malformed even when the failed parse advanced to the
    /// buffer end — or stop short of the end).
    pub fn is_complete_message(buf: &[u8]) -> bool {
        let mut fields = Fields::new(buf);
        while fields.next().is_some() {}
        !fields.is_malformed() && fields.consumed() == buf.len()
    }
}

/// Decode a protobuf map<string, google.protobuf.Value> whose entries are the
/// repeated occurrences of `entry_field` in `buf` (each entry = {1: key,
/// 2: Value}). This is both `google.protobuf.Struct` (entries at field 1) and
/// `McpArgs.args` (map entries directly at field 2). Unknown/malformed parts
/// degrade to `null`s rather than failing.
fn decode_value_map(buf: &[u8], entry_field: u32) -> Value {
    let mut map = serde_json::Map::new();
    for (no, val) in wire::Fields::new(buf) {
        if no != entry_field {
            continue;
        }
        let Some(entry) = val.bytes() else { continue };
        let mut key: Option<String> = None;
        let mut value = Value::Null;
        for (eno, ev) in wire::Fields::new(entry) {
            match eno {
                1 => key = ev.str().map(str::to_string),
                2 => {
                    if let Some(b) = ev.bytes() {
                        value = decode_proto_value(b);
                    }
                }
                _ => {}
            }
        }
        if let Some(key) = key {
            map.insert(key, value);
        }
    }
    Value::Object(map)
}

/// `google.protobuf.Struct`: its `fields` map entries live at field 1.
fn decode_proto_struct(buf: &[u8]) -> Value {
    decode_value_map(buf, 1)
}

fn decode_proto_value(buf: &[u8]) -> Value {
    for (no, val) in wire::Fields::new(buf) {
        match no {
            1 => return Value::Null,
            2 => {
                if let Some(f) = val.f64() {
                    return serde_json::Number::from_f64(f)
                        .map(Value::Number)
                        .unwrap_or(Value::Null);
                }
            }
            3 => {
                if let Some(s) = val.str() {
                    return Value::String(s.to_string());
                }
            }
            4 => {
                if let Some(b) = val.u64() {
                    return Value::Bool(b != 0);
                }
            }
            5 => {
                if let Some(b) = val.bytes() {
                    return decode_proto_struct(b);
                }
            }
            6 => {
                if let Some(b) = val.bytes() {
                    let items = wire::Fields::new(b)
                        .filter(|(no, _)| *no == 1)
                        .filter_map(|(_, v)| v.bytes().map(decode_proto_value))
                        .collect();
                    return Value::Array(items);
                }
            }
            _ => {}
        }
    }
    Value::Null
}

// ---------------------------------------------------------------------------
// agent.v1 message decoding
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TurnTiming {
    duration_ms: Option<u64>,
    timestamp_ms: Option<u64>,
}

#[derive(Default)]
pub(super) struct DecodedState {
    pub(super) turn_blob_ids: Vec<Vec<u8>>,
    pub(super) used_tokens: Option<u64>,
    pub(super) max_tokens: Option<u64>,
    repo_path: Option<String>,
    pub(super) git_branch: Option<String>,
    timings: Vec<TurnTiming>,
    started_ms: Option<u64>,
    workspace_uris: Vec<String>,
    /// `working_directory` seen on a shell tool call — the workspace fallback
    /// for non-git projects. Filled lazily during turn decoding.
    shell_cwd: std::cell::RefCell<Option<String>>,
}

impl DecodedState {
    /// Workspace path, best source first: the tracked git repo, then any
    /// recorded workspace URI, then a shell call's working directory.
    pub(super) fn workspace_path(&self) -> Option<String> {
        if let Some(repo) = &self.repo_path {
            return Some(repo.clone());
        }
        if let Some(uri) = self.workspace_uris.last() {
            let path = uri.strip_prefix("file://").unwrap_or(uri);
            if !path.trim().is_empty() {
                return Some(path.to_string());
            }
        }
        self.shell_cwd.borrow().clone()
    }
}

/// Decode `agent.v1.ConversationStateStructure` (the DAG root).
pub(super) fn decode_state(buf: &[u8]) -> DecodedState {
    let mut state = DecodedState::default();
    for (no, val) in wire::Fields::new(buf) {
        match no {
            // 8: turns (repeated bytes — blob ids)
            8 => {
                if let Some(b) = val.bytes() {
                    state.turn_blob_ids.push(b.to_vec());
                }
            }
            // 5: token_details {1 used_tokens, 2 max_tokens}
            5 => {
                if let Some(b) = val.bytes() {
                    for (tno, tval) in wire::Fields::new(b) {
                        match tno {
                            1 => state.used_tokens = tval.u64(),
                            2 => state.max_tokens = tval.u64(),
                            _ => {}
                        }
                    }
                }
            }
            // 9: previous_workspace_uris (repeated string)
            9 => {
                if let Some(s) = val.str() {
                    state.workspace_uris.push(s.to_string());
                }
            }
            // 14: turn_timings {1 duration_ms, 2 timestamp_ms}
            14 => {
                if let Some(b) = val.bytes() {
                    let mut timing = TurnTiming::default();
                    for (tno, tval) in wire::Fields::new(b) {
                        match tno {
                            1 => timing.duration_ms = tval.u64(),
                            2 => timing.timestamp_ms = tval.u64(),
                            _ => {}
                        }
                    }
                    state.timings.push(timing);
                }
            }
            // 21: tracked_git_repo_branches {1 repo_path, 2 branch_name}
            21 => {
                if let Some(b) = val.bytes() {
                    if state.repo_path.is_none() {
                        state.repo_path =
                            wire::first_str(b, 1).filter(|s| !s.trim().is_empty());
                        state.git_branch =
                            wire::first_str(b, 2).filter(|s| !s.trim().is_empty());
                    }
                }
            }
            // 26: conversation_started_timestamp_ms
            26 => state.started_ms = val.u64(),
            _ => {}
        }
    }
    state
}

/// Resolve a turn's user-message reference into the raw `UserMessage` bytes.
/// `user_ref` is normally a blob id; fall back to treating it as an inline
/// `UserMessage` if the blob is absent (defensive dual-path).
fn read_user_message(conn: &BlobStore, user_ref: &[u8]) -> Vec<u8> {
    read_blob(conn, user_ref).unwrap_or_else(|| user_ref.to_vec())
}

/// User prompt text from a decoded `UserMessage`: `text` (1), else the
/// large-text blob (`text_blob_id`, 18), else `rich_text` (8).
fn decode_user_text(conn: &BlobStore, msg: &[u8]) -> Option<String> {
    let text = wire::first_str(msg, 1).filter(|s| !s.is_empty());
    if text.is_some() {
        return text;
    }
    if let Some(id) = wire::first_bytes(msg, 18) {
        if let Some(blob) = read_blob(conn, &id) {
            if let Ok(s) = String::from_utf8(blob) {
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
    }
    wire::first_str(msg, 8).filter(|s| !s.is_empty())
}

/// User-attached images from a decoded `UserMessage`.
///
/// Each attachment is a repeated field-3 entry wrapping an image variant at
/// field 1: `{1: image blob id (32 bytes), 2: attachment uuid, 7: mime}`; the
/// referenced blob holds the raw encoded bytes (PNG/JPEG/…), verified against
/// a real ACP session (`89504e47…` magic under `blobs`). Re-encoded as base64
/// for the `ContentBlock::Image` wire shape the frontend renders. Non-image
/// mimes, unresolvable blob ids, and malformed entries are skipped — an
/// attachment we can't decode must not sink the turn's text.
fn decode_user_images(conn: &BlobStore, msg: &[u8]) -> Vec<ContentBlock> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let mut out = Vec::new();
    for (no, val) in wire::Fields::new(msg) {
        if no != 3 {
            continue;
        }
        let Some(attachment) = val.bytes() else {
            continue;
        };
        let Some(image) = wire::first_message(attachment, 1) else {
            continue;
        };
        let Some(mime_type) = wire::first_str(&image, 7).filter(|m| m.starts_with("image/"))
        else {
            continue;
        };
        let Some(bytes) = wire::first_bytes(&image, 1).and_then(|id| read_blob(conn, &id))
        else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        out.push(ContentBlock::Image {
            data: STANDARD.encode(&bytes),
            mime_type,
            uri: None,
        });
    }
    out
}

/// Structured metadata extracted from `agent.v1.UserMessage` for turn
/// classification and arrival timestamping.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct UserMessageMeta {
    /// Field 5 (`is_simulated_msg`): set when Cursor synthesized the turn on
    /// the user's behalf (background task completions, IDE actions, etc.).
    is_simulated_msg: Option<bool>,
    /// Field 9 (`simulated_msg_reason`): `agent.v1.SimulatedMsgReason`.
    simulated_msg_reason: Option<u64>,
    /// Field 25 (`started_at_ms`), falling back to field 1003
    /// (`started_at_us / 1000`). Locates when the prompt or simulated
    /// notification was recorded — never used as execution duration (in real
    /// stores `f25 == f26`).
    started_at_ms: Option<u64>,
}

fn decode_user_meta(msg: &[u8]) -> UserMessageMeta {
    let mut meta = UserMessageMeta::default();
    let mut started_at_us_ms: Option<u64> = None;
    for (no, val) in wire::Fields::new(msg) {
        match no {
            5 => meta.is_simulated_msg = val.u64().map(|v| v != 0),
            9 => meta.simulated_msg_reason = val.u64(),
            25 => meta.started_at_ms = val.u64().filter(|&ms| ms > 0),
            1003 => {
                started_at_us_ms = val.u64().filter(|&us| us >= 1_000).map(|us| us / 1_000);
            }
            _ => {}
        }
    }
    meta.started_at_ms = meta.started_at_ms.or(started_at_us_ms);
    meta
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CursorTurnKind {
    UserPrompt,
    BackgroundCompletion,
    ShellCommand,
}

/// Classify a `UserMessage` strictly from protobuf provenance fields.
///
/// Only `is_simulated_msg == true` paired with `BACKGROUND_TASK_COMPLETION (3)`
/// is hidden from the user-message lane: real user prompts that happen to paste
/// `<system_notification>` XML keep `is_simulated_msg != true`, and IDE-driven
/// simulated prompts or unknown future enum values degrade conservatively to
/// visible rather than silently dropping user actions.
fn classify_user_message(meta: &UserMessageMeta) -> CursorTurnKind {
    if meta.is_simulated_msg == Some(true)
        && meta.simulated_msg_reason == Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION)
    {
        CursorTurnKind::BackgroundCompletion
    } else {
        CursorTurnKind::UserPrompt
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TimeSpan {
    start_ms: u64,
    end_ms: u64,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct TurnRunClock {
    started_at_ms: Option<u64>,
    span: Option<TimeSpan>,
}

/// Decode `AgentConversationTurnStructure.run` (field 17, `TurnRunRecord`):
/// `{ 2: status, 3: started_at_ms, 4: finished_at_ms }`.
fn decode_turn_run(agent_turn: &[u8]) -> TurnRunClock {
    let Some(run) = wire::first_message(agent_turn, 17) else {
        return TurnRunClock::default();
    };
    let mut status: Option<u64> = None;
    let mut started_at_ms: Option<u64> = None;
    let mut finished_at_ms: Option<u64> = None;
    for (no, val) in wire::Fields::new(&run) {
        match no {
            2 => status = val.u64(),
            3 => started_at_ms = val.u64().filter(|&ms| ms > 0),
            4 => finished_at_ms = val.u64().filter(|&ms| ms > 0),
            _ => {}
        }
    }
    let terminal = matches!(
        status,
        Some(
            TURN_RUN_STATUS_COMPLETED | TURN_RUN_STATUS_FAILED | TURN_RUN_STATUS_INTERRUPTED
        )
    );
    let span = match (terminal, started_at_ms, finished_at_ms) {
        (true, Some(start_ms), Some(end_ms)) if end_ms >= start_ms => {
            Some(TimeSpan { start_ms, end_ms })
        }
        _ => None,
    };
    TurnRunClock {
        started_at_ms,
        span,
    }
}

/// Wall-clock stamps folded across one native turn's steps (`ToolCall` f59/f60,
/// `AssistantMessage` f2/f3, `ThinkingMessage` f3/f4).
///
/// Tracks the earliest timestamp, latest step start, latest step end, and
/// whether any individual step had inverted timestamps (`end < start`), so:
/// - a lone `AssistantMessage.started_at_ms` without `completed_at_ms` never
///   invents a completion time or 0 ms duration;
/// - a start-only step after a completed one (Cursor often leaves the closing
///   message's `completed_at_ms` unset) extends the span to its start: the turn
///   was still running then, so the span is a lower bound that neither ends
///   early nor hides a post-window start;
/// - an inverted step (`start > end`) cannot poison `min_ms` or sneak past
///   journal containment checks.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
struct StepClock {
    min_ms: Option<u64>,
    max_start_ms: Option<u64>,
    max_end_ms: Option<u64>,
    has_inverted_step: bool,
}

impl StepClock {
    fn note_step(&mut self, start_ms: Option<u64>, end_ms: Option<u64>) {
        let start_ms = start_ms.filter(|&ms| ms > 0);
        let end_ms = end_ms.filter(|&ms| ms > 0);
        if start_ms.zip(end_ms).is_some_and(|(s, e)| e < s) {
            self.has_inverted_step = true;
            return;
        }
        if let Some(s) = start_ms {
            self.min_ms = Some(self.min_ms.map_or(s, |lo| lo.min(s)));
            self.max_start_ms = Some(self.max_start_ms.map_or(s, |hi| hi.max(s)));
        }
        if let Some(e) = end_ms {
            self.min_ms = Some(self.min_ms.map_or(e, |lo| lo.min(e)));
            self.max_end_ms = Some(self.max_end_ms.map_or(e, |hi| hi.max(e)));
        }
    }

    fn start_ms(&self) -> Option<u64> {
        (!self.has_inverted_step).then_some(self.min_ms).flatten()
    }

    fn latest_activity_ms(&self) -> Option<u64> {
        if self.has_inverted_step {
            return None;
        }
        match (self.max_start_ms, self.max_end_ms) {
            (Some(s), Some(e)) => Some(s.max(e)),
            (Some(s), None) => Some(s),
            (None, Some(e)) => Some(e),
            (None, None) => None,
        }
    }

    /// Latest activity of a turn with at least one completed step.
    fn end_ms(&self) -> Option<u64> {
        self.max_end_ms.and_then(|_| self.latest_activity_ms())
    }

    fn duration_ms(&self) -> Option<u64> {
        match (self.start_ms(), self.end_ms()) {
            (Some(lo), Some(hi)) if hi > lo => Some(hi - lo),
            _ => None,
        }
    }
}

/// Parser-internal provenance for one native DAG turn, keeping Cursor's native
/// turn boundary distinct from Codeg's projected `turns` slice so
/// [`apply_turn_timing_journal`] never conflates an omitted user message or a
/// follow-up continuation with the preceding prompt's own assistant turn.
pub(super) struct CursorTurnSource {
    pub(super) kind: CursorTurnKind,
    /// The turn's own record (`AgentConversationTurnStructure`), for what only
    /// Grok's host writes into it. Empty for a `!` shell turn.
    pub(super) record: Vec<u8>,
    /// Whether `UserMessage.is_simulated_msg == Some(true)` (true for both
    /// hidden background notifications and visible simulated IDE actions, so
    /// title selection and journal pairing stay decoupled from bubble display).
    is_simulated: bool,
    pub(super) user_idx: Option<usize>,
    pub(super) assistant_idx: Option<usize>,
    root_clocked: bool,
    message_started_ms: Option<u64>,
    run_clock: TurnRunClock,
    step_clock: StepClock,
}

impl CursorTurnSource {
    /// Native start of actual assistant execution (terminal run span start,
    /// else step clock start, else non-terminal run start). Kept separate from
    /// `message_started_ms` (notification arrival) so an in-window arrival
    /// cannot mask execution that started after a journal closed.
    fn execution_start_ms(&self) -> Option<u64> {
        self.run_clock
            .span
            .map(|s| s.start_ms)
            .or_else(|| self.step_clock.start_ms())
            .or(self.run_clock.started_at_ms)
    }

    /// Earliest known execution timestamp across `TurnRunRecord` and valid
    /// step clocks so a terminal run start cannot hide an earlier step.
    fn earliest_exec_ms(&self) -> Option<u64> {
        match (self.execution_start_ms(), self.step_clock.start_ms()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Latest known execution start timestamp across `TurnRunRecord` and valid
    /// step clocks.
    fn latest_exec_start_ms(&self) -> Option<u64> {
        let step_max = (!self.step_clock.has_inverted_step)
            .then_some(self.step_clock.max_start_ms)
            .flatten();
        match (self.execution_start_ms(), step_max) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Reliable native completion timestamp for this turn, when present.
    fn native_end_ms(&self) -> Option<u64> {
        self.run_clock
            .span
            .map(|s| s.end_ms)
            .or_else(|| self.step_clock.end_ms())
    }
}

pub(super) struct BuiltTurns {
    pub(super) turns: Vec<MessageTurn>,
    pub(super) sources: Vec<CursorTurnSource>,
}

/// Build codeg turns from the DAG: one User + one Assistant `MessageTurn` per
/// normal `AgentConversationTurnStructure`; background-task completion turns
/// (`is_simulated_msg == true && simulated_msg_reason == 3`) omit the simulated
/// user prompt and emit only their Assistant `MessageTurn` when they carry
/// visible steps; `!`-shell turns render as a user command turn plus an
/// assistant turn holding the terminal card.
pub(super) fn build_turns(conn: &BlobStore, state: &DecodedState, meta: &ChatMeta) -> BuiltTurns {
    let mut turns: Vec<MessageTurn> = Vec::new();
    let mut sources: Vec<CursorTurnSource> = Vec::new();
    let mut logged_simulated_reasons: HashSet<u64> = HashSet::new();

    for (i, turn_id) in state.turn_blob_ids.iter().enumerate() {
        let Some(turn_bytes) = read_blob(conn, turn_id) else {
            continue;
        };
        let timing = state.timings.get(i);
        let root_ts_ms = timing.and_then(|t| t.timestamp_ms);
        let root_duration_ms = timing.and_then(|t| t.duration_ms).filter(|d| *d > 0);
        let root_clocked = root_ts_ms.is_some() || root_duration_ms.is_some();
        let fallback_ts = root_ts_ms
            .and_then(ms_to_utc)
            .or_else(|| meta.created_at_ms.and_then(ms_to_utc))
            .unwrap_or_else(Utc::now);
        let root_completed_at = timing
            .and_then(|t| Some(t.timestamp_ms? + t.duration_ms.unwrap_or(0)))
            .and_then(ms_to_utc);

        if let Some(agent_turn) = wire::first_message(&turn_bytes, 1) {
            let user_msg_bytes = wire::first_bytes(&agent_turn, 1)
                .map(|user_ref| read_user_message(conn, &user_ref));
            let user_meta = user_msg_bytes
                .as_deref()
                .map(decode_user_meta)
                .unwrap_or_default();
            let kind = conn.classify(&user_meta);
            if let Some(reason) = (user_meta.is_simulated_msg == Some(true)
                && kind == CursorTurnKind::UserPrompt)
                .then_some(user_meta.simulated_msg_reason)
                .flatten()
                .filter(|&r| r != 0 && logged_simulated_reasons.insert(r))
            {
                tracing::debug!(
                    target: "codeg_lib::parsers::cursor",
                    reason,
                    "keeping simulated Cursor user message with non-hidden reason"
                );
            }

            let run_clock = if root_clocked {
                TurnRunClock::default()
            } else {
                decode_turn_run(&agent_turn)
            };

            // One pass over the steps: decode blocks and (when the root carries
            // no timing for this turn) fold native step clocks without
            // retaining every raw step payload.
            let want_clock = !root_clocked;
            let mut step_clock = StepClock::default();
            let mut blocks: Vec<ContentBlock> = Vec::new();
            let mut step_idx = 0usize;
            for (no, val) in wire::Fields::new(&agent_turn) {
                if no != 2 {
                    continue;
                }
                let Some(step_ref) = val.bytes() else { continue };
                let step = read_blob(conn, step_ref).unwrap_or_else(|| step_ref.to_vec());
                if want_clock {
                    fold_step_clock(&step, &mut step_clock);
                }
                decode_step(conn, &step, state, i, step_idx, &mut blocks);
                step_idx += 1;
            }

            // Compute timestamps without mixing unrelated clock sources:
            // store-native root timing > terminal `TurnRunRecord` > step clock
            // (keeping start/end from the same source so a non-terminal run
            // start cannot invert against an earlier step end) > non-terminal
            // run start > `UserMessage.f25` arrival stamp > `createdAt`.
            // When `UserMessage` carries no arrival stamp, user and assistant
            // share the same execution-start precedence so `user.timestamp`
            // never falls after `assistant.timestamp`.
            let exec_start_ms = run_clock
                .span
                .map(|s| s.start_ms)
                .or_else(|| step_clock.start_ms())
                .or(run_clock.started_at_ms);
            let user_ts = if root_clocked {
                fallback_ts
            } else {
                user_meta
                    .started_at_ms
                    .or(exec_start_ms)
                    .and_then(ms_to_utc)
                    .unwrap_or(fallback_ts)
            };
            let (assistant_ts, completed_at, duration_ms) = if root_clocked {
                (fallback_ts, root_completed_at, root_duration_ms)
            } else if let Some(run) = run_clock.span {
                (
                    ms_to_utc(run.start_ms).unwrap_or(fallback_ts),
                    ms_to_utc(run.end_ms),
                    (run.end_ms > run.start_ms).then_some(run.end_ms - run.start_ms),
                )
            } else if let Some(step_start) = step_clock.start_ms() {
                (
                    ms_to_utc(step_start).unwrap_or(fallback_ts),
                    step_clock.end_ms().and_then(ms_to_utc),
                    step_clock.duration_ms(),
                )
            } else {
                let ts = run_clock
                    .started_at_ms
                    .or(user_meta.started_at_ms)
                    .and_then(ms_to_utc)
                    .unwrap_or(fallback_ts);
                (ts, None, None)
            };

            let mut user_idx = None;
            if kind == CursorTurnKind::UserPrompt {
                if let Some(msg) = user_msg_bytes.as_deref() {
                    let mut user_blocks: Vec<ContentBlock> = Vec::new();
                    if let Some(text) = decode_user_text(conn, msg) {
                        if !text.trim().is_empty() {
                            user_blocks.push(ContentBlock::Text { text });
                        }
                    }
                    // Text first, then attachments — matching the composer's
                    // send order. An image-only prompt still produces the turn.
                    user_blocks.extend(decode_user_images(conn, msg));
                    if !user_blocks.is_empty() {
                        user_idx = Some(turns.len());
                        turns.push(MessageTurn {
                            send_id: None,
                            extension_appended: Vec::new(),
                            id: String::new(),
                            role: TurnRole::User,
                            blocks: user_blocks,
                            timestamp: user_ts,
                            usage: None,
                            duration_ms: None,
                            model: None,
                            completed_at: None,
                            agent_message_id: None,
                        });
                    }
                }
            }

            let mut assistant_idx = None;
            if !blocks.is_empty() {
                assistant_idx = Some(turns.len());
                turns.push(MessageTurn {
                    send_id: None,
                    extension_appended: Vec::new(),
                    id: String::new(),
                    role: TurnRole::Assistant,
                    blocks,
                    timestamp: assistant_ts,
                    usage: None,
                    duration_ms,
                    model: meta.last_used_model.clone(),
                    completed_at,
                    agent_message_id: None,
                });
            }

            sources.push(CursorTurnSource {
                kind,
                record: agent_turn,
                is_simulated: user_meta.is_simulated_msg == Some(true),
                user_idx,
                assistant_idx,
                root_clocked,
                message_started_ms: user_meta.started_at_ms,
                run_clock,
                step_clock,
            });
        } else if let Some(shell_turn) = wire::first_message(&turn_bytes, 2) {
            // --- user-typed `!` shell command ---
            let command = wire::first_bytes(&shell_turn, 1)
                .and_then(|id| {
                    let msg = read_blob(conn, &id).unwrap_or(id);
                    wire::first_str(&msg, 1)
                })
                .unwrap_or_default();
            let output = wire::first_bytes(&shell_turn, 2).map(|id| {
                let msg = read_blob(conn, &id).unwrap_or(id);
                let stdout = wire::first_str(&msg, 1).unwrap_or_default();
                let stderr = wire::first_str(&msg, 2).unwrap_or_default();
                let exit_code = wire::Fields::new(&msg)
                    .find(|(no, _)| *no == 3)
                    .and_then(|(_, v)| v.i32())
                    .unwrap_or(0);
                (join_streams(&stdout, &stderr), exit_code)
            });
            if command.trim().is_empty() {
                continue;
            }
            let user_idx = turns.len();
            turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: String::new(),
                role: TurnRole::User,
                blocks: vec![ContentBlock::Text {
                    text: format!("! {command}"),
                }],
                timestamp: fallback_ts,
                usage: None,
                duration_ms: None,
                model: None,
                completed_at: None,
                agent_message_id: None,
            });
            let tool_id = format!("cursor-shell-{i}");
            // proto3 leaves a zero exit code off the wire, so a present result
            // without field 3 exited 0; no result at all is unknown.
            let (preview, exit_code) = match output {
                Some((preview, code)) => (preview, Some(i64::from(code))),
                None => (None, None),
            };
            let assistant_idx = turns.len();
            turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: String::new(),
                role: TurnRole::Assistant,
                blocks: vec![
                    ContentBlock::ToolUse {
                        tool_use_id: Some(tool_id.clone()),
                        tool_name: "shell".to_string(),
                        input_preview: bounded_json_preview(
                            &serde_json::json!({ "command": command }),
                        ),
                        status: None,
                        meta: None,
                    },
                    ContentBlock::ToolResult {
                        tool_use_id: Some(tool_id),
                        output_preview: preview,
                        is_error: exit_code.is_some_and(|code| code != 0),
                        agent_stats: None,
                        images: Vec::new(),
                        exit_code,
                    },
                ],
                timestamp: fallback_ts,
                usage: None,
                duration_ms: root_duration_ms,
                model: None,
                completed_at: root_completed_at,
                agent_message_id: None,
            });
            sources.push(CursorTurnSource {
                kind: CursorTurnKind::ShellCommand,
                record: Vec::new(),
                is_simulated: false,
                user_idx: Some(user_idx),
                assistant_idx: Some(assistant_idx),
                root_clocked,
                message_started_ms: None,
                run_clock: TurnRunClock::default(),
                step_clock: StepClock::default(),
            });
        }
    }

    for (i, turn) in turns.iter_mut().enumerate() {
        turn.id = format!("cursor-turn-{i}");
    }
    BuiltTurns { turns, sources }
}

/// Merge codeg's own turn-span journal (`crate::turn_timings`) onto the
/// store's turns: it fills turns the store left without a full span AND
/// upgrades partial step/tool fallback clocks to the observed prompt →
/// `end_turn` wall span at the connection (partitioning one request's span
/// across any in-request background continuations so durations never
/// double-count). Replacement additionally requires the line to BRACKET the
/// existing fallback clock (see [`journal_brackets_assistant`]), so a stale
/// line misattributed across identical prompts cannot overwrite a newer clock.
///
/// Alignment is tail-anchored and hash-verified: walk the real user turns and
/// the journal both **backwards**, pairing while `prompt_hash(user text)`
/// matches the journal line, and STOP at the first mismatch. The tail anchor
/// is what makes the dominant divergence safe — turns recorded before the
/// journal feature existed all sit at the FRONT of a session, so the recorded
/// tail still aligns; a mid-walk confusion (a crash gap, a turn codeg never
/// saw) stops the walk instead of scanning, which could misassign spans
/// between identical prompts. STORE-native clocks (root `turn_timings`,
/// tracked by `CursorTurnSource::root_clocked` — IDE-written chats) always
/// win: the journal only corroborates those pairs.
///
/// Identical-prompt runs get an extra equality guard (Codex review): a line
/// can exist for a turn the store never kept (see the count guard below for
/// the sources), so a run of same-hash journal entries can be LONGER than
/// the store's run of same-text turns — hash pairing alone would then hand
/// that phantom's span to an older identical prompt (image-only prompts all
/// hash as "" and are the easiest collision). Whenever either side is in a
/// same-hash run, both runs must have EQUAL length or the walk stops before
/// assigning anything from that run.
///
/// These guards are defense-in-depth, not a proof: two narrow residuals
/// remain where a WRONG span (not just a missing one) can be assigned — a
/// clean-`end_turn` turn Cursor failed to persist, and a missing journal
/// SUFFIX whose stale tail hash-collides with the store's newest turn. Both
/// are documented in `turn_timings`' module docs; the latter is pinned by
/// `accepted_residual_missing_tail_lines_can_misattribute_span`.
/// The hashes a stored user turn's text may have been journaled under.
///
/// The connection hashes the prompt's own text blocks BEFORE it appends
/// codeg's internal frames (the `@agent` / `@assistant` routing frames, the
/// assistant brief), while Cursor stores the prompt it received: the user's
/// text, then each frame, joined by whatever its ACP server puts between
/// blocks. So the user's text is everything before the first frame, less one
/// joiner — the very string seen between two frames when there are several,
/// otherwise each of the usual ones in turn. Text without a frame keeps its
/// single exact hash.
fn user_prompt_hashes(text: &str) -> Vec<String> {
    use crate::acp::agent_mentions::internal_frame_spans;
    use crate::turn_timings::prompt_hash;
    let spans = internal_frame_spans(text);
    let Some(&(first_start, first_end)) = spans.first() else {
        return vec![prompt_hash(text)];
    };
    let prefix = &text[..first_start];
    let mut joiners: Vec<&str> = Vec::new();
    if let Some(&(second_start, _)) = spans.get(1) {
        joiners.push(&text[first_end..second_start]);
    }
    joiners.extend(["\n\n", "\r\n", "\n", " "]);
    let mut candidates: Vec<&str> = vec![prefix];
    candidates.extend(
        joiners
            .iter()
            .filter(|j| !j.is_empty())
            .filter_map(|j| prefix.strip_suffix(*j)),
    );
    candidates.push(prefix.trim_end());
    let mut hashes: Vec<String> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let hash = prompt_hash(candidate);
        if !hashes.contains(&hash) {
            hashes.push(hash);
        }
    }
    hashes
}

/// Whether a matched journal entry brackets an assistant turn's existing
/// fallback clock (catching stale lines that ended before the turn ran). The
/// prompt's own reply is allowed [`SERVER_CLOCK_SKEW_MS`] on both sides; a
/// background continuation, which may truly have run after the request closed,
/// gets none. A terminal `TurnRunRecord` additionally tolerates
/// [`RUN_RECORD_END_SLOP_MS`] at the tail because Cursor can flush
/// `TurnRunRecord.finished_at_ms` slightly after resolving ACP `end_turn`,
/// provided the run's start itself lies inside the window.
fn journal_brackets_assistant(
    source: &CursorTurnSource,
    turn: &MessageTurn,
    entry: &crate::turn_timings::TurnTiming,
) -> bool {
    let skew_ms = match source.kind {
        CursorTurnKind::UserPrompt => SERVER_CLOCK_SKEW_MS,
        CursorTurnKind::BackgroundCompletion | CursorTurnKind::ShellCommand => 0,
    };
    let j_start = entry.started_at_ms.saturating_sub(skew_ms);
    let j_end = entry.ended_at_ms.saturating_add(skew_ms);
    if source.step_clock.has_inverted_step {
        return false;
    }
    if source
        .message_started_ms
        .is_some_and(|arrival| !(j_start..=j_end).contains(&arrival))
    {
        return false;
    }
    if source
        .step_clock
        .start_ms()
        .is_some_and(|s| !(j_start..=j_end).contains(&s))
    {
        return false;
    }
    if source
        .step_clock
        .latest_activity_ms()
        .is_some_and(|ms| !(j_start..=j_end).contains(&ms))
    {
        return false;
    }
    if turn.duration_ms.is_none() && turn.completed_at.is_none() {
        // Validate actual execution start (`run`/`step`) when present so an
        // in-window arrival cannot mask execution that started outside the
        // journal window.
        if source
            .execution_start_ms()
            .is_some_and(|exec_start| !(j_start..=j_end).contains(&exec_start))
        {
            return false;
        }
        return true;
    }
    // A degenerate zero-span journal entry must never erase an existing
    // fallback duration or completion timestamp.
    if entry.ended_at_ms <= entry.started_at_ms {
        return false;
    }
    let fallback_start = turn.timestamp.timestamp_millis();
    let fallback_end = turn
        .completed_at
        .map(|c| c.timestamp_millis())
        .unwrap_or(fallback_start);
    if fallback_start > fallback_end {
        return false;
    }
    let j_start_i = j_start as i64;
    let j_end_i = j_end as i64;
    if j_start_i <= fallback_start && fallback_end <= j_end_i {
        return true;
    }
    source.run_clock.span.is_some()
        && (j_start_i..=j_end_i).contains(&fallback_start)
        && fallback_end <= j_end_i.saturating_add(RUN_RECORD_END_SLOP_MS as i64)
}

enum ContinuationWindowFit {
    /// Provably executed inside `[entry.started_at_ms, entry.ended_at_ms]`;
    /// carries the split boundary inside that interval.
    InWindow(u64),
    /// Provably started AFTER `entry.ended_at_ms` (independent late
    /// continuation that keeps its own native clock).
    AfterWindow,
    /// Ambiguous, clockless, root-clocked, inverted, started before
    /// `entry.started_at_ms`, or partially overlapped past the allowed window
    /// end. Aborts whole-round journal allocation so the full journal span is
    /// never awarded to a prefix while another in-window assistant retains its
    /// own duration.
    Conflict,
}

fn classify_continuation_against_journal(
    cont: &CursorTurnSource,
    entry: &crate::turn_timings::TurnTiming,
) -> ContinuationWindowFit {
    if cont.kind != CursorTurnKind::BackgroundCompletion
        || cont.root_clocked
        || cont.step_clock.has_inverted_step
    {
        return ContinuationWindowFit::Conflict;
    }
    let j_start = entry.started_at_ms;
    let j_end = entry.ended_at_ms;
    let arrival = cont.message_started_ms;
    let exec_start = cont.execution_start_ms();
    let native_end = cont.native_end_ms();

    if arrival.is_none() && exec_start.is_none() {
        return ContinuationWindowFit::Conflict;
    }

    // Execution start is authoritative over notification arrival: if execution
    // itself started after `j_end` (even if `f25` arrived just before `j_end`),
    // or if no execution start exists and `f25 > j_end`, this continuation ran
    // after the journaled request closed — unless a step on this same turn ran
    // at or before `j_end`, in which case it straddles the boundary.
    if exec_start.or(arrival).is_some_and(|start| start > j_end) {
        if cont.step_clock.start_ms().is_some_and(|s| s <= j_end) {
            return ContinuationWindowFit::Conflict;
        }
        return ContinuationWindowFit::AfterWindow;
    }

    if j_end <= j_start {
        return ContinuationWindowFit::Conflict;
    }
    if arrival.is_some_and(|a| !(j_start..=j_end).contains(&a)) {
        return ContinuationWindowFit::Conflict;
    }
    if exec_start.is_some_and(|es| !(j_start..=j_end).contains(&es)) {
        return ContinuationWindowFit::Conflict;
    }
    if cont
        .step_clock
        .start_ms()
        .is_some_and(|s| !(j_start..=j_end).contains(&s))
    {
        return ContinuationWindowFit::Conflict;
    }
    if cont
        .step_clock
        .latest_activity_ms()
        .is_some_and(|ms| !(j_start..=j_end).contains(&ms))
    {
        return ContinuationWindowFit::Conflict;
    }

    let max_end_allowed = if cont.run_clock.span.is_some() {
        j_end.saturating_add(RUN_RECORD_END_SLOP_MS)
    } else {
        j_end
    };
    if native_end.is_some_and(|end| end > max_end_allowed) {
        return ContinuationWindowFit::Conflict;
    }
    if exec_start
        .zip(native_end)
        .is_some_and(|(es, end)| end < es)
    {
        return ContinuationWindowFit::Conflict;
    }

    let split_ms = match (arrival, exec_start) {
        (Some(a), Some(e)) => a.min(e),
        (Some(a), None) => a,
        (None, Some(e)) => e,
        (None, None) => return ContinuationWindowFit::Conflict,
    };
    ContinuationWindowFit::InWindow(split_ms)
}

#[derive(Clone, Copy)]
struct JournalMember {
    src_idx: usize,
    assistant_idx: usize,
    split_ms: Option<u64>,
}

fn apply_turn_timing_journal(
    turns: &mut [MessageTurn],
    sources: &[CursorTurnSource],
    journal: &[crate::turn_timings::TurnTiming],
) {
    if journal.is_empty() {
        return;
    }
    // Contiguity anchor (Codex review R5/R6): trust only the journal's
    // trailing run of SAME-CONNECTION, strictly consecutive ordinals. An
    // ordinal step ≠ 1 walking backwards means a gap (dropped line, skipped
    // non-`end_turn` turn) — and ordinals are only comparable within one
    // connection, so a `conn` change ends trust too (numerically consecutive
    // ordinals across a resume boundary prove nothing: old conn's ord 1
    // followed by a new conn's ord 2 whose ord-1 turn was canceled). Either
    // way positions across the boundary can't anchor, and the reverse walk
    // could otherwise slide over the gap onto an older same-hash entry
    // (store [x, y, x, z] with journal [x, z] would hand the FIRST x's span
    // to the THIRD turn). Within the trusted run, adjacent entries are
    // adjacent turns by construction.
    let mut trusted_start = journal.len() - 1;
    while trusted_start > 0 {
        let prev = &journal[trusted_start - 1];
        let cur = &journal[trusted_start];
        if prev.ord + 1 != cur.ord || prev.conn != cur.conn {
            break;
        }
        trusted_start -= 1;
    }
    let journal = &journal[trusted_start..];

    // Pair only against non-simulated native turns that projected a real
    // `TurnRole::User` (background completions have `user_idx == None`, and
    // simulated IDE actions were never sent by codeg's ACP prompt loop).
    let user_sources: Vec<(usize, usize)> = sources
        .iter()
        .enumerate()
        .filter_map(|(src_idx, s)| {
            (!s.is_simulated)
                .then_some(s.user_idx)
                .flatten()
                .map(|u_idx| (src_idx, u_idx))
        })
        .collect();
    // Count guard (Codex review R4-2): the writer journals only cleanly
    // completed turns, which Cursor persists in all but the failure case
    // documented as the first `turn_timings` residual — so a legitimate
    // journal can have FEWER entries than the store has user turns
    // (pre-feature turns, dropped lines) but, that residual aside, never
    // MORE. More entries means phantom lines (turns the store never kept, a
    // foreign file), and a phantom at the tail would hash-pair with an older
    // same-text turn even across non-contiguous positions. Nothing is
    // salvageable then.
    if journal.len() > user_sources.len() {
        return;
    }
    let user_hash = |turns: &[MessageTurn], user_idx: usize| -> Vec<String> {
        let text: String = turns[user_idx]
            .blocks
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        user_prompt_hashes(&text)
    };
    let mut j = journal.len();
    for (pos, &(src_idx, user_idx)) in user_sources.iter().enumerate().rev() {
        if j == 0 {
            break;
        }
        let entry = &journal[j - 1];
        if !user_hash(turns, user_idx).contains(&entry.prompt_sha) {
            break;
        }
        // Same-hash-run equality guard (see the doc comment). Runs are counted
        // from this pairing backwards on both sides; inequality means the
        // journal recorded turns the store never kept (or vice versa) and the
        // 1:1 tail alignment inside the run is unprovable.
        let journal_run = journal[..j]
            .iter()
            .rev()
            .take_while(|e| e.prompt_sha == entry.prompt_sha)
            .count();
        let store_run = user_sources[..=pos]
            .iter()
            .rev()
            .take_while(|&&(_, u)| user_hash(turns, u).contains(&entry.prompt_sha))
            .count();
        if (journal_run > 1 || store_run > 1) && journal_run != store_run {
            break;
        }
        j -= 1;

        let primary = &sources[src_idx];
        if primary.root_clocked {
            continue; // store-native root timing present — journal only corroborates
        }

        // Stop at the next visible user turn of ANY kind (including a visible
        // simulated IDE turn), so continuation discovery never crosses a user
        // turn boundary.
        let round_end = sources[src_idx + 1..]
            .iter()
            .position(|s| s.user_idx.is_some())
            .map(|offset| src_idx + 1 + offset)
            .unwrap_or(sources.len());

        // Phase 1: classify EVERY continuation in this round BEFORE mutating
        // any turn. Independent post-window continuations keep their native
        // clocks; any conflict (out-of-order in-window continuation, partial
        // overlap past the window end, clockless continuation, or an in-window
        // turn appearing after a post-window turn) aborts journal allocation
        // for the entire round so we never double-count by handing the full
        // journal span to an incomplete prefix.
        let mut members: Vec<JournalMember> = Vec::new();
        if let Some(a0) = primary.assistant_idx {
            members.push(JournalMember {
                src_idx,
                assistant_idx: a0,
                split_ms: None,
            });
        }
        let mut prev_split: Option<u64> = None;
        let mut prev_exec_start: Option<u64> = primary
            .assistant_idx
            .and_then(|_| primary.latest_exec_start_ms());
        let mut saw_after_window = false;
        let mut round_conflict = false;
        for (offset, cont) in sources[src_idx + 1..round_end].iter().enumerate() {
            let c_src_idx = src_idx + 1 + offset;
            if cont.kind != CursorTurnKind::BackgroundCompletion {
                round_conflict = true;
                break;
            }
            let Some(ca) = cont.assistant_idx else {
                continue; // zero-step notification carries no assistant turn
            };
            match classify_continuation_against_journal(cont, entry) {
                ContinuationWindowFit::InWindow(split_ms) => {
                    if saw_after_window || prev_split.is_some_and(|prev| split_ms < prev) {
                        round_conflict = true;
                        break;
                    }
                    if cont
                        .earliest_exec_ms()
                        .is_some_and(|lo| prev_exec_start.is_some_and(|prev| lo < prev))
                    {
                        round_conflict = true;
                        break;
                    }
                    if let Some(hi) = cont.latest_exec_start_ms() {
                        prev_exec_start = Some(prev_exec_start.map_or(hi, |prev| prev.max(hi)));
                    }
                    prev_split = Some(split_ms);
                    members.push(JournalMember {
                        src_idx: c_src_idx,
                        assistant_idx: ca,
                        split_ms: Some(split_ms),
                    });
                }
                ContinuationWindowFit::AfterWindow => {
                    saw_after_window = true;
                }
                ContinuationWindowFit::Conflict => {
                    round_conflict = true;
                    break;
                }
            }
        }

        if round_conflict || members.is_empty() {
            continue;
        }

        // Phase 2: validate bracketing and write partitioned durations.
        let started = ms_to_utc(entry.started_at_ms);
        if members.len() == 1 {
            let member = members[0];
            if !journal_brackets_assistant(
                &sources[member.src_idx],
                &turns[member.assistant_idx],
                entry,
            ) {
                continue;
            }
            let journal_span_ms = (entry.ended_at_ms > entry.started_at_ms)
                .then(|| entry.ended_at_ms - entry.started_at_ms);
            turns[member.assistant_idx].completed_at = ms_to_utc(entry.ended_at_ms);
            turns[member.assistant_idx].duration_ms = journal_span_ms;
            if let Some(start) = started {
                turns[user_idx].timestamp = start;
                if member.src_idx == src_idx {
                    turns[member.assistant_idx].timestamp = start;
                }
            }
            continue;
        }

        // Multiple assistant turns ran inside one ACP `session/prompt` (e.g.
        // initial reply + in-request `backgroundTaskCompletionAction` follow-up).
        // Partition the journal span at each continuation's split boundary so
        // `sum(duration_ms) == entry.ended_at_ms - entry.started_at_ms` —
        // matching `compute_session_stats` and frontend
        // `mergeConsecutiveAssistantTurns` (`message-list-view.tsx`), which sum
        // consecutive assistant durations.
        if entry.ended_at_ms <= entry.started_at_ms {
            continue;
        }
        let first = members[0];
        if !journal_brackets_assistant(
            &sources[first.src_idx],
            &turns[first.assistant_idx],
            entry,
        ) {
            continue;
        }

        let mut bounds: Vec<u64> = Vec::with_capacity(members.len() + 1);
        let mut prev_bound = entry.started_at_ms;
        bounds.push(prev_bound);
        for member in &members[1..] {
            let split = member
                .split_ms
                .unwrap_or(prev_bound)
                .clamp(prev_bound, entry.ended_at_ms);
            bounds.push(split);
            prev_bound = split;
        }
        bounds.push(entry.ended_at_ms);

        // Reject the whole round if any member's actual execution timestamps
        // (earliest or latest start across run and step clocks) fall outside
        // its proposed partition segment.
        let segment_conflict = members.iter().enumerate().any(|(r, member)| {
            // Only the request's own start is a local stamp; the inner bounds
            // come from the same server clock as the members they separate.
            let seg_start = if member.src_idx == src_idx {
                bounds[r].saturating_sub(SERVER_CLOCK_SKEW_MS)
            } else {
                bounds[r]
            };
            let seg_end = bounds[r + 1];
            let src = &sources[member.src_idx];
            src.earliest_exec_ms()
                .is_some_and(|lo| !(seg_start..=seg_end).contains(&lo))
                || src
                    .latest_exec_start_ms()
                    .is_some_and(|hi| !(seg_start..=seg_end).contains(&hi))
        });
        if segment_conflict {
            continue;
        }

        if let Some(start) = started {
            turns[user_idx].timestamp = start;
        }
        for (r, member) in members.iter().enumerate() {
            let seg_start = bounds[r];
            let seg_end = bounds[r + 1];
            let turn_ts_ms = if r == 0 && member.src_idx != src_idx {
                member.split_ms.unwrap_or(seg_start)
            } else {
                seg_start
            };
            if let Some(ts) = ms_to_utc(turn_ts_ms) {
                turns[member.assistant_idx].timestamp = ts;
            }
            turns[member.assistant_idx].duration_ms =
                (seg_end > seg_start).then_some(seg_end - seg_start);
            turns[member.assistant_idx].completed_at = if r + 1 == members.len() {
                ms_to_utc(entry.ended_at_ms)
            } else {
                sources[member.src_idx]
                    .native_end_ms()
                    .filter(|&end| (turn_ts_ms..=seg_end).contains(&end))
                    .and_then(ms_to_utc)
            };
        }
    }
}

/// Fold one step's wall-clock stamps into `clock`:
/// - `AssistantMessage` (step field 1): `started_at_ms` (2) / `completed_at_ms` (3)
/// - `ToolCall` (step field 2): `started_at_ms` (59) / `ended_at_ms` (60)
/// - `ThinkingMessage` (step field 3): `started_at_ms` (3) / `completed_at_ms` (4)
fn fold_step_clock(step: &[u8], clock: &mut StepClock) {
    for (no, val) in wire::Fields::new(step) {
        let Some(body) = val.bytes() else { continue };
        let (start_field, end_field) = match no {
            1 => (2, 3),
            2 => (59, 60),
            3 => (3, 4),
            _ => continue,
        };
        let mut start_ms = None;
        let mut end_ms = None;
        for (fno, fval) in wire::Fields::new(body) {
            if fno == start_field {
                start_ms = fval.u64();
            } else if fno == end_field {
                end_ms = fval.u64();
            }
        }
        clock.note_step(start_ms, end_ms);
    }
}

/// Decode one `ConversationStep` into content blocks: the `step_idx`-th step
/// of the store's `native_turn_idx`-th turn.
fn decode_step(
    conn: &BlobStore,
    step: &[u8],
    state: &DecodedState,
    native_turn_idx: usize,
    step_idx: usize,
    blocks: &mut Vec<ContentBlock>,
) {
    for (no, val) in wire::Fields::new(step) {
        let Some(body) = val.bytes() else { continue };
        match no {
            // assistant_message { 1: text }
            1 => {
                if let Some(text) = wire::first_str(body, 1).filter(|t| !t.is_empty()) {
                    if let Some(ContentBlock::Text { text: last }) = blocks.last_mut() {
                        last.push_str(&text);
                    } else {
                        blocks.push(ContentBlock::Text { text });
                    }
                }
            }
            // tool_call { oneof … }
            2 => decode_tool_call(conn, body, state, native_turn_idx, step_idx, blocks),
            // thinking_message { 1: text }
            3 => {
                if let Some(text) = wire::first_str(body, 1).filter(|t| !t.is_empty()) {
                    if let Some(ContentBlock::Thinking { text: last }) = blocks.last_mut() {
                        last.push('\n');
                        last.push_str(&text);
                    } else {
                        blocks.push(ContentBlock::Thinking { text });
                    }
                }
            }
            _ => {}
        }
    }
}

/// `agent.v1.ToolCall` oneof field number → tool name, for every variant the
/// 2026.11.05-86047df CLI models (2026.11.11-b912975 through
/// 2026.12.14-b001b4d declare the same), plus the ones earlier builds stored and later ones
/// dropped (`update_pr_code_tour` = 50, which the 2026.07.16 CLI modeled, and
/// the `pi_*` tools 61–67, which 2026.10.22-27dcf5f removed), so older
/// transcripts keep their cards. Undecoded variants still render a named
/// card; a number missing here drops the call from the history altogether,
/// although the live session showed it. 86047df adds `manage_access` (95) and
/// `execute` (1000, a call that runs model-written `code`), and
/// 2026.12.15-99da7c2 adds `send_feedback` (1004), and 2026.12.23-045d656
/// `draft_external_message` (96), `propose_setting_change` (103) and
/// `get_settings` (104), and 2026.12.29-c9d2c23 `request_secret` (105).
fn tool_name_for_field(no: u32) -> Option<&'static str> {
    Some(match no {
        1 => "shell",
        3 => "delete",
        4 => "glob",
        5 => "grep",
        8 => "read",
        9 => "update_todos",
        10 => "read_todos",
        12 => "edit",
        13 => "ls",
        14 => "read_lints",
        15 => "mcp",
        16 => "sem_search",
        17 => "create_plan",
        18 => "web_search",
        19 => "task",
        20 => "list_mcp_resources",
        21 => "read_mcp_resource",
        22 => "apply_agent_diff",
        23 => "ask_question",
        24 => "fetch",
        25 => "switch_mode",
        28 => "generate_image",
        29 => "record_screen",
        30 => "computer_use",
        31 => "write_shell_stdin",
        32 => "reflect",
        33 => "setup_vm_environment",
        34 => "truncated_tool_call",
        35 => "start_grind_execution",
        36 => "start_grind_planning",
        37 => "web_fetch",
        38 => "report_bugfix_results",
        39 => "ai_attribution",
        40 => "pr_management",
        41 => "mcp_auth",
        42 => "await",
        43 => "blame_by_file_path",
        44 => "get_mcp_tools",
        45 => "report_bug",
        46 => "set_active_branch",
        48 => "communicate_update",
        49 => "send_final_summary",
        50 => "update_pr_code_tour",
        51 => "replace_env",
        52 => "edit_pr_labels",
        53 => "record_ci_investigation_findings",
        55 => "send_message",
        56 => "fetch_cloud_agent_data",
        58 => "send_to_user",
        61 => "pi_read",
        62 => "pi_bash",
        63 => "pi_edit",
        64 => "pi_write",
        65 => "pi_grep",
        66 => "pi_find",
        67 => "pi_ls",
        68 => "connect_scm",
        69 => "search_conversations",
        70 => "create_goal",
        71 => "update_goal",
        73 => "get_agent_status",
        74 => "send_to_agent",
        75 => "read_agent_transcript",
        76 => "create_agent",
        77 => "stop_agent",
        79 => "write_canvas",
        80 => "read_canvas",
        81 => "generate_video",
        82 => "x_search",
        83 => "get_origin_pr_code_tour",
        84 => "update_origin_pr_code_tour",
        85 => "list_tracked_tasks",
        86 => "create_tracked_tasks",
        87 => "update_tracked_tasks",
        88 => "delete_tracked_tasks",
        89 => "update_tracked_task_statuses",
        90 => "create_project",
        91 => "update_tracked_task_tags",
        93 => "stop_project_updates",
        94 => "start_project_updates",
        95 => "manage_access",
        96 => "draft_external_message",
        103 => "propose_setting_change",
        104 => "get_settings",
        105 => "request_secret",
        1000 => "execute",
        1004 => "send_feedback",
        _ => return None,
    })
}

struct DecodedTool {
    name: String,
    input: Option<Value>,
    output: Option<String>,
    is_error: bool,
    /// A shell call's exit code, when its result carried one.
    exit_code: Option<i64>,
}

/// Decode one `agent.v1.ToolCall` into a ToolUse + ToolResult block pair.
fn decode_tool_call(
    conn: &BlobStore,
    body: &[u8],
    state: &DecodedState,
    native_turn_idx: usize,
    step_idx: usize,
    blocks: &mut Vec<ContentBlock>,
) {
    let mut tool: Option<DecodedTool> = None;
    let mut tool_call_id: Option<String> = None;

    for (no, val) in wire::Fields::new(body) {
        match no {
            57 => tool_call_id = val.str().map(str::to_string),
            _ => {
                if tool.is_none() {
                    if let (Some(name), Some(payload)) = (tool_name_for_field(no), val.bytes()) {
                        tool = Some(decode_tool_variant(conn, no, name, payload, state));
                    }
                }
            }
        }
    }

    let Some(tool) = tool else { return };
    let id = tool_call_id
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            format!(
                "{CURSOR_SYNTHETIC_TOOL_ID_PREFIX}{native_turn_idx}-{step_idx}-{}",
                blocks.len()
            )
        });
    blocks.push(ContentBlock::ToolUse {
        tool_use_id: Some(id.clone()),
        tool_name: tool.name,
        input_preview: tool.input.as_ref().and_then(bounded_json_preview_ref),
        status: None,
        meta: None,
    });
    blocks.push(ContentBlock::ToolResult {
        tool_use_id: Some(id),
        output_preview: tool
            .output
            .map(|o| truncate_str(&o, CURSOR_TOOL_OUTPUT_CAP)),
        is_error: tool.is_error,
        agent_stats: None,
        images: Vec::new(),
        exit_code: tool.exit_code,
    });
}

/// Per-variant decode. `args` is field 1, `result` field 2 on every
/// `agent.v1.<X>ToolCall` message.
fn decode_tool_variant(
    conn: &BlobStore,
    field_no: u32,
    name: &str,
    payload: &[u8],
    state: &DecodedState,
) -> DecodedTool {
    let args = wire::first_message(payload, 1);
    let result = wire::first_message(payload, 2);
    let mut tool = DecodedTool {
        name: name.to_string(),
        input: None,
        output: None,
        is_error: false,
        exit_code: None,
    };

    match field_no {
        // shell
        1 => {
            if let Some(a) = &args {
                let command = wire::first_str(a, 1);
                if let Some(cwd) = wire::first_str(a, 2).filter(|s| !s.trim().is_empty()) {
                    state.shell_cwd.borrow_mut().get_or_insert(cwd);
                }
                let description = wire::first_str(a, 15);
                tool.input = Some(json_obj(&[
                    ("command", command),
                    ("description", description),
                ]));
            }
            if let Some(r) = &result {
                // oneof: 1 success / 2 failure / 3 timeout / 4 rejected /
                //        5 spawn_error / 7 permission_denied
                for (no, val) in wire::Fields::new(r) {
                    let Some(b) = val.bytes() else { continue };
                    match no {
                        1 | 2 => {
                            let interleaved_field = if no == 1 { 10 } else { 9 };
                            let out = wire::first_str(b, interleaved_field)
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    let stdout = wire::first_str(b, 5).unwrap_or_default();
                                    let stderr = wire::first_str(b, 6).unwrap_or_default();
                                    join_streams(&stdout, &stderr)
                                });
                            let exit_code = wire::Fields::new(b)
                                .find(|(fno, _)| *fno == 3)
                                .and_then(|(_, v)| v.i32())
                                .unwrap_or(0);
                            tool.output = out;
                            tool.is_error = no == 2 || exit_code != 0;
                            tool.exit_code = Some(i64::from(exit_code));
                            break;
                        }
                        3 => {
                            tool.output = Some("Command timed out".to_string());
                            tool.is_error = true;
                            break;
                        }
                        4 => {
                            tool.output = Some("Command rejected".to_string());
                            tool.is_error = true;
                            break;
                        }
                        5 | 7 => {
                            tool.output = wire::first_str(b, 1);
                            tool.is_error = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        // delete
        3 => {
            tool.input = args
                .as_deref()
                .map(|a| json_obj(&[("file_path", wire::first_str(a, 1))]));
        }
        // glob
        4 => {
            if let Some(a) = &args {
                tool.input = Some(json_obj(&[
                    ("pattern", wire::first_str(a, 2)),
                    ("path", wire::first_str(a, 1)),
                ]));
            }
            if let Some(success) = result.as_deref().and_then(|r| wire::first_message(r, 1)) {
                let files: Vec<String> = wire::Fields::new(&success)
                    .filter(|(no, _)| *no == 3)
                    .filter_map(|(_, v)| v.str().map(str::to_string))
                    .collect();
                if !files.is_empty() {
                    tool.output = Some(files.join("\n"));
                }
            }
        }
        // grep
        5 => {
            if let Some(a) = &args {
                tool.input = Some(json_obj(&[
                    ("pattern", wire::first_str(a, 1)),
                    ("path", wire::first_str(a, 2)),
                    ("glob", wire::first_str(a, 3)),
                ]));
            }
        }
        // read
        8 => {
            if let Some(a) = &args {
                let mut obj = serde_json::Map::new();
                if let Some(path) = wire::first_str(a, 1) {
                    obj.insert("file_path".into(), Value::String(path));
                }
                for (key, field) in [("offset", 2), ("limit", 3)] {
                    if let Some(n) = wire::Fields::new(a)
                        .find(|(no, _)| *no == field)
                        .and_then(|(_, v)| v.i32())
                    {
                        obj.insert(key.into(), Value::Number(n.into()));
                    }
                }
                tool.input = Some(Value::Object(obj));
            }
            if let Some(r) = &result {
                if let Some(success) = wire::first_message(r, 1) {
                    // content oneof: 1 inline string / 10 content blob /
                    //                6 binary data / 9 binary blob id
                    tool.output = wire::first_str(&success, 1)
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            wire::first_bytes(&success, 10)
                                .and_then(|id| read_blob(conn, &id))
                                .and_then(|b| String::from_utf8(b).ok())
                        })
                        .or_else(|| {
                            let has_binary = wire::first_bytes(&success, 6).is_some()
                                || wire::first_bytes(&success, 9).is_some();
                            has_binary.then(|| "<binary file content>".to_string())
                        });
                } else if let Some(err) = wire::first_message(r, 2) {
                    tool.output = wire::first_str(&err, 1);
                    tool.is_error = true;
                }
            }
        }
        // update_todos
        9 => {
            if let Some(a) = &args {
                let todos: Vec<Value> = wire::Fields::new(a)
                    .filter(|(no, _)| *no == 1)
                    .filter_map(|(_, v)| v.bytes().map(<[u8]>::to_vec))
                    .filter_map(|item| {
                        wire::first_str(&item, 2).map(|content| {
                            serde_json::json!({ "content": content })
                        })
                    })
                    .collect();
                tool.input = Some(serde_json::json!({ "todos": todos }));
            }
        }
        // edit
        12 => {
            tool.input = args
                .as_deref()
                .map(|a| json_obj(&[("file_path", wire::first_str(a, 1))]));
            if let Some(r) = &result {
                for (no, val) in wire::Fields::new(r) {
                    let Some(b) = val.bytes() else { continue };
                    match no {
                        // success: prefer the ready-made diff, else message
                        1 => {
                            tool.output = wire::first_str(b, 5)
                                .filter(|s| !s.is_empty())
                                .or_else(|| wire::first_str(b, 8));
                            break;
                        }
                        // 2 file_not_found / 3+4 permission / 6 rejected / 7 error
                        2..=7 => {
                            tool.output = wire::first_str(b, 2).or_else(|| wire::first_str(b, 1));
                            tool.is_error = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        }
        // ls
        13 => {
            tool.input = args
                .as_deref()
                .map(|a| json_obj(&[("path", wire::first_str(a, 1))]));
        }
        // mcp
        15 => {
            if let Some(a) = &args {
                let server = wire::first_str(a, 9)
                    .or_else(|| wire::first_str(a, 4))
                    .filter(|s| !s.is_empty());
                let tool_name = wire::first_str(a, 5)
                    .filter(|s| !s.is_empty())
                    .or_else(|| wire::first_str(a, 1));
                tool.name = match (server, tool_name) {
                    (Some(server), Some(t)) => format!("{server}__{t}"),
                    (None, Some(t)) => t,
                    _ => "mcp".to_string(),
                };
                // `McpArgs.args` is map<string, google.protobuf.Value>: the
                // map entries are the repeated field-2 occurrences on McpArgs
                // itself (there is no wrapping Struct message).
                let decoded = decode_value_map(a, 2);
                if decoded.as_object().is_some_and(|m| !m.is_empty()) {
                    tool.input = Some(decoded);
                }
            }
            if let Some(r) = &result {
                if let Some(success) = wire::first_message(r, 1) {
                    let mut texts: Vec<String> = Vec::new();
                    for (no, val) in wire::Fields::new(&success) {
                        if no == 1 {
                            if let Some(item) = val.bytes() {
                                if let Some(text_msg) = wire::first_message(item, 1) {
                                    if let Some(t) = wire::first_str(&text_msg, 1) {
                                        texts.push(t);
                                    }
                                }
                            }
                        } else if no == 2 {
                            tool.is_error = val.u64() == Some(1);
                        }
                    }
                    if !texts.is_empty() {
                        tool.output = Some(texts.join("\n"));
                    }
                } else if let Some(err) = wire::first_message(r, 2) {
                    tool.output = wire::first_str(&err, 1);
                    tool.is_error = true;
                }
            }
        }
        // sem_search
        16 => {
            if let Some(success) = result.as_deref().and_then(|r| wire::first_message(r, 1)) {
                tool.output = wire::first_str(&success, 1).filter(|s| !s.is_empty());
            }
        }
        // create_plan
        17 => {
            if let Some(a) = &args {
                tool.input = Some(json_obj(&[("name", wire::first_str(a, 4))]));
                tool.output = wire::first_str(a, 1).filter(|s| !s.is_empty());
            }
        }
        // web_search
        18 => {
            tool.input = args
                .as_deref()
                .map(|a| json_obj(&[("query", wire::first_str(a, 1))]));
        }
        // task (sub-agent)
        19 => {
            if let Some(a) = &args {
                // `subagent_type` is a oneof of empty marker messages; the
                // variant order matches the CLI's own enum error text
                // ("generalPurpose | cursor-guide | best-of-n-runner").
                let subagent_type = wire::first_message(a, 3).and_then(|m| {
                    wire::Fields::new(&m).next().map(|(no, _)| {
                        match no {
                            1 => "generalPurpose",
                            2 => "cursor-guide",
                            3 => "best-of-n-runner",
                            _ => "subagent",
                        }
                        .to_string()
                    })
                });
                tool.input = Some(json_obj(&[
                    ("description", wire::first_str(a, 1)),
                    ("prompt", wire::first_str(a, 2)),
                    ("subagent_type", subagent_type),
                    ("model", wire::first_str(a, 4)),
                ]));
            }
            if let Some(r) = &result {
                // oneof: 1 success {1 report (two rich-text wrapper layers),
                //                   2 sub-chat id, 4 duration_ms}
                //        2 error {1 message}
                if let Some(success) = wire::first_message(r, 1) {
                    tool.output = task_report_text(&success);
                } else if let Some(err) = wire::first_message(r, 2) {
                    tool.output = wire::first_str(&err, 1);
                    tool.is_error = true;
                }
            }
        }
        // ask_question
        23 => {
            if let Some(a) = &args {
                let questions: Vec<Value> = wire::Fields::new(a)
                    .filter(|(no, _)| *no == 2)
                    .filter_map(|(_, v)| v.bytes().map(<[u8]>::to_vec))
                    .filter_map(|q| wire::first_str(&q, 2).map(Value::String))
                    .collect();
                tool.input = Some(serde_json::json!({
                    "title": wire::first_str(a, 1),
                    "questions": questions,
                }));
            }
        }
        // fetch / web_fetch
        24 | 37 => {
            tool.input = args
                .as_deref()
                .map(|a| json_obj(&[("url", wire::first_str(a, 1))]));
        }
        _ => {}
    }

    tool
}

/// A task success's report text sits at a fixed depth:
/// `success.f1 (rich-text container) → .f1 (paragraph wrapper) → .f1 (text)`.
///
/// On the wire, `bytes` and an embedded message are the same type — a text
/// payload can be indistinguishable from a wrapper (e.g. `"\n#"` + exactly 35
/// bytes IS a complete field-1 frame), so no decoder can pick the layer count
/// from bytes alone. This walk fails toward the SAFE side: descending one
/// level only when the current field-1 payload cannot be the text itself
/// (not valid printable UTF-8) and decodes end-to-end as a message. A
/// layer-count drift then returns the full text or nothing — never a
/// truncated substring. Residual trade-off: a report short enough (< 128
/// bytes) for its wrapper frame to read as printable ASCII surfaces with a
/// two-byte prefix instead of descending — mangled-prefix beats truncation.
fn task_report_text(success: &[u8]) -> Option<String> {
    let mut layer: Vec<u8> = wire::first_message(success, 1)?;
    // Real schema is two wrapper hops; bound the walk defensively.
    for _ in 0..3 {
        let payload = wire::first_bytes(&layer, 1)?;
        if let Ok(text) = std::str::from_utf8(&payload) {
            if is_report_text(text) {
                return Some(text.to_string());
            }
        }
        if !wire::is_complete_message(&payload) {
            return None;
        }
        layer = payload;
    }
    None
}

/// Printable text (common whitespace allowed) with non-whitespace content —
/// the shape of a real report body, as opposed to a wrapper frame whose
/// length prefix usually injects control/invalid bytes.
fn is_report_text(s: &str) -> bool {
    !s.trim().is_empty()
        && s.chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
}

fn json_obj(entries: &[(&str, Option<String>)]) -> Value {
    let mut map = serde_json::Map::new();
    for (key, value) in entries {
        if let Some(v) = value {
            if !v.is_empty() {
                map.insert((*key).to_string(), Value::String(v.clone()));
            }
        }
    }
    Value::Object(map)
}

fn join_streams(stdout: &str, stderr: &str) -> Option<String> {
    match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => None,
        (false, true) => Some(stdout.to_string()),
        (true, false) => Some(stderr.to_string()),
        (false, false) => Some(format!("{stdout}\n{stderr}")),
    }
}

fn bounded_json_preview_ref(value: &Value) -> Option<String> {
    bounded_json_preview(value)
}

/// Serialize a tool input as VALID JSON bounded by `CURSOR_TOOL_INPUT_CAP`:
/// string values are truncated (structure preserved) and the per-string cap
/// halves until the whole serialized preview fits, so downstream `JSON.parse`
/// (e.g. the delegation card) always succeeds. Mirrors the Grok parser.
pub(super) fn bounded_json_preview(value: &Value) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let mut per_string = CURSOR_TOOL_INPUT_CAP;
    loop {
        let serialized = serde_json::to_string(&cap_json_string_values(value, per_string)).ok()?;
        if serialized.len() <= CURSOR_TOOL_INPUT_CAP || per_string == 0 {
            return Some(serialized);
        }
        per_string /= 2;
    }
}

fn cap_json_string_values(value: &Value, cap: usize) -> Value {
    match value {
        Value::String(s) => Value::String(truncate_str(s, cap)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| cap_json_string_values(v, cap))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), cap_json_string_values(v, cap)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Immediate subdirectories of `dir` (non-recursive). Missing dir → empty.
fn read_subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- protobuf test encoder (writer mirror of the wire reader) -----------

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                break;
            }
            out.push(b | 0x80);
        }
    }

    fn field_varint(no: u32, v: u64, out: &mut Vec<u8>) {
        varint(u64::from(no) << 3, out);
        varint(v, out);
    }

    fn field_bytes(no: u32, data: &[u8], out: &mut Vec<u8>) {
        varint((u64::from(no) << 3) | 2, out);
        varint(data.len() as u64, out);
        out.extend_from_slice(data);
    }

    fn field_str(no: u32, s: &str, out: &mut Vec<u8>) {
        field_bytes(no, s.as_bytes(), out);
    }

    // -- fixture store builder ----------------------------------------------

    struct StoreBuilder {
        conn: Connection,
        next_id: u8,
    }

    impl StoreBuilder {
        fn create(path: &Path) -> Self {
            let conn = Connection::open(path).unwrap();
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS blobs (id TEXT PRIMARY KEY, data BLOB);
                 CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )
            .unwrap();
            Self { conn, next_id: 1 }
        }

        fn put_blob(&mut self, data: &[u8]) -> Vec<u8> {
            let id = vec![0xab, 0xcd, self.next_id];
            self.next_id += 1;
            self.conn
                .execute(
                    "INSERT OR REPLACE INTO blobs (id, data) VALUES (?1, ?2)",
                    rusqlite::params![hex_encode(&id), data],
                )
                .unwrap();
            id
        }

        fn put_meta(&self, json: &Value) {
            let text = serde_json::to_string(json).unwrap();
            let hex = hex_encode(text.as_bytes());
            self.conn
                .execute(
                    "INSERT OR REPLACE INTO meta (key, value) VALUES ('0', ?1)",
                    [hex],
                )
                .unwrap();
        }
    }

    /// Build a chats/<md5>/<uuid>/store.db fixture with one agent turn
    /// (user prompt + thinking + text + shell tool + edit tool + mcp tool).
    fn build_fixture(root: &Path) -> (PathBuf, String) {
        let chat_id = "0198c9aa-1111-2222-3333-444455556666";
        let chat_dir = root
            .join("chats")
            .join("d41d8cd98f00b204e9800998ecf8427e")
            .join(chat_id);
        std::fs::create_dir_all(&chat_dir).unwrap();
        let mut store = StoreBuilder::create(&chat_dir.join("store.db"));

        // UserMessage { 1: text }
        let mut user_msg = Vec::new();
        field_str(1, "帮我构建项目", &mut user_msg);
        let user_id = store.put_blob(&user_msg);

        // Step: thinking
        let mut thinking = Vec::new();
        field_str(1, "Let me think", &mut thinking);
        let mut step_thinking = Vec::new();
        field_bytes(3, &thinking, &mut step_thinking);
        let step_thinking_id = store.put_blob(&step_thinking);

        // Step: assistant text
        let mut assistant = Vec::new();
        field_str(1, "好的，我来构建。", &mut assistant);
        let mut step_text = Vec::new();
        field_bytes(1, &assistant, &mut step_text);
        let step_text_id = store.put_blob(&step_text);

        // Step: shell tool call (success)
        let mut shell_args = Vec::new();
        field_str(1, "pnpm build", &mut shell_args);
        field_str(2, "/Users/me/proj", &mut shell_args);
        let mut shell_success = Vec::new();
        field_str(1, "pnpm build", &mut shell_success);
        field_varint(3, 0, &mut shell_success);
        field_str(5, "build ok", &mut shell_success);
        let mut shell_result = Vec::new();
        field_bytes(1, &shell_success, &mut shell_result);
        let mut shell_call = Vec::new();
        field_bytes(1, &shell_args, &mut shell_call);
        field_bytes(2, &shell_result, &mut shell_call);
        let mut tool_shell = Vec::new();
        field_bytes(1, &shell_call, &mut tool_shell);
        field_str(57, "tc-shell-1", &mut tool_shell);
        let mut step_shell = Vec::new();
        field_bytes(2, &tool_shell, &mut step_shell);
        let step_shell_id = store.put_blob(&step_shell);

        // Step: edit tool call (success with diff)
        let mut edit_args = Vec::new();
        field_str(1, "/Users/me/proj/src/app.ts", &mut edit_args);
        let mut edit_success = Vec::new();
        field_str(1, "/Users/me/proj/src/app.ts", &mut edit_success);
        field_str(5, "@@ -1 +1 @@\n-a\n+b", &mut edit_success);
        let mut edit_result = Vec::new();
        field_bytes(1, &edit_success, &mut edit_result);
        let mut edit_call = Vec::new();
        field_bytes(1, &edit_args, &mut edit_call);
        field_bytes(2, &edit_result, &mut edit_call);
        let mut tool_edit = Vec::new();
        field_bytes(12, &edit_call, &mut tool_edit);
        field_str(57, "tc-edit-1", &mut tool_edit);
        let mut step_edit = Vec::new();
        field_bytes(2, &tool_edit, &mut step_edit);
        let step_edit_id = store.put_blob(&step_edit);

        // Step: MCP tool call. `McpArgs.args` is map<string, Value>, so each
        // entry is one field-2 occurrence on McpArgs: {1: key, 2: Value}.
        let mut mcp_args = Vec::new();
        field_str(1, "delegate_to_agent", &mut mcp_args);
        for (key, text) in [("task", "run build"), ("agent_type", "codex")] {
            let mut value = Vec::new();
            field_str(3, text, &mut value);
            let mut entry = Vec::new();
            field_str(1, key, &mut entry);
            field_bytes(2, &value, &mut entry);
            field_bytes(2, &entry, &mut mcp_args);
        }
        field_str(5, "delegate_to_agent", &mut mcp_args);
        field_str(9, "codeg-mcp", &mut mcp_args);
        let mut mcp_text = Vec::new();
        field_str(1, "Delegation successful. task_id=42.", &mut mcp_text);
        let mut mcp_item = Vec::new();
        field_bytes(1, &mcp_text, &mut mcp_item);
        let mut mcp_success = Vec::new();
        field_bytes(1, &mcp_item, &mut mcp_success);
        let mut mcp_result = Vec::new();
        field_bytes(1, &mcp_success, &mut mcp_result);
        let mut mcp_call = Vec::new();
        field_bytes(1, &mcp_args, &mut mcp_call);
        field_bytes(2, &mcp_result, &mut mcp_call);
        let mut tool_mcp = Vec::new();
        field_bytes(15, &mcp_call, &mut tool_mcp);
        field_str(57, "tc-mcp-1", &mut tool_mcp);
        let mut step_mcp = Vec::new();
        field_bytes(2, &tool_mcp, &mut step_mcp);
        let step_mcp_id = store.put_blob(&step_mcp);

        // AgentConversationTurnStructure
        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        for id in [&step_thinking_id, &step_text_id, &step_shell_id, &step_edit_id, &step_mcp_id] {
            field_bytes(2, id, &mut agent_turn);
        }
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        let turn_id = store.put_blob(&turn);

        // ConversationStateStructure
        let mut token_details = Vec::new();
        field_varint(1, 12_000, &mut token_details);
        field_varint(2, 200_000, &mut token_details);
        let mut timing = Vec::new();
        field_varint(1, 5_000, &mut timing);
        field_varint(2, 1_783_584_000_000, &mut timing);
        let mut repo = Vec::new();
        field_str(1, "/Users/me/proj", &mut repo);
        field_str(2, "main", &mut repo);
        let mut state = Vec::new();
        field_bytes(8, &turn_id, &mut state);
        field_bytes(5, &token_details, &mut state);
        field_bytes(14, &timing, &mut state);
        field_bytes(21, &repo, &mut state);
        field_varint(26, 1_783_583_999_000, &mut state);
        let root_id = store.put_blob(&state);

        store.put_meta(&serde_json::json!({
            "agentId": chat_id,
            "latestRootBlobId": hex_encode(&root_id),
            "name": "Build the project",
            "createdAt": 1_783_583_999_000_u64,
            "mode": "default",
            "lastUsedModel": "claude-opus-4.8",
        }));

        (root.join("chats"), chat_id.to_string())
    }

    #[test]
    fn lists_chat_with_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, chat_id) = build_fixture(tmp.path());
        let parser = CursorParser::with_base_dir(chats);
        let list = parser.list_conversations().unwrap();
        assert_eq!(list.len(), 1);
        let s = &list[0];
        assert_eq!(s.id, chat_id);
        assert_eq!(s.agent_type, AgentType::Cursor);
        assert_eq!(s.title.as_deref(), Some("Build the project"));
        assert_eq!(s.model.as_deref(), Some("claude-opus-4.8"));
        assert_eq!(s.folder_path.as_deref(), Some("/Users/me/proj"));
        assert_eq!(s.git_branch.as_deref(), Some("main"));
        assert!(s.ended_at.is_some());
    }

    /// The CLI holds the store for a moment: its blobs are there still.
    #[test]
    fn a_blob_behind_a_lock_is_not_a_missing_one() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("store.db");
        let mut store = StoreBuilder::create(&path);
        let id = store.put_blob(b"said");
        let conn = BlobStore::open(&path, &CURSOR_LAYOUT).unwrap();

        store.conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert_eq!(read_blob(&conn, &id), None);
        assert!(matches!(conn.all_read(), Err(ParseError::Db(_))));

        store.conn.execute_batch("ROLLBACK").unwrap();
        assert_eq!(read_blob(&conn, &id).as_deref(), Some(&b"said"[..]));
        assert_eq!(read_blob(&conn, b"no such id"), None);
        assert!(conn.all_read().is_ok());
    }

    #[test]
    fn a_conversation_is_not_read_without_a_blob_it_has() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, chat_id) = build_fixture(tmp.path());
        let store = chats
            .join("d41d8cd98f00b204e9800998ecf8427e")
            .join(&chat_id)
            .join("store.db");
        let parser = CursorParser::with_base_dir(chats);
        let whole = parser.read_events(&chat_id, "s0").unwrap();

        // The third blob, the step with the reply's text, fails to read
        // (`abs` of the smallest integer overflows).
        Connection::open(&store)
            .unwrap()
            .execute_batch(
                "ALTER TABLE blobs RENAME TO kept;
                 CREATE VIEW blobs AS SELECT id, CASE WHEN id = 'abcd03'
                     THEN abs(-9223372036854775807 - length(id) / length(id))
                     ELSE data END AS data FROM kept;",
            )
            .unwrap();
        for read in [
            parser.read_events(&chat_id, "s0").map(|_| ()),
            parser.get_conversation(&chat_id).map(|_| ()),
        ] {
            assert!(matches!(read, Err(ParseError::Db(_))), "{read:?}");
        }

        // Gone from the store, it is nothing to wait for.
        Connection::open(&store)
            .unwrap()
            .execute_batch("DELETE FROM kept WHERE id = 'abcd03';")
            .unwrap();
        let without = parser.read_events(&chat_id, "s0").unwrap();
        assert_eq!(without.len(), whole.len() - 1);
    }

    #[test]
    fn decodes_turns_blocks_and_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, chat_id) = build_fixture(tmp.path());
        let parser = CursorParser::with_base_dir(chats);
        let detail = parser.get_conversation(&chat_id).unwrap();
        assert_eq!(detail.turns.len(), 2);

        let user = &detail.turns[0];
        assert!(matches!(user.role, TurnRole::User));
        assert!(
            matches!(&user.blocks[0], ContentBlock::Text { text } if text == "帮我构建项目")
        );

        let assistant = &detail.turns[1];
        assert!(matches!(assistant.role, TurnRole::Assistant));
        assert_eq!(assistant.model.as_deref(), Some("claude-opus-4.8"));
        assert_eq!(assistant.duration_ms, Some(5_000));
        assert!(
            matches!(&assistant.blocks[0], ContentBlock::Thinking { text } if text == "Let me think")
        );
        assert!(
            matches!(&assistant.blocks[1], ContentBlock::Text { text } if text == "好的，我来构建。")
        );

        // shell tool: name/input/output/error state
        let shell_use = assistant
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolUse {
                    tool_name,
                    input_preview,
                    ..
                } if tool_name == "shell" => Some(input_preview.clone()),
                _ => None,
            })
            .expect("shell tool present");
        let input: Value = serde_json::from_str(&shell_use.unwrap()).unwrap();
        assert_eq!(
            input.get("command").and_then(Value::as_str),
            Some("pnpm build")
        );
        let shell_result = assistant
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    is_error,
                    exit_code,
                    ..
                } if id == "tc-shell-1" => Some((output_preview.clone(), *is_error, *exit_code)),
                _ => None,
            })
            .expect("shell result present");
        assert_eq!(shell_result.0.as_deref(), Some("build ok"));
        assert!(!shell_result.1);
        assert_eq!(
            shell_result.2,
            Some(0),
            "a shell result carries its exit code"
        );

        // edit tool: diff is surfaced
        let edit_result = assistant
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    ..
                } if id == "tc-edit-1" => Some(output_preview.clone()),
                _ => None,
            })
            .expect("edit result present");
        assert!(edit_result.unwrap().contains("@@ -1 +1 @@"));

        // MCP tool: server__tool name + struct args decoded to JSON
        let (mcp_name, mcp_input) = assistant
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolUse {
                    tool_use_id: Some(id),
                    tool_name,
                    input_preview,
                    ..
                } if id == "tc-mcp-1" => Some((tool_name.clone(), input_preview.clone())),
                _ => None,
            })
            .expect("mcp tool present");
        assert_eq!(mcp_name, "codeg-mcp__delegate_to_agent");
        let mcp_json: Value = serde_json::from_str(&mcp_input.unwrap()).unwrap();
        assert_eq!(mcp_json.get("task").and_then(Value::as_str), Some("run build"));
        assert_eq!(
            mcp_json.get("agent_type").and_then(Value::as_str),
            Some("codex")
        );
        let mcp_result = assistant
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    ..
                } if id == "tc-mcp-1" => Some(output_preview.clone()),
                _ => None,
            })
            .expect("mcp result present");
        assert!(mcp_result.unwrap().contains("task_id=42"));

        // session stats: context ring from token_details
        let stats = detail.session_stats.expect("session stats");
        assert_eq!(stats.context_window_used_tokens, Some(12_000));
        assert_eq!(stats.context_window_max_tokens, Some(200_000));
    }

    #[test]
    fn skips_metadata_only_and_subagent_chats() {
        let tmp = tempfile::tempdir().unwrap();
        let chats = tmp.path().join("chats");

        // Metadata-only chat (no turns).
        let empty_dir = chats.join("aa").join("chat-empty");
        std::fs::create_dir_all(&empty_dir).unwrap();
        let mut store = StoreBuilder::create(&empty_dir.join("store.db"));
        let mut state = Vec::new();
        field_varint(26, 1_783_583_999_000, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "chat-empty",
            "latestRootBlobId": hex_encode(&root_id),
            "name": "Empty",
        }));

        // Sub-agent chat.
        let sub_dir = chats.join("aa").join("chat-sub");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let mut sub_store = StoreBuilder::create(&sub_dir.join("store.db"));
        let mut sub_state = Vec::new();
        let mut turn = Vec::new();
        field_bytes(1, &[0x01], &mut turn);
        let turn_id = sub_store.put_blob(&turn);
        field_bytes(8, &turn_id, &mut sub_state);
        let sub_root = sub_store.put_blob(&sub_state);
        sub_store.put_meta(&serde_json::json!({
            "agentId": "chat-sub",
            "latestRootBlobId": hex_encode(&sub_root),
            "name": "Sub agent",
            "subagentInfo": {"parent": "chat-x"},
        }));

        let parser = CursorParser::with_base_dir(chats);
        assert!(parser.list_conversations().unwrap().is_empty());
    }

    /// Build an `acp-sessions/<uuid>/{store.db, meta.json}` fixture with one
    /// agent turn. `store_name` controls whether the store meta carries a
    /// `name` (the sidecar `title` is the fallback).
    fn build_acp_fixture(root: &Path, session_id: &str, store_name: Option<&str>) {
        let session_dir = root.join("acp-sessions").join(session_id);
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let mut user_msg = Vec::new();
        field_str(1, "跑一下构建", &mut user_msg);
        let user_id = store.put_blob(&user_msg);
        let mut assistant = Vec::new();
        field_str(1, "好的。", &mut assistant);
        let mut step_text = Vec::new();
        field_bytes(1, &assistant, &mut step_text);
        let step_id = store.put_blob(&step_text);

        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        field_bytes(2, &step_id, &mut agent_turn);
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        let turn_id = store.put_blob(&turn);

        let mut state = Vec::new();
        field_bytes(8, &turn_id, &mut state);
        field_varint(26, 1_784_000_000_000, &mut state);
        let root_id = store.put_blob(&state);

        let mut meta = serde_json::json!({
            "agentId": session_id,
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        });
        if let Some(name) = store_name {
            meta["name"] = Value::String(name.to_string());
        }
        store.put_meta(&meta);

        std::fs::write(
            session_dir.join("meta.json"),
            r#"{"schemaVersion":1,"cwd":"/Users/me/acp-proj","title":"Sidecar Title"}"#,
        )
        .unwrap();
    }

    #[test]
    fn lists_and_gets_acp_sessions_with_sidecar_meta() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, chat_id) = build_fixture(tmp.path());
        build_acp_fixture(tmp.path(), "acp-1111-2222", Some("Store Name"));
        build_acp_fixture(tmp.path(), "acp-3333-4444", None);

        let parser = CursorParser::with_base_dir(chats);
        let list = parser.list_conversations().unwrap();
        assert_eq!(list.len(), 3);

        let named = list.iter().find(|s| s.id == "acp-1111-2222").unwrap();
        // Sidecar cwd is authoritative for folder attribution (the DAG has no
        // git repo / workspace refs in this store)…
        assert_eq!(named.folder_path.as_deref(), Some("/Users/me/acp-proj"));
        // …while the store's own name wins over the sidecar title.
        assert_eq!(named.title.as_deref(), Some("Store Name"));

        let unnamed = list.iter().find(|s| s.id == "acp-3333-4444").unwrap();
        assert_eq!(unnamed.title.as_deref(), Some("Sidecar Title"));

        // The chats bucket is still scanned alongside the flat root.
        assert!(list.iter().any(|s| s.id == chat_id));

        // `get` resolves the flat `acp-sessions/<uuid>` layout directly.
        let detail = parser.get_conversation("acp-1111-2222").unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert_eq!(
            detail.summary.folder_path.as_deref(),
            Some("/Users/me/acp-proj")
        );
    }

    #[test]
    fn decodes_task_tool_args_and_result() {
        let tmp = tempfile::tempdir().unwrap();
        let chats = tmp.path().join("chats");
        let chat_dir = chats.join("cc").join("chat-task");
        std::fs::create_dir_all(&chat_dir).unwrap();
        let mut store = StoreBuilder::create(&chat_dir.join("store.db"));

        let mut user_msg = Vec::new();
        field_str(1, "调用子智能体", &mut user_msg);
        let user_id = store.put_blob(&user_msg);

        // Successful task. subagent_type oneof: generalPurpose = empty
        // message at field 1; the report sits under two rich-text wrappers.
        let mut subagent = Vec::new();
        field_bytes(1, &[], &mut subagent);
        let mut args = Vec::new();
        field_str(1, "执行 pnpm build", &mut args);
        field_str(2, "在项目目录执行 pnpm build 并回报结果", &mut args);
        field_bytes(3, &subagent, &mut args);
        field_str(4, "default", &mut args);

        // The report deliberately starts with "\n#": '\n' reads as a field-1
        // length-delimited tag and '#' as length 35, so those bytes form a
        // plausible protobuf frame INSIDE the text — a naive descend walk
        // would truncate to 35 bytes. Longer than 128 bytes (like every real
        // report) so its wrapper's length prefix is a multi-byte varint that
        // can never read as printable UTF-8: the walk must take the full
        // two-hop path and return the text verbatim.
        let report_text = "\n# 构建结果\n\n退出码 0：共 3 个路由全部静态预渲染成功，\
                           无警告无错误，构建产物完整可用，总耗时约四十秒。";
        assert!(report_text.len() > 128, "report must use a two-byte length prefix");
        let mut report_inner = Vec::new();
        field_str(1, report_text, &mut report_inner);
        let mut report_wrap = Vec::new();
        field_bytes(1, &report_inner, &mut report_wrap);
        let mut success = Vec::new();
        field_bytes(1, &report_wrap, &mut success);
        field_str(2, "child-chat-uuid", &mut success);
        field_varint(4, 39_894, &mut success);
        let mut result_ok = Vec::new();
        field_bytes(1, &success, &mut result_ok);

        let mut task_ok = Vec::new();
        field_bytes(1, &args, &mut task_ok);
        field_bytes(2, &result_ok, &mut task_ok);
        let mut tool_ok = Vec::new();
        field_bytes(19, &task_ok, &mut tool_ok);
        field_str(57, "tc-task-ok", &mut tool_ok);
        let mut step_ok = Vec::new();
        field_bytes(2, &tool_ok, &mut step_ok);
        let step_ok_id = store.put_blob(&step_ok);

        // Failed task: args absent (the call never validated), result oneof
        // error {1: message}.
        let mut error = Vec::new();
        field_str(
            1,
            "Invalid arguments:\nsubagent_type: Invalid enum value.",
            &mut error,
        );
        let mut result_err = Vec::new();
        field_bytes(2, &error, &mut result_err);
        let mut task_err = Vec::new();
        field_bytes(2, &result_err, &mut task_err);
        let mut tool_err = Vec::new();
        field_bytes(19, &task_err, &mut tool_err);
        field_str(57, "tc-task-err", &mut tool_err);
        let mut step_err = Vec::new();
        field_bytes(2, &tool_err, &mut step_err);
        let step_err_id = store.put_blob(&step_err);

        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        field_bytes(2, &step_err_id, &mut agent_turn);
        field_bytes(2, &step_ok_id, &mut agent_turn);
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        let turn_id = store.put_blob(&turn);
        let mut state = Vec::new();
        field_bytes(8, &turn_id, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "chat-task",
            "latestRootBlobId": hex_encode(&root_id),
            "name": "Task",
        }));

        let parser = CursorParser::with_base_dir(chats);
        let detail = parser.get_conversation("chat-task").unwrap();
        let assistant = &detail.turns[1];

        let (ok_name, ok_input) = assistant
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolUse {
                    tool_use_id: Some(id),
                    tool_name,
                    input_preview,
                    ..
                } if id == "tc-task-ok" => Some((tool_name.clone(), input_preview.clone())),
                _ => None,
            })
            .expect("ok task present");
        assert_eq!(ok_name, "task");
        let input: Value = serde_json::from_str(&ok_input.unwrap()).unwrap();
        assert_eq!(
            input.get("description").and_then(Value::as_str),
            Some("执行 pnpm build")
        );
        assert_eq!(
            input.get("subagent_type").and_then(Value::as_str),
            Some("generalPurpose")
        );
        assert_eq!(input.get("model").and_then(Value::as_str), Some("default"));

        let ok_result = assistant
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    is_error,
                    ..
                } if id == "tc-task-ok" => Some((output_preview.clone(), *is_error)),
                _ => None,
            })
            .expect("ok result present");
        assert_eq!(
            ok_result.0.as_deref(),
            Some(
                "\n# 构建结果\n\n退出码 0：共 3 个路由全部静态预渲染成功，\
                 无警告无错误，构建产物完整可用，总耗时约四十秒。"
            )
        );
        assert!(!ok_result.1);

        let err_result = assistant
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview,
                    is_error,
                    ..
                } if id == "tc-task-err" => Some((output_preview.clone(), *is_error)),
                _ => None,
            })
            .expect("err result present");
        assert!(err_result.0.unwrap().starts_with("Invalid arguments"));
        assert!(err_result.1);
    }

    #[test]
    fn task_report_missing_wrapper_returns_full_text() {
        // One wrapper layer missing upstream: success.f1 IS the paragraph
        // {f1: text}. The walk must recognize the payload as text (valid
        // printable UTF-8) and return it whole instead of descending into
        // its leading "\n#…" bytes and truncating.
        let text = "\n# 构建结果\n\n退出码 0：共 3 个路由静态预渲染成功，无警告，产物完整。";
        let mut paragraph = Vec::new();
        field_str(1, text, &mut paragraph);
        let mut success = Vec::new();
        field_bytes(1, &paragraph, &mut success);
        field_varint(4, 1_000, &mut success);
        assert_eq!(task_report_text(&success).as_deref(), Some(text));
    }

    #[test]
    fn task_report_exact_frame_text_is_not_truncated() {
        // Adversarial shape: the text IS a complete field-1 frame by itself
        // ('\n' = field-1 tag, '#' = length 35, exactly 35 bytes follow). On
        // the wire this is indistinguishable from one more wrapper layer —
        // the walk must still prefer the text reading and return all 37
        // bytes, not the 35-byte "payload".
        let text = format!("\n#{}", "a".repeat(35));
        let mut paragraph = Vec::new();
        field_str(1, &text, &mut paragraph);
        let mut success = Vec::new();
        field_bytes(1, &paragraph, &mut success);
        assert_eq!(task_report_text(&success).as_deref(), Some(text.as_str()));
    }

    #[test]
    fn incomplete_trailing_varint_is_not_a_complete_message() {
        // A parse failure can advance the cursor to the exact buffer end
        // (truncated trailing varint) — `consumed == len` alone would
        // misreport completeness; the malformed flag must reject it.
        assert!(wire::is_complete_message(b"\x08\x96\x01")); // f1 varint 150
        assert!(!wire::is_complete_message(b"\x08\x96")); // truncated varint
    }

    #[test]
    fn reads_store_whose_content_sits_in_the_wal() {
        // Cursor keeps live stores in WAL mode with most pages still in the
        // `-wal` file (a real ACP store measured 4KB main / 436KB wal). The
        // read-only open must see those pages while the CLI's own writer
        // connection is still alive.
        let tmp = tempfile::tempdir().unwrap();
        let chats = tmp.path().join("chats");
        let chat_dir = chats.join("ee").join("chat-wal");
        std::fs::create_dir_all(&chat_dir).unwrap();

        let mut store = StoreBuilder::create(&chat_dir.join("store.db"));
        store
            .conn
            .pragma_update(None, "journal_mode", "wal")
            .unwrap();

        // All content written AFTER the WAL switch stays in the -wal file
        // until a checkpoint (which never runs while `store` stays alive).
        let mut user_msg = Vec::new();
        field_str(1, "wal 里的提问", &mut user_msg);
        let user_id = store.put_blob(&user_msg);
        let mut assistant = Vec::new();
        field_str(1, "wal 里的回答", &mut assistant);
        let mut step = Vec::new();
        field_bytes(1, &assistant, &mut step);
        let step_id = store.put_blob(&step);
        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        field_bytes(2, &step_id, &mut agent_turn);
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        let turn_id = store.put_blob(&turn);
        let mut state = Vec::new();
        field_bytes(8, &turn_id, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "chat-wal",
            "latestRootBlobId": hex_encode(&root_id),
            "name": "WAL chat",
        }));
        assert!(
            chat_dir.join("store.db-wal").metadata().unwrap().len() > 0,
            "fixture must keep its pages in the wal"
        );

        let parser = CursorParser::with_base_dir(chats);
        let detail = parser.get_conversation("chat-wal").unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(
            &detail.turns[0].blocks[0],
            ContentBlock::Text { text } if text == "wal 里的提问"
        ));
        drop(store);
    }

    #[test]
    fn missing_conversation_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, _) = build_fixture(tmp.path());
        let parser = CursorParser::with_base_dir(chats);
        assert!(matches!(
            parser.get_conversation("does-not-exist"),
            Err(ParseError::ConversationNotFound(_))
        ));
    }

    #[test]
    fn honors_cursor_config_dir_env() {
        // CURSOR_CONFIG_DIR wins over everything.
        let dir = resolve_cursor_config_from(
            Some("/custom/cursor".into()),
            Some("/xdg".into()),
            Some("/home/me".into()),
        );
        assert_eq!(dir, PathBuf::from("/custom/cursor"));
        // XDG_CONFIG_HOME/cursor is the CLI's second stop.
        let xdg = resolve_cursor_config_from(None, Some("/xdg".into()), Some("/home/me".into()));
        assert_eq!(xdg, PathBuf::from("/xdg/cursor"));
        let fallback = resolve_cursor_config_from(None, None, Some("/home/me".into()));
        assert_eq!(fallback, PathBuf::from("/home/me/.cursor"));
    }

    #[test]
    fn shell_conversation_turn_renders_command_card() {
        let tmp = tempfile::tempdir().unwrap();
        let chats = tmp.path().join("chats");
        let chat_dir = chats.join("bb").join("chat-shell");
        std::fs::create_dir_all(&chat_dir).unwrap();
        let mut store = StoreBuilder::create(&chat_dir.join("store.db"));

        let mut cmd = Vec::new();
        field_str(1, "ls -la", &mut cmd);
        let cmd_id = store.put_blob(&cmd);
        let mut output = Vec::new();
        field_str(1, "total 8", &mut output);
        field_varint(3, 0, &mut output);
        let out_id = store.put_blob(&output);
        let mut shell_turn = Vec::new();
        field_bytes(1, &cmd_id, &mut shell_turn);
        field_bytes(2, &out_id, &mut shell_turn);
        let mut turn = Vec::new();
        field_bytes(2, &shell_turn, &mut turn);
        let turn_id = store.put_blob(&turn);
        let mut state = Vec::new();
        field_bytes(8, &turn_id, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "chat-shell",
            "latestRootBlobId": hex_encode(&root_id),
            "name": "Shell",
        }));

        let parser = CursorParser::with_base_dir(chats);
        let detail = parser.get_conversation("chat-shell").unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(
            &detail.turns[0].blocks[0],
            ContentBlock::Text { text } if text == "! ls -la"
        ));
        let result = detail.turns[1]
            .blocks
            .iter()
            .find_map(|b| match b {
                ContentBlock::ToolResult { output_preview, .. } => output_preview.clone(),
                _ => None,
            })
            .expect("shell output present");
        assert_eq!(result, "total 8");
    }

    /// ACP-written stores carry no root `turn_timings` and no
    /// `lastUsedModel`; the turn clock must come from the tool calls'
    /// started/ended stamps (ToolCall fields 59/60).
    #[test]
    fn synthesizes_turn_clock_from_tool_call_stamps() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-clock-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let mut user_msg = Vec::new();
        field_str(1, "构建", &mut user_msg);
        let user_id = store.put_blob(&user_msg);

        let mut shell_args = Vec::new();
        field_str(1, "pnpm build", &mut shell_args);
        let mut shell_call = Vec::new();
        field_bytes(1, &shell_args, &mut shell_call);

        // A failed-fast tool call carrying only the end stamp…
        let mut tool_a = Vec::new();
        field_bytes(1, &shell_call, &mut tool_a);
        field_varint(60, 1_784_000_010_000, &mut tool_a);
        let mut step_a = Vec::new();
        field_bytes(2, &tool_a, &mut step_a);
        let step_a_id = store.put_blob(&step_a);

        // …and a successful one with both stamps.
        let mut tool_b = Vec::new();
        field_bytes(1, &shell_call, &mut tool_b);
        field_str(57, "tc-b", &mut tool_b);
        field_varint(59, 1_784_000_012_000, &mut tool_b);
        field_varint(60, 1_784_000_052_000, &mut tool_b);
        let mut step_b = Vec::new();
        field_bytes(2, &tool_b, &mut step_b);
        let step_b_id = store.put_blob(&step_b);

        // Closing text step — carries no clock.
        let mut assistant = Vec::new();
        field_str(1, "完成。", &mut assistant);
        let mut step_text = Vec::new();
        field_bytes(1, &assistant, &mut step_text);
        let step_text_id = store.put_blob(&step_text);

        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        for id in [&step_a_id, &step_b_id, &step_text_id] {
            field_bytes(2, id, &mut agent_turn);
        }
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        let turn_id = store.put_blob(&turn);

        // Root without field 14 (turn_timings), as ACP stores are written.
        let mut state = Vec::new();
        field_bytes(8, &turn_id, &mut state);
        field_varint(26, 1_784_000_000_000, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-clock-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-clock-1").unwrap();
        assert_eq!(detail.turns.len(), 2);

        // Turn timestamp = the earliest tool stamp, not the meta createdAt.
        let user = &detail.turns[0];
        assert_eq!(user.timestamp.timestamp_millis(), 1_784_000_010_000);

        // Span folds both stamp kinds across every tool call in the turn.
        let assistant = &detail.turns[1];
        assert_eq!(assistant.duration_ms, Some(42_000));
        assert_eq!(
            assistant.completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_052_000)
        );
        // Cursor records no per-turn token usage; the field stays honest.
        assert!(assistant.usage.is_none());
    }

    /// Builds one legacy clockless `[user text → assistant text]` DAG turn and
    /// returns its blob id (no `f25`, no `TurnRunRecord`, no step timestamps —
    /// the older-store shape codeg's timing journal fills from scratch).
    fn put_text_only_turn(store: &mut StoreBuilder, user_text: &str, reply: &str) -> Vec<u8> {
        let mut user_msg = Vec::new();
        field_str(1, user_text, &mut user_msg);
        let user_id = store.put_blob(&user_msg);
        let mut assistant = Vec::new();
        field_str(1, reply, &mut assistant);
        let mut step_text = Vec::new();
        field_bytes(1, &assistant, &mut step_text);
        let step_id = store.put_blob(&step_text);
        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        field_bytes(2, &step_id, &mut agent_turn);
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        store.put_blob(&turn)
    }

    /// Legacy clockless turns (no root `turn_timings`, no run record, no step
    /// stamps, no `UserMessage.f25`) are filled by codeg's own turn-span
    /// journal, and alignment is tail-anchored: a leading turn recorded before
    /// the journal feature existed stays honestly clockless.
    #[test]
    fn fills_tool_free_turn_clock_from_timing_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let turn_a = put_text_only_turn(&mut store, "旧问题", "旧回答");
        let turn_b = put_text_only_turn(&mut store, "这是什么", "这是一张图。");

        let mut state = Vec::new();
        field_bytes(8, &turn_a, &mut state);
        field_bytes(8, &turn_b, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        // Journal covers only the TAIL turn — the leading one predates the
        // feature.
        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-journal-1",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("这是什么"),
                started_at_ms: 1_784_000_100_000,
                ended_at_ms: 1_784_000_107_500,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-1").unwrap();
        assert_eq!(detail.turns.len(), 4);

        // Tail turn: the journal supplies the span and upgrades the fallback
        // (meta createdAt) timestamps to the observed send time.
        assert_eq!(
            detail.turns[2].timestamp.timestamp_millis(),
            1_784_000_100_000
        );
        let b = &detail.turns[3];
        assert_eq!(b.duration_ms, Some(7_500));
        assert_eq!(
            b.completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_107_500)
        );
        assert_eq!(b.timestamp.timestamp_millis(), 1_784_000_100_000);

        // Leading pre-journal turn: honestly clockless.
        let a = &detail.turns[1];
        assert!(a.duration_ms.is_none());
        assert!(a.completed_at.is_none());
        assert_eq!(
            detail.turns[0].timestamp.timestamp_millis(),
            1_784_000_000_000
        );
    }

    /// A routed or briefed prompt reaches Cursor with codeg's internal frames
    /// appended after the user's text, while the connection journaled the hash
    /// of the user's text alone. The pairing must see through the frames —
    /// whatever Cursor put between the prompt's blocks — or every such turn
    /// loses its clock.
    #[test]
    fn a_turn_carrying_internal_frames_still_pairs_with_its_journal_line() {
        use crate::acp::agent_mentions::{
            append_agent_routes, append_assistant_routes, render_assistant_brief,
        };
        use crate::acp::types::PromptInputBlock;

        let visible = "ask [@Codex](codeg://agent/codex) and [@Reviewer](codeg://assistant/3) ";
        let mut prompt = vec![PromptInputBlock::Text {
            text: visible.into(),
        }];
        append_agent_routes(&mut prompt, true);
        append_assistant_routes(&mut prompt, true);
        prompt.push(PromptInputBlock::Text {
            text: render_assistant_brief("Reviewer", "Cite line numbers.").unwrap(),
        });
        let parts: Vec<String> = prompt
            .iter()
            .map(|b| match b {
                PromptInputBlock::Text { text } => text.clone(),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(parts.len(), 4, "the fixture must carry every frame kind");

        for joiner in ["", "\n", "\n\n", " "] {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-frames");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));
            let turn = put_text_only_turn(&mut store, &parts.join(joiner), "done");
            let mut state = Vec::new();
            field_bytes(8, &turn, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-frames",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-frames",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    // What the connection hashes: the user's own text blocks.
                    prompt_sha: crate::turn_timings::prompt_hash(visible),
                    started_at_ms: 1_784_000_100_000,
                    ended_at_ms: 1_784_000_104_000,
                },
            );

            let parser = crate::parsers::sanitized(CursorParser::with_base_dir(
                tmp.path().join("chats"),
            ));
            let detail = parser.get_conversation("acp-frames").unwrap();
            assert_eq!(
                detail.turns[1].duration_ms,
                Some(4_000),
                "joiner {joiner:?} must still pair"
            );
            let ContentBlock::Text { text } = &detail.turns[0].blocks[0] else {
                panic!("user text");
            };
            assert_eq!(text, visible.trim_end(), "the frames are gone from the bubble");
        }
    }

    /// Builds one `[user text → shell tool (f59/f60 stamps) → assistant
    /// text]` DAG turn and returns its blob id. The tool stamps give the
    /// turn a tool-span fallback clock (the case the journal must REPLACE,
    /// not fill).
    fn put_tool_turn(
        store: &mut StoreBuilder,
        user_text: &str,
        tool_started_ms: u64,
        tool_ended_ms: u64,
    ) -> Vec<u8> {
        let mut user_msg = Vec::new();
        field_str(1, user_text, &mut user_msg);
        let user_id = store.put_blob(&user_msg);

        let mut shell_args = Vec::new();
        field_str(1, "pnpm build", &mut shell_args);
        let mut shell_call = Vec::new();
        field_bytes(1, &shell_args, &mut shell_call);
        let mut tool = Vec::new();
        field_bytes(1, &shell_call, &mut tool);
        field_str(57, "tc-span", &mut tool);
        field_varint(59, tool_started_ms, &mut tool);
        field_varint(60, tool_ended_ms, &mut tool);
        let mut step_tool = Vec::new();
        field_bytes(2, &tool, &mut step_tool);
        let step_tool_id = store.put_blob(&step_tool);

        let mut assistant = Vec::new();
        field_str(1, "构建完成。", &mut assistant);
        let mut step_text = Vec::new();
        field_bytes(1, &assistant, &mut step_text);
        let step_text_id = store.put_blob(&step_text);

        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        for id in [&step_tool_id, &step_text_id] {
            field_bytes(2, id, &mut agent_turn);
        }
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        store.put_blob(&turn)
    }

    /// Real-device bug (session 118b6805): a 16s turn whose only clock was a
    /// sub-second tool span rendered "0 秒". A matched journal line REPLACES
    /// the tool-span fallback — the span covers first-tool-start →
    /// last-tool-end only, while the journal measured the full
    /// prompt→`end_turn` wall span at the connection.
    #[test]
    fn journal_replaces_tool_span_fallback_clock() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-span-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let turn = put_tool_turn(&mut store, "构建", 1_784_000_012_000, 1_784_000_012_600);
        let mut state = Vec::new();
        field_bytes(8, &turn, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-span-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-journal-span-1",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("构建"),
                started_at_ms: 1_784_000_006_000,
                ended_at_ms: 1_784_000_022_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-span-1").unwrap();
        assert_eq!(detail.turns.len(), 2);

        let assistant = &detail.turns[1];
        assert_eq!(assistant.duration_ms, Some(16_000));
        assert_eq!(
            assistant.completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_022_000)
        );
        // Both siblings' timestamps upgrade from first-tool-start to the
        // observed prompt send time.
        assert_eq!(
            detail.turns[0].timestamp.timestamp_millis(),
            1_784_000_006_000
        );
        assert_eq!(assistant.timestamp.timestamp_millis(), 1_784_000_006_000);
    }

    /// Store-native root `turn_timings` (IDE-written chats) stay
    /// authoritative: a matched journal line only corroborates, never
    /// overwrites.
    #[test]
    fn journal_never_overrides_store_native_root_timing() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-native-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let turn = put_text_only_turn(&mut store, "构建", "完成。");
        let mut timing = Vec::new();
        field_varint(1, 5_000, &mut timing);
        field_varint(2, 1_784_000_000_000, &mut timing);
        let mut state = Vec::new();
        field_bytes(8, &turn, &mut state);
        field_bytes(14, &timing, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-native-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-journal-native-1",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("构建"),
                started_at_ms: 1_784_000_100_000,
                ended_at_ms: 1_784_000_116_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-native-1").unwrap();
        assert_eq!(detail.turns.len(), 2);

        let assistant = &detail.turns[1];
        assert_eq!(assistant.duration_ms, Some(5_000));
        assert_eq!(
            assistant.completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_005_000)
        );
        assert_eq!(
            detail.turns[0].timestamp.timestamp_millis(),
            1_784_000_000_000
        );
    }

    /// A degenerate journal line (zero span — no duration to offer, and
    /// unable to bracket a real tool span) never erases an existing
    /// tool-span fallback clock.
    #[test]
    fn degenerate_journal_line_keeps_tool_span_clock() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-degen-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let turn = put_tool_turn(&mut store, "构建", 1_784_000_012_000, 1_784_000_052_000);
        let mut state = Vec::new();
        field_bytes(8, &turn, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-degen-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-journal-degen-1",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("构建"),
                started_at_ms: 1_784_000_060_000,
                ended_at_ms: 1_784_000_060_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-degen-1").unwrap();
        assert_eq!(detail.turns.len(), 2);

        let assistant = &detail.turns[1];
        assert_eq!(assistant.duration_ms, Some(40_000));
        assert_eq!(
            assistant.completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_052_000)
        );
        // Timestamps keep the tool-span fallback too — the guard bails
        // before any field is touched.
        assert_eq!(
            detail.turns[0].timestamp.timestamp_millis(),
            1_784_000_012_000
        );
    }

    /// Codex-review scenario: the documented missing-suffix residual pairs a
    /// STALE line (recorded for an older identical prompt) with the store's
    /// newest turn. When that turn carries a tool-span clock, the stale line
    /// — which ended before this turn's tools even started — must not
    /// replace it: the containment guard rejects any line that doesn't
    /// bracket the existing span. (Clockless turns have no clock to lose;
    /// for them the residual stands, pinned by
    /// `accepted_residual_missing_tail_lines_can_misattribute_span`.)
    #[test]
    fn stale_journal_line_never_overrides_tool_span_clock() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-stale-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        // Same prompt text at the head and the tail; a different one between,
        // so the same-hash run-length guard sees 1:1 runs at the tail.
        let turn_a = put_text_only_turn(&mut store, "构建", "第一次构建完成。");
        let turn_b = put_text_only_turn(&mut store, "解释", "解释如下。");
        let turn_c = put_tool_turn(&mut store, "构建", 1_784_000_012_000, 1_784_000_052_000);
        let mut state = Vec::new();
        for t in [&turn_a, &turn_b, &turn_c] {
            field_bytes(8, t, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-stale-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        // The only surviving line measured turn A (long before turn C's
        // tools); B's and C's lines were lost — the residual precondition.
        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-journal-stale-1",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("构建"),
                started_at_ms: 1_784_000_000_500,
                ended_at_ms: 1_784_000_001_500,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-stale-1").unwrap();
        assert_eq!(detail.turns.len(), 6);

        // Tail turn keeps its own (partial but honest) tool-span clock.
        let c = &detail.turns[5];
        assert_eq!(c.duration_ms, Some(40_000));
        assert_eq!(
            c.completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_052_000)
        );
        assert_eq!(
            detail.turns[4].timestamp.timestamp_millis(),
            1_784_000_012_000
        );

        // Earlier turns stay untouched (the walk never reaches them).
        assert!(detail.turns[1].duration_ms.is_none());
        assert!(detail.turns[3].duration_ms.is_none());
    }

    /// Codex-review scenario: the journal's same-hash run is LONGER than the
    /// store's (an identical prompt whose turn the store didn't keep). Counts
    /// are equal overall, so only the run-length equality guard stands
    /// between the walk and handing the wrong span to the older identical
    /// prompt — it must stop and assign nothing.
    #[test]
    fn journal_longer_duplicate_run_assigns_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-3");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        // Store: [ "x", "重试" ] — journal: 2 × "重试" (equal counts, so the
        // count guard passes; ordinals contiguous, so the trim keeps both).
        let turn_a = put_text_only_turn(&mut store, "x", "好的");
        let turn_b = put_text_only_turn(&mut store, "重试", "再来");
        let mut state = Vec::new();
        field_bytes(8, &turn_a, &mut state);
        field_bytes(8, &turn_b, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-3",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        for (ord, start, end) in [
            (1_u64, 1_784_000_100_000_u64, 1_784_000_105_000_u64),
            (2, 1_784_000_200_000, 1_784_000_200_800),
        ] {
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-journal-3",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("重试"),
                    started_at_ms: start,
                    ended_at_ms: end,
                },
            );
        }

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-3").unwrap();
        for turn in &detail.turns {
            assert!(
                turn.duration_ms.is_none() && turn.completed_at.is_none(),
                "ambiguous duplicate run must degrade to no clock, not a wrong one"
            );
        }
    }

    /// Codex re-review scenario: a stalled (timeout-abandoned) append for
    /// turn A lands AFTER turn B's line, so the journal order is [B, A] while
    /// the store order is [A, B]. The two same-hash runs have EQUAL length,
    /// so the run guard alone would pair them swapped — the reader's order
    /// gate must reject the whole journal so nothing is assigned. No turn
    /// may wear the other's span.
    #[test]
    fn journal_reordered_equal_hash_run_never_swaps_spans() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-5");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let turn_a = put_text_only_turn(&mut store, "重试", "第一次");
        let turn_b = put_text_only_turn(&mut store, "重试", "第二次");
        let mut state = Vec::new();
        field_bytes(8, &turn_a, &mut state);
        field_bytes(8, &turn_b, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-5",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        // Journal lines in REORDERED (landing) order: B first, then stalled A.
        for (ord, start, end) in [
            (2_u64, 1_784_000_200_000_u64, 1_784_000_209_000_u64), // turn B's span
            (1, 1_784_000_100_000, 1_784_000_104_000),             // turn A's late span
        ] {
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-journal-5",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("重试"),
                    started_at_ms: start,
                    ended_at_ms: end,
                },
            );
        }

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-5").unwrap();
        // The order gate rejects the whole journal → all clockless.
        for turn in &detail.turns {
            assert!(
                turn.duration_ms.is_none() && turn.completed_at.is_none(),
                "a reordered journal must never assign swapped spans"
            );
        }
    }

    /// Codex R3 scenario — stale pseudo-tail: with prefix TRUNCATION (the
    /// rejected design) the surviving prefix's last entry could pair with a
    /// LATER same-hash turn across the gap. Store [A"x", B"重试", C"重试",
    /// D"z", E"重试"], file landed [A, C, B, D, E] (B stalled): truncation
    /// would keep [A, C] and E would wear C's span. Whole-journal rejection
    /// must leave every turn clockless instead.
    #[test]
    fn journal_disorder_leaves_no_stale_pseudo_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-6");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let mut state = Vec::new();
        for (text, reply) in [
            ("x", "一"),
            ("重试", "二"),
            ("重试", "三"),
            ("z", "四"),
            ("重试", "五"),
        ] {
            let turn = put_text_only_turn(&mut store, text, reply);
            field_bytes(8, &turn, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-6",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        // Landing order [A, C, B, D, E] — B's line stalled past C's.
        for (ord, text, start, end) in [
            (1_u64, "x", 1_784_000_100_000_u64, 1_784_000_101_000_u64),
            (3, "重试", 1_784_000_300_000, 1_784_000_301_000), // C landed early
            (2, "重试", 1_784_000_200_000, 1_784_000_201_000), // stalled B
            (4, "z", 1_784_000_400_000, 1_784_000_401_000),
            (5, "重试", 1_784_000_500_000, 1_784_000_501_000), // E
        ] {
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-journal-6",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash(text),
                    started_at_ms: start,
                    ended_at_ms: end,
                },
            );
        }

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-6").unwrap();
        assert_eq!(detail.turns.len(), 10);
        for turn in &detail.turns {
            assert!(
                turn.duration_ms.is_none() && turn.completed_at.is_none(),
                "no stale pseudo-tail may assign any span after a disorder"
            );
        }
    }

    /// Codex R5 scenario — interior journal gap: store [x, y, x, z] but the
    /// journal only has lines for the FIRST x (ord 1) and z (ord 4) — y was
    /// skipped (non-`end_turn`) and the third turn's line was dropped at the
    /// queue. Without the ordinal trim, the reverse walk pairs z correctly
    /// and then slides the FIRST x's span onto the THIRD turn (hashes match,
    /// contiguous runs are both length 1, counts pass). The trailing
    /// ordinal-contiguity trim must trust only [z]: z gets its span, the
    /// third turn stays clockless.
    #[test]
    fn journal_gap_never_slides_onto_older_same_hash_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-8");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let mut state = Vec::new();
        for (text, reply) in [("x", "一"), ("y", "二"), ("x", "三"), ("z", "四")] {
            let turn = put_text_only_turn(&mut store, text, reply);
            field_bytes(8, &turn, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-8",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        for (ord, text, start, end) in [
            (1_u64, "x", 1_784_000_100_000_u64, 1_784_000_101_000_u64),
            (4, "z", 1_784_000_400_000, 1_784_000_402_000),
        ] {
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-journal-8",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash(text),
                    started_at_ms: start,
                    ended_at_ms: end,
                },
            );
        }

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-8").unwrap();
        assert_eq!(detail.turns.len(), 8);
        // z (last assistant turn) gets its own span from the trusted tail.
        assert_eq!(detail.turns[7].duration_ms, Some(2_000));
        assert_eq!(
            detail.turns[7].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_402_000)
        );
        // The THIRD turn ("x") must NOT wear the first x's span.
        assert!(detail.turns[5].duration_ms.is_none());
        assert!(detail.turns[5].completed_at.is_none());
        // And the first x stays clockless too (outside the trusted run).
        assert!(detail.turns[1].duration_ms.is_none());
        assert!(detail.turns[1].completed_at.is_none());
    }

    /// ACCEPTED RESIDUAL (Codex R7) — this test PINS a known limitation, it
    /// does not bless it as desirable. When the session's newest turns ALL
    /// lost their journal lines (canceled/empty turns are deliberately
    /// unjournaled; queue-full drops), an older line remains the journal
    /// tail, and if the store's newest turn hash-collides with it while the
    /// same-hash run lengths align (here: [x, y, x] with only the FIRST x
    /// journaled — the y between breaks the store-side run), the old span is
    /// attributed to the newer turn. Closing this needs a store-side
    /// persistence/tail anchor Cursor does not expose. If this test starts
    /// failing because the misattribution no longer happens, the residual
    /// was closed — update the docs in `turn_timings` and flip these
    /// assertions.
    #[test]
    fn accepted_residual_missing_tail_lines_can_misattribute_span() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-10");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let mut state = Vec::new();
        for (text, reply) in [("x", "一"), ("y", "二"), ("x", "三")] {
            let turn = put_text_only_turn(&mut store, text, reply);
            field_bytes(8, &turn, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-10",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        // Only the FIRST turn's line exists; y and the second x lost theirs.
        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-journal-10",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("x"),
                started_at_ms: 1_784_000_100_000,
                ended_at_ms: 1_784_000_101_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-10").unwrap();
        // The THIRD turn wears the FIRST turn's span — the documented
        // residual. (The first turn itself stays clockless: its line was
        // consumed by the tail pairing.)
        assert_eq!(detail.turns[5].duration_ms, Some(1_000));
        assert_eq!(
            detail.turns[5].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_101_000)
        );
        assert!(detail.turns[1].duration_ms.is_none());
    }

    /// Codex R6 scenario — cross-connection ordinal coincidence: the old
    /// connection journaled its first "x" as ord 1; a RESUMED connection's
    /// first turn (ord 1) was canceled-unjournaled and its second turn "z"
    /// landed as ord 2. `1 → 2` is numerically consecutive but spans two
    /// connections — trusting it would slide the old x's span onto the
    /// store's third turn. The trim must require equal `conn`: only [z] is
    /// trusted; z gets its span, everything older stays clockless.
    #[test]
    fn journal_connection_boundary_breaks_ordinal_contiguity() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-9");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let mut state = Vec::new();
        for (text, reply) in [("x", "一"), ("y", "二"), ("x", "三"), ("z", "四")] {
            let turn = put_text_only_turn(&mut store, text, reply);
            field_bytes(8, &turn, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-9",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        for (conn, ord, text, start, end) in [
            (
                "conn-old",
                1_u64,
                "x",
                1_784_000_100_000_u64,
                1_784_000_101_000_u64,
            ),
            ("conn-new", 2, "z", 1_784_000_400_000, 1_784_000_402_000),
        ] {
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-journal-9",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord,
                    conn: conn.into(),
                    prompt_sha: crate::turn_timings::prompt_hash(text),
                    started_at_ms: start,
                    ended_at_ms: end,
                },
            );
        }

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-9").unwrap();
        assert_eq!(detail.turns.len(), 8);
        assert_eq!(detail.turns[7].duration_ms, Some(2_000));
        // The third turn ("x") must NOT wear the old connection's x span.
        assert!(detail.turns[5].duration_ms.is_none());
        assert!(detail.turns[5].completed_at.is_none());
        assert!(detail.turns[1].duration_ms.is_none());
    }

    /// Codex R4-2 scenario — non-contiguous phantom: the store kept only
    /// `A:"x"`, but a (hand-built / legacy) journal carries three monotonic
    /// lines `[x, y, x]` — e.g. two later turns canceled before Cursor
    /// persisted them. Tail pairing would hand the LAST "x" line's span to
    /// store-A (both contiguous runs have length 1, so the run guard is
    /// blind). The count guard (journal longer than the store's user turns)
    /// must reject everything.
    #[test]
    fn journal_with_more_entries_than_store_turns_assigns_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-7");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let turn_a = put_text_only_turn(&mut store, "x", "回答");
        let mut state = Vec::new();
        field_bytes(8, &turn_a, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-7",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        for (ord, text, start, end) in [
            (1_u64, "x", 1_784_000_100_000_u64, 1_784_000_101_000_u64),
            (2, "y", 1_784_000_200_000, 1_784_000_201_000),
            (3, "x", 1_784_000_300_000, 1_784_000_300_500), // phantom duplicate
        ] {
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-journal-7",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash(text),
                    started_at_ms: start,
                    ended_at_ms: end,
                },
            );
        }

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-7").unwrap();
        for turn in &detail.turns {
            assert!(
                turn.duration_ms.is_none() && turn.completed_at.is_none(),
                "a journal longer than the store must assign nothing"
            );
        }
    }

    /// The guard must NOT over-block the legitimate case: equal-length
    /// duplicate runs (both prompts persisted) pair 1:1 and both turns get
    /// their own span.
    #[test]
    fn journal_equal_duplicate_runs_pair_one_to_one() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-4");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let turn_a = put_text_only_turn(&mut store, "重试", "第一次");
        let turn_b = put_text_only_turn(&mut store, "重试", "第二次");
        let mut state = Vec::new();
        field_bytes(8, &turn_a, &mut state);
        field_bytes(8, &turn_b, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-4",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        for (ord, start, end) in [
            (1_u64, 1_784_000_100_000_u64, 1_784_000_104_000_u64),
            (2, 1_784_000_200_000, 1_784_000_209_000),
        ] {
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-journal-4",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("重试"),
                    started_at_ms: start,
                    ended_at_ms: end,
                },
            );
        }

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-4").unwrap();
        assert_eq!(detail.turns.len(), 4);
        assert_eq!(detail.turns[1].duration_ms, Some(4_000));
        assert_eq!(
            detail.turns[1].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_104_000)
        );
        assert_eq!(detail.turns[3].duration_ms, Some(9_000));
        assert_eq!(
            detail.turns[3].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_209_000)
        );
    }

    /// A journal whose tail does NOT hash-match the last user turn must
    /// assign nothing — the walk stops instead of scanning, which could
    /// misattribute a span to an earlier identical prompt.
    #[test]
    fn journal_tail_mismatch_assigns_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-2");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let turn_a = put_text_only_turn(&mut store, "重试", "好的");
        let turn_b = put_text_only_turn(&mut store, "换个说法", "明白");
        let mut state = Vec::new();
        field_bytes(8, &turn_a, &mut state);
        field_bytes(8, &turn_b, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-2",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        // The lone journal line matches the FIRST turn's text, not the last —
        // tail anchoring must refuse it rather than pair it with turn A.
        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-journal-2",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("重试"),
                started_at_ms: 1_784_000_100_000,
                ended_at_ms: 1_784_000_101_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-2").unwrap();
        for turn in &detail.turns {
            assert!(turn.duration_ms.is_none(), "no span may be assigned");
            assert!(turn.completed_at.is_none());
        }
    }

    #[test]
    fn decodes_user_image_attachments() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-img-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let png_bytes: &[u8] = b"\x89PNG\r\n\x1a\nfakepixels";
        let png_blob_id = store.put_blob(png_bytes);

        // Attachment entry: field 1 wraps the image variant
        // {1: blob id, 2: uuid, 7: mime}.
        let mut image = Vec::new();
        field_bytes(1, &png_blob_id, &mut image);
        field_str(2, "a790dbed-a763-4d16-98c1-d100203ba9e8", &mut image);
        field_str(7, "image/png", &mut image);
        let mut attachment = Vec::new();
        field_bytes(1, &image, &mut attachment);

        // A non-image attachment must be skipped, not decoded.
        let pdf_blob_id = store.put_blob(b"%PDF-1.7 fake");
        let mut pdf = Vec::new();
        field_bytes(1, &pdf_blob_id, &mut pdf);
        field_str(7, "application/pdf", &mut pdf);
        let mut pdf_attachment = Vec::new();
        field_bytes(1, &pdf, &mut pdf_attachment);

        // Turn 1: text + both attachments.
        let mut user_msg = Vec::new();
        field_str(1, "这是什么", &mut user_msg);
        field_bytes(3, &attachment, &mut user_msg);
        field_bytes(3, &pdf_attachment, &mut user_msg);
        let user_id = store.put_blob(&user_msg);

        let mut assistant = Vec::new();
        field_str(1, "一张图片。", &mut assistant);
        let mut step_text = Vec::new();
        field_bytes(1, &assistant, &mut step_text);
        let step_text_id = store.put_blob(&step_text);

        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        field_bytes(2, &step_text_id, &mut agent_turn);
        let mut turn1 = Vec::new();
        field_bytes(1, &agent_turn, &mut turn1);
        let turn1_id = store.put_blob(&turn1);

        // Turn 2: image-only prompt (no text) must still produce a user turn.
        let mut user_msg2 = Vec::new();
        field_bytes(3, &attachment, &mut user_msg2);
        let user2_id = store.put_blob(&user_msg2);
        let mut agent_turn2 = Vec::new();
        field_bytes(1, &user2_id, &mut agent_turn2);
        field_bytes(2, &step_text_id, &mut agent_turn2);
        let mut turn2 = Vec::new();
        field_bytes(1, &agent_turn2, &mut turn2);
        let turn2_id = store.put_blob(&turn2);

        let mut state = Vec::new();
        field_bytes(8, &turn1_id, &mut state);
        field_bytes(8, &turn2_id, &mut state);
        field_varint(26, 1_784_000_000_000, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-img-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-img-1").unwrap();
        assert_eq!(detail.turns.len(), 4);

        let user = &detail.turns[0];
        assert_eq!(user.blocks.len(), 2, "text + one image (pdf skipped)");
        assert!(matches!(&user.blocks[0], ContentBlock::Text { text } if text == "这是什么"));
        match &user.blocks[1] {
            ContentBlock::Image {
                data,
                mime_type,
                uri,
            } => {
                assert_eq!(data, &STANDARD.encode(png_bytes));
                assert_eq!(mime_type, "image/png");
                assert!(uri.is_none());
            }
            other => panic!("expected image block, got {other:?}"),
        }

        let image_only = &detail.turns[2];
        assert!(matches!(image_only.role, TurnRole::User));
        assert_eq!(image_only.blocks.len(), 1);
        assert!(matches!(&image_only.blocks[0], ContentBlock::Image { .. }));
    }

    /// #948: built with an agent's launch env, the parser reads where THAT
    /// env puts the agent's files, not where codeg's own environment does.
    #[test]
    fn for_env_reads_the_config_dir_of_the_launch_env() {
        let env = AgentEnv::with_overrides(&[("CURSOR_CONFIG_DIR", "/relocated/cursor")]);
        let parser = CursorParser::for_env(&env);
        let config_dir = PathBuf::from("/relocated/cursor");
        assert_eq!(parser.chats_dir, config_dir.join("chats"));
        assert_eq!(parser.acp_sessions_dir, config_dir.join("acp-sessions"));

        // Removed for the child, `CURSOR_CONFIG_DIR` gives way to the XDG home.
        let env = AgentEnv::with_overrides(&[
            ("CURSOR_CONFIG_DIR", ""),
            ("XDG_CONFIG_HOME", "/relocated/xdg"),
        ]);
        assert_eq!(
            CursorParser::for_env(&env).chats_dir,
            PathBuf::from("/relocated/xdg").join("cursor").join("chats")
        );
    }

    /// The tool variants of `agent.v1.ToolCall` as the 2026.11.05-86047df CLI
    /// declares it (read off its bundled descriptor; 2026.11.11-b912975's
    /// through 2026.12.14-b001b4d's are the same; 2026.12.15-99da7c2's adds
    /// 1004, 2026.12.23-045d656's 96, 103 and 104, and 2026.12.29-c9d2c23's
    /// 105). Fields 54, 57, 59 and 60 of that message are not tools.
    const CLI_86047DF_TOOL_FIELDS: &[u32] = &[
        1, 3, 4, 5, 8, 9, 10, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 28, 29, 30,
        31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 48, 49, 51, 52, 53, 55, 56,
        58, 68, 69, 70, 71, 73, 74, 75, 76, 77, 79, 80, 81, 82, 83, 84, 85, 86, 87, 88, 89, 90, 91,
        93, 94, 95, 96, 103, 104, 105, 1000, 1004,
    ];

    /// A variant without a name is dropped from the history, so every one the
    /// pinned CLI declares needs one, and so do the ones older builds stored.
    #[test]
    fn names_every_tool_variant_the_cli_declares() {
        let dropped_since = [50, 61, 62, 63, 64, 65, 66, 67];
        for no in CLI_86047DF_TOOL_FIELDS.iter().chain(&dropped_since) {
            assert!(
                tool_name_for_field(*no).is_some(),
                "ToolCall field {no} has no name"
            );
        }
        for no in [54, 57, 59, 60] {
            assert!(
                tool_name_for_field(no).is_none(),
                "ToolCall field {no} is not a tool"
            );
        }
    }

    /// Calls of variants newer than the table's first version reach the
    /// history as named cards rather than vanishing.
    #[test]
    fn a_newer_tool_variant_reaches_the_history() {
        let conn = BlobStore {
            db: Connection::open_in_memory().unwrap(),
            layout: &CURSOR_LAYOUT,
            unread: RefCell::default(),
        };
        let state = DecodedState::default();
        for (no, name) in [
            (81, "generate_video"),
            (94, "start_project_updates"),
            (95, "manage_access"),
            (96, "draft_external_message"),
            (103, "propose_setting_change"),
            (104, "get_settings"),
            (105, "request_secret"),
            (1000, "execute"),
            (1004, "send_feedback"),
        ] {
            let mut args = Vec::new();
            field_str(1, "x", &mut args);
            let mut call = Vec::new();
            field_bytes(1, &args, &mut call);
            let mut tool = Vec::new();
            field_bytes(no, &call, &mut tool);
            field_str(57, &format!("tc-{no}"), &mut tool);
            let mut blocks = Vec::new();
            decode_tool_call(&conn, &tool, &state, 0, 0, &mut blocks);
            match &blocks[..] {
                [ContentBlock::ToolUse {
                    tool_use_id,
                    tool_name,
                    ..
                }, ContentBlock::ToolResult { .. }] => {
                    assert_eq!(tool_name, name);
                    assert_eq!(tool_use_id.as_deref(), Some(format!("tc-{no}").as_str()));
                }
                other => panic!("ToolCall field {no} decoded to {other:?}"),
            }
        }
    }

    // ── read_events ─────────────────────────────────────────────────────────

    /// The turn ids in stream order, checking that every `turn.started` is
    /// closed by one `turn.completed` of the same turn before the next opens.
    fn turn_ids(events: &[AgentEvent]) -> Vec<String> {
        let mut open: Option<String> = None;
        let mut ids = Vec::new();
        for event in events {
            match event {
                AgentEvent::TurnStarted { turn_id, .. } => {
                    assert!(open.is_none(), "turn {turn_id} opened inside {open:?}");
                    open = Some(turn_id.to_string());
                    ids.push(turn_id.to_string());
                }
                AgentEvent::TurnCompleted { turn_id, .. } => {
                    assert_eq!(open.take().as_deref(), Some(turn_id.as_str()));
                }
                _ => {}
            }
        }
        assert!(open.is_none(), "turn {open:?} never completed");
        ids
    }

    fn upserted(events: &[AgentEvent]) -> Vec<&codeg_protocol::agent::Item> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item),
                _ => None,
            })
            .collect()
    }

    /// `(item id, output)` of every tool call item.
    fn tool_call_items(events: &[AgentEvent]) -> Vec<(String, Option<String>)> {
        upserted(events)
            .into_iter()
            .filter_map(|item| match &item.body {
                codeg_protocol::agent::ItemBody::ToolCall(call) => {
                    Some((item.id.to_string(), call.output.clone()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn read_events_opens_and_closes_one_turn_per_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, chat_id) = build_fixture(tmp.path());
        let events = CursorParser::with_base_dir(chats)
            .read_events(&chat_id, "seg")
            .unwrap();
        assert_eq!(turn_ids(&events).len(), 1, "{events:#?}");
        let ends: Vec<codeg_protocol::agent::StopReason> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted { stop_reason, .. } => Some(*stop_reason),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [codeg_protocol::agent::StopReason::EndTurn]);
    }

    #[test]
    fn read_events_ids_are_the_same_on_every_read() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, chat_id) = build_fixture(tmp.path());
        let parser = CursorParser::with_base_dir(chats);
        let first = parser.read_events(&chat_id, "seg").unwrap();
        let second = parser.read_events(&chat_id, "seg").unwrap();
        assert_eq!(first, second);

        let ids: Vec<String> = upserted(&first)
            .iter()
            .map(|item| item.id.to_string())
            .collect();
        let distinct: HashSet<&String> = ids.iter().collect();
        assert_eq!(distinct.len(), ids.len(), "every item once: {ids:?}");
        assert!(ids.iter().all(|id| id.starts_with("seg:")), "{ids:?}");
        // The reply's text goes by its place in the turn.
        assert!(
            ids.iter().any(|id| id.ends_with(":m:cursor-turn-1:1")),
            "{ids:?}"
        );
    }

    #[test]
    fn read_events_folds_each_tool_result_into_its_call() {
        let tmp = tempfile::tempdir().unwrap();
        let (chats, chat_id) = build_fixture(tmp.path());
        let events = CursorParser::with_base_dir(chats)
            .read_events(&chat_id, "seg")
            .unwrap();
        // The prompt, the thinking, the text and three calls; the three
        // results are no items of their own.
        assert_eq!(upserted(&events).len(), 6, "{events:#?}");
        let calls = tool_call_items(&events);
        assert_eq!(calls.len(), 3, "{calls:?}");
        for (call, native) in calls.iter().zip(["tc-shell-1", "tc-edit-1", "tc-mcp-1"]) {
            assert!(call.0.ends_with(&format!(":tool:{native}")), "{calls:?}");
        }
        assert_eq!(calls[0].1.as_deref(), Some("build ok"));
        assert!(
            calls[2].1.as_deref().is_some_and(|out| out.contains("task_id=42")),
            "{calls:?}"
        );
    }

    /// One `[user text → shell call stored without field 57, its result →
    /// assistant text]` DAG turn.
    fn put_anonymous_tool_turn(
        store: &mut StoreBuilder,
        user_text: &str,
        stdout: &str,
        exit_code: u64,
    ) -> Vec<u8> {
        let mut user_msg = Vec::new();
        field_str(1, user_text, &mut user_msg);
        let user_id = store.put_blob(&user_msg);

        let mut shell_args = Vec::new();
        field_str(1, &format!("echo {user_text}"), &mut shell_args);
        let mut shell_success = Vec::new();
        field_varint(3, exit_code, &mut shell_success);
        field_str(5, stdout, &mut shell_success);
        let mut shell_result = Vec::new();
        field_bytes(1, &shell_success, &mut shell_result);
        let mut shell_call = Vec::new();
        field_bytes(1, &shell_args, &mut shell_call);
        field_bytes(2, &shell_result, &mut shell_call);
        let mut tool = Vec::new();
        field_bytes(1, &shell_call, &mut tool);
        let mut step_tool = Vec::new();
        field_bytes(2, &tool, &mut step_tool);
        let step_tool_id = store.put_blob(&step_tool);

        let mut assistant = Vec::new();
        field_str(1, "好了。", &mut assistant);
        let mut step_text = Vec::new();
        field_bytes(1, &assistant, &mut step_text);
        let step_text_id = store.put_blob(&step_text);

        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        for id in [&step_tool_id, &step_text_id] {
            field_bytes(2, id, &mut agent_turn);
        }
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        store.put_blob(&turn)
    }

    /// Both turns open with a call stored without a `tool_call_id`. Each
    /// call's synthetic id names its store turn, so each keeps its own result
    /// (output and exit code) in the detail and in the events, instead of the
    /// first turn's result being moved into the second.
    #[test]
    fn calls_without_a_tool_call_id_keep_their_own_results() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-anon-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));
        let turn_a = put_anonymous_tool_turn(&mut store, "one", "one ok", 0);
        let turn_b = put_anonymous_tool_turn(&mut store, "two", "two broke", 3);
        let mut state = Vec::new();
        field_bytes(8, &turn_a, &mut state);
        field_bytes(8, &turn_b, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-anon-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));
        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));

        let detail = parser.get_conversation("acp-anon-1").unwrap();
        assert_eq!(detail.turns.len(), 4);
        let results: Vec<Vec<_>> = [1_usize, 3]
            .into_iter()
            .map(|turn| {
                detail.turns[turn]
                    .blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::ToolResult {
                            tool_use_id: Some(id),
                            output_preview,
                            exit_code,
                            ..
                        } => Some((id.clone(), output_preview.clone(), *exit_code)),
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        assert_eq!(
            results,
            vec![
                vec![(
                    "cursor-tool-0-0-0".to_string(),
                    Some("one ok".to_string()),
                    Some(0)
                )],
                vec![(
                    "cursor-tool-1-0-0".to_string(),
                    Some("two broke".to_string()),
                    Some(3)
                )],
            ]
        );

        let events = parser.read_events("acp-anon-1", "seg").unwrap();
        assert_eq!(turn_ids(&events).len(), 2, "{events:#?}");
        let calls: Vec<(String, Option<String>, Option<i32>)> = upserted(&events)
            .into_iter()
            .filter_map(|item| match &item.body {
                codeg_protocol::agent::ItemBody::ToolCall(call) => Some((
                    item.id.to_string(),
                    call.output.clone(),
                    call.exit_code,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].0.ends_with(":tool:cursor-tool-0-0-0"), "{calls:?}");
        assert_eq!(calls[0].1.as_deref(), Some("one ok"));
        assert_eq!(calls[0].2, Some(0));
        assert!(calls[1].0.ends_with(":tool:cursor-tool-1-0-0"), "{calls:?}");
        assert_eq!(calls[1].1.as_deref(), Some("two broke"));
        assert_eq!(calls[1].2, Some(3));
        assert_eq!(parser.read_events("acp-anon-1", "seg").unwrap(), events);
    }

    #[test]
    fn read_events_of_a_missing_conversation_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let err = CursorParser::with_base_dir(tmp.path().join("chats"))
            .read_events("nope", "seg")
            .unwrap_err();
        assert!(matches!(err, ParseError::ConversationNotFound(_)));
    }

    // -- background task completion & timing invariants ---------------------

    const SAMPLE_BG_NOTIFICATION_XML: &str = concat!(
        "<timestamp>Wednesday, Dec 23, 2026, 11:55 AM (UTC+8)</timestamp>\n",
        "<system_notification>\n",
        "The following task has finished. If you were already aware, ignore this notification and do not restate prior responses.\n\n",
        "<task>\n",
        "kind: shell\n",
        "status: success\n",
        "task_id: 658735\n",
        "title: Retest command\n",
        "tool_call_id: toolu_018MMHnrH7c7bKYLq1gnRgya\n",
        "</task>\n",
        "</system_notification>",
    );

    fn encode_user_msg_with_meta(
        text: &str,
        is_simulated: Option<bool>,
        reason: Option<u64>,
        started_at_ms: Option<u64>,
    ) -> Vec<u8> {
        let mut msg = Vec::new();
        if !text.is_empty() {
            field_str(1, text, &mut msg);
        }
        if let Some(sim) = is_simulated {
            field_varint(5, u64::from(sim), &mut msg);
        }
        if let Some(r) = reason {
            field_varint(9, r, &mut msg);
        }
        if let Some(ms) = started_at_ms {
            field_varint(25, ms, &mut msg);
            // Mirrors real Cursor stores where f25 == f26 (arrival timestamp).
            field_varint(26, ms, &mut msg);
        }
        msg
    }

    fn encode_turn_run(status: u64, started_at_ms: u64, finished_at_ms: Option<u64>) -> Vec<u8> {
        let mut run = Vec::new();
        field_varint(2, status, &mut run);
        field_varint(3, started_at_ms, &mut run);
        if let Some(end) = finished_at_ms {
            field_varint(4, end, &mut run);
        }
        run
    }

    fn put_agent_turn(
        store: &mut StoreBuilder,
        user_msg: &[u8],
        step_ids: &[Vec<u8>],
        run_record: Option<&[u8]>,
    ) -> Vec<u8> {
        let user_id = store.put_blob(user_msg);
        let mut agent_turn = Vec::new();
        field_bytes(1, &user_id, &mut agent_turn);
        for id in step_ids {
            field_bytes(2, id, &mut agent_turn);
        }
        if let Some(run) = run_record {
            field_bytes(17, run, &mut agent_turn);
        }
        let mut turn = Vec::new();
        field_bytes(1, &agent_turn, &mut turn);
        store.put_blob(&turn)
    }

    fn put_text_step(
        store: &mut StoreBuilder,
        text: &str,
        started_at_ms: Option<u64>,
        completed_at_ms: Option<u64>,
    ) -> Vec<u8> {
        let mut assistant = Vec::new();
        field_str(1, text, &mut assistant);
        if let Some(ms) = started_at_ms {
            field_varint(2, ms, &mut assistant);
        }
        if let Some(ms) = completed_at_ms {
            field_varint(3, ms, &mut assistant);
        }
        let mut step = Vec::new();
        field_bytes(1, &assistant, &mut step);
        store.put_blob(&step)
    }

    fn put_thinking_step(
        store: &mut StoreBuilder,
        text: &str,
        started_at_ms: Option<u64>,
        completed_at_ms: Option<u64>,
    ) -> Vec<u8> {
        let mut thinking = Vec::new();
        field_str(1, text, &mut thinking);
        if let Some(ms) = started_at_ms {
            field_varint(3, ms, &mut thinking);
        }
        if let Some(ms) = completed_at_ms {
            field_varint(4, ms, &mut thinking);
        }
        let mut step = Vec::new();
        field_bytes(3, &thinking, &mut step);
        store.put_blob(&step)
    }

    fn put_shell_step(
        store: &mut StoreBuilder,
        tool_call_id: Option<&str>,
        command: &str,
        started_at_ms: Option<u64>,
        ended_at_ms: Option<u64>,
    ) -> Vec<u8> {
        let mut shell_args = Vec::new();
        field_str(1, command, &mut shell_args);
        let mut shell_call = Vec::new();
        field_bytes(1, &shell_args, &mut shell_call);
        let mut tool = Vec::new();
        field_bytes(1, &shell_call, &mut tool);
        if let Some(id) = tool_call_id {
            field_str(57, id, &mut tool);
        }
        if let Some(ms) = started_at_ms {
            field_varint(59, ms, &mut tool);
        }
        if let Some(ms) = ended_at_ms {
            field_varint(60, ms, &mut tool);
        }
        let mut step = Vec::new();
        field_bytes(2, &tool, &mut step);
        store.put_blob(&step)
    }

    /// Ten consecutive zero-step background-task completion notifications
    /// (`is_simulated_msg = true, reason = 3, steps = []`) must produce zero
    /// user or assistant turns, and `list_conversations` must agree with
    /// `get_conversation` on both title and message_count.
    #[test]
    fn background_completion_zero_steps_are_hidden_and_counted_consistently() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-bg-empty-10");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let u0 = encode_user_msg_with_meta("运行复测", None, None, Some(1_784_000_010_000));
        let a0 = put_text_step(&mut store, "已启动复测。", None, None);
        let t0 = put_agent_turn(&mut store, &u0, &[a0], None);

        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        for k in 0..10_u64 {
            let sim = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_100_000 + k * 1_000),
            );
            let tk = put_agent_turn(&mut store, &sim, &[], None);
            field_bytes(8, &tk, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-bg-empty-10",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let list = parser.list_conversations().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].message_count, 2);
        assert_eq!(list[0].title.as_deref(), Some("运行复测"));

        let detail = parser.get_conversation("acp-bg-empty-10").unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert_eq!(detail.summary.message_count, 2);
        assert_eq!(detail.summary.title.as_deref(), Some("运行复测"));
        assert!(matches!(detail.turns[0].role, TurnRole::User));
        assert!(matches!(detail.turns[1].role, TurnRole::Assistant));
    }

    /// A chat holding ONLY zero-step background notifications has no visible
    /// turns and must not clutter the sidebar list.
    #[test]
    fn chat_with_only_empty_background_notifications_is_not_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-bg-only");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let sim = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_000_100_000),
        );
        let t0 = put_agent_turn(&mut store, &sim, &[], None);
        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-bg-only",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        assert!(parser.list_conversations().unwrap().is_empty());
    }

    /// The reply to a background task's completion is a turn the agent started
    /// itself: `read_events` opens it as one, with no user item, instead of
    /// folding it into the prompt's turn. A completion that drew nothing opens
    /// none.
    #[test]
    fn read_events_opens_an_agent_turn_for_a_background_continuation() {
        use codeg_protocol::agent::{ItemBody, TurnOrigin};

        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-bg-events");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let u0 = encode_user_msg_with_meta("运行复测", None, None, Some(1_784_000_010_000));
        let a0 = put_text_step(&mut store, "已启动复测。", None, None);
        let t0 = put_agent_turn(&mut store, &u0, &[a0], None);
        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        for reply in [None, Some("复测通过。")] {
            let sim = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_100_000),
            );
            let steps: Vec<Vec<u8>> = reply
                .map(|text| put_text_step(&mut store, text, None, None))
                .into_iter()
                .collect();
            let turn = put_agent_turn(&mut store, &sim, &steps, None);
            field_bytes(8, &turn, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-bg-events",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let events = CursorParser::with_base_dir(tmp.path().join("chats"))
            .read_events("acp-bg-events", "seg")
            .unwrap();
        assert_eq!(turn_ids(&events).len(), 2, "{events:#?}");
        let origins: Vec<TurnOrigin> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnStarted { origin, .. } => Some(*origin),
                _ => None,
            })
            .collect();
        assert_eq!(origins, [TurnOrigin::Prompt, TurnOrigin::Agent]);
        let bodies: Vec<&ItemBody> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(&item.body),
                _ => None,
            })
            .collect();
        assert_eq!(bodies.len(), 3, "{bodies:?}");
        assert!(matches!(bodies[0], ItemBody::UserMessage { .. }));
        assert!(matches!(bodies[1], ItemBody::AssistantText { text } if text == "已启动复测。"));
        assert!(matches!(bodies[2], ItemBody::AssistantText { text } if text == "复测通过。"));
    }

    /// Background continuations with steps emit only `TurnRole::Assistant`
    /// (preserving prose, thinking, and tool calls), never fall back to session
    /// `createdAt` when `f25` or `TurnRunRecord` is present, never invent 0 ms
    /// duration from `f25 == f26`, and skip leading notifications for titles.
    #[test]
    fn background_continuation_steps_preserve_clocks_and_skip_leading_title() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-bg-steps");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        // Leading turn 0: background notification with prose reply (no real user prompt yet).
        let sim0 = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_000_005_000),
        );
        let s0_text = put_text_step(&mut store, "先前的后台任务完成。", None, None);
        let t0 = put_agent_turn(&mut store, &sim0, &[s0_text], None);

        // Turn 1: real user prompt.
        let u1 = encode_user_msg_with_meta("真正的首条提问", None, None, Some(1_784_000_010_000));
        let s1_text = put_text_step(&mut store, "正在执行。", None, None);
        let t1 = put_agent_turn(&mut store, &u1, &[s1_text], None);

        // Turn 2: background continuation with terminal `TurnRunRecord` + thinking + tool + text.
        let sim2 = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_000_050_000),
        );
        let s2_think = put_thinking_step(&mut store, "检查退出码", None, None);
        let s2_tool = put_shell_step(&mut store, Some("tc-cleanup"), "rm -f tmp.log", None, None);
        let s2_text = put_text_step(&mut store, "清理完毕。", None, None);
        let run2 = encode_turn_run(
            TURN_RUN_STATUS_COMPLETED,
            1_784_000_050_100,
            Some(1_784_000_053_122),
        );
        let t2 = put_agent_turn(&mut store, &sim2, &[s2_think, s2_tool, s2_text], Some(&run2));

        // Turn 3: non-terminal `TurnRunRecord` (RUNNING = 1) must supply timestamp only,
        // never a finished duration or completion time.
        let sim3 = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_000_060_000),
        );
        let s3_text = put_text_step(&mut store, "仍在整理…", None, None);
        let run3 = encode_turn_run(1, 1_784_000_060_200, Some(1_784_000_065_000));
        let t3 = put_agent_turn(&mut store, &sim3, &[s3_text], Some(&run3));

        let mut state = Vec::new();
        for t in [&t0, &t1, &t2, &t3] {
            field_bytes(8, t, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-bg-steps",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let list = parser.list_conversations().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title.as_deref(), Some("真正的首条提问"));
        assert_eq!(list[0].message_count, 5);

        let detail = parser.get_conversation("acp-bg-steps").unwrap();
        assert_eq!(detail.summary.title.as_deref(), Some("真正的首条提问"));
        assert_eq!(detail.summary.message_count, 5);
        assert_eq!(detail.turns.len(), 5);

        // Turn 0: Assistant only, anchored to f25 (NOT createdAt), no fake 0ms duration.
        assert!(matches!(detail.turns[0].role, TurnRole::Assistant));
        assert_eq!(detail.turns[0].timestamp.timestamp_millis(), 1_784_000_005_000);
        assert!(detail.turns[0].duration_ms.is_none());
        assert!(detail.turns[0].completed_at.is_none());

        // Turn 1: Real User + Assistant.
        assert!(matches!(detail.turns[1].role, TurnRole::User));
        assert!(matches!(detail.turns[2].role, TurnRole::Assistant));

        // Turn 2: Assistant only with thinking + tool + text and TurnRunRecord duration.
        assert!(matches!(detail.turns[3].role, TurnRole::Assistant));
        assert_eq!(detail.turns[3].duration_ms, Some(3_022));
        assert_eq!(
            detail.turns[3].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_053_122)
        );
        assert!(detail.turns[3].blocks.iter().any(|b| matches!(b, ContentBlock::Thinking { .. })));
        assert!(detail.turns[3].blocks.iter().any(|b| matches!(b, ContentBlock::ToolUse { tool_use_id: Some(id), .. } if id == "tc-cleanup")));
        assert!(detail.turns[3].blocks.iter().any(|b| matches!(b, ContentBlock::Text { text } if text == "清理完毕。")));

        // Turn 3: non-terminal run keeps start anchor without claiming completion.
        assert!(matches!(detail.turns[4].role, TurnRole::Assistant));
        assert_eq!(detail.turns[4].timestamp.timestamp_millis(), 1_784_000_060_200);
        assert!(detail.turns[4].duration_ms.is_none());
        assert!(detail.turns[4].completed_at.is_none());
    }

    /// Strict provenance guard: human-pasted `<system_notification>` XML, IDE
    /// simulated actions (`PLAN_EXECUTION`, `DIFF_TAB_COMMIT`), unknown future
    /// reasons, and simulated messages missing a reason all stay visible.
    #[test]
    fn human_pasted_xml_and_non_background_simulated_messages_stay_visible() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-keep-visible");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let cases = [
            // Human pasted the exact notification XML while debugging.
            (SAMPLE_BG_NOTIFICATION_XML, None, None),
            (SAMPLE_BG_NOTIFICATION_XML, Some(false), Some(3)),
            // PLAN_EXECUTION (1) and DIFF_TAB_COMMIT (4).
            ("Execute the plan", Some(true), Some(1)),
            ("Commit my staged changes", Some(true), Some(4)),
            // Unknown future reason (999) and missing reason (malformed/unspecified).
            ("Future simulated action", Some(true), Some(999)),
            ("Missing reason simulated", Some(true), None),
        ];

        let mut state = Vec::new();
        for (text, sim, reason) in cases {
            let u = encode_user_msg_with_meta(text, sim, reason, None);
            let a = put_text_step(&mut store, "收到。", None, None);
            let t = put_agent_turn(&mut store, &u, &[a], None);
            field_bytes(8, &t, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-keep-visible",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-keep-visible").unwrap();
        let user_turns: Vec<&MessageTurn> = detail
            .turns
            .iter()
            .filter(|t| matches!(t.role, TurnRole::User))
            .collect();
        assert_eq!(user_turns.len(), cases.len());
        assert!(matches!(
            &user_turns[0].blocks[0],
            ContentBlock::Text { text } if text == SAMPLE_BG_NOTIFICATION_XML
        ));
    }

    /// One ACP `session/prompt` journal covering `[A0, Sim(steps=0), A1, A2]`
    /// must partition the wall span across `[A0, A1, A2]` so their durations
    /// sum to the exact journal span (zero double-counting), timestamps stay
    /// monotonic, and ~182 ms `TurnRunRecord` flush skew still settles cleanly.
    #[test]
    fn in_request_background_continuations_partition_journal_without_double_counting() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-journal-bg-1");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        // Primary turn: prompt at 100s, shell tool 102s..132s.
        let u0 = encode_user_msg_with_meta("运行长命令", None, None, Some(1_784_000_100_000));
        let s0_tool = put_shell_step(
            &mut store,
            Some("tc-bg-0"),
            "long-retest",
            Some(1_784_000_102_000),
            Some(1_784_000_132_000),
        );
        let s0_text = put_text_step(&mut store, "已转入后台。", None, None);
        let t0 = put_agent_turn(&mut store, &u0, &[s0_tool, s0_text], None);

        // Zero-step background notification in between.
        let sim_empty = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_000_180_000),
        );
        let t_empty = put_agent_turn(&mut store, &sim_empty, &[], None);

        // First continuation inside the same prompt: 200s, tool 201s..206s.
        let sim1 = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_000_200_000),
        );
        let s1_tool = put_shell_step(
            &mut store,
            Some("tc-bg-1"),
            "check-log",
            Some(1_784_000_201_000),
            Some(1_784_000_206_000),
        );
        let s1_text = put_text_step(&mut store, "正在校验结果。", None, None);
        let t1 = put_agent_turn(&mut store, &sim1, &[s1_tool, s1_text], None);

        // Second continuation inside the same prompt: 220s, TurnRunRecord finishes
        // 182 ms after ACP `end_turn` (observed real flush skew).
        let sim2 = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_000_220_000),
        );
        let s2_text = put_text_step(&mut store, "全部通过。", None, None);
        let run2 = encode_turn_run(
            TURN_RUN_STATUS_COMPLETED,
            1_784_000_220_000,
            Some(1_784_000_225_182),
        );
        let t2 = put_agent_turn(&mut store, &sim2, &[s2_text], Some(&run2));

        let mut state = Vec::new();
        for t in [&t0, &t_empty, &t1, &t2] {
            field_bytes(8, t, &mut state);
        }
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-journal-bg-1",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        // Single journal line covering 100s..225s (125_000 ms).
        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-journal-bg-1",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("运行长命令"),
                started_at_ms: 1_784_000_100_000,
                ended_at_ms: 1_784_000_225_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-journal-bg-1").unwrap();
        assert_eq!(detail.turns.len(), 4);
        assert!(matches!(detail.turns[0].role, TurnRole::User));
        assert!(matches!(detail.turns[1].role, TurnRole::Assistant));
        assert!(matches!(detail.turns[2].role, TurnRole::Assistant));
        assert!(matches!(detail.turns[3].role, TurnRole::Assistant));

        // Exact non-overlapping partition: 100_000 + 20_000 + 5_000 == 125_000.
        assert_eq!(detail.turns[1].duration_ms, Some(100_000));
        assert_eq!(detail.turns[2].duration_ms, Some(20_000));
        assert_eq!(detail.turns[3].duration_ms, Some(5_000));
        assert_eq!(
            detail.session_stats.as_ref().map(|s| s.total_duration_ms),
            Some(125_000)
        );

        // Monotonic timestamps and completion times (no inversion).
        assert_eq!(detail.turns[0].timestamp.timestamp_millis(), 1_784_000_100_000);
        assert_eq!(detail.turns[1].timestamp.timestamp_millis(), 1_784_000_100_000);
        assert_eq!(
            detail.turns[1].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_132_000)
        );
        assert_eq!(detail.turns[2].timestamp.timestamp_millis(), 1_784_000_200_000);
        assert_eq!(
            detail.turns[2].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_206_000)
        );
        assert_eq!(detail.turns[3].timestamp.timestamp_millis(), 1_784_000_220_000);
        assert_eq!(
            detail.turns[3].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_225_000)
        );
    }

    /// A background continuation that arrives an hour AFTER the user prompt's
    /// journal ended must keep its own execution duration (5 s) and never absorb
    /// the 1-hour idle gap (verifying unbounded `backfill_turn_durations` stays off).
    #[test]
    fn independent_late_continuation_excludes_idle_time() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-bg-late");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let u0 = encode_user_msg_with_meta("启动后台", None, None, Some(1_784_000_100_000));
        let s0 = put_text_step(&mut store, "已启动。", None, None);
        let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

        let sim1 = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_003_710_000),
        );
        let s1 = put_text_step(&mut store, "一小时后后台完成。", None, None);
        let run1 = encode_turn_run(
            TURN_RUN_STATUS_COMPLETED,
            1_784_003_710_000,
            Some(1_784_003_715_000),
        );
        let t1 = put_agent_turn(&mut store, &sim1, &[s1], Some(&run1));

        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        field_bytes(8, &t1, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-bg-late",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-bg-late",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("启动后台"),
                started_at_ms: 1_784_000_100_000,
                ended_at_ms: 1_784_000_110_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-bg-late").unwrap();
        assert_eq!(detail.turns.len(), 3);
        assert_eq!(detail.turns[1].duration_ms, Some(10_000));
        assert_eq!(detail.turns[2].duration_ms, Some(5_000));
        assert_eq!(
            detail.turns[2].timestamp.timestamp_millis(),
            1_784_003_710_000
        );
        assert_eq!(
            detail.session_stats.as_ref().map(|s| s.total_duration_ms),
            Some(15_000)
        );
    }

    /// When a user turn produced no reply of its own and a simulated
    /// continuation arrives AFTER that prompt's journal ended, the journal must
    /// NOT misbind to the later continuation just because it sits at `user_idx + 1`.
    #[test]
    fn prompt_without_reply_does_not_misbind_later_continuation_to_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-bg-empty-primary");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        // U0 has NO assistant steps.
        let u0 = encode_user_msg_with_meta("空回合", None, None, Some(1_784_000_100_000));
        let t0 = put_agent_turn(&mut store, &u0, &[], None);

        // Sim1 arrives much later (200s..204s), after U0's journal (100s..102s).
        let sim1 = encode_user_msg_with_meta(
            SAMPLE_BG_NOTIFICATION_XML,
            Some(true),
            Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
            Some(1_784_000_200_000),
        );
        let s1 = put_text_step(&mut store, "后台完成。", None, None);
        let run1 = encode_turn_run(
            TURN_RUN_STATUS_COMPLETED,
            1_784_000_200_000,
            Some(1_784_000_204_000),
        );
        let t1 = put_agent_turn(&mut store, &sim1, &[s1], Some(&run1));

        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        field_bytes(8, &t1, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-bg-empty-primary",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-bg-empty-primary",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("空回合"),
                started_at_ms: 1_784_000_100_000,
                ended_at_ms: 1_784_000_102_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-bg-empty-primary").unwrap();
        assert_eq!(detail.turns.len(), 2);
        assert!(matches!(detail.turns[0].role, TurnRole::User));
        assert!(matches!(detail.turns[1].role, TurnRole::Assistant));
        assert_eq!(detail.turns[1].duration_ms, Some(4_000));
        assert_eq!(
            detail.turns[1].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_204_000)
        );
    }

    /// Native step timestamps on `ThinkingMessage` (f3/f4) and
    /// `AssistantMessage` (f2/f3) anchor tool-free turns without falling back
    /// to `createdAt`, and a lone `started_at_ms` never invents `completed_at`.
    #[test]
    fn step_clocks_on_thinking_and_assistant_messages_anchor_without_fake_completion() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-step-clocks");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        // Turn 0: thinking 110s..112s + text started at 112s (no completed_at).
        let u0 = encode_user_msg_with_meta("思考一下", None, None, None);
        let s0_think = put_thinking_step(
            &mut store,
            "分析中",
            Some(1_784_000_110_000),
            Some(1_784_000_112_000),
        );
        let s0_text = put_text_step(&mut store, "结论如下。", Some(1_784_000_112_000), None);
        let t0 = put_agent_turn(&mut store, &u0, &[s0_think, s0_text], None);

        // Turn 1: text with only started_at_ms = 120s (no completed_at).
        let u1 = encode_user_msg_with_meta("只回复一句", None, None, None);
        let s1_text = put_text_step(&mut store, "好的。", Some(1_784_000_120_000), None);
        let t1 = put_agent_turn(&mut store, &u1, &[s1_text], None);

        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        field_bytes(8, &t1, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-step-clocks",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-step-clocks").unwrap();
        assert_eq!(detail.turns.len(), 4);

        assert_eq!(detail.turns[1].timestamp.timestamp_millis(), 1_784_000_110_000);
        assert_eq!(
            detail.turns[1].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_112_000)
        );
        assert_eq!(detail.turns[1].duration_ms, Some(2_000));

        assert_eq!(detail.turns[3].timestamp.timestamp_millis(), 1_784_000_120_000);
        assert!(detail.turns[3].completed_at.is_none());
        assert!(detail.turns[3].duration_ms.is_none());
    }

    /// The step shape of a real 2026.12 turn: the closing message starts 1 ms
    /// after the last completed step and carries no `completed_at_ms`. Without
    /// a journal line the turn still keeps a duration, up to that last start.
    #[test]
    fn start_only_closing_message_keeps_the_turn_duration() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-open-tail");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let u0 = encode_user_msg_with_meta("跑测试", None, None, Some(1_784_000_001_169));
        let tool = put_shell_step(
            &mut store,
            Some("tc-open"),
            "pnpm test",
            Some(1_784_000_017_000),
            Some(1_784_000_055_095),
        );
        let think = put_thinking_step(
            &mut store,
            "收尾",
            Some(1_784_000_067_428),
            Some(1_784_000_067_429),
        );
        let text = put_text_step(&mut store, "通过。", Some(1_784_000_067_430), None);
        let t0 = put_agent_turn(&mut store, &u0, &[tool, think, text], None);

        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-open-tail",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-open-tail").unwrap();
        assert_eq!(detail.turns[1].duration_ms, Some(50_430));
        assert_eq!(
            detail.turns[1].completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_067_430)
        );
    }

    /// Cursor's stamps come from its server, the journal's from this machine: a
    /// local clock 1.5 s fast (or slow) puts an ordinary turn's stamps just
    /// outside its own journal window, and the turn must still get the span —
    /// alone, and split with an in-request background continuation. An older
    /// line, further away than any plausible skew, is still refused.
    #[test]
    fn local_clock_skew_does_not_cost_a_turn_its_journal_span() {
        // Server stamps: prompt 100s, reply 101s..110s.
        let journal_with = |name: &str, continuation: bool, started: u64, ended: u64| {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join(name);
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));
            let u0 = encode_user_msg_with_meta("问题", None, None, Some(1_784_000_100_000));
            let s0 = put_text_step(
                &mut store,
                "回答",
                Some(1_784_000_101_000),
                Some(1_784_000_110_000),
            );
            let mut state = Vec::new();
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);
            field_bytes(8, &t0, &mut state);
            if continuation {
                let sim = encode_user_msg_with_meta(
                    SAMPLE_BG_NOTIFICATION_XML,
                    Some(true),
                    Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                    Some(1_784_000_120_000),
                );
                let s1 = put_text_step(
                    &mut store,
                    "后台完成",
                    Some(1_784_000_121_000),
                    Some(1_784_000_125_000),
                );
                let t1 = put_agent_turn(&mut store, &sim, &[s1], None);
                field_bytes(8, &t1, &mut state);
            }
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": name,
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));
            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                name,
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("问题"),
                    started_at_ms: started,
                    ended_at_ms: ended,
                },
            );
            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation(name).unwrap();
            detail
                .turns
                .iter()
                .filter(|t| matches!(t.role, TurnRole::Assistant))
                .map(|t| t.duration_ms)
                .collect::<Vec<_>>()
        };

        // True span 99.5s..110.2s, stamped by a fast, then a slow clock.
        assert_eq!(
            journal_with("acp-fast", false, 1_784_000_101_500, 1_784_000_111_700),
            [Some(10_200)]
        );
        assert_eq!(
            journal_with("acp-slow", false, 1_784_000_098_000, 1_784_000_108_700),
            [Some(10_700)]
        );
        // Fast clock over 101.5s..126.7s: split at the continuation's arrival.
        assert_eq!(
            journal_with("acp-fast-bg", true, 1_784_000_101_500, 1_784_000_126_700),
            [Some(18_500), Some(6_700)]
        );
        // An older identical prompt's line keeps losing to the turn's own clock.
        assert_eq!(
            journal_with("acp-stale", false, 1_784_000_080_000, 1_784_000_090_000),
            [Some(9_000)]
        );
    }

    /// An image-only first user prompt still counts as a user turn while both
    /// `list_conversations` and `get_conversation` advance to the next text
    /// prompt for the fallback title; fallback tool IDs across turns never collide.
    #[test]
    fn image_only_head_title_parity_and_unique_fallback_tool_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-img-head");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let png_id = store.put_blob(b"\x89PNG\r\n\x1a\nimg");
        let mut img = Vec::new();
        field_bytes(1, &png_id, &mut img);
        field_str(7, "image/png", &mut img);
        let mut att = Vec::new();
        field_bytes(1, &img, &mut att);
        let mut u0 = Vec::new();
        field_bytes(3, &att, &mut u0);
        // Tool call without field 57 (fallback ID) in turn 0.
        let s0 = put_shell_step(&mut store, None, "echo first", None, None);
        let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

        // Turn 1: text prompt + another tool call without field 57.
        let u1 = encode_user_msg_with_meta("看看这张报错图", None, None, None);
        let s1 = put_shell_step(&mut store, None, "echo second", None, None);
        let t1 = put_agent_turn(&mut store, &u1, &[s1], None);

        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        field_bytes(8, &t1, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-img-head",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let list = parser.list_conversations().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].message_count, 4);
        assert_eq!(list[0].title.as_deref(), Some("看看这张报错图"));

        let detail = parser.get_conversation("acp-img-head").unwrap();
        assert_eq!(detail.summary.message_count, 4);
        assert_eq!(detail.summary.title.as_deref(), Some("看看这张报错图"));

        let id0 = detail.turns[1].blocks.iter().find_map(|b| match b {
            ContentBlock::ToolUse { tool_use_id, .. } => tool_use_id.clone(),
            _ => None,
        });
        let id0_res = detail.turns[1].blocks.iter().find_map(|b| match b {
            ContentBlock::ToolResult { tool_use_id, .. } => tool_use_id.clone(),
            _ => None,
        });
        let id1 = detail.turns[3].blocks.iter().find_map(|b| match b {
            ContentBlock::ToolUse { tool_use_id, .. } => tool_use_id.clone(),
            _ => None,
        });
        let id1_res = detail.turns[3].blocks.iter().find_map(|b| match b {
            ContentBlock::ToolResult { tool_use_id, .. } => tool_use_id.clone(),
            _ => None,
        });
        assert!(
            id0.is_some() && id1.is_some() && id0 != id1,
            "fallback tool ids must not collide across turns: {id0:?} vs {id1:?}"
        );
        assert_eq!(id0, id0_res, "ToolUse and ToolResult in turn 0 must share fallback ID");
        assert_eq!(id1, id1_res, "ToolUse and ToolResult in turn 1 must share fallback ID");
    }

    /// Codex review B1 (single-member & multi-member): notification arrival
    /// `f25` inside the journal window must NOT mask an execution start
    /// (`AssistantMessage.f2` or `TurnRunRecord.started_at_ms`) that occurred
    /// AFTER `entry.ended_at_ms` — otherwise the post-window continuation gets
    /// misbound to the journal and can even invert `timestamp > completed_at`.
    #[test]
    fn in_window_arrival_never_masks_post_window_execution_start() {
        // Case 1 (single-member): U0 has no reply; Sim1 arrived at 9_900 ms
        // (inside [1_000..10_000]) but its AssistantMessage started at 10_100 ms.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-b1-single");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("触发后台", None, None, Some(1_784_000_001_000));
            let t0 = put_agent_turn(&mut store, &u0, &[], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_009_900),
            );
            let s1 = put_text_step(&mut store, "窗外启动的续跑。", Some(1_784_000_010_100), None);
            let t1 = put_agent_turn(&mut store, &sim1, &[s1], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-b1-single",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-b1-single",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("触发后台"),
                    started_at_ms: 1_784_000_001_000,
                    ended_at_ms: 1_784_000_010_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-b1-single").unwrap();
            assert_eq!(detail.turns.len(), 2);
            let a1 = &detail.turns[1];
            assert_eq!(a1.timestamp.timestamp_millis(), 1_784_000_010_100);
            assert!(a1.completed_at.is_none(), "must not invert completed_at < timestamp");
            assert!(a1.duration_ms.is_none(), "must not steal primary request duration");
        }

        // Case 2 (multi-member): U0 has A0; Sim1 arrived at 9_900 ms, actual
        // TurnRunRecord ran [10_100..10_182] (after journal closed at 10_000).
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-b1-multi");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("触发后台", None, None, Some(1_784_000_001_000));
            let s0 = put_shell_step(
                &mut store,
                Some("tc-b1"),
                "cmd",
                Some(1_784_000_002_000),
                Some(1_784_000_005_000),
            );
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_009_900),
            );
            let s1 = put_text_step(&mut store, "窗外 run。", None, None);
            let run1 = encode_turn_run(
                TURN_RUN_STATUS_COMPLETED,
                1_784_000_010_100,
                Some(1_784_000_010_182),
            );
            let t1 = put_agent_turn(&mut store, &sim1, &[s1], Some(&run1));

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-b1-multi",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-b1-multi",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("触发后台"),
                    started_at_ms: 1_784_000_001_000,
                    ended_at_ms: 1_784_000_010_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-b1-multi").unwrap();
            assert_eq!(detail.turns.len(), 3);
            assert_eq!(detail.turns[1].duration_ms, Some(9_000));
            assert_eq!(detail.turns[2].timestamp.timestamp_millis(), 1_784_000_010_100);
            assert_eq!(detail.turns[2].duration_ms, Some(82));
        }
    }

    /// Codex review B2: out-of-order continuations, partially overlapping ends,
    /// or clockless middle continuations must abort whole-round journal
    /// allocation rather than handing the entire journal span to a prefix and
    /// double-counting; equal-start continuations partition cleanly.
    #[test]
    fn conflicting_continuations_abort_whole_round_journal_and_equal_starts_partition() {
        // Out-of-order: A0 [102..132], A1 [220..224], A2 [200..206], journal [100..225].
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-b2-ooo");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("构建", None, None, Some(1_784_000_100_000));
            let s0 = put_shell_step(
                &mut store,
                Some("tc-0"),
                "build",
                Some(1_784_000_102_000),
                Some(1_784_000_132_000),
            );
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_220_000),
            );
            let s1 = put_shell_step(
                &mut store,
                Some("tc-1"),
                "late",
                Some(1_784_000_220_000),
                Some(1_784_000_224_000),
            );
            let t1 = put_agent_turn(&mut store, &sim1, &[s1], None);

            let sim2 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_200_000),
            );
            let s2 = put_shell_step(
                &mut store,
                Some("tc-2"),
                "earlier",
                Some(1_784_000_200_000),
                Some(1_784_000_206_000),
            );
            let t2 = put_agent_turn(&mut store, &sim2, &[s2], None);

            let mut state = Vec::new();
            for t in [&t0, &t1, &t2] {
                field_bytes(8, t, &mut state);
            }
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-b2-ooo",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-b2-ooo",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("构建"),
                    started_at_ms: 1_784_000_100_000,
                    ended_at_ms: 1_784_000_225_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-b2-ooo").unwrap();
            assert_eq!(detail.turns.len(), 4);
            // Whole round aborted → native clocks kept (30s + 4s + 6s = 40s, no 131s double-count).
            assert_eq!(detail.turns[1].duration_ms, Some(30_000));
            assert_eq!(detail.turns[2].duration_ms, Some(4_000));
            assert_eq!(detail.turns[3].duration_ms, Some(6_000));
            assert_eq!(
                detail.session_stats.as_ref().map(|s| s.total_duration_ms),
                Some(40_000)
            );
        }

        // Partial overlap (step end past journal end) & clockless continuation both abort.
        for (name, cont_step_start, cont_step_end, cont_f25) in [
            (
                "acp-b2-overlap",
                Some(1_784_000_220_000),
                Some(1_784_000_235_000),
                Some(1_784_000_220_000),
            ),
            ("acp-b2-clockless", None, None, None),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join(name);
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("构建", None, None, Some(1_784_000_100_000));
            let s0 = put_shell_step(
                &mut store,
                Some("tc-0"),
                "build",
                Some(1_784_000_102_000),
                Some(1_784_000_132_000),
            );
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                cont_f25,
            );
            let s1 = put_text_step(&mut store, "续跑", cont_step_start, cont_step_end);
            let t1 = put_agent_turn(&mut store, &sim1, &[s1], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": name,
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                name,
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("构建"),
                    started_at_ms: 1_784_000_100_000,
                    ended_at_ms: 1_784_000_225_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation(name).unwrap();
            assert_eq!(detail.turns[1].duration_ms, Some(30_000), "{name} must keep native A0");
        }

        // Equal-start continuations (both at 200s inside [100..225]) partition without error.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-b2-eq");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("构建", None, None, Some(1_784_000_100_000));
            let s0 = put_text_step(&mut store, "已转后台", None, None);
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_200_000),
            );
            let s1 = put_text_step(&mut store, "续跑1", None, None);
            let t1 = put_agent_turn(&mut store, &sim1, &[s1], None);

            let sim2 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_200_000),
            );
            let s2 = put_text_step(&mut store, "续跑2", None, None);
            let t2 = put_agent_turn(&mut store, &sim2, &[s2], None);

            let mut state = Vec::new();
            for t in [&t0, &t1, &t2] {
                field_bytes(8, t, &mut state);
            }
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-b2-eq",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-b2-eq",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("构建"),
                    started_at_ms: 1_784_000_100_000,
                    ended_at_ms: 1_784_000_225_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-b2-eq").unwrap();
            assert_eq!(detail.turns[1].duration_ms, Some(100_000));
            assert_eq!(detail.turns[2].duration_ms, None);
            assert_eq!(detail.turns[3].duration_ms, Some(25_000));
            assert_eq!(
                detail.session_stats.as_ref().map(|s| s.total_duration_ms),
                Some(125_000)
            );
        }
    }

    /// Codex review M1: non-terminal `RUNNING` run start (200s) must not mix
    /// with an earlier step span (110s..112s) to create `timestamp > completed_at`,
    /// and a degenerate zero-span journal `[150, 150]` must not erase the 2 s duration.
    #[test]
    fn non_terminal_run_never_mixes_with_step_clock_or_yields_to_zero_span_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let session_dir = tmp.path().join("acp-sessions").join("acp-m1-mix");
        std::fs::create_dir_all(&session_dir).unwrap();
        let mut store = StoreBuilder::create(&session_dir.join("store.db"));

        let u0 = encode_user_msg_with_meta("测试混用", None, None, None);
        let s0 = put_text_step(
            &mut store,
            "回复正文",
            Some(1_784_000_110_000),
            Some(1_784_000_112_000),
        );
        let running = encode_turn_run(1, 1_784_000_200_000, None);
        let t0 = put_agent_turn(&mut store, &u0, &[s0], Some(&running));

        let mut state = Vec::new();
        field_bytes(8, &t0, &mut state);
        let root_id = store.put_blob(&state);
        store.put_meta(&serde_json::json!({
            "agentId": "acp-m1-mix",
            "latestRootBlobId": hex_encode(&root_id),
            "createdAt": 1_784_000_000_000_u64,
        }));

        crate::turn_timings::append_turn_timing_in(
            &tmp.path().join("turn-timings"),
            crate::turn_timings::CURSOR_JOURNAL_AGENT,
            "acp-m1-mix",
            &crate::turn_timings::TurnTiming {
                v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                ord: 1,
                conn: "conn-1".into(),
                prompt_sha: crate::turn_timings::prompt_hash("测试混用"),
                started_at_ms: 1_784_000_150_000,
                ended_at_ms: 1_784_000_150_000,
            },
        );

        let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
        let detail = parser.get_conversation("acp-m1-mix").unwrap();
        let a0 = &detail.turns[1];
        assert_eq!(a0.timestamp.timestamp_millis(), 1_784_000_110_000);
        assert_eq!(
            a0.completed_at.map(|t| t.timestamp_millis()),
            Some(1_784_000_112_000)
        );
        assert_eq!(a0.duration_ms, Some(2_000));
    }

    /// Codex review M2: under the production `sanitized(CursorParser)` wrapper,
    /// leading internal-frame-only prompts (and image + internal-frame prompts)
    /// must agree between `list_conversations` and `get_conversation` on both
    /// `message_count` and fallback `title`.
    #[test]
    fn sanitized_summary_and_detail_agree_with_internal_frame_only_leading_turns() {
        use crate::acp::agent_mentions::render_assistant_brief;

        let brief_only = render_assistant_brief("Reviewer", "Check diffs carefully.").unwrap();

        // Case 1: U0 is frame-only (no image) → dropped by RouteSanitized; U1 is real prompt.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-m2-frame");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta(&brief_only, None, None, None);
            let a0 = put_text_step(&mut store, "收到指示。", None, None);
            let t0 = put_agent_turn(&mut store, &u0, &[a0], None);

            let u1 = encode_user_msg_with_meta("真正的提问", None, None, None);
            let a1 = put_text_step(&mut store, "回答。", None, None);
            let t1 = put_agent_turn(&mut store, &u1, &[a1], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-m2-frame",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            let parser = crate::parsers::sanitized(CursorParser::with_base_dir(
                tmp.path().join("chats"),
            ));
            let list = parser.list_conversations().unwrap();
            let detail = parser.get_conversation("acp-m2-frame").unwrap();
            assert_eq!(list[0].message_count, 3);
            assert_eq!(detail.summary.message_count, 3);
            assert_eq!(detail.turns.len(), 3);
            assert_eq!(list[0].title.as_deref(), Some("真正的提问"));
            assert_eq!(detail.summary.title.as_deref(), Some("真正的提问"));
        }

        // Case 2: U0 is image + frame-only → kept for image (count=4), title advances to U1.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-m2-img-frame");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let png_id = store.put_blob(b"\x89PNG\r\n\x1a\nimg");
            let mut img = Vec::new();
            field_bytes(1, &png_id, &mut img);
            field_str(7, "image/png", &mut img);
            let mut att = Vec::new();
            field_bytes(1, &img, &mut att);
            let mut u0 = encode_user_msg_with_meta(&brief_only, None, None, None);
            field_bytes(3, &att, &mut u0);
            let a0 = put_text_step(&mut store, "已看图。", None, None);
            let t0 = put_agent_turn(&mut store, &u0, &[a0], None);

            let u1 = encode_user_msg_with_meta("继续分析", None, None, None);
            let a1 = put_text_step(&mut store, "好的。", None, None);
            let t1 = put_agent_turn(&mut store, &u1, &[a1], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-m2-img-frame",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            let parser = crate::parsers::sanitized(CursorParser::with_base_dir(
                tmp.path().join("chats"),
            ));
            let list = parser.list_conversations().unwrap();
            let detail = parser.get_conversation("acp-m2-img-frame").unwrap();
            assert_eq!(list[0].message_count, 4);
            assert_eq!(detail.summary.message_count, 4);
            assert_eq!(detail.turns.len(), 4);
            assert_eq!(list[0].title.as_deref(), Some("继续分析"));
            assert_eq!(detail.summary.title.as_deref(), Some("继续分析"));
        }
    }

    /// Codex review m1, m2, m3:
    /// - Visible non-background simulated turns (e.g. `PLAN_EXECUTION`) stay
    ///   rendered as bubbles yet are skipped for title selection and journal slots;
    /// - Corrupted non-BLOB and empty-BLOB image rows never overcount in summary;
    /// - `f1003` microseconds fallback, `f25` precedence over `f1003`, missing
    ///   `f5` with `f9=3` stays visible, non-XML with `f5=true, f9=3` hides,
    ///   and `FAILED`/`INTERRUPTED`/reversed `TurnRunRecord` decode cleanly.
    #[test]
    fn simulated_title_exclusion_corrupted_images_and_clock_field_edge_cases() {
        // m1: PLAN_EXECUTION visible as bubble, skipped for title & journal.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-m1-sim-title");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("Execute the plan", Some(true), Some(1), None);
            let a0 = put_text_step(&mut store, "按计划执行中。", None, None);
            let t0 = put_agent_turn(&mut store, &u0, &[a0], None);

            let u1 = encode_user_msg_with_meta("真实用户问题", None, None, None);
            let a1 = put_text_step(&mut store, "解答。", None, None);
            let t1 = put_agent_turn(&mut store, &u1, &[a1], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-m1-sim-title",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let list = parser.list_conversations().unwrap();
            let detail = parser.get_conversation("acp-m1-sim-title").unwrap();
            assert_eq!(list[0].title.as_deref(), Some("真实用户问题"));
            assert_eq!(detail.summary.title.as_deref(), Some("真实用户问题"));
            assert_eq!(detail.turns.len(), 4, "PLAN_EXECUTION bubble remains visible");
        }

        // m2: Non-BLOB SQLite cell (integer 1234) and empty BLOB must not count as images.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-m2-bad-img");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let int_blob_id = [0xaa, 0x01];
            store
                .conn
                .execute(
                    "INSERT INTO blobs (id, data) VALUES (?1, 1234)",
                    [hex_encode(&int_blob_id)],
                )
                .unwrap();
            let empty_blob_id = store.put_blob(&[]);

            let mk_att = |id: &[u8]| {
                let mut img = Vec::new();
                field_bytes(1, id, &mut img);
                field_str(7, "image/png", &mut img);
                let mut att = Vec::new();
                field_bytes(1, &img, &mut att);
                att
            };
            let mut u0 = Vec::new();
            field_bytes(3, &mk_att(&int_blob_id), &mut u0);
            field_bytes(3, &mk_att(&empty_blob_id), &mut u0);
            let a0 = put_text_step(&mut store, "没有有效图片。", None, None);
            let t0 = put_agent_turn(&mut store, &u0, &[a0], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-m2-bad-img",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let list = parser.list_conversations().unwrap();
            let detail = parser.get_conversation("acp-m2-bad-img").unwrap();
            assert_eq!(list[0].message_count, 1);
            assert_eq!(detail.summary.message_count, 1);
            assert_eq!(detail.turns.len(), 1);
        }

        // m3: f1003 microsecond conversion, f25 precedence, missing f5 with f9=3,
        // non-XML with f5=true & f9=3, FAILED/INTERRUPTED/reversed TurnRunRecord.
        {
            let mut only_us = Vec::new();
            field_varint(1003, 1_784_000_123_456_789, &mut only_us);
            assert_eq!(
                decode_user_meta(&only_us).started_at_ms,
                Some(1_784_000_123_456)
            );

            let mut both_ms_and_us = Vec::new();
            field_varint(25, 1_784_000_999_000, &mut both_ms_and_us);
            field_varint(1003, 1_784_000_111_000_000, &mut both_ms_and_us);
            assert_eq!(
                decode_user_meta(&both_ms_and_us).started_at_ms,
                Some(1_784_000_999_000)
            );

            // Missing f5 with f9=3 stays visible; plain prose with f5=true & f9=3 hides.
            let missing_f5 = encode_user_msg_with_meta("plain", None, Some(3), None);
            assert_eq!(
                classify_user_message(&decode_user_meta(&missing_f5)),
                CursorTurnKind::UserPrompt
            );
            let non_xml_bg = encode_user_msg_with_meta(
                "not xml at all",
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                None,
            );
            assert_eq!(
                classify_user_message(&decode_user_meta(&non_xml_bg)),
                CursorTurnKind::BackgroundCompletion
            );

            // TurnRunRecord: FAILED (3), INTERRUPTED (4), and reversed span.
            let wrap_run = |run: &[u8]| {
                let mut turn = Vec::new();
                field_bytes(17, run, &mut turn);
                decode_turn_run(&turn)
            };
            let failed = wrap_run(&encode_turn_run(
                TURN_RUN_STATUS_FAILED,
                1_784_000_010_000,
                Some(1_784_000_012_500),
            ));
            assert_eq!(
                failed.span,
                Some(TimeSpan {
                    start_ms: 1_784_000_010_000,
                    end_ms: 1_784_000_012_500,
                })
            );
            let interrupted = wrap_run(&encode_turn_run(
                TURN_RUN_STATUS_INTERRUPTED,
                1_784_000_020_000,
                Some(1_784_000_021_000),
            ));
            assert_eq!(
                interrupted.span,
                Some(TimeSpan {
                    start_ms: 1_784_000_020_000,
                    end_ms: 1_784_000_021_000,
                })
            );
            let reversed = wrap_run(&encode_turn_run(
                TURN_RUN_STATUS_COMPLETED,
                1_784_000_030_000,
                Some(1_784_000_025_000),
            ));
            assert_eq!(reversed.started_at_ms, Some(1_784_000_030_000));
            assert!(reversed.span.is_none(), "reversed run must not yield a span");
        }
    }

    /// Codex Round-2 Major 1 (B1 residual): a later start-only step after
    /// `entry.ended_at_ms` (single-member or multi-member) and a single
    /// inverted step (`start > end`) must NOT inherit the journal span.
    #[test]
    fn cross_window_start_only_and_inverted_steps_never_inherit_journal() {
        // Case 1 (single-member): U0 has no reply; continuation arrived at 9_000,
        // Thinking ran [9_200..9_500], AssistantMessage started at 10_100 (no end),
        // journal [1_000..10_000].
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-r2-m1-single");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("触发", None, None, Some(1_784_000_001_000));
            let t0 = put_agent_turn(&mut store, &u0, &[], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_009_000),
            );
            let s1_think = put_thinking_step(
                &mut store,
                "先分析",
                Some(1_784_000_009_200),
                Some(1_784_000_009_500),
            );
            let s1_text = put_text_step(&mut store, "窗外输出", Some(1_784_000_010_100), None);
            let t1 = put_agent_turn(&mut store, &sim1, &[s1_think, s1_text], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-r2-m1-single",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-r2-m1-single",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("触发"),
                    started_at_ms: 1_784_000_001_000,
                    ended_at_ms: 1_784_000_010_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-r2-m1-single").unwrap();
            assert_eq!(detail.turns.len(), 2);
            let a1 = &detail.turns[1];
            // Its own step clock, not the 9_000 ms journal span.
            assert_eq!(a1.timestamp.timestamp_millis(), 1_784_000_009_200);
            assert_eq!(
                a1.completed_at.map(|t| t.timestamp_millis()),
                Some(1_784_000_010_100)
            );
            assert_eq!(a1.duration_ms, Some(900));
        }

        // Case 2 (multi-member): primary A0 [2_000..5_000] + cross-window continuation
        // must abort the whole round so A0 keeps native 3_000 ms (no full 9_000 ms).
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-r2-m1-multi");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("触发", None, None, Some(1_784_000_001_000));
            let s0 = put_shell_step(
                &mut store,
                Some("tc-r2"),
                "cmd",
                Some(1_784_000_002_000),
                Some(1_784_000_005_000),
            );
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_009_000),
            );
            let s1_think = put_thinking_step(
                &mut store,
                "分析",
                Some(1_784_000_009_200),
                Some(1_784_000_009_500),
            );
            let s1_text = put_text_step(&mut store, "窗外正文", Some(1_784_000_010_100), None);
            let t1 = put_agent_turn(&mut store, &sim1, &[s1_think, s1_text], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-r2-m1-multi",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-r2-m1-multi",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("触发"),
                    started_at_ms: 1_784_000_001_000,
                    ended_at_ms: 1_784_000_010_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-r2-m1-multi").unwrap();
            assert_eq!(detail.turns.len(), 3);
            assert_eq!(detail.turns[1].duration_ms, Some(3_000));
            assert_eq!(detail.turns[2].duration_ms, Some(900));
        }

        // Case 3 (inverted step): f2 = 10_100, f3 = 9_950 with f25 = 9_000, journal [1_000..10_000].
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-r2-m1-inv");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("触发", None, None, Some(1_784_000_001_000));
            let t0 = put_agent_turn(&mut store, &u0, &[], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_009_000),
            );
            let s1_inv = put_text_step(
                &mut store,
                "反向时间步",
                Some(1_784_000_010_100),
                Some(1_784_000_009_950),
            );
            let t1 = put_agent_turn(&mut store, &sim1, &[s1_inv], None);

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-r2-m1-inv",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-r2-m1-inv",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("触发"),
                    started_at_ms: 1_784_000_001_000,
                    ended_at_ms: 1_784_000_010_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-r2-m1-inv").unwrap();
            assert_eq!(detail.turns.len(), 2);
            assert!(detail.turns[1].duration_ms.is_none());
            assert!(detail.turns[1].completed_at.is_none());
        }
    }

    /// Codex Round-2 Major 2 (B2 residual): monotonic arrival timestamps
    /// (`f25 = 190s`, then `200s`) must NOT mask reversed actual execution
    /// starts (`220s`, then `200s`) or a segment that ends before a member
    /// actually began executing — both abort whole-round journal allocation.
    #[test]
    fn arrival_order_never_masks_reversed_execution_or_out_of_segment_start() {
        for (name, a2_start, a2_end, expected_total) in [
            // Reversed execution: A1 [220..224], A2 [200..206] with f25 190 < 200.
            (
                "acp-r2-m2-rev",
                1_784_000_200_000_u64,
                1_784_000_206_000_u64,
                40_000_u64,
            ),
            // Monotonic execution [220..224] -> [221..224], but A1's segment
            // [190..200] would close before A1 started at 220.
            (
                "acp-r2-m2-seg",
                1_784_000_221_000_u64,
                1_784_000_224_000_u64,
                37_000_u64,
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join(name);
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("构建", None, None, Some(1_784_000_100_000));
            let s0 = put_shell_step(
                &mut store,
                Some("tc-0"),
                "build",
                Some(1_784_000_102_000),
                Some(1_784_000_132_000),
            );
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_190_000),
            );
            let s1 = put_shell_step(
                &mut store,
                Some("tc-1"),
                "late-exec",
                Some(1_784_000_220_000),
                Some(1_784_000_224_000),
            );
            let t1 = put_agent_turn(&mut store, &sim1, &[s1], None);

            let sim2 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_200_000),
            );
            let s2 = put_shell_step(&mut store, Some("tc-2"), "next", Some(a2_start), Some(a2_end));
            let t2 = put_agent_turn(&mut store, &sim2, &[s2], None);

            let mut state = Vec::new();
            for t in [&t0, &t1, &t2] {
                field_bytes(8, t, &mut state);
            }
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": name,
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                name,
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("构建"),
                    started_at_ms: 1_784_000_100_000,
                    ended_at_ms: 1_784_000_225_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation(name).unwrap();
            assert_eq!(detail.turns.len(), 4);
            assert_eq!(detail.turns[1].duration_ms, Some(30_000), "{name} A0");
            assert_eq!(detail.turns[2].duration_ms, Some(4_000), "{name} A1");
            assert_eq!(
                detail.turns[3].duration_ms,
                Some(a2_end - a2_start),
                "{name} A2"
            );
            assert_eq!(
                detail.session_stats.as_ref().map(|s| s.total_duration_ms),
                Some(expected_total),
                "{name} total"
            );
        }
    }

    /// Codex Round-2 Minor 1 & Minor 2:
    /// - Without `f25`/`f1003` or journal, a terminal `TurnRunRecord` [100..110]
    ///   with a later step [105..108] keeps `user.timestamp <= assistant.timestamp`.
    /// - A visible simulated turn (`PLAN_EXECUTION`) between two real user
    ///   prompts does NOT consume a timing-journal slot.
    #[test]
    fn user_timestamp_matches_run_clock_and_simulated_turn_skips_journal_slot() {
        // Minor 1: terminal run [100..110] + step [105..108], no f25.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-r2-minor1");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("无到达戳", None, None, None);
            let s0 = put_text_step(
                &mut store,
                "回复",
                Some(1_784_000_105_000),
                Some(1_784_000_108_000),
            );
            let run0 = encode_turn_run(
                TURN_RUN_STATUS_COMPLETED,
                1_784_000_100_000,
                Some(1_784_000_110_000),
            );
            let t0 = put_agent_turn(&mut store, &u0, &[s0], Some(&run0));

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-r2-minor1",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-r2-minor1").unwrap();
            assert_eq!(detail.turns[0].timestamp.timestamp_millis(), 1_784_000_100_000);
            assert_eq!(detail.turns[1].timestamp.timestamp_millis(), 1_784_000_100_000);
            assert_eq!(detail.turns[1].duration_ms, Some(10_000));
        }

        // Minor 2: Real U0 -> Simulated PLAN_EXECUTION -> Real U1 with 2 journal lines.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-r2-minor2");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("第一题", None, None, None);
            let a0 = put_text_step(&mut store, "答一", None, None);
            let t0 = put_agent_turn(&mut store, &u0, &[a0], None);

            let sim = encode_user_msg_with_meta("Execute the plan", Some(true), Some(1), None);
            let a_sim = put_text_step(&mut store, "执行计划", None, None);
            let t_sim = put_agent_turn(&mut store, &sim, &[a_sim], None);

            let u1 = encode_user_msg_with_meta("第二题", None, None, None);
            let a1 = put_text_step(&mut store, "答二", None, None);
            let t1 = put_agent_turn(&mut store, &u1, &[a1], None);

            let mut state = Vec::new();
            for t in [&t0, &t_sim, &t1] {
                field_bytes(8, t, &mut state);
            }
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-r2-minor2",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            let timings_root = tmp.path().join("turn-timings");
            for (ord, prompt, start, end) in [
                (1_u64, "第一题", 1_784_000_100_000_u64, 1_784_000_110_000_u64),
                (2_u64, "第二题", 1_784_000_200_000_u64, 1_784_000_225_000_u64),
            ] {
                crate::turn_timings::append_turn_timing_in(
                    &timings_root,
                    crate::turn_timings::CURSOR_JOURNAL_AGENT,
                    "acp-r2-minor2",
                    &crate::turn_timings::TurnTiming {
                        v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                        ord,
                        conn: "conn-1".into(),
                        prompt_sha: crate::turn_timings::prompt_hash(prompt),
                        started_at_ms: start,
                        ended_at_ms: end,
                    },
                );
            }

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-r2-minor2").unwrap();
            assert_eq!(detail.turns.len(), 6);
            assert_eq!(detail.turns[1].duration_ms, Some(10_000), "U0 gets ord 1");
            assert_eq!(
                detail.turns[3].duration_ms, None,
                "simulated PLAN_EXECUTION must not consume a journal slot"
            );
            assert_eq!(detail.turns[5].duration_ms, Some(25_000), "U1 gets ord 2");
        }
    }

    /// Codex Round-3 mixed-clock residuals:
    /// 1) A post-window terminal `TurnRunRecord` paired with an in-window step
    ///    on the same continuation straddles `j_end` and must abort whole-round
    ///    journal allocation rather than returning `AfterWindow`.
    /// 2) A terminal `TurnRunRecord` starting inside `[seg_start, seg_end]`
    ///    must not mask an earlier step whose start lies before `seg_start`.
    #[test]
    fn mixed_run_and_step_clocks_catch_straddling_and_earlier_step_conflicts() {
        // Case 1: Journal [1_000..10_000], A0 [2_000..5_000], continuation has
        // in-window step [9_500..9_600] + post-window terminal run [10_100..10_182].
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-r3-straddle");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("触发", None, None, Some(1_784_000_001_000));
            let s0 = put_shell_step(
                &mut store,
                Some("tc-r3-0"),
                "cmd",
                Some(1_784_000_002_000),
                Some(1_784_000_005_000),
            );
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_009_000),
            );
            let s1 = put_thinking_step(
                &mut store,
                "窗内步骤",
                Some(1_784_000_009_500),
                Some(1_784_000_009_600),
            );
            let run1 = encode_turn_run(
                TURN_RUN_STATUS_COMPLETED,
                1_784_000_010_100,
                Some(1_784_000_010_182),
            );
            let t1 = put_agent_turn(&mut store, &sim1, &[s1], Some(&run1));

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-r3-straddle",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-r3-straddle",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("触发"),
                    started_at_ms: 1_784_000_001_000,
                    ended_at_ms: 1_784_000_010_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-r3-straddle").unwrap();
            assert_eq!(detail.turns.len(), 3);
            assert_eq!(
                detail.turns[1].duration_ms,
                Some(3_000),
                "primary must not inherit full 9s journal when continuation straddles j_end"
            );
            assert_eq!(detail.turns[2].duration_ms, Some(82));
        }

        // Case 2: Journal [100..225], A0 [102..132], A1 has f25 = 200,
        // run [205..222], and steps [190..191] + [208..213] → step 190 falls
        // before A1's segment [200..225], aborting whole-round journal split.
        {
            let tmp = tempfile::tempdir().unwrap();
            let session_dir = tmp.path().join("acp-sessions").join("acp-r3-early-step");
            std::fs::create_dir_all(&session_dir).unwrap();
            let mut store = StoreBuilder::create(&session_dir.join("store.db"));

            let u0 = encode_user_msg_with_meta("构建", None, None, Some(1_784_000_100_000));
            let s0 = put_shell_step(
                &mut store,
                Some("tc-r3-a0"),
                "build",
                Some(1_784_000_102_000),
                Some(1_784_000_132_000),
            );
            let t0 = put_agent_turn(&mut store, &u0, &[s0], None);

            let sim1 = encode_user_msg_with_meta(
                SAMPLE_BG_NOTIFICATION_XML,
                Some(true),
                Some(SIMULATED_REASON_BACKGROUND_TASK_COMPLETION),
                Some(1_784_000_200_000),
            );
            let s1_early = put_thinking_step(
                &mut store,
                "越段早步",
                Some(1_784_000_190_000),
                Some(1_784_000_191_000),
            );
            let s1_late = put_text_step(
                &mut store,
                "回复",
                Some(1_784_000_208_000),
                Some(1_784_000_213_000),
            );
            let run1 = encode_turn_run(
                TURN_RUN_STATUS_COMPLETED,
                1_784_000_205_000,
                Some(1_784_000_222_000),
            );
            let t1 = put_agent_turn(&mut store, &sim1, &[s1_early, s1_late], Some(&run1));

            let mut state = Vec::new();
            field_bytes(8, &t0, &mut state);
            field_bytes(8, &t1, &mut state);
            let root_id = store.put_blob(&state);
            store.put_meta(&serde_json::json!({
                "agentId": "acp-r3-early-step",
                "latestRootBlobId": hex_encode(&root_id),
                "createdAt": 1_784_000_000_000_u64,
            }));

            crate::turn_timings::append_turn_timing_in(
                &tmp.path().join("turn-timings"),
                crate::turn_timings::CURSOR_JOURNAL_AGENT,
                "acp-r3-early-step",
                &crate::turn_timings::TurnTiming {
                    v: crate::turn_timings::TURN_TIMING_SCHEMA_VERSION,
                    ord: 1,
                    conn: "conn-1".into(),
                    prompt_sha: crate::turn_timings::prompt_hash("构建"),
                    started_at_ms: 1_784_000_100_000,
                    ended_at_ms: 1_784_000_225_000,
                },
            );

            let parser = CursorParser::with_base_dir(tmp.path().join("chats"));
            let detail = parser.get_conversation("acp-r3-early-step").unwrap();
            assert_eq!(detail.turns.len(), 3);
            assert_eq!(detail.turns[1].duration_ms, Some(30_000));
            assert_eq!(detail.turns[2].duration_ms, Some(17_000));
            assert_eq!(
                detail.session_stats.as_ref().map(|s| s.total_duration_ms),
                Some(47_000)
            );
        }
    }
}
