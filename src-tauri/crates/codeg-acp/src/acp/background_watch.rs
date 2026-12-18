//! Transcript-tail watcher: surfaces Claude Code's OUT-OF-TURN activity.
//!
//! Claude Code produces activity outside any codeg-driven prompt turn:
//! `<task-notification>` completions of async sub-agents (`Agent` launched in
//! the background) and background shell tasks, the agent's continued work
//! after such a notification (which can run for many minutes), and cron//loop
//! autonomous turns. None of that has a reliable ACP wire representation —
//! out-of-turn `session/update`s are forwarded but carry no turn settlement,
//! and cron turns produce NO wire events at all (claude-agent-acp #270). The
//! session's own JSONL transcript is the only complete source, so this module
//! tails it:
//!
//! * **Accounting** — launch acks are detected from the record-level
//!   `toolUseResult` (`status:"async_launched"` → `agentId`, or
//!   `backgroundTaskId` for background shells; these fields exist ONLY on
//!   disk, never on the wire), settled by any of: a `<task-notification>`
//!   record (matching `<task-id>`), a `TaskOutput` result whose structured
//!   `task.status` reached a terminal state, or a `TaskStop`/`KillShell`
//!   call. Background shells almost never emit a `<task-notification>` (they
//!   are collected inline via `TaskOutput` or just left running), so those
//!   two extra signals are what keep the count from stranding. A notification
//!   whose note says the sub-agent will notify again (it is waiting on
//!   background work of its own, or being resumed) settles nothing. Entries are
//!   re-armed when the main agent resumes a settled sub-agent via
//!   `SendMessage`, and expired once a task has written no output for
//!   [`background_keepalive_max_age`] (a shell's output file, a sub-agent's
//!   own transcript — see [`TaskEntry::last_output`]). A pending
//!   `ScheduleWakeup` (its ack's `toolUseResult.scheduledFor`) is counted
//!   too, until it fires (a `turnOrigin:"scheduled"`,
//!   `wakeupSource:"loop_wakeup"` user record), is stopped (`stop: true`), or
//!   passes its scheduled time plus [`WAKEUP_GRACE`]: the wakeup lives only
//!   in the CLI process. The outstanding count is mirrored into
//!   `SessionState` (via `apply_event`) to exempt the connection from both
//!   idle sweeps — disconnecting kills the agent CLI, and the background work
//!   dies with it.
//!
//! * **Rendering** — new transcript records that do NOT belong to a
//!   codeg-sent prompt turn are assembled into turns with the SAME Stage-A/
//!   Stage-B code the detail parser uses ([`ClaudeRecordAccumulator`] +
//!   [`group_into_turns`]) and emitted as `AcpEvent::BackgroundActivity`
//!   upserts for the frontend's overlay slice. Foreground turns are excluded
//!   by the **prompt ledger**: every prompt codeg sends is fingerprinted, and
//!   a transcript turn whose initiating user record matches an unconsumed
//!   fingerprint is the wire-rendered foreground turn (each fingerprint is
//!   consumed exactly once, so a cron//loop re-fire of the SAME text later
//!   correctly classifies as out-of-turn).
//!
//! * **Session title** — Claude Code's generated name arrives as a dedicated
//!   `ai-title` transcript record whenever the background summarizer finishes,
//!   routinely AFTER the turn that triggered it ended. The ACP adapter only
//!   pulls the name at turn-end (`maybeUpdateSessionTitle`, claude-agent-acp
//!   0.69.0), so on a short session there is nothing to read yet and no wire
//!   event ever follows. These bytes are already being tailed, so the records
//!   are folded here and handed to [`publish_native_title`] — the same path a
//!   live ACP title takes. Not activity: it rides alongside the activity event
//!   rather than inside it (see `run_watch`). This watch is also the only
//!   live writer of a Claude title: the adapter's own `session_info_update`
//!   title is held for it, and it drops that title while it reads the
//!   transcript (`session_title::release_held_wire_title`; the module docs
//!   of `acp::session_title` say why).
//!
//! The watcher is connection-scoped on purpose: background work cannot outlive
//! the agent CLI process, whose lifetime IS the connection's. Poll ticks are
//! mtime-gated (an unchanged file costs one `stat`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::RwLock;

use crate::acp::session_state::{background_keepalive_max_age, SessionState};
use crate::acp::session_title::{publish_native_title, release_held_wire_title};
use crate::acp::types::{
    AcpEvent, BackgroundOutstandingTask, BackgroundSettledInfo, BackgroundTaskKind, ConnectionStatus,
    BACKGROUND_TASK_DESCRIPTION_MAX_CHARS,
};
use crate::models::agent::AgentType;
use crate::models::message::MessageTurn;
use crate::parsers::claude::{
    capture_tag, capture_title_record, claude_uri_link, find_clear_rollover_successor,
    find_session_file_in, group_into_turns, is_compact_command, is_meta_message,
    queued_human_prompt, queued_task_notification, slash_command_display,
    task_notification_is_interim, task_notification_result_regex, task_notification_status_regex,
    task_notification_summary_regex, task_notification_task_id_regex,
    task_notification_tool_use_id_regex, unescape_task_notification_text, ClaudeRecordAccumulator,
    BACKGROUND_RESULT_MAX_CHARS, CONTEXT_CONTINUATION_PREFIX,
};
use crate::parsers::truncate_str;
use crate::acp::emit::emit_with_state;
use crate::web::event_bridge::EventEmitter;

/// Poll cadence while background work is outstanding or the transcript moved
/// recently — tight enough that a completed task surfaces within a beat.
const POLL_ACTIVE: Duration = Duration::from_secs(1);
/// Cadence when nothing is pending: cron//loop turns can still land at any
/// time, so the watch never stops — an unchanged file costs one `stat`.
const POLL_IDLE: Duration = Duration::from_secs(3);
/// How long after the last transcript growth the tight cadence is kept.
/// Sized to cover the agent's reaction to a settled task: after the
/// task-notification lands (last growth) the model may take 10–20s to write
/// its first reply block for a heavy synthesis (observed ~16s for a
/// two-agent digest) — dropping to the idle cadence inside that window adds
/// up to POLL_IDLE of avoidable surfacing latency. An unchanged file costs
/// one `stat` per tick, so the wider window is effectively free.
const RECENT_ACTIVITY_WINDOW: Duration = Duration::from_secs(30);
/// Prompt fingerprints older than this are dropped unconsumed — a rejected /
/// never-persisted prompt must not linger and swallow a later cron re-fire of
/// the same text.
const LEDGER_TTL: Duration = Duration::from_secs(600);
/// How long past its scheduled time a pending `ScheduleWakeup` stays counted.
/// The CLI rounds the time to the minute and fires on its own timer tick
/// (observed up to ~20 s late); a wakeup that never fires must not pin the
/// connection.
const WAKEUP_GRACE: Duration = Duration::from_secs(5 * 60);
/// Furthest ahead a wakeup is believed. The CLI clamps `ScheduleWakeup` to at
/// most an hour; a `scheduledFor` further out is malformed and is counted only
/// this far, so it cannot pin the connection.
const WAKEUP_MAX_AHEAD: Duration = Duration::from_secs(2 * 60 * 60);
/// Max fingerprints kept (oldest evicted first). Far above any realistic
/// number of prompts in flight between transcript flushes.
const LEDGER_CAP: usize = 32;
/// Rotate the episode accumulator at the next out-of-turn boundary once it
/// holds this many messages, bounding per-tick regroup cost during very long
/// autonomous stretches. Already-emitted turns stay valid in the frontend
/// overlay; rotation only re-bases the id namespace for what follows.
const MAX_EPISODE_MESSAGES: usize = 512;
/// Absolute episode bound: a SINGLE autonomous turn can exceed
/// `MAX_EPISODE_MESSAGES` without ever hitting a boundary (a heavy /loop
/// iteration runs hundreds of tool calls in one turn), and every tick
/// clones + regroups + re-hashes the whole episode — unbounded, that's
/// O(n²) work over the turn. Past this valve the episode is force-rotated
/// mid-turn: the in-progress turn renders split across two overlay cards (a
/// visible seam, corrected by the next detail refetch) in exchange for a
/// hard cap on per-tick work. Double the boundary threshold so normal
/// boundary rotation always wins for multi-turn episodes.
const FORCE_ROTATE_MESSAGES: usize = MAX_EPISODE_MESSAGES * 2;

/// How a transcript record supplied its turn-initiating text. Verbatim text
/// can use the ledger's ordinary prefix match; a slash command reconstructed
/// from tags needs the narrower command-separator normalization below.
#[derive(Debug, PartialEq, Eq)]
enum TurnInitiatorText {
    Verbatim(String),
    ReconstructedSlashCommand(String),
}

impl TurnInitiatorText {
    fn as_str(&self) -> &str {
        match self {
            Self::Verbatim(text) | Self::ReconstructedSlashCommand(text) => text,
        }
    }
}

/// Reproduce the one lossy transformation made by [`slash_command_display`]:
/// whitespace separating the command name from its arguments becomes one
/// space. Whitespace *inside* the arguments remains byte-for-byte significant.
fn reconstructed_slash_command_fingerprint(text: &str) -> Option<String> {
    let text = text.trim();
    let name_end = text.find(char::is_whitespace).unwrap_or(text.len());
    let name = &text[..name_end];
    if !name.starts_with('/') {
        return None;
    }
    let args = text[name_end..].trim();
    if args.is_empty() {
        Some(name.to_string())
    } else {
        Some(format!("{name} {args}"))
    }
}

/// The first text claude-agent-acp writes into the transcript's user record
/// for a prompt, trimmed, once for each way an adapter generation writes it.
///
/// `promptToClaude` takes the blocks in order: a text block as it is; a text
/// resource or a resource link as the link [`claude_uri_link`] renders, with a
/// resource's body moved to a `<context>` block at the END of the record; an
/// image as no text at all. A BLOB resource is where the generations part:
///
/// * up to 0.98.0 the adapter dropped it whole, so it wrote no text either;
/// * from 0.99.0 (#1460) one whose MIME type the adapter can send
///   ([`claude_forwards_blob_mime`]) is written as its link, followed by an
///   image or document block (or, for a text type, its decoded body in a
///   `<context>` block); a blob of any other type is still dropped.
///
/// A PDF pasted with nothing typed is the prompt they disagree on: the
/// composer drops the embedded badge from the prose and appends the blob
/// alone, so 0.99.0 opens the record with the `clipboard://` link and 0.98.0
/// leaves it without initiating text. Both are returned, so the prompt is
/// recognized whichever adapter the connection runs; a custom version or one
/// found on PATH can be older than the pin.
fn first_transcript_texts(blocks: &[crate::acp::types::PromptInputBlock]) -> Vec<String> {
    let mut texts: Vec<String> = Vec::with_capacity(2);
    for forwards_blobs in [true, false] {
        if let Some(text) = first_transcript_text(blocks, forwards_blobs) {
            if !texts.contains(&text) {
                texts.push(text);
            }
        }
    }
    texts
}

/// How Claude Code records an MCP prompt that the first text block invokes
/// the way claude-agent-acp's `/` menu names it, `/mcp:<server>:<prompt>
/// <args>`; `None` for any other text. The ledger keeps it beside the text as
/// sent, which the record does not contain, as `LedgerEntry::recorded_command`.
///
/// The adapter's `promptToClaude` rewrites that block, matched by
/// `^\/mcp:([^:\s]+):(\S+)(?:\s+([\s\S]*))?$` (0.100.0, #1495; earlier
/// releases took one line only and left a prompt spanning lines as typed,
/// which the plain fingerprint matches), to `/<server>:<prompt> (MCP)
/// <args>`, the name Claude Code lists the prompt under. Claude Code records
/// the command by its own name, `mcp__<server>__<prompt>`, with the server
/// name normalized as MCP tool names are (`normalizeNameForMCP`: each UTF-16
/// unit outside `[A-Za-z0-9_-]` becomes `_`; its extra rule for a
/// `claude.ai ` server cannot apply, since the name holds no whitespace) and
/// the prompt name as it is. The arguments go into `<command-args>`, so
/// `/mcp:probe:greet world` is recorded as `/mcp__probe__greet` with `world`,
/// which `slash_command_display` reads back as `/mcp__probe__greet world`.
fn claude_mcp_prompt_transcript_text(text: &str) -> Option<String> {
    use crate::acp::js_text::is_js_whitespace;
    let (server, rest) = text.strip_prefix("/mcp:")?.split_once(':')?;
    if server.is_empty() || server.contains(is_js_whitespace) {
        return None;
    }
    let prompt_end = rest.find(is_js_whitespace).unwrap_or(rest.len());
    let (prompt, args) = rest.split_at(prompt_end);
    if prompt.is_empty() {
        return None;
    }
    let mut recorded = String::from("/mcp__");
    for c in server.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            recorded.push(c);
        } else {
            recorded.extend(std::iter::repeat_n('_', c.len_utf16()));
        }
    }
    recorded.push_str("__");
    recorded.push_str(prompt);
    let args = args.trim_matches(is_js_whitespace);
    if !args.is_empty() {
        recorded.push(' ');
        recorded.push_str(args);
    }
    Some(recorded)
}

/// [`first_transcript_texts`] for one adapter generation: `forwards_blobs`
/// picks 0.99.0's rule for blob resources, and `false` the earlier one. A
/// resource is read in the wire form `connection::map_prompt_blocks` gives it:
/// a text resource whenever `text` is set or neither field is (an empty text
/// resource, which still writes its link), a blob resource for `blob` alone.
fn first_transcript_text(
    blocks: &[crate::acp::types::PromptInputBlock],
    forwards_blobs: bool,
) -> Option<String> {
    use crate::acp::types::PromptInputBlock;
    blocks.iter().find_map(|block| {
        let text = match block {
            PromptInputBlock::Text { text } => text.trim().to_string(),
            PromptInputBlock::Resource {
                uri,
                mime_type,
                text: None,
                blob: Some(_),
            } => {
                if !(forwards_blobs && claude_forwards_blob_mime(mime_type.as_deref())) {
                    return None;
                }
                claude_uri_link(uri)
            }
            PromptInputBlock::Resource { uri, .. } | PromptInputBlock::ResourceLink { uri, .. } => {
                claude_uri_link(uri)
            }
            PromptInputBlock::Image { .. } => return None,
        };
        (!text.is_empty()).then_some(text)
    })
}

/// claude-agent-acp's `isSupportedBlobMimeType` (`src/blob-resources.ts`,
/// 0.99.0): the blob types it forwards to Claude. The MIME type is compared
/// without its parameters or case (`text/plain; charset=utf-8` is
/// `text/plain`), and `image/jpg`, which some clients send, counts as
/// `image/jpeg`. Images it can show (PNG, JPEG, GIF, WebP) become image
/// blocks, a PDF a document block, and text types (`text/*`, the listed
/// `application/*` ones, any `+json` or `+xml`) are decoded and sent like a
/// text resource. A blob without a MIME type is never forwarded.
fn claude_forwards_blob_mime(mime_type: Option<&str>) -> bool {
    use crate::acp::js_text::is_js_whitespace;
    let Some(base) = mime_type
        .and_then(|mime| mime.split(';').next())
        .map(|base| base.trim_matches(is_js_whitespace).to_ascii_lowercase())
        .filter(|base| !base.is_empty())
    else {
        return false;
    };
    matches!(
        base.as_str(),
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/gif"
            | "image/webp"
            | "application/pdf"
            | "application/json"
            | "application/xml"
            | "application/javascript"
            | "application/typescript"
            | "application/x-yaml"
            | "application/yaml"
            | "application/toml"
            | "application/x-sh"
            | "application/sql"
            | "application/graphql"
    ) || base.starts_with("text/")
        || base.ends_with("+json")
        || base.ends_with("+xml")
}

/// Fingerprints of prompts codeg itself sent on this connection, so the
/// watcher can tell wire-rendered foreground turns apart from out-of-turn
/// activity. Shared between the connection loop (writer, on every
/// `ConnectionCommand::Prompt`) and the watcher tick (consumer). A std mutex
/// is deliberate: both sides take it for microseconds and the watcher locks it
/// from a blocking context.
pub struct PromptLedger {
    entries: Mutex<VecDeque<LedgerEntry>>,
    /// When this connection last sent `/clear` — the one thing that makes a
    /// transcript rollover attributable to THIS session rather than to any of
    /// the other transcripts sharing the project directory. See
    /// [`Self::clear_rollover_expected`].
    ///
    /// Stamped twice over: the `Instant` ages the expectation out, the
    /// `SystemTime` is what a re-arm compares against the session's own
    /// change instant to tell a `/clear` sent for the session being left from
    /// one sent for the session being entered (a connection outlives a fork,
    /// and the watcher learns of the switch up to a poll late).
    clear_sent_at: Mutex<Option<(Instant, std::time::SystemTime)>>,
}

/// A prompt that went out as `/clear` ([`PromptLedger::record_prompt`]),
/// handed to [`PromptLedger::arm_clear_request`] once the agent has accepted
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClearRequest(());

struct LedgerEntry {
    /// What the prompt's initiating text starts with, one per adapter
    /// generation that writes it differently ([`first_transcript_texts`]).
    /// Any of them matching consumes the entry, so each sent prompt is still
    /// matched once.
    fingerprints: Vec<String>,
    /// The command Claude Code records for an MCP prompt the entry invokes
    /// ([`claude_mcp_prompt_transcript_text`]). Claude Code writes it only as
    /// a command record, so it is matched only against a reconstructed
    /// command, exactly, and never by the verbatim prefix rule.
    recorded_command: Option<String>,
    recorded_at: Instant,
}

/// How long after sending `/clear` the watcher keeps looking for the
/// successor transcript. Deliberately the same span the detector itself
/// allows between the two files (`CLEAR_ROLLOVER_MAX_GAP_SECS`): a gate that
/// outlived the detector's window would leave a stretch where the watcher
/// still hunts but can no longer accept the answer.
const CLEAR_ROLLOVER_EXPECT_WINDOW: Duration =
    Duration::from_secs(crate::parsers::claude::CLEAR_ROLLOVER_MAX_GAP_SECS as u64);

/// How far after a session change a `/clear` may still be one that was typed
/// into the NEW session. Bounds a comparison that crosses the wall clock: the
/// real gap is the watcher's poll lag (at most `POLL_IDLE` plus scheduling),
/// so this is an order of magnitude of headroom and no more.
const REARM_CLEAR_GRACE: Duration = Duration::from_secs(30);

impl PromptLedger {
    pub fn shared() -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(VecDeque::new()),
            clear_sent_at: Mutex::new(None),
        })
    }

    /// True while a `/clear` sent on this connection could still be followed
    /// by its successor transcript appearing on disk.
    ///
    /// Nothing on disk links a rollover back to the session it came from (the
    /// successor's first records carry a fresh uuid, `parentUuid: null`, and
    /// no reference to the file it replaced), so without this the only
    /// available evidence — "a sibling with a `/clear` head appeared right
    /// about when our file went quiet" — is equally true of every OTHER
    /// conversation open on the same folder. codeg is a multi-agent
    /// workbench; two Claude sessions in one project directory is the normal
    /// case, not the exotic one. Knowing that WE asked for the clear is what
    /// keeps this session from adopting a stranger's transcript.
    fn clear_rollover_expected(&self) -> bool {
        let at = self.clear_sent_at.lock().unwrap_or_else(|p| p.into_inner());
        at.is_some_and(|(t, _)| t.elapsed() < CLEAR_ROLLOVER_EXPECT_WINDOW)
    }

    /// Consume the expectation once its successor has been adopted, so a
    /// later sibling rollover inside the same window is not also taken.
    fn consume_clear_request(&self) {
        *self.clear_sent_at.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Drop an expectation that belongs to a session this connection has
    /// LEFT. Called on a fork/re-resume re-arm: an unconsumed `/clear` from
    /// the outgoing session would otherwise authorize a rollover hunt against
    /// the incoming one's transcript, which never cleared.
    ///
    /// `changed_at` is when the session id actually changed. A `/clear`
    /// recorded after it was typed into the NEW session — the watcher simply
    /// had not polled yet — and must survive. Without a change instant to
    /// compare against there is nothing to tell the two apart, so the
    /// expectation is dropped: a missed adoption still recovers on reopen,
    /// where adopting a stranger's transcript would not.
    ///
    /// The window is bounded rather than open-ended because the comparison
    /// crosses the wall clock, which can step backwards under it. The gap
    /// this admits is only ever the watcher's own poll lag (`POLL_IDLE` plus
    /// scheduling), so anything further out is not a late-polled `/clear` —
    /// it is a clock that moved, and it resolves to the safe answer.
    fn expire_clear_request_before(&self, changed_at: Option<std::time::SystemTime>) {
        let mut slot = self.clear_sent_at.lock().unwrap_or_else(|p| p.into_inner());
        let belongs_to_new_session =
            slot.zip(changed_at)
                .is_some_and(|((_, sent_at), changed_at)| {
                    sent_at
                        .duration_since(changed_at)
                        .is_ok_and(|since_change| since_change <= REARM_CLEAR_GRACE)
                });
        if !belongs_to_new_session {
            *slot = None;
        }
    }

    #[cfg(test)]
    fn note_clear_for_test(&self) {
        *self.clear_sent_at.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((Instant::now(), std::time::SystemTime::now()));
    }

    /// Record the fingerprint of a prompt codeg is about to send: the first
    /// text the Claude adapter writes into the transcript's user record for
    /// it, trimmed — which is what that record's initiating text starts with.
    ///
    /// Almost always the prompt's first text block: the prose lands verbatim.
    /// A prompt that opens with an attachment instead has nothing typed before
    /// it — a page the built-in browser handed over, sent on its own — and
    /// there the adapter writes the attachment's link first. Leaving such a
    /// prompt unrecorded classified its own turn as out-of-turn, so the overlay
    /// rendered the prompt and its reply a second time, under the live copy.
    ///
    /// The adapter generations disagree on one shape, a prompt that opens with
    /// a blob resource (see [`first_transcript_texts`]); its entry then holds
    /// both readings and is consumed by whichever the transcript shows.
    ///
    /// Arms the `/clear` rollover hunt at once: for a prompt the agent has
    /// already taken (an injected steer). See [`Self::record_prompt`] for one
    /// still on its way.
    pub fn record_prompt_blocks(&self, blocks: &[crate::acp::types::PromptInputBlock]) {
        let clear = self.record_prompt(blocks);
        self.arm_clear_request(clear);
    }

    /// [`Self::record_prompt_blocks`] for a prompt about to be sent: records
    /// its fingerprint but leaves the `/clear` rollover hunt for
    /// [`Self::arm_clear_request`], once the agent has answered the prompt
    /// without refusing it.
    ///
    /// `/clear` is a CLI-local command: through claude-agent-acp 0.117.0 the
    /// adapter forwards it like any other prompt and Claude answers it by
    /// starting a new session on a new transcript file. This is the only
    /// notice codeg gets. 0.117.1 (#1824) refuses it with `-32600` instead,
    /// and Claude Code never runs it. Armed on the way out, the hunt would
    /// run, from the next tick until its window closed, for a successor that
    /// never comes, and take another conversation's `/clear` in the same
    /// folder (a terminal, Remote Control) for this session's.
    pub fn record_prompt(
        &self,
        blocks: &[crate::acp::types::PromptInputBlock],
    ) -> Option<ClearRequest> {
        let fingerprints = first_transcript_texts(blocks);
        if fingerprints.is_empty() {
            // Nothing the adapter writes as text (an image-only prompt): its
            // record carries no initiating text, so it cannot start a turn of
            // its own here either.
            tracing::debug!(target: "codeg_lib::acp::background_watch", "[bg-watch] prompt without text — no fingerprint recorded");
            return None;
        }
        let clear = fingerprints
            .iter()
            .any(|fingerprint| fingerprint == "/clear" || fingerprint.starts_with("/clear "))
            .then_some(ClearRequest(()));
        let recorded_command = blocks
            .iter()
            .find_map(|block| match block {
                crate::acp::types::PromptInputBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .and_then(claude_mcp_prompt_transcript_text);
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        entries.push_back(LedgerEntry {
            fingerprints,
            recorded_command,
            recorded_at: Instant::now(),
        });
        while entries.len() > LEDGER_CAP {
            entries.pop_front();
        }
        clear
    }

    /// Arm the `/clear` rollover hunt for a `/clear` the agent has taken
    /// ([`Self::record_prompt`]); `None` arms nothing.
    pub fn arm_clear_request(&self, request: Option<ClearRequest>) {
        if request.is_some() {
            *self.clear_sent_at.lock().unwrap_or_else(|p| p.into_inner()) =
                Some((Instant::now(), std::time::SystemTime::now()));
        }
    }

    /// Match `initiator_text` (the transcript turn's initiating user text)
    /// against the unconsumed fingerprints; on match the entry is consumed —
    /// exactly once per sent prompt, so a later same-text autonomous re-fire
    /// finds no entry and classifies as out-of-turn. A verbatim record may
    /// carry appended wrapper content after the sent text, hence its prefix
    /// matching fallback.
    ///
    /// A slash command's initiator text is RECONSTRUCTED rather than read back:
    /// the CLI persists the invocation as command tags, and
    /// [`slash_command_display`] rebuilds it as `"/name" + ' ' + trimmed args`.
    /// For that record type only, reproduce the same separator normalization on
    /// the fingerprint. Normalizing every whitespace run would conflate
    /// semantically different ordinary prompts and command arguments, risking
    /// suppression of a genuine out-of-turn turn.
    fn consume_matching(&self, initiator: &TurnInitiatorText) -> bool {
        let text = initiator.as_str().trim();
        if text.is_empty() {
            return false;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        entries.retain(|e| e.recorded_at.elapsed() < LEDGER_TTL);
        let matches = |fingerprint: &str| match initiator {
            TurnInitiatorText::Verbatim(_) => text == fingerprint || text.starts_with(fingerprint),
            TurnInitiatorText::ReconstructedSlashCommand(_) => {
                text == fingerprint
                    || reconstructed_slash_command_fingerprint(fingerprint).as_deref() == Some(text)
            }
        };
        let matches_recorded_command = |command: &str| {
            matches!(initiator, TurnInitiatorText::ReconstructedSlashCommand(_))
                && reconstructed_slash_command_fingerprint(command).as_deref() == Some(text)
        };
        if let Some(pos) = entries.iter().position(|e| {
            e.fingerprints
                .iter()
                .any(|fingerprint| matches(fingerprint))
                || e.recorded_command
                    .as_deref()
                    .is_some_and(matches_recorded_command)
        }) {
            entries.remove(pos);
            return true;
        }
        false
    }

    /// Fingerprint a bare string — test convenience over
    /// [`Self::record_prompt_blocks`]. (The `_session/steering` arm in
    /// `connection.rs` used to be the production caller; it now records the
    /// steered blocks directly, since a steered draft can carry attachments.)
    #[cfg(test)]
    pub fn record_text(&self, text: &str) {
        self.record_prompt_blocks(&[crate::acp::types::PromptInputBlock::Text {
            text: text.to_string(),
        }]);
    }
}

/// Aborts the watcher task when the owning conversation loop exits
/// (disconnect or fork restart — the restarted loop arms a fresh watcher).
pub struct BackgroundWatchGuard(tokio::task::JoinHandle<()>);

impl Drop for BackgroundWatchGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Arm the transcript watcher for a Claude connection; other agents have no
/// transcript-notification mechanism and get no watcher (returns `None`).
///
/// `projects_dir` is where THIS launch's CLI writes its transcripts — the
/// `projects` dir under the `CLAUDE_CONFIG_DIR` of the environment it was
/// started with (`parsers::claude::resolve_claude_projects_dir_for_env`), which
/// the agent's settings can move away from the one codeg's own environment
/// names.
pub fn spawn_if_claude(
    conn_id: &str,
    agent_type: AgentType,
    state: Arc<RwLock<SessionState>>,
    emitter: EventEmitter,
    cwd: String,
    ledger: Arc<PromptLedger>,
    projects_dir: PathBuf,
) -> Option<BackgroundWatchGuard> {
    if agent_type != AgentType::ClaudeCode {
        return None;
    }
    let conn_id = conn_id.to_string();
    let handle = tokio::spawn(async move {
        run_watch(conn_id, state, emitter, cwd, ledger, projects_dir).await;
    });
    Some(BackgroundWatchGuard(handle))
}

/// Wait out `delay` before the next poll, or less if `wake` is notified.
async fn wait_for_poll(delay: Duration, wake: &tokio::sync::Notify) {
    tokio::select! {
        _ = tokio::time::sleep(delay) => {}
        _ = wake.notified() => {}
    }
}

/// Publish what a tick learned about the session's title.
///
/// A title the transcript just named the session goes out exactly like a live
/// ACP one (same skip-cache, same lifecycle write). It is held rather than
/// dropped while the conversation row is still unbound: unlike a live ACP
/// title there is no resend to COUNT on. These bytes are read exactly once,
/// and while the CLI does re-emit the record on its own metadata flushes,
/// nothing guarantees another one lands after the row binds — a session that
/// ends right there would keep its first-prompt name.
///
/// Then the title the adapter published, which the notification loop held for
/// this watch: dropped while the transcript titles the session, published only
/// while there is no transcript to read. Settled after the tick, so a
/// transcript that exists has had its lookup this poll.
///
/// The read guard is released before `publish_native_title` asks for the
/// write lock, and both halves short-circuit so a settled session takes no
/// write lock at all.
async fn publish_tick_titles(
    ws: &mut WatchState,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
) {
    let title_is_publishable =
        ws.pending_title.is_some() && state.read().await.conversation_id.is_some();
    if title_is_publishable {
        if let Some(title) = ws.pending_title.take() {
            publish_native_title(state, emitter, title).await;
        }
    }
    release_held_wire_title(state, emitter, ws.reads_transcript()).await;
}

async fn run_watch(
    conn_id: String,
    state: Arc<RwLock<SessionState>>,
    emitter: EventEmitter,
    cwd: String,
    ledger: Arc<PromptLedger>,
    projects_dir: PathBuf,
) {
    let mut ws = WatchState::new();
    // Wall-clock boundary between pre-existing transcript history (renders
    // via the detail fetch) and records that belong to THIS watch's lifetime.
    // Captured BEFORE the session is established: a NEW session's file is
    // created strictly after this instant, so every record in it — including
    // a first prompt or launch ack written before the watcher learns the
    // session id (SessionStarted can lag file creation by seconds) — is ours
    // to account, classify, and ledger-consume. A RESUMED session's history
    // predates this instant and is skipped. Baselining blindly at EOF on
    // first discovery used to drop that pre-discovery window: the ack never
    // registered (no keep-alive) and the first prompt's ledger entry
    // lingered, able to swallow a later same-text cron refire.
    let spawn_epoch = std::time::SystemTime::now();
    let mut first_arm_done = false;
    // A wire title the notification loop holds for this watch wakes it, so the
    // title is settled within a tick of arriving (`publish_tick_titles`).
    let wire_title_wake = Arc::clone(&state.read().await.wire_title_wake);
    loop {
        wait_for_poll(ws.poll_delay(), &wire_title_wake).await;

        let (session_id, session_changed_at, is_prompting, turn_ended_abnormally) = {
            let s = state.read().await;
            (
                s.external_id.clone(),
                s.external_id_changed_at,
                s.status == ConnectionStatus::Prompting,
                s.last_turn_ended_abnormally,
            )
        };
        let Some(session_id) = session_id else {
            continue; // session not established yet
        };
        if ws.session_id.as_deref() != Some(session_id.as_str()) {
            // New/resumed/forked session: re-locate and re-baseline. History
            // up to now renders via the normal detail fetch, not the overlay.
            // The first arm keeps the spawn epoch (see above). A LATER re-arm
            // (fork / re-resume) baselines at the instant the session id
            // actually CHANGED — not at this tick: the frontend fires its
            // follow-up prompt the moment the fork resolves, so records can
            // land in the forked transcript seconds before this poll notices;
            // a tick-time epoch would misclassify them as copied history (the
            // copy carries ORIGINAL, pre-fork timestamps — the changed-at
            // instant cleanly separates the two).
            let epoch = if first_arm_done {
                session_changed_at.unwrap_or_else(std::time::SystemTime::now)
            } else {
                spawn_epoch
            };
            if first_arm_done {
                // An unconsumed `/clear` from the session being LEFT must not
                // authorize a rollover hunt against the one being entered,
                // which never cleared. One typed into the new session between
                // the switch and this poll survives — same `session_changed_at`
                // the epoch above is taken from.
                ledger.expire_clear_request_before(session_changed_at);
            }
            first_arm_done = true;
            ws.rearm(session_id.clone(), epoch);
        }

        // File I/O + JSON parsing + turn grouping are blocking work; a large
        // tail after a long foreground turn must not stall the runtime.
        let ledger_ref = Arc::clone(&ledger);
        let projects_for_tick = projects_dir.clone();
        let cwd_for_tick = cwd.clone();
        let conn_for_tick = conn_id.clone();
        let joined = tokio::task::spawn_blocking(move || {
            let mut ws = ws;
            let event = ws.tick(
                &ledger_ref,
                &projects_for_tick,
                &cwd_for_tick,
                &conn_for_tick,
                is_prompting,
                turn_ended_abnormally,
            );
            (ws, event)
        })
        .await;
        let event = match joined {
            Ok((returned, event)) => {
                ws = returned;
                event
            }
            Err(e) => {
                // Tick panicked (never expected — it is written to skip bad
                // input). Start over with a fresh baseline rather than killing
                // the watch for the rest of the connection's life.
                tracing::warn!(target: "codeg_lib::acp::background_watch", "[bg-watch] tick panicked, re-arming: {e}");
                ws = WatchState::new();
                continue;
            }
        };

        // Deliberately OUTSIDE the activity emit below: a tick whose tail is
        // nothing but an `ai-title` record produces no turns, no settlements
        // and no accounting change, so `tick` correctly returns `None` — which
        // is the common case for a title generated after the last turn ended.
        publish_tick_titles(&mut ws, &state, &emitter).await;

        // A task's output is the agent still at work: move the connection's
        // keep-alive clock with it (`SessionState::watcher_counts_work`), or a
        // long run with nothing else to report — no settle, no new turn — would
        // lose its idle-sweep exemption one window after the last event while
        // it is still writing. No event: nothing on screen changes.
        if std::mem::take(&mut ws.output_seen) {
            state.write().await.background_activity_at = Some(chrono::Utc::now());
        }

        if let Some(new_id) = ws.pending_transcript_id.take() {
            tracing::info!(target: "codeg_lib::acp::background_watch", 
                "[bg-watch] transcript rollover connection={} to={}",
                conn_id,
                new_id
            );
            emit_with_state(
                &state,
                &emitter,
                AcpEvent::TranscriptRolledOver {
                    transcript_id: new_id,
                },
            )
            .await;
        }

        if let Some(event) = event {
            if let AcpEvent::BackgroundActivity {
                turns,
                settled,
                outstanding,
                watermark,
                ..
            } = &event
            {
                tracing::info!(target: "codeg_lib::acp::background_watch", 
                    "[bg-watch] surfacing connection={} turns={} settled={} outstanding={} watermark={}",
                    conn_id,
                    turns.len(),
                    settled.len(),
                    outstanding,
                    watermark
                );
            }
            emit_with_state(&state, &emitter, event).await;
        }
    }
}

/// One launched-but-unresolved background task.
struct TaskEntry {
    kind: BackgroundTaskKind,
    /// The max-age valve's clock: when the task last showed it is still at
    /// work — its launch, then every change to its output file
    /// ([`TaskIdentity::output`]). Counted from the last output rather than
    /// the launch, so a dev server or a long test run that keeps writing is
    /// kept however long it runs, and only one that has gone silent for the
    /// whole keep-alive window stops counting.
    last_output: Instant,
    /// The output file's modification time as last read, to tell new output
    /// from a file that merely still exists.
    output_mtime: Option<std::time::SystemTime>,
    /// Wall-clock launch time, for the frontend's elapsed time.
    started_at_ms: i64,
}

impl TaskEntry {
    fn new(kind: BackgroundTaskKind) -> Self {
        Self {
            kind,
            last_output: Instant::now(),
            output_mtime: None,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }
}

/// Where Claude Code says a background shell writes its output, from the
/// launch ack's `tool_result` text: "Command running in background with ID:
/// <id>. Output is being written to: <path>. …". The path ends in the task's
/// own file, `<id>.output`, and is read whole up to it — it may hold spaces, or
/// a directory that itself ends in `.output`. `None` when the text has no such
/// sentence (an older CLI); the task then keeps only its launch as output.
fn shell_output_path(record: &serde_json::Value, task_id: &str) -> Option<PathBuf> {
    const MARKER: &str = "Output is being written to: ";
    let file_name = format!("{task_id}.output");
    let blocks = record.get("message")?.get("content")?.as_array()?;
    blocks.iter().find_map(|block| {
        if block.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
            return None;
        }
        let texts: Vec<&str> = match block.get("content")? {
            serde_json::Value::String(text) => vec![text.as_str()],
            serde_json::Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part.get("text").and_then(|t| t.as_str()))
                .collect(),
            _ => return None,
        };
        texts.into_iter().find_map(|text| {
            let rest = &text[text.find(MARKER)? + MARKER.len()..];
            let line = rest.lines().next()?;
            // The file name ends the path where the sentence goes on: at the
            // sentence's full stop, a space, or the end of the text.
            let end = line.match_indices(file_name.as_str()).find_map(|(at, _)| {
                let end = at + file_name.len();
                let after = &line[end..];
                (after.is_empty()
                    || after.starts_with(". ")
                    || after == "."
                    || after.starts_with(char::is_whitespace))
                .then_some(end)
            })?;
            let path = line[..end].trim();
            (!path.is_empty()).then(|| PathBuf::from(path))
        })
    })
}

/// A background sub-agent's own transcript, which grows while it works:
/// `<session>/subagents/agent-<id>.jsonl` beside the session's `<session>.jsonl`.
fn subagent_transcript_path(session_file: &Path, agent_id: &str) -> PathBuf {
    session_file
        .with_extension("")
        .join("subagents")
        .join(format!("agent-{agent_id}.jsonl"))
}

/// What a task's launch said about it: the launching call and the task's own
/// description. Kept apart from [`TaskEntry`], and past the task's settle,
/// because a `SendMessage` re-arms a settled sub-agent under the SAME id with
/// no launch record of its own to read them from.
#[derive(Clone, Default)]
struct TaskIdentity {
    tool_use_id: Option<String>,
    description: Option<String>,
    /// The file the task writes its output to (see [`TaskEntry::last_output`]).
    output: Option<PathBuf>,
}

/// The current out-of-turn episode: a contiguous run of transcript records
/// not belonging to any codeg-sent prompt turn, assembled into turns via the
/// detail parser's own Stage A/B.
struct Episode {
    /// Byte offset of the episode's initiating record — the stable base of
    /// this episode's overlay turn ids (`bg-<start_offset>-<idx>`).
    start_offset: u64,
    acc: ClaudeRecordAccumulator,
    /// turn id → content hash at last emission, for changed-turn upserts.
    emitted_hashes: HashMap<String, u64>,
    /// The task id of the `<task-notification>` that initiated this episode,
    /// or `None` for any other out-of-turn initiator (a cron prompt, other
    /// injected text). Carried across a force-rotation (same continuous
    /// out-of-turn stretch, just re-based) — see `classify_and_feed`. Used by
    /// `collect_changed_turns` to tag each collected turn for the held-turn
    /// suppression filter in `tick()`.
    origin_task_id: Option<String>,
}

enum Mode {
    /// Records belong to a codeg-sent prompt turn — the wire renders them.
    Foreground,
    /// Records are out-of-turn — the overlay renders them.
    Background,
}

pub struct WatchState {
    session_id: Option<String>,
    file: Option<PathBuf>,
    /// Bytes consumed through the last complete line — the emitted watermark.
    committed: u64,
    /// Bytes after `committed`: a trailing partial line awaiting its newline.
    carry: Vec<u8>,
    /// Last observed (mtime, len): the cheap "did anything change" gate.
    last_stat: Option<(Option<std::time::SystemTime>, u64)>,
    mode: Mode,
    episode: Option<Episode>,
    tasks: HashMap<String, TaskEntry>,
    /// A tracked task wrote output since `run_watch` last looked (see
    /// [`Self::observe_task_output`]).
    output_seen: bool,
    /// Task id → what its launch said ([`TaskIdentity`]). Never pruned on a
    /// settle (a resume re-arms the id), so it shares `settled_ids`' lifetime
    /// and is carried across a fork / `/clear` with it.
    task_identities: HashMap<String, TaskIdentity>,
    /// Task ids that have settled at least once — a later `SendMessage` to
    /// such an id re-arms it (the resumed sub-agent will notify again).
    settled_ids: HashSet<String>,
    /// Task ids launched (an `async_launched`/`backgroundTaskId` ack seen)
    /// while the connection's CURRENTLY (or most recently) active turn was
    /// `Prompting`. An `async_launched` (sub-agent) id is inserted here;
    /// `backgroundTaskId` (shell) ids deliberately are NOT (see `account()`).
    /// Cleared on every Connected→Prompting rising edge (each turn starts
    /// with an empty set) AND, early, the instant a turn is observed to have
    /// ended abnormally (see `last_turn_ended_abnormally` below) — otherwise
    /// it persists UNCHANGED across a normal Prompting→Connected falling
    /// edge, with no time limit. Used to detect an out-of-turn
    /// `<task-notification>` follow-up that belongs to a turn #870
    /// (claude-agent-acp v0.59.0) is holding open for its own spawned
    /// sub-agents: that follow-up's content is already rendering on the wire,
    /// so the OVERLAY turn for it must be suppressed to avoid double-rendering
    /// it (`tick()`'s `changed_turns` filter). The `settled` notification for
    /// the same task is NOT suppressed — the frontend needs it to flip the
    /// launch card, and it patches that card in-memory rather than re-parsing
    /// the transcript, so it can't double-render (see `tick()`). No time window
    /// is needed: the set's own lifetime — cleared only at the next rising
    /// edge — already covers the case where the turn's tail content is read by
    /// a tick strictly AFTER the falling edge (the watcher polls on its own
    /// cadence, independent of exactly when the turn settles), for however long
    /// that takes.
    current_turn_launched_ids: HashSet<String>,
    /// `Prompting` state observed at the previous tick — the edge detector for
    /// `current_turn_launched_ids` above.
    was_prompting: bool,
    /// A codeg-sent prompt has been matched in the transcript and the model has
    /// not answered it yet. Within that window the CLI writes the rest of the
    /// SUBMISSION — a slash command's `<local-command-stdout>`, the `isMeta`
    /// instruction `/goal` injects for the model, image metadata — and
    /// `turn_initiator_text` reads those as fresh initiators (they are user
    /// records with text, and the ledger has nothing left to match them
    /// against). Flipping to `Background` there re-renders the wire's own reply
    /// as an overlay: the observed `/goal` bug, where the whole answer appeared
    /// twice.
    ///
    /// Four things bound it, because a swallowed initiator is worse than a
    /// duplicate (a duplicate self-heals on the next detail refetch; a turn that
    /// never reaches the overlay is missing from the LIVE view until then):
    /// only records carrying the matched prompt's own `promptId` are affected
    /// (`foreground_submission_id` — a submission id is per-submission, so an
    /// autonomous prompt always has a different one, or none); the model's first
    /// record closes the window; any non-prompting tick closes it (so a turn
    /// that ends without ever answering cannot strand it); and a
    /// `<task-notification>` is exempt outright — it settles on its own schedule
    /// and its follow-up has no other live place to render.
    foreground_awaiting_reply: bool,
    /// `promptId` of the ledger-matched record that opened the window above.
    /// `None` when that record carried none, which disables the window entirely
    /// — without an id there is no way to tell a submission's own records from
    /// an unrelated initiator, and the safe failure is the pre-fix duplicate,
    /// never a hidden turn.
    foreground_submission_id: Option<String>,
    /// The records of a compaction read in `Foreground` mode, held back until
    /// the transcript says whose it is (see [`is_held_compaction_record`]).
    ///
    /// Claude Code writes a `/compact` in this order: the `compact_boundary`
    /// record, the continuation summary, the `<local-command-caveat>`, and only
    /// then the command's own echo. Which turn the compaction belongs to is
    /// known only at the echo: a `/compact` codeg sent matches the ledger, and
    /// the wire renders it. One the ledger does not hold is out-of-turn — the
    /// one claude-agent-acp 0.101.0 sends itself when a large session has sat
    /// idle for 54 minutes (#1522), with no prompt open — and opens an episode.
    /// That episode is handed these records first, so the overlay draws the
    /// divider and its summary exactly as the history parse will, instead of
    /// the echo alone (which the parser drops when no divider precedes it) —
    /// unless codeg is prompting when the echo is read: a prompt sent while
    /// the compaction ran takes its remaining frames into the wire's turn. Any
    /// other record ends the hold: an `assistant` record is the turn going on
    /// after the CLI compacted it automatically, which the wire renders.
    held_compaction: Vec<serde_json::Value>,
    /// `Prompting` state for the tick currently being processed. Set once at
    /// `tick()` entry from the caller-supplied snapshot so `account()` (called
    /// per transcript line within the same tick) can read it without an extra
    /// parameter threaded through every call site.
    currently_prompting: bool,
    /// `MessageTurn.id` → the out-of-turn episode's origin task id (`None` if
    /// the episode wasn't initiated by a `<task-notification>`, e.g. a cron
    /// prompt), for turns collected THIS tick by `collect_changed_turns`.
    /// Drained by the suppression filter at the end of `tick()` — entries
    /// never outlive the tick that created them.
    turn_origin_task_ids: HashMap<String, Option<String>>,
    last_disk_activity: Option<Instant>,
    /// The outstanding set as last emitted, sorted (see `outstanding_tasks`).
    /// Compared whole rather than by count: a task that settles while another
    /// starts leaves the count alone but changes what the frontend lists.
    last_emitted_tasks: Vec<BackgroundOutstandingTask>,
    /// Deadline of the pending `ScheduleWakeup`: its scheduled time plus
    /// [`WAKEUP_GRACE`]. The CLI holds one wakeup per session (a later call
    /// replaces it), and the wakeup lives only in the CLI process, so ending
    /// the connection before it fires loses it. Counted in `outstanding` but
    /// not listed in `outstanding_tasks`: it is not running and has no stop.
    pending_wakeup: Option<Instant>,
    /// `outstanding` as last emitted. The wakeup is not in the task list, so
    /// the list comparison alone would miss it arriving or leaving.
    last_emitted_outstanding: u32,
    /// When the count is re-sent while a wakeup is pending: half a keep-alive
    /// max age after the last `BackgroundActivity`. The sweep exemption lapses
    /// one max age after the last event, and a wakeup can be scheduled close
    /// to an hour out, past that window. Other tasks expire at max age anyway,
    /// so only a pending wakeup needs this.
    next_heartbeat_at: Option<Instant>,
    armed_logged: bool,
    /// Base of the most recently created episode's id namespace. Episode
    /// bases must be STRICTLY increasing: two episodes created while
    /// processing one tick's batch would otherwise share `committed` (it
    /// advances per batch, not per record) and collide their `bg-<base>-…`
    /// ids — the frontend upserts by id, so a collision conflates turns.
    last_episode_base: u64,
    /// Wall-clock boundary for the arm baseline: records at/after this
    /// instant belong to this watch's lifetime and are processed even when
    /// they were written before the transcript file was first discovered;
    /// records before it are pre-existing history. Set by `rearm`.
    epoch: Option<std::time::SystemTime>,
    /// Newest non-empty `custom-title` / `ai-title` value this watch has read
    /// off the transcript, in the parser's own two slots (`parsers::claude::
    /// capture_title_record`). Kept separate rather than folded into one
    /// string so the user's `/rename` keeps winning over a title Claude Code
    /// generates afterwards, exactly as `parse_conversation_detail` resolves
    /// the pair over the whole file.
    ///
    /// Seeded from the skipped pre-baseline history at arm time
    /// (`seed_titles_from_history`) precisely because that resolution IS a
    /// whole-file rule — the two records are appended independently, so the
    /// tail alone is not enough to resolve them.
    custom_title: Option<String>,
    ai_title: Option<String>,
    /// A resolved title this watch read but has not published yet. Set only
    /// when a title RECORD actually changed the resolution, so a session with
    /// a settled name costs nothing per tick.
    pending_title: Option<String>,
    /// Transcript uuid of a Claude `/clear` rollover this watch just adopted.
    /// The ACP session id is unchanged, so this is the id `conversation.external_id`
    /// must be re-pointed at. Consumed by `run_watch` after the tick.
    pending_transcript_id: Option<String>,
    /// The last read of `file` failed (it exists but cannot be read). Cleared
    /// by the next read that succeeds and by adopting a file.
    read_failed: bool,
    /// Transcript uuid this watch rolled over ONTO, kept for as long as the
    /// watch lives. `find_session_file_in` resolves the ACP session id, which
    /// after a `/clear` names the abandoned file — so a re-locate (the stat
    /// error path below nulls `file`) has to ask for this id instead, or the
    /// watch would silently fall back onto the dead transcript. Cleared by
    /// `rearm`: a fork/resume is a different session, not this chain.
    rolled_over_id: Option<String>,
}

impl Default for WatchState {
    fn default() -> Self {
        Self::new()
    }
}

impl WatchState {
    pub fn new() -> Self {
        Self {
            session_id: None,
            file: None,
            committed: 0,
            carry: Vec::new(),
            last_stat: None,
            mode: Mode::Foreground,
            episode: None,
            tasks: HashMap::new(),
            output_seen: false,
            task_identities: HashMap::new(),
            settled_ids: HashSet::new(),
            current_turn_launched_ids: HashSet::new(),
            was_prompting: false,
            foreground_awaiting_reply: false,
            foreground_submission_id: None,
            held_compaction: Vec::new(),
            currently_prompting: false,
            turn_origin_task_ids: HashMap::new(),
            last_disk_activity: None,
            // Empty, as consumers assume until told otherwise, so the first
            // tick must not emit an accounting-only event for a connection
            // with no background work.
            last_emitted_tasks: Vec::new(),
            pending_wakeup: None,
            last_emitted_outstanding: 0,
            next_heartbeat_at: None,
            armed_logged: false,
            last_episode_base: 0,
            epoch: None,
            custom_title: None,
            ai_title: None,
            pending_title: None,
            pending_transcript_id: None,
            read_failed: false,
            rolled_over_id: None,
        }
    }

    /// The session's name as this watch currently understands it: the user's
    /// own `/rename` first, then Claude Code's generated summary — the same
    /// precedence `parsers::claude` applies when it resolves the whole file.
    fn resolved_title(&self) -> Option<String> {
        self.custom_title.clone().or_else(|| self.ai_title.clone())
    }

    /// Whether this watch reads the session's transcript, the file whose title
    /// records the history parser resolves too: it has the file and its last
    /// read of it did not fail. Until it does (it retries the lookup every
    /// tick), or for good when the agent writes where codeg does not look, or
    /// while the file cannot be read, the adapter's wire title is the only one
    /// codeg has (`session_title::release_held_wire_title`).
    pub fn reads_transcript(&self) -> bool {
        self.file.is_some() && !self.read_failed
    }

    /// Fold one transcript record into the title slots, queueing the result
    /// for publication when it changed the resolved name.
    ///
    /// Claude Code writes its generated title as a dedicated `ai-title`
    /// record, and it lands whenever the background summarizer finishes —
    /// routinely AFTER the turn that triggered it has already ended. The ACP
    /// adapter only reads the name back at turn-end, so on a short session
    /// that title is never published and the conversation keeps its
    /// first-prompt fallback name. The watcher is already tailing these exact
    /// bytes, so surfacing the record here is what makes the name appear
    /// while the session is still live instead of on its next detail load.
    ///
    /// Only records that carry a title are inspected — everything else costs
    /// one string compare.
    fn capture_title(&mut self, value: &serde_json::Value) {
        let record_type = value.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if !matches!(record_type, "custom-title" | "ai-title") {
            return;
        }
        let before = self.resolved_title();
        capture_title_record(value, record_type, &mut self.custom_title, &mut self.ai_title);
        let after = self.resolved_title();
        // `capture_title_record` ignores blank values, so `after` is `None`
        // only when nothing has ever been captured — never a clear.
        if after.is_some() && after != before {
            self.pending_title = after;
        }
    }

    /// Allocate the id-namespace base for a new episode: the current byte
    /// offset, tie-broken upward so consecutive episodes never collide even
    /// when created within a single tick's batch.
    fn next_episode_base(&mut self) -> u64 {
        let base = self.committed.max(self.last_episode_base + 1);
        self.last_episode_base = base;
        base
    }

    fn rearm(&mut self, session_id: String, epoch: std::time::SystemTime) {
        let tasks = std::mem::take(&mut self.tasks);
        let task_identities = std::mem::take(&mut self.task_identities);
        let settled_ids = std::mem::take(&mut self.settled_ids);
        let pending_wakeup = self.pending_wakeup.take();
        *self = Self::new();
        // Keep the accounting across a fork/resume of the same CLI process —
        // the background work is still running in it; the max-age valve and
        // future notifications (same task-id) still resolve these entries.
        // `settled_ids` must survive too: a post-fork `SendMessage(to: <id>)`
        // resumes a sub-agent that settled BEFORE the fork, and without the
        // set the re-arm is missed — outstanding stays 0 and closing the tab
        // could kill the resumed work.
        self.tasks = tasks;
        self.task_identities = task_identities;
        self.settled_ids = settled_ids;
        self.pending_wakeup = pending_wakeup;
        self.session_id = Some(session_id);
        self.epoch = Some(epoch);
    }

    /// Switch onto a `/clear` successor transcript without changing the ACP
    /// session id (the adapter keeps that id). The new file is a fresh
    /// conversation, so the episode/title/offset state resets; overlay events
    /// still carry the original session id so the frontend can map them.
    ///
    /// Task accounting crosses over for the same reason it crosses a fork
    /// (see `rearm`): `/clear` replaces Claude's context, it does not stop the
    /// delegations, background shells or pending wakeup already there — dropping them would
    /// zero `outstanding`, release the frontend's sweep exemption, and let
    /// closing the tab kill work that is still in flight.
    fn adopt_rollover(&mut self, new_id: String, f: PathBuf) {
        let session_id = self.session_id.take();
        let tasks = std::mem::take(&mut self.tasks);
        let task_identities = std::mem::take(&mut self.task_identities);
        let settled_ids = std::mem::take(&mut self.settled_ids);
        let pending_wakeup = self.pending_wakeup.take();
        *self = Self::new();
        self.session_id = session_id;
        self.tasks = tasks;
        self.task_identities = task_identities;
        self.settled_ids = settled_ids;
        self.pending_wakeup = pending_wakeup;
        self.pending_transcript_id = Some(new_id.clone());
        self.rolled_over_id = Some(new_id);
        self.epoch = Some(std::time::UNIX_EPOCH);
        self.adopt_file(f);
    }

    fn poll_delay(&self) -> Duration {
        let recently_active = self
            .last_disk_activity
            .is_some_and(|at| at.elapsed() < RECENT_ACTIVITY_WINDOW);
        if !self.tasks.is_empty() || recently_active {
            POLL_ACTIVE
        } else {
            POLL_IDLE
        }
    }

    /// One poll tick: stat-gate, tail-read complete lines, account + classify
    /// each record, regroup the episode, and decide what (if anything) to
    /// emit. Never panics on malformed input — bad lines are skipped.
    ///
    /// `is_prompting` is a snapshot of the connection's `Prompting` status
    /// taken by the async caller right before this (blocking) tick runs — see
    /// `current_turn_launched_ids`'s doc comment for why the watcher needs it.
    /// `turn_ended_abnormally` is a snapshot of `SessionState::
    /// last_turn_ended_abnormally` taken at the same instant — meaningful only
    /// on the tick that observes the falling edge (see below).
    ///
    /// `projects_dir` is where the transcript is looked for (see
    /// [`spawn_if_claude`]).
    pub fn tick(
        &mut self,
        ledger: &PromptLedger,
        projects_dir: &Path,
        cwd: &str,
        conn_id: &str,
        is_prompting: bool,
        turn_ended_abnormally: bool,
    ) -> Option<AcpEvent> {
        let session_id = self.session_id.clone()?;

        // Rising edge (a fresh turn started prompting): ids a PAST turn
        // launched must not suppress an out-of-turn follow-up that has
        // nowhere else to render. Falling edge: if the turn ended abnormally
        // (cancelled/refused/etc — its content never reached the wire),
        // release its launched ids NOW rather than waiting for the next
        // rising edge — there is no live view left for a late notification to
        // duplicate, so the overlay is correctly the only place left for it
        // to render. A NORMAL falling edge leaves the set untouched: it stays
        // suppression-eligible, with no time limit, until the next rising
        // edge (see `current_turn_launched_ids`'s doc comment).
        // `account()` reads `currently_prompting` per-line below without its
        // own parameter.
        if is_prompting && !self.was_prompting {
            self.current_turn_launched_ids.clear();
        }
        if !is_prompting && self.was_prompting && turn_ended_abnormally {
            self.current_turn_launched_ids.clear();
        }
        // Not prompting ⇒ no submission is in flight, so the window is closed.
        // Deliberately a LEVEL check, not the falling edge the launched-ids use:
        // an edge can be missed entirely (a whole turn can start and finish
        // between two polls, and this tick's own lines can re-open the window
        // AFTER the edge was handled), which would strand the flag set with no
        // later edge to clear it — and a stranded flag swallows the next
        // genuinely autonomous initiator. The level check cannot strand.
        // Re-arming within the same tick is still correct: the flag is set by
        // the LEDGER MATCH in the line loop below, not by this snapshot, so a
        // turn read entirely after it ended still classifies exactly as it did
        // live. And since the first `!is_prompting` observation is the falling
        // edge, this adds no new exposure to the snapshot's race with the wire.
        if !is_prompting {
            self.foreground_awaiting_reply = false;
        }
        self.was_prompting = is_prompting;
        self.currently_prompting = is_prompting;

        // Expire tasks that have written no output for the keep-alive max age,
        // so a lost completion can't pin the connection alive forever; the
        // emitted outstanding drop also releases the frontend's sweep
        // exemption mirror.
        self.observe_task_output();
        let max_age = background_keepalive_max_age()
            .to_std()
            .unwrap_or(Duration::from_secs(3600));
        let before = self.tasks.len();
        self.tasks.retain(|id, t| {
            let keep = t.last_output.elapsed() < max_age;
            if !keep {
                tracing::info!(target: "codeg_lib::acp::background_watch", 
                    "[bg-watch] expiring {} task={id} after max-age without output (completion never observed)",
                    t.kind.as_str()
                );
            }
            keep
        });
        let mut expired_any = self.tasks.len() != before;
        if self
            .pending_wakeup
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] expiring scheduled wakeup past its deadline (never fired)");
            self.pending_wakeup = None;
            expired_any = true;
        }

        // Locate the transcript (it may not exist yet for a brand-new
        // session; retry every tick until it does). After a `/clear` the ACP
        // session id names the ABANDONED file, so the lookup asks for the id
        // this watch rolled onto instead.
        if self.file.is_none() {
            let lookup_id = self.rolled_over_id.clone().unwrap_or_else(|| session_id.clone());
            if let Some(f) = find_session_file_in(projects_dir, &lookup_id) {
                self.adopt_file(f);
            }
            if let Some(f) = &self.file {
                if !self.armed_logged {
                    self.armed_logged = true;
                    tracing::info!(target: "codeg_lib::acp::background_watch", 
                        "[bg-watch] armed connection={} session={} baseline={} file={}",
                        conn_id,
                        session_id,
                        self.committed,
                        f.display()
                    );
                }
            }
        }

        // `/clear` leaves the original `{session_id}.jsonl` in place and
        // writes a sibling uuid file. Look for that successor ONLY while a
        // `/clear` this connection sent is still outstanding: the on-disk
        // evidence alone cannot tell our own rollover from the rollover of
        // any other conversation open on the same folder, and adopting a
        // stranger's transcript would re-point this row's `external_id` at a
        // session it does not own (see `PromptLedger::clear_rollover_expected`).
        if ledger.clear_rollover_expected() {
            if let Some(current) = self.file.clone() {
                if let Some((new_id, new_path)) =
                    find_clear_rollover_successor(&current, &session_id)
                {
                    if self.file.as_ref() != Some(&new_path) {
                        tracing::info!(target: "codeg_lib::acp::background_watch", 
                            "[bg-watch] /clear rollover connection={} from={} to={} file={}",
                            conn_id,
                            session_id,
                            new_id,
                            new_path.display()
                        );
                        ledger.consume_clear_request();
                        self.adopt_rollover(new_id, new_path);
                    }
                }
            }
        }
        let path = self.file.clone()?;

        // Cheap gate: unchanged (mtime, len) and no pending partial line means
        // nothing to read this tick.
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(target: "codeg_lib::acp::background_watch", "[bg-watch] stat failed for {}: {e}", path.display());
                self.file = None; // session file may have moved; re-locate
                return None;
            }
        };
        let stat = (meta.modified().ok(), meta.len());
        let unchanged = self.last_stat.as_ref() == Some(&stat);
        self.last_stat = Some(stat);

        let mut changed_turns: Vec<MessageTurn> = Vec::new();
        let mut settled: Vec<BackgroundSettledInfo> = Vec::new();

        if meta.len() < self.committed {
            // Truncated/rewritten out from under us: re-baseline at EOF. The
            // frontend overlay reconciles on its next detail refetch.
            tracing::warn!(target: "codeg_lib::acp::background_watch", 
                "[bg-watch] transcript shrank ({} -> {}), re-baselining",
                self.committed,
                meta.len()
            );
            self.committed = meta.len();
            self.carry.clear();
            self.episode = None;
            self.held_compaction.clear();
            self.mode = Mode::Foreground;
        } else if !unchanged {
            match self.read_new_lines(&path) {
                Ok(lines) => {
                    self.read_failed = false;
                    if !lines.is_empty() {
                        self.last_disk_activity = Some(Instant::now());
                    }
                    for line in &lines {
                        let value: serde_json::Value = match serde_json::from_str(line) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        self.account(&value, &mut settled);
                        self.capture_title(&value);
                        self.classify_and_feed(&value, ledger, cwd, &mut changed_turns);
                    }
                    if !lines.is_empty() {
                        // Regroup once per tick (not per record): collect the
                        // episode's turns whose content changed since the last
                        // emission.
                        self.collect_changed_turns(cwd, &mut changed_turns);
                    }
                }
                Err(e) => {
                    // Retried on every tick (`last_stat` forgotten), so a file
                    // that becomes readable again without changing length or
                    // mtime (a permission fix) is read on the next tick. Logged
                    // once per run of failures.
                    if !self.read_failed {
                        tracing::warn!(target: "codeg_lib::acp::background_watch", "[bg-watch] read failed for {}: {e}", path.display());
                    }
                    self.read_failed = true;
                    self.last_stat = None;
                    return None;
                }
            }
        }

        // Held-turn OVERLAY suppression: a turn #870 (claude-agent-acp v0.59.0)
        // is holding open for its own spawned sub-agents renders their follow-up
        // content on the wire
        // already, so the OVERLAY copy of that content (a `changed_turns` entry)
        // must NOT also render — that's the double-render this drop prevents. No
        // time window is needed: an id's membership in `current_turn_launched_ids`
        // alone closes the TOCTOU race a naive "is_prompting right now" check
        // would miss (the turn's own tail content can be read by THIS tick
        // strictly after the falling edge, even though it was genuinely
        // wire-rendered a beat earlier while still `Prompting`) — the set simply
        // isn't cleared until the next rising edge (or immediately, for an
        // abnormal ending — see `tick()`'s entry). Every other out-of-turn turn
        // (cron//loop autonomous turns have no originating task id at all; a
        // notification for a task some OTHER, already-superseded turn launched
        // isn't in THIS turn's set; background shells are never inserted into the
        // set at all — see `account()`) passes through unaffected.
        //
        // `settled` is deliberately NOT filtered the same way. It carries the
        // task's terminal state + `<result>` + launching `tool_use_id`, which the
        // frontend needs to flip the launch CARD (`AgentToolCallPart`) from
        // "running in background" to its completed/result form — the ONLY trigger
        // for that flip. Filtering it (as an earlier iteration did) left the card
        // frozen forever, because `settled.push` fires exactly once per
        // notification record and the bytes are never re-read. Un-filtering it
        // does NOT re-introduce a double-render: the frontend patches the
        // existing card in-memory from this payload (`resolveBackgroundTask`)
        // rather than issuing the `refetchDetail` it used to — see §3.2.
        // `outstanding`/`watermark` are computed independently and untouched by
        // this filter, so the sweep-exemption accounting stays accurate.
        changed_turns.retain(|t| {
            let origin = self.turn_origin_task_ids.remove(&t.id).flatten();
            !matches!(origin, Some(task_id) if self.current_turn_launched_ids.contains(&task_id))
        });

        let outstanding_tasks = self.outstanding_tasks();
        let outstanding = outstanding_tasks.len() as u32 + u32::from(self.pending_wakeup.is_some());
        let heartbeat_due = self.pending_wakeup.is_some()
            && self
                .next_heartbeat_at
                .is_some_and(|at| Instant::now() >= at);
        let accounting_changed = expired_any
            || heartbeat_due
            || self.last_emitted_outstanding != outstanding
            || self.last_emitted_tasks != outstanding_tasks;
        if changed_turns.is_empty() && settled.is_empty() && !accounting_changed {
            return None;
        }
        self.last_emitted_tasks = outstanding_tasks.clone();
        self.last_emitted_outstanding = outstanding;
        self.next_heartbeat_at = (!max_age.is_zero())
            .then(|| Instant::now().checked_add(max_age / 2))
            .flatten();
        Some(AcpEvent::BackgroundActivity {
            session_id,
            turns: changed_turns,
            outstanding,
            outstanding_tasks,
            settled,
            watermark: self.committed,
        })
    }

    /// Adopt a just-discovered transcript file, choosing the arm baseline.
    /// History (records before `epoch`) renders via the detail fetch and is
    /// skipped; records at/after `epoch` — a first prompt or launch ack
    /// written between session creation and this discovery — are processed
    /// like any other appended record. Without an epoch (never armed via
    /// `rearm`), falls back to EOF, the pure-history behavior.
    fn adopt_file(&mut self, f: PathBuf) {
        if let Ok(meta) = std::fs::metadata(&f) {
            // `baseline_offset_since` never lands inside a trailing partial
            // line; the EOF fallback covers only an unreadable file (where
            // the tail reader will re-locate anyway).
            self.committed = self
                .epoch
                .and_then(|e| baseline_offset_since(&f, e))
                .unwrap_or(meta.len());
            // Deliberately do NOT pre-seed `last_stat`: the stat gate below
            // must see this tick as changed so a baseline that landed BEFORE
            // EOF (pre-discovery records to process) is read immediately, not
            // on the next unrelated append.
            self.seed_titles_from_history(&f, self.committed);
        }
        self.read_failed = false;
        // Records held from another file belong to none of this one's turns.
        self.held_compaction.clear();
        self.file = Some(f);
    }

    /// Fold the title records in the SKIPPED history into the title slots,
    /// without queueing any of them for publication.
    ///
    /// `customTitle ?? aiTitle` is a WHOLE-FILE rule, and Claude Code appends
    /// the two records INDEPENDENTLY: `/rename` writes a lone `custom-title`,
    /// the background summarizer writes a lone `ai-title` (verified in the
    /// 2.1.185 CLI — two separate one-record writers, plus a metadata flush
    /// that re-emits whichever are set). A session renamed before this watch
    /// armed therefore keeps its `custom-title` entirely in the history the
    /// baseline skips, and resolving over the tail alone would let the next
    /// `ai-title` publish over the user's own name — which the CLI re-emits
    /// constantly (228 identical copies in one observed transcript), so the
    /// exposure is not theoretical. Seeding costs one bounded read of the
    /// prefix, once per arm, on top of the whole-file read
    /// `baseline_offset_since` just did.
    ///
    /// `pending_title` is deliberately untouched: history renders through the
    /// ordinary detail fetch, which already resolved this same pair over these
    /// same bytes, so re-publishing it would rename on every reconnect.
    fn seed_titles_from_history(&mut self, path: &PathBuf, upto: u64) {
        if upto == 0 {
            return;
        }
        let Ok(file) = std::fs::File::open(path) else {
            return;
        };
        let mut reader = std::io::BufReader::new(file.take(upto));
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // Mirror the tail reader: a non-UTF-8 (or unparsable) line is
            // skipped, never fatal to the rest of the scan.
            let Ok(text) = std::str::from_utf8(&line) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(text.trim_end()) else {
                continue;
            };
            let Some(record_type) = value.get("type").and_then(|t| t.as_str()) else {
                continue;
            };
            capture_title_record(
                &value,
                record_type,
                &mut self.custom_title,
                &mut self.ai_title,
            );
        }
    }

    /// Read bytes appended since `committed`, returning COMPLETE lines only;
    /// a trailing partial line stays in `carry` until its newline arrives.
    ///
    /// Linear in the bytes read: each line is copied out of `carry` once, then
    /// the unread tail moves to a buffer of its own. One append can be large —
    /// a resume replays the surviving history into the same file — and
    /// splitting `carry` line by line instead gave every line a buffer as big
    /// as everything still unread, about bytes × lines / 2 in all (#885).
    fn read_new_lines(&mut self, path: &PathBuf) -> std::io::Result<Vec<String>> {
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(self.committed + self.carry.len() as u64))?;
        // Straight into `carry`. Bytes read before an error stay there, so the
        // next call returns their complete lines even if nothing new arrives.
        f.read_to_end(&mut self.carry)?;

        let mut lines = Vec::new();
        let mut consumed = 0;
        for line in self.carry.split_inclusive(|b| *b == b'\n') {
            let Some(body) = line.strip_suffix(b"\n") else {
                break; // the partial tail
            };
            consumed += line.len();
            // Mirror the detail parser: a non-UTF-8 line is skipped, but its
            // bytes still count toward the watermark.
            if let Ok(text) = std::str::from_utf8(body) {
                lines.push(text.to_owned());
            }
        }
        self.committed += consumed as u64;
        // Not `drain`: that would keep the whole batch's allocation alive
        // behind a partial line for as long as the session is watched.
        self.carry = self.carry[consumed..].to_vec();
        Ok(lines)
    }

    /// Count a pending `ScheduleWakeup` firing at `scheduled_for_ms` (epoch
    /// ms) until it fires, is stopped, or passes `scheduled_for_ms` +
    /// [`WAKEUP_GRACE`]. A later call replaces the earlier one, as the CLI
    /// does. One already past that deadline (a record read long after it was
    /// written) is not counted.
    fn register_wakeup(&mut self, scheduled_for_ms: u64) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let scheduled_for_ms = i64::try_from(scheduled_for_ms).unwrap_or(i64::MAX);
        let until_fire_ms = scheduled_for_ms.saturating_sub(now_ms);
        let left_ms = until_fire_ms.saturating_add(WAKEUP_GRACE.as_millis() as i64);
        if left_ms <= 0 {
            return;
        }
        let left = Duration::from_millis(left_ms as u64).min(WAKEUP_MAX_AHEAD + WAKEUP_GRACE);
        let Some(deadline) = Instant::now().checked_add(left) else {
            return;
        };
        tracing::info!(target: "codeg_lib::acp::background_watch",
            "[bg-watch] scheduled wakeup registered, fires in {}s",
            until_fire_ms.max(0) / 1000
        );
        self.pending_wakeup = Some(deadline);
    }

    /// The outstanding set as the frontend lists it, oldest first (ties by
    /// id, so the order — and the emission gate comparing it — is stable).
    fn outstanding_tasks(&self) -> Vec<BackgroundOutstandingTask> {
        let mut out: Vec<BackgroundOutstandingTask> = self
            .tasks
            .iter()
            .map(|(id, entry)| {
                let identity = self.task_identities.get(id).cloned().unwrap_or_default();
                BackgroundOutstandingTask {
                    task_id: id.clone(),
                    kind: entry.kind,
                    tool_use_id: identity.tool_use_id,
                    description: identity.description,
                    started_at_ms: entry.started_at_ms,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            a.started_at_ms
                .cmp(&b.started_at_ms)
                .then_with(|| a.task_id.cmp(&b.task_id))
        });
        out
    }

    /// Record what a launch ack says about its task: the `tool_use_id` of the
    /// `tool_result` block it answers, and the task's description. The first
    /// sighting wins — a resumed sub-agent's repeated ack keeps its original
    /// launching call, the card the frontend titles it from.
    fn remember_identity(
        &mut self,
        id: &str,
        record: &serde_json::Value,
        description: Option<&str>,
        kind: BackgroundTaskKind,
    ) {
        if self.task_identities.contains_key(id) {
            return;
        }
        let output = match kind {
            BackgroundTaskKind::Agent => self
                .file
                .as_deref()
                .map(|file| subagent_transcript_path(file, id)),
            BackgroundTaskKind::Shell => shell_output_path(record, id),
        };
        let tool_use_id = record
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .and_then(|blocks| {
                blocks.iter().find_map(|block| {
                    (block.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
                        .then(|| block.get("tool_use_id").and_then(|v| v.as_str()))
                        .flatten()
                })
            })
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let description = description
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_str(s, BACKGROUND_TASK_DESCRIPTION_MAX_CHARS));
        self.task_identities.insert(
            id.to_string(),
            TaskIdentity {
                tool_use_id,
                description,
                output,
            },
        );
    }

    /// Read every tracked task's output file and move its
    /// [`TaskEntry::last_output`] when the file changed. A task that never
    /// named a file is looked up where a sub-agent's would be, when it is one
    /// (a task first seen through an interim notification, or re-armed). Sets
    /// [`Self::output_seen`] when any task wrote something, so the connection's
    /// keep-alive clock moves with it (see `run_watch`).
    fn observe_task_output(&mut self) {
        let mut seen = false;
        for (id, entry) in &mut self.tasks {
            let path = self
                .task_identities
                .get(id)
                .and_then(|identity| identity.output.clone())
                .or_else(|| match entry.kind {
                    BackgroundTaskKind::Agent => self
                        .file
                        .as_deref()
                        .map(|f| subagent_transcript_path(f, id)),
                    BackgroundTaskKind::Shell => None,
                });
            let Some(path) = path else { continue };
            let Some(mtime) = std::fs::metadata(&path).and_then(|m| m.modified()).ok() else {
                continue;
            };
            if entry.output_mtime != Some(mtime) {
                entry.output_mtime = Some(mtime);
                entry.last_output = Instant::now();
                seen = true;
            }
        }
        if seen {
            self.output_seen = true;
        }
    }

    /// An interim `<task-notification>` ([`task_notification_is_interim`]):
    /// the sub-agent stopped while background work of its own still runs, or
    /// is being resumed with messages that came too late, and it notifies again
    /// when it is done. It is still alive in this CLI, so it stays in the count
    /// that keeps the connection out of the idle sweeps, and is not settled
    /// (the next, final notification settles it). One this watch never saw
    /// launch is counted from here: the CLI just said it runs, and the
    /// max-age valve still bounds a final notification that never comes.
    fn keep_interim_task(&mut self, id: &str) {
        let known = self.tasks.contains_key(id);
        self.tasks
            .entry(id.to_string())
            .or_insert_with(|| TaskEntry::new(BackgroundTaskKind::Agent));
        tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] interim notification task={id} known={known}, kept outstanding");
    }

    /// Task accounting for one record: launch acks; settlements via a
    /// `<task-notification>` record or one folded into a running turn, a
    /// `TaskOutput` result reaching a terminal `task.status`, or a
    /// `TaskStop`/`KillShell` call; and `SendMessage` re-arms of settled
    /// sub-agents. An interim notification settles nothing
    /// ([`Self::keep_interim_task`]).
    fn account(&mut self, value: &serde_json::Value, settled: &mut Vec<BackgroundSettledInfo>) {
        let record_type = value.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match record_type {
            // A task that settled while a turn ran: its notification is folded
            // into that turn (see `queued_task_notification`), and this is the
            // usual way a background task ends. Missed, the task kept the
            // connection exempt from the idle sweeps until its keep-alive
            // expired. Like a `TaskOutput` collection, it only leaves the
            // count, with no `settled` push: the agent takes the result inline,
            // so there is nothing to announce out of turn, and the launch card
            // gets its final state from the detail parse.
            "attachment" => {
                if let Some(raw) = queued_task_notification(value) {
                    if let Some(id) = capture_tag(task_notification_task_id_regex(), raw) {
                        if task_notification_is_interim(raw) {
                            self.keep_interim_task(&id);
                        } else {
                            if self.tasks.remove(&id).is_some() {
                                tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] settled task={id} folded into a turn");
                            }
                            self.settled_ids.insert(id);
                        }
                    }
                }
            }
            "user" => {
                // A scheduled wakeup fired: the CLI re-sent its prompt as a
                // turn of its own. A later `ScheduleWakeup` re-arms it. Only a
                // `loop_wakeup` fire counts: other scheduled turns (a cron
                // prompt) must not clear a wakeup still pending.
                if value.get("turnOrigin").and_then(|o| o.as_str()) == Some("scheduled")
                    && value.get("wakeupSource").and_then(|o| o.as_str()) == Some("loop_wakeup")
                    && self.pending_wakeup.take().is_some()
                {
                    tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] scheduled wakeup fired");
                }
                if let Some(tur) = value.get("toolUseResult") {
                    // A `ScheduleWakeup` ack: the CLI will re-send a prompt at
                    // `scheduledFor` (epoch ms).
                    if let (Some(at_ms), Some(_)) = (
                        tur.get("scheduledFor").and_then(|v| v.as_u64()),
                        tur.get("clampedDelaySeconds"),
                    ) {
                        self.register_wakeup(at_ms);
                    }
                    if tur.get("status").and_then(|s| s.as_str()) == Some("async_launched") {
                        if let Some(id) = tur
                            .get("agentId")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            // `entry().or_insert_with()`, not a blind `insert`:
                            // a re-observed id (e.g. a resumed sub-agent's ack
                            // repeating) must not reset `started_at` to now —
                            // that would restart the max-age clock from
                            // whatever tick last saw it instead of counting
                            // from first launch, silently extending how long a
                            // truly-abandoned task can pin the connection
                            // alive. The log fires only on first registration.
                            self.tasks.entry(id.to_string()).or_insert_with(|| {
                                tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] registered async agent task={id}");
                                TaskEntry::new(BackgroundTaskKind::Agent)
                            });
                            self.remember_identity(
                                id,
                                value,
                                tur.get("description").and_then(|v| v.as_str()),
                                BackgroundTaskKind::Agent,
                            );
                            // This turn is still `Prompting` at launch time — a
                            // later out-of-turn follow-up for this SAME id is
                            // therefore held-open content already rendering on
                            // the wire (see `current_turn_launched_ids`'s doc
                            // comment); mark it so `tick()`'s suppression
                            // filter can catch it.
                            if self.currently_prompting {
                                self.current_turn_launched_ids.insert(id.to_string());
                            }
                        }
                    } else if let Some(id) = tur
                        .get("backgroundTaskId")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                    {
                        // Same first-seen rationale as the agent branch above —
                        // doubly important here since a still-running shell is
                        // typically observed via REPEATED `BashOutput`-style
                        // reads of this identical shape.
                        self.tasks.entry(id.to_string()).or_insert_with(|| {
                            tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] registered background shell task={id}");
                            TaskEntry::new(BackgroundTaskKind::Shell)
                        });
                        self.remember_identity(id, value, None, BackgroundTaskKind::Shell);
                        // Deliberately NOT inserted into `current_turn_launched_ids`:
                        // #870 never holds a turn open for a shell (this
                        // module's own top-of-file doc comment — "a hold must
                        // NEVER wait on a shell"), so a shell's owning turn
                        // always ends via an ordinary `end_turn` while the
                        // shell keeps running. If shells were suppression-
                        // eligible, the unbounded (until-next-turn) lifetime
                        // of that set would silently swallow a shell's
                        // eventual completion for its entire realistic
                        // runtime — content that was never on the wire in the
                        // first place, with nothing to fall back on.
                    }

                    // Settle a task the agent collected via `TaskOutput`: its
                    // structured `task.status` reaching a terminal state means
                    // the task finished (exit recorded), even though no
                    // `<task-notification>` was ever written — the agent
                    // awaited it inline. This is the DOMINANT settle path for
                    // background shells, which almost never notify. No `settled`
                    // push on purpose: an inline-awaited collection must not
                    // raise an out-of-turn OS notification (the agent is
                    // mid-turn and already holds the result); only the
                    // outstanding count drops. `settled_ids` still records it so
                    // a later `SendMessage` resume can re-arm.
                    if let Some(task) = tur.get("task") {
                        if let Some(id) = task
                            .get("task_id")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                        {
                            let status =
                                task.get("status").and_then(|s| s.as_str()).unwrap_or("");
                            if is_terminal_task_status(status) && self.tasks.remove(id).is_some() {
                                self.settled_ids.insert(id.to_string());
                                tracing::info!(target: "codeg_lib::acp::background_watch", 
                                    "[bg-watch] settled task={id} via TaskOutput status={status}"
                                );
                            }
                        }
                    }
                }
                if let Some(text) = user_record_text(value) {
                    let trimmed = text.trim_start();
                    if trimmed.starts_with("<task-notification>") {
                        let task_id = capture_tag(task_notification_task_id_regex(), trimmed);
                        let status = capture_tag(task_notification_status_regex(), trimmed)
                            .unwrap_or_else(|| "completed".into());
                        let summary = capture_tag(task_notification_summary_regex(), trimmed)
                            .map(|s| unescape_task_notification_text(&s));
                        // The notification is self-contained: its `<tool-use-id>`
                        // is the launching tool call's id and `<result>` is the
                        // sub-agent's report. Carrying both lets the frontend flip
                        // the launch card in-memory (rewriting its marker) with no
                        // `refetchDetail` — see `BackgroundSettledInfo`'s doc. A
                        // background shell's notification names its `Bash` call
                        // as well (with no `<result>`); the frontend leaves that
                        // card alone.
                        let tool_use_id =
                            capture_tag(task_notification_tool_use_id_regex(), trimmed);
                        // Unescaped and capped as the cold-parse fold does, so
                        // the live card matches and a pathological report can't
                        // blow the event-stream size budget.
                        let result =
                            capture_tag(task_notification_result_regex(), trimmed).map(|r| {
                                truncate_str(
                                    &unescape_task_notification_text(&r),
                                    BACKGROUND_RESULT_MAX_CHARS,
                                )
                            });
                        if let Some(id) = task_id {
                            // An interim notification still flips the card, to
                            // its interim result, so the live card reads as the
                            // detail parse does; but the task is not settled.
                            let interim = task_notification_is_interim(trimmed);
                            if interim {
                                self.keep_interim_task(&id);
                            } else {
                                let known = self.tasks.remove(&id).is_some();
                                self.settled_ids.insert(id.clone());
                                tracing::info!(target: "codeg_lib::acp::background_watch", 
                                    "[bg-watch] settled task={id} status={status} known={known}"
                                );
                            }
                            settled.push(BackgroundSettledInfo {
                                task_id: id,
                                status,
                                summary,
                                tool_use_id,
                                result,
                                interim,
                            });
                        }
                    }
                }
            }
            "assistant" => {
                let Some(blocks) = value
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                else {
                    return;
                };
                for block in blocks {
                    if block.get("type").and_then(|t| t.as_str()) != Some("tool_use") {
                        continue;
                    }
                    let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    let input = block.get("input");
                    match name {
                        // A settled sub-agent can be resumed: `SendMessage(to:
                        // <id>)` re-arms its accounting entry (it will notify
                        // again — the notification's own <note> documents
                        // multi-notify).
                        "SendMessage" => {
                            let Some(to) =
                                input.and_then(|i| i.get("to")).and_then(|t| t.as_str())
                            else {
                                continue;
                            };
                            if self.settled_ids.remove(to) {
                                tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] re-armed resumed task={to}");
                                self.tasks.insert(
                                    to.to_string(),
                                    TaskEntry::new(BackgroundTaskKind::Agent),
                                );
                                // Mirrors the launch-time insert in the
                                // `async_launched` branch above: if THIS turn
                                // (the one issuing the resume) is itself held
                                // open by #870 for the resumed sub-agent, its
                                // second notification must be suppression-
                                // eligible the same way a freshly-launched
                                // one is — otherwise a resume-then-hold
                                // reproduces the same double-render.
                                if self.currently_prompting {
                                    self.current_turn_launched_ids.insert(to.to_string());
                                }
                            }
                        }
                        // `stop: true` ends the dynamic loop: no wakeup follows.
                        "ScheduleWakeup" => {
                            let stop = input.and_then(|i| i.get("stop")).and_then(|v| v.as_bool())
                                == Some(true);
                            if stop && self.pending_wakeup.take().is_some() {
                                tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] scheduled wakeup stopped");
                            }
                        }
                        // Explicit kill: the background task's process is gone,
                        // so it must leave the outstanding count now — no
                        // completion notification will follow. `TaskStop` names
                        // it via `task_id`, `KillShell` via `shell_id`.
                        "TaskStop" | "KillShell" => {
                            if let Some(id) = input
                                .and_then(|i| i.get("task_id").or_else(|| i.get("shell_id")))
                                .and_then(|t| t.as_str())
                                .filter(|s| !s.is_empty())
                            {
                                if self.tasks.remove(id).is_some() {
                                    self.settled_ids.insert(id.to_string());
                                    tracing::info!(target: "codeg_lib::acp::background_watch", "[bg-watch] settled task={id} via {name}");
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// Classify a record against the prompt ledger and feed out-of-turn ones
    /// into the current episode.
    fn classify_and_feed(
        &mut self,
        value: &serde_json::Value,
        ledger: &PromptLedger,
        cwd: &str,
        changed_turns: &mut Vec<MessageTurn>,
    ) {
        // The model has started answering the matched prompt: the rest of the
        // transcript is fair game for out-of-turn classification again.
        if value.get("type").and_then(|t| t.as_str()) == Some("assistant") {
            self.foreground_awaiting_reply = false;
        }

        // A compaction read while the wire owns the transcript waits for its
        // `/compact` echo to say whose it is (see `held_compaction`); any other
        // record ends the wait, and the records go wherever this one does.
        if matches!(self.mode, Mode::Foreground)
            && is_held_compaction_record(value, !self.held_compaction.is_empty())
        {
            self.held_compaction.push(value.clone());
            return;
        }
        let held_compaction = std::mem::take(&mut self.held_compaction);

        // A message folded into the running turn continues that turn and never
        // starts one. Matched against the ledger — a prompt codeg sent that
        // Claude Code folded into a turn it started on its own, or a steer — it
        // hands the rest of the turn to the wire, so an open episode closes as
        // for any codeg-sent prompt. Unmatched, it stays with whatever turn is
        // running, the overlay's or the wire's. The steer arm records its
        // fingerprint only once the adapter answers `injected`, so the CLI can
        // write the attachment before the ledger has it; taken for an
        // out-of-turn start, it would draw the rest of a wire-rendered turn in
        // the overlay as well.
        if let Some(text) = folded_prompt_text(value) {
            if ledger.consume_matching(&TurnInitiatorText::Verbatim(text)) {
                tracing::debug!(target: "codeg_lib::acp::background_watch", "[bg-watch] folded prompt matched ledger");
                self.collect_changed_turns(cwd, changed_turns);
                self.episode = None;
                self.mode = Mode::Foreground;
                self.foreground_awaiting_reply = true;
                self.foreground_submission_id = None;
                return;
            }
        }

        if let Some(initiator) = turn_initiator_text(value) {
            let initiator_text = initiator.as_str();
            if ledger.consume_matching(&initiator) {
                // A codeg-sent prompt: the wire renders this turn. Close any
                // open episode first (flush its final state) and go silent.
                tracing::debug!(target: "codeg_lib::acp::background_watch", "[bg-watch] foreground turn matched ledger");
                self.collect_changed_turns(cwd, changed_turns);
                self.episode = None;
                self.mode = Mode::Foreground;
                self.foreground_awaiting_reply = true;
                self.foreground_submission_id = record_submission_id(value);
                return;
            }
            // A `<task-notification>` is never part of a submission: it is
            // background work settling on its own schedule, and the episode it
            // opens is the only place its follow-up can render (the wire never
            // carries it). It must classify out-of-turn even inside the window
            // — the one initiator the window may not swallow.
            if self.foreground_awaiting_reply
                && self.foreground_submission_id.is_some()
                && record_submission_id(value) == self.foreground_submission_id
                && task_notification_origin_id(initiator_text).is_none()
            {
                // Still inside the matched prompt's own submission — command
                // output, the instruction `/goal` injects, image metadata. None
                // of it starts a turn; the wire is rendering the one it belongs
                // to. See `foreground_awaiting_reply`.
                tracing::debug!(target: "codeg_lib::acp::background_watch", 
                    "[bg-watch] submission record before the reply, staying foreground: {:?}",
                    initiator_text.chars().take(60).collect::<String>()
                );
                return;
            }
            tracing::debug!(target: "codeg_lib::acp::background_watch", 
                "[bg-watch] out-of-turn initiator: {:?}",
                initiator_text.chars().take(60).collect::<String>()
            );
            let rotate = self
                .episode
                .as_ref()
                .is_some_and(|e| e.acc.messages.len() >= MAX_EPISODE_MESSAGES);
            let from_foreground = matches!(self.mode, Mode::Foreground);
            if from_foreground || self.episode.is_none() || rotate {
                if rotate {
                    self.collect_changed_turns(cwd, changed_turns);
                }
                // Any stable, strictly-increasing base works — turn ids only
                // need to be unique and stable within the watch.
                let mut acc = ClaudeRecordAccumulator::new(
                    self.file.clone().unwrap_or_else(|| PathBuf::from("")),
                );
                // A `/compact` nobody sent through codeg was written after its
                // own boundary and summary: the episode reads them first, so
                // the divider (and the echo the parser places at it) is drawn
                // as the history parse draws it. Only the echo claims them —
                // another initiator after a held compaction (none is known to
                // occur) leaves them to the wire, as before. So does a prompt
                // codeg sent while the compaction ran: its turn takes the
                // compaction's remaining frames, and the composer draws the
                // card there.
                if from_foreground
                    && !self.currently_prompting
                    && matches!(&initiator, TurnInitiatorText::ReconstructedSlashCommand(display)
                        if is_compact_command(display))
                {
                    for record in held_compaction {
                        acc.feed_value(record);
                    }
                }
                self.episode = Some(Episode {
                    start_offset: self.next_episode_base(),
                    acc,
                    emitted_hashes: HashMap::new(),
                    origin_task_id: task_notification_origin_id(initiator_text),
                });
            }
            self.mode = Mode::Background;
        }

        if matches!(self.mode, Mode::Background) {
            // Mid-turn safety valve: one giant turn with no boundary would
            // otherwise grow the episode — and the per-tick regroup over it —
            // without bound. Flush and re-base; the seam is cosmetic and the
            // next detail refetch renders the turn whole.
            let force_rotate = self
                .episode
                .as_ref()
                .is_some_and(|e| e.acc.messages.len() >= FORCE_ROTATE_MESSAGES);
            if force_rotate {
                tracing::warn!(target: "codeg_lib::acp::background_watch", 
                    "[bg-watch] episode reached {FORCE_ROTATE_MESSAGES} messages without a turn \
                     boundary — force-rotating (the in-progress turn renders split until the \
                     next detail refetch)"
                );
                self.collect_changed_turns(cwd, changed_turns);
                // Cosmetic re-basing of the SAME continuous out-of-turn
                // stretch (not a new initiator record) — the origin carries
                // over unchanged.
                let inherited_origin =
                    self.episode.as_ref().and_then(|e| e.origin_task_id.clone());
                self.episode = Some(Episode {
                    start_offset: self.next_episode_base(),
                    acc: ClaudeRecordAccumulator::new(
                        self.file.clone().unwrap_or_else(|| PathBuf::from("")),
                    ),
                    emitted_hashes: HashMap::new(),
                    origin_task_id: inherited_origin,
                });
            }
            if let Some(episode) = self.episode.as_mut() {
                episode.acc.feed_value(value.clone());
            }
        }
    }

    /// Regroup the open episode with the detail parser's Stage B + post-
    /// processing and append turns whose content changed since last emission.
    fn collect_changed_turns(&mut self, cwd: &str, out: &mut Vec<MessageTurn>) {
        let Some(episode) = self.episode.as_mut() else {
            return;
        };
        if episode.acc.messages.is_empty() {
            return;
        }
        let origin_task_id = episode.origin_task_id.clone();
        let mut messages = episode.acc.messages.clone();
        // An autonomous turn can itself launch background work; fold any
        // ack+notification pairs seen within this episode, same as the
        // detail parse does.
        episode.acc.apply_background_lifecycle(&mut messages);
        let mut turns = group_into_turns(messages);
        crate::parsers::relocate_orphaned_tool_results(&mut turns);
        crate::parsers::structurize_read_tool_output(&mut turns);
        crate::parsers::resolve_patch_line_numbers(&mut turns, Some(cwd));
        // Same last step as the detail parse, so an overlay turn carries the
        // same elapsed time the reply will show once it settles. An episode
        // opened by a `<task-notification>` was fed that record first, so its
        // first turn is measured from the notification; one that opens
        // mid-reply simply has no boundary for its first turn.
        let turn_starts = episode.acc.chronological_turn_starts();
        crate::parsers::backfill_turn_durations(&mut turns, &turn_starts);
        for (idx, mut turn) in turns.into_iter().enumerate() {
            turn.id = format!("bg-{}-{}", episode.start_offset, idx);
            let hash = hash_turn(&turn);
            if episode.emitted_hashes.get(&turn.id) == Some(&hash) {
                continue;
            }
            episode.emitted_hashes.insert(turn.id.clone(), hash);
            // Recorded for `tick()`'s held-turn suppression filter, drained
            // there the same tick it's populated — never outlives one tick.
            self.turn_origin_task_ids
                .insert(turn.id.clone(), origin_task_id.clone());
            out.push(turn);
        }
    }

    #[cfg(test)]
    fn with_file_for_test(session_id: &str, file: PathBuf) -> Self {
        let mut ws = Self::new();
        ws.session_id = Some(session_id.to_string());
        ws.file = Some(file);
        ws
    }
}

/// Extract the text of a user record's content: bare string form, or the
/// concatenated text blocks of the array form. `None` for non-user records.
fn user_record_text(value: &serde_json::Value) -> Option<String> {
    if value.get("type").and_then(|t| t.as_str()) != Some("user") {
        return None;
    }
    content_text(value.get("message")?.get("content")?)
}

/// The text of a user `content` value — a record's `message.content`, or the
/// prompt of a message folded into a running turn: the bare string form, or
/// the concatenated text blocks of the array form.
fn content_text(content: &serde_json::Value) -> Option<String> {
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    let arr = content.as_array()?;
    let texts: Vec<&str> = arr
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .collect();
    if texts.is_empty() {
        return None;
    }
    Some(texts.join("\n"))
}

/// The text of a record that STARTS a new logical turn, or `None` for records
/// that continue the current one. Ground rules (from real transcripts):
///
/// * tool-result-only user records continue the in-progress turn;
/// * `isMeta` ARRAY records are slash-command expansions — part of the
///   foreground turn that issued the command (a cron prompt is `isMeta` too,
///   but always STRING content, so it still initiates);
/// * auto-compaction continuation summaries land MID-turn while the wire is
///   still rendering it — never a boundary;
/// * `turnCompanion` records are written on the running turn's behalf and
///   continue it, whatever their shape — including the `isMeta` STRING note
///   the Read tool leaves after an image larger than the display limit
///   (CLI 2.1.293), which otherwise reads exactly like a cron prompt;
/// * everything else user-typed/injected (real prompts, `<task-notification>`
///   records, cron prompts) initiates.
///
/// A message folded into the running turn is an attachment, not a `user`
/// record, and never initiates: see [`folded_prompt_text`].
fn turn_initiator_text(value: &serde_json::Value) -> Option<TurnInitiatorText> {
    if value.get("type").and_then(|t| t.as_str()) != Some("user") {
        return None;
    }
    if value.get("turnCompanion").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    let content = value.get("message")?.get("content")?;

    if let Some(s) = content.as_str() {
        if s.starts_with(CONTEXT_CONTINUATION_PREFIX) {
            return None;
        }
        // A slash command persists as command tags; codeg sent the display
        // form ("/name args"), so match the ledger against that.
        if let Some(display) = slash_command_display(s) {
            return Some(TurnInitiatorText::ReconstructedSlashCommand(display));
        }
        return Some(TurnInitiatorText::Verbatim(s.to_string()));
    }

    let arr = content.as_array()?;
    if !arr.is_empty()
        && arr
            .iter()
            .all(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
    {
        return None;
    }
    if is_meta_message(value) {
        return None;
    }
    let text = user_record_text(value)?;
    if text.starts_with(CONTEXT_CONTINUATION_PREFIX) {
        return None;
    }
    Some(TurnInitiatorText::Verbatim(text))
}

/// Whether `value` is one of the records a compaction writes ahead of its
/// `/compact` echo (see `WatchState::held_compaction`). A `compact_boundary`
/// record starts the run. While one is `holding`, the continuation summary,
/// the `<local-command-caveat>` the CLI writes before a local command's echo,
/// and every record that is neither `user` nor `assistant` (attachments, the
/// CLI's bookkeeping) join it. Anything else — an `assistant` record, the echo,
/// a prompt — ends it.
fn is_held_compaction_record(value: &serde_json::Value, holding: bool) -> bool {
    let record_type = value.get("type").and_then(|t| t.as_str());
    if record_type == Some("system")
        && value.get("subtype").and_then(|s| s.as_str()) == Some("compact_boundary")
    {
        return true;
    }
    if !holding {
        return false;
    }
    match record_type {
        Some("assistant") => false,
        Some("user") => {
            if value.get("isCompactSummary").and_then(|v| v.as_bool()) == Some(true) {
                return true;
            }
            let text = user_record_text(value).unwrap_or_default();
            let text = text.trim_start();
            text.starts_with(CONTEXT_CONTINUATION_PREFIX)
                || (is_meta_message(value) && text.starts_with("<local-command-caveat>"))
        }
        _ => true,
    }
}

/// The text of a message the user sent mid-turn, which Claude Code folded into
/// the running turn and recorded as an attachment ([`queued_human_prompt`]).
/// `None` for any other record, and for one with no text (an image on its
/// own): there is nothing to match, as an image-only prompt leaves no
/// fingerprint either.
fn folded_prompt_text(value: &serde_json::Value) -> Option<String> {
    content_text(queued_human_prompt(value)?).filter(|text| !text.trim().is_empty())
}

/// The submission a record belongs to. Claude Code stamps every user record it
/// writes while composing and running ONE prompt with that prompt's `promptId`
/// (verified across real transcripts: 13 prompts in a session carried 10
/// distinct ids, repeating only across a prompt's own interrupt/retry), so it is
/// the only reliable way to tell a submission's side records — command output,
/// the instruction `/goal` injects — from an unrelated initiator.
fn record_submission_id(value: &serde_json::Value) -> Option<String> {
    value
        .get("promptId")
        .and_then(|p| p.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// If `text` (an out-of-turn initiator from `turn_initiator_text`) is a
/// `<task-notification>` record, its `<task-id>` — mirroring `account()`'s
/// exact gate so the two never diverge on what counts as a task-notification.
/// `None` for any other out-of-turn initiator (a cron prompt, other injected
/// text), which has no originating task to attribute an episode to.
fn task_notification_origin_id(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    if !trimmed.starts_with("<task-notification>") {
        return None;
    }
    capture_tag(task_notification_task_id_regex(), trimmed)
}

/// The arm baseline separating pre-existing history from records written
/// during this watch's lifetime: the byte offset of the first COMPLETE
/// CONVERSATION line (a `user`/`assistant` record) whose timestamp is at or
/// after `epoch`, or — when no such record exists yet — the end of the last
/// COMPLETE line. The fallback deliberately excludes a trailing partial line:
/// a fragment present at arm time is a record being flushed RIGHT NOW
/// (post-epoch by definition), and baselining past it (EOF) would leave only
/// its unparseable suffix for the tail reader, silently dropping the very
/// record the epoch baseline exists to preserve.
///
/// Only `user`/`assistant` records delimit the boundary; every other record
/// type (and any line without a parseable timestamp) is skipped. This is
/// load-bearing for FORK: a fork copies the parent transcript into the new
/// session file preserving each record's ORIGINAL, pre-fork timestamp, then
/// writes fresh metadata records (`queue-operation`, `mode`, …) at the FILE
/// HEAD stamped at fork time. Those head records are AHEAD of the copied
/// history by byte offset but AFTER it by timestamp, so keying the boundary on
/// "first record at/after epoch" of ANY type would return the head metadata's
/// offset and drag the entire copied history (which renders via the detail
/// fetch) into the out-of-turn overlay — duplicating it. Restricting the
/// boundary to conversation records lands it on the first genuinely-new turn,
/// with the copied history (older timestamps) correctly on the history side.
/// The skipped metadata carries no turn or accounting the watcher consumes.
/// `None` only when the file can't be read. One-shot cost at arm time (runs
/// inside the tick's `spawn_blocking`).
fn baseline_offset_since(path: &PathBuf, epoch: std::time::SystemTime) -> Option<u64> {
    let bytes = std::fs::read(path).ok()?;
    let epoch: chrono::DateTime<chrono::Utc> = epoch.into();
    let mut offset = 0u64;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if line.last() != Some(&b'\n') {
            break;
        }
        let start = offset;
        offset += line.len() as u64;
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        // Only real conversation records anchor the boundary; fork-time head
        // metadata (see the doc comment) must never be the boundary.
        let record_type = value.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if record_type != "user" && record_type != "assistant" {
            continue;
        }
        let Some(ts) = value.get("timestamp").and_then(|t| t.as_str()) else {
            continue;
        };
        let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(ts) else {
            continue;
        };
        if parsed.with_timezone(&chrono::Utc) >= epoch {
            return Some(start);
        }
    }
    Some(offset)
}

/// Whether a `TaskOutput` `task.status` is terminal — the task has stopped and
/// must leave the outstanding count. `"running"` (a non-blocking poll of a
/// still-live task) is deliberately excluded so a status check doesn't clear a
/// task that is genuinely still working.
fn is_terminal_task_status(status: &str) -> bool {
    matches!(
        status,
        "completed"
            | "failed"
            | "canceled"
            | "cancelled"
            | "killed"
            | "stopped"
            | "timeout"
            | "timed_out"
            | "error"
    )
}

fn hash_turn(turn: &MessageTurn) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match serde_json::to_string(turn) {
        Ok(s) => s.hash(&mut hasher),
        Err(_) => turn.blocks.len().hash(&mut hasher),
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_session(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join("session-1.jsonl")
    }

    fn write_lines(path: &PathBuf, lines: &[&str]) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
    }

    /// Append raw bytes WITHOUT a newline — simulates a mid-flush fragment.
    fn append_raw(path: &PathBuf, chunk: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        write!(f, "{chunk}").unwrap();
    }

    /// Real-shape async sub-agent launch ack (structured `toolUseResult`
    /// sibling as captured from a live transcript on 2026-07-07).
    fn agent_ack(agent_id: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T03:46:14.514Z","uuid":"u-ack-{agent_id}","message":{{"role":"user","content":[{{"tool_use_id":"toolu_01","type":"tool_result","content":[{{"type":"text","text":"Async agent launched successfully. agentId: {agent_id}"}}]}}]}},"toolUseResult":{{"isAsync":true,"status":"async_launched","agentId":"{agent_id}","description":"Run pnpm build"}}}}"#
        )
    }

    /// Real-shape background shell ack (`toolUseResult.backgroundTaskId`).
    fn bash_ack(task_id: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T03:46:15.000Z","uuid":"u-bash-{task_id}","message":{{"role":"user","content":[{{"tool_use_id":"toolu_02","type":"tool_result","content":"Command running in background with ID: {task_id}."}}]}},"toolUseResult":{{"stdout":"","stderr":"","interrupted":false,"backgroundTaskId":"{task_id}"}}}}"#
        )
    }

    /// Real-shape `<task-notification>` completion record (string content).
    fn notification(task_id: &str, status: &str) -> String {
        let inner = format!(
            "<task-notification>\\n<task-id>{task_id}</task-id>\\n<tool-use-id>toolu_01</tool-use-id>\\n<status>{status}</status>\\n<summary>Agent \\\"Run pnpm build\\\" finished</summary>\\n<result>Build OK</result>\\n</task-notification>"
        );
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T03:47:00.000Z","uuid":"u-note-{task_id}","isSidechain":false,"message":{{"role":"user","content":"{inner}"}}}}"#
        )
    }

    fn assistant_text(uuid: &str, text: &str) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-07-07T03:47:08.000Z","uuid":"{uuid}","message":{{"role":"assistant","model":"claude-sonnet-5","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    /// Real-shape `TaskOutput` result: a tool-result user record whose
    /// structured `toolUseResult.task` carries `task_id` + `status` (shape
    /// captured from a live transcript on 2026-07-08).
    fn taskoutput_result(task_id: &str, status: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T03:47:30.000Z","uuid":"u-to-{task_id}-{status}","message":{{"role":"user","content":[{{"tool_use_id":"toolu_out_{task_id}","type":"tool_result","content":[{{"type":"text","text":"<task_id>{task_id}</task_id> <status>{status}</status>"}}]}}]}},"toolUseResult":{{"retrieval_status":"success","task":{{"task_id":"{task_id}","task_type":"local_bash","status":"{status}","exitCode":0}}}}}}"#
        )
    }

    /// Real-shape `TaskStop` call (assistant tool_use naming the task via
    /// `task_id`).
    fn taskstop(task_id: &str) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-07-07T03:47:31.000Z","uuid":"a-stop-{task_id}","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_stop_{task_id}","name":"TaskStop","input":{{"task_id":"{task_id}"}}}}]}}}}"#
        )
    }

    fn user_prompt_array(uuid: &str, text: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T03:48:00.000Z","uuid":"{uuid}","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    fn epoch_ms_in(offset_secs: i64) -> u64 {
        (chrono::Utc::now().timestamp_millis() + offset_secs * 1000) as u64
    }

    /// Real-shape `ScheduleWakeup` ack: the tool result plus a structured
    /// `toolUseResult` naming when the CLI will re-send the prompt.
    fn wakeup_ack(scheduled_for_ms: u64) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T03:46:20.000Z","uuid":"u-wake-{scheduled_for_ms}","message":{{"role":"user","content":[{{"tool_use_id":"toolu_wake","type":"tool_result","content":"Next wakeup scheduled for 19:11:00 (in 1214s)."}}]}},"toolUseResult":{{"scheduledFor":{scheduled_for_ms},"clampedDelaySeconds":1200,"wasClamped":false}}}}"#
        )
    }

    /// Real-shape fired wakeup: the prompt re-sent as a meta user record.
    fn wakeup_fired(text: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T04:06:00.000Z","uuid":"u-fired","isMeta":true,"promptSource":"system","turnOrigin":"scheduled","wakeupSource":"loop_wakeup","message":{{"role":"user","content":"{text}"}}}}"#
        )
    }

    fn wakeup_stop() -> String {
        r#"{"type":"assistant","timestamp":"2026-07-07T03:47:40.000Z","uuid":"a-wake-stop","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_wake_stop","name":"ScheduleWakeup","input":{"stop":true}}]}}"#.to_string()
    }

    /// Real-shape cron-fired prompt: `isMeta:true` with bare STRING content.
    fn cron_prompt(text: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T03:49:00.000Z","uuid":"u-cron","isMeta":true,"userType":"external","message":{{"role":"user","content":"{text}"}}}}"#
        )
    }

    /// Real-shape generated-title record. Claude Code writes it with NO
    /// timestamp and no message body (captured from a live transcript).
    fn ai_title(title: &str) -> String {
        format!(r#"{{"type":"ai-title","aiTitle":"{title}","sessionId":"s1"}}"#)
    }

    /// Real-shape user-set title record (`/rename`, `claude -n`, a fork).
    fn custom_title(title: &str) -> String {
        format!(r#"{{"type":"custom-title","customTitle":"{title}","sessionId":"s1"}}"#)
    }

    /// A projects dir that does not exist: a tick with no transcript adopted
    /// yet looks one up there, so these tests never read a real config dir.
    const NO_PROJECTS_DIR: &str = "/nonexistent/codeg-test/claude-projects";

    fn tick_now(ws: &mut WatchState, ledger: &PromptLedger) -> Option<AcpEvent> {
        ws.tick(
            ledger,
            Path::new(NO_PROJECTS_DIR),
            "/tmp",
            "conn-test",
            false,
            false,
        )
    }

    /// Like `tick_now`, but with the connection snapshotted as `Prompting` —
    /// for tests of the held-turn suppression filter (§3 of the 0.59 upgrade
    /// plan), which engages while the connection is prompting and, with no
    /// time limit, for as long afterward as no new turn has started.
    fn tick_prompting(ws: &mut WatchState, ledger: &PromptLedger) -> Option<AcpEvent> {
        ws.tick(
            ledger,
            Path::new(NO_PROJECTS_DIR),
            "/tmp",
            "conn-test",
            true,
            false,
        )
    }

    /// Like `tick_now`, but reporting the just-ended turn as having stopped
    /// abnormally (cancelled/refused/etc) — for tests of the early-release
    /// path that lets a held turn's launched ids stop being suppression-
    /// eligible immediately instead of waiting for the next turn.
    fn tick_abnormal_end(ws: &mut WatchState, ledger: &PromptLedger) -> Option<AcpEvent> {
        ws.tick(
            ledger,
            Path::new(NO_PROJECTS_DIR),
            "/tmp",
            "conn-test",
            false,
            true,
        )
    }

    fn unpack(
        event: AcpEvent,
    ) -> (Vec<MessageTurn>, u32, Vec<BackgroundSettledInfo>, u64) {
        match event {
            AcpEvent::BackgroundActivity {
                turns,
                outstanding,
                settled,
                watermark,
                ..
            } => (turns, outstanding, settled, watermark),
            other => panic!("expected BackgroundActivity, got {other:?}"),
        }
    }

    #[test]
    fn force_rotates_a_single_giant_turn_and_bounds_the_episode() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        // One out-of-turn initiator, then one giant turn: FORCE + 3 assistant
        // records with NO further boundary. Written and read in a single tick
        // batch to also exercise the same-batch episode-base tie-break.
        let mut lines: Vec<String> = vec![cron_prompt("iterate forever")];
        for i in 0..(FORCE_ROTATE_MESSAGES + 3) {
            lines.push(assistant_text(&format!("a-{i}"), "chunk"));
        }
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_lines(&path, &refs);

        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("turns event"));

        // The episode was re-based mid-turn: what remains buffered is only the
        // post-rotation fragment, never the whole giant turn.
        let buffered = ws.episode.as_ref().map(|e| e.acc.messages.len()).unwrap();
        assert!(
            buffered < FORCE_ROTATE_MESSAGES,
            "episode must be bounded after force-rotation, still holds {buffered}"
        );
        // Both namespaces surfaced this tick, under distinct (non-colliding)
        // bases even though both episodes were created within one batch.
        let bases: std::collections::HashSet<&str> = turns
            .iter()
            .map(|t| t.id.rsplit_once('-').expect("bg id shape").0)
            .collect();
        assert!(
            bases.len() >= 2,
            "expected pre- and post-rotation id namespaces, got {bases:?}"
        );
        assert_eq!(
            turns.len(),
            turns
                .iter()
                .map(|t| t.id.as_str())
                .collect::<std::collections::HashSet<_>>()
                .len(),
            "turn ids must be unique across the forced rotation"
        );
    }

    fn epoch(ts: &str) -> std::time::SystemTime {
        chrono::DateTime::parse_from_rfc3339(ts)
            .unwrap()
            .with_timezone(&chrono::Utc)
            .into()
    }

    #[test]
    fn baseline_offset_since_finds_first_record_at_or_after_epoch() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let first = agent_ack("agent1"); // timestamp 03:46:14.514Z
        write_lines(&path, &[&first, &notification("agent1", "completed")]); // 03:47:00Z

        // Epoch between the two records: boundary at the second line.
        assert_eq!(
            baseline_offset_since(&path, epoch("2026-07-07T03:46:30.000Z")),
            Some(first.len() as u64 + 1)
        );
        // Epoch before everything: whole file is ours.
        assert_eq!(
            baseline_offset_since(&path, epoch("2020-01-01T00:00:00Z")),
            Some(0)
        );
        // Epoch after everything: pure history — baseline after the last
        // COMPLETE line (== EOF here, the file ends with a newline).
        let full = std::fs::metadata(&path).unwrap().len();
        assert_eq!(
            baseline_offset_since(&path, epoch("2030-01-01T00:00:00Z")),
            Some(full)
        );
        // A trailing partial flush is a record being written NOW: the
        // fallback baseline must sit BEFORE it so it reconstructs.
        append_raw(&path, r#"{"type":"user","half"#);
        assert_eq!(
            baseline_offset_since(&path, epoch("2030-01-01T00:00:00Z")),
            Some(full)
        );
    }

    /// FORK layout regression. A fork copies the parent transcript (records keep
    /// their ORIGINAL, pre-fork timestamps) and writes fresh `queue-operation`
    /// metadata at the FILE HEAD stamped at fork time. That head record is
    /// post-epoch by timestamp but sits BEFORE the copied history by byte
    /// offset, so a boundary keyed on "first record at/after epoch" of ANY type
    /// would land at offset 0 and pull the entire copied history into the
    /// out-of-turn overlay — duplicating what the detail fetch already renders.
    /// The boundary must skip non-conversation records and land on the first
    /// genuinely-new turn.
    #[test]
    fn baseline_skips_fork_head_metadata_and_lands_on_the_first_new_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        // Fork-time metadata at the head (post-epoch stamp), then the copied
        // history (original pre-fork stamps), then the genuinely-new prompt.
        let queue_op = r#"{"type":"queue-operation","timestamp":"2026-07-07T03:50:00.100Z","uuid":"q-1"}"#;
        let copied_user = r#"{"type":"user","timestamp":"2026-07-07T03:46:00.000Z","uuid":"u-hi","message":{"role":"user","content":[{"type":"text","text":"hi"}]}}"#;
        let copied_asst = r#"{"type":"assistant","timestamp":"2026-07-07T03:46:05.000Z","uuid":"a-hi","message":{"role":"assistant","content":[{"type":"text","text":"Hi!"}]}}"#;
        let new_user = r#"{"type":"user","timestamp":"2026-07-07T03:50:10.000Z","uuid":"u-hello","message":{"role":"user","content":[{"type":"text","text":"hello"}]}}"#;
        write_lines(&path, &[queue_op, copied_user, copied_asst, new_user]);

        // Fork epoch sits after the copied history but before the new turn. The
        // boundary must be the new turn's byte offset (past the head metadata
        // AND the copied history), never offset 0.
        let new_turn_offset = (queue_op.len() + 1) as u64
            + (copied_user.len() + 1) as u64
            + (copied_asst.len() + 1) as u64;
        assert_eq!(
            baseline_offset_since(&path, epoch("2026-07-07T03:50:00.000Z")),
            Some(new_turn_offset),
            "fork-time head metadata must not drag the copied history past the baseline"
        );
    }

    /// A new session's file can be discovered mid-flush of its FIRST record:
    /// no complete post-epoch line exists yet, and an EOF fallback would
    /// baseline past the fragment — its completing suffix then reads as
    /// unparseable garbage and the record (a launch ack here) is lost.
    #[test]
    fn adopt_with_trailing_partial_line_keeps_it_ahead_of_the_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let ledger = PromptLedger::shared();
        // Complete pre-epoch history line, then half of an ack record.
        write_lines(&path, &[&notification("older", "completed")]);
        let ack = agent_ack("agentY");
        let (head, tail) = ack.split_at(ack.len() / 2);
        append_raw(&path, head);

        let mut ws = WatchState::new();
        ws.session_id = Some("s1".into());
        ws.epoch = Some(epoch("2030-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        // First tick buffers the fragment (no complete line — no event).
        assert!(tick_now(&mut ws, &ledger).is_none());

        // The flush completes: the reconstructed ack must account.
        append_raw(&path, tail);
        append_raw(&path, "\n");
        let (_, outstanding, ..) =
            unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        assert_eq!(outstanding, 1, "mid-flush ack must survive discovery");
    }

    /// Production fork timing: the frontend fires its follow-up prompt the
    /// moment the fork resolves, so post-fork records land in the forked
    /// transcript BEFORE the polling watcher's next tick notices the session
    /// change. The re-arm epoch is therefore the instant the session id
    /// CHANGED (stamped by SessionStarted in session state), not the tick
    /// time — records written in that gap must still process, while the
    /// fork-copied history (original, pre-fork timestamps) stays skipped.
    #[test]
    fn post_fork_records_written_before_the_watcher_notices_still_process() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agentX")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);
        write_lines(&path, &[&notification("agentX", "completed")]);
        let _ = tick_now(&mut ws, &ledger);

        // Fork at 03:50 (all copied history predates it), and the resume
        // record (timestamp 03:52) lands BEFORE the watcher re-arms.
        let forked = dir.path().join("session-2.jsonl");
        std::fs::copy(&path, &forked).unwrap();
        let send = r#"{"type":"assistant","timestamp":"2026-07-07T03:52:00.000Z","uuid":"a-send3","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_05","name":"SendMessage","input":{"to":"agentX","summary":"continue","message":"go on"}}]}}"#;
        write_lines(&forked, &[send]);

        // The watcher's delayed tick finally observes the fork: epoch is the
        // session-change instant, so the already-written resume record is
        // ahead of the baseline and re-arms the accounting.
        ws.rearm("s2".into(), epoch("2026-07-07T03:50:00.000Z"));
        ws.adopt_file(forked.clone());
        let (_, outstanding, ..) =
            unpack(tick_now(&mut ws, &ledger).expect("resume event"));
        assert_eq!(
            outstanding, 1,
            "a resume written before the watcher noticed the fork must re-arm"
        );
    }

    /// `settled_ids` must survive a fork//re-resume re-arm: a post-fork
    /// `SendMessage(to: <id>)` resumes a sub-agent that settled BEFORE the
    /// fork, and missing the re-arm leaves outstanding at 0 — closing the
    /// tab could then kill the resumed background work.
    #[test]
    fn settled_ids_survive_rearm_so_post_fork_resume_rearms() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agentX")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);
        write_lines(&path, &[&notification("agentX", "completed")]);
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).unwrap());
        assert_eq!(outstanding, 0);

        // Fork: new session id, new transcript file (history copied with
        // ORIGINAL timestamps — all before the re-arm epoch).
        let forked = dir.path().join("session-2.jsonl");
        std::fs::copy(&path, &forked).unwrap();
        ws.rearm("s2".into(), epoch("2030-01-01T00:00:00Z"));
        ws.adopt_file(forked.clone());
        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "copied history must not re-account"
        );

        let send = r#"{"type":"assistant","timestamp":"2026-07-07T03:52:00.000Z","uuid":"a-send2","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_04","name":"SendMessage","input":{"to":"agentX","summary":"continue","message":"go on"}}]}}"#;
        write_lines(&forked, &[send]);
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).unwrap());
        assert_eq!(outstanding, 1, "post-fork resume must re-arm");

        write_lines(&forked, &[&notification("agentX", "completed")]);
        let (_, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).unwrap());
        assert_eq!(outstanding, 0);
        assert_eq!(settled.len(), 1);
    }

    fn clear_command(session_id: &str, ts: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"{ts}","uuid":"u-clear","sessionId":"{session_id}","message":{{"role":"user","content":"<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>"}}}}"#
        )
    }

    fn dated_user(session_id: &str, uuid: &str, ts: &str, text: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"{ts}","uuid":"{uuid}","sessionId":"{session_id}","message":{{"role":"user","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    fn dated_assistant(session_id: &str, uuid: &str, ts: &str, text: &str) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","uuid":"{uuid}","sessionId":"{session_id}","message":{{"role":"assistant","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    }

    /// `/clear` keeps the ACP session id but writes a NEW sibling jsonl.
    /// The watcher must leave the frozen file and tail the successor so
    /// post-clear out-of-turn records (and the reopen reader, via the
    /// pending transcript id) are not stranded on a file nobody writes to.
    #[test]
    fn clear_rollover_adopts_the_new_transcript_while_acp_id_stays() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old-sess.jsonl");
        let new = dir.path().join("new-sess.jsonl");
        write_lines(
            &old,
            &[
                &dated_user("old-sess", "u1", "2026-09-01T10:00:00Z", "hello before"),
                &dated_assistant("old-sess", "a1", "2026-09-01T10:00:05Z", "hi before"),
            ],
        );
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("old-sess", old.clone());
        let _ = tick_now(&mut ws, &ledger);

        write_lines(
            &new,
            &[
                &clear_command("new-sess", "2026-09-01T10:00:06Z"),
                &dated_user("new-sess", "u2", "2026-09-01T10:01:00Z", "hello after"),
                &cron_prompt("autonomous after clear"),
                &dated_assistant("new-sess", "a2", "2026-09-01T10:02:00Z", "hi after"),
            ],
        );

        // The rollover is only ours to take because THIS connection sent the
        // `/clear` that caused it.
        ledger.record_prompt_blocks(&[crate::acp::types::PromptInputBlock::Text {
            text: "/clear".to_string(),
        }]);
        let event = tick_now(&mut ws, &ledger);
        assert_eq!(
            ws.file.as_ref(),
            Some(&new),
            "watcher must follow the /clear successor file"
        );
        assert_eq!(
            ws.session_id.as_deref(),
            Some("old-sess"),
            "ACP session id is unchanged; overlay mapping still uses it"
        );
        assert_eq!(
            ws.pending_transcript_id.as_deref(),
            Some("new-sess"),
            "the new transcript uuid is what conversation.external_id must bind"
        );

        let (turns, ..) = unpack(event.expect("post-clear tail must produce activity"));
        let blob = serde_json::to_string(&turns).unwrap();
        // Both halves of the post-clear exchange, not `a || b`: either one
        // alone would also be satisfied by a watcher that adopted the file
        // and then read only part of it.
        assert!(
            blob.contains("hello after") && blob.contains("hi after"),
            "the whole post-clear tail must surface, not just one record: {blob}"
        );
        assert!(
            !blob.contains("hello before"),
            "pre-clear content stays on the abandoned file"
        );
    }

    /// Every conversation opened on one folder shares a project directory, so
    /// a `/clear` successor written by a DIFFERENT session sits right next to
    /// ours and looks identical on disk: fresh uuid, `/clear` head, starting
    /// when our own file happens to have gone quiet. Adopting it would tail a
    /// stranger's transcript and re-point this row's `external_id` at a
    /// session another row owns. The only thing that separates the two cases
    /// is whether WE asked for the clear.
    #[test]
    fn clear_rollover_ignores_a_sibling_session_we_did_not_clear() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old-sess.jsonl");
        write_lines(
            &old,
            &[
                &dated_user("old-sess", "u1", "2026-09-01T10:00:00Z", "hello before"),
                &dated_assistant("old-sess", "a1", "2026-09-01T10:00:05Z", "hi before"),
            ],
        );
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("old-sess", old.clone());
        let _ = tick_now(&mut ws, &ledger);

        // A neighbouring conversation clears six seconds later — well inside
        // every timing tolerance the detector has.
        write_lines(
            &dir.path().join("other-sess.jsonl"),
            &[
                &clear_command("other-sess", "2026-09-01T10:00:06Z"),
                &dated_user("other-sess", "u2", "2026-09-01T10:01:00Z", "not ours"),
            ],
        );

        let event = tick_now(&mut ws, &ledger);
        assert_eq!(
            ws.file.as_ref(),
            Some(&old),
            "a rollover this connection never asked for is not ours to adopt"
        );
        assert!(ws.pending_transcript_id.is_none(), "no re-point may be emitted");
        assert!(
            event.is_none(),
            "and none of the stranger's records may surface as our activity"
        );
    }

    /// claude-agent-acp 0.117.1 (#1824) refuses a typed `/clear` with
    /// `-32600` (measured: no transcript is started). The hunt is armed only
    /// once the agent has taken the prompt, so a watcher tick while a `/clear`
    /// is on its way — with another conversation's successor already on disk
    /// in the same folder — adopts nothing, and neither does one after the
    /// refusal.
    #[test]
    fn a_clear_arms_its_rollover_hunt_only_once_taken() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old-sess.jsonl");
        write_lines(
            &old,
            &[
                &dated_user("old-sess", "u1", "2026-09-01T10:00:00Z", "hello before"),
                &dated_assistant("old-sess", "a1", "2026-09-01T10:00:05Z", "hi before"),
            ],
        );
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("old-sess", old.clone());
        let _ = tick_now(&mut ws, &ledger);
        write_lines(
            &dir.path().join("other-sess.jsonl"),
            &[
                &clear_command("other-sess", "2026-09-01T10:00:06Z"),
                &dated_user("other-sess", "u2", "2026-09-01T10:01:00Z", "not ours"),
            ],
        );

        let request = ledger.record_prompt(&[crate::acp::types::PromptInputBlock::Text {
            text: "/clear".to_string(),
        }]);
        assert!(request.is_some(), "the prompt is a /clear");
        assert!(
            !ledger.clear_rollover_expected(),
            "not armed while the agent has not taken it"
        );
        // Ticks before the answer and after a refusal (nothing armed).
        for _ in 0..2 {
            let event = tick_now(&mut ws, &ledger);
            assert_eq!(
                ws.file.as_ref(),
                Some(&old),
                "the stranger's rollover is not adopted"
            );
            assert!(ws.pending_transcript_id.is_none());
            assert!(event.is_none());
        }

        // An older adapter takes it: from then on the successor is hunted.
        ledger.arm_clear_request(request);
        assert!(ledger.clear_rollover_expected());

        // A prompt that is no /clear has nothing to arm.
        let ledger = PromptLedger::shared();
        let plain = ledger.record_prompt(&[crate::acp::types::PromptInputBlock::Text {
            text: "hello".to_string(),
        }]);
        assert!(plain.is_none());
        ledger.arm_clear_request(plain);
        assert!(!ledger.clear_rollover_expected());
        // An injected steer was taken already, and arms at once.
        ledger.record_text("/clear");
        assert!(ledger.clear_rollover_expected());
    }

    /// One connection outlives a fork, and the watcher learns of the session
    /// switch up to a poll late — so at re-arm time an unconsumed `/clear`
    /// may belong to either side of it. The session's own change instant is
    /// what separates them: a `/clear` typed into the new session before the
    /// watcher noticed the switch still has a successor to adopt.
    #[test]
    fn clear_rollover_expectation_survives_a_rearm_it_postdates() {
        let ledger = PromptLedger::shared();

        let changed_a_second_ago = std::time::SystemTime::now() - Duration::from_secs(1);
        ledger.note_clear_for_test();
        ledger.expire_clear_request_before(Some(changed_a_second_ago));
        assert!(
            ledger.clear_rollover_expected(),
            "a /clear typed after the session changed belongs to the new session"
        );

        let changes_in_a_second = std::time::SystemTime::now() + Duration::from_secs(1);
        ledger.expire_clear_request_before(Some(changes_in_a_second));
        assert!(
            !ledger.clear_rollover_expected(),
            "one that predates the switch belonged to the session being left"
        );

        ledger.note_clear_for_test();
        ledger.expire_clear_request_before(None);
        assert!(
            !ledger.clear_rollover_expected(),
            "with nothing to compare against, a missed adoption beats a wrong one"
        );

        // The comparison crosses the wall clock, and a backward step under it
        // would otherwise make the OLD session's expectation look newer than
        // the switch. A gap no poll lag can explain resolves the safe way.
        ledger.note_clear_for_test();
        let changed_long_before = std::time::SystemTime::now() - REARM_CLEAR_GRACE * 2;
        ledger.expire_clear_request_before(Some(changed_long_before));
        assert!(
            !ledger.clear_rollover_expected(),
            "a gap wider than the watcher's poll lag is a moved clock, not a late /clear"
        );
    }

    /// The successor's `/clear` record and the predecessor's last record are
    /// written by one process milliseconds apart, and the CLI's timestamps are
    /// not ordered across the two files (measured on 2.1.270: the successor's
    /// caveat record is stamped 6ms BEFORE the command record that follows
    /// it). A detector that demands `successor >= predecessor` to the
    /// millisecond therefore drops real rollovers — and drops them for good,
    /// since every later tick re-compares the same two files.
    #[test]
    fn clear_rollover_tolerates_a_successor_stamped_just_before_us() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old-sess.jsonl");
        let new = dir.path().join("new-sess.jsonl");
        write_lines(
            &old,
            &[
                &dated_user("old-sess", "u1", "2026-09-01T10:00:00Z", "hello before"),
                &dated_assistant("old-sess", "a1", "2026-09-01T10:00:05.900Z", "hi before"),
            ],
        );
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("old-sess", old.clone());
        let _ = tick_now(&mut ws, &ledger);

        write_lines(
            &new,
            &[
                // 400ms BEFORE the last record of the file it replaces.
                &clear_command("new-sess", "2026-09-01T10:00:05.500Z"),
                &dated_user("new-sess", "u2", "2026-09-01T10:01:00Z", "hello after"),
            ],
        );
        ledger.note_clear_for_test();

        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(
            ws.file.as_ref(),
            Some(&new),
            "a few hundred ms of clock skew between the two files is normal"
        );
    }

    /// A `_session/steering` injection reaches the agent outside
    /// `session/prompt`, but the CLI still writes it to the transcript — as a
    /// user record when it runs as a turn of its own, the shape here, and as an
    /// attachment when it is folded into the running turn (see
    /// `a_steer_folded_into_the_running_turn_classifies_foreground`) — which
    /// starts a new turn as far as `group_into_turns` is concerned. Since
    /// claude-agent-acp #958 the owning prompt stays in
    /// flight across the steered work, so every update of that turn is
    /// already streaming over the wire; surfacing it as overlay activity too
    /// double-renders it and shuffles the transcript as the upserts land
    /// (observed live before the `Steer` arm fingerprinted its text).
    #[test]
    fn steered_message_classifies_foreground_like_a_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let ledger = PromptLedger::shared();
        ledger.record_text("build a test page");

        let mut ws = WatchState::new();
        ws.session_id = Some("s1".into());
        ws.epoch = Some(epoch("2020-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        // The foreground prompt and its first reply.
        write_lines(
            &path,
            &[
                &user_prompt_array("u1", "build a test page"),
                &assistant_text("a1", "working"),
            ],
        );
        let event = tick_prompting(&mut ws, &ledger);
        assert!(
            event.is_none() || unpack(event.unwrap()).0.is_empty(),
            "the codeg-sent prompt classifies foreground"
        );

        // Mid-turn steer: the connection is STILL prompting, and the arm
        // fingerprinted the injected text when the adapter answered
        // `injected`.
        ledger.record_text("make it cyberpunk");
        write_lines(
            &path,
            &[
                &user_prompt_array("u2", "make it cyberpunk"),
                &assistant_text("a2", "restyling"),
            ],
        );
        let event = tick_prompting(&mut ws, &ledger);
        assert!(
            event.is_none() || unpack(event.unwrap()).0.is_empty(),
            "a steered turn is wire-rendered — it must not surface as overlay activity"
        );

        // The fingerprint was consumed exactly once: an autonomous re-fire of
        // the same text later is still background and must surface.
        write_lines(
            &path,
            &[
                &cron_prompt("make it cyberpunk"),
                &assistant_text("a3", "again"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("turns event"));
        assert!(
            !turns.is_empty(),
            "same-text refire must surface — the steer's entry was consumed, not left standing"
        );
    }

    /// Real-shape message folded into the running turn (CLI 2.1.293): a
    /// `queued_command` attachment rather than a user record, with no
    /// `promptId`.
    fn folded_prompt(uuid: &str, text: &str) -> String {
        format!(
            r#"{{"type":"attachment","timestamp":"2026-07-07T03:48:30.000Z","uuid":"{uuid}","renderedRole":"system","attachment":{{"type":"queued_command","prompt":[{{"type":"text","text":"{text}"}}],"source_uuid":"s-{uuid}","delivery_id":"d-{uuid}","commandMode":"prompt","origin":{{"kind":"human"}},"timestamp":"2026-07-07T03:48:30.000Z","humanTurn":true}}}}"#
        )
    }

    /// A steer that lands while a tool runs is folded into the running turn and
    /// recorded as an attachment. It matches the ledger like the user-record
    /// shape and consumes its fingerprint. Left standing, the entry took an
    /// autonomous re-fire of the same words within the ledger's lifetime for
    /// codeg's own, and that turn never surfaced.
    #[test]
    fn a_steer_folded_into_the_running_turn_classifies_foreground() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("build a test page");
        write_lines(
            &path,
            &[
                &user_prompt_array("u1", "build a test page"),
                &assistant_text("a1", "working"),
            ],
        );
        let event = tick_prompting(&mut ws, &ledger);
        assert!(event.is_none() || unpack(event.unwrap()).0.is_empty());

        ledger.record_text("make it cyberpunk");
        write_lines(
            &path,
            &[
                &folded_prompt("q1", "make it cyberpunk"),
                &assistant_text("a2", "restyling"),
            ],
        );
        let event = tick_prompting(&mut ws, &ledger);
        assert!(
            event.is_none() || unpack(event.unwrap()).0.is_empty(),
            "the steered work is wire-rendered — it must not surface as overlay activity"
        );

        write_lines(
            &path,
            &[
                &cron_prompt("make it cyberpunk"),
                &assistant_text("a3", "again"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("turns event"));
        assert!(
            !turns.is_empty(),
            "same-text refire must surface — the folded steer consumed its entry"
        );
    }

    /// #893 once claude-agent-acp answers a folded prompt (0.87.0+): a
    /// background task's notification starts a turn Claude Code runs on its
    /// own, which surfaces as overlay activity, and the user's prompt is folded
    /// into that turn. From there the wire renders the turn as the reply to the
    /// prompt, so the episode closes at the attachment and the reply stays off
    /// the overlay rather than rendering twice.
    #[test]
    fn a_prompt_folded_into_an_autonomous_turn_takes_the_rest_off_the_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(
            &path,
            &[
                &notification("bm1", "completed"),
                &assistant_text("a1", "checking the result"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("the autonomous turn surfaces"));
        assert!(serde_json::to_string(&turns)
            .unwrap()
            .contains("checking the result"));

        ledger.record_text("question B");
        write_lines(
            &path,
            &[
                &folded_prompt("q1", "question B"),
                &assistant_text("a2", "answer to B"),
            ],
        );
        let blob = tick_prompting(&mut ws, &ledger)
            .map(|event| serde_json::to_string(&unpack(event).0).unwrap())
            .unwrap_or_default();
        assert!(
            !blob.contains("question B") && !blob.contains("answer to B"),
            "the folded prompt and its reply are the wire's: {blob}"
        );
        assert!(matches!(ws.mode, Mode::Foreground));
    }

    /// An `advisor` server-tool call and its `advisor_tool_result` are separate
    /// assistant records (Claude Code 2.1.310), so a tick can read the call
    /// before the result is flushed. The next tick re-emits the call's turn
    /// with the result beside it, and leaves no turn holding only the result.
    #[test]
    fn an_advisor_result_read_a_tick_after_its_call_joins_the_call() {
        use crate::models::message::ContentBlock;
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let assistant_block = |uuid: &str, block: &str| {
            format!(
                r#"{{"type":"assistant","timestamp":"2026-07-07T03:49:05.000Z","uuid":"{uuid}","message":{{"id":"msg_adv","role":"assistant","model":"claude-sonnet-5","content":[{block}]}}}}"#
            )
        };
        let advice = "ADVICE: check the edge cases first.";

        write_lines(
            &path,
            &[
                &cron_prompt("review the plan"),
                &assistant_block(
                    "a-call",
                    r#"{"type":"server_tool_use","id":"srvtoolu_adv","name":"advisor","input":{}}"#,
                ),
            ],
        );
        let (turns, ..) =
            unpack(tick_now(&mut ws, &ledger).expect("the out-of-turn turn surfaces"));
        let blob = serde_json::to_string(&turns).unwrap();
        assert!(
            blob.contains("srvtoolu_adv") && !blob.contains(advice),
            "{blob}"
        );

        write_lines(
            &path,
            &[
                &assistant_block(
                    "a-result",
                    &format!(
                        r#"{{"type":"advisor_tool_result","tool_use_id":"srvtoolu_adv","content":{{"type":"advisor_result","text":"{advice}","stop_reason":"end_turn"}}}}"#
                    ),
                ),
                &assistant_text("a-after", "advisor consulted"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("the result tick re-emits"));
        let call_turn = turns
            .iter()
            .find(|turn| {
                turn.blocks.iter().any(|b| {
                    matches!(b, ContentBlock::ToolUse { tool_use_id: Some(id), .. } if id == "srvtoolu_adv")
                })
            })
            .expect("the call's turn is re-emitted");
        assert!(
            call_turn.blocks.iter().any(|b| matches!(
                b,
                ContentBlock::ToolResult {
                    tool_use_id: Some(id),
                    output_preview: Some(text),
                    is_error: false,
                    ..
                } if id == "srvtoolu_adv" && text == advice
            )),
            "{:?}",
            call_turn.blocks
        );
        assert!(
            turns.iter().all(|turn| !turn
                .blocks
                .iter()
                .all(|b| matches!(b, ContentBlock::ToolResult { .. }))),
            "{turns:?}"
        );
    }

    /// A folded message carries no `promptId`, so matching one leaves no
    /// submission to group by. An initiator that lands before the reply — a
    /// cron prompt here, which carries no id either — is out-of-turn as usual,
    /// not swallowed as part of the folded message's submission.
    #[test]
    fn an_initiator_after_a_folded_prompt_is_not_taken_for_its_submission() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("question B");
        write_lines(
            &path,
            &[
                &folded_prompt("q1", "question B"),
                &cron_prompt("scheduled check"),
                &assistant_text("a1", "cron reply"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("the cron turn surfaces"));
        let blob = serde_json::to_string(&turns).unwrap();
        assert!(blob.contains("cron reply"), "{blob}");
        assert!(!blob.contains("question B"), "{blob}");
    }

    /// A folded message the ledger does not hold continues whatever turn is
    /// running. The steer arm records a steer only once the adapter answers
    /// `injected`, so the CLI can write the attachment first: inside a
    /// codeg-sent turn the rest of that turn stays the wire's instead of being
    /// drawn in the overlay too. Inside an overlay episode it is part of the
    /// episode, drawn as the user turn it is.
    #[test]
    fn a_folded_message_the_ledger_does_not_hold_continues_the_running_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("build a test page");
        write_lines(
            &path,
            &[
                &user_prompt_array("u1", "build a test page"),
                &assistant_text("a1", "working"),
                &folded_prompt("q1", "make it cyberpunk"),
                &assistant_text("a2", "restyling"),
            ],
        );
        let event = tick_prompting(&mut ws, &ledger);
        assert!(
            event.is_none() || unpack(event.unwrap()).0.is_empty(),
            "a steer the ledger got late must not pull the turn into the overlay"
        );
        assert!(matches!(ws.mode, Mode::Foreground));

        write_lines(
            &path,
            &[
                &notification("bm1", "completed"),
                &assistant_text("a3", "checking"),
                &folded_prompt("q2", "typed elsewhere"),
                &assistant_text("a4", "reply elsewhere"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("overlay activity"));
        let blob = serde_json::to_string(&turns).unwrap();
        assert!(
            blob.contains("checking")
                && blob.contains("typed elsewhere")
                && blob.contains("reply elsewhere"),
            "{blob}"
        );
    }

    /// Only a message the user typed has text to match: an image sent on its
    /// own has none (an image-only prompt records no fingerprint either), and
    /// the other `queued_command` attachments are not the user's. None of them
    /// initiates a turn.
    #[test]
    fn only_a_folded_message_the_user_typed_has_text_to_match() {
        let image_only: serde_json::Value = serde_json::from_str(
            r#"{"type":"attachment","uuid":"q1","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"humanTurn":true,"prompt":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"QUJD"}}]}}"#,
        )
        .unwrap();
        let blank: serde_json::Value = serde_json::from_str(
            r#"{"type":"attachment","uuid":"q2","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"prompt":"  "}}"#,
        )
        .unwrap();
        let notification: serde_json::Value = serde_json::from_str(
            r#"{"type":"attachment","uuid":"q3","attachment":{"type":"queued_command","commandMode":"task-notification","prompt":"<task-notification>\n<task-id>b1</task-id>\n</task-notification>"}}"#,
        )
        .unwrap();
        let typed: serde_json::Value =
            serde_json::from_str(&folded_prompt("q4", "make it cyberpunk")).unwrap();
        for record in [&image_only, &blank, &notification] {
            assert_eq!(folded_prompt_text(record), None, "{record}");
        }
        assert_eq!(
            folded_prompt_text(&typed).as_deref(),
            Some("make it cyberpunk")
        );
        for record in [&image_only, &blank, &notification, &typed] {
            assert_eq!(turn_initiator_text(record), None, "{record}");
        }
    }

    /// A slash command sent from codeg writes MORE than its own record: the
    /// command, then `<local-command-stdout>`, then (for `/goal`) the `isMeta`
    /// STRING instruction Claude Code injects for the model — and only then the
    /// reply. Those side records are user records carrying text, so
    /// `turn_initiator_text` reads them as initiators and the ledger, already
    /// emptied by the command itself, has nothing to match them against. That
    /// flipped the watcher to Background mid-turn and the wire-rendered reply
    /// came back as an overlay copy — the reported `/goal` bug, where the whole
    /// answer rendered twice while streaming.
    #[test]
    fn a_commands_own_side_records_do_not_reopen_the_turn_as_background() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let ledger = PromptLedger::shared();
        ledger.record_text("/goal build a test page");

        let mut ws = WatchState::new();
        ws.session_id = Some("s1".into());
        ws.epoch = Some(epoch("2020-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        let command = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.000Z","uuid":"u-cmd","promptId":"p1","message":{"role":"user","content":"<command-name>/goal</command-name>\n<command-message>goal</command-message>\n<command-args>build a test page</command-args>"}}"#;
        let stdout = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.100Z","uuid":"u-out","promptId":"p1","message":{"role":"user","content":"<local-command-stdout>Goal set: build a test page</local-command-stdout>"}}"#;
        let hook = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.200Z","uuid":"u-hook","promptId":"p1","isMeta":true,"userType":"external","message":{"role":"user","content":"A session-scoped Stop hook is now active with condition: build a test page."}}"#;
        write_lines(
            &path,
            &[command, stdout, hook, &assistant_text("a1", "On it.")],
        );
        let event = tick_prompting(&mut ws, &ledger);
        assert!(
            event.is_none() || unpack(event.unwrap()).0.is_empty(),
            "the wire renders this turn — its own submission records must not \
             surface an overlay copy of the reply"
        );

        // The window closes at the model's first record, not at the turn's end:
        // a genuinely autonomous initiator arriving after it still surfaces,
        // even though the connection is STILL prompting.
        write_lines(
            &path,
            &[
                &cron_prompt("keep going"),
                &assistant_text("a2", "resuming"),
            ],
        );
        let (turns, ..) =
            unpack(tick_prompting(&mut ws, &ledger).expect("turns event"));
        assert!(
            !turns.is_empty(),
            "an autonomous initiator after the reply is out-of-turn as before"
        );
    }

    /// The command record is the only one the ledger can match, and its
    /// initiator text is REBUILT from command tags — `slash_command_display`
    /// joins the name and the trimmed args with a single space, whatever the
    /// sender typed. The composer inserts a space after a command badge, so a
    /// sender who types their own lands two, and the rebuilt text no longer
    /// starts with the fingerprint. That miss leaves the submission window
    /// unarmed and every following side record classifies out-of-turn, which
    /// is the same duplicated `/goal` turn as above by a different route.
    #[test]
    fn a_command_matches_the_ledger_despite_a_rebuilt_separator() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let ledger = PromptLedger::shared();
        // As SENT: two spaces after the command badge.
        ledger.record_text("/goal  build a test page");

        let mut ws = WatchState::new();
        ws.session_id = Some("s1".into());
        ws.epoch = Some(epoch("2020-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        // As PERSISTED: the CLI trims the args, so the display form rebuilds
        // with one space.
        let command = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.000Z","uuid":"u-cmd","promptId":"p1","message":{"role":"user","content":"<command-name>/goal</command-name>\n<command-args>build a test page</command-args>"}}"#;
        let hook = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.200Z","uuid":"u-hook","promptId":"p1","isMeta":true,"userType":"external","message":{"role":"user","content":"A session-scoped Stop hook is now active with condition: build a test page."}}"#;
        write_lines(&path, &[command, hook, &assistant_text("a1", "On it.")]);
        let event = tick_prompting(&mut ws, &ledger);
        assert!(
            event.is_none() || unpack(event.unwrap()).0.is_empty(),
            "the wire renders this turn — a rebuilt separator must not turn it \
             into an overlay copy"
        );
    }

    /// The records Claude Code 2.1.318 writes for one `/compact`, in file
    /// order, as a live transcript has them (claude-agent-acp 0.101.0): the
    /// boundary, the continuation summary, the caveat, the command's echo and
    /// its output. The echo's timestamp precedes the boundary's, but it is
    /// written after it.
    fn compact_records(tag: &str, prompt_id: &str) -> Vec<String> {
        vec![
            format!(
                r#"{{"type":"system","subtype":"compact_boundary","content":"Conversation compacted","isMeta":false,"timestamp":"2026-11-05T23:39:59.760Z","uuid":"b-{tag}","level":"info","compactMetadata":{{"trigger":"manual","preTokens":251005,"durationMs":18,"postTokens":2644,"cumulativeDroppedTokens":248361}}}}"#
            ),
            format!(
                r#"{{"type":"user","promptId":"{prompt_id}","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"timestamp":"2026-11-05T23:39:59.761Z","uuid":"s-{tag}","message":{{"role":"user","content":"This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.\n\nSummary:\nPROBE SUMMARY: the user said hello.\n\nContinue the conversation from where it left off without asking the user any further questions."}}}}"#
            ),
            format!(
                r#"{{"type":"user","promptId":"{prompt_id}","isMeta":true,"timestamp":"2026-11-05T23:39:59.740Z","uuid":"c-{tag}","message":{{"role":"user","content":"<local-command-caveat>The command below was run directly in Claude Code, not sent to you as a request, and its output goes straight to the user. It's recorded here as context for later messages.</local-command-caveat>"}}}}"#
            ),
            format!(
                r#"{{"type":"user","promptId":"{prompt_id}","timestamp":"2026-11-05T23:39:59.740Z","uuid":"e-{tag}","message":{{"role":"user","content":"<command-name>/compact</command-name>\n            <command-message>compact</command-message>\n            <command-args></command-args>"}}}}"#
            ),
            format!(
                r#"{{"type":"user","promptId":"{prompt_id}","repeatsCompactSummary":true,"timestamp":"2026-11-05T23:39:59.872Z","uuid":"o-{tag}","message":{{"role":"user","content":"<local-command-stdout>Compacted PostCompact [callback] completed successfully</local-command-stdout>"}}}}"#
            ),
        ]
    }

    /// What a turn shows, without the ids and times that name its position.
    fn shown(turns: &[MessageTurn]) -> Vec<serde_json::Value> {
        turns
            .iter()
            .map(|t| serde_json::json!({ "role": t.role, "blocks": t.blocks }))
            .collect()
    }

    /// claude-agent-acp 0.101.0 (#1522) sends `/compact` itself when a large
    /// session has sat idle for 54 minutes: no prompt is open and codeg's
    /// ledger holds nothing. The wire carries the compaction's frames outside
    /// any turn, which the composer does not draw, so the overlay is the only
    /// live view of it, and it must draw what reopening the conversation will:
    /// the divider with its summary and the echo the parser places above it —
    /// not the echo alone, which is all an episode opened at the echo saw.
    #[test]
    fn a_compact_nobody_sent_through_codeg_surfaces_with_its_divider() {
        use crate::models::message::{ContentBlock, TurnRole};
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("hello idle");
        write_lines(
            &path,
            &[
                &user_prompt_array("u1", "hello idle"),
                &assistant_text("a1", "ok"),
            ],
        );
        assert!(tick_now(&mut ws, &ledger).is_none());

        let records = compact_records("idle", "p-idle");
        let lines: Vec<&str> = records.iter().map(String::as_str).collect();
        write_lines(&path, &lines);
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("the idle compaction surfaces"));

        let mut history = ClaudeRecordAccumulator::new(path.clone());
        for line in &lines {
            history.feed_line(line);
        }
        let history = group_into_turns(history.messages);
        assert_eq!(
            shown(&turns),
            shown(&history),
            "the overlay draws what history does"
        );
        assert_eq!(turns.len(), 2, "{turns:#?}");
        assert!(matches!(turns[0].role, TurnRole::User));
        assert!(matches!(
            turns[0].blocks.as_slice(),
            [ContentBlock::Text { text }] if text == "/compact"
        ));
        let divider = serde_json::to_string(&turns[1].blocks).unwrap();
        assert!(divider.contains("\"preTokens\":251005"), "{divider}");
        assert!(
            divider.contains("PROBE SUMMARY: the user said hello."),
            "{divider}"
        );
    }

    /// The same records split across two reads: the hold outlives the tick.
    #[test]
    fn a_held_compaction_waits_across_ticks_for_its_echo() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        let records = compact_records("split", "p-split");
        let lines: Vec<&str> = records.iter().map(String::as_str).collect();
        write_lines(&path, &lines[..3]);
        assert!(tick_now(&mut ws, &ledger).is_none(), "nothing is known yet");
        write_lines(&path, &lines[3..]);
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("surfaces at the echo"));
        assert_eq!(turns.len(), 2, "{turns:#?}");
        assert!(serde_json::to_string(&turns[1].blocks)
            .unwrap()
            .contains("\"preTokens\":251005"));
    }

    /// A `/compact` codeg sent stays on the wire, whichever tick reads its
    /// records — the ledger claims the echo, and the held records go with it.
    #[test]
    fn a_compact_codeg_sent_never_reaches_the_overlay() {
        for split in [5, 3] {
            let dir = tempfile::tempdir().unwrap();
            let path = temp_session(&dir);
            write_lines(&path, &[]);
            let ledger = PromptLedger::shared();
            let mut ws = WatchState::with_file_for_test("s1", path.clone());

            ledger.record_text("/compact");
            let records = compact_records("sent", "p-sent");
            let lines: Vec<&str> = records.iter().map(String::as_str).collect();
            write_lines(&path, &lines[..split]);
            let first = tick_prompting(&mut ws, &ledger);
            write_lines(&path, &lines[split..]);
            let second = tick_now(&mut ws, &ledger);
            for event in [first, second].into_iter().flatten() {
                assert!(
                    unpack(event).0.is_empty(),
                    "split at {split}: the wire renders a /compact codeg sent"
                );
            }
        }
    }

    /// The CLI compacts a long turn by itself: the boundary and the summary land
    /// mid-turn and the reply goes on. That compaction is the wire's.
    #[test]
    fn an_automatic_compaction_inside_a_codeg_turn_stays_on_the_wire() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("refactor the parser");
        let records = compact_records("auto", "p-auto");
        write_lines(
            &path,
            &[
                &user_prompt_array("u1", "refactor the parser"),
                &assistant_text("a1", "Reading the files."),
                &records[0].replace("\"manual\"", "\"auto\""),
                &records[1],
                &assistant_text("a2", "Continuing after the compaction."),
            ],
        );
        let event = tick_prompting(&mut ws, &ledger);
        assert!(event.is_none() || unpack(event.unwrap()).0.is_empty());
        assert!(ws.held_compaction.is_empty(), "the reply ended the hold");
    }

    /// A prompt sent while the adapter's own compaction runs takes the
    /// compaction's remaining frames into its turn, which the composer draws:
    /// the overlay stays out of it rather than drawing the divider again.
    #[test]
    fn a_compact_read_while_codeg_prompts_is_left_to_the_wire() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("back again");
        let records = compact_records("race", "p-race");
        let mut lines: Vec<&str> = records.iter().map(String::as_str).collect();
        let prompt = user_prompt_array("u2", "back again");
        let reply = assistant_text("a2", "Picking up from the summary.");
        lines.extend([prompt.as_str(), reply.as_str()]);
        write_lines(&path, &lines);
        let event = tick_prompting(&mut ws, &ledger);
        assert!(
            event.is_none() || unpack(event.unwrap()).0.is_empty(),
            "the turn on the wire draws this compaction"
        );
    }

    /// Only a `/compact` echo claims a held compaction: another initiator after
    /// one opens its episode without it, as before.
    #[test]
    fn a_held_compaction_is_not_handed_to_another_initiator() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        let records = compact_records("other", "p-other");
        write_lines(
            &path,
            &[
                &records[0],
                &records[1],
                &cron_prompt("keep going"),
                &assistant_text("a2", "resuming"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("the cron turn surfaces"));
        assert!(
            !serde_json::to_string(&turns).unwrap().contains("preTokens"),
            "{turns:#?}"
        );
    }

    /// An MCP prompt sent the way the `/` menu offers it, `/mcp:<server>:<prompt>`,
    /// is recorded under Claude Code's own name for the command. The records are
    /// the ones claude-agent-acp 0.100.0 and Claude Code 2.1.316 wrote for a
    /// probe server `probe` with a prompt `greet`, the second one for arguments
    /// that span lines, which 0.100.0 (#1495) rewrites too.
    #[test]
    fn an_mcp_prompt_matches_the_ledger_under_claude_codes_command_name() {
        for (sent, recorded_args) in [
            ("/mcp:probe:greet world", "world"),
            ("/mcp:probe:greet line1\nline2", "line1\\nline2"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = temp_session(&dir);
            let ledger = PromptLedger::shared();
            ledger.record_text(sent);

            let mut ws = WatchState::new();
            ws.session_id = Some("s1".into());
            ws.epoch = Some(epoch("2020-01-01T00:00:00Z"));
            ws.adopt_file(path.clone());

            let command = format!(
                r#"{{"type":"user","timestamp":"2026-07-07T03:50:00.000Z","uuid":"u-cmd","promptId":"p1","message":{{"role":"user","content":"<command-message>mcp__probe__greet</command-message>\n<command-name>/mcp__probe__greet</command-name>\n<command-args>{recorded_args}</command-args>"}}}}"#
            );
            let expansion = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.100Z","uuid":"u-exp","parentUuid":"u-cmd","promptId":"p1","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"PROMPT_GREET for world"}]}}"#;
            write_lines(
                &path,
                &[&command, expansion, &assistant_text("a1", "Hello.")],
            );
            let event = tick_prompting(&mut ws, &ledger);
            assert!(
                event.is_none() || unpack(event.unwrap()).0.is_empty(),
                "{sent:?}: the wire renders this turn — the command record under \
                 Claude Code's name must not surface an overlay copy"
            );
        }
    }

    /// The adapter's pattern decides what is an MCP prompt invocation, and the
    /// CLI's normalization what its record is named.
    #[test]
    fn claude_mcp_prompt_transcript_text_mirrors_the_adapter_and_the_cli() {
        let read = claude_mcp_prompt_transcript_text;
        assert_eq!(
            read("/mcp:probe:greet world").as_deref(),
            Some("/mcp__probe__greet world")
        );
        assert_eq!(
            read("/mcp:probe:greet").as_deref(),
            Some("/mcp__probe__greet")
        );
        assert_eq!(
            read("/mcp:probe:greet \t ").as_deref(),
            Some("/mcp__probe__greet")
        );
        assert_eq!(
            read("/mcp:probe:greet  two  words \n").as_deref(),
            Some("/mcp__probe__greet two  words")
        );
        assert_eq!(
            read("/mcp:probe:greet line1\nline2").as_deref(),
            Some("/mcp__probe__greet line1\nline2")
        );
        // The server name is normalized per UTF-16 unit, the prompt name kept,
        // colons and all, up to the first whitespace.
        assert_eq!(
            read("/mcp:my.server-1:do.it x").as_deref(),
            Some("/mcp__my_server-1__do.it x")
        );
        assert_eq!(read("/mcp:caf\u{e9}:p").as_deref(), Some("/mcp__caf___p"));
        assert_eq!(read("/mcp:\u{1F600}:p").as_deref(), Some("/mcp______p"));
        assert_eq!(read("/mcp:srv:a:b c").as_deref(), Some("/mcp__srv__a:b c"));
        // What the adapter leaves as it is.
        for text in [
            " /mcp:probe:greet x",
            "/mcp:probe",
            "/mcp::greet",
            "/mcp:probe:",
            "/mcp:probe: x",
            "/mcp:pro be:greet",
            "/probe:greet (MCP) x",
            "/mcp__probe__greet x",
        ] {
            assert_eq!(read(text), None, "{text:?}");
        }
    }

    /// Claude Code writes an MCP prompt's own name only in a command record,
    /// so that form consumes the entry only as a rebuilt command, exactly: a
    /// literal prompt that merely starts with it stays a turn of its own.
    #[test]
    fn an_mcp_prompts_recorded_command_matches_only_a_command_record() {
        let ledger = PromptLedger::shared();
        ledger.record_text("/mcp:probe:greet world");
        for initiator in [
            TurnInitiatorText::Verbatim("/mcp__probe__greet worldly".into()),
            TurnInitiatorText::Verbatim("/mcp__probe__greet world".into()),
            TurnInitiatorText::ReconstructedSlashCommand("/mcp__probe__greet worldly".into()),
        ] {
            assert!(!ledger.consume_matching(&initiator), "{initiator:?}");
        }
        let command =
            TurnInitiatorText::ReconstructedSlashCommand("/mcp__probe__greet world".into());
        assert!(ledger.consume_matching(&command));
        assert!(!ledger.consume_matching(&command), "consumed once");

        // The text as sent still matches as before: 0.99.1 leaves a prompt
        // whose arguments span lines as typed.
        let ledger = PromptLedger::shared();
        ledger.record_text("/mcp:probe:greet line1\nline2");
        assert!(ledger.consume_matching(&TurnInitiatorText::Verbatim(
            "/mcp:probe:greet line1\nline2".into()
        )));
    }

    #[test]
    fn ledger_normalizes_only_a_reconstructed_command_separator() {
        let ledger = PromptLedger::shared();
        ledger.record_text("/goal  build  a test page");
        assert!(
            !ledger.consume_matching(&TurnInitiatorText::ReconstructedSlashCommand(
                "/goal build a test page".into()
            )),
            "whitespace inside the arguments remains significant"
        );
        assert!(
            ledger.consume_matching(&TurnInitiatorText::ReconstructedSlashCommand(
                "/goal build  a test page".into()
            ))
        );
        assert!(
            !ledger.consume_matching(&TurnInitiatorText::ReconstructedSlashCommand(
                "/goal build  a test page".into()
            )),
            "a reconstructed match consumes the entry exactly once"
        );

        let ledger = PromptLedger::shared();
        ledger.record_text("build  a test page");
        assert!(
            !ledger.consume_matching(&TurnInitiatorText::Verbatim("build a test page".into())),
            "ordinary prompt whitespace must remain byte-for-byte significant"
        );
        assert!(ledger.consume_matching(&TurnInitiatorText::Verbatim("build  a test page".into())));

        let ledger = PromptLedger::shared();
        ledger.record_text("/goal  build");
        assert!(
            !ledger.consume_matching(&TurnInitiatorText::ReconstructedSlashCommand(
                "/goal builder".into()
            )),
            "reconstructed command arguments do not use the verbatim prefix fallback"
        );
        assert!(
            ledger.consume_matching(&TurnInitiatorText::ReconstructedSlashCommand(
                "/goal build".into()
            ))
        );
    }

    /// The window is scoped by SUBMISSION, not by time: an autonomous prompt
    /// that lands in the same interval — after the ledger match, before the
    /// model's first record — carries a different `promptId` and must still
    /// open its episode. Without this the fix would trade a recoverable
    /// duplicate for a turn missing from the live view.
    #[test]
    fn a_foreign_submission_inside_the_window_still_surfaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let ledger = PromptLedger::shared();
        ledger.record_text("/goal build a test page");

        let mut ws = WatchState::new();
        ws.session_id = Some("s1".into());
        ws.epoch = Some(epoch("2020-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        let command = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.000Z","uuid":"u-cmd","promptId":"p1","message":{"role":"user","content":"<command-name>/goal</command-name>\n<command-args>build a test page</command-args>"}}"#;
        // Same shape as the hook injection above, foreign submission id.
        let cron = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.200Z","uuid":"u-cron2","promptId":"p2","isMeta":true,"userType":"external","message":{"role":"user","content":"iterate forever"}}"#;
        write_lines(
            &path,
            &[command, cron, &assistant_text("a1", "Working on it.")],
        );
        let (turns, ..) =
            unpack(tick_prompting(&mut ws, &ledger).expect("turns event"));
        assert!(
            !turns.is_empty(),
            "a different submission is not this one's side record"
        );
    }

    /// The other initiator the window may not swallow: an async sub-agent's
    /// `<task-notification>`. It settles on its own schedule and IS stamped with
    /// the in-flight submission's `promptId`, so only the explicit exemption
    /// keeps it out-of-turn. Its follow-up has no other live rendering path —
    /// the wire never carries it — so suppressing it would lose the turn until
    /// the next detail refetch.
    #[test]
    fn a_task_notification_inside_the_window_still_opens_an_episode() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agentA")]);
        let ledger = PromptLedger::shared();
        ledger.record_text("/goal build a test page");

        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        // The launch is observed while NOT prompting, so agentA is not eligible
        // for the held-turn suppression that would hide it for other reasons.
        let _ = tick_now(&mut ws, &ledger);

        let command = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.000Z","uuid":"u-cmd","promptId":"p1","message":{"role":"user","content":"<command-name>/goal</command-name>\n<command-args>build a test page</command-args>"}}"#;
        let stdout = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.100Z","uuid":"u-out","promptId":"p1","message":{"role":"user","content":"<local-command-stdout>Goal set: build a test page</local-command-stdout>"}}"#;
        let note = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.300Z","uuid":"u-note-agentA","promptId":"p1","isSidechain":false,"message":{"role":"user","content":"<task-notification>\n<task-id>agentA</task-id>\n<tool-use-id>toolu_01</tool-use-id>\n<status>completed</status>\n<summary>Agent finished</summary>\n<result>Build OK</result>\n</task-notification>"}}"#;
        write_lines(
            &path,
            &[
                command,
                stdout,
                // Settles BEFORE the foreground turn has written anything.
                note,
                &assistant_text("a1", "Build finished cleanly."),
            ],
        );
        let (turns, ..) =
            unpack(tick_prompting(&mut ws, &ledger).expect("settle event"));
        // Not just "an episode opened": the settlement's own follow-up is what
        // has nowhere else to render, so it must be IN the emitted turn.
        assert!(
            turns.iter().any(|t| t.blocks.iter().any(|b| matches!(
                b,
                crate::models::message::ContentBlock::Text { text } if text.contains("Build finished cleanly")
            ))),
            "the notification's follow-up must render in the overlay"
        );
    }

    /// The window must never outlive the turn that opened it. Both resets are
    /// asserted directly, because the `promptId` scoping makes their effect
    /// invisible from the outside in all but contrived transcripts: the model's
    /// first record closes it, and — for a turn that ends without ever writing
    /// one — any non-prompting tick does. The reset is level-triggered on
    /// purpose: an EDGE can be missed entirely (a whole turn can start and
    /// finish between two polls, and a tick's own lines re-arm the window AFTER
    /// the edge was handled), which would strand it set forever.
    #[test]
    fn submission_window_is_closed_by_the_reply_and_by_any_idle_tick() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let ledger = PromptLedger::shared();
        ledger.record_text("/goal build a test page");
        ledger.record_text("/goal try again");

        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        ws.epoch = Some(epoch("2020-01-01T00:00:00Z"));

        let command = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.000Z","uuid":"u-cmd","promptId":"p1","message":{"role":"user","content":"<command-name>/goal</command-name>\n<command-args>build a test page</command-args>"}}"#;
        write_lines(&path, &[command, &assistant_text("a1", "On it.")]);
        let _ = tick_prompting(&mut ws, &ledger);
        assert!(
            !ws.foreground_awaiting_reply,
            "the model's first record closes the window"
        );

        // A second submission that never answers: armed while prompting…
        let retry = r#"{"type":"user","timestamp":"2026-07-07T03:51:00.000Z","uuid":"u-cmd2","promptId":"p2","message":{"role":"user","content":"<command-name>/goal</command-name>\n<command-args>try again</command-args>"}}"#;
        write_lines(&path, &[retry]);
        let _ = tick_prompting(&mut ws, &ledger);
        assert!(ws.foreground_awaiting_reply, "armed by the ledger match");
        // …and closed by the first tick that observes the connection idle,
        // whether or not that tick is the falling edge.
        let _ = tick_now(&mut ws, &ledger);
        assert!(
            !ws.foreground_awaiting_reply,
            "an idle tick closes a window no reply will ever close"
        );
    }

    /// The Critical arm-gap regression: a brand-new session's file (and its
    /// first prompt + launch ack) can exist BEFORE the watcher's first
    /// successful discovery — SessionStarted lags file creation by seconds.
    /// Those records must still be accounted and ledger-consumed; blindly
    /// baselining at EOF dropped them (outstanding never armed, and the
    /// unconsumed fingerprint could swallow a later same-text cron refire).
    #[test]
    fn pre_discovery_records_are_accounted_and_ledger_consumed() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let ledger = PromptLedger::shared();
        ledger.record_text("do the thing");

        // On disk before discovery: codeg's first prompt, the reply, an ack.
        write_lines(
            &path,
            &[
                &user_prompt_array("u1", "do the thing"),
                &assistant_text("a1", "launching"),
                &agent_ack("agentX"),
            ],
        );

        let mut ws = WatchState::new();
        ws.session_id = Some("s1".into());
        // Spawn predates session creation for a new session.
        ws.epoch = Some(epoch("2020-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        let (turns, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("accounting event"));
        assert_eq!(outstanding, 1, "pre-discovery ack must register");
        assert!(settled.is_empty());
        assert!(
            turns.is_empty(),
            "the codeg-sent prompt classifies foreground — the wire renders it"
        );

        // Its fingerprint was consumed, so a same-text out-of-turn refire
        // (cron//loop) classifies as background and surfaces.
        write_lines(
            &path,
            &[&cron_prompt("do the thing"), &assistant_text("a2", "pass")],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("turns event"));
        assert!(
            !turns.is_empty(),
            "same-text refire must surface — a stale ledger entry would swallow it"
        );
    }

    #[test]
    fn resume_baselines_at_eof_and_skips_historical_acks() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let ledger = PromptLedger::shared();
        // Historical, never-settled ack from a previous run of this session.
        write_lines(&path, &[&agent_ack("stale-old")]);

        let mut ws = WatchState::new();
        ws.session_id = Some("s1".into());
        // Resume: the watch armed long after that history was written.
        ws.epoch = Some(epoch("2030-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "pure history yields no event"
        );

        // Only appended records are processed; the stale ack never registers.
        write_lines(
            &path,
            &[&cron_prompt("new pass"), &assistant_text("a9", "hi")],
        );
        let (turns, outstanding, ..) =
            unpack(tick_now(&mut ws, &ledger).expect("turns event"));
        assert_eq!(outstanding, 0, "historical ack must NOT register");
        assert_eq!(turns.len(), 1);
    }

    #[test]
    fn acks_register_outstanding_without_rendering_turns() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(&path, &[&agent_ack("agent1"), &bash_ack("bash1")]);
        let (turns, outstanding, settled, watermark) =
            unpack(tick_now(&mut ws, &ledger).expect("accounting event"));
        assert!(turns.is_empty(), "acks are tool-result records, not turns");
        assert_eq!(outstanding, 2);
        assert!(settled.is_empty());
        assert!(watermark > 0);

        // Unchanged file → stat-gated, no event.
        assert!(tick_now(&mut ws, &ledger).is_none());
    }

    /// A background shell re-observed via a repeat `BashOutput`-style poll
    /// (the identical `backgroundTaskId` shape appearing again) must not
    /// move its `last_output` — a blind `insert` would restart the max-age
    /// clock on every poll, letting an actively-polled-but-actually-finished
    /// shell pin the connection alive indefinitely. `entry().or_insert_with()`
    /// only creates the entry on the FIRST observation; only the task's own
    /// output moves the clock.
    #[test]
    fn repeat_shell_observation_does_not_reset_last_output() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&bash_ack("shellA")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);
        let first_seen = ws.tasks.get("shellA").expect("registered").last_output;

        write_lines(&path, &[&bash_ack("shellA")]); // a repeat poll of the same shell
        let _ = tick_now(&mut ws, &ledger);
        let second_seen = ws.tasks.get("shellA").expect("still tracked").last_output;

        assert_eq!(
            first_seen, second_seen,
            "last_output must not move on a repeat observation"
        );
    }

    /// Background shell ack as Claude Code writes it, naming its output file.
    /// Serialized rather than formatted: a Windows temp path's backslashes
    /// would otherwise break the JSON.
    fn bash_ack_with_output(task_id: &str, output: &Path) -> String {
        serde_json::json!({
            "type": "user",
            "timestamp": "2026-07-07T03:46:15.000Z",
            "uuid": format!("u-bash-{task_id}"),
            "message": {
                "role": "user",
                "content": [{
                    "tool_use_id": "toolu_02",
                    "type": "tool_result",
                    "content": format!(
                        "Command running in background with ID: {task_id}. Output is being \
                         written to: {}. You will be notified when it completes. To check \
                         interim output, use Read on that file path.",
                        output.display()
                    ),
                }],
            },
            "toolUseResult": {
                "stdout": "",
                "stderr": "",
                "interrupted": false,
                "backgroundTaskId": task_id,
            },
        })
        .to_string()
    }

    /// Set a file's modification time, so a test sees "new output" without
    /// waiting on the filesystem's timestamp granularity.
    fn touch_at(path: &Path, secs: u64) {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    #[test]
    fn reads_the_shell_output_path_from_the_launch_ack() {
        let record: serde_json::Value = serde_json::from_str(&bash_ack_with_output(
            "b6cycbtsz",
            Path::new("/private/tmp/claude-501/-Users-x/sess/tasks/b6cycbtsz.output"),
        ))
        .unwrap();
        assert_eq!(
            shell_output_path(&record, "b6cycbtsz"),
            Some(PathBuf::from(
                "/private/tmp/claude-501/-Users-x/sess/tasks/b6cycbtsz.output"
            ))
        );
        let spaced: serde_json::Value = serde_json::from_str(&bash_ack_with_output(
            "b2",
            Path::new("/Users/me/Claude Logs/tasks/b2.output"),
        ))
        .unwrap();
        assert_eq!(
            shell_output_path(&spaced, "b2"),
            Some(PathBuf::from("/Users/me/Claude Logs/tasks/b2.output"))
        );
        let dotted: serde_json::Value = serde_json::from_str(&bash_ack_with_output(
            "b3",
            Path::new("/tmp/claude.output/tasks/b3.output"),
        ))
        .unwrap();
        assert_eq!(
            shell_output_path(&dotted, "b3"),
            Some(PathBuf::from("/tmp/claude.output/tasks/b3.output"))
        );
        let bare: serde_json::Value = serde_json::from_str(&bash_ack("b1")).unwrap();
        assert_eq!(shell_output_path(&bare, "b1"), None);
    }

    /// The keep-alive follows a shell's output, not its launch: each change
    /// to the output file moves the task's clock and is reported once for the
    /// connection's; a file that has not changed moves nothing.
    #[test]
    fn a_shell_writing_output_moves_its_keep_alive_clock() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let output = dir.path().join("shellA.output");
        touch_at(&output, 1_000);
        write_lines(&path, &[&bash_ack_with_output("shellA", &output)]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);
        // Ack and output file are both read on the first tick that sees them;
        // the next one starts from there.
        let _ = tick_now(&mut ws, &ledger);
        ws.output_seen = false;
        let before = ws.tasks.get("shellA").expect("registered").last_output;

        let _ = tick_now(&mut ws, &ledger);
        assert!(!ws.output_seen, "an unchanged output file is no output");
        assert_eq!(ws.tasks.get("shellA").unwrap().last_output, before);

        touch_at(&output, 2_000);
        let _ = tick_now(&mut ws, &ledger);
        assert!(ws.output_seen, "new output is reported for the connection");
        assert!(ws.tasks.get("shellA").unwrap().last_output > before);
    }

    /// A background sub-agent's output is its own transcript beside the
    /// session's, which grows as it works.
    #[test]
    fn a_sub_agent_writing_its_transcript_moves_its_keep_alive_clock() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let transcript = subagent_transcript_path(&path, "agentA");
        assert_eq!(
            transcript,
            dir.path().join("session-1/subagents/agent-agentA.jsonl")
        );
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        touch_at(&transcript, 1_000);
        write_lines(&path, &[&agent_ack("agentA")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);
        let _ = tick_now(&mut ws, &ledger);
        ws.output_seen = false;
        let before = ws.tasks.get("agentA").expect("registered").last_output;

        touch_at(&transcript, 2_000);
        let _ = tick_now(&mut ws, &ledger);
        assert!(ws.output_seen);
        assert!(ws.tasks.get("agentA").unwrap().last_output > before);
    }

    #[test]
    fn notification_settles_and_surfaces_the_response_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger); // consume the ack

        write_lines(
            &path,
            &[
                &notification("agent1", "completed"),
                &assistant_text("a1", "Build finished cleanly."),
            ],
        );
        let (turns, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("settle event"));
        assert_eq!(outstanding, 0);
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].task_id, "agent1");
        assert_eq!(settled[0].status, "completed");
        assert_eq!(
            settled[0].summary.as_deref(),
            Some("Agent \"Run pnpm build\" finished")
        );
        // The notification record itself strips to nothing; the assistant
        // response is the rendered out-of-turn content.
        assert_eq!(turns.len(), 1);
        assert!(turns[0].id.starts_with("bg-"));
    }

    /// The overlay reply to a notification is timed from that notification,
    /// as its settled copy is: the episode's accumulator is fed the initiator
    /// itself, so the reply's first turn has a boundary to measure from.
    #[test]
    fn an_overlay_reply_to_a_notification_is_timed_from_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger); // consume the ack

        write_lines(
            &path,
            &[
                &notification("agent1", "completed"),
                &assistant_text("a1", "Build finished cleanly."),
            ],
        );
        let (turns, _, _, _) = unpack(tick_now(&mut ws, &ledger).expect("settle event"));
        assert_eq!(turns.len(), 1);
        // 03:47:00 (notification) → 03:47:08 (reply).
        assert_eq!(turns[0].duration_ms, Some(8_000));
    }

    /// Real-shape notification of a task that settled while a turn ran (CLI
    /// 2.1.293): folded into that turn as a `queued_command` attachment, not a
    /// user record.
    fn folded_notification(task_id: &str) -> String {
        let inner = format!(
            "<task-notification>\\n<task-id>{task_id}</task-id>\\n<tool-use-id>toolu_01</tool-use-id>\\n<status>completed</status>\\n<summary>Agent \\\"Run pnpm build\\\" finished</summary>\\n<result>Build OK</result>\\n</task-notification>"
        );
        format!(
            r#"{{"type":"attachment","timestamp":"2026-07-07T03:47:00.000Z","uuid":"q-note-{task_id}","attachment":{{"type":"queued_command","prompt":"{inner}","commandMode":"task-notification","origin":{{"kind":"task-notification","producer":"session-task"}},"timestamp":"2026-07-07T03:47:00.000Z"}}}}"#
        )
    }

    /// Most tasks settle while a turn is running, and their notification is
    /// folded into it. That still settles the count — it used to keep the
    /// connection exempt from the idle sweeps until the keep-alive expired —
    /// but, like a `TaskOutput` collection, announces nothing: the agent takes
    /// the result inline. Nor does it start a turn.
    #[test]
    fn a_notification_folded_into_a_turn_settles_the_count_quietly() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1"), &bash_ack("bash1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("launch event"));
        assert_eq!(outstanding, 2);

        write_lines(
            &path,
            &[
                &folded_notification("agent1"),
                &folded_notification("bash1"),
            ],
        );
        let (turns, outstanding, settled, _) =
            unpack(tick_prompting(&mut ws, &ledger).expect("settle event"));
        assert_eq!(outstanding, 0);
        assert!(settled.is_empty());
        assert!(turns.is_empty());
        assert!(matches!(ws.mode, Mode::Foreground));
        // A settled sub-agent can still be resumed and re-armed.
        assert!(ws.settled_ids.contains("agent1"));
    }

    fn unpack_tasks(event: AcpEvent) -> (u32, Vec<BackgroundOutstandingTask>) {
        match event {
            AcpEvent::BackgroundActivity {
                outstanding,
                outstanding_tasks,
                ..
            } => (outstanding, outstanding_tasks),
            other => panic!("expected BackgroundActivity, got {other:?}"),
        }
    }

    /// Each event lists the tasks still out, not just how many — what their
    /// launch said (the call it answers, the sub-agent's description) and when
    /// the watch first saw them, oldest first — so the composer can say WHICH
    /// background sub-agents still run once their turn has ended.
    #[test]
    fn acks_list_each_outstanding_task_with_its_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(&path, &[&agent_ack("agent1"), &bash_ack("bash1")]);
        let (outstanding, tasks) =
            unpack_tasks(tick_now(&mut ws, &ledger).expect("accounting event"));
        assert_eq!(outstanding, 2);
        assert_eq!(
            tasks
                .iter()
                .map(|t| (
                    t.task_id.as_str(),
                    t.kind,
                    t.tool_use_id.as_deref(),
                    t.description.as_deref()
                ))
                .collect::<Vec<_>>(),
            vec![
                (
                    "agent1",
                    BackgroundTaskKind::Agent,
                    Some("toolu_01"),
                    Some("Run pnpm build")
                ),
                ("bash1", BackgroundTaskKind::Shell, Some("toolu_02"), None),
            ]
        );
        assert!(tasks.iter().all(|t| t.started_at_ms > 0), "{tasks:?}");
    }

    /// One task settling quietly as another starts leaves the count where it
    /// was, but not the list — the swap must still go out, or the composer
    /// would keep listing the finished one and never the new one.
    #[test]
    fn a_task_swap_that_keeps_the_count_still_emits() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let (outstanding, _) = unpack_tasks(tick_now(&mut ws, &ledger).expect("launch event"));
        assert_eq!(outstanding, 1);

        write_lines(&path, &[&folded_notification("agent1"), &agent_ack("agent2")]);
        let (outstanding, tasks) =
            unpack_tasks(tick_prompting(&mut ws, &ledger).expect("the swap goes out"));
        assert_eq!(outstanding, 1);
        assert_eq!(
            tasks.iter().map(|t| t.task_id.as_str()).collect::<Vec<_>>(),
            vec!["agent2"]
        );
    }

    /// The `<task-notification>` CLI 2.1.300 writes for a background sub-agent
    /// that ended its run while a background command of its own still runs
    /// (measured live), and the final one it writes once the agent is done.
    fn agent_notification_text(task_id: &str, interim: bool) -> String {
        let (summary, note) = if interim {
            (
                "Agent \"probe sub bg bash\" is waiting on its own background work",
                "This agent stopped with background work of its own still running. It may resume on its own when that work completes or reports, and the same task-id notifies again if it does; the result below may be interim.",
            )
        } else {
            (
                "Agent \"probe sub bg bash\" finished",
                "A task-notification fires each time this agent stops with no live background children of its own. The user can send it another message and resume it, so the same task-id may notify more than once.",
            )
        };
        format!(
            "<task-notification>\n<task-id>{task_id}</task-id>\n<tool-use-id>toolu_01</tool-use-id>\n<status>completed</status>\n<summary>{summary}</summary>\n<note>{note}</note>\n<result>ok</result>\n</task-notification>"
        )
    }

    fn agent_notification_record(uuid: &str, task_id: &str, interim: bool) -> String {
        serde_json::json!({
            "type": "user", "timestamp": "2026-07-07T03:47:00.000Z", "uuid": uuid,
            "isSidechain": false,
            "message": {"role": "user", "content": agent_notification_text(task_id, interim)},
        })
        .to_string()
    }

    fn folded_agent_notification(uuid: &str, task_id: &str, interim: bool) -> String {
        serde_json::json!({
            "type": "attachment", "timestamp": "2026-07-07T03:47:00.000Z", "uuid": uuid,
            "attachment": {
                "type": "queued_command",
                "prompt": agent_notification_text(task_id, interim),
                "commandMode": "task-notification",
                "origin": {"kind": "task-notification", "producer": "session-task"},
            },
        })
        .to_string()
    }

    /// A sub-agent that ended its run while background work of its own runs is
    /// still alive in this CLI: its interim notification flips the card (to
    /// the interim result, marked so) but keeps it in the count that holds off
    /// the idle sweeps, and only the final notification settles it.
    #[test]
    fn an_interim_notification_keeps_the_task_outstanding_until_the_final_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("launch event"));
        assert_eq!(outstanding, 1);

        write_lines(
            &path,
            &[
                &agent_notification_record("u-interim", "agent1", true),
                &assistant_text("a1", "Noted."),
            ],
        );
        let (_, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("interim event"));
        assert_eq!(outstanding, 1);
        assert_eq!(settled.len(), 1);
        assert!(settled[0].interim);
        assert_eq!(settled[0].status, "completed");
        assert_eq!(settled[0].result.as_deref(), Some("ok"));
        assert!(!ws.settled_ids.contains("agent1"));

        write_lines(
            &path,
            &[
                &agent_notification_record("u-final", "agent1", false),
                &assistant_text("a2", "It is done."),
            ],
        );
        let (_, outstanding, settled, _) = unpack(tick_now(&mut ws, &ledger).expect("final event"));
        assert_eq!(outstanding, 0);
        assert_eq!(settled.len(), 1);
        assert!(!settled[0].interim);
        assert_eq!(
            settled[0].summary.as_deref(),
            Some("Agent \"probe sub bg bash\" finished")
        );
        assert!(ws.settled_ids.contains("agent1"));
    }

    /// Folded into a running turn, an interim notification settles the count
    /// no more than it does on its own.
    #[test]
    fn an_interim_notification_folded_into_a_turn_keeps_the_task_outstanding() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);

        write_lines(&path, &[&folded_agent_notification("q1", "agent1", true)]);
        // Nothing to announce and the count unchanged: no event at all.
        assert!(tick_prompting(&mut ws, &ledger).is_none());
        assert!(ws.tasks.contains_key("agent1"));
        assert!(!ws.settled_ids.contains("agent1"));

        write_lines(&path, &[&folded_agent_notification("q2", "agent1", false)]);
        let (_, outstanding, ..) = unpack(tick_prompting(&mut ws, &ledger).expect("final event"));
        assert_eq!(outstanding, 0);
        assert!(ws.settled_ids.contains("agent1"));
    }

    /// The settlement carries the summary and report as the agent wrote them:
    /// Claude Code escapes `&`, `<` and `>` inside the notification (measured
    /// on CLI 2.1.296 and 2.1.300), and the live card must read as the detail
    /// parse does.
    #[test]
    fn a_settlement_carries_the_notification_text_unescaped() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);

        let raw = "<task-notification>\n<task-id>agent1</task-id>\n<tool-use-id>toolu_01</tool-use-id>\n<status>completed</status>\n<summary>Agent \"probe &lt;x&gt; &amp; \"y\"\" finished</summary>\n<result>Found it: `Vec&lt;String&gt;` &amp; `a &amp;&amp; b`</result>\n</task-notification>";
        let record = serde_json::json!({
            "type": "user", "timestamp": "2026-07-07T03:47:00.000Z", "uuid": "u-esc",
            "message": {"role": "user", "content": raw},
        })
        .to_string();
        write_lines(&path, &[&record]);
        let (_, _, settled, _) = unpack(tick_now(&mut ws, &ledger).expect("settle event"));
        assert_eq!(
            settled[0].summary.as_deref(),
            Some("Agent \"probe <x> & \"y\"\" finished")
        );
        assert_eq!(
            settled[0].result.as_deref(),
            Some("Found it: `Vec<String>` & `a && b`")
        );
    }

    /// The CLI says the sub-agent runs on: one whose launch this watch never
    /// read is counted from its interim notification.
    #[test]
    fn an_interim_notification_counts_a_task_whose_launch_was_not_seen() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(
            &path,
            &[&agent_notification_record("u-interim", "agentX", true)],
        );
        let (_, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("interim event"));
        assert_eq!(outstanding, 1);
        assert!(settled[0].interim);
    }

    /// A `<task-notification>`
    /// follow-up for an id THIS turn launched, arriving while the connection
    /// is still `Prompting` (claude-agent-acp v0.59.0's #870 holds the turn
    /// open for its own spawned sub-agents), is already rendering on the
    /// wire — so the OVERLAY turn for it must be suppressed. The `settled`
    /// entry, by contrast, MUST still flow: the frontend needs it to flip the
    /// launch card (which it does in-memory, so it can't double-render), and it
    /// carries the launching `tool_use_id` + `<result>` for exactly that.
    #[test]
    fn held_turn_followup_for_this_turns_launched_agent_is_suppressed() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        // Launched while prompting: agent1 enters this turn's launched set.
        let _ = tick_prompting(&mut ws, &ledger);

        write_lines(
            &path,
            &[
                &notification("agent1", "completed"),
                &assistant_text("a1", "Build finished cleanly."),
            ],
        );
        // Still prompting: #870 is holding the turn open for agent1.
        let (turns, outstanding, settled, _) =
            unpack(tick_prompting(&mut ws, &ledger).expect("settle event"));
        assert!(
            turns.is_empty(),
            "held-turn overlay follow-up must be suppressed (already on the wire), got {turns:?}"
        );
        assert_eq!(outstanding, 0, "accounting must still reflect settlement");
        // The settle notification is NOT suppressed — it flips the launch card.
        assert_eq!(settled.len(), 1, "settle must flow to flip the card");
        assert_eq!(settled[0].task_id, "agent1");
        assert_eq!(
            settled[0].tool_use_id.as_deref(),
            Some("toolu_01"),
            "settle must carry the launching tool_use_id for the in-memory flip"
        );
        assert_eq!(settled[0].result.as_deref(), Some("Build OK"));
    }

    /// The exact real-world race that broke a naive "is_prompting right now"
    /// check: the turn settles (Prompting→Connected) BEFORE the watcher's own
    /// tick gets around to reading the follow-up's tail content — the content
    /// was genuinely wire-rendered a beat earlier, while still `Prompting`,
    /// but this tick observes `is_prompting == false`. There is no grace
    /// window anymore: `current_turn_launched_ids` simply isn't cleared until
    /// the NEXT turn starts (or an abnormal ending releases it early), so
    /// OVERLAY suppression tolerates an arbitrarily-delayed read — several idle
    /// ticks pass with no new content before the follow-up finally lands, and
    /// the overlay turn must still be suppressed. The `settled` entry still
    /// flows regardless (it flips the launch card).
    #[test]
    fn held_turn_followup_still_suppressed_when_settlement_races_ahead_of_the_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_prompting(&mut ws, &ledger); // agent1 launched while prompting

        // The turn settles with no new transcript content — several idle
        // ticks pass (simulating the watcher's own poll lag) with nothing
        // clearing the launched-set: no new turn has started.
        let _ = tick_now(&mut ws, &ledger);
        let _ = tick_now(&mut ws, &ledger);
        let _ = tick_now(&mut ws, &ledger);

        // The notification + follow-up land well after the falling edge —
        // is_prompting is `false` here, matching the real race exactly.
        write_lines(
            &path,
            &[
                &notification("agent1", "completed"),
                &assistant_text("a1", "Build finished cleanly."),
            ],
        );
        let (turns, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("settle event"));
        assert!(
            turns.is_empty(),
            "must still suppress the overlay for an arbitrarily-delayed read, got {turns:?}"
        );
        assert_eq!(outstanding, 0);
        // Settle still flows (un-suppressed) so the card can flip, even though
        // this tick read it after the falling edge (the set isn't cleared until
        // the next rising edge).
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].tool_use_id.as_deref(), Some("toolu_01"));
    }

    /// A turn that ends ABNORMALLY (cancelled, refused, etc — the same
    /// `stop_reason != "end_turn"` bucket `connection.rs` already treats
    /// uniformly elsewhere) must release its launched ids immediately: that
    /// content never reached the wire (the ACP call was torn down before the
    /// real background work settled), so unlike a normal completion there is
    /// no live view left for a later notification to duplicate — the overlay
    /// is correctly the only place left to render it, and must not wait for
    /// the next turn to start.
    #[test]
    fn abnormal_turn_ending_releases_launched_ids_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_prompting(&mut ws, &ledger); // agent1 launched while prompting

        // The turn ends abnormally (e.g. cancelled) instead of a normal end_turn.
        let _ = tick_abnormal_end(&mut ws, &ledger);

        // The notification lands afterward, with no new turn having started —
        // under a NORMAL ending this would still be suppressed (see the
        // settlement-races test above), but the abnormal ending must have
        // already released it.
        write_lines(
            &path,
            &[
                &notification("agent1", "completed"),
                &assistant_text("a1", "Build finished cleanly."),
            ],
        );
        let (turns, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("settle event"));
        assert_eq!(
            turns.len(),
            1,
            "an abandoned held turn's follow-up has nowhere else to render"
        );
        assert_eq!(outstanding, 0);
        assert_eq!(
            settled.len(),
            1,
            "the notification must fire — nothing else will tell the user"
        );
    }

    /// A background shell launched while `Prompting` must NOT enter
    /// `current_turn_launched_ids`: #870 never holds a turn open for a shell,
    /// so a shell's owning turn ends via an ordinary `end_turn` while the
    /// shell keeps running. If the shell's id were suppression-eligible, its
    /// eventual completion would be silently swallowed for the shell's entire
    /// realistic runtime — content that was never on the wire to begin with.
    #[test]
    fn background_shell_launched_while_prompting_is_never_suppression_eligible() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&bash_ack("shell1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        // Registered while prompting — same moment an async agent ack would
        // have entered `current_turn_launched_ids`.
        let _ = tick_prompting(&mut ws, &ledger);
        assert!(
            !ws.current_turn_launched_ids.contains("shell1"),
            "a background shell must never be suppression-eligible"
        );

        // The turn ends normally (a shell's owning turn always does, per
        // #870 never holding for shells) with no new turn since — under the
        // agent case this would still suppress (see the settlement-races
        // test above), but a shell's notification must always surface.
        let _ = tick_now(&mut ws, &ledger);
        write_lines(
            &path,
            &[&notification("shell1", "completed"), &assistant_text("a1", "Done.")],
        );
        let (turns, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("settle event"));
        assert_eq!(turns.len(), 1, "a shell follow-up has nowhere else to render");
        assert_eq!(outstanding, 0);
        assert_eq!(
            settled.len(),
            1,
            "a shell's notification must never be suppressed"
        );
    }

    /// A `SendMessage`-resumed sub-agent must be suppression-eligible again if
    /// the RESUMING turn is itself held open by #870 for it — mirroring the
    /// launch-time insert. Without this, a resume-then-hold reproduces the
    /// same double-render the original launch-time tracking exists to
    /// prevent.
    #[test]
    fn resumed_agent_held_by_the_resuming_turn_is_suppressed() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agent1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_prompting(&mut ws, &ledger); // agent1 launched while prompting (turn A)

        write_lines(&path, &[&notification("agent1", "completed")]);
        let _ = tick_prompting(&mut ws, &ledger); // settles within turn A — already suppressed

        // Turn A ends normally; no new turn yet, so the set still holds
        // agent1 (unbounded persistence, per the new design).
        let _ = tick_now(&mut ws, &ledger);

        // Turn B starts and, in its very first tick, resumes agent1 via
        // SendMessage — itself held open by #870 for the resumed work. The
        // rising edge clears the set BEFORE this line is processed; the
        // resume must re-insert agent1 within the same tick.
        let resume = r#"{"type":"assistant","timestamp":"2026-07-07T03:53:00.000Z","uuid":"a-send-resume","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_09","name":"SendMessage","input":{"to":"agent1","summary":"continue","message":"go on"}}]}}"#;
        write_lines(&path, &[resume]);
        let _ = tick_prompting(&mut ws, &ledger);
        assert!(
            ws.current_turn_launched_ids.contains("agent1"),
            "a resume issued by a held-open turn must re-enter the launched set"
        );

        write_lines(
            &path,
            &[
                &notification("agent1", "completed"),
                &assistant_text("a2", "Continued and finished."),
            ],
        );
        let (turns, outstanding, settled, _) =
            unpack(tick_prompting(&mut ws, &ledger).expect("settle event"));
        assert!(
            turns.is_empty(),
            "the resumed agent's second overlay notification must be suppressed too, got {turns:?}"
        );
        assert_eq!(outstanding, 0);
        // The settle still flows to re-flip the card for the resumed run.
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0].tool_use_id.as_deref(), Some("toolu_01"));
    }

    /// A cron//loop autonomous turn has no originating task id at all (its
    /// initiator is plain injected text, not a `<task-notification>`), so it
    /// must never be caught by the held-turn suppression filter — even if,
    /// coincidentally, some OTHER turn happens to be `Prompting` when it
    /// fires.
    #[test]
    fn cron_followup_is_never_suppressed_even_while_prompting() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(
            &path,
            &[
                &cron_prompt("iterate forever"),
                &assistant_text("a1", "Working on it."),
            ],
        );
        let (turns, ..) =
            unpack(tick_prompting(&mut ws, &ledger).expect("turns event"));
        assert_eq!(
            turns.len(),
            1,
            "a cron-originated turn has no task id to suppress on"
        );
    }

    /// A `<task-notification>` can name a task id that was launched (and
    /// settled) by a PAST, already-ended turn — not the turn currently
    /// `Prompting`. Only ids launched by the CURRENTLY active turn are
    /// suppression-eligible (`current_turn_launched_ids` clears on every
    /// rising edge), so this must render normally.
    #[test]
    fn notification_for_a_past_turns_task_is_not_suppressed_by_a_new_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agentA")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        // Turn A launches agentA while prompting...
        let _ = tick_prompting(&mut ws, &ledger);
        // ...then turn A ends (falls back to Connected) with no new lines.
        let _ = tick_now(&mut ws, &ledger);

        // Turn B starts (rising edge clears the launched-set) and, within its
        // own held-open window, agentA's late notification from turn A
        // arrives — it belongs to no id turn B itself launched.
        write_lines(
            &path,
            &[
                &notification("agentA", "completed"),
                &assistant_text("a1", "Build finished cleanly."),
            ],
        );
        let (turns, ..) =
            unpack(tick_prompting(&mut ws, &ledger).expect("settle event"));
        assert_eq!(
            turns.len(),
            1,
            "a foreign (past-turn) task id must not be suppressed by a different turn"
        );
    }

    /// The dominant real-world shell path: a background shell is launched, the
    /// agent awaits it with `TaskOutput{block:true}`, and the result's
    /// `task.status` goes terminal — with NO `<task-notification>` ever
    /// written. That collection must clear the outstanding count (the bug:
    /// only `<task-notification>` used to settle, so these stranded for the
    /// full keep-alive max-age). A non-terminal poll must NOT clear it.
    #[test]
    fn taskoutput_terminal_status_settles_background_shell() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&bash_ack("bash1")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        assert_eq!(outstanding, 1);

        // A non-blocking poll while still running must not touch the count.
        write_lines(&path, &[&taskoutput_result("bash1", "running")]);
        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "a running TaskOutput poll must not change accounting"
        );

        // The collected completion settles it — no notification involved.
        write_lines(&path, &[&taskoutput_result("bash1", "completed")]);
        let (_, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("settle event"));
        assert_eq!(outstanding, 0, "TaskOutput completion must clear the count");
        assert!(
            settled.is_empty(),
            "inline-awaited collection must not raise an OS notification"
        );
    }

    /// A pending `ScheduleWakeup` lives only in the CLI process: ending the
    /// connection before it fires loses it, so it counts as outstanding work.
    /// It is not running and has no stop, so the task list leaves it out.
    #[test]
    fn a_pending_wakeup_counts_as_outstanding_until_it_fires() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(20 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let (outstanding, tasks) = unpack_tasks(tick_now(&mut ws, &ledger).expect("ack event"));
        assert_eq!(outstanding, 1, "ending the CLI now would lose the wakeup");
        assert!(tasks.is_empty(), "not a running task: {tasks:?}");

        write_lines(&path, &[&wakeup_fired("Check CI again")]);
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("fire event"));
        assert_eq!(outstanding, 0);
    }

    #[test]
    fn a_later_wakeup_replaces_the_pending_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(
            &path,
            &[
                &wakeup_ack(epoch_ms_in(10 * 60)),
                &wakeup_ack(epoch_ms_in(30 * 60)),
            ],
        );
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        assert_eq!(outstanding, 1, "one wakeup slot per session");
        let left = ws
            .pending_wakeup
            .expect("counted")
            .saturating_duration_since(Instant::now());
        assert!(
            left > Duration::from_secs(30 * 60),
            "the later one: {left:?}"
        );
    }

    /// A cron prompt is a scheduled turn too, but not the wakeup firing.
    #[test]
    fn a_scheduled_turn_that_is_not_the_wakeup_leaves_it_pending() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(20 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        unpack(tick_now(&mut ws, &ledger).expect("ack event"));

        let cron = wakeup_fired("Nightly report").replace(r#","wakeupSource":"loop_wakeup""#, "");
        write_lines(&path, &[&cron]);
        tick_now(&mut ws, &ledger);
        assert!(ws.pending_wakeup.is_some());
    }

    /// `/clear` and a fork keep the CLI process, and the wakeup with it.
    #[test]
    fn a_pending_wakeup_survives_a_rearm() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(20 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        ws.rearm("s2".into(), std::time::SystemTime::now());
        assert!(ws.pending_wakeup.is_some());
    }

    /// A `scheduledFor` far past what the CLI allows is counted only up to
    /// [`WAKEUP_MAX_AHEAD`].
    #[test]
    fn a_malformed_far_future_wakeup_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(u64::MAX)]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        let left = ws
            .pending_wakeup
            .expect("counted")
            .saturating_duration_since(Instant::now());
        assert!(left <= WAKEUP_MAX_AHEAD + WAKEUP_GRACE, "{left:?}");
    }

    #[test]
    fn stopping_the_loop_clears_the_pending_wakeup() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(20 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        unpack(tick_now(&mut ws, &ledger).expect("ack event"));

        write_lines(&path, &[&wakeup_stop()]);
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("stop event"));
        assert_eq!(outstanding, 0);
    }

    #[test]
    fn a_wakeup_past_its_deadline_is_not_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(-60 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let outstanding = tick_now(&mut ws, &ledger).map_or(0, |e| unpack(e).1);
        assert_eq!(
            outstanding, 0,
            "a record read long after the fact pins nothing"
        );
    }

    /// The deadline is the scheduled time plus the grace, not the time the
    /// ack was read plus the grace: an ack read two minutes late keeps the
    /// connection three more minutes, not five.
    #[test]
    fn an_overdue_wakeup_keeps_only_what_is_left_of_its_grace() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(-2 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        assert_eq!(outstanding, 1);
        let left = ws
            .pending_wakeup
            .expect("counted")
            .saturating_duration_since(Instant::now());
        assert!(
            left <= Duration::from_secs(3 * 60 + 5) && left > Duration::from_secs(2 * 60),
            "{left:?}"
        );
    }

    #[test]
    fn a_wakeup_that_never_fires_expires_on_its_own_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(20 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        unpack(tick_now(&mut ws, &ledger).expect("ack event"));

        // Its deadline (scheduled time + grace) passes, well before max age.
        ws.pending_wakeup = Some(Instant::now());
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("expiry event"));
        assert_eq!(outstanding, 0);
    }

    /// The sweep exemption lapses one keep-alive max age after the last
    /// event, and a wakeup can be scheduled about that far out, so the
    /// watcher re-sends its count while the wakeup is pending.
    #[test]
    fn a_pending_wakeup_is_re_sent_before_the_exemption_lapses() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(50 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        assert!(tick_now(&mut ws, &ledger).is_none(), "nothing new yet");

        assert!(ws.next_heartbeat_at.is_some(), "scheduled on emit");
        ws.next_heartbeat_at = Some(Instant::now());
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("heartbeat"));
        assert_eq!(outstanding, 1);
    }

    #[test]
    fn a_pending_wakeup_alone_keeps_the_idle_poll_cadence() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&wakeup_ack(epoch_ms_in(20 * 60))]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        ws.last_disk_activity = None;
        assert_eq!(ws.poll_delay(), POLL_IDLE);
    }

    /// An explicit `TaskStop` settles the task immediately — the process is
    /// gone and no completion notification will follow.
    #[test]
    fn taskstop_settles_background_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&bash_ack("bash9")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).expect("ack event"));
        assert_eq!(outstanding, 1);

        write_lines(&path, &[&taskstop("bash9")]);
        let (_, outstanding, settled, _) =
            unpack(tick_now(&mut ws, &ledger).expect("settle event"));
        assert_eq!(outstanding, 0, "TaskStop must clear the count");
        assert!(settled.is_empty());
    }

    #[test]
    fn codeg_sent_prompt_is_foreground_and_not_surfaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("修复登录 bug");
        write_lines(
            &path,
            &[
                &user_prompt_array("u1", "修复登录 bug"),
                &assistant_text("a1", "On it."),
            ],
        );
        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "foreground turn must not surface as overlay"
        );
    }

    #[test]
    fn same_text_refire_without_ledger_entry_is_background() {
        // The /loop case: codeg sent the text once (consumed), the scheduler
        // re-fires the SAME text later — second occurrence must surface.
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("查询武汉当前天气");
        write_lines(
            &path,
            &[
                &user_prompt_array("u1", "查询武汉当前天气"),
                &assistant_text("a1", "24°C 多云"),
            ],
        );
        assert!(tick_now(&mut ws, &ledger).is_none());

        write_lines(
            &path,
            &[
                &cron_prompt("查询武汉当前天气"),
                &assistant_text("a2", "25°C 晴"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("cron turn surfaces"));
        assert_eq!(turns.len(), 1, "cron assistant response renders as overlay");
    }

    #[test]
    fn meta_array_expansion_does_not_flip_mode() {
        // A slash-command expansion (isMeta + ARRAY content) belongs to the
        // foreground turn that issued the command.
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("/init");
        let command_record = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.000Z","uuid":"u-cmd","message":{"role":"user","content":"<command-name>/init</command-name><command-message>init</command-message><command-args></command-args>"}}"#;
        let expansion = r#"{"type":"user","timestamp":"2026-07-07T03:50:00.100Z","uuid":"u-exp","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Please analyze this codebase..."}]}}"#;
        write_lines(
            &path,
            &[
                command_record,
                expansion,
                &assistant_text("a1", "Analyzing..."),
            ],
        );
        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "slash command turn is foreground end-to-end"
        );
    }

    /// Real-shape image-resize note (CLI 2.1.293): the Read tool's result for
    /// an image larger than the model's display limit is followed by this
    /// record, written on the running turn's behalf. `isMeta` with STRING
    /// content — the cron prompt's shape — but marked `turnCompanion` and
    /// stamped with the running submission's `promptId`.
    fn image_resize_note(uuid: &str, prompt_id: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-07-07T03:48:05.000Z","uuid":"{uuid}","promptId":"{prompt_id}","isMeta":true,"turnCompanion":true,"userType":"external","message":{{"role":"user","content":"[Image: original 2880x1800, displayed at 2000x1250. Multiply coordinates by 1.44 to map to original image.]"}}}}"#
        )
    }

    /// Reading a large image mid-turn puts that note in the middle of a
    /// wire-rendered turn. Read as an initiator, it opened an episode, and the
    /// overlay drew everything the turn wrote after the image a second time,
    /// under the live copy.
    #[test]
    fn an_image_resize_note_mid_turn_stays_foreground() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        ledger.record_text("look at the screenshot");
        // The prompt carries the submission's `promptId` like every record
        // after it, so the submission window keyed on that id opens here — and
        // the Read call, the model's first record, closes it before the note.
        let prompt = r#"{"type":"user","timestamp":"2026-07-07T03:48:00.000Z","uuid":"u1","promptId":"p1","message":{"role":"user","content":[{"type":"text","text":"look at the screenshot"}]}}"#;
        let read_call = r#"{"type":"assistant","timestamp":"2026-07-07T03:48:04.000Z","uuid":"a-read","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_read","name":"Read","input":{"file_path":"/tmp/shot.png"}}]}}"#;
        let read_result = r#"{"type":"user","timestamp":"2026-07-07T03:48:05.000Z","uuid":"u-read","promptId":"p1","message":{"role":"user","content":[{"tool_use_id":"toolu_read","type":"tool_result","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}}]}]}}"#;
        write_lines(&path, &[prompt, read_call, read_result]);
        let event = tick_prompting(&mut ws, &ledger);
        assert!(event.is_none() || unpack(event.unwrap()).0.is_empty());

        write_lines(
            &path,
            &[
                &image_resize_note("m1", "p1"),
                &assistant_text("a2", "the header is misaligned"),
            ],
        );
        let event = tick_prompting(&mut ws, &ledger);
        assert!(
            event.is_none() || unpack(event.unwrap()).0.is_empty(),
            "the note continues the wire-rendered turn — nothing after it may surface as overlay"
        );

        // The cron shape without the companion mark still starts a turn.
        write_lines(
            &path,
            &[
                &cron_prompt("check the build"),
                &assistant_text("a3", "checking"),
            ],
        );
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("turns event"));
        assert!(
            !turns.is_empty(),
            "a cron prompt (isMeta string, no turnCompanion) still surfaces"
        );
    }

    /// The other half of the rule: in a turn Claude Code started on its own,
    /// which only the overlay renders, the note stays with THAT turn. The
    /// episode is at its rotation threshold when the note lands, so a note
    /// still read as a turn boundary would re-base the episode right there and
    /// draw the rest of the reply as a separate card.
    #[test]
    fn an_image_resize_note_mid_autonomous_turn_stays_in_its_episode() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        let mut lines = vec![cron_prompt("check the screenshot")];
        for i in 0..MAX_EPISODE_MESSAGES {
            lines.push(assistant_text(&format!("a-{i}"), "chunk"));
        }
        lines.push(r#"{"type":"assistant","timestamp":"2026-07-07T03:49:04.000Z","uuid":"a-read","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_read","name":"Read","input":{"file_path":"/tmp/shot.png"}}]}}"#.to_string());
        lines.push(r#"{"type":"user","timestamp":"2026-07-07T03:49:05.000Z","uuid":"u-read","promptId":"p-cron","message":{"role":"user","content":[{"tool_use_id":"toolu_read","type":"tool_result","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}}]}]}}"#.to_string());
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        write_lines(&path, &refs);
        let (turns, ..) = unpack(tick_now(&mut ws, &ledger).expect("the autonomous turn surfaces"));
        let episode_of = |id: &str| id.rsplit_once('-').map(|(episode, _)| episode.to_string());
        let episode = episode_of(&turns[0].id);
        assert!(episode.is_some(), "overlay turn ids are bg-<base>-<index>");

        write_lines(
            &path,
            &[
                &image_resize_note("m1", "p-cron"),
                &assistant_text("a-reply", "the header is misaligned"),
            ],
        );
        let (turns, ..) =
            unpack(tick_now(&mut ws, &ledger).expect("the reply after the note surfaces"));
        let rendered = serde_json::to_string(&turns).unwrap();
        assert!(
            rendered.contains("the header is misaligned"),
            "what the turn writes after the note still renders in the overlay"
        );
        assert!(
            !rendered.contains("Multiply coordinates"),
            "the note itself is the model's to read, never drawn: {rendered}"
        );
        for turn in &turns {
            assert_eq!(
                episode_of(&turn.id),
                episode,
                "the note must not re-base the episode: {}",
                turn.id
            );
        }
    }

    #[test]
    fn growing_turn_reemits_with_same_id_and_partial_lines_carry() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(&path, &[&notification("t1", "completed")]);
        let _ = tick_now(&mut ws, &ledger); // settle-only event

        write_lines(&path, &[&assistant_text("a1", "step one")]);
        let (turns1, ..) = unpack(tick_now(&mut ws, &ledger).expect("first turn"));
        assert_eq!(turns1.len(), 1);
        let id1 = turns1[0].id.clone();

        // Append a PARTIAL line (no newline yet): nothing must surface.
        let more = assistant_text("a2", "step two");
        let (head, tail) = more.split_at(more.len() / 2);
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(head.as_bytes()).unwrap();
        }
        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "partial line must not parse"
        );

        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            f.write_all(tail.as_bytes()).unwrap();
            f.write_all(b"\n").unwrap();
        }
        let (turns2, ..) = unpack(tick_now(&mut ws, &ledger).expect("completed line surfaces"));
        // Same episode: a NEW assistant message is a NEW turn (bg-…-1); the
        // first turn's content didn't change so it is not re-emitted.
        assert_eq!(turns2.len(), 1);
        assert_ne!(turns2[0].id, id1);
        assert!(turns2[0].id.starts_with("bg-"));
    }

    /// One large append (a resume replaying hundreds of records of history in
    /// a single write) must be read in memory linear in its size (#885).
    /// Splitting `carry` one line at a time left every returned line holding a
    /// buffer as large as everything still unread when it was split, about
    /// bytes × lines / 2 in all: a 15 MB append took the app past 13 GB. The
    /// rest of the reader's contract is pinned alongside: complete lines only,
    /// a non-UTF-8 line skipped but counted, the partial tail kept for later.
    #[test]
    fn a_large_append_reads_in_memory_linear_in_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        let record = assistant_text("a-replay", &"x".repeat(7_000));
        write_lines(&path, &[record.as_str(); 300]);
        {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            f.write_all(b"\xff\xfe not utf-8\n").unwrap();
        }
        write_lines(&path, &[&record]);
        let (head, tail) = record.split_at(record.len() / 2);
        append_raw(&path, head);

        let lines = ws.read_new_lines(&path).unwrap();
        assert_eq!(lines.len(), 301, "every complete UTF-8 line, nothing else");
        assert!(lines.iter().all(|line| *line == record));
        let bytes: usize = lines.iter().map(String::len).sum();
        let held: usize = lines.iter().map(String::capacity).sum();
        assert!(
            held <= 2 * bytes,
            "the lines must hold about their own bytes: {held} held for {bytes}"
        );
        // The watermark covers every complete line, the skipped one included.
        // Only the partial tail stays, and not in a buffer sized to the batch.
        let file_len = std::fs::metadata(&path).unwrap().len();
        assert_eq!(ws.committed, file_len - head.len() as u64);
        assert_eq!(ws.carry, head.as_bytes());
        assert!(
            ws.carry.capacity() < bytes / 4,
            "carry kept {} bytes of capacity after the batch",
            ws.carry.capacity()
        );

        // The tail completes on a later append and reads as one line.
        append_raw(&path, &format!("{tail}\n"));
        assert_eq!(ws.read_new_lines(&path).unwrap(), vec![record.clone()]);
        assert!(ws.carry.is_empty());
        assert_eq!(ws.committed, std::fs::metadata(&path).unwrap().len());
    }

    /// A read that fails partway leaves what it did read in `carry`. The next
    /// call must return the complete lines among those bytes even when the
    /// file has not grown since, rather than hold them until another append.
    #[test]
    fn lines_a_failed_read_left_in_carry_surface_without_a_new_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        let record = assistant_text("a1", "kept");
        write_lines(&path, &[&record]);
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        // What a read that failed after reaching EOF leaves behind.
        ws.carry = std::fs::read(&path).unwrap();

        assert_eq!(ws.read_new_lines(&path).unwrap(), vec![record]);
        assert!(ws.carry.is_empty());
        assert_eq!(ws.committed, std::fs::metadata(&path).unwrap().len());
    }

    #[test]
    fn truncation_rebaselines_without_stale_turns() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&notification("t1", "completed")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);

        std::fs::write(&path, b"").unwrap();
        // Shrink triggers re-baseline; no panic, no stale content.
        let event = tick_now(&mut ws, &ledger);
        if let Some(e) = event {
            let (turns, _, settled, watermark) = unpack(e);
            assert!(turns.is_empty());
            assert!(settled.is_empty());
            assert_eq!(watermark, 0);
        }
        write_lines(&path, &[&assistant_text("a9", "after rewrite")]);
        // Post-truncation content is foreground by default (no initiator seen).
        assert!(tick_now(&mut ws, &ledger).is_none());
    }

    #[test]
    fn send_message_rearms_settled_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&agent_ack("agentX")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let _ = tick_now(&mut ws, &ledger);

        write_lines(&path, &[&notification("agentX", "completed")]);
        let (_, outstanding, ..) = unpack(tick_now(&mut ws, &ledger).unwrap());
        assert_eq!(outstanding, 0);

        let send = r#"{"type":"assistant","timestamp":"2026-07-07T03:52:00.000Z","uuid":"a-send","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_03","name":"SendMessage","input":{"to":"agentX","summary":"continue","message":"go on"}}]}}"#;
        write_lines(&path, &[send]);
        let (outstanding, tasks) = unpack_tasks(tick_now(&mut ws, &ledger).unwrap());
        assert_eq!(outstanding, 1, "resumed sub-agent re-arms the keep-alive");
        // The resume has no launch record of its own: the row keeps the
        // original launch's call and description.
        assert_eq!(tasks[0].task_id, "agentX");
        assert_eq!(tasks[0].tool_use_id.as_deref(), Some("toolu_01"));
        assert_eq!(tasks[0].description.as_deref(), Some("Run pnpm build"));
    }

    /// A page the built-in browser handed over, as codeg sends it with nothing
    /// typed: the page's block as an embedded resource, its screenshot after.
    fn page_prompt(uri: &str) -> Vec<crate::acp::types::PromptInputBlock> {
        use crate::acp::types::PromptInputBlock;
        vec![
            PromptInputBlock::Resource {
                uri: uri.to_string(),
                mime_type: Some("text/markdown".into()),
                text: Some("Captured from a web page in the built-in browser.".into()),
                blob: None,
            },
            PromptInputBlock::Image {
                data: "iVBORw0KGgo=".into(),
                mime_type: "image/png".into(),
                uri: None,
            },
        ]
    }

    /// The records Claude Code writes for [`page_prompt`], shaped after a real
    /// transcript: the address where the badge was, the picture, the block at
    /// the end — then the picture's own `isMeta` record, then the reply.
    fn page_prompt_records(uri: &str) -> Vec<String> {
        vec![
            format!(
                r#"{{"type":"user","timestamp":"2026-09-24T00:56:17.303Z","uuid":"u-page","promptId":"p-page","message":{{"role":"user","content":[{{"type":"text","text":"{uri}"}},{{"type":"image","source":{{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}}}},{{"type":"text","text":"\n<context ref=\"{uri}\">\nCaptured from a web page in the built-in browser.\n</context>"}}]}}}}"#
            ),
            r#"{"type":"user","timestamp":"2026-09-24T00:56:17.303Z","uuid":"u-meta","promptId":"p-page","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"[Image: source: /private/tmp/claude-501/shot.png]"}]}}"#
                .to_string(),
            assistant_text("a-page", "That is the Google doodle."),
        ]
    }

    /// Sent with nothing typed, a page has no text block to fingerprint. Its
    /// own turn then classified as out-of-turn, and the overlay drew the
    /// prompt and the reply a second time under the live copy.
    #[test]
    fn a_page_sent_with_nothing_typed_stays_a_foreground_turn() {
        let uri = "https://www.google.com/";
        let records = page_prompt_records(uri);
        let refs: Vec<&str> = records.iter().map(String::as_str).collect();

        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        ledger.record_prompt_blocks(&page_prompt(uri));
        write_lines(&path, &refs);
        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "the prompt codeg sent must not come back as an overlay turn"
        );

        // The same records with nothing recorded are what the watcher treats
        // as out-of-turn — which is what the fingerprint above prevents.
        let other = tempfile::tempdir().unwrap();
        let other_path = temp_session(&other);
        write_lines(&other_path, &[]);
        let empty = PromptLedger::shared();
        let mut unrecorded = WatchState::with_file_for_test("s2", other_path.clone());
        write_lines(&other_path, &refs);
        let (turns, ..) = unpack(tick_now(&mut unrecorded, &empty).expect("surfaces"));
        assert!(!turns.is_empty());
    }

    #[test]
    fn a_prompt_is_fingerprinted_by_the_first_text_the_adapter_writes() {
        use crate::acp::types::PromptInputBlock;
        let ledger = PromptLedger::shared();
        let initiator = |text: &str| TurnInitiatorText::Verbatim(text.to_string());

        // An attachment first: its link, the way `formatUriAsLink` writes it.
        ledger.record_prompt_blocks(&page_prompt("https://example.com/a?b=1"));
        assert!(ledger.consume_matching(&initiator(
            "https://example.com/a?b=1\n\n<context ref=\"https://example.com/a?b=1\">"
        )));
        ledger.record_prompt_blocks(&[PromptInputBlock::ResourceLink {
            uri: "file:///repo/src/app.ts".into(),
            name: "whatever the composer called it".into(),
            mime_type: None,
            description: None,
        }]);
        assert!(ledger.consume_matching(&initiator("[@app.ts](file:///repo/src/app.ts)")));

        // Typed text first is still the text, whatever follows it.
        let mut typed = vec![PromptInputBlock::Text {
            text: "  what is this ".into(),
        }];
        typed.extend(page_prompt("https://example.com/"));
        ledger.record_prompt_blocks(&typed);
        assert!(ledger.consume_matching(&initiator("what is this\nhttps://example.com/")));

        // Nothing the adapter writes as text leaves nothing to record: an
        // image, and a blob resource no adapter forwards.
        ledger.record_prompt_blocks(&[
            PromptInputBlock::Image {
                data: "iVBORw0KGgo=".into(),
                mime_type: "image/png".into(),
                uri: None,
            },
            PromptInputBlock::Resource {
                uri: "clipboard://bundle.zip-1".into(),
                mime_type: Some("application/zip".into()),
                text: None,
                blob: Some("UEsFBg==".into()),
            },
        ]);
        assert!(ledger.entries.lock().unwrap().is_empty());

        // A resource with neither field still travels as a text resource (an
        // empty one, see `map_prompt_blocks`), which writes its link.
        ledger.record_prompt_blocks(&[PromptInputBlock::Resource {
            uri: "clipboard://empty.txt-1".into(),
            mime_type: None,
            text: None,
            blob: None,
        }]);
        assert!(ledger.consume_matching(&initiator(
            "clipboard://empty.txt-1\n\n<context ref=\"clipboard://empty.txt-1\">\n\n</context>"
        )));
    }

    /// A PDF pasted into the composer, as codeg sends it: the embedded badge is
    /// dropped from the prose and the bytes ride as a blob resource after it.
    fn pdf_blob(uri: &str) -> crate::acp::types::PromptInputBlock {
        crate::acp::types::PromptInputBlock::Resource {
            uri: uri.to_string(),
            mime_type: Some("application/pdf".into()),
            text: None,
            blob: Some("JVBERi0xLjQK".into()),
        }
    }

    /// The record Claude Code 2.1.312 writes for a PDF sent with nothing typed
    /// through claude-agent-acp 0.99.0, from a real transcript: the link where
    /// the badge was, then the document block. 0.98.0 dropped the blob and
    /// wrote no user record at all.
    fn pdf_prompt_record(uri: &str) -> String {
        format!(
            r#"{{"type":"user","timestamp":"2026-10-29T02:10:00.000Z","uuid":"u-pdf","promptId":"p-pdf","message":{{"role":"user","content":[{{"type":"text","text":"{uri}"}},{{"type":"document","source":{{"type":"base64","media_type":"application/pdf","data":"JVBERi0xLjQK"}}}}]}}}}"#
        )
    }

    /// claude-agent-acp 0.99.0 (#1460) writes a forwarded blob's link into the
    /// record, so a PDF sent with nothing typed now opens its record with that
    /// link. Unrecorded, the turn read as out-of-turn and the overlay drew the
    /// prompt and the reply a second time.
    #[test]
    fn a_pdf_sent_with_nothing_typed_stays_a_foreground_turn() {
        let uri = "clipboard://report.pdf-1";
        let records = [
            pdf_prompt_record(uri),
            assistant_text("a-pdf", "It is a one-page PDF."),
        ];
        let refs: Vec<&str> = records.iter().map(String::as_str).collect();

        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        ledger.record_prompt_blocks(&[pdf_blob(uri)]);
        write_lines(&path, &refs);
        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "the prompt codeg sent must not come back as an overlay turn"
        );

        // The same records with nothing recorded are what the watcher treats
        // as out-of-turn, which is what the fingerprint prevents.
        let other = tempfile::tempdir().unwrap();
        let other_path = temp_session(&other);
        write_lines(&other_path, &[]);
        let empty = PromptLedger::shared();
        let mut unrecorded = WatchState::with_file_for_test("s2", other_path.clone());
        write_lines(&other_path, &refs);
        let (turns, ..) = unpack(tick_now(&mut unrecorded, &empty).expect("surfaces"));
        assert!(!turns.is_empty());
    }

    /// A prompt that opens with a blob is read both ways, so it is matched
    /// whichever adapter generation wrote the record, and only once.
    #[test]
    fn a_prompt_opening_with_a_blob_matches_either_adapter_generation() {
        use crate::acp::types::PromptInputBlock;
        let initiator = |text: &str| TurnInitiatorText::Verbatim(text.to_string());
        let uri = "clipboard://report.pdf-1";
        let blob_first = || {
            vec![
                pdf_blob(uri),
                PromptInputBlock::Text {
                    text: "what is in the attachment?".into(),
                },
            ]
        };

        // 0.99.0: the link, then the typed text (real record, joined).
        let ledger = PromptLedger::shared();
        ledger.record_prompt_blocks(&blob_first());
        assert!(ledger.consume_matching(&initiator(
            "clipboard://report.pdf-1\nwhat is in the attachment?"
        )));
        // One prompt, one match: the other reading went with the entry.
        assert!(!ledger.consume_matching(&initiator("what is in the attachment?")));

        // 0.98.0 dropped the blob, so its record opens with the typed text.
        let ledger = PromptLedger::shared();
        ledger.record_prompt_blocks(&blob_first());
        assert!(ledger.consume_matching(&initiator("what is in the attachment?")));
        assert!(ledger.entries.lock().unwrap().is_empty());

        // A blob 0.99.0 still drops does not open the record; the forwarded one
        // after it does.
        let ledger = PromptLedger::shared();
        let mut mixed = vec![PromptInputBlock::Resource {
            uri: "clipboard://bundle.zip-1".into(),
            mime_type: Some("application/zip".into()),
            text: None,
            blob: Some("UEsFBg==".into()),
        }];
        mixed.extend(blob_first());
        ledger.record_prompt_blocks(&mixed);
        assert!(ledger.consume_matching(&initiator(
            "clipboard://report.pdf-1\nwhat is in the attachment?"
        )));

        // Typed text first reads the same on both, and is recorded once.
        let ledger = PromptLedger::shared();
        ledger.record_prompt_blocks(&[
            PromptInputBlock::Text {
                text: "summarize it".into(),
            },
            pdf_blob(uri),
        ]);
        assert_eq!(
            ledger.entries.lock().unwrap()[0].fingerprints,
            vec!["summarize it".to_string()]
        );
    }

    /// `isSupportedBlobMimeType` in claude-agent-acp 0.99.0's
    /// `src/blob-resources.ts`.
    #[test]
    fn forwarded_blob_types_follow_claude_agent_acp() {
        for mime in [
            "application/pdf",
            "image/png",
            "image/jpeg",
            "image/jpg",
            "image/gif",
            "image/webp",
            "IMAGE/PNG",
            "text/plain",
            "text/csv; charset=iso-8859-1",
            " text/markdown ",
            "application/json",
            "application/xml",
            "application/javascript",
            "application/typescript",
            "application/x-yaml",
            "application/yaml",
            "application/toml",
            "application/x-sh",
            "application/sql",
            "application/graphql",
            "application/ld+json",
            "image/svg+xml",
            "\u{FEFF}application/pdf",
        ] {
            assert!(claude_forwards_blob_mime(Some(mime)), "{mime}");
        }
        for mime in [
            "application/zip",
            "application/octet-stream",
            "image/bmp",
            "image/heic",
            "audio/mpeg",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "",
            "  ",
            "; charset=utf-8",
        ] {
            assert!(!claude_forwards_blob_mime(Some(mime)), "{mime}");
        }
        assert!(!claude_forwards_blob_mime(None));
    }

    #[test]
    fn claude_links_follow_format_uri_as_link() {
        assert_eq!(claude_uri_link("https://a.test/x"), "https://a.test/x");
        assert_eq!(
            claude_uri_link("file:///repo/a b.ts"),
            "[@a b.ts](file:///repo/a b.ts)"
        );
        // A trailing slash leaves no last segment; the whole path names it.
        assert_eq!(claude_uri_link("file:///repo/dir/"), "[@/repo/dir/](file:///repo/dir/)");
        assert_eq!(
            claude_uri_link("zed://agent/thread/42"),
            "[@42](zed://agent/thread/42)"
        );
        assert_eq!(
            claude_uri_link("clipboard://notes.md-1"),
            "clipboard://notes.md-1"
        );
    }

    #[test]
    fn ledger_prefix_matches_and_consumes_once() {
        let ledger = PromptLedger::shared();
        ledger.record_text("deploy the app");
        assert!(ledger.consume_matching(&TurnInitiatorText::Verbatim(
            "deploy the app\n<system-hint>extra</system-hint>".into()
        )));
        assert!(
            !ledger.consume_matching(&TurnInitiatorText::Verbatim("deploy the app".into())),
            "an entry is consumed exactly once"
        );
    }

    #[test]
    fn initiator_classification_ground_rules() {
        // tool-result-only user record: continues the turn.
        let ack: serde_json::Value = serde_json::from_str(&agent_ack("x")).unwrap();
        assert!(turn_initiator_text(&ack).is_none());

        // task-notification string record: initiates (raw text, no ledger hit).
        let note: serde_json::Value =
            serde_json::from_str(&notification("x", "completed")).unwrap();
        assert!(turn_initiator_text(&note)
            .unwrap()
            .as_str()
            .starts_with("<task-notification>"));

        // cron prompt (isMeta + string): initiates with the prompt text.
        let cron: serde_json::Value = serde_json::from_str(&cron_prompt("check weather")).unwrap();
        assert_eq!(
            turn_initiator_text(&cron).as_ref().map(|text| text.as_str()),
            Some("check weather")
        );

        // `turnCompanion` records continue the running turn whatever their
        // shape. The Read tool's image-resize note and the query loop's
        // recovery nudges are all `isMeta` STRING records — the cron prompt's
        // shape — told apart by the mark alone (texts as CLI 2.1.293 writes
        // them).
        for content in [
            "[Image: original 2880x1800, displayed at 2000x1250. Multiply coordinates by 1.44 to map to original image.]",
            "Output token limit hit. Resume directly \u{2014} no apology, no recap of what you were doing. Pick up mid-thought if that is where the cut happened. Break remaining work into smaller pieces.",
            "[Your previous response had no visible output. Please continue and produce a user-visible response.]",
            "Your response above was cut off mid-stream. Resume directly from where it stops \u{2014} no apology, no recap. If none of it survived, answer the request from the start.",
        ] {
            let companion = serde_json::json!({
                "type": "user",
                "isMeta": true,
                "turnCompanion": true,
                "promptId": "p1",
                "message": {"role": "user", "content": content},
            });
            assert!(turn_initiator_text(&companion).is_none(), "{content}");
        }
        // Only the mark set to `true` counts.
        let unmarked = serde_json::json!({
            "type": "user",
            "isMeta": true,
            "turnCompanion": false,
            "message": {"role": "user", "content": "check weather"},
        });
        assert_eq!(
            turn_initiator_text(&unmarked),
            Some(TurnInitiatorText::Verbatim("check weather".into()))
        );

        // context-continuation summary: never a boundary.
        let cont = format!(
            r#"{{"type":"user","uuid":"u-cont","message":{{"role":"user","content":"{}..."}}}}"#,
            CONTEXT_CONTINUATION_PREFIX
        );
        let cont: serde_json::Value = serde_json::from_str(&cont).unwrap();
        assert!(turn_initiator_text(&cont).is_none());

        // slash command record matches via its display form.
        let cmd = r#"{"type":"user","uuid":"u-cmd","message":{"role":"user","content":"<command-name>/init</command-name><command-args>now</command-args>"}}"#;
        let cmd: serde_json::Value = serde_json::from_str(cmd).unwrap();
        assert_eq!(
            turn_initiator_text(&cmd),
            Some(TurnInitiatorText::ReconstructedSlashCommand(
                "/init now".into()
            ))
        );
    }

    /// The whole point of reading titles here: Claude Code's background
    /// summarizer writes `ai-title` AFTER the turn that triggered it has
    /// ended, and the ACP adapter only reads the name back at turn-end — so on
    /// a short session nothing ever publishes it. That tail is pure metadata:
    /// no turns, no settlements, no accounting change, so `tick` returns
    /// `None`. The title must still come out, which is why `run_watch` takes
    /// it independently of the activity event.
    #[test]
    fn a_title_only_tail_yields_no_activity_event_but_still_surfaces_the_title() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(&path, &[&ai_title("Find current vLLM stable release tag")]);

        assert!(
            tick_now(&mut ws, &ledger).is_none(),
            "a title record is not background ACTIVITY"
        );
        assert_eq!(
            ws.pending_title.take().as_deref(),
            Some("Find current vLLM stable release tag")
        );
    }

    /// Once taken, the same name must not be re-queued on every later tick —
    /// each publish walks the state write lock and a DB write.
    #[test]
    fn an_unchanged_title_is_queued_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(&path, &[&ai_title("Fix the login flow")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title.take().as_deref(), Some("Fix the login flow"));

        // Claude Code re-emits the record; the resolved name did not change.
        write_lines(&path, &[&ai_title("Fix the login flow")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title, None);

        // A genuinely new name is queued again.
        write_lines(&path, &[&ai_title("Fix the signup flow")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title.take().as_deref(), Some("Fix the signup flow"));
    }

    /// `reads_transcript` decides whether the adapter's held title may reach
    /// the row (`session_title::release_held_wire_title`): only while this
    /// watch has no transcript whose records title the session. A file it
    /// adopted counts; one that went away stops counting until the lookup
    /// finds a transcript again.
    #[test]
    fn reads_transcript_only_while_it_holds_a_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();

        assert!(!WatchState::new().reads_transcript(), "nothing located yet");
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        assert!(ws.reads_transcript());

        write_lines(&path, &[&ai_title("Fix the login flow")]);
        let _ = tick_now(&mut ws, &ledger);
        assert!(ws.reads_transcript());

        // The tick that finds the file gone drops it (and does not look it up
        // again before the next tick, so this test reads no real config dir).
        std::fs::remove_file(&path).unwrap();
        let _ = tick_now(&mut ws, &ledger);
        assert!(!ws.reads_transcript());
    }

    /// A transcript that exists but cannot be read titles nothing (the history
    /// parser cannot read it either), so it does not count as read and the
    /// held wire title stays the only title codeg has. The read is retried
    /// every tick, so the file counts again on the tick after it becomes
    /// readable, even when only its permissions changed (its length and mtime
    /// did not, so the stat gate alone would never read it again).
    #[cfg(unix)]
    #[test]
    fn a_transcript_that_cannot_be_read_is_not_read() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[&ai_title("Fix the login flow")]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&path).is_ok() {
            // Running as root: permissions do not stop the read.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            return;
        }
        let _ = tick_now(&mut ws, &ledger);
        assert!(!ws.reads_transcript(), "a failed read is not a read");
        let _ = tick_now(&mut ws, &ledger);
        assert!(!ws.reads_transcript(), "nor is a failed retry");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _ = tick_now(&mut ws, &ledger);
        assert!(ws.reads_transcript());
        assert_eq!(
            ws.pending_title.take().as_deref(),
            Some("Fix the login flow"),
            "the retry read the file"
        );
    }

    fn bound_claude_state() -> Arc<RwLock<SessionState>> {
        let mut st = SessionState::new(
            "conn-test".to_string(),
            AgentType::ClaudeCode,
            None,
            "win".to_string(),
            None,
        );
        st.conversation_id = Some(7);
        Arc::new(RwLock::new(st))
    }

    /// Titles published on this connection so far, oldest first.
    async fn published_titles(state: &Arc<RwLock<SessionState>>) -> Vec<String> {
        state
            .read()
            .await
            .recent_events_after(0)
            .unwrap_or_default()
            .iter()
            .filter_map(|e| match &e.payload {
                AcpEvent::NativeSessionTitle { title } => Some(title.clone()),
                _ => None,
            })
            .collect()
    }

    /// A wake ends the wait for the next poll at once: here only the wake can
    /// end an hour's wait inside the test's five seconds.
    #[tokio::test]
    async fn a_wake_ends_the_wait_for_the_next_poll() {
        let wake = tokio::sync::Notify::new();
        wake.notify_one();
        let waited = tokio::time::timeout(
            Duration::from_secs(5),
            wait_for_poll(Duration::from_secs(3600), &wake),
        )
        .await;
        assert!(waited.is_ok());
    }

    /// A tick looks for the transcript in the projects dir the watch was armed
    /// with — the one under the launch's `CLAUDE_CONFIG_DIR` — so a session
    /// whose config dir the agent's settings moved is still tailed (#948).
    #[test]
    fn a_tick_finds_the_transcript_in_the_projects_dir_it_is_given() {
        let projects = tempfile::tempdir().unwrap();
        let project = projects.path().join("-Users-test-proj");
        std::fs::create_dir_all(&project).unwrap();
        let transcript = project.join("s-relocated.jsonl");
        write_lines(&transcript, &[&ai_title("Relocated")]);

        let ledger = PromptLedger::shared();
        let mut ws = WatchState::new();
        ws.rearm("s-relocated".to_string(), epoch("2030-01-01T00:00:00Z"));
        let _ = ws.tick(
            &ledger,
            Path::new(NO_PROJECTS_DIR),
            "/tmp",
            "conn-test",
            false,
            false,
        );
        assert_eq!(ws.file, None, "nothing to find in a dir without it");

        let _ = ws.tick(&ledger, projects.path(), "/tmp", "conn-test", false, false);
        assert_eq!(ws.file.as_deref(), Some(transcript.as_path()));
    }

    /// The real watch loop settles a held wire title on the wake that holding
    /// it sends, not on its poll. The clock is paused and this test never
    /// sleeps, so the clock cannot auto-advance and the loop's poll delay
    /// never elapses: only the wake can make it poll. The session id is one
    /// `find_session_file_in` refuses before it lists any directory, so the
    /// loop finds no transcript (and this test reads no real config dir): the
    /// held title is the only one, and the loop publishes it.
    #[tokio::test(start_paused = true)]
    async fn the_watch_loop_settles_a_held_title_on_its_wake() {
        let state = bound_claude_state();
        state.write().await.external_id = Some("../no-transcript".into());
        let guard = spawn_if_claude(
            "conn-test",
            AgentType::ClaudeCode,
            Arc::clone(&state),
            EventEmitter::Noop,
            "/tmp".into(),
            PromptLedger::shared(),
            PathBuf::from(NO_PROJECTS_DIR),
        )
        .expect("a Claude connection gets a watcher");

        crate::acp::session_title::accept_wire_title(
            &state,
            &EventEmitter::Noop,
            AgentType::ClaudeCode,
            "Fix the login flow".into(),
        )
        .await;

        // Real time (`std::time::Instant`), which the paused clock does not
        // stop: a bound for a loop that never polls, not a latency budget.
        let deadline = Instant::now() + Duration::from_secs(30);
        while published_titles(&state).await.is_empty() {
            assert!(Instant::now() < deadline, "the loop never published it");
            tokio::task::yield_now().await;
        }
        assert_eq!(
            published_titles(&state).await,
            vec!["Fix the login flow".to_string()]
        );
        assert!(state.read().await.held_wire_title.is_none());
        drop(guard);
    }

    /// The adapter's title for an untitled session (its newest `last-prompt`
    /// record), held by the notification loop, never reaches the row while
    /// this watch reads the transcript; the transcript's own title does.
    #[tokio::test]
    async fn a_tick_that_reads_the_transcript_drops_the_held_wire_title() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());
        let state = bound_claude_state();
        state.write().await.held_wire_title = Some("now update the tests".into());

        let _ = tick_now(&mut ws, &ledger);
        publish_tick_titles(&mut ws, &state, &EventEmitter::Noop).await;
        assert!(published_titles(&state).await.is_empty());
        assert!(state.read().await.held_wire_title.is_none());

        write_lines(&path, &[&ai_title("Fix the login flow")]);
        let _ = tick_now(&mut ws, &ledger);
        publish_tick_titles(&mut ws, &state, &EventEmitter::Noop).await;
        assert_eq!(
            published_titles(&state).await,
            vec!["Fix the login flow".to_string()]
        );
    }

    /// With no transcript to read, the held wire title is the only one codeg
    /// gets, so the watch publishes it.
    #[tokio::test]
    async fn a_tick_without_a_transcript_publishes_the_held_wire_title() {
        let mut ws = WatchState::new();
        let state = bound_claude_state();
        state.write().await.held_wire_title = Some("Fix the login flow".into());

        publish_tick_titles(&mut ws, &state, &EventEmitter::Noop).await;

        assert_eq!(
            published_titles(&state).await,
            vec!["Fix the login flow".to_string()]
        );
        assert!(state.read().await.held_wire_title.is_none());
    }

    /// `customTitle ?? aiTitle` — Claude Code's own precedence, and the one
    /// `parsers::claude` applies over the whole file. A generated title
    /// arriving after the user named the session must not take the name back.
    #[test]
    fn a_user_set_title_outranks_a_later_generated_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(&path, &[&custom_title("auth-refactor")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title.take().as_deref(), Some("auth-refactor"));

        write_lines(&path, &[&ai_title("Concise AI Summary")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(
            ws.pending_title,
            None,
            "the generated title must not displace the user's own name"
        );
        assert_eq!(ws.resolved_title().as_deref(), Some("auth-refactor"));

        // A NEW user-set name still wins.
        write_lines(&path, &[&custom_title("auth-refactor-v2")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title.take().as_deref(), Some("auth-refactor-v2"));
    }

    /// Claude Code writes an empty `aiTitle` for trivial sessions. Publishing
    /// it would rename the conversation to nothing.
    #[test]
    fn a_blank_title_record_is_never_queued() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(&path, &[]);
        let ledger = PromptLedger::shared();
        let mut ws = WatchState::with_file_for_test("s1", path.clone());

        write_lines(&path, &[&ai_title("   ")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title, None);
        assert_eq!(ws.resolved_title(), None);
    }

    /// History before the arm baseline renders through the ordinary detail
    /// fetch, which resolves the title from the whole file. Re-publishing it
    /// from here would rename the conversation on every reconnect.
    #[test]
    fn a_title_in_pre_baseline_history_is_not_queued() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(
            &path,
            &[
                &user_prompt_array("u-old", "old prompt"),
                &ai_title("Old Session Name"),
            ],
        );

        let ledger = PromptLedger::shared();
        let mut ws = WatchState::new();
        // Arm with an epoch after the existing records, exactly as `run_watch`
        // does for a resumed session, and take the real baseline.
        ws.rearm("s1".to_string(), epoch("2030-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title, None);

        // A title written from here on IS this watch's to surface.
        write_lines(&path, &[&ai_title("New Session Name")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title.take().as_deref(), Some("New Session Name"));
    }

    /// `customTitle ?? aiTitle` is a WHOLE-FILE rule, but the two records are
    /// appended independently — `/rename` writes a lone `custom-title`, the
    /// summarizer a lone `ai-title`. A session renamed BEFORE this watch armed
    /// keeps its `custom-title` in the skipped history, so resolving over the
    /// tail alone would let the very next `ai-title` (the CLI re-emits it
    /// constantly) publish over the user's own name. The arm seeds the slots
    /// from history to close that.
    #[test]
    fn a_pre_baseline_user_title_outranks_a_generated_one_read_later() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(
            &path,
            &[
                &user_prompt_array("u-old", "old prompt"),
                &custom_title("auth-refactor"),
            ],
        );

        let ledger = PromptLedger::shared();
        let mut ws = WatchState::new();
        ws.rearm("s1".to_string(), epoch("2030-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());
        assert_eq!(
            ws.resolved_title().as_deref(),
            Some("auth-refactor"),
            "the arm must read the name the user already set"
        );
        assert_eq!(
            ws.pending_title, None,
            "seeding is not a publication — history rides the detail fetch"
        );

        // Only the GENERATED title lands in this watch's tail.
        write_lines(&path, &[&ai_title("Concise AI Summary")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(
            ws.pending_title, None,
            "a generated title must not take the name back from the user"
        );
        assert_eq!(ws.resolved_title().as_deref(), Some("auth-refactor"));

        // A new user-set name still publishes normally.
        write_lines(&path, &[&custom_title("auth-refactor-v2")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title.take().as_deref(), Some("auth-refactor-v2"));
    }

    /// The CLI re-emits the SAME `ai-title` record throughout a session (228
    /// identical copies in one observed transcript). On a resumed session the
    /// first one past the baseline is a repeat of what history — and therefore
    /// the detail fetch, and therefore the row — already holds, so seeding must
    /// swallow it rather than spend a lifecycle write on a no-op.
    #[test]
    fn a_generated_title_already_in_history_is_not_republished() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(
            &path,
            &[
                &user_prompt_array("u-old", "old prompt"),
                &ai_title("Old Session Name"),
            ],
        );

        let ledger = PromptLedger::shared();
        let mut ws = WatchState::new();
        ws.rearm("s1".to_string(), epoch("2030-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());

        write_lines(&path, &[&ai_title("Old Session Name")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(ws.pending_title, None);

        // A genuinely NEW generated name is still this watch's to surface.
        write_lines(&path, &[&ai_title("Renamed By The Summarizer")]);
        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(
            ws.pending_title.take().as_deref(),
            Some("Renamed By The Summarizer")
        );
    }

    /// A brand-new session baselines at offset 0 (its file is created after the
    /// spawn epoch), so there is no history to seed and the seed must be a
    /// no-op — the path this PR actually targets stays untouched.
    #[test]
    fn seeding_is_a_noop_for_a_fresh_session_whose_whole_file_is_ours() {
        let dir = tempfile::tempdir().unwrap();
        let path = temp_session(&dir);
        write_lines(
            &path,
            &[
                &user_prompt_array("u-new", "first prompt"),
                &ai_title("Find current vLLM stable release tag"),
            ],
        );

        let ledger = PromptLedger::shared();
        let mut ws = WatchState::new();
        ws.rearm("s1".to_string(), epoch("2020-01-01T00:00:00Z"));
        ws.adopt_file(path.clone());
        assert_eq!(ws.committed, 0, "the whole file belongs to this watch");
        assert_eq!(ws.resolved_title(), None, "nothing to seed from");

        let _ = tick_now(&mut ws, &ledger);
        assert_eq!(
            ws.pending_title.take().as_deref(),
            Some("Find current vLLM stable release tag")
        );
    }
}
