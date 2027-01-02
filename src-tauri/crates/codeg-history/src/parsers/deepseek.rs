use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{AgentEvent, Failure, FailureClass, StopReason};
use serde_json::Value;

use super::acp_native::{agent_turn_opener, message_from_turn, KnownTurns};
use crate::history_events::{self, NativeIds};
use crate::models::{
    AgentType, ContentBlock, ConversationDetail, ConversationSummary, MessageTurn, TurnRole,
    TurnUsage,
};
use crate::parsers::expand_home_prefix;
use crate::parsers::{
    add_unplaced_usage_to_total, add_usage_to_turn_current_at, backfill_turn_durations,
    compute_session_stats, folder_name_from_path, infer_context_window_max_tokens,
    merge_context_window_stats, relocate_orphaned_tool_results, resolve_patch_line_numbers,
    structurize_read_tool_output, title_from_user_text, truncate_str, AgentEnv, AgentParser,
    ParseError,
};

/// Resolve the DeepSeek Harness home the way `@deepseek-ai/dsh-home-paths`'
/// `resolveDshHome` does: `DSH_HOME` wins, else `~/.dsh`.
///
/// Two details are upstream's, not conveniences: a WHITESPACE-only `DSH_HOME`
/// counts as unset (`fromEnv.trim().length > 0`), so a blank override never
/// resolves the home to a whitespace path; and a leading `~` is expanded
/// (`expandHomePath`) before use. The value itself is otherwise passed through
/// untrimmed, again like upstream. Upstream additionally absolutizes a
/// relative value against the harness process's cwd — deliberately NOT
/// mirrored, because that cwd is the session workspace, not codeg's, so
/// resolving it here would name a directory the agent never uses.
fn resolve_dsh_home_from(dsh_home_env: Option<OsString>, home_dir: Option<PathBuf>) -> PathBuf {
    dsh_home_env
        .filter(|value| !value.to_string_lossy().trim().is_empty())
        .map(|value| expand_home_prefix(&value.to_string_lossy(), home_dir.as_ref()))
        .unwrap_or_else(|| home_dir.unwrap_or_default().join(".dsh"))
}

/// The DeepSeek Harness home (`DSH_HOME`, default `~/.dsh`) — the root of the
/// skills store, the credentials document, and (unless relocated) the session
/// logs.
pub fn resolve_dsh_home_dir() -> PathBuf {
    resolve_dsh_home_dir_for_env(&AgentEnv::inherited())
}

/// [`resolve_dsh_home_dir`] for the harness launched with `env`.
pub fn resolve_dsh_home_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_dsh_home_from(env.var_os("DSH_HOME"), dirs::home_dir())
}

/// Resolve the shared cross-agent home the way `dsh-skill-filesystem` does:
/// `DSH_AGENTS_HOME` wins, else `~/.agents`. Its `skills/` subdirectory is the
/// same store Codex, pi, Cursor and OpenCode read, so a skill linked there is
/// visible to DeepSeek too.
pub fn resolve_dsh_agents_home_dir() -> PathBuf {
    resolve_dsh_agents_home_from(std::env::var_os("DSH_AGENTS_HOME"), dirs::home_dir())
}

fn resolve_dsh_agents_home_from(
    agents_home_env: Option<OsString>,
    home_dir: Option<PathBuf>,
) -> PathBuf {
    agents_home_env
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.unwrap_or_default().join(".agents"))
}

/// Resolve the session-log root the way deepseek-acp's `sessionsRoot` does:
/// `DEEPSEEK_ACP_SESSIONS_ROOT` wins, else `$DSH_HOME/sessions`, else
/// `~/.dsh/sessions`.
pub fn resolve_deepseek_sessions_root() -> PathBuf {
    resolve_deepseek_sessions_root_for_env(&AgentEnv::inherited())
}

/// [`resolve_deepseek_sessions_root`] for the harness launched with `env`.
pub fn resolve_deepseek_sessions_root_for_env(env: &AgentEnv) -> PathBuf {
    resolve_deepseek_sessions_root_from(
        env.var_os("DEEPSEEK_ACP_SESSIONS_ROOT"),
        env.var_os("DSH_HOME"),
        dirs::home_dir(),
    )
}

fn resolve_deepseek_sessions_root_from(
    sessions_env: Option<OsString>,
    dsh_home_env: Option<OsString>,
    home_dir: Option<PathBuf>,
) -> PathBuf {
    sessions_env
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_dsh_home_from(dsh_home_env, home_dir).join("sessions"))
}

/// Resolve the image attachment store the way `dsh-attachment-local` does:
/// always `$DSH_HOME/attachments/v1`, with no override of its own.
///
/// Deliberately NOT derived from the sessions root:
/// `DEEPSEEK_ACP_SESSIONS_ROOT` relocates the logs alone, so a deployment that
/// uses it keeps its attachments under `$DSH_HOME` all the same.
pub fn resolve_deepseek_attachments_root() -> PathBuf {
    resolve_deepseek_attachments_root_for_env(&AgentEnv::inherited())
}

/// [`resolve_deepseek_attachments_root`] for the harness launched with `env`.
pub fn resolve_deepseek_attachments_root_for_env(env: &AgentEnv) -> PathBuf {
    resolve_dsh_home_dir_for_env(env)
        .join("attachments")
        .join("v1")
}

/// DeepSeek Harness (driven through the `deepseek-acp` editor bridge) persists
/// each session as an **append-only event log**:
///
/// ```text
/// $DSH_HOME/sessions/                  (default ~/.dsh/sessions; whole root
/// └── <munged cwd>/                     relocatable via DEEPSEEK_ACP_SESSIONS_ROOT)
///     └── <session uuid>/
///         ├── session.jsonl.zstd       # generation 0 (deepseek-acp <= 0.8.0)
///         ├── session.v3.jsonl.zstd    # generation 3 (deepseek-acp 0.9.0)
///         └── session.v4.jsonl.zstd    # generation 4 (deepseek-acp >= 0.10.0)
/// ```
///
/// Since 0.9.0 the log is **generation-addressed**: generation 0 keeps the
/// original suffix-only name, every later one carries a lowercase `.vN`
/// component, and the numerically highest canonical generation is the live
/// one. A migration publishes its successor beside the predecessor rather than
/// replacing it, so BOTH names can sit in one directory — see
/// [`resolve_generation_log_path`], which is the only thing here that knows the
/// naming. A `compression: "none"` deployment writes the same names without the
/// `.zstd` suffix.
///
/// The `.zstd` file is a sequence of complete Zstandard frames (one appended
/// per write batch); a standard streaming decode walks them all. Each line is
/// `{type, seq, time, data}` (`time` in epoch ms). The first line is the
/// session header (`type: "session"`, carrying `id` / `createdAt` / `cwd` /
/// `delegationDepth`). Content comes from:
///
/// - `user/message` — `data.source.kind` separates a real human prompt
///   (`"user"`) from plugin-injected runtime context (`"plugin"` through v3;
///   v4 names the producer instead — `runtime-context`, `skill-catalog`,
///   `plan-mode`, `compact-checkpoint`, … — and every kind but `"user"` is
///   skipped). Since 0.6.0 its `content[]` may hold `image` blocks alongside
///   the text; a compaction's replacement message rides the same skip
///   (`{kind: "plugin", plugin: "compact"}` in v3, `compact-checkpoint` in
///   v4), so the summary text never shows up as something the user said.
/// - `assistant/message` — the ASSEMBLED assistant message for one step
///   (`content[]` of `text` / `reasoning` / `tool-call {id, name, arguments}`
///   blocks) plus that step's `usage` (`inputTokens` / `outputTokens` /
///   `cacheReadTokens` / `cacheWriteTokens` / `reasoningTokens`; the last
///   three are optional in every format generation). Through 0.8.0 the raw
///   stream duplicated it as `assistant/chunk` / `*-chunks` ROWS; 0.9.0
///   stopped persisting those and moved the compacted stream into this event's
///   own `stream` field, which is read as part of the event rather than as a
///   row.
///   Either way only `message.content` is read — see the skip below.
/// - `tool/result` — the paired result. Released v3 (and older) wraps it in a
///   `tool-result` content block (`toolCallId` / `content[]` / `isError`);
///   session-format v4 (DSH 0.2.x) lifts it to a first-class `role: "tool"`
///   message carrying those three fields on the message itself, with no
///   wrapper. Both shapes are read.
/// - `turn/start` / `turn/end` — authoritative turn boundaries; `turn/end`
///   carries the end reason (`completed` / `aborted` / `error` / …) and its
///   `time` is the turn's completion clock. A turn missing its `turn/end`
///   (killed mid-flight) keeps honest `None` clocks.
/// - `request/header` — per-request `config.model`; `request/context` — the
///   advertised `contextWindow`; `session/title` — the running title
///   (last one wins).
/// - `compaction/start` → `compaction/summary` → `compaction/end` (0.6.0) —
///   one context compaction, rendered as the shared context-compaction marker.
///
/// Session-format v4 (DSH 0.2.x) keeps the event envelope and every other
/// record shape this parser consumes, including the step `usage` object; the
/// difference it does introduce is the first-class tool result handled above.
///
/// Images (0.6.0): an `image` content block carries only an
/// `ImageAttachmentRef`; the bytes live in the content-addressed store at
/// `$DSH_HOME/attachments/v1/objects/<xx>/<sha256>`. The detail path inlines
/// them, the list path does not — see [`attachment_image_block`].
///
/// Usage semantics: per-step records are SUMMED into the turn (mirroring the
/// Kimi parser); the context-window occupancy is the LATEST step's input side
/// (`inputTokens + cacheReadTokens`) — never the per-turn sum, which re-counts
/// the cached prefix once per step.
pub struct DeepSeekParser {
    base_dir: PathBuf,
    /// Root of the content-addressed attachment store (`$DSH_HOME/attachments/
    /// v1`), where the pixels behind an `image` content block live. Resolved
    /// separately from `base_dir`: `DEEPSEEK_ACP_SESSIONS_ROOT` moves the logs
    /// without moving the store.
    attachments_root: PathBuf,
}

impl DeepSeekParser {
    pub fn new() -> Self {
        Self::for_env(&AgentEnv::inherited())
    }

    /// The history of the harness launched with `env`.
    pub fn for_env(env: &AgentEnv) -> Self {
        Self {
            base_dir: resolve_deepseek_sessions_root_for_env(env),
            attachments_root: resolve_deepseek_attachments_root_for_env(env),
        }
    }

    /// Construct a parser pointed at an explicit sessions directory (test
    /// fixtures).
    ///
    /// The attachment store is placed at `<base_dir>/attachments/v1` rather
    /// than resolved from the environment: a fixture that stages no image bytes
    /// must not fall through to the developer's real `~/.dsh/attachments`. The
    /// real layout puts the two beside each other under `$DSH_HOME` instead,
    /// which is why production resolves them separately — the sessions root is
    /// independently relocatable via `DEEPSEEK_ACP_SESSIONS_ROOT`.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn with_base_dir(base_dir: PathBuf) -> Self {
        let attachments_root = base_dir.join("attachments").join("v1");
        Self {
            base_dir,
            attachments_root,
        }
    }

    fn build_summary(&self, session_dir: &Path, session_id: &str) -> Option<ConversationSummary> {
        // No attachment root: a summary renders no blocks, so inlining image
        // bytes here would read (and base64) every attachment in every listed
        // session for a payload nobody looks at.
        let parsed = parse_session_log(session_dir, None)?;
        // Sub-agent sessions (spawned by an upstream harness delegation) are
        // not editor conversations; only the top-level depth is listed.
        if parsed.delegation_depth > 0 {
            return None;
        }
        // A session that never produced a user/assistant/tool event (only the
        // header + config records) is treated as empty, matching the
        // "metadata-only is not listed" rule of the other parsers.
        if parsed.content_events == 0 {
            return None;
        }
        let started_at = parsed.created_at.or(parsed.first_ts)?;

        Some(ConversationSummary {
            id: session_id.to_string(),
            agent_type: AgentType::DeepSeek,
            folder_name: parsed.cwd.as_deref().map(folder_name_from_path),
            folder_path: parsed.cwd,
            title: parsed.title.or(parsed.first_user_text),
            started_at,
            ended_at: parsed.last_ts,
            message_count: parsed.message_count,
            model: parsed.model,
            git_branch: None,
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        })
    }

    /// The session's turns as the detail shows them, and the rest of the scan.
    fn detail_turns(&self, session_dir: &Path) -> (SessionParse, Vec<MessageTurn>) {
        let mut parsed =
            parse_session_log(session_dir, Some(&self.attachments_root)).unwrap_or_default();

        let mut turns = std::mem::take(&mut parsed.turns);
        relocate_orphaned_tool_results(&mut turns);
        structurize_read_tool_output(&mut turns);
        resolve_patch_line_numbers(&mut turns, parsed.cwd.as_deref());
        backfill_turn_durations(&mut turns, &[]);
        (parsed, turns)
    }

    fn build_detail(&self, session_dir: &Path, conversation_id: &str) -> ConversationDetail {
        let (parsed, mut turns) = self.detail_turns(session_dir);
        let mut unplaced = TurnUsage::default();
        for (at, usage) in &parsed.spend_elsewhere {
            if !add_usage_to_turn_current_at(&mut turns, *at, usage) {
                unplaced = add_usage(unplaced, usage.clone());
            }
        }

        // Context-window occupancy is the LATEST step's input side; capacity
        // comes from the log's own `request/context.contextWindow` (falling
        // back to model-name inference for logs that never recorded one).
        let max_tokens = parsed
            .context_window
            .or_else(|| infer_context_window_max_tokens(parsed.model.as_deref()));
        let session_stats = merge_context_window_stats(
            add_unplaced_usage_to_total(compute_session_stats(&turns), &unplaced),
            parsed.last_step_input_side,
            max_tokens,
        );

        let summary = ConversationSummary {
            id: conversation_id.to_string(),
            agent_type: AgentType::DeepSeek,
            folder_name: parsed.cwd.as_deref().map(folder_name_from_path),
            folder_path: parsed.cwd,
            title: parsed.title.or(parsed.first_user_text),
            started_at: parsed
                .created_at
                .or(parsed.first_ts)
                .unwrap_or_else(Utc::now),
            ended_at: parsed.last_ts,
            message_count: parsed.message_count,
            model: parsed.model,
            git_branch: None,
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        };

        ConversationDetail {
            summary,
            turns,
            session_stats,
            transcript_watermark: None,
        }
    }

    /// Locate the `<session uuid>` directory matching `conversation_id` across
    /// the `base_dir/<munged cwd>/` buckets (two shallow levels).
    fn find_session_dir(&self, conversation_id: &str) -> Option<PathBuf> {
        for bucket in read_subdirs(&self.base_dir) {
            let candidate = bucket.join(conversation_id);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
        None
    }
}

impl Default for DeepSeekParser {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentParser for DeepSeekParser {
    fn own_record_contains(&self, conversation_id: &str, needle: &str) -> Option<bool> {
        let dir = self.find_session_dir(conversation_id)?;
        let (path, encoding) = resolve_generation_log_path(&dir)?;
        let log = SessionLog::open(&path, encoding).ok()?;
        let found = log.lines().any(|line| line.contains(needle));
        (found || !log.unreadable.get()).then_some(found)
    }

    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let mut conversations = Vec::new();
        if !self.base_dir.is_dir() {
            return Ok(conversations);
        }

        for bucket in read_subdirs(&self.base_dir) {
            for session_dir in read_subdirs(&bucket) {
                let Some(session_id) = session_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                else {
                    continue;
                };
                if let Some(summary) = self.build_summary(&session_dir, &session_id) {
                    conversations.push(summary);
                }
            }
        }

        conversations.sort_by_key(|c| std::cmp::Reverse(c.started_at));
        Ok(conversations)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        let Some(session_dir) = self.find_session_dir(conversation_id) else {
            return Err(ParseError::ConversationNotFound(
                conversation_id.to_string(),
            ));
        };
        Ok(self.build_detail(&session_dir, conversation_id))
    }

    /// The detail's turns as items. IDs are [`NativeIds`]: a tool call by the
    /// log's own call id (a compaction by its `compactionId`), anything else by
    /// its turn and position. The session is the session directory's uuid.
    ///
    /// Each log turn (`turn/start` … `turn/end`) is one turn of items. One
    /// whose opening user record is missing still is: past the first, it opens
    /// with an event-only marker, as a turn the agent started (no user message
    /// says otherwise), so it neither joins the turn before nor loses its
    /// `turn/end`.
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        let Some(session_dir) = self.find_session_dir(conversation_id) else {
            return Err(ParseError::ConversationNotFound(
                conversation_id.to_string(),
            ));
        };
        let (parsed, turns) = self.detail_turns(&session_dir);
        let mut hooks = KnownTurns {
            ends: parsed.turn_ends,
            ..KnownTurns::default()
        };
        let mut messages = Vec::with_capacity(turns.len());
        for turn in turns {
            let unopened = !messages.is_empty()
                && !matches!(turn.role, TurnRole::User)
                && parsed.log_turn_starts.contains(&turn.id);
            if unopened {
                let opener = agent_turn_opener(format!("{}:log-turn", turn.id), turn.timestamp);
                hooks.agent_openers.insert(opener.id.clone());
                messages.push(opener);
            }
            messages.push(message_from_turn(turn));
        }
        Ok(history_events::events_from_messages(
            AgentType::DeepSeek,
            segment,
            conversation_id,
            &messages,
            &NativeIds {
                kind: AgentType::DeepSeek,
            },
            &hooks,
        ))
    }
}

/// The accumulated result of scanning one session log.
#[derive(Default)]
struct SessionParse {
    turns: Vec<MessageTurn>,
    cwd: Option<String>,
    created_at: Option<DateTime<Utc>>,
    delegation_depth: u64,
    /// Latest `session/title` (the title service re-emits as it improves).
    title: Option<String>,
    /// First user prompt, already truncated for use as a fallback title.
    first_user_text: Option<String>,
    /// Latest `request/header` model (fallback: the assistant message source).
    model: Option<String>,
    /// Latest `request/context.contextWindow`.
    context_window: Option<u64>,
    /// The latest single step's input side (`inputTokens + cacheReadTokens`) —
    /// the context-window occupancy. NOT the per-turn sum (see the type doc).
    last_step_input_side: Option<u64>,
    first_ts: Option<DateTime<Utc>>,
    last_ts: Option<DateTime<Utc>>,
    /// User prompts + assistant text messages, the list view's activity count.
    message_count: u32,
    /// Content-bearing records — whether the session is worth listing at all.
    content_events: u32,
    /// Spend no turn's own step usage carries: `(when, usage)` — compaction
    /// summaries, and steps of a turn that rendered nothing.
    spend_elsewhere: Vec<(Option<DateTime<Utc>>, TurnUsage)>,
    /// How each log turn that did not simply complete ended
    /// ([`deepseek_turn_end`]), by the id of the log turn's last user turn (a
    /// steer opens an items' turn of its own, so the `turn/end` closes the one
    /// its last user turn opened), else of its first turn.
    turn_ends: HashMap<String, (StopReason, Option<Failure>)>,
    /// The id of each log turn's first turn: where a turn of items begins
    /// also when the log turn has no user record.
    log_turn_starts: HashSet<String>,
}

/// The physical encoding of one session log: Zstandard frames (upstream's
/// default, and the only one `deepseek-acp` itself configures) or the plain
/// newline-delimited text a `compression: "none"` deployment writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogEncoding {
    Zstd,
    Raw,
}

/// Read one session-directory entry name as a canonical generation log,
/// mirroring upstream's `parseSessionFormatLogFilename` plus the compression
/// suffix `dsh-session-persistence-jsonl` appends around it:
///
/// ```text
/// /^session(?:\.v([1-9][0-9]*))?\.jsonl$/u   (+ optional ".zstd")
/// ```
///
/// Generation 0 keeps the original suffix-only `session.jsonl`; every later
/// generation carries a lowercase `.vN` component. Everything else is NOT a
/// committed generation and must be ignored — which is what keeps the sibling
/// `session.lock`, the `session.migration.<token>.jsonl.zstd.tmp` staging file
/// a migration publishes through, and the deliberately non-canonical `.v0` /
/// leading-zero / uppercase spellings out of the selection.
fn parse_generation_log_filename(name: &str) -> Option<(u64, LogEncoding)> {
    /// Upstream refuses a version outside JavaScript's safe-integer range
    /// rather than saturating it, so the accepted band is exactly
    /// `1..=Number.MAX_SAFE_INTEGER`. A narrower Rust integer would not merely
    /// reject an absurd name: a generation it cannot hold stops being a
    /// generation, and a RETAINED PREDECESSOR beside it would then win — the
    /// silent-truncation bug this whole function exists to prevent.
    const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

    let (stem, encoding) = match name.strip_suffix(".zstd") {
        Some(stem) => (stem, LogEncoding::Zstd),
        None => (name, LogEncoding::Raw),
    };
    let stem = stem.strip_suffix(".jsonl")?;
    if stem == "session" {
        return Some((0, encoding));
    }
    let digits = stem.strip_prefix("session.v")?;
    // `[1-9][0-9]*`: no `.v0`, no leading zeros, no sign, decimal only.
    let mut chars = digits.chars();
    if !matches!(chars.next(), Some('1'..='9')) {
        return None;
    }
    if !chars.all(|c| c.is_ascii_digit()) {
        return None;
    }
    let version = digits.parse::<u64>().ok()?;
    if version > MAX_SAFE_INTEGER {
        return None;
    }
    Some((version, encoding))
}

/// Pick the log a session directory is currently addressed by.
///
/// **Encoding first, generation second.** Upstream states that a root belongs
/// to exactly one encoding and that lookup REJECTS generations carrying the
/// other suffix, so comparing generations across encodings would let a stale
/// file from a foreign encoding outrank the live one. A root holding both is
/// malformed by that rule; codeg prefers the Zstandard set because
/// `deepseek-acp` never configures `compression`, so every generation it has
/// ever written is compressed — a raw file sharing the root is hand-placed or
/// from a non-stock deployment. The alternative (refuse to read an ambiguous
/// root) trades a documented guess for an empty conversation, which is the
/// very failure this function exists to fix.
///
/// Within the chosen encoding the NUMERICALLY HIGHEST canonical generation
/// wins, exactly as upstream's runtime operations select. There is deliberately
/// no fallback to a lower generation: a write open migrates the log and
/// publishes the successor while leaving the predecessor byte-identical on
/// disk, so falling back would render history frozen at the migration point as
/// if it were current — silently, with every turn appended afterwards missing.
/// An unreadable newest generation yields nothing, and nothing is the honest
/// answer. A listing that BREAKS PART WAY THROUGH is the same case: it cannot
/// prove which generation is newest, so it yields nothing too rather than
/// crowning whichever one happened to arrive first.
fn resolve_generation_log_path(session_dir: &Path) -> Option<(PathBuf, LogEncoding)> {
    let Ok(entries) = fs::read_dir(session_dir) else {
        return None;
    };
    select_generation_log(
        session_dir,
        entries.map(|entry| entry.map(|entry| (entry.file_name(), entry.path()))),
    )
}

/// The selection itself, over an already-opened listing.
///
/// Split out from [`resolve_generation_log_path`] only so a test can hand it a
/// listing that FAILS PART WAY THROUGH — the one branch here no real temporary
/// directory can be made to take.
fn select_generation_log<I>(session_dir: &Path, entries: I) -> Option<(PathBuf, LogEncoding)>
where
    I: IntoIterator<Item = std::io::Result<(OsString, PathBuf)>>,
{
    let mut best_zstd: Option<(u64, PathBuf)> = None;
    let mut best_raw: Option<(u64, PathBuf)> = None;
    for entry in entries {
        // `readdir` can fail after already yielding entries — an NFS handle
        // going stale, a FUSE mount erroring mid-stream. Skipping the failure
        // and keeping what arrived would silently select a retained
        // predecessor whenever the successor is the entry that never came.
        let Ok((name, path)) = entry else {
            tracing::warn!(target: "codeg_lib::parsers::deepseek",
                "DeepSeek session {}: listing failed part way through; \
                 refusing to pick a generation from a partial listing",
                session_dir.display()
            );
            return None;
        };
        let Some(name) = name.to_str() else { continue };
        let Some((version, encoding)) = parse_generation_log_filename(name) else {
            continue;
        };
        // Follows symlinks, like `read_subdirs`: a directory that happens to be
        // named like a log is not one.
        if !path.is_file() {
            continue;
        }
        let slot = match encoding {
            LogEncoding::Zstd => &mut best_zstd,
            LogEncoding::Raw => &mut best_raw,
        };
        if slot.as_ref().is_none_or(|(best, _)| version > *best) {
            *slot = Some((version, path));
        }
    }
    match (best_zstd, best_raw) {
        (Some((_, zstd)), Some((_, raw))) => {
            tracing::warn!(target: "codeg_lib::parsers::deepseek",
                "DeepSeek session {} holds both encodings; reading {} and ignoring {}",
                session_dir.display(),
                zstd.display(),
                raw.display()
            );
            Some((zstd, LogEncoding::Zstd))
        }
        (Some((_, zstd)), None) => Some((zstd, LogEncoding::Zstd)),
        (None, Some((_, raw))) => Some((raw, LogEncoding::Raw)),
        (None, None) => None,
    }
}

/// One generation's log, as long as it was when it was opened: every pass over
/// it sees the same lines.
struct SessionLog {
    file: fs::File,
    size: u64,
    encoding: LogEncoding,
    /// A pass could not read it to its end.
    unreadable: Cell<bool>,
}

/// The file of a [`SessionLog`], for one pass over it. One that ends before the
/// log did when it was opened lost some of it since, if only for a moment (it
/// is being written anew): what this pass saw is not what another does.
struct LogBytes<'a> {
    log: &'a SessionLog,
    left: u64,
}

impl Read for LogBytes<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = (&self.log.file).take(self.left).read(buf)?;
        self.left -= read as u64;
        if read == 0 && self.left > 0 && !buf.is_empty() {
            self.log.unreadable.set(true);
        }
        Ok(read)
    }
}

impl SessionLog {
    fn open(path: &Path, encoding: LogEncoding) -> std::io::Result<Self> {
        let file = fs::File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Self {
            file,
            size,
            encoding,
            unreadable: Cell::new(false),
        })
    }

    /// From its first byte on, decoded.
    fn reader(&self) -> std::io::Result<Box<dyn BufRead + '_>> {
        (&self.file).rewind()?;
        let log = LogBytes {
            log: self,
            left: self.size,
        };
        Ok(match self.encoding {
            LogEncoding::Zstd => Box::new(BufReader::new(zstd::stream::read::Decoder::new(log)?)),
            LogEncoding::Raw => Box::new(BufReader::new(log)),
        })
    }

    /// Its lines, each decoded when it is asked for. One pass at a time: they
    /// share the file's position.
    ///
    /// A Zstandard stream that breaks off KEEPS the prefix. The writer appends
    /// one frame per batch, so a concurrent read can catch the final frame
    /// half-written — failing the whole decode there would make a LIVE session
    /// vanish from the list until the next flush. The JSONL walk upstream skips
    /// whatever broken tail line the cut leaves.
    fn lines(&self) -> impl Iterator<Item = String> + '_ {
        let mut reader = self.reader().ok();
        if reader.is_none() {
            self.unreadable.set(true);
        }
        std::iter::from_fn(move || {
            let mut line = Vec::new();
            let read = reader.as_mut()?.read_until(b'\n', &mut line);
            if let Err(error) = read {
                // The system's own error is the file's, not the stream's.
                if self.encoding == LogEncoding::Raw || error.raw_os_error().is_some() {
                    self.unreadable.set(true);
                }
                // `line` has every byte that was read before the failure.
                reader = None;
            }
            if line.is_empty() {
                return None;
            }
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            match (String::from_utf8(line), self.encoding) {
                (Ok(line), _) => Some(line),
                // Lossy: one bad byte must not drop the whole session; the JSON
                // lines that decode cleanly still parse.
                (Err(error), LogEncoding::Zstd) => {
                    Some(String::from_utf8_lossy(error.as_bytes()).into_owned())
                }
                (Err(_), LogEncoding::Raw) => {
                    self.unreadable.set(true);
                    reader = None;
                    None
                }
            }
        })
    }
}

/// The session's log, from whichever generation currently addresses it.
fn parse_session_log(session_dir: &Path, attachments: Option<&Path>) -> Option<SessionParse> {
    let (path, encoding) = resolve_generation_log_path(session_dir)?;
    let log = SessionLog::open(&path, encoding).ok()?;
    let parsed = parse_session_lines(|| log.lines(), attachments);
    (!log.unreadable.get()).then_some(parsed)
}

/// Byte ceiling for inlining one attachment into a history turn.
///
/// Under upstream's stock policy this never fires: the store holds NORMALIZED
/// bytes, and normalization re-encodes (and downscales, repeatedly) until the
/// object fits `normalizedImageMaxBytes` / `normalizedImageMaxDimension` —
/// 4 MiB and 2048px by default, refusing the write outright if it cannot. The
/// far larger `maxImageBytes` (20 MB) and `maxImageDimension` (8192) are
/// INPUT-admission limits, i.e. what a prompt may hand in, not what lands on
/// disk.
///
/// It exists because both of those are deployment-configurable and because
/// base64 inflates whatever it does find by ~4/3 into a single conversation
/// payload. Over the ceiling the block degrades to a text note rather than
/// disappearing — the same trade `attachment_placeholder` makes for a missing
/// object.
const DEEPSEEK_MAX_INLINE_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

/// One `image` content block → the block history should show.
///
/// The log stores only an `ImageAttachmentRef` (`{attachmentId, mediaType,
/// bytes, width, height, name?}`); the pixels live in the content-addressed
/// store at `$DSH_HOME/attachments/v1/objects/<first two hex>/<sha256 hex>`,
/// where `attachmentId` is the string `sha256:<hex>`.
///
/// `attachments` is `None` on the LIST path: building a summary never renders
/// blocks, so reading (and base64-ing) every image in every session just to
/// count turns would be pure cost. Both paths still produce a block, because
/// the alternative is worse than an unrendered image — an image-only prompt
/// ("what is wrong with this screenshot?") carries no text at all, and dropping
/// its block would drop the whole user turn, leaving an answer to a question
/// that is not there.
fn attachment_image_block(attachment: Option<&Value>, attachments: Option<&Path>) -> ContentBlock {
    let Some(attachment) = attachment else {
        return attachment_placeholder(None, None);
    };
    let media_type = attachment
        .get("mediaType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let name = attachment
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let placeholder = || attachment_placeholder(name, media_type);

    let (Some(mime), Some(root)) = (media_type, attachments) else {
        return placeholder();
    };
    let Some(hex) = attachment
        .get("attachmentId")
        .and_then(Value::as_str)
        .and_then(attachment_object_hex)
    else {
        return placeholder();
    };
    if attachment
        .get("bytes")
        .and_then(Value::as_u64)
        .is_some_and(|bytes| bytes > DEEPSEEK_MAX_INLINE_IMAGE_BYTES)
    {
        return placeholder();
    }
    let object = root.join("objects").join(&hex[..2]).join(&hex);
    // Size the file on disk BEFORE reading it. The log's own `bytes` field is
    // checked above, but it is optional and it is the log's claim — a truncated
    // or corrupt object would otherwise be read into memory in full and only
    // then rejected, which is the one allocation the ceiling is meant to stop.
    let Ok(meta) = fs::metadata(&object) else {
        return placeholder();
    };
    if meta.len() == 0 || meta.len() > DEEPSEEK_MAX_INLINE_IMAGE_BYTES {
        return placeholder();
    }
    let Ok(bytes) = fs::read(&object) else {
        return placeholder();
    };
    // The file can grow between the stat and the read; the store is
    // content-addressed and its writes are atomic renames, so this is
    // belt-and-braces rather than an expected path.
    if bytes.is_empty() || bytes.len() as u64 > DEEPSEEK_MAX_INLINE_IMAGE_BYTES {
        return placeholder();
    }
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    ContentBlock::Image {
        data: STANDARD.encode(&bytes),
        mime_type: mime.to_string(),
        // The store is content-addressed, so the id is a digest, not a name.
        // Handing it over as the `uri` would label the thumbnail with 64 hex
        // characters; `None` lets the frontend derive `image.<ext>` from the
        // mime instead. A ref that kept the user's own file name uses that.
        uri: name.map(String::from),
    }
}

/// The stand-in for an image whose pixels are not being inlined — the list
/// path, an object that is gone (the store is prunable independently of the
/// logs), or one too large to inline. Names whatever the ref knew so the turn
/// still says what was attached.
fn attachment_placeholder(name: Option<&str>, media_type: Option<&str>) -> ContentBlock {
    let detail = match (name, media_type) {
        (Some(name), _) => format!(" {name}"),
        (None, Some(media_type)) => format!(" {media_type}"),
        (None, None) => String::new(),
    };
    ContentBlock::Text {
        text: format!("[image{detail}]"),
    }
}

/// The object's sha256 hex, or `None` when the id is not the `sha256:<64 hex>`
/// form the local store mints. Validated rather than split because the hex goes
/// straight into a path: a `../…` id must not become a directory traversal.
fn attachment_object_hex(attachment_id: &str) -> Option<String> {
    let hex = attachment_id.strip_prefix("sha256:")?;
    // Lowercase only: upstream formats the digest with `toString('hex')`, and
    // accepting other spellings would invent ids the store never wrote.
    (hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| hex.to_string())
}

/// Tool-call arguments arrive as the model's raw JSON string. Store it
/// verbatim when small; over the cap, re-serialize with string VALUES capped so
/// the stored preview stays VALID JSON (the delegation card `JSON.parse`s it to
/// recover `task` / `agent_type` — an opaque byte truncation would corrupt it).
/// Unparseable arguments (a model that emitted broken JSON) fall back to the
/// plain truncation, which cannot make them any less parseable.
const DEEPSEEK_TOOL_INPUT_CAP: usize = 8_000;

fn deepseek_tool_input_preview(arguments: &str) -> Option<String> {
    let trimmed = arguments.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() <= DEEPSEEK_TOOL_INPUT_CAP {
        return Some(trimmed.to_string());
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value) => crate::parsers::grok::cap_json_to_budget(&value, DEEPSEEK_TOOL_INPUT_CAP),
        Err(_) => Some(truncate_str(trimmed, DEEPSEEK_TOOL_INPUT_CAP)),
    }
}

fn event_millis(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(value.get("time")?.as_i64()?)
}

/// Render every `{type:"image"}` part of a message `content[]` array, in wire
/// order. Empty when the message carries none, which is every message written
/// before 0.6.0 and most written after it.
fn user_image_blocks(content: Option<&Value>, attachments: Option<&Path>) -> Vec<ContentBlock> {
    let Some(items) = content.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("image"))
        .map(|item| attachment_image_block(item.get("attachment"), attachments))
        .collect()
}

/// Concatenate the `text` of every `{type:"text"}` part in a message
/// `content[]` array.
fn collect_text_parts(content: Option<&Value>) -> String {
    let mut out = String::new();
    if let Some(items) = content.and_then(Value::as_array) {
        for item in items {
            if item.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(text);
                }
            }
        }
    }
    out
}

fn add_usage(a: TurnUsage, b: TurnUsage) -> TurnUsage {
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

/// Map one step's `usage` object onto `TurnUsage`; `None` when all counters
/// are absent or zero. `reasoningTokens` is a subset of `outputTokens` (the
/// adapter reports both), so it is deliberately not added anywhere.
///
/// `cacheWriteTokens` is the prompt-cache write side and maps onto
/// `cache_creation_input_tokens`. Upstream counts are disjoint (`inputTokens`
/// is uncached input only), matching `TurnUsage`. The key is optional in every
/// format generation, so it is read regardless of the header version. In
/// practice the DeepSeek adapter only reports it from DSH 0.2.x (Messages API
/// `cache_creation_input_tokens`); 0.1.x reported `reasoningTokens` instead,
/// and a missing key reads as zero.
fn usage_from_step(usage: Option<&Value>) -> Option<TurnUsage> {
    let usage = usage?;
    let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let input = field("inputTokens");
    let output = field("outputTokens");
    let cache_read = field("cacheReadTokens");
    let cache_write = field("cacheWriteTokens");
    if input == 0 && output == 0 && cache_read == 0 && cache_write == 0 {
        return None;
    }
    Some(TurnUsage {
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: cache_write,
        cache_read_input_tokens: cache_read,
    })
}

/// What a compaction's opening and summary events told us, held until its
/// `compaction/end` closes the transaction and the marker can be emitted.
#[derive(Default)]
struct OpenCompaction {
    started_at: Option<DateTime<Utc>>,
    /// `/compact` rather than the automatic window-pressure trigger.
    manual: bool,
    /// Heuristic token price of the range the summary replaced.
    pre_tokens: Option<u64>,
    /// Tokens the summarization call emitted, i.e. the replacement's size.
    post_tokens: Option<u64>,
}

/// The `compactionId` correlating a compaction's three events.
fn compaction_id(data: &Value) -> Option<String> {
    data.get("compactionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(String::from)
}

/// `lines` gives the log's lines from the first on, each time it is called.
fn parse_session_lines<I: Iterator<Item = String>>(
    lines: impl Fn() -> I,
    attachments: Option<&Path>,
) -> SessionParse {
    let mut sp = SessionParse::default();

    // The open assistant turn for the CURRENT log turn: index into `sp.turns`,
    // the accumulated per-step usage, and the `turn/start` clock.
    let mut open_assistant: Option<usize> = None;
    let mut pending_usage: Option<TurnUsage> = None;
    let mut turn_started_at: Option<DateTime<Utc>> = None;
    // Compactions between their `start` and `end` markers, by `compactionId`.
    // A map rather than a single slot because the markers bracket a model call:
    // context injected while the summary runs may sit between the pair, and
    // nothing in the log format promises the brackets never interleave.
    let mut open_compactions: HashMap<String, OpenCompaction> = HashMap::new();
    // What a seeded session (a fork) copied from its parent: see
    // `SeedCut`. Each copied step's usage is the parent's spend, which the
    // parent's own conversation counts.
    let seed = SeedCut::of(lines());
    // What an "edit and resend" withdrew: see `rewound_seq_ranges`.
    let rewound = rewound_seq_ranges(&lines);
    // Whether the current log turn has already seen a user-source message. Only
    // the FIRST one opened the turn; a later one was steered into it.
    let mut user_seen_in_turn = false;
    // The last user turn of the current log turn, for its `turn/end` to say
    // how the turn ended.
    let mut last_user_turn: Option<String> = None;
    // Index in `sp.turns` of the current log turn's first turn: from its
    // `turn/start`, else from the `turn/end` before it (a log that lost its
    // `turn/start`).
    let mut log_turn_begin = 0usize;
    let mut log_turn_begins: Vec<usize> = Vec::new();

    for (line_idx, line) in lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let event_type = value.get("type").and_then(Value::as_str).unwrap_or("");
        // Raw stream chunks duplicate `assistant/message` content (and the
        // compacted `*-chunks` rows carry `seq0`/`time0` instead of `time`).
        //
        // `deepseek-acp` 0.9.0 stopped writing these rows — the compacted
        // stream rides inside `assistant/message` now. The skip STAYS: logs
        // written before that upgrade still hold them, and they are still the
        // same duplicate content.
        if matches!(
            event_type,
            "assistant/chunk" | "tool-call-chunks" | "reasoning-chunks" | "text-chunks"
        ) {
            continue;
        }
        let ts = event_millis(&value);
        if let Some(ts) = ts {
            sp.first_ts.get_or_insert(ts);
            sp.last_ts = Some(ts);
        }
        let data = value.get("data");

        // A withdrawn turn is gone from the conversation (upstream's own
        // `session/load` replay drops it too), but its model calls were made
        // and billed, so their spend still counts. Session-level metadata —
        // the title, the model, the context window — is "latest value" state
        // that a rewind does not roll back.
        if !rewound.is_empty()
            && value
                .get("seq")
                .and_then(Value::as_u64)
                .is_some_and(|seq| rewound.iter().any(|(from, to)| seq >= *from && seq < *to))
        {
            if matches!(event_type, "assistant/message" | "compaction/summary")
                && !seed.inherits(line_idx, &value, sp.created_at)
            {
                if let Some(usage) = data.and_then(|d| usage_from_step(d.get("usage"))) {
                    sp.spend_elsewhere.push((ts, usage));
                }
            }
            if !matches!(event_type, "session/title" | "request/header" | "request/context") {
                continue;
            }
        }

        match event_type {
            "session" => {
                sp.cwd = value
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                sp.created_at = value
                    .get("createdAt")
                    .and_then(Value::as_i64)
                    .and_then(DateTime::from_timestamp_millis);
                sp.delegation_depth = value
                    .get("delegationDepth")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
            }
            "turn/start" => {
                // Defensive: a dangling assistant turn from a log missing its
                // `turn/end` must not absorb the next turn's steps.
                finalize_assistant(
                    &mut sp.turns,
                    &mut open_assistant,
                    &mut pending_usage,
                    None,
                    turn_started_at,
                    &mut sp.spend_elsewhere,
                );
                turn_started_at = ts;
                user_seen_in_turn = false;
                last_user_turn = None;
                log_turn_begin = sp.turns.len();
                log_turn_begins.push(log_turn_begin);
            }
            "turn/end" => {
                finalize_assistant(
                    &mut sp.turns,
                    &mut open_assistant,
                    &mut pending_usage,
                    ts,
                    turn_started_at,
                    &mut sp.spend_elsewhere,
                );
                turn_started_at = None;
                let ended = data
                    .and_then(|d| d.get("reason"))
                    .and_then(deepseek_turn_end);
                let closes = last_user_turn
                    .take()
                    .or_else(|| sp.turns.get(log_turn_begin).map(|turn| turn.id.clone()));
                if let (Some(closes), Some(ended)) = (closes, ended) {
                    sp.turn_ends.insert(closes, ended);
                }
                if data
                    .and_then(|d| d.pointer("/reason/kind"))
                    .and_then(Value::as_str)
                    == Some("max-tokens")
                {
                    let at = ts.or(sp.last_ts).unwrap_or_else(Utc::now);
                    let id = format!("turn-{}", sp.turns.len());
                    if let Some(line) = super::truncated_reply_message(id.clone(), None, at) {
                        sp.turns.push(super::turn_error_turn(id, line));
                    }
                }
                log_turn_begin = sp.turns.len();
            }
            "user/message" => {
                let Some(data) = data else { continue };
                // Plugin-injected runtime-context snapshots (sandbox/approval
                // policy, file-change notices, …) are model plumbing, not
                // conversation content.
                let kind = data
                    .pointer("/source/kind")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if kind != "user" {
                    continue;
                }
                // The message that opened the log turn is its rewind point
                // (`_session/rewind` cursor `before:<data.id>`, deepseek-acp
                // 0.14.0). One steered into a running turn (`_session/steering`)
                // is not: upstream refuses it, so it gets no id and no "edit
                // and resend" button.
                let opens_turn = !std::mem::replace(&mut user_seen_in_turn, true);
                let rewind_point = data
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| opens_turn && !id.is_empty())
                    .map(String::from);
                let text = collect_text_parts(data.get("content"));
                // Since 0.6.0 a prompt may be images only ("what is wrong with
                // this screenshot?"), so empty text no longer means an empty
                // turn — check for renderable blocks instead. Skipping on text
                // alone would delete the question and leave its answer.
                let images = user_image_blocks(data.get("content"), attachments);
                if text.trim().is_empty() && images.is_empty() {
                    continue;
                }
                if sp.first_user_text.is_none() && !text.trim().is_empty() {
                    sp.first_user_text = Some(title_from_user_text(text.trim()));
                }
                sp.content_events += 1;
                sp.message_count += 1;
                let ts = ts.or(sp.last_ts).unwrap_or_else(Utc::now);
                // A message steered into the running turn lands between two of
                // its steps. Close the reply so far at the steer, so the steps
                // it steered render after it instead of before it; the rest of
                // the turn opens a new bubble clocked from the steer.
                if open_assistant.is_some() {
                    finalize_assistant(
                        &mut sp.turns,
                        &mut open_assistant,
                        &mut pending_usage,
                        Some(ts),
                        turn_started_at,
                        &mut sp.spend_elsewhere,
                    );
                    turn_started_at = Some(ts);
                }
                // Text first, then the images: upstream keeps the two
                // interleaved in wire order for the model, but a history turn
                // renders attachments as a strip beside the prose, so the
                // ordering within the block list is not what the reader sees.
                let mut blocks = Vec::with_capacity(images.len() + 1);
                if !text.trim().is_empty() {
                    blocks.push(ContentBlock::Text { text });
                }
                blocks.extend(images);
                let id = format!("turn-{}", sp.turns.len());
                last_user_turn = Some(id.clone());
                sp.turns.push(MessageTurn {
                    send_id: None,
                    extension_appended: Vec::new(),
                    id,
                    role: TurnRole::User,
                    blocks,
                    timestamp: ts,
                    usage: None,
                    duration_ms: None,
                    model: None,
                    completed_at: Some(ts),
                    agent_message_id: rewind_point,
                });
            }
            "request/header" => {
                if let Some(model) = data
                    .and_then(|d| d.pointer("/header/config/model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    sp.model = Some(model.to_string());
                }
            }
            "request/context" => {
                if let Some(window) = data
                    .and_then(|d| d.get("contextWindow"))
                    .and_then(Value::as_u64)
                    .filter(|w| *w > 0)
                {
                    sp.context_window = Some(window);
                }
            }
            "session/title" => {
                if let Some(title) = data
                    .and_then(|d| d.get("title"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    sp.title = Some(title.to_string());
                }
            }
            "assistant/message" => {
                let Some(data) = data else { continue };
                let step_usage = usage_from_step(data.get("usage"));
                if let Some(usage) = &step_usage {
                    sp.last_step_input_side = Some(
                        usage
                            .input_tokens
                            .saturating_add(usage.cache_read_input_tokens),
                    );
                    if !seed.inherits(line_idx, &value, sp.created_at) {
                        pending_usage = Some(match pending_usage.take() {
                            Some(prev) => add_usage(prev, usage.clone()),
                            None => usage.clone(),
                        });
                    }
                }
                let message = data.get("message");
                let source_model = message
                    .and_then(|m| m.pointer("/source/model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                if sp.model.is_none() {
                    sp.model.clone_from(&source_model);
                }
                // The log's own persistent identity for this message, which
                // deepseek-acp 0.8.0 accepts as an AIR fork point (see
                // `acp::fork`). Upstream keeps it stable "across every
                // representation boundary" precisely for clients that read the
                // JSONL, and matching it resolves to the message's log TURN —
                // which is the granularity a codeg bubble already has.
                let message_id = message
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(blocks) = message
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                // The list-view activity count grows once per assistant
                // MESSAGE with text, not once per text block inside it.
                let mut counted_text = false;
                for block in blocks {
                    let rendered = match block.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            let text = block
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if text.trim().is_empty() {
                                continue;
                            }
                            if !counted_text {
                                sp.message_count += 1;
                                counted_text = true;
                            }
                            ContentBlock::Text {
                                text: text.to_string(),
                            }
                        }
                        "reasoning" => {
                            let text = block
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if text.trim().is_empty() {
                                continue;
                            }
                            ContentBlock::Thinking {
                                text: text.to_string(),
                            }
                        }
                        "tool-call" => ContentBlock::ToolUse {
                            tool_use_id: block.get("id").and_then(Value::as_str).map(String::from),
                            tool_name: block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown")
                                .to_string(),
                            input_preview: block
                                .get("arguments")
                                .and_then(Value::as_str)
                                .and_then(deepseek_tool_input_preview),
                            status: None,
                            meta: None,
                        },
                        // Upstream declares `image` role-neutral and says
                        // assistant-side rendering is forward compatibility —
                        // today's adapters are all text-only on output, so no
                        // real log reaches this arm.
                        //
                        // RECORDED, not yet rendered: the frontend surfaces
                        // images from USER turns only (`ai-elements-adapter`
                        // extracts them into `userImages`; an assistant-turn
                        // image block falls to its `default: return null`). So
                        // this arm's job is to get the block into the stored
                        // turn rather than drop it on the floor — the day an
                        // adapter emits one, the data is already there and only
                        // the renderer has to learn it.
                        "image" => attachment_image_block(block.get("attachment"), attachments),
                        _ => continue,
                    };
                    sp.content_events += 1;
                    let ts = ts.or(sp.last_ts).unwrap_or_else(Utc::now);
                    let turn = ensure_assistant(
                        &mut sp.turns,
                        &mut open_assistant,
                        ts,
                        sp.model.clone().or(source_model.clone()),
                    );
                    // The turn's fork point is the message that OPENS it, so
                    // the later steps of a multi-step turn must not overwrite
                    // it. Any of them resolves to the same log turn upstream,
                    // and naming the first matches how the Claude parser picks
                    // a turn's id. Set here rather than above so a message
                    // whose blocks are all skipped never conjures an empty
                    // bubble just to hold an id.
                    if let Some(id) = message_id {
                        turn.agent_message_id.get_or_insert_with(|| id.to_string());
                    }
                    turn.blocks.push(rendered);
                }
            }
            "tool/result" => {
                let Some(data) = data else { continue };
                let message = data.get("message");
                // Two record shapes. Released v3 (and older) wraps the payload
                // in a `tool-result` content block; session-format v4 (DSH
                // 0.2.x) drops the wrapper and presents the result as a
                // first-class `role: "tool"` message. Read the wrapper when it
                // is present so v3 renders exactly as before, and fall back to
                // the message for v4.
                let wrapper = message
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                    .and_then(|items| {
                        items
                            .iter()
                            .find(|i| i.get("type").and_then(Value::as_str) == Some("tool-result"))
                    });
                let tool_use_id = wrapper
                    .and_then(|r| r.get("toolCallId"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        message
                            .and_then(|m| m.get("toolCallId"))
                            .and_then(Value::as_str)
                    })
                    .or_else(|| {
                        data.pointer("/message/source/callId")
                            .and_then(Value::as_str)
                    })
                    .map(String::from);
                let output = match wrapper {
                    Some(result) => collect_text_parts(result.get("content")),
                    None => collect_text_parts(message.and_then(|m| m.get("content"))),
                };
                // `data.error` is the tool's internal failure identity; the
                // model-facing `isError` flag is the primary signal. v3 carries
                // the flag on the wrapper block, v4 on the message itself.
                let is_error = wrapper
                    .and_then(|r| r.get("isError"))
                    .and_then(Value::as_bool)
                    .or_else(|| {
                        message
                            .and_then(|m| m.get("isError"))
                            .and_then(Value::as_bool)
                    })
                    .unwrap_or(false)
                    || data.get("error").is_some_and(|e| !e.is_null());
                sp.content_events += 1;
                let ts = ts.or(sp.last_ts).unwrap_or_else(Utc::now);
                let model = sp.model.clone();
                let turn = ensure_assistant(&mut sp.turns, &mut open_assistant, ts, model);
                turn.blocks.push(ContentBlock::ToolResult {
                    tool_use_id,
                    output_preview: (!output.trim().is_empty()).then_some(output),
                    is_error,
                    agent_stats: None,
                    images: Vec::new(),
                    exit_code: None,
                });
            }
            // ── Context compaction (0.6.0) ───────────────────────────────
            //
            // Upstream writes one compaction as three events: `start` takes the
            // lock, `summary` records the summary and what it replaced, `end`
            // releases the lock (carrying `error` when the attempt failed).
            //
            // The LOG is the only place codeg can see this. On the wire the
            // matching `compaction_update` / `compaction_summary_chunk` updates
            // are gated behind a `clientCapabilities.session.compaction` that
            // the pinned ACP schema crate cannot advertise, so the agent
            // correctly never sends them — see the DeepSeek entry in
            // `acp::registry`. Nothing is lost from the transcript either way:
            // the log is append-only, so the compacted turns are all still here
            // and history shows them. What the marker adds is WHY the model
            // stopped remembering them.
            "compaction/start" => {
                let Some(data) = data else { continue };
                let Some(id) = compaction_id(data) else { continue };
                let entry = open_compactions.entry(id).or_default();
                entry.started_at = ts;
                entry.manual = data.get("sourceCommandId").is_some();
            }
            "compaction/summary" => {
                let Some(data) = data else { continue };
                let Some(id) = compaction_id(data) else { continue };
                // `or_default` rather than a lookup: a log can begin AFTER the
                // opening marker (a fork seed, or a truncated prefix from a
                // half-written final frame), and a compaction with no visible
                // `start` still deserves its marker.
                let entry = open_compactions.entry(id).or_default();
                if data.get("sourceCommandId").is_some() {
                    entry.manual = true;
                }
                // What the replaced span cost, and what replaced it. `usage` is
                // the SUMMARIZATION request's own accounting, so its output side
                // is the summary's size — the two together are the reduction
                // this compaction bought.
                entry.pre_tokens = data.get("shadowedTokenCount").and_then(Value::as_u64);
                entry.post_tokens = data.pointer("/usage/outputTokens").and_then(Value::as_u64);
                // That request was billed too, and no step carries it.
                if let Some(usage) = usage_from_step(data.get("usage")) {
                    if !seed.inherits(line_idx, &value, sp.created_at) {
                        sp.spend_elsewhere.push((ts, usage));
                    }
                }
            }
            "compaction/end" => {
                let Some(data) = data else { continue };
                let Some(id) = compaction_id(data) else {
                    continue;
                };
                let entry = open_compactions.remove(&id).unwrap_or_default();
                let error = data
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|e| !e.is_empty());
                let mut marker = serde_json::Map::new();
                marker.insert("version".to_string(), Value::from(1));
                // `trigger` is adapter-defined vocabulary the card surfaces as a
                // tooltip; upstream distinguishes the two by whether a command
                // initiated the transaction. All THREE events repeat
                // `sourceCommandId`, and this is the only one guaranteed to be
                // in the log — reading it from the opening marker alone would
                // relabel a `/compact` as automatic whenever its `start` fell
                // outside a fork seed or a truncated prefix.
                let manual = entry.manual || data.get("sourceCommandId").is_some();
                marker.insert(
                    "trigger".to_string(),
                    Value::from(if manual { "manual" } else { "auto" }),
                );
                // Counts only for a SUCCESSFUL compaction: a failed attempt
                // replaced nothing, so reporting a reduction it did not make
                // would be a lie told in the failure's own label.
                if error.is_none() {
                    if let Some(pre) = entry.pre_tokens {
                        marker.insert("preTokens".to_string(), Value::from(pre));
                    }
                    if let Some(post) = entry.post_tokens {
                        marker.insert("postTokens".to_string(), Value::from(post));
                    }
                }
                if let (Some(started), Some(ended)) = (entry.started_at, ts) {
                    let elapsed = (ended - started).num_milliseconds();
                    if elapsed > 0 {
                        marker.insert("durationMs".to_string(), Value::from(elapsed));
                    }
                }
                if let Some(error) = error {
                    marker.insert("error".to_string(), Value::from(error));
                }

                sp.content_events += 1;
                let ts = ts.or(sp.last_ts).unwrap_or_else(Utc::now);
                let model = sp.model.clone();
                let turn = ensure_assistant(&mut sp.turns, &mut open_assistant, ts, model);
                // The compaction id is the log's own identity for the
                // transaction, so re-parsing the same log yields the same
                // tool_use_id. The pair is self-contained — a ToolUse with no
                // ToolResult would read as a call still running.
                turn.blocks.push(ContentBlock::ToolUse {
                    tool_use_id: Some(id.clone()),
                    tool_name: "context_compaction".to_string(),
                    input_preview: None,
                    status: None,
                    meta: Some(Value::Object(
                        [("contextCompaction".to_string(), Value::Object(marker))]
                            .into_iter()
                            .collect(),
                    )),
                });
                turn.blocks.push(ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview: None,
                    is_error: error.is_some(),
                    agent_stats: None,
                    images: Vec::new(),
                    exit_code: None,
                });
            }
            // `agent/inbox/spliced` (queue bookkeeping), `step/start`/`step/end`
            // (sub-turn markers), `sandbox/mode`, `todo/write` (the todo_write
            // TOOL call already renders), and `session/end-seed` (resume seed
            // boundary) carry no conversation content. `compaction/prune` is
            // the model-free prune variant's metering record — it has no
            // start/end bracket of its own, and the backend this bridge
            // composes (`dsh-compaction-basic`) only ever summarizes, so no log
            // codeg reads contains one.
            _ => {}
        }
    }

    finalize_assistant(
        &mut sp.turns,
        &mut open_assistant,
        &mut pending_usage,
        None,
        turn_started_at,
        &mut sp.spend_elsewhere,
    );
    sp.log_turn_starts = log_turn_begins
        .into_iter()
        .filter_map(|index| sp.turns.get(index).map(|turn| turn.id.clone()))
        .collect();
    sp
}

/// How a log turn ended, from its `turn/end` `reason` (dsh-session's
/// `TurnEndReason`). `None` for a normal end: `completed`, and `blocked` and
/// `forked`, which deepseek-acp reports as `end_turn` too.
fn deepseek_turn_end(reason: &Value) -> Option<(StopReason, Option<Failure>)> {
    match reason.get("kind").and_then(Value::as_str)? {
        // `aborted` is a cancel from elsewhere: the user's command, a hook, the
        // parent turn, the session's disposal.
        "interrupted" | "aborted" => Some((StopReason::Cancelled, None)),
        "max-tokens" => Some((StopReason::MaxTokens, None)),
        "error" => {
            let field = |key: &str| {
                reason
                    .get("error")
                    .and_then(|error| error.get(key))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            };
            let failure = Failure {
                native_code: field("code").map(String::from),
                ..Failure::new(
                    FailureClass::Other,
                    field("message").unwrap_or("The turn failed."),
                )
            };
            Some((StopReason::Error, Some(failure)))
        }
        _ => None,
    }
}

/// The open assistant turn for the current log turn, created on first use.
fn ensure_assistant<'a>(
    turns: &'a mut Vec<MessageTurn>,
    open_assistant: &mut Option<usize>,
    ts: DateTime<Utc>,
    model: Option<String>,
) -> &'a mut MessageTurn {
    let idx = match open_assistant {
        Some(idx) => *idx,
        None => {
            turns.push(MessageTurn {
                send_id: None,
                extension_appended: Vec::new(),
                id: format!("turn-{}", turns.len()),
                role: TurnRole::Assistant,
                blocks: Vec::new(),
                timestamp: ts,
                usage: None,
                duration_ms: None,
                model,
                completed_at: None,
                agent_message_id: None,
            });
            let idx = turns.len() - 1;
            *open_assistant = Some(idx);
            idx
        }
    };
    &mut turns[idx]
}

/// Close the open assistant turn: attach the summed step usage, and — when the
/// log recorded a `turn/end` — the completion clock and the `turn/start`-based
/// duration. A turn missing its `turn/end` (killed mid-flight) keeps honest
/// `None` clocks; `backfill_turn_durations` tiles an estimate later.
fn finalize_assistant(
    turns: &mut [MessageTurn],
    open_assistant: &mut Option<usize>,
    pending_usage: &mut Option<TurnUsage>,
    ended_at: Option<DateTime<Utc>>,
    started_at: Option<DateTime<Utc>>,
    spend_elsewhere: &mut Vec<(Option<DateTime<Utc>>, TurnUsage)>,
) {
    // A turn with nothing to show still spent what its steps report.
    let mut set_aside = |pending: &mut Option<TurnUsage>| {
        if let Some(usage) = pending.take() {
            spend_elsewhere.push((ended_at.or(started_at), usage));
        }
    };
    let Some(idx) = open_assistant.take() else {
        set_aside(pending_usage);
        return;
    };
    let Some(turn) = turns.get_mut(idx) else {
        set_aside(pending_usage);
        return;
    };
    if let Some(usage) = pending_usage.take() {
        turn.usage = Some(match turn.usage.take() {
            Some(existing) => add_usage(existing, usage),
            None => usage,
        });
    }
    if let Some(end) = ended_at {
        turn.completed_at = Some(end);
        if let Some(start) = started_at {
            let ms = (end - start).num_milliseconds();
            if ms > 0 {
                turn.duration_ms = Some(ms as u64);
            }
        }
    }
}

/// The `[from, to)` seq ranges an "edit and resend" withdrew
/// (`_session/rewind`, deepseek-acp 0.14.0, upstream `src/session/rewind.ts`
/// `rewoundRanges`).
///
/// The log stays append-only: the rewind itself writes nothing, and the next
/// turn's first step appends a TOMBSTONE — an empty `system/message` whose
/// top-level `surfaceOp` is a `replace` over the withdrawn span and whose
/// `sourceEventSeqs` name the shadowed events. Each tombstone hides from the
/// `turn/start` at or before its `startSeq` up to (not including) the
/// `turn/start` at or before the tombstone itself, i.e. everything from the
/// edited message's turn to the turn that resent it. Ranges may nest.
///
/// The agent loop writes the same empty replacement to retire superseded
/// system-prompt nodes; a tombstone is told apart by shadowing at least one
/// event that is NOT a `system/message`. A compaction is a replacement with
/// content. A rewind whose tombstone never landed (the process exited before
/// the next prompt, or the edited message was compacted in between) hides
/// nothing — upstream keeps both branches in that case too.
fn rewound_seq_ranges<I: Iterator<Item = String>>(lines: impl Fn() -> I) -> Vec<(u64, u64)> {
    // Every tombstone is a replace op, and most logs contain none.
    if !lines().any(|line| line.contains("\"replace\"")) {
        return Vec::new();
    }
    #[derive(serde::Deserialize)]
    struct Event<'a> {
        #[serde(rename = "type", borrow, default)]
        kind: std::borrow::Cow<'a, str>,
        seq: Option<u64>,
        #[serde(rename = "surfaceOp")]
        surface_op: Option<Value>,
        #[serde(rename = "sourceEventSeqs")]
        source_event_seqs: Option<Value>,
        data: Option<Value>,
    }
    let mut is_system: HashMap<u64, bool> = HashMap::new();
    let mut turn_starts: Vec<u64> = Vec::new();
    let mut candidates: Vec<(u64, u64, Value)> = Vec::new();
    for line in lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Event>(line) else {
            continue;
        };
        let Some(seq) = event.seq else { continue };
        let system = event.kind == "system/message";
        is_system.insert(seq, system);
        if event.kind == "turn/start" {
            turn_starts.push(seq);
        }
        if !system {
            continue;
        }
        let Some(op) = event.surface_op.as_ref().filter(|op| {
            op.get("op").and_then(Value::as_str) == Some("replace")
        }) else {
            continue;
        };
        let empty = event
            .data
            .as_ref()
            .and_then(|d| d.pointer("/message/content"))
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty);
        let Some(start) = op.get("startSeq").and_then(Value::as_u64) else {
            continue;
        };
        if empty {
            candidates.push((seq, start, event.source_event_seqs.unwrap_or(Value::Null)));
        }
    }
    turn_starts.sort_unstable();
    let turn_start_at_or_before =
        |seq: u64| turn_starts.iter().rev().copied().find(|start| *start <= seq);
    // Sources are plain seqs in v3+ logs; a `[from, to]` pair is the older
    // range encoding, read inclusively.
    let max_seq = is_system.keys().copied().max().unwrap_or(0);
    let is_content = |seq: u64| is_system.get(&seq) == Some(&false);
    let shadows_content = |sources: &Value| {
        sources.as_array().is_some_and(|sources| {
            sources.iter().any(|source| match source {
                Value::Number(n) => n.as_u64().is_some_and(is_content),
                Value::Array(pair) => match (
                    pair.first().and_then(Value::as_u64),
                    pair.get(1).and_then(Value::as_u64),
                ) {
                    (Some(from), Some(to)) => (from..=to.min(max_seq)).any(is_content),
                    _ => false,
                },
                _ => false,
            })
        })
    };
    candidates
        .into_iter()
        .filter(|(_, _, sources)| shadows_content(sources))
        .filter_map(|(seq, start, _)| {
            let from = turn_start_at_or_before(start)?;
            let to = turn_start_at_or_before(seq)?;
            (from < to).then_some((from, to))
        })
        .collect()
}

/// Where a seeded session's copy of its parent's history ends.
///
/// A fork's log opens with a SEED — the parent's events copied up to the fork
/// point, original timestamps and usage included — and a parent forked three
/// times billed its history four times over when that was read as each
/// fork's own. The format declares the cut
/// (`dsh-session-persistence-jsonl`, `dsh-session-format-v3-to-v4`):
///
/// * current logs mark the header `isSeeded` and end the seed at the LAST
///   `session/end-seed` whose `data.inherited` is true — an earlier marker can
///   itself be part of the copy, and an untagged one (a resume seed, in a
///   session that is no fork) defines no inheritance;
/// * historical logs carry the inherited event count as the header's
///   `seedLength`, so an event with `seq` below it is inherited.
///
/// A seeded log missing its tagged marker (a fork killed while seeding) is
/// told apart by time instead: a session spent nothing before it existed.
enum SeedCut {
    /// Not seeded: nothing inherited.
    None,
    /// Inherited lines are the ones before this line index.
    BeforeLine(usize),
    /// Inherited events are the ones whose `seq` is below this.
    BeforeSeq(u64),
    /// Seeded, but no cut found: anything older than the session's creation.
    BeforeCreation,
}

impl SeedCut {
    fn of(lines: impl Iterator<Item = String>) -> Self {
        let mut lines = lines
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty());
        let Some(header) = lines
            .next()
            .and_then(|(_, line)| serde_json::from_str::<Value>(line.trim()).ok())
            .filter(|header| header.get("type").and_then(Value::as_str) == Some("session"))
        else {
            return Self::None;
        };
        if let Some(count) = header
            .get("seedLength")
            .and_then(Value::as_u64)
            .filter(|count| *count > 0)
        {
            return Self::BeforeSeq(count);
        }
        if header.get("isSeeded").and_then(Value::as_bool) != Some(true) {
            return Self::None;
        }
        lines
            .filter(|(_, line)| line.contains("\"session/end-seed\""))
            .filter_map(|(idx, line)| {
                let value: Value = serde_json::from_str(line.trim()).ok()?;
                (value.get("type").and_then(Value::as_str) == Some("session/end-seed")
                    && value.pointer("/data/inherited").and_then(Value::as_bool) == Some(true))
                .then_some(idx)
            })
            .last()
            .map_or(Self::BeforeCreation, Self::BeforeLine)
    }

    /// Whether the event on `line_idx` is part of the copy.
    fn inherits(&self, line_idx: usize, event: &Value, created_at: Option<DateTime<Utc>>) -> bool {
        match self {
            Self::None => false,
            Self::BeforeLine(cut) => line_idx < *cut,
            Self::BeforeSeq(count) => event
                .get("seq")
                .and_then(Value::as_u64)
                .is_some_and(|seq| seq < *count),
            Self::BeforeCreation => event_millis(event)
                .zip(created_at)
                .is_some_and(|(at, created)| at < created),
        }
    }
}

/// List immediate sub-directories of `dir` (empty when `dir` is missing or not
/// a directory). Shallow by design — the layout is exactly two levels deep.
fn read_subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse_session_events(text: &str, attachments: Option<&Path>) -> SessionParse {
        parse_session_lines(|| text.lines().map(str::to_owned), attachments)
    }

    #[test]
    fn resolve_home_prefers_env_override() {
        assert_eq!(
            resolve_dsh_home_from(
                Some(OsString::from("/tmp/custom-dsh")),
                Some(PathBuf::from("/home/demo")),
            ),
            PathBuf::from("/tmp/custom-dsh")
        );
        assert_eq!(
            resolve_dsh_home_from(None, Some(PathBuf::from("/home/demo"))),
            PathBuf::from("/home/demo/.dsh")
        );
        // An empty env value must not produce an empty base path.
        assert_eq!(
            resolve_dsh_home_from(Some(OsString::new()), Some(PathBuf::from("/home/demo"))),
            PathBuf::from("/home/demo/.dsh")
        );
        // Upstream `resolveDshHome` treats a WHITESPACE-only override as unset
        // too ("a blank override never resolves the home to the cwd").
        assert_eq!(
            resolve_dsh_home_from(Some(OsString::from("   ")), Some(PathBuf::from("/home/demo"))),
            PathBuf::from("/home/demo/.dsh")
        );
        // ... and expands a leading `~` (`expandHomePath`) before use, so a
        // `DSH_HOME=~/custom` names the same directory for codeg as for the
        // agent instead of a literal `./~/custom`.
        assert_eq!(
            resolve_dsh_home_from(
                Some(OsString::from("~/custom-dsh")),
                Some(PathBuf::from("/home/demo")),
            ),
            PathBuf::from("/home/demo/custom-dsh")
        );
        assert_eq!(
            resolve_dsh_home_from(Some(OsString::from("~")), Some(PathBuf::from("/home/demo"))),
            PathBuf::from("/home/demo")
        );
        // `~user` is NOT a prefix upstream expands — kept verbatim.
        assert_eq!(
            resolve_dsh_home_from(Some(OsString::from("~root/x")), Some(PathBuf::from("/home/demo"))),
            PathBuf::from("~root/x")
        );
    }

    #[test]
    fn resolve_agents_home_prefers_env_override() {
        assert_eq!(
            resolve_dsh_agents_home_from(
                Some(OsString::from("/tmp/shared-agents")),
                Some(PathBuf::from("/home/demo")),
            ),
            PathBuf::from("/tmp/shared-agents")
        );
        assert_eq!(
            resolve_dsh_agents_home_from(None, Some(PathBuf::from("/home/demo"))),
            PathBuf::from("/home/demo/.agents")
        );
        assert_eq!(
            resolve_dsh_agents_home_from(Some(OsString::new()), Some(PathBuf::from("/home/demo"))),
            PathBuf::from("/home/demo/.agents")
        );
    }

    #[test]
    fn resolve_sessions_root_mirrors_adapter_chain() {
        // Explicit sessions root wins over everything.
        assert_eq!(
            resolve_deepseek_sessions_root_from(
                Some(OsString::from("/data/ds-sessions")),
                Some(OsString::from("/tmp/dsh")),
                Some(PathBuf::from("/home/demo")),
            ),
            PathBuf::from("/data/ds-sessions")
        );
        // Else $DSH_HOME/sessions.
        assert_eq!(
            resolve_deepseek_sessions_root_from(
                None,
                Some(OsString::from("/tmp/dsh")),
                Some(PathBuf::from("/home/demo")),
            ),
            PathBuf::from("/tmp/dsh/sessions")
        );
        // Else ~/.dsh/sessions.
        assert_eq!(
            resolve_deepseek_sessions_root_from(None, None, Some(PathBuf::from("/home/demo"))),
            PathBuf::from("/home/demo/.dsh/sessions")
        );
    }

    fn header_line(cwd: &str) -> String {
        json!({
            "type": "session",
            "version": 0,
            "id": "0126397e-97b1-4420-a564-bffe4453915b",
            "createdAt": 1_786_708_736_990_i64,
            "cwd": cwd,
            "delegationDepth": 0
        })
        .to_string()
    }

    fn v4_header_line(cwd: &str) -> String {
        json!({
            "type": "session",
            "version": 4,
            "id": "0126397e-97b1-4420-a564-bffe4453915b",
            "createdAt": 1_786_708_736_990_i64,
            "cwd": cwd,
            "delegationDepth": 0,
            "agentPreset": "standard"
        })
        .to_string()
    }

    fn event(event_type: &str, seq: u64, time: i64, data: Value) -> String {
        json!({"type": event_type, "seq": seq, "time": time, "data": data}).to_string()
    }

    /// A faithful miniature of a real session: one turn with a user prompt, a
    /// plugin context snapshot, a reasoning + tool-call step, its result, and a
    /// closing text step.
    fn sample_log() -> String {
        let user = event(
            "user/message",
            4,
            1_786_708_737_018,
            json!({
                "content": [{"type": "text", "text": "读一下 /tmp/target.txt"}],
                "source": {"kind": "user"},
                "role": "user",
                "id": "u-1"
            }),
        );
        let plugin = event(
            "user/message",
            5,
            1_786_708_737_019,
            json!({
                "content": [{"type": "text", "text": "Current runtime context."}],
                "source": {"kind": "plugin", "plugin": "@deepseek-ai/dsh-system-prompt"},
                "role": "user",
                "id": "u-2"
            }),
        );
        [
            header_line("/Users/demo/project"),
            event("turn/start", 1, 1_786_708_737_006, json!({"turn": 1})),
            event("step/start", 3, 1_786_708_737_017, json!({"turn": 1, "step": 1})),
            user,
            plugin,
            event(
                "session/title",
                6,
                1_786_708_737_020,
                json!({"title": "读一下 /tmp/target.txt", "messageSeqs": [4], "source": {"kind": "fallback"}}),
            ),
            event(
                "request/header",
                7,
                1_786_708_737_022,
                json!({"header": {"config": {"provider": "deepseek-official", "model": "deepseek-v4-flash", "maxTokens": 256_000, "reasoningEffort": "high"}}, "reason": "initial"}),
            ),
            event(
                "request/context",
                8,
                1_786_708_737_023,
                json!({"provider": "deepseek-official", "model": "deepseek-v4-flash", "contextWindow": 1_000_000}),
            ),
            event(
                "assistant/message",
                29,
                1_786_708_738_169,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "role": "assistant",
                        "content": [
                            {"type": "reasoning", "text": "先读文件。"},
                            {"type": "tool-call", "id": "call_1", "name": "read", "arguments": "{\"file_path\": \"/tmp/target.txt\"}"}
                        ],
                        "source": {"kind": "model", "provider": "deepseek-official", "model": "deepseek-v4-flash"},
                        "id": "a-1"
                    },
                    "usage": {"inputTokens": 1514, "outputTokens": 49, "cacheReadTokens": 1792, "reasoningTokens": 12}
                }),
            ),
            event(
                "tool/call",
                30,
                1_786_708_738_172,
                json!({"turn": 1, "step": 1, "callId": "call_1", "name": "read", "arguments": "{\"file_path\": \"/tmp/target.txt\"}"}),
            ),
            event(
                "tool/result",
                31,
                1_786_708_738_183,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "source": {"kind": "tool", "callId": "call_1"},
                        "content": [{
                            "type": "tool-result",
                            "toolCallId": "call_1",
                            "content": [{"type": "text", "text": "<content>hello</content>"}],
                            "isError": false
                        }],
                        "role": "user",
                        "id": "t-1"
                    },
                    "meta": {"path": "/tmp/target.txt"}
                }),
            ),
            event(
                "assistant/message",
                40,
                1_786_708_739_000,
                json!({
                    "turn": 1, "step": 2,
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": "文件内容是 hello。"}],
                        "source": {"kind": "model", "provider": "deepseek-official", "model": "deepseek-v4-flash"},
                        "id": "a-2"
                    },
                    "usage": {"inputTokens": 111, "outputTokens": 100, "cacheReadTokens": 5248, "reasoningTokens": 0}
                }),
            ),
            event("turn/end", 41, 1_786_708_739_100, json!({"turn": 1, "reason": {"kind": "completed"}})),
            event("session/end-seed", 42, 1_786_708_739_101, json!({})),
        ]
        .join("\n")
    }

    #[test]
    fn parses_a_full_turn_with_usage_duration_and_title() {
        let sp = parse_session_events(&sample_log(), None);

        assert_eq!(sp.cwd.as_deref(), Some("/Users/demo/project"));
        assert_eq!(sp.delegation_depth, 0);
        assert_eq!(sp.title.as_deref(), Some("读一下 /tmp/target.txt"));
        assert_eq!(sp.model.as_deref(), Some("deepseek-v4-flash"));
        assert_eq!(sp.context_window, Some(1_000_000));
        // Latest step's input side, never the per-turn sum.
        assert_eq!(sp.last_step_input_side, Some(111 + 5248));

        // One user turn + ONE assistant turn per log turn (the plugin context
        // snapshot is filtered).
        assert_eq!(sp.turns.len(), 2);
        assert!(matches!(sp.turns[0].role, TurnRole::User));
        assert_eq!(sp.turns[0].blocks.len(), 1);
        assert!(matches!(
            &sp.turns[0].blocks[0],
            ContentBlock::Text { text } if text == "读一下 /tmp/target.txt"
        ));

        let assistant = &sp.turns[1];
        assert!(matches!(assistant.role, TurnRole::Assistant));
        assert_eq!(assistant.model.as_deref(), Some("deepseek-v4-flash"));
        // reasoning → Thinking, tool-call → ToolUse, result → ToolResult,
        // closing text → Text, in stream order.
        assert_eq!(assistant.blocks.len(), 4);
        assert!(
            matches!(&assistant.blocks[0], ContentBlock::Thinking { text } if text == "先读文件。")
        );
        assert!(matches!(
            &assistant.blocks[1],
            ContentBlock::ToolUse { tool_use_id: Some(id), tool_name, input_preview: Some(input), .. }
                if id == "call_1" && tool_name == "read" && input.contains("/tmp/target.txt")
        ));
        assert!(matches!(
            &assistant.blocks[2],
            ContentBlock::ToolResult { tool_use_id: Some(id), output_preview: Some(out), is_error: false, .. }
                if id == "call_1" && out.contains("hello")
        ));
        assert!(
            matches!(&assistant.blocks[3], ContentBlock::Text { text } if text == "文件内容是 hello。")
        );

        // Steps SUMMED into the turn.
        let usage = assistant.usage.as_ref().expect("usage");
        assert_eq!(usage.input_tokens, 1514 + 111);
        assert_eq!(usage.output_tokens, 49 + 100);
        assert_eq!(usage.cache_read_input_tokens, 1792 + 5248);
        assert_eq!(usage.cache_creation_input_tokens, 0);

        // turn/start (…737_006) → turn/end (…739_100).
        assert_eq!(assistant.duration_ms, Some(2094));
        assert_eq!(
            assistant.completed_at,
            DateTime::from_timestamp_millis(1_786_708_739_100)
        );

        // The fork point is the message that OPENED the turn (`a-1`, whose only
        // blocks are reasoning + a tool call), not the later one that carried
        // the prose. Both resolve to the same log turn upstream, and naming the
        // first is what `parsers::claude` does too.
        assert_eq!(assistant.agent_message_id.as_deref(), Some("a-1"));
        // The user turn names its rewind point: the `user/message` id that
        // opened the log turn (`_session/rewind` cursor `before:u-1`).
        assert_eq!(sp.turns[0].agent_message_id.as_deref(), Some("u-1"));

        // user prompt + assistant text message.
        assert_eq!(sp.message_count, 2);
        assert_eq!(
            sp.created_at,
            DateTime::from_timestamp_millis(1_786_708_736_990)
        );
    }

    /// Each log turn keeps its OWN opening message id — a turn must not inherit
    /// the previous one's, which would fork at the wrong place silently.
    #[test]
    fn each_turn_carries_its_own_opening_message_id() {
        let step = |seq: u64, time: i64, turn: u64, step: u64, id: &str, text: &str| {
            event(
                "assistant/message",
                seq,
                time,
                json!({
                    "turn": turn, "step": step,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": text}], "source": {"kind": "model", "model": "deepseek-v4"}, "id": id}
                }),
            )
        };
        let log = [
            header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            step(2, 1_100, 1, 1, "a-1", "first"),
            event("turn/end", 3, 1_200, json!({"turn": 1})),
            event("turn/start", 4, 2_000, json!({"turn": 2})),
            step(5, 2_100, 2, 1, "b-1", "second"),
            step(6, 2_200, 2, 2, "b-2", " and more"),
            event("turn/end", 7, 2_300, json!({"turn": 2})),
        ]
        .join("\n");

        let sp = parse_session_events(&log, None);
        assert_eq!(sp.turns.len(), 2);
        assert_eq!(sp.turns[0].agent_message_id.as_deref(), Some("a-1"));
        // Turn 2's later step must not overwrite the id its first step set.
        assert_eq!(sp.turns[1].agent_message_id.as_deref(), Some("b-1"));
    }

    /// A turn whose first rendered block came from a tool result (a log read
    /// from a truncated prefix) still adopts the id of the next assistant
    /// message in the same turn.
    #[test]
    fn a_turn_opened_by_a_tool_result_still_adopts_a_later_message_id() {
        let log = [
            header_line("/w"),
            event(
                "tool/result",
                1,
                1_000,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "source": {"kind": "tool", "callId": "call_1"},
                        "content": [{"type": "tool-result", "toolCallId": "call_1", "content": [{"type": "text", "text": "out"}], "isError": false}],
                        "role": "user", "id": "t-1"
                    }
                }),
            ),
            event(
                "assistant/message",
                2,
                1_100,
                json!({
                    "turn": 1, "step": 2,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "done"}], "source": {"kind": "model", "model": "deepseek-v4"}, "id": "a-2"}
                }),
            ),
            event("turn/end", 3, 1_200, json!({"turn": 1})),
        ]
        .join("\n");

        let sp = parse_session_events(&log, None);
        assert_eq!(sp.turns.len(), 1);
        assert_eq!(sp.turns[0].agent_message_id.as_deref(), Some("a-2"));
    }

    /// No usable id in the log leaves the field honestly empty — an empty
    /// string would be an id the adapter cannot match while claiming it can,
    /// and `acp::fork` forks by content fingerprint in that case instead.
    #[test]
    fn a_message_without_an_id_leaves_the_fork_point_unnamed() {
        let log = [
            header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "assistant/message",
                2,
                1_100,
                json!({
                    "turn": 1, "step": 1,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "hi"}], "source": {"kind": "model", "model": "deepseek-v4"}, "id": "  "}
                }),
            ),
            event("turn/end", 3, 1_200, json!({"turn": 1})),
        ]
        .join("\n");

        let sp = parse_session_events(&log, None);
        assert_eq!(sp.turns.len(), 1);
        assert_eq!(sp.turns[0].agent_message_id, None);
    }

    #[test]
    fn aborted_turn_without_end_keeps_honest_clocks() {
        let log = [
            header_line("/Users/demo/project"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "user/message",
                2,
                1_010,
                json!({"content": [{"type": "text", "text": "hi"}], "source": {"kind": "user"}, "role": "user", "id": "u"}),
            ),
            event(
                "assistant/message",
                3,
                1_500,
                json!({
                    "turn": 1, "step": 1,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "part"}], "source": {"kind": "model", "model": "deepseek-v4"}, "id": "a"},
                    "usage": {"inputTokens": 10, "outputTokens": 5, "cacheReadTokens": 0}
                }),
            ),
            // Killed mid-flight: no turn/end, no session/end-seed.
        ]
        .join("\n");

        let sp = parse_session_events(&log, None);
        assert_eq!(sp.turns.len(), 2);
        let assistant = &sp.turns[1];
        // Usage still flushed at EOF; clocks stay honest.
        assert_eq!(assistant.usage.as_ref().unwrap().input_tokens, 10);
        assert_eq!(assistant.completed_at, None);
        assert_eq!(assistant.duration_ms, None);
        // The header model fallback comes from the assistant message source.
        assert_eq!(sp.model.as_deref(), Some("deepseek-v4"));
    }

    #[test]
    fn tool_error_results_are_flagged() {
        let log = [
            header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "tool/result",
                2,
                1_100,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "source": {"kind": "tool", "callId": "c1"},
                        "content": [{"type": "tool-result", "toolCallId": "c1", "content": [{"type": "text", "text": "Error: MCP error -32001: Request timed out"}], "isError": true}],
                        "role": "user", "id": "t"
                    }
                }),
            ),
        ]
        .join("\n");
        let sp = parse_session_events(&log, None);
        assert_eq!(sp.turns.len(), 1);
        assert!(matches!(
            &sp.turns[0].blocks[0],
            ContentBlock::ToolResult { is_error: true, output_preview: Some(out), .. }
                if out.contains("timed out")
        ));
    }

    /// Session-format v4 (DSH 0.2.x) turns a tool result into a first-class
    /// `role: "tool"` message: `toolCallId` / `content[]` / `isError` sit on
    /// the message, and the released-v3 `tool-result` wrapper block is gone. A
    /// parser that only knows the wrapper renders the call with an EMPTY
    /// output and never flags the error.
    #[test]
    fn parses_v4_first_class_tool_results() {
        let log = [
            v4_header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "tool/result",
                2,
                1_100,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "role": "tool",
                        "source": {"kind": "tool", "callId": "call_1"},
                        "toolCallId": "call_1",
                        "content": [{"type": "text", "text": "<content>hello</content>"}],
                        "isError": false,
                        "id": "t-1"
                    }
                }),
            ),
            event(
                "tool/result",
                3,
                1_200,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "role": "tool",
                        "source": {"kind": "tool", "callId": "call_2"},
                        "toolCallId": "call_2",
                        "content": [{"type": "text", "text": "Error: MCP error -32001: Request timed out"}],
                        "isError": true,
                        "id": "t-2"
                    }
                }),
            ),
            event("turn/end", 4, 1_300, json!({"turn": 1})),
        ]
        .join("\n");

        let sp = parse_session_events(&log, None);
        assert_eq!(sp.turns.len(), 1);
        assert!(matches!(
            &sp.turns[0].blocks[0],
            ContentBlock::ToolResult { tool_use_id: Some(id), output_preview: Some(out), is_error: false, .. }
                if id == "call_1" && out.contains("hello")
        ));
        assert!(matches!(
            &sp.turns[0].blocks[1],
            ContentBlock::ToolResult { tool_use_id: Some(id), output_preview: Some(out), is_error: true, .. }
                if id == "call_2" && out.contains("timed out")
        ));
    }

    /// A v4 result whose message omits `toolCallId` still resolves its identity
    /// through `message.source.callId` — the fallback the released-v3 wrapper
    /// never exercised, because the wrapper always carried the id.
    #[test]
    fn parses_v4_tool_results_without_message_tool_call_id() {
        let log = [
            v4_header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "tool/result",
                2,
                1_100,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "role": "tool",
                        "source": {"kind": "tool", "callId": "call_from_source"},
                        "content": [{"type": "text", "text": "out"}],
                        "isError": false,
                        "id": "t-1"
                    }
                }),
            ),
            event("turn/end", 3, 1_200, json!({"turn": 1})),
        ]
        .join("\n");

        let sp = parse_session_events(&log, None);
        assert!(matches!(
            &sp.turns[0].blocks[0],
            ContentBlock::ToolResult { tool_use_id: Some(id), output_preview: Some(out), .. }
                if id == "call_from_source" && out == "out"
        ));
    }

    /// Session-format v4 drops the v3 `{kind: "plugin", plugin}` source and
    /// names each producer instead (`runtime-context`, `skill-catalog`,
    /// `plan-mode`, `compact-checkpoint`, …); deepseek-acp 0.11.0 writes the
    /// first two on every first turn, and its v3→v4 migration rewrites old
    /// logs the same way. None of them is something the user said, and v4's
    /// `developer/message` is model plumbing too, so only `kind: "user"`
    /// reaches the transcript, the title and the message count.
    #[test]
    fn v4_named_injection_sources_stay_out_of_the_transcript() {
        let injected = |seq: u64, source: Value, text: &str| {
            event(
                "user/message",
                seq,
                1_000 + seq as i64,
                json!({
                    "content": [{"type": "text", "text": text}],
                    "source": source,
                    "role": "user",
                    "id": format!("u-{seq}")
                }),
            )
        };
        let log = [
            v4_header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            injected(2, json!({"kind": "user"}), "say hi"),
            injected(
                3,
                json!({"kind": "runtime-context", "form": "snapshot", "sections": []}),
                "<system-reminder>Current working directory</system-reminder>",
            ),
            injected(
                4,
                json!({"kind": "skill-catalog", "form": "catalog", "entries": []}),
                "<system-reminder>A skill is a reusable set</system-reminder>",
            ),
            injected(5, json!({"kind": "plan-mode"}), "Plan mode is active"),
            injected(6, json!({"kind": "compact-checkpoint"}), "Summary of earlier turns"),
            event(
                "developer/message",
                7,
                1_007,
                json!({"message": {"role": "developer", "content": [{"type": "text", "text": "internal"}], "id": "d-1"}}),
            ),
            event(
                "assistant/message",
                8,
                1_008,
                json!({
                    "turn": 1, "step": 1,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "hi there"}], "source": {"kind": "model", "model": "deepseek-flash"}, "id": "a-1"}
                }),
            ),
            event("turn/end", 9, 1_009, json!({"turn": 1, "reason": {"kind": "completed"}})),
        ]
        .join("\n");

        let sp = parse_session_events(&log, None);
        let user_texts: Vec<&str> = sp
            .turns
            .iter()
            .filter(|t| matches!(t.role, TurnRole::User))
            .flat_map(|t| t.blocks.iter())
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(user_texts, ["say hi"]);
        assert_eq!(sp.first_user_text.as_deref(), Some("say hi"));
        assert_eq!(sp.turns.len(), 2, "{:?}", sp.turns);
    }

    /// DSH 0.2.x reports prompt-cache writes as `cacheWriteTokens` (the key is
    /// optional in v3 and v4 alike); the counter must reach the turn rather
    /// than being dropped as an unknown key, whatever the header version.
    #[test]
    fn cache_write_tokens_reach_the_turn_in_any_generation() {
        let step = |usage: Value| {
            event(
                "assistant/message",
                2,
                1_100,
                json!({
                    "turn": 1, "step": 1,
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "ok"}], "source": {"kind": "model", "model": "deepseek-v4"}, "id": "a-1"},
                    "usage": usage
                }),
            )
        };
        for header in [header_line("/w"), v4_header_line("/w")] {
            let log = [
                header.clone(),
                event("turn/start", 1, 1_000, json!({"turn": 1})),
                step(json!({"inputTokens": 10, "outputTokens": 5, "cacheReadTokens": 2, "cacheWriteTokens": 7})),
                event("turn/end", 3, 1_200, json!({"turn": 1})),
            ]
            .join("\n");
            let sp = parse_session_events(&log, None);
            let usage = sp.turns[0].usage.as_ref().expect("usage");
            assert_eq!(usage.input_tokens, 10);
            assert_eq!(usage.cache_creation_input_tokens, 7);
            assert_eq!(usage.cache_read_input_tokens, 2);

            // A step whose only non-zero counter is the cache write still
            // reports usage instead of reading as "no usage".
            let log = [
                header,
                event("turn/start", 1, 1_000, json!({"turn": 1})),
                step(json!({"inputTokens": 0, "outputTokens": 0, "cacheWriteTokens": 7})),
                event("turn/end", 3, 1_200, json!({"turn": 1})),
            ]
            .join("\n");
            let sp = parse_session_events(&log, None);
            let usage = sp.turns[0].usage.as_ref().expect("cache-write-only usage");
            assert_eq!(usage.cache_creation_input_tokens, 7);
        }
    }

    #[test]
    fn oversized_tool_arguments_stay_valid_json() {
        let long_task = "长".repeat(DEEPSEEK_TOOL_INPUT_CAP);
        let arguments =
            json!({"agent_type": "codex", "task": long_task, "working_dir": "/w"}).to_string();
        assert!(arguments.len() > DEEPSEEK_TOOL_INPUT_CAP);

        let preview = deepseek_tool_input_preview(&arguments).expect("preview");
        assert!(preview.len() <= DEEPSEEK_TOOL_INPUT_CAP);
        let parsed: Value = serde_json::from_str(&preview).expect("valid JSON");
        assert_eq!(parsed["agent_type"], "codex");
        assert_eq!(parsed["working_dir"], "/w");

        // Small arguments pass through byte-identical.
        let small = "{\"file_path\": \"/tmp/a\"}";
        assert_eq!(deepseek_tool_input_preview(small).as_deref(), Some(small));
    }

    /// Two separately-encoded frames concatenated — the exact shape the
    /// append-only writer produces — which must decode as one stream. The split
    /// point is arbitrary (frames carry bytes, not lines).
    fn zstd_frames(log: &str) -> Vec<u8> {
        let raw = log.as_bytes();
        let split = raw.len() / 2;
        let mut bytes = zstd::stream::encode_all(&raw[..split], 0).expect("frame 1");
        bytes.extend(zstd::stream::encode_all(&raw[split..], 0).expect("frame 2"));
        bytes
    }

    /// Write EXACTLY ONE file, named exactly `filename`, into
    /// `<dir>/<bucket>/<id>/`. One call must never leave a second generation
    /// behind: a test that means to stage a lone v3 would otherwise be passing
    /// on a v0 companion nobody asked for.
    fn write_log_bytes(dir: &Path, bucket: &str, id: &str, filename: &str, bytes: &[u8]) -> PathBuf {
        let session_dir = dir.join(bucket).join(id);
        fs::create_dir_all(&session_dir).expect("mkdir");
        let path = session_dir.join(filename);
        fs::write(&path, bytes).expect("write log");
        path
    }

    /// Same, encoding chosen by the name: `.zstd` gets the two-frame shape,
    /// anything else lands verbatim.
    fn write_log(dir: &Path, bucket: &str, id: &str, filename: &str, log: &str) -> PathBuf {
        if filename.ends_with(".zstd") {
            write_log_bytes(dir, bucket, id, filename, &zstd_frames(log))
        } else {
            write_log_bytes(dir, bucket, id, filename, log.as_bytes())
        }
    }

    fn write_session(dir: &Path, bucket: &str, id: &str, log: &str, compressed: bool) {
        let filename = if compressed {
            "session.jsonl.zstd"
        } else {
            "session.jsonl"
        };
        write_log(dir, bucket, id, filename, log);
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("deepseek-parser-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    /// A minimal listable log with one user turn per entry in `texts`. Two
    /// generations staged in one directory are told apart by which text comes
    /// back — a turn COUNT alone would pass while reading the stale file.
    fn tagged_log(texts: &[&str]) -> String {
        let mut lines = vec![header_line("/w")];
        for (index, text) in texts.iter().enumerate() {
            let turn = index as u64 + 1;
            let base = turn * 10;
            lines.push(event("turn/start", base, 1_000 + base as i64, json!({"turn": turn})));
            lines.push(event(
                "user/message",
                base + 1,
                1_001 + base as i64,
                json!({
                    "content": [{"type": "text", "text": text}],
                    "source": {"kind": "user"},
                    "role": "user",
                    "id": format!("u-{turn}")
                }),
            ));
            lines.push(event(
                "turn/end",
                base + 2,
                1_002 + base as i64,
                json!({"turn": turn, "reason": {"kind": "completed"}}),
            ));
        }
        lines.join("\n")
    }

    /// Every user-turn text of a parsed detail, in order.
    fn user_texts(detail: &ConversationDetail) -> Vec<String> {
        detail
            .turns
            .iter()
            .filter(|turn| matches!(turn.role, TurnRole::User))
            .flat_map(|turn| turn.blocks.iter())
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn its_own_record_says_which_prompts_it_got() {
        let dir = scratch_dir("record");
        let log = r#"{"type":"user/message","data":{"content":[{"type":"text","text":"Do. cd-1"}]}}"#;
        for (id, filename) in [("s-1", "session.v4.jsonl.zstd"), ("s-2", "session.v4.jsonl")] {
            write_log(&dir, "b", id, filename, &format!("{log}\n"));
            let parser = DeepSeekParser::with_base_dir(dir.clone());
            assert_eq!(parser.own_record_contains(id, "cd-1"), Some(true), "{filename}");
            assert_eq!(parser.own_record_contains(id, "cd-2"), Some(false), "{filename}");
            assert_eq!(parser.own_record_contains("s-3", "cd-1"), None);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lists_and_loads_a_zstd_multi_frame_session() {
        let dir = std::env::temp_dir().join(format!("deepseek-parser-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let id = "0126397e-97b1-4420-a564-bffe4453915b";
        write_session(&dir, "--Users-demo-project--", id, &sample_log(), true);

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let conversations = parser.list_conversations().expect("list");
        assert_eq!(conversations.len(), 1);
        let summary = &conversations[0];
        assert_eq!(summary.id, id);
        assert_eq!(summary.agent_type, AgentType::DeepSeek);
        assert_eq!(summary.folder_path.as_deref(), Some("/Users/demo/project"));
        assert_eq!(summary.folder_name.as_deref(), Some("project"));
        assert_eq!(summary.title.as_deref(), Some("读一下 /tmp/target.txt"));
        assert_eq!(summary.model.as_deref(), Some("deepseek-v4-flash"));
        assert_eq!(summary.message_count, 2);

        let detail = parser.get_conversation(id).expect("detail");
        assert_eq!(detail.turns.len(), 2);
        let stats = detail.session_stats.expect("stats");
        assert_eq!(stats.context_window_used_tokens, Some(111 + 5248));
        assert_eq!(stats.context_window_max_tokens, Some(1_000_000));
        let total = stats.total_usage.expect("usage");
        assert_eq!(total.input_tokens, 1514 + 111);
        assert_eq!(total.output_tokens, 49 + 100);

        let _ = fs::remove_dir_all(&dir);
    }

    // ── 0.9.0: generation-addressed log filenames ───────────────────────
    //
    // `deepseek-acp` 0.9.0 renamed the log to `session.v3.jsonl.zstd`. Reading
    // only the generation-0 name made every session it wrote list as absent and
    // render with zero turns, and made a MIGRATED session render frozen at the
    // migration point, because the migration leaves its predecessor on disk.

    const GEN_ID: &str = "0126397e-97b1-4420-a564-bffe4453915b";

    #[test]
    fn lists_and_loads_a_session_written_under_a_later_generation() {
        let dir = scratch_dir("gen-v3");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.v3.jsonl.zstd",
            &tagged_log(&["v3 only"]),
        );

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let conversations = parser.list_conversations().expect("list");
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].id, GEN_ID);

        // Content, not just "the call returned": `build_detail` answers with an
        // empty default when the log cannot be read, so `expect` never fires.
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        assert_eq!(user_texts(&detail), vec!["v3 only".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    /// A write open migrates the log and publishes the successor WITHOUT
    /// deleting the source, so both names sit in one directory and the older
    /// one is frozen at the migration point. Reading it would show a truncated
    /// history as if it were current — silently.
    #[test]
    fn a_retained_predecessor_never_wins_over_the_published_successor() {
        let dir = scratch_dir("gen-retained");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.jsonl.zstd",
            &tagged_log(&["old"]),
        );
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.v3.jsonl.zstd",
            &tagged_log(&["new-1", "new-2"]),
        );

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        assert_eq!(
            user_texts(&detail),
            vec!["new-1".to_string(), "new-2".to_string()]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_canonical_generation_names_are_selected() {
        assert_eq!(
            parse_generation_log_filename("session.jsonl"),
            Some((0, LogEncoding::Raw))
        );
        assert_eq!(
            parse_generation_log_filename("session.jsonl.zstd"),
            Some((0, LogEncoding::Zstd))
        );
        assert_eq!(
            parse_generation_log_filename("session.v3.jsonl.zstd"),
            Some((3, LogEncoding::Zstd))
        );
        assert_eq!(
            parse_generation_log_filename("session.v12.jsonl"),
            Some((12, LogEncoding::Raw))
        );
        // The accepted band runs all the way to upstream's ceiling. A generation
        // codeg's integer cannot hold would stop being a generation, and a
        // retained predecessor beside it would win — so the width is not a
        // cosmetic choice, and `u32` (4_294_967_295) would already be too narrow.
        assert_eq!(
            parse_generation_log_filename("session.v4294967296.jsonl.zstd"),
            Some((4_294_967_296, LogEncoding::Zstd))
        );
        assert_eq!(
            parse_generation_log_filename("session.v9007199254740991.jsonl.zstd"),
            Some((9_007_199_254_740_991, LogEncoding::Zstd))
        );
        for name in [
            // Upstream spells these out as NOT canonical.
            "session.v0.jsonl.zstd",
            "session.v03.jsonl.zstd",
            "session.V3.jsonl.zstd",
            "SESSION.jsonl.zstd",
            // The staging file a migration publishes through, and the lock.
            "session.migration.abc123.jsonl.zstd.tmp",
            "session.lock",
            // Neither encoding.
            "session.v3.jsonl.gz",
            "session.jsonl.zst",
            "session.v.jsonl",
            "session.v-1.jsonl",
            "session.v3.2.jsonl",
            // Past upstream's safe-integer ceiling, and past any integer at
            // all — refused, not saturated.
            "session.v9007199254740992.jsonl.zstd",
            "session.v99999999999999999999999999.jsonl.zstd",
        ] {
            assert_eq!(parse_generation_log_filename(name), None, "{name}");
        }
    }

    #[test]
    fn non_canonical_neighbours_do_not_displace_the_canonical_log() {
        let dir = scratch_dir("gen-junk");
        let session_dir = dir.join("--w--").join(GEN_ID);
        for name in [
            "session.v0.jsonl.zstd",
            "session.v03.jsonl.zstd",
            "session.V3.jsonl.zstd",
            "session.migration.abc123.jsonl.zstd.tmp",
        ] {
            // Valid content under an invalid name: accepting the name would
            // swap the answer, so this cannot pass by the file being unreadable.
            write_log(&dir, "--w--", GEN_ID, name, &tagged_log(&["junk"]));
        }
        write_log_bytes(&dir, "--w--", GEN_ID, "session.lock", b"");
        // A DIRECTORY that happens to be named like a later generation.
        fs::create_dir_all(session_dir.join("session.v9.jsonl.zstd")).expect("mkdir");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.jsonl.zstd",
            &tagged_log(&["canonical"]),
        );

        assert_eq!(
            resolve_generation_log_path(&session_dir),
            Some((session_dir.join("session.jsonl.zstd"), LogEncoding::Zstd))
        );
        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        assert_eq!(user_texts(&detail), vec!["canonical".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_a_later_generation_written_without_compression() {
        let dir = scratch_dir("gen-raw-v3");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.v3.jsonl",
            &tagged_log(&["raw-v3"]),
        );

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        assert_eq!(parser.list_conversations().expect("list").len(), 1);
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        assert_eq!(user_texts(&detail), vec!["raw-v3".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    /// The rule is "highest canonical generation", not "3".
    #[test]
    fn a_future_generation_outranks_the_current_one() {
        let dir = scratch_dir("gen-v4");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.v3.jsonl.zstd",
            &tagged_log(&["three"]),
        );
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.v4.jsonl.zstd",
            &tagged_log(&["four"]),
        );

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        assert_eq!(user_texts(&detail), vec!["four".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    /// A v3 session that a DSH 0.2.x write open migrated to v4 keeps both
    /// generations in one directory. The public parse path must pick the v4
    /// successor (highest generation) and render its first-class tool result —
    /// the exact shape a shared `$DSH_HOME/sessions` produces after a migration.
    #[test]
    fn reads_a_migrated_v4_generation_and_its_tool_result() {
        let dir = scratch_dir("gen-v4-tool-result");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.v3.jsonl.zstd",
            &tagged_log(&["three"]),
        );
        let v4_log = [
            v4_header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "user/message",
                2,
                1_010,
                json!({
                    "content": [{"type": "text", "text": "four"}],
                    "source": {"kind": "user"},
                    "role": "user",
                    "id": "u-1"
                }),
            ),
            event(
                "assistant/message",
                3,
                1_050,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "tool-call", "id": "call_1", "name": "read", "arguments": "{\"file_path\": \"/tmp/t.txt\"}"}],
                        "source": {"kind": "model", "model": "deepseek-v4"},
                        "id": "a-1"
                    },
                    "usage": {"inputTokens": 10, "outputTokens": 5, "cacheReadTokens": 2, "cacheWriteTokens": 7}
                }),
            ),
            event(
                "tool/result",
                4,
                1_100,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "role": "tool",
                        "source": {"kind": "tool", "callId": "call_1"},
                        "toolCallId": "call_1",
                        "content": [{"type": "text", "text": "<content>hello</content>"}],
                        "isError": false,
                        "id": "t-1"
                    }
                }),
            ),
            event("turn/end", 5, 1_200, json!({"turn": 1})),
        ]
        .join("\n");
        write_log(&dir, "--w--", GEN_ID, "session.v4.jsonl.zstd", &v4_log);

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        // The successor, not the retained predecessor: only v4 carries "four".
        assert_eq!(user_texts(&detail), vec!["four".to_string()]);
        let assistant = detail
            .turns
            .iter()
            .find(|turn| matches!(turn.role, TurnRole::Assistant))
            .expect("assistant turn");
        assert!(assistant.blocks.iter().any(|block| matches!(
            block,
            ContentBlock::ToolResult { tool_use_id: Some(id), output_preview: Some(out), is_error: false, .. }
                if id == "call_1" && out.contains("hello")
        )));
        // The v4 cache-write counter rides the same detail path.
        let stats = detail.session_stats.expect("stats");
        let usage = stats.total_usage.expect("usage");
        assert_eq!(usage.cache_creation_input_tokens, 7);

        let _ = fs::remove_dir_all(&dir);
    }

    /// The live-append race is handled INSIDE the selected generation: the
    /// decoded prefix of a half-written tail is the answer, never the stale
    /// predecessor sitting beside it.
    #[test]
    fn a_torn_tail_yields_the_selected_generations_prefix_not_the_predecessor() {
        let dir = scratch_dir("gen-torn");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.jsonl.zstd",
            &tagged_log(&["old"]),
        );
        let mut bytes = zstd_frames(&tagged_log(&["new"]));
        let tail = zstd::stream::encode_all(
            format!(
                "\n{}",
                event("turn/start", 50, 2_000, json!({"turn": 2}))
            )
            .as_bytes(),
            0,
        )
        .expect("tail frame");
        bytes.extend(&tail[..tail.len() / 2]);
        write_log_bytes(&dir, "--w--", GEN_ID, "session.v3.jsonl.zstd", &bytes);

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        assert_eq!(user_texts(&detail), vec!["new".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    /// An empty newest generation is an empty session, NOT a licence to show
    /// the predecessor. Upstream is explicit that retained predecessors provide
    /// no fallback, and presenting pre-migration history as current is worse
    /// than presenting nothing.
    #[test]
    fn an_empty_newest_generation_does_not_fall_back_to_the_predecessor() {
        let dir = scratch_dir("gen-empty");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.jsonl.zstd",
            &tagged_log(&["old"]),
        );
        write_log_bytes(&dir, "--w--", GEN_ID, "session.v3.jsonl.zstd", b"");

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        assert!(parser.list_conversations().expect("list").is_empty());
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        assert!(user_texts(&detail).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    /// Same rule for a newest generation that reads fine but does not DECODE —
    /// a separate branch from the empty file above, and the one an
    /// implementation that only guards `fs::read` errors would get wrong.
    #[test]
    fn an_undecodable_newest_generation_does_not_fall_back_to_the_predecessor() {
        let dir = scratch_dir("gen-garbage");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.jsonl.zstd",
            &tagged_log(&["old"]),
        );
        write_log_bytes(
            &dir,
            "--w--",
            GEN_ID,
            "session.v3.jsonl.zstd",
            b"not a zstd frame at all",
        );

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        assert!(parser.list_conversations().expect("list").is_empty());
        assert!(user_texts(&parser.get_conversation(GEN_ID).expect("detail")).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    /// And for one that cannot be read at all. Unix-only: Windows has no
    /// equivalent of clearing the read bit through `fs::set_permissions`.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_newest_generation_does_not_fall_back_to_the_predecessor() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = scratch_dir("gen-unreadable");
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.jsonl.zstd",
            &tagged_log(&["old"]),
        );
        let newest = write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.v3.jsonl.zstd",
            &tagged_log(&["new"]),
        );
        fs::set_permissions(&newest, fs::Permissions::from_mode(0o000)).expect("chmod");

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let listed = parser.list_conversations().expect("list");
        let detail = parser.get_conversation(GEN_ID).expect("detail");

        // Restore before asserting so a failure still cleans up.
        let _ = fs::set_permissions(&newest, fs::Permissions::from_mode(0o600));
        let _ = fs::remove_dir_all(&dir);

        assert!(listed.is_empty());
        assert!(user_texts(&detail).is_empty());
    }

    /// A root holding both encodings is malformed by upstream's own rule (a
    /// root belongs to one encoding). Generations are therefore compared WITHIN
    /// an encoding, and the compressed set wins — `deepseek-acp` never
    /// configures `compression`, so every generation it writes is compressed.
    #[test]
    fn a_mixed_encoding_root_reads_the_compressed_set() {
        let dir = scratch_dir("gen-mixed");
        write_log(&dir, "--w--", GEN_ID, "session.v3.jsonl", &tagged_log(&["raw"]));
        write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.jsonl.zstd",
            &tagged_log(&["zstd"]),
        );

        let session_dir = dir.join("--w--").join(GEN_ID);
        assert_eq!(
            resolve_generation_log_path(&session_dir),
            Some((session_dir.join("session.jsonl.zstd"), LogEncoding::Zstd))
        );
        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let detail = parser.get_conversation(GEN_ID).expect("detail");
        assert_eq!(user_texts(&detail), vec!["zstd".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    /// `readdir` can fail AFTER yielding entries — a stale NFS handle, a FUSE
    /// mount erroring mid-stream. Keeping what arrived would crown the retained
    /// predecessor exactly when the successor is the entry that never came, so
    /// a partial listing has to yield nothing instead — even though the
    /// predecessor is right there and perfectly readable. No temporary
    /// directory can be made to fail this way, hence the injected listing.
    #[test]
    fn a_broken_listing_does_not_fall_back_to_a_readable_predecessor() {
        let dir = scratch_dir("gen-partial-listing");
        let old = write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.jsonl.zstd",
            &tagged_log(&["old"]),
        );
        let new = write_log(
            &dir,
            "--w--",
            GEN_ID,
            "session.v3.jsonl.zstd",
            &tagged_log(&["new"]),
        );
        let session_dir = dir.join("--w--").join(GEN_ID);
        let name = |path: &Path| OsString::from(path.file_name().expect("name"));

        // Whole listing: the successor wins, as everywhere else.
        assert_eq!(
            select_generation_log(
                &session_dir,
                vec![
                    Ok((name(&old), old.clone())),
                    Ok((name(&new), new.clone())),
                ],
            ),
            Some((new.clone(), LogEncoding::Zstd))
        );
        // Truncated listing: nothing, NOT the readable predecessor.
        assert_eq!(
            select_generation_log(
                &session_dir,
                vec![
                    Ok((name(&old), old.clone())),
                    Err(std::io::Error::other("readdir failed mid-stream")),
                ],
            ),
            None
        );

        let _ = fs::remove_dir_all(&dir);
    }

    // Mid-write race: the appender's final frame can be half-written when a
    // list refresh reads the file. The complete frames before it must still
    // parse — dropping them would make a LIVE session vanish from the list.
    #[test]
    fn torn_trailing_frame_keeps_the_decoded_prefix() {
        let mut bytes =
            zstd::stream::encode_all(sample_log().as_bytes(), 0).expect("complete frame");
        let torn = zstd::stream::encode_all(
            format!(
                "\n{}",
                event("turn/start", 50, 1_786_708_740_000, json!({"turn": 2}))
            )
            .as_bytes(),
            0,
        )
        .expect("tail frame");
        bytes.extend(&torn[..torn.len() / 2]);

        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("log.jsonl.zstd");
        fs::write(&path, &bytes).expect("write the log");
        let log = SessionLog::open(&path, LogEncoding::Zstd).expect("open the log");
        let sp = parse_session_lines(|| log.lines(), None);
        assert!(!log.unreadable.get());
        assert_eq!(sp.turns.len(), 2);
        assert_eq!(sp.title.as_deref(), Some("读一下 /tmp/target.txt"));

        // Shorter for one pass only, it is no log to go by.
        for (name, encoding) in [
            ("cut.jsonl.zstd", LogEncoding::Zstd),
            ("cut.jsonl", LogEncoding::Raw),
        ] {
            let path = dir.path().join(name);
            let whole = match encoding {
                LogEncoding::Zstd => bytes.clone(),
                LogEncoding::Raw => b"{}\n{}\n".to_vec(),
            };
            fs::write(&path, &whole).expect("write the log");
            let log = SessionLog::open(&path, encoding).expect("open the log");
            fs::write(&path, &whole[..3]).expect("cut it");
            log.lines().for_each(drop);
            fs::write(&path, &whole).expect("write it again");
            log.lines().for_each(drop);
            assert!(log.unreadable.get(), "{name}");
        }
    }

    #[test]
    fn assistant_message_with_many_text_blocks_counts_once() {
        let log = [
            header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "assistant/message",
                2,
                1_500,
                json!({
                    "turn": 1, "step": 1,
                    "message": {
                        "role": "assistant",
                        "content": [
                            {"type": "text", "text": "part one"},
                            {"type": "text", "text": "part two"}
                        ],
                        "source": {"kind": "model", "model": "deepseek-v4"},
                        "id": "a"
                    }
                }),
            ),
        ]
        .join("\n");
        let sp = parse_session_events(&log, None);
        assert_eq!(sp.message_count, 1);
        assert_eq!(sp.turns[0].blocks.len(), 2);
    }

    #[test]
    fn skips_empty_plaintext_and_subagent_sessions() {
        let dir = std::env::temp_dir().join(format!("deepseek-parser-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        // Header-only session: metadata is not a conversation.
        write_session(&dir, "--w--", "empty", &header_line("/w"), false);
        // A delegated sub-agent session is not an editor conversation.
        let child = [
            json!({"type": "session", "version": 0, "id": "child", "createdAt": 1_000, "cwd": "/w", "delegationDepth": 1}).to_string(),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "user/message",
                2,
                1_010,
                json!({"content": [{"type": "text", "text": "sub"}], "source": {"kind": "user"}, "role": "user", "id": "u"}),
            ),
        ]
        .join("\n");
        write_session(&dir, "--w--", "child", &child, false);
        // A plaintext (compression: none) session IS listed. LOAD-BEARING
        // beyond its own name: this is the only pin for the UNVERSIONED raw
        // `session.jsonl`, and it is a real one — `build_summary` drops any
        // session with no content events, so breaking generation-0 raw
        // resolution makes the count below 0, not merely the content wrong.
        write_session(&dir, "--w--", "plain", &sample_log(), false);

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        let conversations = parser.list_conversations().expect("list");
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].id, "plain");

        let _ = fs::remove_dir_all(&dir);
    }

    // ── 0.6.0: image prompts ────────────────────────────────────────────

    /// A `user/message` carrying one image attachment and the given text.
    fn image_user_event(text: Option<&str>, attachment: Value) -> String {
        let mut content = Vec::new();
        if let Some(text) = text {
            content.push(json!({"type": "text", "text": text}));
        }
        content.push(json!({"type": "image", "attachment": attachment}));
        event(
            "user/message",
            2,
            1_010,
            json!({"content": content, "source": {"kind": "user"}, "role": "user", "id": "u"}),
        )
    }

    fn image_log(text: Option<&str>, attachment: Value) -> String {
        [
            header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            image_user_event(text, attachment),
        ]
        .join("\n")
    }

    /// The 1×1 PNG the fixtures stage, with its real sha256 (the store is
    /// content-addressed, so the id is the digest of these exact bytes).
    fn tiny_png() -> (Vec<u8>, String) {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let bytes = STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
            .expect("decode fixture png");
        let digest = {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(&bytes))
        };
        (bytes, digest)
    }

    fn stage_attachment(root: &Path, digest: &str, bytes: &[u8]) {
        let bucket = root.join("objects").join(&digest[..2]);
        fs::create_dir_all(&bucket).expect("create bucket");
        fs::write(bucket.join(digest), bytes).expect("write object");
    }

    // An image-only prompt ("what is wrong with this screenshot?") carries no
    // text at all. Before 0.6.0 empty text meant an empty turn, so keying the
    // skip on text alone now deletes the question and leaves its answer.
    #[test]
    fn image_only_prompt_keeps_its_user_turn() {
        let (_, digest) = tiny_png();
        let sp = parse_session_events(
            &image_log(
                None,
                json!({
                    "attachmentId": format!("sha256:{digest}"),
                    "mediaType": "image/png",
                    "bytes": 68, "width": 1, "height": 1, "name": "shot.png"
                }),
            ),
            None,
        );
        assert_eq!(sp.turns.len(), 1);
        assert!(matches!(sp.turns[0].role, TurnRole::User));
        assert_eq!(sp.message_count, 1);
        // Without an attachment root the pixels are not read, but the block
        // still names what was attached.
        assert!(
            matches!(&sp.turns[0].blocks[0], ContentBlock::Text { text } if text == "[image shot.png]"),
            "unexpected block: {:?}",
            sp.turns[0].blocks[0]
        );
    }

    #[test]
    fn detail_inlines_attachment_bytes_but_the_list_does_not() {
        let dir =
            std::env::temp_dir().join(format!("deepseek-parser-image-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (bytes, digest) = tiny_png();
        stage_attachment(&dir.join("attachments").join("v1"), &digest, &bytes);
        write_session(
            &dir,
            "--w--",
            "img",
            &image_log(
                Some("这张图里是什么？"),
                json!({
                    "attachmentId": format!("sha256:{digest}"),
                    "mediaType": "image/png",
                    "bytes": bytes.len(), "width": 1, "height": 1
                }),
            ),
            false,
        );

        let parser = DeepSeekParser::with_base_dir(dir.clone());
        // The list path never renders blocks, so it must not pay for the bytes
        // — it only has to agree that the session is worth listing.
        let conversations = parser.list_conversations().expect("list");
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].title.as_deref(), Some("这张图里是什么？"));

        let detail = parser.get_conversation("img").expect("detail");
        assert_eq!(detail.turns.len(), 1);
        let blocks = &detail.turns[0].blocks;
        assert_eq!(blocks.len(), 2, "text then image: {blocks:?}");
        assert!(matches!(&blocks[0], ContentBlock::Text { text } if text == "这张图里是什么？"));
        match &blocks[1] {
            ContentBlock::Image {
                data,
                mime_type,
                uri,
            } => {
                use base64::{engine::general_purpose::STANDARD, Engine as _};
                assert_eq!(STANDARD.decode(data).expect("valid base64"), bytes);
                assert_eq!(mime_type, "image/png");
                // No `name` on the ref, and the id is a digest rather than a
                // file name — the frontend derives `image.png` from the mime.
                assert_eq!(uri.as_deref(), None);
            }
            other => panic!("expected an inlined image, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&dir);
    }

    // The attachment store is prunable independently of the logs, so a log can
    // outlive its pixels. The turn must survive that.
    #[test]
    fn a_missing_or_oversized_attachment_degrades_to_a_note() {
        let dir = std::env::temp_dir().join(format!("deepseek-parser-gone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (bytes, digest) = tiny_png();
        let root = dir.join("attachments").join("v1");

        // Object never written.
        let gone = attachment_image_block(
            Some(&json!({
                "attachmentId": format!("sha256:{digest}"),
                "mediaType": "image/png", "bytes": 68, "width": 1, "height": 1,
                "name": "shot.png"
            })),
            Some(&root),
        );
        assert!(matches!(&gone, ContentBlock::Text { text } if text == "[image shot.png]"));

        // Present, but the ref declares more bytes than we will inline — the
        // check reads the ref, so the file is never opened.
        stage_attachment(&root, &digest, &bytes);
        let huge = attachment_image_block(
            Some(&json!({
                "attachmentId": format!("sha256:{digest}"),
                "mediaType": "image/png",
                "bytes": DEEPSEEK_MAX_INLINE_IMAGE_BYTES + 1,
                "width": 20_000, "height": 20_000
            })),
            Some(&root),
        );
        assert!(matches!(&huge, ContentBlock::Text { text } if text == "[image image/png]"));

        let _ = fs::remove_dir_all(&dir);
    }

    // The hex goes straight into a path, so a hand-edited or malformed id must
    // not become a directory traversal.
    #[test]
    fn attachment_ids_that_are_not_a_sha256_digest_are_rejected() {
        assert_eq!(
            attachment_object_hex(&format!("sha256:{}", "a".repeat(64))),
            Some("a".repeat(64))
        );
        for bad in [
            "sha256:../../../../etc/passwd",
            "sha256:",
            "sha256:AABB",
            // Right length, but uppercase hex is not what the store mints.
            &format!("sha256:{}", "A".repeat(64)),
            // Right length and charset, wrong scheme.
            &format!("sha1:{}", "a".repeat(64)),
            &"a".repeat(64),
        ] {
            assert_eq!(attachment_object_hex(bad), None, "accepted {bad}");
        }
    }

    /// One turn: a prompt and a text reply whose step reports `input` tokens.
    fn billed_turn(turn: u64, seq: u64, time: i64, input: u64) -> Vec<String> {
        vec![
            event("turn/start", seq, time, json!({"turn": turn})),
            event(
                "user/message",
                seq + 1,
                time + 1,
                json!({"content": [{"type": "text", "text": format!("q{turn}")}],
                       "source": {"kind": "user"}, "role": "user", "id": format!("u-{turn}")}),
            ),
            event(
                "assistant/message",
                seq + 2,
                time + 2,
                json!({"turn": turn, "step": 1,
                       "message": {"role": "assistant", "content": [{"type": "text", "text": format!("a{turn}")}],
                                   "source": {"kind": "model", "model": "deepseek-v4-flash"}, "id": format!("a-{turn}")},
                       "usage": {"inputTokens": input, "outputTokens": 0, "cacheReadTokens": 0}}),
            ),
            event("turn/end", seq + 3, time + 3, json!({"turn": turn})),
        ]
    }

    fn turn_input(sp: &SessionParse) -> u64 {
        sp.turns
            .iter()
            .filter_map(|t| t.usage.as_ref())
            .map(|u| u.input_tokens)
            .sum::<u64>()
            + sp.spend_elsewhere
                .iter()
                .map(|(_, u)| u.input_tokens)
                .sum::<u64>()
    }

    /// A fork's log opens with its parent's history copied up to the fork
    /// point; that seed renders, but its steps are the parent's spend. Where
    /// it ends is the format's own declaration, never the first marker seen.
    #[test]
    fn a_forks_seed_is_not_billed_to_the_fork() {
        let header = |extra: Value| {
            let mut header = json!({"type": "session", "version": 0, "id": "fork-1",
                "createdAt": 1_786_708_800_000_i64, "cwd": "/w",
                "parentSession": "parent-1", "delegationDepth": 0});
            for (key, value) in extra.as_object().expect("object") {
                header[key] = value.clone();
            }
            header.to_string()
        };

        // Historical: `seedLength` counts the inherited events by `seq`. The
        // copy holds the parent's own (resume) marker, and an event after it.
        let mut lines = vec![header(json!({"seedLength": 10}))];
        lines.extend(billed_turn(1, 1, 1_786_708_700_000, 7_000));
        lines.push(event("session/end-seed", 5, 1_786_708_700_010, json!({})));
        lines.extend(
            billed_turn(2, 6, 1_786_708_700_020, 900)
                .into_iter()
                .take(3),
        );
        lines.extend(billed_turn(3, 10, 1_786_708_810_000, 40));
        let sp = parse_session_events(&lines.join("\n"), None);
        assert_eq!(turn_input(&sp), 40);

        // Current: `isSeeded`, cut at the LAST marker tagged `inherited` — the
        // parent's own fork marker inside the copy does not end it.
        let mut lines = vec![header(json!({"isSeeded": true}))];
        lines.extend(billed_turn(1, 1, 1_786_708_700_000, 7_000));
        lines.push(event(
            "session/end-seed",
            5,
            1_786_708_700_010,
            json!({"inherited": true}),
        ));
        lines.extend(billed_turn(2, 6, 1_786_708_700_020, 900));
        lines.push(event(
            "session/end-seed",
            10,
            1_786_708_700_030,
            json!({"inherited": true}),
        ));
        lines.extend(billed_turn(3, 11, 1_786_708_810_000, 40));
        let sp = parse_session_events(&lines.join("\n"), None);
        assert_eq!(sp.turns.len(), 6, "the seed still renders");
        assert_eq!(turn_input(&sp), 40);

        // Seeded but killed before its marker: told apart by time.
        let mut lines = vec![header(json!({"isSeeded": true}))];
        lines.extend(billed_turn(1, 1, 1_786_708_700_000, 7_000));
        lines.extend(billed_turn(2, 10, 1_786_708_810_000, 40));
        let sp = parse_session_events(&lines.join("\n"), None);
        assert_eq!(turn_input(&sp), 40);

        // A session that is no fork keeps a resume seed's spend: it is its own.
        let mut lines = vec![header_line("/w")];
        lines.extend(billed_turn(1, 1, 1_786_708_737_000, 7_000));
        lines.push(event("session/end-seed", 9, 1_786_708_737_010, json!({})));
        lines.extend(billed_turn(2, 10, 1_786_708_810_000, 40));
        let sp = parse_session_events(&lines.join("\n"), None);
        assert_eq!(turn_input(&sp), 7_040);
    }

    // ── 0.6.0: context compaction ───────────────────────────────────────

    fn compaction_log(end_data: Value, with_summary: bool) -> String {
        let mut lines = vec![
            header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "compaction/start",
                2,
                1_100,
                json!({"compactionId": "c-1", "turn": 1}),
            ),
        ];
        if with_summary {
            lines.push(event(
                "compaction/summary",
                3,
                1_800,
                json!({
                    "compactionId": "c-1",
                    "summary": [{"type": "text", "text": "早先的重构讨论。"}],
                    "shadowedRange": {"start": 4, "end": 40},
                    "shadowedSeqs": [4, 5],
                    "shadowedTokenCount": 51_777,
                    "provider": "deepseek-official",
                    "model": "deepseek-v4-flash",
                    "usage": {"inputTokens": 51_777, "outputTokens": 4_616}
                }),
            ));
            // The replacement rides the plugin skip, so the summary text must
            // never surface as something the user said.
            lines.push(event(
                "user/message",
                4,
                1_810,
                json!({
                    "content": [{"type": "text", "text": "早先的重构讨论。"}],
                    "source": {"kind": "plugin", "plugin": "compact", "compactionId": "c-1"},
                    "role": "user", "id": "u-c"
                }),
            ));
        }
        lines.push(event("compaction/end", 5, 2_400, end_data));
        lines.join("\n")
    }

    /// The `contextCompaction` marker off a turn's compaction ToolUse.
    fn compaction_marker(sp: &SessionParse) -> Value {
        let block = sp
            .turns
            .iter()
            .flat_map(|t| &t.blocks)
            .find(|b| matches!(b, ContentBlock::ToolUse { tool_name, .. } if tool_name == "context_compaction"))
            .expect("no compaction ToolUse");
        match block {
            ContentBlock::ToolUse { meta, .. } => meta
                .as_ref()
                .expect("meta")
                .get("contextCompaction")
                .expect("marker")
                .clone(),
            _ => unreachable!(),
        }
    }

    #[test]
    fn a_completed_compaction_renders_the_shared_marker() {
        let sp = parse_session_events(
            &compaction_log(json!({"compactionId": "c-1", "turn": 1}), true),
            None,
        );
        let marker = compaction_marker(&sp);
        assert_eq!(marker["version"], json!(1));
        assert_eq!(marker["trigger"], json!("auto"));
        assert_eq!(marker["preTokens"], json!(51_777));
        assert_eq!(marker["postTokens"], json!(4_616));
        // `compaction/end` at 2400 closes a `compaction/start` from 1100.
        assert_eq!(marker["durationMs"], json!(1_300));
        assert!(marker.get("error").is_none());
        // The summarization request was billed, and no step carries it.
        assert_eq!(turn_input(&sp), 51_777);

        // The pair must be well-formed: an unpaired ToolUse reads as a call
        // still running.
        let blocks: Vec<_> = sp.turns.iter().flat_map(|t| &t.blocks).collect();
        assert!(blocks.iter().any(|b| matches!(
            b,
            ContentBlock::ToolResult { tool_use_id, is_error: false, .. }
                if tool_use_id.as_deref() == Some("c-1")
        )));
        // The compaction's replacement message is plugin-sourced, so no user
        // turn was invented out of the summary text.
        assert!(!sp
            .turns
            .iter()
            .any(|t| matches!(t.role, TurnRole::User)));
    }

    #[test]
    fn a_failed_compaction_reports_the_error_and_no_counts() {
        let sp = parse_session_events(
            &compaction_log(
                json!({"compactionId": "c-1", "turn": 1, "error": "summarization failed"}),
                true,
            ),
            None,
        );
        let marker = compaction_marker(&sp);
        assert_eq!(marker["error"], json!("summarization failed"));
        // A failed attempt replaced nothing — reporting a reduction it did not
        // make would be a lie told inside the failure's own label.
        assert!(marker.get("preTokens").is_none());
        assert!(marker.get("postTokens").is_none());

        assert!(sp.turns.iter().flat_map(|t| &t.blocks).any(|b| matches!(
            b,
            ContentBlock::ToolResult { is_error: true, .. }
        )));
    }

    // A log can begin after the opening marker (a fork seed, or a prefix left
    // by a half-written final frame). The compaction still gets its marker.
    #[test]
    fn a_compaction_whose_start_is_not_in_the_log_still_renders() {
        let log = [
            header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            event(
                "compaction/end",
                2,
                2_400,
                json!({"compactionId": "c-9", "turn": null, "sourceCommandId": "cmd-compact"}),
            ),
        ]
        .join("\n");
        let sp = parse_session_events(&log, None);
        let marker = compaction_marker(&sp);
        // `sourceCommandId` is upstream's own manual/auto discriminator.
        assert_eq!(marker["trigger"], json!("manual"));
        // No `start` to measure against, and no `summary` to count.
        assert!(marker.get("durationMs").is_none());
        assert!(marker.get("preTokens").is_none());
    }

    /// #948: built with an agent's launch env, the parser reads where THAT
    /// env puts the agent's files, not where codeg's own environment does.
    #[test]
    fn for_env_reads_both_roots_of_the_launch_env() {
        let env = AgentEnv::with_overrides(&[
            ("DEEPSEEK_ACP_SESSIONS_ROOT", "/relocated/ds-sessions"),
            ("DSH_HOME", "/relocated/dsh"),
        ]);
        let parser = DeepSeekParser::for_env(&env);
        assert_eq!(parser.base_dir, PathBuf::from("/relocated/ds-sessions"));
        assert_eq!(
            parser.attachments_root,
            PathBuf::from("/relocated/dsh")
                .join("attachments")
                .join("v1")
        );
    }

    // --- deepseek-acp 0.14.0: rewind tombstones and steered messages -------

    fn user_msg(seq: u64, time: i64, id: &str, text: &str) -> String {
        event(
            "user/message",
            seq,
            time,
            json!({
                "content": [{"type": "text", "text": text}],
                "source": {"kind": "user"},
                "role": "user",
                "id": id
            }),
        )
    }

    fn assistant_msg(seq: u64, time: i64, turn: u64, step: u64, id: &str, text: &str, input: u64) -> String {
        event(
            "assistant/message",
            seq,
            time,
            json!({
                "turn": turn, "step": step,
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": text}],
                    "source": {"kind": "model", "provider": "deepseek-official", "model": "deepseek-flash"},
                    "id": id
                },
                "usage": {"inputTokens": input, "outputTokens": 1, "cacheReadTokens": 0, "reasoningTokens": 0}
            }),
        )
    }

    /// The shape upstream appends on the resent turn's first step
    /// (`port/in-process.ts::materializeRewind`): `surfaceOp` and
    /// `sourceEventSeqs` are TOP-LEVEL event fields.
    fn tombstone(seq: u64, time: i64, turn: u64, start: u64, end: u64, sources: Value) -> String {
        json!({
            "type": "system/message", "seq": seq, "time": time,
            "data": {"turn": turn, "step": 1, "message": {"role": "system", "content": [], "source": {"kind": "system-prompt"}}},
            "surfaceOp": {"op": "replace", "startSeq": start, "endSeq": end},
            "sourceEventSeqs": sources
        })
        .to_string()
    }

    /// Two closed turns, then a third that resent turn 2's prompt edited. The
    /// lines after `header` are seqs 0..=9; `extra` follows from seq 10.
    fn rewind_log(extra: &[String]) -> String {
        let mut lines = vec![
            header_line("/p"),
            event("turn/start", 0, 1_000, json!({"turn": 1})),
            event("step/start", 1, 1_001, json!({"turn": 1, "step": 1})),
            user_msg(2, 1_002, "u-1", "first"),
            assistant_msg(3, 1_003, 1, 1, "a-1", "one", 10),
            event("turn/end", 4, 1_004, json!({"turn": 1, "reason": {"kind": "completed"}})),
            event("turn/start", 5, 2_000, json!({"turn": 2})),
            event("step/start", 6, 2_001, json!({"turn": 2, "step": 1})),
            user_msg(7, 2_002, "u-2", "second"),
            assistant_msg(8, 2_003, 2, 1, "a-2", "two", 20),
            event("turn/end", 9, 2_004, json!({"turn": 2, "reason": {"kind": "completed"}})),
        ];
        lines.extend(extra.iter().cloned());
        lines.join("\n")
    }

    fn resent_turn(tombstone_line: String) -> Vec<String> {
        vec![
            event("turn/start", 10, 3_000, json!({"turn": 3})),
            event("step/start", 11, 3_001, json!({"turn": 3, "step": 1})),
            tombstone_line,
            user_msg(13, 3_002, "u-2b", "second, edited"),
            assistant_msg(14, 3_003, 3, 1, "a-3", "three", 30),
            event("turn/end", 15, 3_004, json!({"turn": 3, "reason": {"kind": "completed"}})),
        ]
    }

    fn texts(sp: &SessionParse) -> Vec<String> {
        sp.turns
            .iter()
            .map(|turn| {
                turn.blocks
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn a_rewind_hides_the_withdrawn_turns_and_keeps_the_resent_one() {
        let log = rewind_log(&resent_turn(tombstone(12, 3_001, 3, 7, 8, json!([7, 8]))));
        let sp = parse_session_events(&log, None);

        assert_eq!(texts(&sp), ["first", "one", "second, edited", "three"]);
        let ids: Vec<Option<&str>> = sp.turns.iter().map(|t| t.agent_message_id.as_deref()).collect();
        assert_eq!(ids, [Some("u-1"), Some("a-1"), Some("u-2b"), Some("a-3")]);
        // The withdrawn prompt and reply are not conversation any more…
        assert_eq!(sp.message_count, 4);
        // …but their model call was billed, so it is set aside, not dropped.
        let set_aside: u64 = sp.spend_elsewhere.iter().map(|(_, u)| u.input_tokens).sum();
        assert_eq!(set_aside, 20);
        let shown: u64 = sp
            .turns
            .iter()
            .filter_map(|t| t.usage.as_ref())
            .map(|u| u.input_tokens)
            .sum();
        assert_eq!(shown, 10 + 30);
    }

    #[test]
    fn nested_rewinds_hide_the_union() {
        // Turn 4 rewinds again, this time to turn 2's ORIGINAL prompt range —
        // which already contained the first rewind's window.
        let mut extra = resent_turn(tombstone(12, 3_001, 3, 7, 8, json!([7, 8])));
        extra.extend([
            event("turn/start", 16, 4_000, json!({"turn": 4})),
            event("step/start", 17, 4_001, json!({"turn": 4, "step": 1})),
            tombstone(18, 4_001, 4, 13, 14, json!([13, 14])),
            user_msg(19, 4_002, "u-2c", "second, again"),
            assistant_msg(20, 4_003, 4, 1, "a-4", "four", 40),
            event("turn/end", 21, 4_004, json!({"turn": 4, "reason": {"kind": "completed"}})),
        ]);
        let sp = parse_session_events(&rewind_log(&extra), None);
        assert_eq!(texts(&sp), ["first", "one", "second, again", "four"]);
    }

    #[test]
    fn an_empty_replacement_of_system_nodes_is_not_a_rewind() {
        // The agent loop retires superseded system-prompt nodes with the same
        // empty `replace`; it shadows only `system/message` events.
        let mut extra = vec![
            event("turn/start", 10, 3_000, json!({"turn": 3})),
            event("step/start", 11, 3_001, json!({"turn": 3, "step": 1})),
            event("system/message", 12, 3_001, json!({"turn": 3, "step": 1, "message": {"role": "system", "content": [{"type": "text", "text": "sys"}]}})),
        ];
        extra.push(tombstone(13, 3_002, 3, 12, 12, json!([12])));
        let sp = parse_session_events(&rewind_log(&extra), None);
        assert_eq!(texts(&sp), ["first", "one", "second", "two"]);
    }

    #[test]
    fn a_compaction_replacement_is_not_a_rewind() {
        let summary = json!({
            "type": "system/message", "seq": 12, "time": 3_001,
            "data": {"turn": 3, "step": 1, "message": {"role": "system", "content": [{"type": "text", "text": "summary"}]}},
            "surfaceOp": {"op": "replace", "startSeq": 2, "endSeq": 8},
            "sourceEventSeqs": [2, 3, 7, 8]
        })
        .to_string();
        let extra = vec![
            event("turn/start", 10, 3_000, json!({"turn": 3})),
            event("step/start", 11, 3_001, json!({"turn": 3, "step": 1})),
            summary,
        ];
        let sp = parse_session_events(&rewind_log(&extra), None);
        assert_eq!(texts(&sp), ["first", "one", "second", "two"]);
    }

    #[test]
    fn a_rewind_whose_tombstone_never_landed_hides_nothing() {
        // The cut is held in memory until the next turn's first step; a
        // process that exits before then leaves the log untouched, and the
        // history shows what upstream's own replay does: everything.
        let sp = parse_session_events(&rewind_log(&[]), None);
        assert_eq!(texts(&sp), ["first", "one", "second", "two"]);
    }

    #[test]
    fn range_encoded_sources_are_read_inclusively() {
        let log = rewind_log(&resent_turn(tombstone(12, 3_001, 3, 7, 8, json!([[7, 8]]))));
        let sp = parse_session_events(&log, None);
        assert_eq!(texts(&sp), ["first", "one", "second, edited", "three"]);
    }

    #[test]
    fn a_steered_message_splits_the_reply_and_is_no_rewind_point() {
        let log = [
            header_line("/p"),
            event("turn/start", 0, 1_000, json!({"turn": 1})),
            event("step/start", 1, 1_001, json!({"turn": 1, "step": 1})),
            user_msg(2, 1_002, "u-1", "build it"),
            assistant_msg(3, 1_100, 1, 1, "a-1", "starting", 10),
            event("step/end", 4, 1_101, json!({"turn": 1, "step": 1})),
            event("agent/inbox/spliced", 5, 1_200, json!({})),
            event("step/start", 6, 1_201, json!({"turn": 1, "step": 2})),
            user_msg(7, 1_300, "u-steer", "use rust"),
            assistant_msg(8, 1_500, 1, 2, "a-2", "switching to rust", 20),
            event("turn/end", 9, 1_600, json!({"turn": 1, "reason": {"kind": "completed"}})),
        ]
        .join("\n");
        let sp = parse_session_events(&log, None);

        assert_eq!(texts(&sp), ["build it", "starting", "use rust", "switching to rust"]);
        // Upstream refuses to rewind to a steered message.
        assert_eq!(sp.turns[0].agent_message_id.as_deref(), Some("u-1"));
        assert_eq!(sp.turns[2].agent_message_id, None);
        // Each half keeps its own steps' spend, and the clocks tile.
        assert_eq!(sp.turns[1].usage.as_ref().map(|u| u.input_tokens), Some(10));
        assert_eq!(sp.turns[3].usage.as_ref().map(|u| u.input_tokens), Some(20));
        assert_eq!(sp.turns[1].duration_ms, Some(300));
        assert_eq!(sp.turns[3].duration_ms, Some(300));
        assert_eq!(sp.turns[1].completed_at, DateTime::from_timestamp_millis(1_300));
        assert_eq!(sp.turns[3].completed_at, DateTime::from_timestamp_millis(1_600));
    }

    // --- items (`read_events`) ----------------------------------------------

    fn events_of(log: &str) -> Vec<AgentEvent> {
        let dir = tempfile::tempdir().expect("tempdir");
        write_session(dir.path(), "--w--", "sess-1", log, false);
        DeepSeekParser::with_base_dir(dir.path().to_path_buf())
            .read_events("sess-1", "seg")
            .expect("found")
    }

    fn turn_ends(events: &[AgentEvent]) -> Vec<(StopReason, Option<FailureClass>)> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted {
                    stop_reason,
                    failure,
                    ..
                } => Some((*stop_reason, failure.as_ref().map(|failure| failure.class))),
                _ => None,
            })
            .collect()
    }

    fn items(events: &[AgentEvent]) -> Vec<&codeg_protocol::agent::Item> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_session_reads_as_one_turn_of_items_with_the_tool_call_whole() {
        use codeg_protocol::agent::ItemBody;

        let events = events_of(&sample_log());
        let started = events
            .iter()
            .filter(|event| matches!(event, AgentEvent::TurnStarted { .. }))
            .count();
        assert_eq!(started, 1);
        assert_eq!(turn_ends(&events), [(StopReason::EndTurn, None)]);
        // The prompt, the reasoning, the call and the closing text: the
        // result is part of the call, and the plugin snapshot is no item.
        let upserts = items(&events);
        assert_eq!(upserts.len(), 4);
        let calls: Vec<_> = upserts
            .iter()
            .filter_map(|item| match &item.body {
                ItemBody::ToolCall(call) => Some((item.id.as_str(), call)),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].0.ends_with(":sess-1:tool:call_1"), "{}", calls[0].0);
        assert!(calls[0]
            .1
            .output
            .as_deref()
            .is_some_and(|output| output.contains("hello")));
    }

    #[test]
    fn items_are_the_same_on_every_read() {
        assert_eq!(events_of(&sample_log()), events_of(&sample_log()));
    }

    #[test]
    fn a_turn_end_reason_says_how_the_turn_ended() {
        let log = [
            header_line("/p"),
            event("turn/start", 0, 1_000, json!({"turn": 1})),
            user_msg(1, 1_001, "u-1", "first"),
            assistant_msg(2, 1_002, 1, 1, "a-1", "one", 10),
            event("turn/end", 3, 1_003, json!({"turn": 1, "reason": {"kind": "interrupted"}})),
            event("turn/start", 4, 2_000, json!({"turn": 2})),
            user_msg(5, 2_001, "u-2", "second"),
            event(
                "turn/end",
                6,
                2_002,
                json!({"turn": 2, "reason": {"kind": "error", "error": {"code": "overloaded", "message": "Server busy"}}}),
            ),
            event("turn/start", 7, 3_000, json!({"turn": 3})),
            user_msg(8, 3_001, "u-3", "third"),
            assistant_msg(9, 3_002, 3, 1, "a-3", "three", 10),
            user_msg(10, 3_003, "u-steer", "faster"),
            assistant_msg(11, 3_004, 3, 2, "a-4", "four", 10),
            event("turn/end", 12, 3_005, json!({"turn": 3, "reason": {"kind": "max-tokens"}})),
        ]
        .join("\n");
        let events = events_of(&log);
        assert_eq!(
            turn_ends(&events),
            [
                (StopReason::Cancelled, None),
                (StopReason::Error, Some(FailureClass::Other)),
                // The steer opens the last part of turn 3, which its end closes.
                (StopReason::EndTurn, None),
                (StopReason::MaxTokens, None),
            ]
        );
        let failure = events.iter().find_map(|event| match event {
            AgentEvent::TurnCompleted {
                failure: Some(failure),
                ..
            } => Some(failure),
            _ => None,
        });
        assert_eq!(failure.map(|f| f.message.as_str()), Some("Server busy"));
        assert_eq!(
            failure.and_then(|f| f.native_code.as_deref()),
            Some("overloaded")
        );
    }

    /// A log that lost its opening user record, and a log turn with none, are
    /// still a turn each: the first one leads, the next opens as the agent's
    /// own, and each ends as its `turn/end` says.
    #[test]
    fn log_turns_without_a_user_record_are_turns_of_their_own() {
        use codeg_protocol::agent::TurnOrigin;

        let log = [
            header_line("/p"),
            event("turn/start", 0, 1_000, json!({"turn": 1})),
            assistant_msg(1, 1_001, 1, 1, "a-1", "one", 10),
            event(
                "turn/end",
                2,
                1_002,
                json!({"turn": 1, "reason": {"kind": "error", "error": {"message": "Server busy"}}}),
            ),
            event("turn/start", 3, 2_000, json!({"turn": 2})),
            assistant_msg(4, 2_001, 2, 1, "a-2", "two", 10),
            event("turn/end", 5, 2_002, json!({"turn": 2, "reason": {"kind": "interrupted"}})),
            event("turn/start", 6, 3_000, json!({"turn": 3})),
            user_msg(7, 3_001, "u-3", "third"),
            assistant_msg(8, 3_002, 3, 1, "a-3", "three", 10),
            event("turn/end", 9, 3_003, json!({"turn": 3, "reason": {"kind": "completed"}})),
        ]
        .join("\n");
        let events = events_of(&log);
        let origins: Vec<TurnOrigin> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnStarted { origin, .. } => Some(*origin),
                _ => None,
            })
            .collect();
        assert_eq!(
            origins,
            [TurnOrigin::Prompt, TurnOrigin::Agent, TurnOrigin::Prompt]
        );
        assert_eq!(
            turn_ends(&events),
            [
                (StopReason::Error, Some(FailureClass::Other)),
                (StopReason::Cancelled, None),
                (StopReason::EndTurn, None),
            ]
        );
        // Three replies and the prompt; the marker is no item.
        assert_eq!(items(&events).len(), 4);
    }

    /// deepseek-acp 0.14.0 ends a turn the output token limit cut off with
    /// `reason.kind: "max-tokens"`; a completed one gets no line.
    #[test]
    fn a_turn_the_output_limit_ended_closes_with_a_failure_line() {
        let step = |seq: u64, time: i64, turn: u64, part: Value| {
            event(
                "assistant/message",
                seq,
                time,
                json!({
                    "turn": turn, "step": 1,
                    "message": {"role": "assistant", "content": [part], "source": {"kind": "model", "model": "deepseek-flash"}, "id": format!("a-{seq}")}
                }),
            )
        };
        let log = [
            header_line("/w"),
            event("turn/start", 1, 1_000, json!({"turn": 1})),
            step(
                2,
                1_100,
                1,
                json!({"type": "reasoning", "text": "still thinking"}),
            ),
            event(
                "turn/end",
                3,
                1_200,
                json!({"turn": 1, "reason": {"kind": "max-tokens"}}),
            ),
            event("turn/start", 4, 2_000, json!({"turn": 2})),
            step(5, 2_100, 2, json!({"type": "text", "text": "REPLY OK"})),
            event(
                "turn/end",
                6,
                2_200,
                json!({"turn": 2, "reason": {"kind": "completed"}}),
            ),
        ]
        .join("\n");
        let sp = parse_session_events(&log, None);
        assert_eq!(sp.turns.len(), 3);
        assert_eq!(
            crate::parsers::turn_error_lines(&sp.turns),
            vec![(
                1,
                "Response was truncated: the model reached its output token limit.".to_string()
            )]
        );
        assert_eq!(
            crate::parsers::error_items(&events_of(&log)),
            vec![(
                "Response was truncated: the model reached its output token limit.".to_string(),
                StopReason::MaxTokens
            )]
        );
    }
}
