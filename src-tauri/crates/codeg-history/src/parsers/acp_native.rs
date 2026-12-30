//! History parser for agents that have **no codeg-side store parser**: custom
//! ACP agents.
//!
//! Every other parser in this module reverse-engineers one agent's private
//! session store. This one reads codeg's own ACP transcript
//! ([`crate::acp_transcript`]) — the raw `session/prompt` payloads and
//! `session/update` notifications the connection layer witnessed — and projects
//! them into [`MessageTurn`]s using nothing but ACP semantics.
//!
//! ## Divergence control
//!
//! The obvious risk with a second projection is that history renders
//! differently from the live stream. That is mitigated by reusing the very
//! helpers the live path uses — [`serialize_tool_call_content`],
//! [`synthesize_edit_input_from_diffs`], [`extract_tool_call_images`],
//! [`json_value_to_text`] from `acp::connection` — so tool calls, diffs and
//! images land in exactly the same shape the frontend already renders live.
//! What is deliberately NOT reproduced is the per-agent quirk handling in
//! `emit_conversation_update` (CodeBuddy sub-agent folding, Grok `use_tool`
//! unwrapping, codex sub-agent suppression …): custom agents get no quirk
//! handling anywhere, live or historical, so there is nothing to diverge from.
//!
//! ## Turn boundaries
//!
//! ACP has no "turn ended" notification — the stop reason is the *response* to
//! `session/prompt`. codeg records it as an explicit
//! [`EntryKind::TurnEnd`](crate::acp_transcript::EntryKind::TurnEnd) line, so
//! live-recorded transcripts have exact boundaries. Transcripts hydrated from a
//! `session/load` replay have no such line (the agent replays only
//! notifications), so there the boundary falls back to "a user message chunk
//! starts a new turn" — which is exactly how the replay is structured.
//!
//! What a live transcript holds between a turn end and the next prompt is work
//! the agent did on its own — a background job's follow-up, say. It projects
//! as an assistant turn of its own, starting at its first update; the one
//! exception is an update for a call an earlier turn started, which completes
//! that turn's card instead (see `apply_update`).
//!
//! A message codeg delivered into a running turn (a native steer) is recorded
//! as a prompt marked [`TranscriptEntry::steer`]. It splits the turn like a
//! prompt does, into the reply before it, the message, and the reply to it,
//! but the turn goes on to the same turn end.
//!
//! ## Items
//!
//! [`AgentParser::read_events`] hands the same projection to the shared
//! converter, one message per turn. The records carry ACP's own references,
//! and the item IDs use them: a tool call is `tool:<toolCallId>`, a text,
//! thought or image block is `m:<messageId>:<n>` when the agent sent a
//! `messageId` (`n` counts that message's blocks), a turn's plan card is
//! `plan:<turn>`, and anything else is keyed by its turn and position
//! (`p:acp-<n>:<block>`), each under the ACP session of the chain that
//! recorded it. See [`events_from_chain`].
//!
//! The end of this file also holds the small pieces the other parsers that
//! build turns rather than messages (`deepseek`, `antigravity`) or know how
//! their turns ended (`qoder`, `openclaw`) share with this one.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, TimeZone, Utc};
use agent_client_protocol::schema::v1::{SessionUpdate, ToolCallContent};
use codeg_protocol::agent::{
    AgentEvent, Failure, FailureClass, Item, ItemBody, ItemId, StopReason, TodoEntry, TodoStatus,
    TurnId,
};
use serde::Deserialize as _;

use crate::acp::connection::{
    compaction_card_meta, compaction_summary_patch, compaction_summary_text,
    extract_tool_call_images, json_value_to_text, serialize_tool_call_content,
    synthesize_edit_input_from_diffs,
};
use crate::acp::types::PromptInputBlock;
use crate::acp_transcript::{self, EntryKind, Transcript, TranscriptEntry};
use crate::history_events::{self, BlockCtx, ConvertHooks, ItemIdScheme, NativeIds, TurnCtx};
use codeg_protocol::models::agent::AgentType;
use crate::models::conversation::{ConversationDetail, ConversationSummary, SessionStats};
use crate::models::message::{
    ContentBlock, ImageData, MessageRole, MessageTurn, TurnRole, TurnUsage, UnifiedMessage,
};
use crate::parsers::{
    user_turn_block, user_turn_block_from_wire, AgentEnv, AgentParser, ParseError,
};

pub struct AcpNativeParser {
    agent_type: AgentType,
    root: PathBuf,
    trae_sessions: Option<PathBuf>,
}

impl AcpNativeParser {
    pub fn new(agent_type: AgentType) -> Self {
        Self::for_env(agent_type, &AgentEnv::inherited())
    }

    pub fn for_env(agent_type: AgentType, env: &AgentEnv) -> Self {
        Self {
            agent_type,
            root: codeg_base::paths::codeg_acp_transcripts_root(),
            trae_sessions: crate::acp::trae::uses_trae_rollouts(agent_type)
                .then(|| crate::acp::trae::resolve_trae_sessions_dir_for_env(env)),
        }
    }

    /// Root-injectable constructor for tests.
    pub fn new_in(agent_type: AgentType, root: PathBuf) -> Self {
        Self {
            agent_type,
            root,
            trae_sessions: None,
        }
    }

    #[cfg(test)]
    pub fn new_in_with_trae_sessions(
        agent_type: AgentType,
        root: PathBuf,
        trae_sessions: PathBuf,
    ) -> Self {
        Self {
            agent_type,
            root,
            trae_sessions: Some(trae_sessions),
        }
    }

    /// Directory name for this agent's transcripts: its ACP registry id.
    fn agent_dir(&self) -> &'static str {
        crate::acp::registry::registry_id_for(self.agent_type)
    }
}

impl AgentParser for AcpNativeParser {
    fn list_conversations(&self) -> Result<Vec<ConversationSummary>, ParseError> {
        let dir = self.agent_dir();
        // A transcript another one continues is a prefix of it, so listing both
        // would show one conversation twice.
        let superseded = acp_transcript::superseded_session_ids_in(&self.root, dir);
        let mut out = Vec::new();
        for session_id in acp_transcript::list_session_ids_in(&self.root, dir) {
            if superseded.contains(&session_id) {
                continue;
            }
            let transcript = acp_transcript::read_chain_in(&self.root, dir, &session_id);
            // A transcript's header is written when the ACP session opens,
            // which is BEFORE the user has said anything — opening a
            // conversation and closing it without sending leaves a
            // header-only file. Listing that would put an untitled, zero-turn
            // row in the conversation list, and it would be the only one
            // there: the database side deliberately creates no conversation
            // row until the first prompt.
            if transcript.is_empty() {
                continue;
            }
            out.push(self.summarize(&session_id, &transcript));
        }
        out.sort_by_key(|c| std::cmp::Reverse(c.started_at));
        Ok(out)
    }

    fn get_conversation(&self, conversation_id: &str) -> Result<ConversationDetail, ParseError> {
        let dir = self.agent_dir();
        // Reads the whole continuation chain: when the agent had forgotten the
        // session and codeg started a fresh one, the earlier turns still live
        // under the previous session id.
        let transcript = acp_transcript::read_chain_in(&self.root, dir, conversation_id);
        if transcript.header.is_none() && transcript.is_empty() {
            return Err(ParseError::ConversationNotFound(conversation_id.to_string()));
        }
        let mut turns = project_turns(&transcript.entries);
        let native_usage = self.trae_sessions.as_deref().and_then(|sessions| {
            // Every session of the chain spent tokens under its own id.
            let mut native_session_ids = vec![conversation_id.to_string()];
            native_session_ids.extend(acp_transcript::continuation_ancestors_in(
                &self.root,
                dir,
                conversation_id,
            ));
            super::trae_usage::enrich_turns(sessions, &native_session_ids, &mut turns)
        });
        let (used, size) = latest_context_window(&transcript.entries);
        let stats = session_stats(&turns);
        let stats = if stats
            .as_ref()
            .and_then(|stats| stats.total_usage.as_ref())
            .is_none()
        {
            session_stats_with_native_usage(stats, native_usage)
        } else {
            stats
        };
        let session_stats = crate::parsers::merge_context_window_stats(
            stats,
            used,
            size,
        );
        Ok(ConversationDetail {
            summary: self.summarize(conversation_id, &transcript),
            turns,
            session_stats,
            // Not a single-file byte-watermark store; the background-overlay
            // hand-off this field drives is Claude-only.
            transcript_watermark: None,
        })
    }

    /// The same chain [`Self::get_conversation`] reads, as items: one
    /// conversation, each item keyed by the ACP session that recorded it.
    fn read_events(
        &self,
        conversation_id: &str,
        segment: &str,
    ) -> Result<Vec<AgentEvent>, ParseError> {
        let chain = read_chain_sessions(&self.root, self.agent_dir(), conversation_id);
        if chain
            .iter()
            .all(|(_, transcript)| transcript.header.is_none() && transcript.is_empty())
        {
            return Err(ParseError::ConversationNotFound(conversation_id.to_string()));
        }
        let chain = chain
            .into_iter()
            .map(|(session, transcript)| (session, transcript.entries))
            .collect();
        Ok(events_from_chain(self.agent_type, segment, chain))
    }
}

impl AcpNativeParser {
    fn summarize(&self, session_id: &str, transcript: &Transcript) -> ConversationSummary {
        let started_at = transcript
            .header
            .as_ref()
            .map(|h| epoch_ms_to_utc(h.started_at_ms))
            .or_else(|| transcript.entries.first().map(|e| epoch_ms_to_utc(e.t)))
            .unwrap_or_else(Utc::now);
        let ended_at = transcript.entries.last().map(|e| epoch_ms_to_utc(e.t));
        let folder_path = transcript
            .header
            .as_ref()
            .map(|h| h.cwd.clone())
            .filter(|c| !c.is_empty());
        let folder_name = folder_path.as_deref().and_then(|p| {
            Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        });
        let user_turns = transcript
            .entries
            .iter()
            .filter(|e| e.k == EntryKind::Prompt)
            .count();
        ConversationSummary {
            id: session_id.to_string(),
            agent_type: self.agent_type,
            folder_path,
            folder_name,
            // The first prompt's text is the only title an ACP transcript can
            // honestly yield — ACP has no title channel, and codeg's DB-side
            // auto-title backfill takes it from here.
            title: first_prompt_title(&transcript.entries),
            started_at,
            ended_at,
            message_count: user_turns as u32,
            model: None,
            git_branch: None,
            parent_id: None,
            parent_tool_use_id: None,
            delegation_call_id: None,
        }
    }
}

fn epoch_ms_to_utc(ms: u64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms as i64).single().unwrap_or_else(Utc::now)
}

fn first_prompt_title(entries: &[TranscriptEntry]) -> Option<String> {
    let first = entries.iter().find(|e| e.k == EntryKind::Prompt)?;
    let text = prompt_text(&first.p);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(crate::parsers::truncate_str(trimmed, 80))
}

/// Concatenate the text of a recorded `session/prompt` content-block array.
///
/// Prose ONLY. An attachment-only prompt yields nothing here on purpose: this
/// string is the *authoritative* parsed title, and
/// `commands::conversations` writes it over any unlocked title the row
/// already has — including one the agent itself published over
/// `session_info_update`. Naming such a conversation after its attachment is
/// worth doing, but as a seed for a row that has no title at all; that lives
/// in `acp::manager`'s first-prompt seed (`attachment_names_from_prompt`).
fn prompt_text(payload: &serde_json::Value) -> String {
    payload
        .as_array()
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

/// Blocks for a user turn recorded from a `session/prompt` payload.
fn prompt_blocks(payload: &serde_json::Value) -> Vec<ContentBlock> {
    let Some(items) = payload.as_array() else {
        return Vec::new();
    };
    items.iter().filter_map(user_turn_block_from_wire).collect()
}

/// The replayed counterpart of [`crate::acp::types::prompt_block_from_wire`]:
/// a `session/load`
/// chunk arrives already deserialized, so it is converted straight across
/// rather than being serialized back to JSON only to be re-read. Consumes the
/// block, so an embedded image's base64 moves instead of being copied twice.
fn prompt_block_from_content(content: agent_client_protocol::schema::v1::ContentBlock) -> Option<PromptInputBlock> {
    use agent_client_protocol::schema::v1::{ContentBlock as Wire, EmbeddedResourceResource as Res};
    let non_empty = |s: String| (!s.is_empty()).then_some(s);
    match content {
        Wire::Text(t) => Some(PromptInputBlock::Text {
            text: non_empty(t.text)?,
        }),
        Wire::Image(i) => Some(PromptInputBlock::Image {
            data: non_empty(i.data)?,
            mime_type: i.mime_type,
            uri: i.uri.and_then(non_empty),
        }),
        Wire::ResourceLink(l) => {
            let uri = non_empty(l.uri)?;
            Some(PromptInputBlock::ResourceLink {
                name: non_empty(l.name).unwrap_or_else(|| uri.clone()),
                uri,
                mime_type: l.mime_type,
                description: l.description,
            })
        }
        Wire::Resource(r) => {
            let (uri, mime_type, text, blob) = match r.resource {
                Res::TextResourceContents(t) => (t.uri, t.mime_type, non_empty(t.text), None),
                Res::BlobResourceContents(b) => (b.uri, b.mime_type, None, non_empty(b.blob)),
                // A shape this build does not know: it has no uri to show and
                // no bytes this can render.
                _ => return None,
            };
            let is_image = mime_type.as_deref().is_some_and(|m| m.starts_with("image/"));
            if uri.is_empty() && !(is_image && blob.is_some()) {
                return None;
            }
            Some(PromptInputBlock::Resource {
                uri,
                mime_type,
                text,
                blob,
            })
        }
        // Audio, and any kind a newer schema adds: nothing to render.
        _ => None,
    }
}

/// Where tool calls are projected: a turn's blocks, plus the index of each
/// call's `ToolUse` and `ToolResult` among them.
struct ToolCards<'a> {
    blocks: &'a mut Vec<ContentBlock>,
    tool_use_index: &'a mut HashMap<String, usize>,
    tool_result_index: &'a mut HashMap<String, usize>,
}

/// Accumulated state of one assistant turn under construction.
#[derive(Default)]
struct PendingTurn {
    blocks: Vec<ContentBlock>,
    started_at_ms: u64,
    last_at_ms: u64,
    /// Index into `blocks` of each open tool call's `ToolUse`, so a later
    /// `tool_call_update` patches the same block instead of appending a
    /// duplicate.
    tool_use_index: HashMap<String, usize>,
    /// Index of each tool call's `ToolResult`, appended on first output.
    tool_result_index: HashMap<String, usize>,
    usage: Option<TurnUsage>,
    duration_ms: Option<u64>,
    model: Option<String>,
    has_content: bool,
    /// The ACP `messageId` of the chunk that opened each block, by block
    /// index, where the agent sent one ([`TurnFacts::message_ids`]).
    message_ids: HashMap<usize, String>,
    /// Opened between a turn end and the next prompt: work the agent did on
    /// its own ([`TurnFacts::unprompted`]).
    unprompted: bool,
}

impl PendingTurn {
    fn new(at_ms: u64) -> Self {
        Self {
            started_at_ms: at_ms,
            last_at_ms: at_ms,
            ..Default::default()
        }
    }

    /// Note `message_id` as the message that opened the block at `index`, if
    /// the chunk just applied opened one there rather than running on into the
    /// block before it.
    fn note_message_id(&mut self, index: usize, message_id: Option<String>) {
        if let Some(id) = message_id.filter(|_| self.blocks.len() > index) {
            self.message_ids.insert(index, id);
        }
    }

    /// This turn's tool-call cards, for [`upsert_tool_call`] to project into —
    /// which gives the turn content.
    fn tool_cards(&mut self) -> ToolCards<'_> {
        self.has_content = true;
        ToolCards {
            blocks: &mut self.blocks,
            tool_use_index: &mut self.tool_use_index,
            tool_result_index: &mut self.tool_result_index,
        }
    }

    /// Append text, coalescing with a trailing block of the same kind so a
    /// streamed reply becomes one paragraph rather than one block per chunk.
    fn push_text(&mut self, text: &str, thinking: bool) {
        if text.is_empty() {
            return;
        }
        self.has_content = true;
        match self.blocks.last_mut() {
            Some(ContentBlock::Text { text: existing }) if !thinking => {
                existing.push_str(text);
                return;
            }
            Some(ContentBlock::Thinking { text: existing }) if thinking => {
                existing.push_str(text);
                return;
            }
            _ => {}
        }
        self.blocks.push(if thinking {
            ContentBlock::Thinking {
                text: text.to_string(),
            }
        } else {
            ContentBlock::Text {
                text: text.to_string(),
            }
        });
    }
}

/// Whether a `session/update` carries anything this module reads back — the
/// **write-side** gate, called by `acp::connection` before a line is recorded.
///
/// ACP broadcasts far more than conversation content: `available_commands_update`
/// alone republishes the agent's whole slash-command catalog (tens of KB) every
/// time it changes. Recording what nothing ever reads inflates every later parse
/// of the file for no gain.
///
/// This is a whitelist, not a blacklist, so an unrecognized future variant
/// degrades to "not recorded" rather than to "silently bloats every transcript".
/// It MUST stay in step with the two consumers below —
/// [`apply_update`]'s match arms and [`latest_context_window`] — and
/// `recorded_updates_are_exactly_the_ones_the_projection_reads` fails the build
/// if it drifts from either.
pub fn is_recorded_update(update: &SessionUpdate) -> bool {
    matches!(
        update,
        SessionUpdate::UserMessageChunk(_)
            | SessionUpdate::AgentMessageChunk(_)
            | SessionUpdate::AgentThoughtChunk(_)
            | SessionUpdate::ToolCall(_)
            | SessionUpdate::ToolCallUpdate(_)
            | SessionUpdate::CompactionUpdate(_)
            | SessionUpdate::CompactionSummaryChunk(_)
            | SessionUpdate::Plan(_)
            | SessionUpdate::UsageUpdate(_)
    )
}

/// The context-window reading a transcript ends on: `(used, size)` from its
/// last recorded `usage_update`.
///
/// ACP's usage channel reports context **occupancy** (`used` of `size` tokens),
/// not the per-turn input/output counts `MessageTurn::usage` holds — so it
/// feeds the session footer's context-window trio, exactly like the built-in
/// parsers derive it from their own stores, and never a turn's token usage.
/// (A turn's usage comes only from its recorded prompt response, or from the
/// turn metrics recorded with what the ZCode bridge said; otherwise it stays
/// `None`. Inventing one from occupancy deltas would be a guess rendered as
/// fact.)
///
/// Matched on the raw payload rather than by deserializing: the answer is
/// almost always in the last few entries, and a string compare per entry costs
/// nothing next to building a `SessionUpdate`.
fn latest_context_window(entries: &[TranscriptEntry]) -> (Option<u64>, Option<u64>) {
    let found = entries.iter().rev().find(|e| {
        e.k == EntryKind::Update
            && e.p.get("sessionUpdate").and_then(|v| v.as_str()) == Some("usage_update")
    });
    let Some(entry) = found else {
        return (None, None);
    };
    let field = |name: &str| entry.p.get(name).and_then(|v| v.as_u64());
    // A window of zero is not a reading, it is an agent that reported nothing;
    // surfacing "0 tokens of 0" as a live gauge would be worse than silence.
    match field("size").filter(|s| *s > 0) {
        Some(size) => (field("used"), Some(size)),
        None => (None, None),
    }
}

/// What [`project`] knows about one of its turns beyond the turn itself, for
/// [`events_from_chain`].
#[derive(Default)]
struct TurnFacts {
    /// The ACP `messageId` of the chunk that opened a text, thought or image
    /// block, by the block's index in the turn. Chunks that run on into the
    /// block before them add nothing: the block keeps its first message's id.
    message_ids: HashMap<usize, String>,
    /// An assistant turn the agent ran on its own, between a turn end and the
    /// next prompt.
    unprompted: bool,
    /// On the last user turn of a prompted turn (its prompt, or the last steer
    /// delivered into it), or on the first part of a turn with no recorded
    /// prompt: the `stopReason` the turn's end recorded.
    stop_reason: Option<String>,
    /// A recorded turn end came right after this turn: what follows it was not
    /// a reply to it.
    closed: bool,
}

/// Recorded entries projected: the turns, and what the projection knows about
/// them, by index in `turns`.
struct Projection {
    turns: Vec<MessageTurn>,
    facts: HashMap<usize, TurnFacts>,
    /// On the items path: the index in `turns` where each session of the
    /// chain begins, oldest first.
    session_turns: Vec<usize>,
}

/// Project recorded transcript entries into turns.
pub fn project_turns(entries: &[TranscriptEntry]) -> Vec<MessageTurn> {
    project(entries, None).turns
}

/// [`project_turns`], with what it knows about each turn. `session_starts`
/// is `Some` on the items path ([`events_from_chain`]): the index in `entries`
/// where each session of the chain after the first begins (see [`ItemsPath`]).
fn project(entries: &[TranscriptEntry], session_starts: Option<&[usize]>) -> Projection {
    let mut turns: Vec<MessageTurn> = Vec::new();
    let mut facts: HashMap<usize, TurnFacts> = HashMap::new();
    let mut pending: Option<PendingTurn> = None;
    // True between a recorded outgoing prompt and the first agent output: the
    // agent's `user_message_chunk` echo of that same prompt must not become a
    // second user turn.
    let mut prompt_just_recorded = false;
    // Timestamp of the prompt that opened the current turn. An assistant turn's
    // span starts when codeg SENT the prompt, not when the first token arrived —
    // time-to-first-token is part of how long the agent took, and this matches
    // what `turn_timings` records for built-ins.
    let mut turn_start_hint: Option<u64> = None;
    // True when the last block of the open user turn is PROSE — text a
    // `user_message_chunk` streamed — so the next text chunk may be appended to
    // it. False after an attachment marker or an image, which are one block per
    // prompt block in the live projection and must stay that way here: gluing
    // the next chunk's prose onto `[uri](uri)` would render one run-on
    // paragraph where the live path renders two.
    let mut user_prose_open = false;
    // True from a recorded turn end to the next recorded prompt: the gap
    // between two prompted turns, where everything recorded is work the agent
    // did on its own. Never set in a replay, which has no turn ends.
    let mut between_turns = false;
    // Index in `turns` of the user turn of the prompt being answered: set by a
    // recorded prompt, kept across the messages delivered into its turn (a
    // steer), cleared at its turn end. Bounds how far back the turn end and a
    // tool call's update may reach (see `apply_update`). Never set in a replay.
    let mut prompt_start: Option<usize> = None;
    // True from a steer to the end of the turn it was delivered into: the part
    // under construction started at the steer, not at the turn's prompt.
    let mut steered = false;
    // `turns.len()` at the last recorded turn end: where the turn a turn end
    // with no recorded prompt closes begins.
    let mut last_end = 0usize;
    // Items path: where the current session's turns begin, and where each
    // session's do.
    let mut session_first_turn = 0usize;
    let mut session_turns = vec![0usize];
    let mut next_session = 0usize;
    let mut seq = 0usize;

    for (entry_index, entry) in entries.iter().enumerate() {
        if let Some(starts) = session_starts {
            // A session of its own: what the one before left open ends here.
            while starts.get(next_session) == Some(&entry_index) {
                next_session += 1;
                flush(&mut pending, &mut turns, &mut seq, &mut facts);
                session_first_turn = turns.len();
                session_turns.push(session_first_turn);
            }
        }
        match entry.k {
            EntryKind::Prompt => {
                between_turns = false;
                flush(&mut pending, &mut turns, &mut seq, &mut facts);
                // A steer is a user message of its own, so it splits the turn
                // like a prompt — the shape Claude Code's history draws, and
                // the live view's — but the turn goes on: same prompt, same
                // turn end.
                if entry.steer {
                    steered = true;
                } else {
                    steered = false;
                    prompt_start = Some(turns.len());
                }
                let blocks = prompt_blocks(&entry.p);
                turns.push(MessageTurn {
                    send_id: None,
                    extension_appended: Vec::new(),
                    id: format!("acp-{seq}"),
                    role: TurnRole::User,
                    blocks,
                    timestamp: epoch_ms_to_utc(entry.t),
                    usage: None,
                    duration_ms: None,
                    model: None,
                    completed_at: None,
                agent_message_id: None,
                });
                seq += 1;
                prompt_just_recorded = true;
                turn_start_hint = Some(entry.t);
                // A recorded prompt is a COMPLETE message, never a half-streamed
                // one, so nothing may be appended to its trailing block.
                user_prose_open = false;
            }
            EntryKind::SteerRejected => {}
            EntryKind::TurnEnd => {
                if let Some(p) = pending.as_mut() {
                    // After a steer, the part being closed started at the
                    // steer, while `durationMs` spans the whole turn from its
                    // prompt; the part's own span (`flush`) is the honest one.
                    apply_turn_end(p, &entry.p, !steered);
                    p.last_at_ms = entry.t;
                } else {
                    // Nothing came after the last user message of this turn —
                    // a steer, or one the agent relayed from another client
                    // (claude-agent-acp forwards Remote Control messages as
                    // `user_message_chunk`). The usage and model the turn end
                    // reports go on the part before it — never on a reply to an
                    // earlier prompt.
                    if let Some(last) = turns
                        .iter_mut()
                        .skip(prompt_start.unwrap_or(usize::MAX))
                        .rev()
                        .find(|turn| matches!(turn.role, TurnRole::Assistant))
                    {
                        let (model, usage) = turn_end_model_and_usage(&entry.p);
                        if model.is_some() {
                            last.model = model;
                        }
                        if usage.is_some() {
                            last.usage = usage;
                        }
                    }
                }
                // A paid attempt can finish without emitting any text or
                // tools. Keep its reported usage without inventing content,
                // and never attach an unprompted footer to an earlier turn.
                if pending.is_none()
                    && prompt_start.is_some()
                    && !turns.iter().skip(prompt_start.unwrap_or(usize::MAX))
                        .any(|turn| matches!(turn.role, TurnRole::Assistant))
                    && turn_end_model_and_usage(&entry.p).1.is_some()
                {
                    let mut turn = PendingTurn::new(turn_start_hint.unwrap_or(entry.t));
                    apply_turn_end(&mut turn, &entry.p, !steered);
                    turn.last_at_ms = entry.t;
                    pending = Some(turn);
                }
                let stop_reason = entry.p.get("stopReason").and_then(|v| v.as_str());
                flush(&mut pending, &mut turns, &mut seq, &mut facts);
                // The line the live view closed this turn with.
                if stop_reason == Some("max_tokens") {
                    let id = format!("acp-{seq}");
                    if let Some(line) =
                        super::truncated_reply_message(id.clone(), None, epoch_ms_to_utc(entry.t))
                    {
                        turns.push(super::turn_error_turn(id, line));
                        seq += 1;
                    }
                }
                // How the turn ended goes on the user turn that opened its last
                // part: the converter closes each turn a user message opens.
                // With no recorded prompt (a chain whose prompt an earlier
                // session holds), on the turn's first part instead.
                let start = prompt_start.unwrap_or(last_end);
                let closes = (start..turns.len())
                    .rev()
                    .find(|index| matches!(turns[*index].role, TurnRole::User))
                    .or_else(|| (start < turns.len()).then_some(start));
                if let (Some(index), Some(reason)) = (closes, stop_reason) {
                    facts.entry(index).or_default().stop_reason = Some(reason.to_string());
                }
                if let Some(last) = turns.len().checked_sub(1) {
                    facts.entry(last).or_default().closed = true;
                }
                last_end = turns.len();
                prompt_just_recorded = false;
                turn_start_hint = None;
                user_prose_open = false;
                between_turns = true;
                steered = false;
                prompt_start = None;
            }
            EntryKind::Update => {
                // Deserialized from a BORROWED `&Value`, not a cloned one: this
                // runs once per recorded chunk, and a long conversation records
                // tens of thousands, so cloning each payload only to drop it a
                // line later was a measurable share of the whole read.
                let Ok(update) = SessionUpdate::deserialize(&entry.p) else {
                    // A transcript written by a newer schema than this build
                    // understands. The raw line stays on disk (it is the ACP
                    // wire format, not an internal type), so a later build can
                    // still read it; skipping is the honest degradation.
                    tracing::debug!(target: "codeg_lib::parsers::acp_native", "[acp-native] skipping unparsable session update");
                    continue;
                };
                apply_update(
                    update,
                    entry.t,
                    between_turns,
                    prompt_start,
                    session_starts.map(|_| ItemsPath {
                        session_first_turn,
                        closed_turns: last_end,
                    }),
                    &mut pending,
                    &mut turns,
                    &mut facts,
                    &mut seq,
                    &mut prompt_just_recorded,
                    &mut turn_start_hint,
                    &mut user_prose_open,
                );
            }
        }
    }
    flush(&mut pending, &mut turns, &mut seq, &mut facts);
    Projection {
        turns,
        facts,
        session_turns,
    }
}

/// How [`apply_update`] reads an update on the items path
/// ([`events_from_chain`]), where one call is one item and one message one
/// turn's opener.
#[derive(Clone, Copy)]
struct ItemsPath {
    /// Where the current session's turns begin. An update goes back to the
    /// card any closed turn of its session drew, also where the live view
    /// draws a second card for it (inside a later turn, or in a replay); a
    /// card of an earlier session is another session's call.
    session_first_turn: usize,
    /// Turns before this index are closed (a turn end came after them): a
    /// user chunk never joins one, it is a message of its own (one relayed
    /// from another client).
    closed_turns: usize,
}

fn flush(
    pending: &mut Option<PendingTurn>,
    turns: &mut Vec<MessageTurn>,
    seq: &mut usize,
    facts: &mut HashMap<usize, TurnFacts>,
) {
    let Some(p) = pending.take() else { return };
    if !p.has_content && p.usage.is_none() {
        return;
    }
    if p.unprompted || !p.message_ids.is_empty() {
        let turn = facts.entry(turns.len()).or_default();
        turn.unprompted = p.unprompted;
        turn.message_ids = p.message_ids;
    }
    turns.push(MessageTurn {
        send_id: None,
        extension_appended: Vec::new(),
        id: format!("acp-{seq}"),
        role: TurnRole::Assistant,
        blocks: p.blocks,
        timestamp: epoch_ms_to_utc(p.started_at_ms),
        usage: p.usage,
        duration_ms: p
            .duration_ms
            .or_else(|| p.last_at_ms.checked_sub(p.started_at_ms)),
        model: p.model,
        completed_at: Some(epoch_ms_to_utc(p.last_at_ms)),
    agent_message_id: None,
    });
    *seq += 1;
}

/// Close the open part of a turn with what its turn end reports. `whole_turn`
/// is false when the part started at a steer rather than at the turn's prompt:
/// the recorded duration then spans more than this part and is left out.
fn apply_turn_end(pending: &mut PendingTurn, payload: &serde_json::Value, whole_turn: bool) {
    if whole_turn {
        if let Some(ms) = payload.get("durationMs").and_then(|v| v.as_u64()) {
            pending.duration_ms = Some(ms);
        }
    }
    let (model, usage) = turn_end_model_and_usage(payload);
    if model.is_some() {
        pending.model = model;
    }
    if usage.is_some() {
        pending.usage = usage;
    }
}

/// The model and the usage a turn end reports, when it reports them.
fn turn_end_model_and_usage(payload: &serde_json::Value) -> (Option<String>, Option<TurnUsage>) {
    let model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .filter(|model| !model.is_empty())
        .map(str::to_string);
    let usage = payload.get("usage").and_then(parse_usage);
    (model, usage)
}

/// Read an ACP usage object. Field names follow `unstable_end_turn_token_usage`
/// shape, with snake_case accepted as well since agents differ.
fn parse_usage(value: &serde_json::Value) -> Option<TurnUsage> {
    let get = |keys: &[&str]| -> u64 {
        keys.iter()
            .find_map(|key| value.get(*key))
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
    };
    let input = get(&["inputTokens", "input_tokens"]);
    let output = get(&["outputTokens", "output_tokens"]);
    // ACP usage is cache-exclusive. Accept its canonical cache names first,
    // retaining the older spellings for transcripts already on disk. Aliases
    // name the same bucket; adding them would double-count a cache hit.
    let cache_create = get(&[
        "cachedWriteTokens",
        "cacheCreationInputTokens",
        "cache_creation_input_tokens",
    ]);
    let cache_read = get(&[
        "cachedReadTokens",
        "cacheReadInputTokens",
        "cache_read_input_tokens",
    ]);
    if input == 0 && output == 0 && cache_create == 0 && cache_read == 0 {
        return None;
    }
    Some(TurnUsage {
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: cache_create,
        cache_read_input_tokens: cache_read,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_update(
    update: SessionUpdate,
    at_ms: u64,
    between_turns: bool,
    prompt_start: Option<usize>,
    items: Option<ItemsPath>,
    pending: &mut Option<PendingTurn>,
    turns: &mut Vec<MessageTurn>,
    facts: &mut HashMap<usize, TurnFacts>,
    seq: &mut usize,
    prompt_just_recorded: &mut bool,
    turn_start_hint: &mut Option<u64>,
    user_prose_open: &mut bool,
) {
    // Opening a turn consumes the prompt's timestamp, so the turn's span covers
    // time-to-first-token; without a recorded prompt (replay) it starts here.
    macro_rules! open_turn {
        () => {
            pending.get_or_insert_with(|| PendingTurn {
                unprompted: between_turns,
                ..PendingTurn::new(turn_start_hint.take().unwrap_or(at_ms))
            })
        };
    }
    match update {
        SessionUpdate::UserMessageChunk(chunk) => {
            // Honor explicit ACP scrollback-suppression metadata (used by
            // agents such as Grok for injected reminders) before flushing the
            // open assistant turn, so hidden chunks neither create fake user
            // bubbles nor split an ongoing reply.
            if chunk
                .meta
                .as_ref()
                .and_then(|meta| meta.get("hideFromScrollback"))
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                return;
            }
            // Live path: codeg already recorded the outgoing prompt, so the
            // agent's echo is a duplicate. Replay path: there is no recorded
            // prompt, so this IS the user turn and it also ends the previous
            // assistant turn.
            if *prompt_just_recorded {
                return;
            }
            let message_id = chunk.message_id.as_ref().map(ToString::to_string);
            let Some(input) = prompt_block_from_content(chunk.content) else {
                return;
            };
            // Resource/image chunks append in order to the same user turn;
            // incoming text chunks retain the existing text-coalescing behavior,
            // but only onto prose — an attachment marker is one block per prompt
            // block in the live projection, and appending to it would glue the
            // next sentence onto the end of a markdown link.
            let is_text = matches!(input, PromptInputBlock::Text { .. });
            let block = user_turn_block(&input);
            let coalesce = is_text && *user_prose_open;
            flush(pending, turns, seq, facts);
            *turn_start_hint = Some(at_ms);
            let last_index = turns.len().saturating_sub(1);
            let closed = items.is_some_and(|items| last_index < items.closed_turns);
            match turns.last_mut() {
                // Consecutive replay chunks belong to one user message.
                Some(last) if matches!(last.role, TurnRole::User) && !closed => {
                    if let (
                        true,
                        Some(ContentBlock::Text { text: existing }),
                        ContentBlock::Text { text },
                    ) = (coalesce, last.blocks.last_mut(), &block)
                    {
                        existing.push_str(text);
                    } else {
                        if let Some(id) = message_id {
                            facts
                                .entry(last_index)
                                .or_default()
                                .message_ids
                                .insert(last.blocks.len(), id);
                        }
                        last.blocks.push(block);
                    }
                }
                _ => {
                    if let Some(id) = message_id {
                        facts
                            .entry(turns.len())
                            .or_default()
                            .message_ids
                            .insert(0, id);
                    }
                    turns.push(MessageTurn {
                        send_id: None,
                        extension_appended: Vec::new(),
                        id: format!("acp-{seq}"),
                        role: TurnRole::User,
                        blocks: vec![block],
                        timestamp: epoch_ms_to_utc(at_ms),
                        usage: None,
                        duration_ms: None,
                        model: None,
                        completed_at: None,
                        agent_message_id: None,
                    });
                    *seq += 1;
                }
            }
            *user_prose_open = is_text;
        }
        SessionUpdate::AgentMessageChunk(chunk) => {
            *prompt_just_recorded = false;
            let p = open_turn!();
            p.last_at_ms = at_ms;
            let before = p.blocks.len();
            match &chunk.content {
                agent_client_protocol::schema::v1::ContentBlock::Image(image) => {
                    p.has_content = true;
                    p.blocks.push(ContentBlock::Image {
                        data: image.data.clone(),
                        mime_type: image.mime_type.clone(),
                        uri: image.uri.clone(),
                    });
                }
                other => {
                    let text = content_block_text(other);
                    p.push_text(&text, false);
                }
            }
            p.note_message_id(before, chunk.message_id.as_ref().map(ToString::to_string));
        }
        SessionUpdate::AgentThoughtChunk(chunk) => {
            *prompt_just_recorded = false;
            let p = open_turn!();
            p.last_at_ms = at_ms;
            let before = p.blocks.len();
            let text = content_block_text(&chunk.content);
            p.push_text(&text, true);
            p.note_message_id(before, chunk.message_id.as_ref().map(ToString::to_string));
        }
        SessionUpdate::ToolCall(tc) => {
            *prompt_just_recorded = false;
            let p = open_turn!();
            p.last_at_ms = at_ms;
            let id = tc.tool_call_id.to_string();
            let status = format!("{:?}", tc.status).to_lowercase();
            upsert_tool_call(
                p.tool_cards(),
                &id,
                Some(tc.title.clone()),
                tc.raw_input.as_ref(),
                &tc.content,
                tc.raw_output.as_ref(),
                Some(status.as_str()),
                tc.meta.clone().map(serde_json::Value::Object),
            );
        }
        update @ (SessionUpdate::ToolCallUpdate(_)
        | SessionUpdate::CompactionUpdate(_)
        | SessionUpdate::CompactionSummaryChunk(_)) => {
            let id = match &update {
                SessionUpdate::ToolCallUpdate(call) => call.tool_call_id.to_string(),
                SessionUpdate::CompactionUpdate(compaction) => compaction.compaction_id.to_string(),
                SessionUpdate::CompactionSummaryChunk(chunk) => chunk.compaction_id.to_string(),
                _ => return,
            };
            // An update for a call the open part of the turn did not start can
            // still belong to a card already drawn:
            //
            // * Between turns, a call an EARLIER turn started, finishing after
            //   that turn ended (a command that went to the background, say).
            //   Its card is in the turn that opened it, and the live view draws
            //   nothing for the update itself, so it completes that card rather
            //   than opening a turn with a second card for the same call.
            // * Inside a turn, a call this prompt's turn started before a
            //   message split it — a steer, or a user chunk echoed mid-turn: a
            //   command the steer sent to the background reporting back, or a
            //   streamed call the steer cut off failing at the turn's end. The
            //   live view keeps one card per call across such a split and
            //   updates it in place, so the update goes back to that card.
            //
            // Inside a turn the search never reaches past the prompt that
            // opened it: the live view draws an update from an earlier turn's
            // call as a card of the running turn, so there it stays one. Items
            // reach back to any closed turn of the session ([`ItemsPath`]).
            let held_by_open_turn = pending
                .as_ref()
                .is_some_and(|p| p.tool_use_index.contains_key(&id));
            let reach = match items {
                Some(items) => Some(items.session_first_turn),
                None if between_turns => Some(0),
                None => prompt_start,
            };
            if let Some(reach) = reach.filter(|_| !held_by_open_turn) {
                let closed = turns
                    .iter_mut()
                    .skip(reach)
                    .rev()
                    .find_map(|turn| closed_tool_card(turn, &id).map(|slots| (turn, slots)));
                if let Some((turn, (mut uses, mut results))) = closed {
                    patch_card(
                        ToolCards {
                            blocks: &mut turn.blocks,
                            tool_use_index: &mut uses,
                            tool_result_index: &mut results,
                        },
                        &id,
                        &update,
                    );
                    return;
                }
            }
            *prompt_just_recorded = false;
            let p = open_turn!();
            p.last_at_ms = at_ms;
            patch_card(p.tool_cards(), &id, &update);
        }
        SessionUpdate::Plan(plan) => {
            *prompt_just_recorded = false;
            let p = open_turn!();
            p.last_at_ms = at_ms;
            upsert_plan(p, &plan);
        }
        // Nothing else describes a TURN. `usage_update` does reach the
        // projection, but through [`latest_context_window`] — it reports the
        // session's context occupancy, not this turn's tokens. The rest
        // (slash-command catalogs, mode switches, config echoes) is refused at
        // record time by [`is_recorded_update`] and survives only in
        // transcripts written before that filter existed.
        _ => {}
    }
}

/// Text of an ACP content block. Non-text blocks that still carry a textual
/// projection (resource links, embedded text resources) degrade to it.
fn content_block_text(block: &agent_client_protocol::schema::v1::ContentBlock) -> String {
    match block {
        agent_client_protocol::schema::v1::ContentBlock::Text(t) => t.text.clone(),
        agent_client_protocol::schema::v1::ContentBlock::ResourceLink(link) => link.uri.clone(),
        agent_client_protocol::schema::v1::ContentBlock::Resource(res) => match &res.resource {
            agent_client_protocol::schema::v1::EmbeddedResourceResource::TextResourceContents(t) => t.text.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// Where `id`'s card sits in a turn that is already closed, as the index maps
/// [`upsert_tool_call`] patches through — `None` when the turn has no card for
/// it. A closed turn keeps no index of its own, and only an update for a call
/// the open part did not start ever asks, so the turn's blocks are searched
/// instead.
fn closed_tool_card(
    turn: &MessageTurn,
    id: &str,
) -> Option<(HashMap<String, usize>, HashMap<String, usize>)> {
    let mut uses = HashMap::new();
    let mut results = HashMap::new();
    for (index, block) in turn.blocks.iter().enumerate() {
        match block {
            ContentBlock::ToolUse {
                tool_use_id: Some(use_id),
                ..
            } if use_id == id => {
                uses.insert(id.to_string(), index);
            }
            ContentBlock::ToolResult {
                tool_use_id: Some(result_id),
                ..
            } if result_id == id => {
                results.insert(id.to_string(), index);
            }
            _ => {}
        }
    }
    (!uses.is_empty()).then_some((uses, results))
}

/// Apply an update of a call, or of a compaction, to its card.
fn patch_card(cards: ToolCards<'_>, id: &str, update: &SessionUpdate) {
    match update {
        SessionUpdate::ToolCallUpdate(call) => {
            let status = call.fields.status.map(|s| format!("{s:?}").to_lowercase());
            upsert_tool_call(
                cards,
                id,
                call.fields.title.clone(),
                call.fields.raw_input.as_ref(),
                call.fields.content.as_deref().unwrap_or(&[]),
                call.fields.raw_output.as_ref(),
                status.as_deref(),
                call.meta.clone().map(serde_json::Value::Object),
            );
        }
        SessionUpdate::CompactionUpdate(compaction) => {
            let frame = serde_json::to_value(compaction).unwrap_or_default();
            upsert_compaction(cards, id, &frame);
        }
        SessionUpdate::CompactionSummaryChunk(chunk) => {
            let content = serde_json::to_value(&chunk.content).unwrap_or_default();
            append_compaction_summary(cards, id, compaction_summary_text(Some(&content)));
        }
        _ => {}
    }
}

/// The name every parser gives a compaction's `ToolUse`; the card itself is
/// known by its `_meta`.
const COMPACTION_TOOL_NAME: &str = "context_compaction";

/// The card of an ACP `compaction_update`, as the live connection draws it: a
/// call whose output is the summary the agent kept.
fn upsert_compaction(cards: ToolCards<'_>, id: &str, frame: &serde_json::Value) {
    let ToolCards {
        blocks,
        tool_use_index,
        tool_result_index,
    } = cards;
    let status = frame.get("status").and_then(|status| status.as_str());
    let summary = compaction_summary_patch(frame).map(serde_json::Value::String);
    upsert_tool_call(
        ToolCards {
            blocks: &mut *blocks,
            tool_use_index: &mut *tool_use_index,
            tool_result_index: &mut *tool_result_index,
        },
        id,
        Some(COMPACTION_TOOL_NAME.to_string()),
        None,
        &[],
        summary.as_ref(),
        status,
        Some(serde_json::Value::Object(compaction_card_meta(frame))),
    );
    // Its status is on the call, as live: a result alone cannot say cancelled.
    if let Some(ContentBlock::ToolUse { status: known, .. }) =
        tool_use_index.get(id).and_then(|index| blocks.get_mut(*index))
    {
        if status.is_some() {
            *known = status.map(str::to_string);
        }
    }
    // Over without a summary: the pair says so, as in every other parser.
    let over = matches!(status, Some("completed" | "failed" | "cancelled"));
    if over && !tool_result_index.contains_key(id) {
        tool_result_index.insert(id.to_string(), blocks.len());
        blocks.push(compaction_result(id, None));
    }
}

/// A `compaction_summary_chunk`: one more piece of the summary.
fn append_compaction_summary(cards: ToolCards<'_>, id: &str, text: Option<String>) {
    if !cards.tool_use_index.contains_key(id) {
        let reborrowed = ToolCards {
            blocks: &mut *cards.blocks,
            tool_use_index: &mut *cards.tool_use_index,
            tool_result_index: &mut *cards.tool_result_index,
        };
        upsert_compaction(reborrowed, id, &serde_json::json!({"status": "in_progress"}));
    }
    let Some(text) = text else { return };
    let result = cards.tool_result_index.get(id).copied();
    if let Some(ContentBlock::ToolResult { output_preview, .. }) =
        result.and_then(|index| cards.blocks.get_mut(index))
    {
        output_preview.get_or_insert_with(String::new).push_str(&text);
        return;
    }
    cards.tool_result_index.insert(id.to_string(), cards.blocks.len());
    cards.blocks.push(compaction_result(id, Some(text)));
}

fn compaction_result(id: &str, summary: Option<String>) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: Some(id.to_string()),
        output_preview: summary,
        is_error: false,
        agent_stats: None,
        images: Vec::new(),
        exit_code: None,
    }
}

/// Insert or patch one tool call's `ToolUse` / `ToolResult` pair.
///
/// Uses the same input/output/image projection as the live path so a tool call
/// looks identical whether it is streaming or reloaded from disk.
#[allow(clippy::too_many_arguments)]
fn upsert_tool_call(
    cards: ToolCards<'_>,
    id: &str,
    title: Option<String>,
    raw_input: Option<&serde_json::Value>,
    content: &[ToolCallContent],
    raw_output: Option<&serde_json::Value>,
    status: Option<&str>,
    meta: Option<serde_json::Value>,
) {
    let ToolCards {
        blocks,
        tool_use_index,
        tool_result_index,
    } = cards;
    let own_input = json_value_to_text(&raw_input.cloned()).filter(|t| !t.trim().is_empty());
    let synthesized_edit = if own_input.is_none() {
        synthesize_edit_input_from_diffs(content)
    } else {
        None
    };
    let input_preview = synthesized_edit.clone().or(own_input);
    let output = serialize_tool_call_content(content, synthesized_edit.is_none())
        .or_else(|| json_value_to_text(&raw_output.cloned()));
    let images: Vec<ImageData> = extract_tool_call_images(content)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let is_error = status == Some("failed");

    match tool_use_index.get(id).copied() {
        Some(idx) => {
            if let Some(ContentBlock::ToolUse {
                tool_name,
                input_preview: existing_input,
                meta: existing_meta,
                ..
            }) = blocks.get_mut(idx)
            {
                if let Some(t) = title.filter(|t| !t.is_empty()) {
                    *tool_name = t;
                }
                if input_preview.is_some() {
                    *existing_input = input_preview;
                }
                if meta.is_some() {
                    *existing_meta = meta;
                }
            }
        }
        None => {
            tool_use_index.insert(id.to_string(), blocks.len());
            blocks.push(ContentBlock::ToolUse {
                tool_use_id: Some(id.to_string()),
                // ACP has no tool *name* channel — `title` is what the agent
                // chose to display, and it is what the frontend classifier
                // falls back to for built-ins too.
                tool_name: title.unwrap_or_else(|| "tool".to_string()),
                input_preview,
                status: None,
                meta,
            });
        }
    }

    // A result block appears only once the call produced output (or failed);
    // a pending call with no content yet renders as a running tool card.
    if output.is_none() && images.is_empty() && !is_error {
        return;
    }
    match tool_result_index.get(id).copied() {
        Some(idx) => {
            if let Some(ContentBlock::ToolResult {
                output_preview,
                is_error: existing_error,
                images: existing_images,
                ..
            }) = blocks.get_mut(idx)
            {
                if output.is_some() {
                    *output_preview = output;
                }
                *existing_error = is_error;
                if !images.is_empty() {
                    *existing_images = images;
                }
            }
        }
        None => {
            tool_result_index.insert(id.to_string(), blocks.len());
            blocks.push(ContentBlock::ToolResult {
                tool_use_id: Some(id.to_string()),
                output_preview: output,
                is_error,
                agent_stats: None,
                images,
                exit_code: None,
            });
        }
    }
}

/// The tool-call id of a turn's synthetic plan card ([`upsert_plan`]).
const PLAN_ID: &str = "acp-plan";

/// ACP plans are cumulative snapshots: each `plan` update replaces the previous
/// one. Model that as a single synthetic `TodoWrite` tool call whose input the
/// frontend already renders as a plan card.
fn upsert_plan(pending: &mut PendingTurn, plan: &agent_client_protocol::schema::v1::Plan) {
    let todos: Vec<serde_json::Value> = plan
        .entries
        .iter()
        .map(|e| {
            serde_json::json!({
                "content": e.content,
                "status": format!("{:?}", e.status).to_lowercase(),
                "priority": format!("{:?}", e.priority).to_lowercase(),
            })
        })
        .collect();
    let input = serde_json::json!({ "todos": todos }).to_string();
    pending.has_content = true;
    match pending.tool_use_index.get(PLAN_ID).copied() {
        Some(idx) => {
            if let Some(ContentBlock::ToolUse { input_preview, .. }) = pending.blocks.get_mut(idx) {
                *input_preview = Some(input);
            }
        }
        None => {
            pending
                .tool_use_index
                .insert(PLAN_ID.to_string(), pending.blocks.len());
            pending.blocks.push(ContentBlock::ToolUse {
                tool_use_id: Some(PLAN_ID.to_string()),
                tool_name: "TodoWrite".to_string(),
                input_preview: Some(input),
                status: None,
                meta: None,
            });
        }
    }
}

/// Aggregate per-turn usage into the session footer. `None` when no turn
/// carried usage (ACP usage reporting is optional).
fn session_stats(turns: &[MessageTurn]) -> Option<SessionStats> {
    let total_duration_ms: u64 = turns.iter().filter_map(|t| t.duration_ms).sum();
    let mut total = TurnUsage {
        input_tokens: 0,
        output_tokens: 0,
        cache_creation_input_tokens: 0,
        cache_read_input_tokens: 0,
    };
    let mut any = false;
    for usage in turns.iter().filter_map(|t| t.usage.as_ref()) {
        any = true;
        total.input_tokens += usage.input_tokens;
        total.output_tokens += usage.output_tokens;
        total.cache_creation_input_tokens += usage.cache_creation_input_tokens;
        total.cache_read_input_tokens += usage.cache_read_input_tokens;
    }
    if !any && total_duration_ms == 0 {
        return None;
    }
    let total_tokens = any.then(|| {
        total.input_tokens
            + total.output_tokens
            + total.cache_creation_input_tokens
            + total.cache_read_input_tokens
    });
    Some(SessionStats {
        total_usage: any.then_some(total),
        total_tokens,
        total_duration_ms,
        context_window_used_tokens: None,
        context_window_max_tokens: None,
        context_window_usage_percent: None,
    })
}

/// Preserve native usage from a TRAE turn that produced no renderable
/// assistant message. Normally `trae_usage::enrich_turns` attaches every
/// native turn to an ACP turn and the regular aggregation above wins.
///
/// Without native usage the stats stand as they are: most ACP agents report
/// no tokens, and their footer still has the turns' durations to show.
fn session_stats_with_native_usage(
    stats: Option<SessionStats>,
    native_usage: Option<TurnUsage>,
) -> Option<SessionStats> {
    let Some(usage) = native_usage else {
        return stats;
    };
    let total_tokens = usage
        .input_tokens
        .saturating_add(usage.output_tokens)
        .saturating_add(usage.cache_creation_input_tokens)
        .saturating_add(usage.cache_read_input_tokens);
    match stats {
        Some(mut stats) => {
            stats.total_usage = Some(usage);
            stats.total_tokens = Some(total_tokens);
            Some(stats)
        }
        None => Some(SessionStats {
            total_usage: Some(usage),
            total_tokens: Some(total_tokens),
            total_duration_ms: 0,
            context_window_used_tokens: None,
            context_window_max_tokens: None,
            context_window_usage_percent: None,
        }),
    }
}

/// Recorded entries as items: [`project`]'s turns, one message per turn,
/// through the shared converter.
///
/// * IDs ([`AcpIds`]): a tool call is `tool:<toolCallId>`; a block an ACP
///   `messageId` opened is `m:<messageId>:<n>`; a turn's plan card is
///   `plan:<turn>`; anything else is positional in its turn
///   (`p:acp-<n>:<block>`). An update for a call an earlier turn of its
///   session drew goes back to that card ([`ItemsPath`]), so one call is one
///   item, wherever the detail draws a second card for it.
/// * Turns: work the agent did after a turn end, before the next prompt, opens
///   a turn of its own with origin `Agent`, also right after a turn that drew
///   no reply; the `stopReason` a turn end recorded says how its turn ended
///   ([`acp_turn_end`]), also for a turn with no recorded prompt.
/// * Sessions: `chain` is the conversation's ACP sessions, oldest first, each
///   with its entries. An item's `<session>` is the session that recorded it,
///   so two sessions' calls under one `toolCallId` stay two items.
fn events_from_chain(
    kind: AgentType,
    segment: &str,
    chain: Vec<(String, Vec<TranscriptEntry>)>,
) -> Vec<AgentEvent> {
    let mut sessions = Vec::with_capacity(chain.len());
    let mut session_starts = Vec::new();
    let mut entries = Vec::new();
    for (session, mut part) in chain {
        if !sessions.is_empty() {
            session_starts.push(entries.len());
        }
        sessions.push(session);
        entries.append(&mut part);
    }
    let Projection {
        turns,
        mut facts,
        session_turns,
    } = project(&entries, Some(session_starts.as_slice()));
    // The session of each turn: the last one whose turns begin at or before it.
    let session_of = |index: usize| session_turns.iter().rposition(|start| *start <= index);
    let mut hooks = AcpHooks::default();
    let mut message_sessions = Vec::with_capacity(turns.len());
    let mut opened = Vec::new();
    let mut messages = Vec::with_capacity(turns.len());
    // The turn before is a user turn no turn end closed: what follows replies
    // to it (a message relayed from another client between two prompts).
    let mut replies_to_user = false;
    for (index, turn) in turns.into_iter().enumerate() {
        let turn_facts = facts.remove(&index).unwrap_or_default();
        let is_user = matches!(turn.role, TurnRole::User);
        let session = session_of(index).unwrap_or_default();
        if turn_facts.unprompted && !is_user && !replies_to_user {
            let opener = agent_turn_opener(format!("{}:agent-turn", turn.id), turn.timestamp);
            hooks.turns.agent_openers.insert(opener.id.clone());
            messages.push(opener);
            message_sessions.push(session);
        }
        replies_to_user = is_user && !turn_facts.closed;
        if let Some(ended) = turn_facts.stop_reason.as_deref().and_then(acp_turn_end) {
            hooks.turns.ends.insert(turn.id.clone(), ended);
        }
        let message_index = messages.len();
        opened.extend(
            turn_facts
                .message_ids
                .into_iter()
                .map(|(block_index, id)| ((message_index, block_index), id)),
        );
        messages.push(message_from_turn(turn));
        message_sessions.push(session);
    }
    let session = sessions.last().cloned().unwrap_or_default();
    let ids = AcpIds::new(kind, opened, sessions, message_sessions);
    history_events::events_from_messages(kind, segment, &session, &messages, &ids, &hooks)
}

/// The conversation `session_id` names as [`acp_transcript::read_chain_in`]
/// walks it (the same cycle and depth guards), oldest session first, each
/// session's own transcript kept apart.
fn read_chain_sessions(
    root: &Path,
    agent_dir: &str,
    session_id: &str,
) -> Vec<(String, Transcript)> {
    let mut chain = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut cursor = Some(session_id.to_string());
    while let Some(id) = cursor.take() {
        let too_deep = chain.len() >= acp_transcript::MAX_CONTINUATION_DEPTH;
        if !visited.insert(id.clone()) || too_deep {
            break;
        }
        let transcript = acp_transcript::read_transcript_in(root, agent_dir, &id);
        cursor = transcript
            .header
            .as_ref()
            .and_then(|header| header.continues_from.clone());
        chain.push((id, transcript));
    }
    chain.reverse();
    chain
}

/// The IDs of [`events_from_chain`]: `<segment>:<kind>:<session>:<ref>`, as
/// [`NativeIds`] lays them out, with ACP's own references and the session
/// that recorded the block.
struct AcpIds {
    kind: AgentType,
    /// `(message index, block index)` → the `messageId` that opened the block
    /// and the block's place among that message's blocks, in reading order.
    keyed: HashMap<(usize, usize), (String, usize)>,
    /// The chain's sessions, and the one each message (by index) came from.
    sessions: Vec<String>,
    message_sessions: Vec<usize>,
}

impl AcpIds {
    fn new(
        kind: AgentType,
        mut opened: Vec<((usize, usize), String)>,
        sessions: Vec<String>,
        message_sessions: Vec<usize>,
    ) -> Self {
        opened.sort();
        let mut counts: HashMap<String, usize> = HashMap::new();
        let keyed = opened
            .into_iter()
            .map(|(at, message_id)| {
                let count = counts.entry(message_id.clone()).or_insert(0);
                let n = *count;
                *count += 1;
                (at, (message_id, n))
            })
            .collect();
        Self {
            kind,
            keyed,
            sessions,
            message_sessions,
        }
    }
}

impl ItemIdScheme for AcpIds {
    /// `tool:<toolCallId>`, `plan:<turn>` for a turn's plan card,
    /// `m:<messageId>:<n>` for a block an ACP message opened, else
    /// `p:<turn>:<block>`. The positional `p:` keeps a turn's own id (`acp-0`)
    /// apart from an agent's `messageId` that happens to read the same.
    fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId> {
        let reference = match cx.block {
            ContentBlock::ToolResult { .. } => return None,
            ContentBlock::ToolUse {
                tool_use_id: Some(id),
                ..
            } if id == PLAN_ID => format!("plan:{}", cx.message.id),
            ContentBlock::ToolUse {
                tool_use_id: Some(id),
                ..
            } if !id.trim().is_empty() => format!("tool:{id}"),
            _ => match self.keyed.get(&(cx.message_index, cx.block_index)) {
                Some((message_id, n)) => format!("m:{message_id}:{n}"),
                None => format!("p:{}:{}", cx.message.id, cx.block_index),
            },
        };
        let session = self
            .message_sessions
            .get(cx.message_index)
            .and_then(|index| self.sessions.get(*index))
            .map_or(cx.session, String::as_str);
        Some(ItemId::new(format!(
            "{}:{}:{session}:{reference}",
            cx.segment,
            self.kind.as_wire()
        )))
    }

    fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId {
        NativeIds { kind: self.kind }.turn_id(cx)
    }
}

/// What [`events_from_chain`] knows beyond the shared mapping.
#[derive(Default)]
struct AcpHooks {
    turns: KnownTurns,
}

impl ConvertHooks for AcpHooks {
    /// A plan card ([`upsert_plan`]) is the agent's to-do list, not a call to a
    /// tool.
    fn refine(&self, cx: &BlockCtx<'_>, item: Item) -> Option<Item> {
        let ContentBlock::ToolUse {
            tool_use_id: Some(id),
            input_preview,
            ..
        } = cx.block
        else {
            return Some(item);
        };
        if id != PLAN_ID {
            return Some(item);
        }
        Some(Item {
            body: ItemBody::Todo {
                entries: plan_entries(input_preview.as_deref()),
            },
            ..item
        })
    }

    fn turn_end(
        &self,
        cx: &TurnCtx<'_>,
        messages: &[UnifiedMessage],
    ) -> Option<(StopReason, Option<Failure>)> {
        self.turns.turn_end(cx, messages)
    }

    fn agent_turn(&self, message: &UnifiedMessage) -> bool {
        self.turns.agent_turn(message)
    }
}

/// The entries of a plan card's input, as [`upsert_plan`] wrote it.
fn plan_entries(input: Option<&str>) -> Vec<TodoEntry> {
    let value = input.and_then(|input| serde_json::from_str::<serde_json::Value>(input).ok());
    let Some(todos) = value
        .as_ref()
        .and_then(|value| value.get("todos"))
        .and_then(|todos| todos.as_array())
    else {
        return Vec::new();
    };
    todos
        .iter()
        .map(|todo| TodoEntry {
            content: todo
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            status: match todo.get("status").and_then(|v| v.as_str()) {
                Some("completed") => TodoStatus::Completed,
                Some("inprogress" | "in_progress") => TodoStatus::InProgress,
                _ => TodoStatus::Pending,
            },
        })
        .collect()
}

/// How a prompted turn ended, from the `stopReason` its recorded turn end
/// holds (`acp::connection` writes ACP's stop reason, or one it synthesized:
/// `rejected` for a prompt the agent refused, `auth_required`, and `empty` for
/// an `end_turn` with no output, which the live view reports as a failure).
/// `None` for a normal end, `end_turn`.
fn acp_turn_end(stop_reason: &str) -> Option<(StopReason, Option<Failure>)> {
    let failed = |class: FailureClass, message: &str| {
        let failure = Failure {
            native_code: Some(stop_reason.to_string()),
            ..Failure::new(class, message)
        };
        Some((StopReason::Error, Some(failure)))
    };
    match stop_reason {
        "cancelled" => Some((StopReason::Cancelled, None)),
        "max_tokens" => Some((StopReason::MaxTokens, None)),
        "max_turn_requests" => Some((StopReason::MaxTurnRequests, None)),
        "refusal" => Some((StopReason::Refusal, None)),
        "unknown" => Some((StopReason::Other, None)),
        "rejected" => failed(FailureClass::Request, "The agent rejected the message."),
        "auth_required" => failed(
            FailureClass::Auth,
            "The agent needs you to sign in again before it can run this turn.",
        ),
        "empty" => failed(
            FailureClass::Other,
            "The agent ended the turn without any output.",
        ),
        _ => None,
    }
}

// Shared with the parsers that build turns rather than messages, or know how
// their turns ended (`deepseek`, `antigravity`, `qoder`, `openclaw`).

/// What a parser knows about its turns beyond their messages. A turn is
/// whatever the converter hands [`ConvertHooks::turn_end`]: its messages, with
/// or without an opener (the leading turn has none), so what is known is keyed
/// by the id of any message in it. The rest end normally and were prompted.
#[derive(Default)]
pub(crate) struct KnownTurns {
    /// How a turn ended, by the id of a message in it; the last such message
    /// in the turn says.
    pub(crate) ends: HashMap<String, (StopReason, Option<Failure>)>,
    /// Empty user messages put in front of a turn the agent started itself
    /// ([`agent_turn_opener`]).
    pub(crate) agent_openers: HashSet<String>,
    /// Also end a turn that [`ends`](Self::ends) says nothing about but whose
    /// messages end on a failure ([`trailing_turn_error`]) as `Error`: with
    /// the failure [`failures`](Self::failures) holds for the message, else
    /// one of class `Other` in the message's words.
    pub(crate) trailing_errors: bool,
    pub(crate) failures: HashMap<String, Failure>,
}

impl ConvertHooks for KnownTurns {
    fn turn_end(
        &self,
        _cx: &TurnCtx<'_>,
        messages: &[UnifiedMessage],
    ) -> Option<(StopReason, Option<Failure>)> {
        if let Some(ended) = messages
            .iter()
            .rev()
            .find_map(|message| self.ends.get(&message.id))
        {
            return Some(ended.clone());
        }
        if !self.trailing_errors {
            return None;
        }
        let (line, text) = trailing_turn_error(messages)?;
        let failure = self
            .failures
            .get(&line.id)
            .cloned()
            .unwrap_or_else(|| Failure::new(FailureClass::Other, text));
        Some((StopReason::Error, Some(failure)))
    }

    fn agent_turn(&self, message: &UnifiedMessage) -> bool {
        self.agent_openers.contains(&message.id)
    }
}

/// A projected turn as the converter's message: the same id, role and blocks.
pub(crate) fn message_from_turn(turn: MessageTurn) -> UnifiedMessage {
    UnifiedMessage {
        id: turn.id,
        role: match turn.role {
            TurnRole::User => MessageRole::User,
            TurnRole::Assistant => MessageRole::Assistant,
            TurnRole::System => MessageRole::System,
        },
        content: turn.blocks,
        timestamp: turn.timestamp,
        usage: turn.usage,
        duration_ms: turn.duration_ms,
        model: turn.model,
        completed_at: turn.completed_at,
        agent_message_id: turn.agent_message_id,
    }
}

/// The message that opens a turn the agent started itself, put before the
/// turn's first message and named in [`KnownTurns::agent_openers`]: a user
/// message with no content, so it opens the turn and makes no item. An
/// event-only marker: it keeps the boundary also when the turn drew nothing.
pub(crate) fn agent_turn_opener(id: String, timestamp: DateTime<Utc>) -> UnifiedMessage {
    UnifiedMessage {
        id,
        role: MessageRole::User,
        content: Vec::new(),
        timestamp,
        usage: None,
        duration_ms: None,
        model: None,
        completed_at: None,
        agent_message_id: None,
    }
}

/// The failure a turn's messages end on: its last
/// [`ContentBlock::TurnError`] and the message holding it, unless an assistant
/// message with content comes after it (the agent went on, so the turn did not
/// end there).
fn trailing_turn_error(messages: &[UnifiedMessage]) -> Option<(&UnifiedMessage, &str)> {
    for message in messages.iter().rev() {
        let error = message.content.iter().rev().find_map(|block| match block {
            ContentBlock::TurnError { message: text } => Some(text.as_str()),
            _ => None,
        });
        if let Some(error) = error {
            return Some((message, error));
        }
        if matches!(message.role, MessageRole::Assistant) && !message.content.is_empty() {
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::types::prompt_block_from_wire;
    use crate::acp_transcript::{TranscriptEntry, TranscriptHeader};

    fn entry(t: u64, k: EntryKind, p: serde_json::Value) -> TranscriptEntry {
        TranscriptEntry {
            t,
            k,
            p,
            steer: false,
            steer_id: None,
        }
    }

    fn update(t: u64, p: serde_json::Value) -> TranscriptEntry {
        entry(t, EntryKind::Update, p)
    }

    fn prompt(t: u64, text: &str) -> TranscriptEntry {
        entry(
            t,
            EntryKind::Prompt,
            serde_json::json!([{ "type": "text", "text": text }]),
        )
    }

    fn text_chunk(kind: &str, text: &str) -> serde_json::Value {
        serde_json::json!({
            "sessionUpdate": kind,
            "content": { "type": "text", "text": text }
        })
    }

    #[test]
    fn reported_usage_survives_a_turn_without_output_but_not_an_orphan_footer() {
        let footer = entry(200, EntryKind::TurnEnd, serde_json::json!({
            "stopReason":"end_turn", "durationMs":100,
            "usage":{"inputTokens":3,"outputTokens":0,"cachedReadTokens":4,"totalTokens":7}
        }));
        let turns = project_turns(&[prompt(100, "attempt"), footer.clone()]);
        assert_eq!(turns.len(), 2);
        assert!(turns[1].blocks.is_empty());
        assert_eq!(turns[1].usage.as_ref().unwrap().input_tokens, 3);
        assert_eq!(turns[1].usage.as_ref().unwrap().cache_read_input_tokens, 4);
        assert_eq!(turns[1].duration_ms, Some(100));
        assert!(project_turns(&[footer]).is_empty());
    }

    /// A message typed in another client of the session reaches codeg as a
    /// `user_message_chunk` while the prompt is still open. It closes the
    /// reply so far, and when nothing follows it the turn end's usage still
    /// belongs to that reply.
    #[test]
    fn a_relayed_user_message_does_not_drop_the_turn_end_usage() {
        let turns = project_turns(&[
            prompt(100, "P"),
            update(150, text_chunk("agent_message_chunk", "Reply")),
            update(200, text_chunk("user_message_chunk", "Remote follow-up")),
            entry(
                300,
                EntryKind::TurnEnd,
                serde_json::json!({
                    "stopReason": "end_turn", "model": "opus",
                    "usage": {"inputTokens": 4000, "outputTokens": 10, "totalTokens": 4010}
                }),
            ),
        ]);
        assert_eq!(roles(&turns), ["User", "Assistant", "User"]);
        assert_eq!(turns[1].usage.as_ref().map(|u| u.input_tokens), Some(4000));
        assert_eq!(turns[1].model.as_deref(), Some("opus"));
        assert_eq!(turns[2].usage, None);
    }

    fn attachment_prompt() -> serde_json::Value {
        serde_json::json!([
            {"type":"text", "text":"Review these files"},
            {"type":"resource_link", "name":"report.pdf", "uri":"file:///tmp/report.pdf", "mimeType":"application/pdf"},
            {"type":"resource", "resource":{"uri":"attachment:///note.txt", "mimeType":"text/plain", "text":"private file contents"}},
            {"type":"resource", "resource":{"uri":"attachment:///data.bin", "mimeType":"application/octet-stream", "blob":"c2VjcmV0"}},
            {"type":"resource", "resource":{"uri":"attachment:///plot.png", "mimeType":"image/png", "blob":"aW1hZ2U="}},
            {"type":"image", "data":"bmF0aXZl", "mimeType":"image/jpeg", "uri":"file:///tmp/photo.jpg"}
        ])
    }

    #[test]
    fn recorded_prompt_preserves_attachment_markers_and_images() {
        let turns = project_turns(&[entry(1, EntryKind::Prompt, attachment_prompt())]);
        assert_eq!(turns.len(), 1);
        let blocks = &turns[0].blocks;
        assert_eq!(blocks.len(), 6);
        for (index, expected) in [
            (1, "[report.pdf](file:///tmp/report.pdf)"),
            // The attachment a text resource is shown as — without its body.
            (
                2,
                "attachment:///note.txt\n<context ref=\"attachment:///note.txt\">\n\n</context>",
            ),
            (3, "[attachment:///data.bin](attachment:///data.bin)"),
        ] {
            assert!(matches!(&blocks[index], ContentBlock::Text { text } if text == expected));
        }
        assert!(
            matches!(&blocks[4], ContentBlock::Image { data, mime_type, uri }
            if data == "aW1hZ2U=" && mime_type == "image/png" && uri.as_deref() == Some("attachment:///plot.png"))
        );
        assert!(
            matches!(&blocks[5], ContentBlock::Image { data, mime_type, .. }
            if data == "bmF0aXZl" && mime_type == "image/jpeg")
        );
        let text = prompt_text(&attachment_prompt());
        assert_eq!(text, "Review these files");
    }

    #[test]
    fn replayed_attachments_match_recorded_prompt_and_stay_in_one_user_turn() {
        let payload = attachment_prompt();
        let mut entries = vec![];
        for (i, content) in payload.as_array().unwrap().iter().enumerate() {
            entries.push(update(
                i as u64 + 1,
                serde_json::json!({
                    "sessionUpdate":"user_message_chunk", "content":content
                }),
            ));
        }
        entries.push(update(10, text_chunk("user_message_chunk", "after ")));
        entries.push(update(11, text_chunk("user_message_chunk", "images")));
        entries.push(update(12, text_chunk("agent_message_chunk", "done")));
        let turns = project_turns(&entries);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].blocks.len(), 7);
        let expected = prompt_blocks(&payload);
        assert_eq!(
            serde_json::to_value(&turns[0].blocks[..6]).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        assert!(
            matches!(&turns[0].blocks[6], ContentBlock::Text { text } if text == "after images")
        );
        assert!(matches!(turns[1].role, TurnRole::Assistant));
    }

    #[test]
    fn recorded_attachment_echoes_do_not_duplicate_user_turns() {
        let payload = attachment_prompt();
        let mut entries = vec![entry(1, EntryKind::Prompt, payload.clone())];
        for content in payload.as_array().unwrap() {
            entries.push(update(
                2,
                serde_json::json!({"sessionUpdate":"user_message_chunk", "content":content}),
            ));
        }
        entries.push(update(3, text_chunk("agent_message_chunk", "done")));
        let turns = project_turns(&entries);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].blocks.len(), 6);
    }

    /// A recorded prompt is read as raw JSON (it must survive bytes written by
    /// older builds) while a `session/load` chunk arrives already typed. Two
    /// readers, one meaning: the same content has to produce the same block
    /// whichever door it comes through, or history would contradict itself
    /// depending on whether codeg recorded the turn or the agent replayed it.
    #[test]
    fn the_typed_and_raw_readers_agree_on_the_same_content() {
        for item in attachment_prompt().as_array().expect("an array") {
            let typed = agent_client_protocol::schema::v1::ContentBlock::deserialize(item)
                .expect("every block in the fixture is valid ACP");
            assert_eq!(
                prompt_block_from_content(typed),
                prompt_block_from_wire(item),
                "{item}"
            );
        }
        // And on content neither door should let through.
        for junk in [
            serde_json::json!({"type":"text", "text":""}),
            serde_json::json!({"type":"image", "data":"", "mimeType":"image/png"}),
            serde_json::json!({"type":"resource_link", "uri":"", "name":"x"}),
            serde_json::json!({"type":"audio", "data":"QUJD", "mimeType":"audio/wav"}),
        ] {
            assert_eq!(prompt_block_from_wire(&junk), None, "{junk}");
            if let Ok(typed) = agent_client_protocol::schema::v1::ContentBlock::deserialize(&junk) {
                assert_eq!(prompt_block_from_content(typed), None, "{junk}");
            }
        }
    }

    /// The parsed title is the AUTHORITATIVE one — `commands::conversations`
    /// writes it over any unlocked title the row holds, including one the agent
    /// published itself. So it stays prose-only: an attachment-only prompt
    /// reports no title here and is named by the first-prompt SEED instead
    /// (`acp::manager::delegation_child_title_seed`), which only ever fills a
    /// row that has no title at all.
    #[test]
    fn the_parsed_title_is_prose_only_and_never_an_attachment_name() {
        let attachments_only = serde_json::json!([
            {"type":"resource_link", "name":"report.pdf", "uri":"file:///tmp/report.pdf"},
            {"type":"image", "data":"aW1n", "mimeType":"image/png"}
        ]);
        assert_eq!(
            first_prompt_title(&[entry(1, EntryKind::Prompt, attachments_only)]),
            None
        );
        assert_eq!(
            first_prompt_title(&[entry(1, EntryKind::Prompt, attachment_prompt())]).as_deref(),
            Some("Review these files")
        );
    }

    /// An everyday file name is not a safe Markdown fragment. The marker is
    /// escaped the way the composer escapes its own `@`-file links, so the
    /// frontend's reference-link parser recovers the real path instead of
    /// showing raw `[…](…)` source with the link broken at the first space.
    #[test]
    fn markers_for_awkward_paths_stay_well_formed_links() {
        let blocks = prompt_blocks(&serde_json::json!([
            {"type":"resource_link", "name":"b (1).ts", "uri":"file:///a/b (1).ts"},
            {"type":"resource", "resource":{"uri":"file:///a/c).ts", "mimeType":"text/plain"}}
        ]));
        assert_eq!(blocks.len(), 2);
        assert!(
            matches!(&blocks[0], ContentBlock::Text { text } if text == "[b \\(1\\).ts](<file:///a/b (1).ts>)")
        );
        assert!(
            matches!(&blocks[1], ContentBlock::Text { text } if text == "[file:///a/c\\).ts](<file:///a/c).ts>)")
        );
    }

    /// A replay whose user message puts the attachment BEFORE the prose (the
    /// order an agent that front-loads file context stores it in). The marker is
    /// a whole block, so the sentence after it must not be glued onto the end of
    /// its markdown link — the live projection emits one block per prompt block,
    /// and the transcript has to read the same way.
    #[test]
    fn replayed_prose_after_an_attachment_marker_stays_its_own_block() {
        let entries = vec![
            update(
                1,
                serde_json::json!({
                    "sessionUpdate":"user_message_chunk",
                    "content":{"type":"resource", "resource":{
                        "uri":"file:///tmp/note.txt", "mimeType":"text/plain", "text":"body"
                    }}
                }),
            ),
            update(2, text_chunk("user_message_chunk", "what does ")),
            update(3, text_chunk("user_message_chunk", "this do?")),
            update(4, text_chunk("agent_message_chunk", "reading it")),
        ];
        let turns = project_turns(&entries);
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].blocks.len(), 2);
        assert!(
            matches!(&turns[0].blocks[0], ContentBlock::Text { text } if text == "file:///tmp/note.txt\n<context ref=\"file:///tmp/note.txt\">\n\n</context>")
        );
        // The two prose chunks still coalesce with each other.
        assert!(
            matches!(&turns[0].blocks[1], ContentBlock::Text { text } if text == "what does this do?")
        );
    }

    /// The regression the attachment fix turns on: a user message carrying only
    /// an attachment used to project to nothing, so it neither ended the
    /// previous assistant turn nor appeared at all — the next reply merged into
    /// the previous one.
    #[test]
    fn an_attachment_only_replayed_chunk_ends_the_previous_assistant_turn() {
        let entries = vec![
            update(1, text_chunk("agent_message_chunk", "first reply")),
            update(
                2,
                serde_json::json!({
                    "sessionUpdate":"user_message_chunk",
                    "content":{"type":"resource", "resource":{
                        "uri":"file:///tmp/data.bin",
                        "mimeType":"application/octet-stream",
                        "blob":"c2VjcmV0"
                    }}
                }),
            ),
            update(3, text_chunk("agent_message_chunk", "second reply")),
        ];
        let turns = project_turns(&entries);
        assert_eq!(turns.len(), 3);
        assert!(matches!(turns[0].role, TurnRole::Assistant));
        assert!(matches!(turns[1].role, TurnRole::User));
        assert_eq!(turns[1].blocks.len(), 1);
        assert!(matches!(turns[2].role, TurnRole::Assistant));
        assert!(
            matches!(&turns[2].blocks[0], ContentBlock::Text { text } if text == "second reply")
        );
    }

    #[test]
    fn user_message_chunk_with_hide_from_scrollback_is_skipped_without_splitting_reply() {
        use serde::Deserialize as _;

        let hidden_payload = serde_json::json!({
            "sessionUpdate": "user_message_chunk",
            "content": {"type": "text", "text": "<system-reminder>bg task done</system-reminder>"},
            "_meta": {"hideFromScrollback": true}
        });
        // Prove the payload deserializes cleanly with `hideFromScrollback: true`
        // so the test cannot pass spuriously via `SessionUpdate::deserialize`
        // silently dropping an invalid fixture.
        match SessionUpdate::deserialize(&hidden_payload).expect("valid user_message_chunk") {
            SessionUpdate::UserMessageChunk(chunk) => {
                assert_eq!(
                    chunk
                        .meta
                        .as_ref()
                        .and_then(|meta| meta.get("hideFromScrollback"))
                        .and_then(serde_json::Value::as_bool),
                    Some(true)
                );
            }
            other => panic!("expected UserMessageChunk, got {other:?}"),
        }

        let entries = [
            entry(
                1,
                EntryKind::Prompt,
                serde_json::json!([{"type":"text", "text":"run tests"}]),
            ),
            update(2, text_chunk("agent_message_chunk", "part one. ")),
            update(3, hidden_payload),
            update(4, text_chunk("agent_message_chunk", "part two.")),
        ];
        let turns = project_turns(&entries);
        assert_eq!(
            turns.len(),
            2,
            "hidden chunk must not create a user turn or split assistant"
        );
        assert!(matches!(turns[0].role, TurnRole::User));
        assert!(matches!(turns[1].role, TurnRole::Assistant));
        assert!(
            matches!(&turns[1].blocks[0], ContentBlock::Text { text } if text == "part one. part two.")
        );
    }

    #[test]
    fn user_message_chunk_without_boolean_true_hide_flag_stays_visible() {
        // `false`, missing, string `"true"`, and untagged XML replays must all stay visible.
        for (meta, text) in [
            (serde_json::json!({"hideFromScrollback": false}), "flag false"),
            (serde_json::json!({"hideFromScrollback": "true"}), "flag string"),
            (
                serde_json::Value::Null,
                "<system_notification>unflagged replay</system_notification>",
            ),
        ] {
            let mut payload = serde_json::json!({
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": text}
            });
            if !meta.is_null() {
                payload["_meta"] = meta;
            }
            let entries = [
                update(1, payload),
                update(2, text_chunk("agent_message_chunk", "reply")),
            ];
            let turns = project_turns(&entries);
            assert_eq!(turns.len(), 2, "must keep visible for {text}");
            assert!(matches!(turns[0].role, TurnRole::User));
            assert!(
                matches!(&turns[0].blocks[0], ContentBlock::Text { text: actual } if actual == text)
            );
        }
    }

    /// The live user turn is projected by `acp::types::user_blocks_from_prompt`;
    /// this parser re-derives the same mapping from the recorded wire bytes.
    /// They are two implementations of one contract — a viewer watching live and
    /// a reader after a refresh must see the same message — so pin them
    /// together over the block shapes codeg's composer actually sends.
    #[test]
    fn history_projection_matches_the_live_user_message_projection() {
        use crate::acp::types::{user_blocks_from_prompt, PromptInputBlock, UserMessageBlock};

        let sent = vec![
            PromptInputBlock::Text {
                text: "Review these files".into(),
            },
            PromptInputBlock::ResourceLink {
                uri: "file:///tmp/report.pdf".into(),
                name: "report.pdf".into(),
                mime_type: Some("application/pdf".into()),
                description: None,
            },
            // A path-less pasted text file: embedded body, synthetic uri.
            PromptInputBlock::Resource {
                uri: "clipboard://note.txt-1".into(),
                mime_type: Some("text/plain".into()),
                text: Some("private file contents".into()),
                blob: None,
            },
            PromptInputBlock::Resource {
                uri: "clipboard://data.bin-2".into(),
                mime_type: Some("application/octet-stream".into()),
                text: None,
                blob: Some("c2VjcmV0".into()),
            },
            // How an `image: false` / `embedded_context: true` agent carries an
            // image — promoted back to a thumbnail on BOTH sides.
            PromptInputBlock::Resource {
                uri: "clipboard://plot.png-3".into(),
                mime_type: Some("image/png".into()),
                text: None,
                blob: Some("aW1hZ2U=".into()),
            },
            PromptInputBlock::Image {
                data: "bmF0aXZl".into(),
                mime_type: "image/jpeg".into(),
                uri: Some("file:///tmp/photo.jpg".into()),
            },
        ];
        // Exactly what `record_prompt` writes: the wire blocks `session/prompt`
        // carried, serialized.
        let recorded =
            serde_json::to_value(crate::acp::connection::map_prompt_blocks(sent.clone()))
                .expect("wire blocks serialize");

        // `uri` is dropped on both sides: the broadcast carries an image by its
        // bytes alone, so it is not a projection difference to compare.
        let live: Vec<(&str, String, String)> = user_blocks_from_prompt(&sent)
            .iter()
            .map(|b| match b {
                UserMessageBlock::Text { text } => ("text", text.clone(), String::new()),
                UserMessageBlock::Image { data, mime_type } => {
                    ("image", data.clone(), mime_type.clone())
                }
            })
            .collect();
        let history: Vec<(&str, String, String)> = prompt_blocks(&recorded)
            .iter()
            .map(|b| match b {
                ContentBlock::Text { text } => ("text", text.clone(), String::new()),
                ContentBlock::Image {
                    data, mime_type, ..
                } => ("image", data.clone(), mime_type.clone()),
                other => panic!("a user turn may only hold text and images, got {other:?}"),
            })
            .collect();
        assert_eq!(history, live);
    }

    #[test]
    fn attachment_only_history_is_not_empty_and_malformed_resources_are_ignored() {
        let blocks = prompt_blocks(&serde_json::json!([
            {"type":"resource_link", "uri":"file:///tmp/unnamed", "name":""},
            {"type":"resource", "resource":{"uri":"attachment:///empty.png", "mimeType":"image/png", "blob":""}},
            {"type":"image", "data":"legacy", "mime_type":"image/jpeg"},
            {"type":"resource"},
            {"type":"resource", "resource":{"blob":"do not expose"}},
            {"type":"resource_link", "name":"missing uri"},
            {"type":"image", "data":""}
        ]));
        assert_eq!(blocks.len(), 3);
        assert!(
            matches!(&blocks[0], ContentBlock::Text { text } if text == "[file:///tmp/unnamed](file:///tmp/unnamed)")
        );
        assert!(
            matches!(&blocks[1], ContentBlock::Text { text } if text == "[attachment:///empty.png](attachment:///empty.png)")
        );
        assert!(
            matches!(&blocks[2], ContentBlock::Image { mime_type, .. } if mime_type == "image/jpeg")
        );
    }

    #[test]
    fn projects_a_simple_two_turn_conversation() {
        let entries = vec![
            prompt(1000, "hello"),
            update(1010, text_chunk("agent_message_chunk", "hi ")),
            update(1020, text_chunk("agent_message_chunk", "there")),
            entry(
                1030,
                EntryKind::TurnEnd,
                serde_json::json!({"stopReason": "end_turn"}),
            ),
            prompt(2000, "again"),
            update(2010, text_chunk("agent_message_chunk", "ok")),
        ];
        let turns = project_turns(&entries);
        assert_eq!(turns.len(), 4);
        assert!(matches!(turns[0].role, TurnRole::User));
        assert!(matches!(turns[1].role, TurnRole::Assistant));
        // Streamed chunks coalesce into one text block.
        assert_eq!(turns[1].blocks.len(), 1);
        match &turns[1].blocks[0] {
            ContentBlock::Text { text } => assert_eq!(text, "hi there"),
            other => panic!("expected text block, got {other:?}"),
        }
        // The assistant turn spans from the prompt send (1000) to turn end
        // (1030), so time-to-first-token is included.
        assert_eq!(turns[1].duration_ms, Some(30));
        assert_eq!(turns[1].timestamp, epoch_ms_to_utc(1000));
        // The trailing turn is flushed even with no TurnEnd line.
        assert!(matches!(turns[3].role, TurnRole::Assistant));
    }

    /// A turn that ended on ACP's `max_tokens` closes with the failure line the
    /// live view drew, also when nothing came before the limit.
    #[test]
    fn a_turn_ended_by_the_output_limit_closes_with_a_failure_line() {
        let end = |t: u64, reason: &str| {
            entry(
                t,
                EntryKind::TurnEnd,
                serde_json::json!({"stopReason": reason}),
            )
        };
        let entries = [
            prompt(1000, "do a big task"),
            update(1010, text_chunk("agent_thought_chunk", "still thinking")),
            end(1030, "max_tokens"),
            prompt(2000, "again"),
            end(2030, "max_tokens"),
            prompt(3000, "continue"),
            update(3010, text_chunk("agent_message_chunk", "ok")),
            end(3030, "end_turn"),
        ];
        let turns = project_turns(&entries);
        let line = "Response was truncated: the model reached its output token limit.".to_string();
        assert_eq!(
            crate::parsers::turn_error_lines(&turns),
            vec![(2, line.clone()), (4, line.clone())]
        );
        assert_eq!(turns.len(), 7);
        let ids: std::collections::HashSet<&str> = turns.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids.len(), turns.len());
        assert_eq!(
            crate::parsers::error_items(&items_of(&entries)),
            vec![
                (line.clone(), StopReason::MaxTokens),
                (line, StopReason::MaxTokens)
            ]
        );
    }

    #[test]
    fn thinking_and_text_stay_separate_blocks() {
        let entries = vec![
            prompt(1, "go"),
            update(2, text_chunk("agent_thought_chunk", "let me ")),
            update(3, text_chunk("agent_thought_chunk", "think")),
            update(4, text_chunk("agent_message_chunk", "done")),
        ];
        let turns = project_turns(&entries);
        let blocks = &turns[1].blocks;
        assert_eq!(blocks.len(), 2);
        match (&blocks[0], &blocks[1]) {
            (ContentBlock::Thinking { text: think }, ContentBlock::Text { text }) => {
                assert_eq!(think, "let me think");
                assert_eq!(text, "done");
            }
            other => panic!("unexpected blocks: {other:?}"),
        }
    }

    #[test]
    fn tool_call_and_update_merge_into_one_pair() {
        let entries = vec![
            prompt(1, "run it"),
            update(
                2,
                serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call-1",
                    "title": "Bash",
                    "kind": "execute",
                    "status": "pending",
                    "rawInput": { "command": "ls" }
                }),
            ),
            update(
                3,
                serde_json::json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "call-1",
                    "status": "completed",
                    "content": [
                        { "type": "content", "content": { "type": "text", "text": "a.txt" } }
                    ]
                }),
            ),
        ];
        let turns = project_turns(&entries);
        let blocks = &turns[1].blocks;
        assert_eq!(blocks.len(), 2, "one ToolUse + one ToolResult");
        match &blocks[0] {
            ContentBlock::ToolUse {
                tool_use_id,
                tool_name,
                input_preview,
                ..
            } => {
                assert_eq!(tool_use_id.as_deref(), Some("call-1"));
                assert_eq!(tool_name, "Bash");
                assert!(input_preview.as_deref().unwrap().contains("\"ls\""));
            }
            other => panic!("expected tool use, got {other:?}"),
        }
        match &blocks[1] {
            ContentBlock::ToolResult {
                tool_use_id,
                output_preview,
                is_error,
                ..
            } => {
                assert_eq!(tool_use_id.as_deref(), Some("call-1"));
                assert_eq!(output_preview.as_deref(), Some("a.txt"));
                assert!(!is_error);
            }
            other => panic!("expected tool result, got {other:?}"),
        }
    }

    fn turn_end(t: u64) -> TranscriptEntry {
        entry(
            t,
            EntryKind::TurnEnd,
            serde_json::json!({"stopReason": "end_turn"}),
        )
    }

    fn started_job(t: u64) -> TranscriptEntry {
        update(
            t,
            serde_json::json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "job-1",
                "title": "Bash",
                "kind": "execute",
                "status": "in_progress",
                "rawInput": { "command": "sleep 30 && echo done" }
            }),
        )
    }

    fn job_done(t: u64, id: &str) -> TranscriptEntry {
        update(
            t,
            serde_json::json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": "completed",
                "content": [
                    { "type": "content", "content": { "type": "text", "text": "done" } }
                ]
            }),
        )
    }

    /// `(kind, id, text)` per block: enough to tell which card a result joined.
    fn block_outline(turn: &MessageTurn) -> Vec<(&'static str, String, String)> {
        turn.blocks
            .iter()
            .map(|b| match b {
                ContentBlock::Text { text } => ("text", String::new(), text.clone()),
                ContentBlock::ToolUse {
                    tool_use_id,
                    tool_name,
                    ..
                } => (
                    "call",
                    tool_use_id.clone().unwrap_or_default(),
                    tool_name.clone(),
                ),
                ContentBlock::ToolResult {
                    tool_use_id,
                    output_preview,
                    ..
                } => (
                    "result",
                    tool_use_id.clone().unwrap_or_default(),
                    output_preview.clone().unwrap_or_default(),
                ),
                other => panic!("unexpected block {other:?}"),
            })
            .collect()
    }

    /// Issue #903: what the agent does between a turn end and the next prompt
    /// (a background job's follow-up) is a turn of its own, spanning its own
    /// updates — not part of the turn before, nor of the prompt after.
    #[test]
    fn a_turn_the_agent_runs_between_prompts_is_its_own_turn() {
        let turns = project_turns(&[
            prompt(1_000, "start the job"),
            update(1_100, text_chunk("agent_message_chunk", "Started.")),
            turn_end(1_200),
            update(5_000, text_chunk("agent_message_chunk", "The job ")),
            update(5_400, text_chunk("agent_message_chunk", "finished.")),
            prompt(9_000, "thanks"),
            update(9_100, text_chunk("agent_message_chunk", "Welcome.")),
        ]);
        let roles: Vec<String> = turns.iter().map(|t| format!("{:?}", t.role)).collect();
        assert_eq!(
            roles,
            ["User", "Assistant", "Assistant", "User", "Assistant"]
        );
        let own = &turns[2];
        assert_eq!(
            block_outline(own),
            [("text", String::new(), "The job finished.".to_string())]
        );
        assert_eq!(own.timestamp, epoch_ms_to_utc(5_000));
        assert_eq!(own.completed_at, Some(epoch_ms_to_utc(5_400)));
        assert_eq!(own.duration_ms, Some(400));
    }

    /// A call that outlives its turn (a command moved to the background)
    /// reports its completion between turns. That completes the card its turn
    /// drew — the live view draws nothing for the update — instead of opening a
    /// turn with a second card for the same call; and it neither stretches the
    /// closed turn nor starts the agent's next one.
    #[test]
    fn a_late_completion_between_turns_completes_the_card_its_turn_drew() {
        let turns = project_turns(&[
            prompt(1_000, "run it in the background"),
            started_job(1_100),
            update(1_200, text_chunk("agent_message_chunk", "Started.")),
            turn_end(1_300),
            job_done(5_000, "job-1"),
            update(5_100, text_chunk("agent_message_chunk", "It finished.")),
            prompt(9_000, "thanks"),
        ]);
        assert_eq!(turns.len(), 4, "{turns:#?}");
        assert_eq!(
            block_outline(&turns[1]),
            [
                ("call", "job-1".to_string(), "Bash".to_string()),
                ("text", String::new(), "Started.".to_string()),
                ("result", "job-1".to_string(), "done".to_string()),
            ]
        );
        assert_eq!(turns[1].completed_at, Some(epoch_ms_to_utc(1_300)));
        assert_eq!(
            block_outline(&turns[2]),
            [("text", String::new(), "It finished.".to_string())]
        );
        assert_eq!(turns[2].timestamp, epoch_ms_to_utc(5_100));
    }

    /// The between-turns rule is scoped to where the live view draws nothing.
    /// Inside a later turn it draws the update as a card of the running turn,
    /// so history does too; and a call no turn ever drew still gets its card.
    #[test]
    fn a_completion_for_a_card_no_closed_turn_holds_draws_where_it_lands() {
        let in_a_later_turn = project_turns(&[
            prompt(1_000, "run it in the background"),
            started_job(1_100),
            turn_end(1_300),
            prompt(2_000, "and now?"),
            job_done(2_100, "job-1"),
            update(2_200, text_chunk("agent_message_chunk", "Done.")),
            turn_end(2_300),
        ]);
        assert_eq!(
            block_outline(&in_a_later_turn[1]),
            [("call", "job-1".to_string(), "Bash".to_string())]
        );
        assert_eq!(
            block_outline(&in_a_later_turn[3]),
            [
                ("call", "job-1".to_string(), "tool".to_string()),
                ("result", "job-1".to_string(), "done".to_string()),
                ("text", String::new(), "Done.".to_string()),
            ]
        );

        let never_drawn = project_turns(&[
            prompt(1_000, "hi"),
            update(1_100, text_chunk("agent_message_chunk", "Hello.")),
            turn_end(1_200),
            job_done(5_000, "job-9"),
        ]);
        assert_eq!(never_drawn.len(), 3, "{never_drawn:#?}");
        assert_eq!(
            block_outline(&never_drawn[2]),
            [
                ("call", "job-9".to_string(), "tool".to_string()),
                ("result", "job-9".to_string(), "done".to_string()),
            ]
        );
    }

    /// A `delegate_to_agent` call from the codeg-mcp companion must replay
    /// under its wire name. The frontend's tool-kind classifier
    /// (`isAgentLikeToolName`) recognizes `delegate_to_agent` across host
    /// naming conventions and renders the delegation card from it — the same
    /// path the live session takes — so the projection must pass the reported
    /// title through verbatim rather than genericizing or rewriting it.
    #[test]
    fn a_delegation_call_replays_under_its_wire_name() {
        let entries = vec![
            prompt(1, "fan out"),
            update(
                2,
                serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call-9",
                    "title": "mcp__codeg-mcp__delegate_to_agent",
                    "kind": "other",
                    "status": "pending",
                    "rawInput": { "agent_type": "custom:goose", "task": "review the diff" }
                }),
            ),
            update(
                3,
                serde_json::json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "call-9",
                    "status": "completed",
                    "content": [
                        { "type": "content", "content": { "type": "text", "text": "Task started: task-1" } }
                    ]
                }),
            ),
        ];
        let turns = project_turns(&entries);
        let blocks = &turns[1].blocks;
        match &blocks[0] {
            ContentBlock::ToolUse {
                tool_name,
                input_preview,
                ..
            } => {
                assert_eq!(tool_name, "mcp__codeg-mcp__delegate_to_agent");
                let input = input_preview.as_deref().unwrap();
                assert!(input.contains("custom:goose"));
                assert!(input.contains("review the diff"));
            }
            other => panic!("expected tool use, got {other:?}"),
        }
        match &blocks[1] {
            ContentBlock::ToolResult {
                tool_use_id,
                output_preview,
                is_error,
                ..
            } => {
                assert_eq!(tool_use_id.as_deref(), Some("call-9"));
                assert_eq!(output_preview.as_deref(), Some("Task started: task-1"));
                assert!(!is_error);
            }
            other => panic!("expected tool result, got {other:?}"),
        }
    }

    #[test]
    fn failed_tool_call_marks_the_result_as_an_error() {
        let entries = vec![
            prompt(1, "run it"),
            update(
                2,
                serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "c",
                    "title": "Bash",
                    "kind": "execute",
                    "status": "failed"
                }),
            ),
        ];
        let turns = project_turns(&entries);
        match turns[1].blocks.last() {
            Some(ContentBlock::ToolResult { is_error, .. }) => assert!(is_error),
            other => panic!("expected an error result, got {other:?}"),
        }
    }

    #[test]
    fn diff_content_becomes_a_canonical_edit_input() {
        // Mirrors the live path: a Diff block with no rawInput must classify as
        // an edit, not as a tool named after the diff header.
        let entries = vec![
            prompt(1, "edit it"),
            update(
                2,
                serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "e1",
                    "title": "--- /repo/a.txt",
                    "kind": "edit",
                    "status": "completed",
                    "content": [
                        {
                            "type": "diff",
                            "path": "/repo/a.txt",
                            "oldText": "one\n",
                            "newText": "two\n"
                        }
                    ]
                }),
            ),
        ];
        let turns = project_turns(&entries);
        match &turns[1].blocks[0] {
            ContentBlock::ToolUse { input_preview, .. } => {
                let input = input_preview.as_deref().expect("synthesized edit input");
                let v: serde_json::Value = serde_json::from_str(input).unwrap();
                assert_eq!(v["file_path"], "/repo/a.txt");
                assert_eq!(v["old_string"], "one\n");
                assert_eq!(v["new_string"], "two\n");
            }
            other => panic!("expected tool use, got {other:?}"),
        }
    }

    #[test]
    fn plan_updates_collapse_into_one_replaceable_card() {
        let entries = vec![
            prompt(1, "plan it"),
            update(
                2,
                serde_json::json!({
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "step one", "priority": "high", "status": "pending"}
                    ]
                }),
            ),
            update(
                3,
                serde_json::json!({
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "step one", "priority": "high", "status": "completed"},
                        {"content": "step two", "priority": "medium", "status": "pending"}
                    ]
                }),
            ),
        ];
        let turns = project_turns(&entries);
        let plan_blocks: Vec<_> = turns[1]
            .blocks
            .iter()
            .filter(|b| matches!(b, ContentBlock::ToolUse { tool_name, .. } if tool_name == "TodoWrite"))
            .collect();
        assert_eq!(plan_blocks.len(), 1, "the plan card is replaced, not repeated");
        match plan_blocks[0] {
            ContentBlock::ToolUse { input_preview, .. } => {
                let v: serde_json::Value =
                    serde_json::from_str(input_preview.as_deref().unwrap()).unwrap();
                assert_eq!(v["todos"].as_array().unwrap().len(), 2);
                assert_eq!(v["todos"][0]["status"], "completed");
            }
            other => panic!("expected tool use, got {other:?}"),
        }
    }

    #[test]
    fn live_user_echo_does_not_duplicate_the_recorded_prompt() {
        let entries = vec![
            prompt(1, "hello"),
            // The agent echoes the same prompt back before replying.
            update(2, text_chunk("user_message_chunk", "hello")),
            update(3, text_chunk("agent_message_chunk", "hi")),
        ];
        let turns = project_turns(&entries);
        assert_eq!(turns.len(), 2, "echo must not create a second user turn");
        assert!(matches!(turns[0].role, TurnRole::User));
        assert!(matches!(turns[1].role, TurnRole::Assistant));
    }

    #[test]
    fn replayed_transcript_without_prompts_still_yields_user_turns() {
        // `session/load` replays notifications only — no recorded prompts.
        let entries = vec![
            update(1, text_chunk("user_message_chunk", "hello")),
            update(2, text_chunk("agent_message_chunk", "hi")),
            update(3, text_chunk("user_message_chunk", "more")),
            update(4, text_chunk("agent_message_chunk", "ok")),
        ];
        let turns = project_turns(&entries);
        assert_eq!(turns.len(), 4);
        assert!(matches!(turns[0].role, TurnRole::User));
        assert!(matches!(turns[1].role, TurnRole::Assistant));
        assert!(matches!(turns[2].role, TurnRole::User));
        assert!(matches!(turns[3].role, TurnRole::Assistant));
        match &turns[2].blocks[0] {
            ContentBlock::Text { text } => assert_eq!(text, "more"),
            other => panic!("expected text, got {other:?}"),
        }
    }

    /// A message codeg delivered into the running turn (a native steer).
    fn steer(t: u64, text: &str) -> TranscriptEntry {
        TranscriptEntry {
            steer: true,
            ..prompt(t, text)
        }
    }

    fn reported_turn_end(t: u64, duration_ms: u64) -> TranscriptEntry {
        entry(
            t,
            EntryKind::TurnEnd,
            serde_json::json!({
                "stopReason": "end_turn",
                "durationMs": duration_ms,
                "model": "claude-sonnet-5-5",
                "usage": { "inputTokens": 10, "outputTokens": 5 }
            }),
        )
    }

    fn roles(turns: &[MessageTurn]) -> Vec<String> {
        turns.iter().map(|t| format!("{:?}", t.role)).collect()
    }

    /// #892: a steer splits its turn into the reply before it, the steer as a
    /// user turn, and the reply to it — the shape Claude Code's own history
    /// draws. The turn end's `durationMs` spans the whole turn from its prompt,
    /// so the part after the steer is timed from the steer instead; the usage
    /// and model the turn end reports go on that part as they would on the
    /// whole turn.
    #[test]
    fn a_steer_splits_its_turn_and_times_each_part_by_its_own_span() {
        let turns = project_turns(&[
            prompt(1_000, "build the page"),
            update(1_500, text_chunk("agent_message_chunk", "Building.")),
            steer(2_000, "make it blue"),
            update(2_600, text_chunk("agent_message_chunk", "Blue it is.")),
            reported_turn_end(3_000, 1_990),
        ]);
        assert_eq!(roles(&turns), ["User", "Assistant", "User", "Assistant"]);
        assert_eq!(
            block_outline(&turns[2]),
            [("text", String::new(), "make it blue".to_string())]
        );
        assert_eq!(turns[2].timestamp, epoch_ms_to_utc(2_000));
        assert_eq!(turns[1].duration_ms, Some(500));
        assert_eq!(turns[1].usage, None);
        assert_eq!(turns[3].duration_ms, Some(1_000));
        assert_eq!(turns[3].completed_at, Some(epoch_ms_to_utc(3_000)));
        assert_eq!(turns[3].model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(turns[3].usage.as_ref().map(|u| u.output_tokens), Some(5));

        // Each steer starts a part of its own.
        let twice = project_turns(&[
            prompt(1_000, "build the page"),
            update(1_200, text_chunk("agent_message_chunk", "Building.")),
            steer(2_000, "make it blue"),
            update(2_300, text_chunk("agent_message_chunk", "Blue.")),
            steer(3_000, "and bigger"),
            update(3_400, text_chunk("agent_message_chunk", "Bigger.")),
            reported_turn_end(4_000, 2_990),
        ]);
        let durations: Vec<Option<u64>> = twice.iter().map(|t| t.duration_ms).collect();
        assert_eq!(
            durations,
            [None, Some(200), None, Some(300), None, Some(1_000)]
        );

        // Without a steer the turn end's duration stands.
        let plain = project_turns(&[
            prompt(1_000, "build the page"),
            update(1_500, text_chunk("agent_message_chunk", "Built.")),
            reported_turn_end(3_000, 1_990),
        ]);
        assert_eq!(plain[1].duration_ms, Some(1_990));
    }

    /// A steer that lands after the reply's last frame leaves nothing for the
    /// turn end to close. Its usage and model then go on the reply before the
    /// steer — and never on the reply to an earlier prompt.
    #[test]
    fn a_turn_end_after_a_trailing_steer_reports_on_the_reply_before_it() {
        let turns = project_turns(&[
            prompt(1_000, "build the page"),
            update(1_500, text_chunk("agent_message_chunk", "Built.")),
            steer(2_000, "make it blue"),
            steer(2_100, "and bigger"),
            reported_turn_end(2_500, 1_490),
        ]);
        assert_eq!(roles(&turns), ["User", "Assistant", "User", "User"]);
        assert_eq!(turns[1].duration_ms, Some(500));
        assert_eq!(turns[1].model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(turns[1].usage.as_ref().map(|u| u.input_tokens), Some(10));

        let silent = project_turns(&[
            prompt(1_000, "hello"),
            update(1_100, text_chunk("agent_message_chunk", "Hi.")),
            turn_end(1_200),
            prompt(2_000, "build the page"),
            steer(2_500, "make it blue"),
            reported_turn_end(3_000, 990),
        ]);
        // The second prompt's reported spend belongs to its own empty result,
        // never to the reply produced for the first prompt.
        assert_eq!(roles(&silent), ["User", "Assistant", "User", "User", "Assistant"]);
        assert_eq!(silent[1].usage, None);
        assert_eq!(silent[1].model, None);
        assert!(silent[4].blocks.is_empty());
        assert_eq!(silent[4].usage.as_ref().map(|usage| usage.input_tokens), Some(10));
    }

    /// A call the reply started before a steer can report after it: a command
    /// the steer sent to the background reporting back, or a streamed call the
    /// steer cut off failing at the turn's end. The live view keeps one card per
    /// call and updates it in place, so the update goes back to that card
    /// instead of drawing a second one after the steer.
    #[test]
    fn an_update_after_a_steer_goes_back_to_the_card_before_it() {
        let backgrounded = project_turns(&[
            prompt(1_000, "build the page"),
            started_job(1_100),
            update(1_200, text_chunk("agent_message_chunk", "Building.")),
            steer(2_000, "make it blue"),
            job_done(2_100, "job-1"),
            update(2_200, text_chunk("agent_message_chunk", "Blue it is.")),
            turn_end(3_000),
        ]);
        assert_eq!(
            roles(&backgrounded),
            ["User", "Assistant", "User", "Assistant"]
        );
        assert_eq!(
            block_outline(&backgrounded[1]),
            [
                ("call", "job-1".to_string(), "Bash".to_string()),
                ("text", String::new(), "Building.".to_string()),
                ("result", "job-1".to_string(), "done".to_string()),
            ]
        );
        assert_eq!(
            block_outline(&backgrounded[3]),
            [("text", String::new(), "Blue it is.".to_string())]
        );

        let cut_off = project_turns(&[
            prompt(1_000, "build the page"),
            started_job(1_100),
            steer(2_000, "make it blue"),
            update(2_200, text_chunk("agent_message_chunk", "Blue it is.")),
            update(
                2_900,
                serde_json::json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "job-1",
                    "status": "failed",
                    "content": [{ "type": "content", "content": {
                        "type": "text", "text": "Claude stopped this tool call before it ran."
                    } }]
                }),
            ),
            turn_end(3_000),
        ]);
        assert_eq!(
            block_outline(&cut_off[1]),
            [
                ("call", "job-1".to_string(), "Bash".to_string()),
                (
                    "result",
                    "job-1".to_string(),
                    "Claude stopped this tool call before it ran.".to_string()
                ),
            ]
        );
        assert_eq!(
            block_outline(&cut_off[3]),
            [("text", String::new(), "Blue it is.".to_string())]
        );
    }

    /// The reach back stops at the prompt that opened the running turn: an
    /// update from an earlier turn's call is drawn by the live view as a card
    /// of the running turn, so it stays one. A user chunk the agent echoes
    /// mid-turn splits a turn the way a steer does, and the update goes back
    /// across it as well — the live view draws no user chunk at all and keeps
    /// the card where it was. A replay records no prompts, so nothing reaches
    /// back there.
    #[test]
    fn an_update_reaches_back_only_within_the_running_prompts_turn() {
        let earlier_turn = project_turns(&[
            prompt(1_000, "run it in the background"),
            started_job(1_100),
            turn_end(1_300),
            prompt(2_000, "make it blue"),
            steer(2_100, "and bigger"),
            job_done(2_200, "job-1"),
            turn_end(2_300),
        ]);
        assert_eq!(
            block_outline(&earlier_turn[1]),
            [("call", "job-1".to_string(), "Bash".to_string())]
        );
        assert_eq!(
            block_outline(&earlier_turn[4]),
            [
                ("call", "job-1".to_string(), "tool".to_string()),
                ("result", "job-1".to_string(), "done".to_string()),
            ]
        );

        let echoed = project_turns(&[
            prompt(1_000, "build the page"),
            started_job(1_100),
            update(1_200, text_chunk("user_message_chunk", "make it blue")),
            update(1_300, text_chunk("agent_message_chunk", "Blue it is.")),
            job_done(1_400, "job-1"),
            turn_end(1_500),
        ]);
        assert_eq!(roles(&echoed), ["User", "Assistant", "User", "Assistant"]);
        assert_eq!(
            block_outline(&echoed[1]),
            [
                ("call", "job-1".to_string(), "Bash".to_string()),
                ("result", "job-1".to_string(), "done".to_string()),
            ]
        );

        let replay = project_turns(&[
            update(1_000, text_chunk("user_message_chunk", "build the page")),
            started_job(1_100),
            update(1_200, text_chunk("user_message_chunk", "make it blue")),
            job_done(1_300, "job-1"),
        ]);
        assert_eq!(roles(&replay), ["User", "Assistant", "User", "Assistant"]);
        assert_eq!(
            block_outline(&replay[3]),
            [
                ("call", "job-1".to_string(), "tool".to_string()),
                ("result", "job-1".to_string(), "done".to_string()),
            ]
        );
    }

    /// A transcript written before steers were marked has no mid-turn prompt
    /// to mark — but an unmarked prompt still opens a turn of its own, as it
    /// always did.
    #[test]
    fn an_unmarked_prompt_still_opens_a_turn() {
        let turns = project_turns(&[
            prompt(1_000, "first"),
            update(1_100, text_chunk("agent_message_chunk", "One.")),
            prompt(2_000, "second"),
            update(2_100, text_chunk("agent_message_chunk", "Two.")),
            reported_turn_end(3_000, 777),
        ]);
        assert_eq!(roles(&turns), ["User", "Assistant", "User", "Assistant"]);
        assert_eq!(turns[3].duration_ms, Some(777));
    }

    /// The marker is a field only a steer carries: an ordinary entry writes it
    /// not at all, so files stay as they were, and a reader that predates it
    /// reads a steer as an ordinary prompt.
    #[test]
    fn the_steer_marker_is_written_only_on_steers() {
        let plain = serde_json::to_value(prompt(1, "hi")).unwrap();
        assert!(plain.get("s").is_none(), "{plain}");
        let marked = serde_json::to_value(steer(1, "hi")).unwrap();
        assert_eq!(marked["s"], serde_json::json!(true));
        let read: TranscriptEntry = serde_json::from_value(marked).unwrap();
        assert!(read.steer);
        let legacy: TranscriptEntry =
            serde_json::from_str(r#"{"t":1,"k":"prompt","p":[{"type":"text","text":"hi"}]}"#)
                .unwrap();
        assert!(!legacy.steer);
    }

    #[test]
    fn turn_end_usage_feeds_turn_and_session_stats() {
        let entries = vec![
            prompt(1, "hi"),
            update(2, text_chunk("agent_message_chunk", "yo")),
            entry(
                5,
                EntryKind::TurnEnd,
                serde_json::json!({
                    "stopReason": "end_turn",
                    "durationMs": 42,
                    "model": "some-model",
                    "usage": { "inputTokens": 10, "outputTokens": 5 }
                }),
            ),
        ];
        let turns = project_turns(&entries);
        let assistant = &turns[1];
        assert_eq!(assistant.duration_ms, Some(42));
        assert_eq!(assistant.model.as_deref(), Some("some-model"));
        let usage = assistant.usage.as_ref().expect("usage recorded");
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 5);

        let stats = session_stats(&turns).expect("stats");
        assert_eq!(stats.total_tokens, Some(15));
        assert_eq!(stats.total_duration_ms, 42);
    }

    #[test]
    fn acp_cache_counters_have_precedence_and_are_not_subtracted_twice() {
        let usage = parse_usage(&serde_json::json!({
            "inputTokens":180,"outputTokens":350,"cachedReadTokens":900,"cachedWriteTokens":120,
            "cacheReadInputTokens":9999,"cacheCreationInputTokens":9999,"thoughtTokens":200
        }))
        .unwrap();
        assert_eq!(usage.input_tokens, 180);
        assert_eq!(usage.output_tokens, 350);
        assert_eq!(usage.cache_read_input_tokens, 900);
        assert_eq!(usage.cache_creation_input_tokens, 120);
        let cache_only = parse_usage(&serde_json::json!({"cachedReadTokens":42})).unwrap();
        assert_eq!(cache_only.cache_read_input_tokens, 42);
        assert_eq!(cache_only.input_tokens, 0);
        let canonical_zero = parse_usage(
            &serde_json::json!({"outputTokens":1,"cachedReadTokens":0,"cacheReadInputTokens":9999}),
        )
        .unwrap();
        assert_eq!(canonical_zero.cache_read_input_tokens, 0);
        for legacy in [
            serde_json::json!({"cacheReadInputTokens":2,"cacheCreationInputTokens":3}),
            serde_json::json!({"cache_read_input_tokens":2,"cache_creation_input_tokens":3}),
        ] {
            let usage = parse_usage(&legacy).unwrap();
            assert_eq!(
                (
                    usage.cache_read_input_tokens,
                    usage.cache_creation_input_tokens
                ),
                (2, 3)
            );
        }
    }

    /// The write-side whitelist and the read-side match arms are two
    /// hand-maintained views of one set. This asserts they agree by RUNNING the
    /// projection over each variant rather than by restating either list, so
    /// teaching `apply_update` a new variant without whitelisting it (or the
    /// reverse) fails here instead of silently costing that content forever.
    #[test]
    fn recorded_updates_are_exactly_the_ones_the_projection_reads() {
        let samples = [
            text_chunk("user_message_chunk", "hi"),
            text_chunk("agent_message_chunk", "hi"),
            text_chunk("agent_thought_chunk", "hmm"),
            serde_json::json!({
                "sessionUpdate": "tool_call", "toolCallId": "c", "title": "Bash",
                "kind": "execute", "status": "pending"
            }),
            serde_json::json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "completed"
            }),
            serde_json::json!({
                "sessionUpdate": "plan",
                "entries": [{"content": "step", "priority": "high", "status": "pending"}]
            }),
            serde_json::json!({"sessionUpdate": "usage_update", "used": 1, "size": 2}),
            serde_json::json!({
                "sessionUpdate": "compaction_update", "compactionId": "cmp", "status": "in_progress"
            }),
            serde_json::json!({
                "sessionUpdate": "compaction_summary_chunk", "compactionId": "cmp",
                "content": {"type": "text", "text": "kept"}
            }),
            // Not conversation content — the ones the filter exists for.
            serde_json::json!({"sessionUpdate": "available_commands_update", "availableCommands": []}),
            serde_json::json!({"sessionUpdate": "current_mode_update", "currentModeId": "ask"}),
            serde_json::json!({"sessionUpdate": "config_option_update", "configOptions": []}),
            serde_json::json!({"sessionUpdate": "session_info_update"}),
        ];
        for payload in samples {
            // Deserializing first also proves the sample really is the variant
            // it claims to be: a typo'd payload would otherwise pass as "not
            // recorded, not read" and assert nothing.
            let parsed: SessionUpdate = serde_json::from_value(payload.clone())
                .unwrap_or_else(|e| panic!("sample is not a valid SessionUpdate: {payload} ({e})"));
            let entry = [update(1, payload.clone())];
            let read = !project_turns(&entry).is_empty()
                || latest_context_window(&entry) != (None, None);
            assert_eq!(
                is_recorded_update(&parsed),
                read,
                "whitelist and projection disagree about {payload}"
            );
        }
    }

    /// A compaction keeps its card on reopen: one per compaction, with the
    /// summary however it came, and how it ended.
    #[test]
    fn a_compaction_is_one_card_with_its_summary_and_outcome() {
        let frame = |status: &str| {
            serde_json::json!({
                "sessionUpdate": "compaction_update", "compactionId": "cmp", "status": status
            })
        };
        let chunk = |text: &str| {
            serde_json::json!({
                "sessionUpdate": "compaction_summary_chunk", "compactionId": "cmp",
                "content": {"type": "text", "text": text}
            })
        };
        let card = |frames: Vec<serde_json::Value>| {
            let mut entries = vec![prompt(1, "/compact")];
            entries.extend(frames.into_iter().map(|frame| update(2, frame)));
            let turns = project_turns(&entries);
            let [ContentBlock::ToolUse {
                tool_name,
                status: Some(status),
                meta: Some(meta),
                ..
            }, ContentBlock::ToolResult { output_preview, .. }] = turns[1].blocks.as_slice()
            else {
                panic!("expected one card, got {:?}", turns[1].blocks);
            };
            assert_eq!(tool_name, "context_compaction");
            (
                status.clone(),
                meta["contextCompaction"].clone(),
                output_preview.clone(),
            )
        };

        let version_1 = serde_json::json!({"version": 1});
        assert_eq!(
            card(vec![frame("in_progress"), chunk("kept "), chunk("this"), frame("completed")]),
            ("completed".into(), version_1.clone(), Some("kept this".into()))
        );
        assert_eq!(
            card(vec![chunk("first word")]),
            ("in_progress".into(), version_1.clone(), Some("first word".into()))
        );
        let mut cleared = frame("completed");
        cleared["summary"] = serde_json::Value::Null;
        assert_eq!(
            card(vec![frame("in_progress"), chunk("draft"), cleared]),
            ("completed".into(), version_1.clone(), Some(String::new()))
        );
        let mut whole = frame("completed");
        whole["summary"] = serde_json::json!([{"type": "text", "text": "all of it"}]);
        assert_eq!(
            card(vec![whole]),
            ("completed".into(), version_1.clone(), Some("all of it".into()))
        );
        assert_eq!(
            card(vec![frame("in_progress"), frame("completed")]),
            ("completed".into(), version_1, None)
        );
        assert_eq!(
            card(vec![frame("cancelled")]),
            (
                "cancelled".into(),
                serde_json::json!({"version": 1, "cancelled": true}),
                None
            )
        );
        let mut failed = frame("failed");
        failed["error"] = "no room".into();
        assert_eq!(
            card(vec![failed]),
            (
                "failed".into(),
                serde_json::json!({"version": 1, "error": "no room"}),
                None
            )
        );
    }

    #[test]
    fn the_last_usage_update_becomes_the_context_window_footer() {
        let entries = vec![
            prompt(1, "hi"),
            update(2, serde_json::json!({"sessionUpdate":"usage_update","used":100,"size":1000})),
            update(3, text_chunk("agent_message_chunk", "ok")),
            update(4, serde_json::json!({"sessionUpdate":"usage_update","used":250,"size":1000})),
        ];
        assert_eq!(latest_context_window(&entries), (Some(250), Some(1000)));
        // Occupancy is NOT a turn's token usage: recording it must not put
        // invented numbers on the turns.
        assert!(project_turns(&entries).iter().all(|t| t.usage.is_none()));

        // A window of zero is an agent reporting nothing, not a reading.
        let zero = [update(5, serde_json::json!({"sessionUpdate":"usage_update","used":9,"size":0}))];
        assert_eq!(latest_context_window(&zero), (None, None));
        assert_eq!(latest_context_window(&[prompt(1, "hi")]), (None, None));
    }

    #[test]
    fn unparsable_updates_are_skipped_without_losing_neighbours() {
        let entries = vec![
            prompt(1, "hi"),
            update(2, serde_json::json!({"sessionUpdate": "from_the_future"})),
            update(3, text_chunk("agent_message_chunk", "still here")),
        ];
        let turns = project_turns(&entries);
        assert_eq!(turns.len(), 2);
        match &turns[1].blocks[0] {
            ContentBlock::Text { text } => assert_eq!(text, "still here"),
            other => panic!("expected text, got {other:?}"),
        }
    }

    fn temp_root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codeg-acp-native-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_a_session_end_to_end_from_disk() {
        let root = temp_root();
        let agent = AgentType::custom("acp-native-e2e").unwrap();
        let dir = "acp-native-e2e";
        crate::acp_transcript::append_line_in(
            &root,
            dir,
            "sess1",
            &serde_json::to_string(&TranscriptHeader::new(
                "custom:acp-native-e2e",
                "sess1",
                "/repo/project",
                1_750_000_000_000,
            ))
            .unwrap(),
        );
        for e in [
            prompt(1_750_000_000_100, "build the thing"),
            update(1_750_000_000_200, text_chunk("agent_message_chunk", "done")),
            update(
                1_750_000_000_300,
                serde_json::json!({"sessionUpdate":"usage_update","used":3_000,"size":200_000}),
            ),
        ] {
            crate::acp_transcript::append_line_in(
                &root,
                dir,
                "sess1",
                &serde_json::to_string(&e).unwrap(),
            );
        }

        let parser = AcpNativeParser::new_in(agent, root.clone());
        let detail = parser.get_conversation("sess1").expect("found");
        assert_eq!(detail.summary.id, "sess1");
        assert_eq!(detail.summary.agent_type, agent);
        assert_eq!(detail.summary.folder_path.as_deref(), Some("/repo/project"));
        assert_eq!(detail.summary.folder_name.as_deref(), Some("project"));
        assert_eq!(detail.summary.title.as_deref(), Some("build the thing"));
        assert_eq!(detail.summary.message_count, 1);
        assert_eq!(detail.turns.len(), 2);
        // The recorded `usage_update` reaches the session footer's
        // context-window gauge, which was unreachable for custom agents before.
        let stats = detail.session_stats.as_ref().expect("stats");
        assert_eq!(stats.context_window_used_tokens, Some(3_000));
        assert_eq!(stats.context_window_max_tokens, Some(200_000));
        assert_eq!(stats.context_window_usage_percent, Some(1.5));

        let listed = parser.list_conversations().expect("listed");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "sess1");

        assert!(matches!(
            parser.get_conversation("missing"),
            Err(ParseError::ConversationNotFound(_))
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn custom_traecli_history_is_enriched_from_its_native_usage_record() {
        let transcript_dir = tempfile::tempdir().unwrap();
        let native_dir = tempfile::tempdir().unwrap();
        let session_id = "01a13673-cfd5-7c23-bc00-ce5be75fd42b";
        let agent = AgentType::custom("traecli").unwrap();
        let agent_dir = crate::acp::registry::registry_id_for(agent);

        let header = TranscriptHeader::new(
            "custom:traecli",
            session_id,
            "/workspace",
            1_791_914_922_197,
        );
        acp_transcript::record_header_in(transcript_dir.path(), agent_dir, &header)
            .await
            .unwrap();
        for (kind, payload) in [
            (
                EntryKind::Prompt,
                serde_json::json!([{"type":"text","text":"hello"}]),
            ),
            (
                EntryKind::Update,
                serde_json::json!({
                    "sessionUpdate":"agent_message_chunk",
                    "content":{"type":"text","text":"done"}
                }),
            ),
            (
                EntryKind::Update,
                serde_json::json!({
                    "sessionUpdate":"usage_update",
                    "used":20_584,
                    "size":760_000
                }),
            ),
            (
                EntryKind::TurnEnd,
                serde_json::json!({
                    "stopReason":"end_turn",
                    "durationMs":3_497,
                    "model":"gpt-5.6-sol"
                }),
            ),
        ] {
            acp_transcript::record_entry_in(
                transcript_dir.path(),
                agent_dir,
                session_id,
                kind,
                payload,
            )
            .await
            .unwrap();
        }

        let day = native_dir.path().join("2026/10/14");
        std::fs::create_dir_all(&day).unwrap();
        let rollout = day.join(format!(
            "rollout-2026-10-14T02-08-42-{session_id}.jsonl"
        ));
        std::fs::write(
            rollout,
            serde_json::json!({
                "timestamp":"2026-10-13T18:08:45.732Z",
                "type":"token_usage_record",
                "payload":{
                    "thread_id":session_id,
                    "session_id":session_id,
                    "turn_id":"turn-1",
                    "response_id":"resp-1",
                    "usage":{
                        "input_tokens":20_454,
                        "cache_creation_input_tokens":128,
                        "cached_input_tokens":19_968,
                        "output_tokens":130,
                        "reasoning_output_tokens":24,
                        "total_tokens":20_584
                    }
                }
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        let parser = AcpNativeParser::new_in_with_trae_sessions(
            agent,
            transcript_dir.path().to_path_buf(),
            native_dir.path().to_path_buf(),
        );
        let detail = parser.get_conversation(session_id).unwrap();
        let usage = detail.turns[1].usage.as_ref().unwrap();
        assert_eq!(usage.input_tokens, 358);
        assert_eq!(usage.cache_creation_input_tokens, 128);
        assert_eq!(usage.cache_read_input_tokens, 19_968);
        assert_eq!(usage.output_tokens, 130);
        let stats = detail.session_stats.unwrap();
        assert_eq!(stats.total_tokens, Some(20_584));
        assert_eq!(stats.context_window_used_tokens, Some(20_584));
        assert_eq!(stats.context_window_max_tokens, Some(760_000));
    }

    /// A turn end that reports a duration but no tokens — what most ACP agents
    /// send — keeps its duration in the session footer, whether or not the
    /// agent has a native store to read usage from.
    #[tokio::test]
    async fn a_duration_only_turn_keeps_its_session_stats() {
        async fn record_duration_only_turn(root: &Path, agent: AgentType, session_id: &str) {
            let agent_dir = crate::acp::registry::registry_id_for(agent);
            let header =
                TranscriptHeader::new(&agent.as_wire(), session_id, "/workspace", 1_791_914_922_197);
            acp_transcript::record_header_in(root, agent_dir, &header)
                .await
                .unwrap();
            for (kind, payload) in [
                (
                    EntryKind::Prompt,
                    serde_json::json!([{"type":"text","text":"hello"}]),
                ),
                (
                    EntryKind::Update,
                    serde_json::json!({
                        "sessionUpdate":"agent_message_chunk",
                        "content":{"type":"text","text":"done"}
                    }),
                ),
                (
                    EntryKind::TurnEnd,
                    serde_json::json!({"stopReason":"end_turn","durationMs":3_000}),
                ),
            ] {
                acp_transcript::record_entry_in(root, agent_dir, session_id, kind, payload)
                    .await
                    .unwrap();
            }
        }

        let session_id = "01a13673-cfd5-7c23-bc00-ce5be75fd42c";
        let plain = AgentType::custom("plain-agent").unwrap();
        let traecli = AgentType::custom("traecli").unwrap();
        let transcripts = tempfile::tempdir().unwrap();
        // TRAE's native store, holding no rollout for this session.
        let native = tempfile::tempdir().unwrap();
        record_duration_only_turn(transcripts.path(), plain, session_id).await;
        record_duration_only_turn(transcripts.path(), traecli, session_id).await;

        for parser in [
            AcpNativeParser::new_in(plain, transcripts.path().to_path_buf()),
            AcpNativeParser::new_in_with_trae_sessions(
                traecli,
                transcripts.path().to_path_buf(),
                native.path().to_path_buf(),
            ),
        ] {
            let stats = parser
                .get_conversation(session_id)
                .unwrap()
                .session_stats
                .expect("a duration-only turn still has session stats");
            assert_eq!(stats.total_duration_ms, 3_000);
            assert!(stats.total_usage.is_none());
            assert_eq!(stats.total_tokens, None);
        }
    }

    #[test]
    fn a_session_opened_but_never_used_is_not_listed() {
        // Opening a conversation writes the ACP header before the user has
        // typed anything. Closing it there must not leave an untitled,
        // zero-turn row in the list.
        let root = temp_root();
        let agent = AgentType::custom("acp-native-empty").unwrap();
        let dir = "acp-native-empty";
        crate::acp_transcript::append_line_in(
            &root,
            dir,
            "never-used",
            &serde_json::to_string(&TranscriptHeader::new(
                "custom:acp-native-empty",
                "never-used",
                "/repo",
                1_750_000_000_000,
            ))
            .unwrap(),
        );
        let parser = AcpNativeParser::new_in(agent, root.clone());
        assert!(parser.list_conversations().expect("listed").is_empty());

        // One prompt is enough to make it a real conversation.
        crate::acp_transcript::append_line_in(
            &root,
            dir,
            "never-used",
            &serde_json::to_string(&prompt(1_750_000_000_100, "hello")).unwrap(),
        );
        assert_eq!(parser.list_conversations().expect("listed").len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_session_restarted_after_the_agent_forgot_it_reads_as_one_conversation() {
        // The agent kept its sessions in memory, so reopening the conversation
        // failed `session/load` and codeg opened `sess-new` for the same
        // conversation, linked back to `sess-old`. Both halves must render as
        // one history, listed once.
        let root = temp_root();
        let agent = AgentType::custom("acp-native-chain").unwrap();
        let dir = "acp-native-chain";
        let write = |session: &str, lines: Vec<String>| {
            for line in lines {
                crate::acp_transcript::append_line_in(&root, dir, session, &line);
            }
        };

        write(
            "sess-old",
            vec![
                serde_json::to_string(&TranscriptHeader::new(
                    "custom:acp-native-chain",
                    "sess-old",
                    "/repo/project",
                    1_750_000_000_000,
                ))
                .unwrap(),
                serde_json::to_string(&prompt(1_750_000_000_100, "first question")).unwrap(),
                serde_json::to_string(&update(
                    1_750_000_000_200,
                    text_chunk("agent_message_chunk", "first answer"),
                ))
                .unwrap(),
            ],
        );
        write(
            "sess-new",
            vec![
                serde_json::to_string(
                    &TranscriptHeader::new(
                        "custom:acp-native-chain",
                        "sess-new",
                        // A different cwd on purpose: the conversation's folder
                        // must come from where it actually started.
                        "/somewhere/else",
                        1_750_000_900_000,
                    )
                    .continuing("sess-old"),
                )
                .unwrap(),
                serde_json::to_string(&prompt(1_750_000_900_100, "follow up")).unwrap(),
                serde_json::to_string(&update(
                    1_750_000_900_200,
                    text_chunk("agent_message_chunk", "second answer"),
                ))
                .unwrap(),
            ],
        );

        let parser = AcpNativeParser::new_in(agent, root.clone());
        let detail = parser.get_conversation("sess-new").expect("found");
        assert_eq!(detail.turns.len(), 4, "both halves of the history render");
        assert_eq!(detail.summary.message_count, 2);
        assert_eq!(
            detail.summary.title.as_deref(),
            Some("first question"),
            "the title still comes from the conversation's first prompt"
        );
        assert_eq!(detail.summary.folder_path.as_deref(), Some("/repo/project"));

        // Listed once, under the head of the chain.
        let listed = parser.list_conversations().expect("listed");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "sess-new");
        assert_eq!(listed[0].message_count, 2);

        // The old id keeps resolving to its own prefix — a detail fetch that
        // races the `external_id` update still shows history, never an error.
        let old = parser.get_conversation("sess-old").expect("still readable");
        assert_eq!(old.turns.len(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---- items (`read_events`) ----

    fn ended(t: u64, stop_reason: &str) -> TranscriptEntry {
        entry(
            t,
            EntryKind::TurnEnd,
            serde_json::json!({ "stopReason": stop_reason }),
        )
    }

    fn message_chunk(kind: &str, message_id: &str, text: &str) -> serde_json::Value {
        serde_json::json!({
            "sessionUpdate": kind,
            "messageId": message_id,
            "content": { "type": "text", "text": text }
        })
    }

    fn items_of(entries: &[TranscriptEntry]) -> Vec<AgentEvent> {
        events_from_chain(
            AgentType::ZCode,
            "seg",
            vec![("sess".to_string(), entries.to_vec())],
        )
    }

    fn upserted(events: &[AgentEvent]) -> Vec<&Item> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ItemUpsert { item } => Some(item),
                _ => None,
            })
            .collect()
    }

    fn turn_origins(events: &[AgentEvent]) -> Vec<codeg_protocol::agent::TurnOrigin> {
        events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnStarted { origin, .. } => Some(*origin),
                _ => None,
            })
            .collect()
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

    fn tool_call_ids(events: &[AgentEvent]) -> Vec<&str> {
        upserted(events)
            .into_iter()
            .filter(|item| matches!(item.body, ItemBody::ToolCall(_)))
            .map(|item| item.id.as_str())
            .collect()
    }

    fn a_tool_round_trip() -> Vec<TranscriptEntry> {
        vec![
            prompt(1, "run it"),
            update(
                2,
                serde_json::json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call-1",
                    "title": "Bash",
                    "kind": "execute",
                    "status": "pending",
                    "rawInput": { "command": "ls" }
                }),
            ),
            update(
                3,
                serde_json::json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "call-1",
                    "status": "completed",
                    "content": [
                        { "type": "content", "content": { "type": "text", "text": "a.txt" } }
                    ]
                }),
            ),
            ended(4, "end_turn"),
            prompt(5, "thanks"),
            update(6, text_chunk("agent_message_chunk", "Welcome.")),
            ended(7, "end_turn"),
        ]
    }

    #[test]
    fn items_bracket_each_turn_and_pair_a_tool_call_with_its_result() {
        let events = items_of(&a_tool_round_trip());
        assert!(matches!(events.first(), Some(AgentEvent::TurnStarted { .. })));
        assert!(matches!(events.last(), Some(AgentEvent::TurnCompleted { .. })));
        assert_eq!(turn_origins(&events).len(), 2, "one turn.started per turn");
        assert_eq!(
            turn_ends(&events),
            [(StopReason::EndTurn, None), (StopReason::EndTurn, None)]
        );
        // Two prompts, the call and the reply: the result has no item.
        let items = upserted(&events);
        assert_eq!(items.len(), 4);
        let calls: Vec<_> = items
            .iter()
            .filter_map(|item| match &item.body {
                ItemBody::ToolCall(call) => Some((item.id.as_str(), call)),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].0.ends_with(":tool:call-1"), "{}", calls[0].0);
        assert_eq!(calls[0].1.output.as_deref(), Some("a.txt"));
    }

    #[test]
    fn items_are_the_same_on_every_read() {
        let entries = a_tool_round_trip();
        assert_eq!(items_of(&entries), items_of(&entries));
    }

    #[test]
    fn blocks_an_acp_message_opened_are_keyed_by_its_message_id() {
        let events = items_of(&[
            prompt(1, "think first"),
            update(2, message_chunk("agent_thought_chunk", "msg-1", "Hmm, ")),
            update(3, message_chunk("agent_thought_chunk", "msg-1", "let me see.")),
            update(4, message_chunk("agent_message_chunk", "msg-1", "Done.")),
            ended(5, "end_turn"),
        ]);
        let ids: Vec<&str> = upserted(&events)
            .into_iter()
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(ids.len(), 3, "{ids:?}");
        assert!(ids[0].ends_with(":p:acp-0:0"), "a prompt is positional: {ids:?}");
        assert!(ids[1].ends_with(":m:msg-1:0"), "{ids:?}");
        assert!(ids[2].ends_with(":m:msg-1:1"), "{ids:?}");
    }

    /// The positional `p:` namespace never meets an agent's `messageId`, even
    /// one that reads like a turn's own id.
    #[test]
    fn a_positional_id_never_collides_with_an_acp_message_id() {
        let events = items_of(&[
            prompt(1, "hi"),
            update(2, message_chunk("agent_message_chunk", "acp-0", "Hello.")),
            ended(3, "end_turn"),
        ]);
        let ids: Vec<&str> = upserted(&events)
            .into_iter()
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids[0].ends_with(":p:acp-0:0"), "{ids:?}");
        assert!(ids[1].ends_with(":m:acp-0:0"), "{ids:?}");
    }

    /// The detail draws an update for an earlier turn's call as a card of the
    /// running turn. As items it is the same call: the update completes the
    /// first card's item, which keeps the input it started with.
    #[test]
    fn a_later_update_for_an_earlier_turns_call_completes_its_item() {
        let entries = [
            prompt(1_000, "run it in the background"),
            started_job(1_100),
            ended(1_300, "end_turn"),
            prompt(2_000, "is it done?"),
            job_done(2_200, "job-1"),
            ended(2_300, "end_turn"),
        ];
        let events = items_of(&entries);
        let calls: Vec<&Item> = upserted(&events)
            .into_iter()
            .filter(|item| matches!(item.body, ItemBody::ToolCall(_)))
            .collect();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].id.as_str().ends_with(":tool:job-1"), "{calls:?}");
        assert_eq!(calls[0].status, codeg_protocol::agent::ItemStatus::Completed);
        let ItemBody::ToolCall(call) = &calls[0].body else {
            unreachable!()
        };
        assert_eq!(call.name, "Bash");
        assert_eq!(
            call.input,
            Some(serde_json::json!({ "command": "sleep 30 && echo done" }))
        );
        assert_eq!(call.output.as_deref(), Some("done"));
        // The detail still draws the second card.
        let turns = project_turns(&entries);
        assert_eq!(
            block_outline(&turns[3]),
            [
                ("call", "job-1".to_string(), "tool".to_string()),
                ("result", "job-1".to_string(), "done".to_string()),
            ]
        );
    }

    #[test]
    fn a_recorded_stop_reason_says_how_its_turn_ended() {
        let events = items_of(&[
            prompt(1, "go"),
            update(2, text_chunk("agent_message_chunk", "Working")),
            ended(3, "cancelled"),
            prompt(4, "again"),
            ended(5, "rejected"),
            prompt(6, "once more"),
            steer(7, "and faster"),
            update(8, text_chunk("agent_message_chunk", "Done.")),
            ended(9, "max_tokens"),
        ]);
        assert_eq!(
            turn_ends(&events),
            [
                (StopReason::Cancelled, None),
                (StopReason::Error, Some(FailureClass::Request)),
                // The steer opens a turn of its own, and the end the prompt's
                // turn recorded is the end of that last part.
                (StopReason::EndTurn, None),
                (StopReason::MaxTokens, None),
            ]
        );
    }

    #[test]
    fn an_empty_turn_ends_in_its_failure() {
        let events = items_of(&[prompt(1, "go"), ended(2, "empty")]);
        let ends: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TurnCompleted {
                    stop_reason,
                    failure,
                    ..
                } => Some((*stop_reason, failure.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, StopReason::Error);
        let failure = ends[0].1.as_ref().expect("a failure");
        assert_eq!(failure.class, FailureClass::Other);
        assert_eq!(failure.native_code.as_deref(), Some("empty"));
    }

    /// A chain whose prompt an earlier session holds starts on the reply: the
    /// turn end still says how that leading turn ended.
    #[test]
    fn a_turn_end_with_no_recorded_prompt_ends_its_turn() {
        let events = items_of(&[
            update(1, text_chunk("agent_message_chunk", "Working")),
            ended(2, "cancelled"),
            prompt(3, "again"),
            update(4, text_chunk("agent_message_chunk", "Done.")),
            ended(5, "end_turn"),
        ]);
        assert_eq!(
            turn_ends(&events),
            [(StopReason::Cancelled, None), (StopReason::EndTurn, None)]
        );
    }

    /// A turn end is a boundary whether or not its turn drew a reply: what the
    /// agent does after a prompt it cancelled or rejected is its own turn.
    #[test]
    fn work_after_a_turn_that_drew_no_reply_is_an_agent_turn() {
        use codeg_protocol::agent::TurnOrigin;

        for stop_reason in ["cancelled", "rejected"] {
            let events = items_of(&[
                prompt(1_000, "go"),
                ended(1_100, stop_reason),
                update(5_000, text_chunk("agent_message_chunk", "The job finished.")),
            ]);
            assert_eq!(
                turn_origins(&events),
                [TurnOrigin::Prompt, TurnOrigin::Agent],
                "{stop_reason}"
            );
            assert_eq!(turn_ends(&events)[1], (StopReason::EndTurn, None));
        }
    }

    /// A user message relayed between two prompts (another client's) opens the
    /// turn the agent's reply to it is in.
    #[test]
    fn a_reply_to_a_relayed_user_message_is_its_turn() {
        use codeg_protocol::agent::TurnOrigin;

        let events = items_of(&[
            prompt(1_000, "hi"),
            update(1_100, text_chunk("agent_message_chunk", "Hello.")),
            ended(1_200, "end_turn"),
            update(5_000, text_chunk("user_message_chunk", "from my phone")),
            update(5_100, text_chunk("agent_message_chunk", "Got it.")),
        ]);
        assert_eq!(
            turn_origins(&events),
            [TurnOrigin::Prompt, TurnOrigin::Prompt]
        );
        assert_eq!(upserted(&events).len(), 4);
    }

    #[test]
    fn work_the_agent_does_between_prompts_is_an_agent_turn() {
        use codeg_protocol::agent::TurnOrigin;

        let events = items_of(&[
            prompt(1_000, "start the job"),
            update(1_100, text_chunk("agent_message_chunk", "Started.")),
            turn_end(1_200),
            update(5_000, text_chunk("agent_message_chunk", "The job finished.")),
            prompt(9_000, "thanks"),
            update(9_100, text_chunk("agent_message_chunk", "Welcome.")),
            turn_end(9_200),
        ]);
        assert_eq!(
            turn_origins(&events),
            [TurnOrigin::Prompt, TurnOrigin::Agent, TurnOrigin::Prompt]
        );
        assert_eq!(turn_ends(&events).len(), 3);
        // Two prompts and three replies; what opens the agent's turn is no item.
        assert_eq!(upserted(&events).len(), 5);
    }

    #[test]
    fn a_plan_card_is_a_todo_item() {
        let events = items_of(&[
            prompt(1, "plan it"),
            update(
                2,
                serde_json::json!({
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "step one", "priority": "high", "status": "completed"},
                        {"content": "step two", "priority": "medium", "status": "in_progress"}
                    ]
                }),
            ),
            ended(3, "end_turn"),
        ]);
        let todos: Vec<&Vec<TodoEntry>> = upserted(&events)
            .into_iter()
            .filter_map(|item| match &item.body {
                ItemBody::Todo { entries } => Some(entries),
                _ => None,
            })
            .collect();
        assert_eq!(todos.len(), 1);
        assert_eq!(
            *todos[0],
            vec![
                TodoEntry {
                    content: "step one".to_string(),
                    status: TodoStatus::Completed,
                },
                TodoEntry {
                    content: "step two".to_string(),
                    status: TodoStatus::InProgress,
                },
            ]
        );
        assert!(tool_call_ids(&events).is_empty());
    }

    /// Two sessions of one chain can each send a fresh call under the same
    /// `toolCallId`: they are two calls, and an update reaches back only to
    /// its own session's card.
    #[test]
    fn each_sessions_calls_are_its_own_items() {
        let old = || {
            (
                "sess-old".to_string(),
                vec![
                    prompt(1_000, "run it"),
                    started_job(1_100),
                    ended(1_200, "end_turn"),
                ],
            )
        };
        let outputs = |events: &[AgentEvent]| -> Vec<(String, Option<String>)> {
            upserted(events)
                .into_iter()
                .filter_map(|item| match &item.body {
                    ItemBody::ToolCall(call) => {
                        Some((item.id.as_str().to_string(), call.output.clone()))
                    }
                    _ => None,
                })
                .collect()
        };

        let fresh = events_from_chain(
            AgentType::ZCode,
            "seg",
            vec![
                old(),
                (
                    "sess-new".to_string(),
                    vec![
                        prompt(2_000, "run it again"),
                        started_job(2_100),
                        job_done(2_200, "job-1"),
                        ended(2_300, "end_turn"),
                    ],
                ),
            ],
        );
        let calls = outputs(&fresh);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(calls[0].0.ends_with(":sess-old:tool:job-1"), "{calls:?}");
        assert_eq!(calls[0].1, None);
        assert!(calls[1].0.ends_with(":sess-new:tool:job-1"), "{calls:?}");
        assert_eq!(calls[1].1.as_deref(), Some("done"));

        let update_only = events_from_chain(
            AgentType::ZCode,
            "seg",
            vec![
                old(),
                (
                    "sess-new".to_string(),
                    vec![
                        prompt(2_000, "done yet?"),
                        job_done(2_100, "job-1"),
                        ended(2_200, "end_turn"),
                    ],
                ),
            ],
        );
        let calls = outputs(&update_only);
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert_eq!(calls[0].1, None, "the old session's card is not reached");
        assert!(calls[1].0.ends_with(":sess-new:tool:job-1"), "{calls:?}");
        assert_eq!(calls[1].1.as_deref(), Some("done"));
    }

    /// After a turn end, a user message relayed from another client is a
    /// message of its own: it opens the turn its reply is in, not the closed
    /// prompt's.
    #[test]
    fn a_user_message_relayed_after_a_closed_prompt_opens_its_own_turn() {
        use codeg_protocol::agent::TurnOrigin;

        let entries = [
            prompt(1_000, "go"),
            ended(1_100, "cancelled"),
            update(2_000, text_chunk("user_message_chunk", "from my phone")),
            update(2_100, text_chunk("agent_message_chunk", "On it.")),
        ];
        let events = items_of(&entries);
        assert_eq!(
            turn_origins(&events),
            [TurnOrigin::Prompt, TurnOrigin::Prompt]
        );
        assert_eq!(
            turn_ends(&events),
            [(StopReason::Cancelled, None), (StopReason::EndTurn, None)]
        );
        assert_eq!(upserted(&events).len(), 3);
        // The detail still draws the chunk as part of the prompt.
        assert_eq!(project_turns(&entries).len(), 2);
    }

    #[test]
    fn read_events_keys_each_item_by_the_session_of_the_chain_it_came_from() {
        let temp = tempfile::tempdir().unwrap();
        let agent = AgentType::custom("acp-native-chain-items").unwrap();
        let dir = "acp-native-chain-items";
        let header = |session: &str| {
            TranscriptHeader::new("custom:acp-native-chain-items", session, "/repo", 1)
        };
        let lines = [
            (
                "sess-old",
                vec![
                    serde_json::to_string(&header("sess-old")).unwrap(),
                    serde_json::to_string(&prompt(10, "first")).unwrap(),
                    serde_json::to_string(&update(
                        20,
                        text_chunk("agent_message_chunk", "one"),
                    ))
                    .unwrap(),
                ],
            ),
            (
                "sess-new",
                vec![
                    serde_json::to_string(&header("sess-new").continuing("sess-old")).unwrap(),
                    serde_json::to_string(&prompt(30, "second")).unwrap(),
                ],
            ),
        ];
        for (session, session_lines) in &lines {
            for line in session_lines {
                crate::acp_transcript::append_line_in(temp.path(), dir, session, line);
            }
        }
        let parser = AcpNativeParser::new_in(agent, temp.path().to_path_buf());
        let events = parser.read_events("sess-new", "seg").expect("found");
        let ids: Vec<&str> = upserted(&events)
            .into_iter()
            .map(|item| item.id.as_str())
            .collect();
        assert_eq!(ids.len(), 3, "{ids:?}");
        assert!(ids[0].contains(":sess-old:"), "{ids:?}");
        assert!(ids[1].contains(":sess-old:"), "{ids:?}");
        assert!(ids[2].contains(":sess-new:"), "{ids:?}");
    }

    #[test]
    fn read_events_reads_the_recorded_session() {
        let temp = tempfile::tempdir().unwrap();
        let agent = AgentType::custom("acp-native-items").unwrap();
        for e in a_tool_round_trip() {
            crate::acp_transcript::append_line_in(
                temp.path(),
                "acp-native-items",
                "sess1",
                &serde_json::to_string(&e).unwrap(),
            );
        }
        let parser = AcpNativeParser::new_in(agent, temp.path().to_path_buf());
        let events = parser.read_events("sess1", "seg").expect("found");
        assert_eq!(turn_ends(&events).len(), 2);
        let calls = tool_call_ids(&events);
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0].starts_with("seg:") && calls[0].ends_with(":sess1:tool:call-1"),
            "{calls:?}"
        );
        assert!(matches!(
            parser.read_events("missing", "seg"),
            Err(ParseError::ConversationNotFound(_))
        ));
    }
}

#[cfg(test)]
mod zcode_history_tests {
    use super::*;

    #[tokio::test]
    async fn zcode_attachment_bytes_survive_recording_echo_and_cold_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let agent = crate::acp::registry::registry_id_for(AgentType::ZCode);
        let wire = crate::acp::connection::map_prompt_blocks(vec![
            PromptInputBlock::Text {
                text: "Read these attachments".into(),
            },
            PromptInputBlock::Image {
                data: "cGl4ZWxz".into(),
                mime_type: "image/png".into(),
                uri: None,
            },
            PromptInputBlock::Resource {
                uri: "clipboard:///report.pdf".into(),
                mime_type: Some("application/pdf".into()),
                text: None,
                blob: Some("JVBERi0xLjQ=".into()),
            },
        ]);
        let payload = serde_json::to_value(&wire).unwrap();
        assert_eq!(payload[1]["data"], "cGl4ZWxz");
        assert_eq!(payload[2]["resource"]["blob"], "JVBERi0xLjQ=");
        acp_transcript::record_header_in(
            dir.path(),
            agent,
            &acp_transcript::TranscriptHeader::new("zcode", "attachments", "/workspace", 1),
        )
        .await
        .unwrap();
        acp_transcript::record_entry_in(
            dir.path(),
            agent,
            "attachments",
            EntryKind::Prompt,
            payload.clone(),
        )
        .await
        .unwrap();
        for content in payload.as_array().unwrap() {
            acp_transcript::record_entry_in(
                dir.path(),
                agent,
                "attachments",
                EntryKind::Update,
                serde_json::json!({"sessionUpdate":"user_message_chunk", "content":content}),
            )
            .await
            .unwrap();
        }
        acp_transcript::record_entry_in(
            dir.path(), agent, "attachments", EntryKind::Update,
            serde_json::json!({"sessionUpdate":"agent_message_chunk", "content":{"type":"text","text":"Read both"}}),
        ).await.unwrap();
        acp_transcript::record_entry_in(
            dir.path(),
            agent,
            "attachments",
            EntryKind::TurnEnd,
            serde_json::json!({"stopReason":"end_turn"}),
        )
        .await
        .unwrap();
        let parser = AcpNativeParser::new_in(AgentType::ZCode, dir.path().to_path_buf());
        let cold = parser.get_conversation("attachments").unwrap();
        assert_eq!(
            cold.turns.len(),
            2,
            "the prompt echo must not duplicate attachments"
        );
        assert_eq!(cold.turns[0].blocks.len(), 3);
        assert!(
            matches!(&cold.turns[0].blocks[1], ContentBlock::Image { data, mime_type, uri }
            if data == "cGl4ZWxz" && mime_type == "image/png" && uri.is_none())
        );
        assert!(
            matches!(&cold.turns[0].blocks[2], ContentBlock::Text { text }
            if text.contains("report.pdf") && !text.contains("JVBERi0xLjQ="))
        );
        let stored = acp_transcript::read_transcript_in(dir.path(), agent, "attachments");
        assert_eq!(
            stored
                .entries
                .iter()
                .find(|e| e.k == EntryKind::Prompt)
                .unwrap()
                .p,
            payload
        );
    }

    #[tokio::test]
    async fn zcode_history_survives_reopen_and_keeps_tools_usage_and_continuations() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let agent = crate::acp::registry::registry_id_for(AgentType::ZCode);
        let header = acp_transcript::TranscriptHeader::new("zcode", "old", "/workspace", 1000);
        acp_transcript::record_header_in(root, agent, &header)
            .await
            .unwrap();
        for (kind, payload) in [
            (
                EntryKind::Prompt,
                serde_json::json!([{"type":"text","text":"Read marker"}]),
            ),
            (
                EntryKind::Update,
                serde_json::json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"Read marker"}}),
            ),
            (
                EntryKind::Update,
                serde_json::json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"consider"}}),
            ),
            (
                EntryKind::Update,
                serde_json::json!({"sessionUpdate":"tool_call","toolCallId":"read-1","title":"Read","kind":"read","status":"in_progress","rawInput":{"path":"marker.txt"}}),
            ),
            (
                EntryKind::Update,
                serde_json::json!({"sessionUpdate":"tool_call_update","toolCallId":"read-1","status":"completed","content":[{"type":"content","content":{"type":"text","text":"MARKER"}}]}),
            ),
            (
                EntryKind::Update,
                serde_json::json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"MARKER"}}),
            ),
            (
                EntryKind::TurnEnd,
                serde_json::json!({"stopReason":"end_turn","model":"glm-test","usage":{"inputTokens":10,"outputTokens":5}}),
            ),
        ] {
            acp_transcript::record_entry_in(root, agent, "old", kind, payload)
                .await
                .unwrap();
        }
        let reopened = AcpNativeParser::new_in(AgentType::ZCode, root.to_path_buf());
        let before = reopened.get_conversation("old").unwrap();
        assert_eq!(before.summary.agent_type, AgentType::ZCode);
        assert_eq!(
            before.turns.len(),
            2,
            "echoed prompts must not duplicate user turns"
        );
        let serialized = serde_json::to_string(&before.turns).unwrap();
        assert!(serialized.contains("consider"));
        assert!(before.turns[1].blocks.iter().any(|block| matches!(
            block,
            ContentBlock::ToolUse { tool_use_id, tool_name, .. }
                if tool_use_id.as_deref() == Some("read-1") && tool_name == "Read"
        )));
        assert!(before.turns[1].blocks.iter().any(|block| matches!(
            block,
            ContentBlock::ToolResult { tool_use_id, output_preview, is_error, .. }
                if tool_use_id.as_deref() == Some("read-1")
                    && !is_error
                    && output_preview.as_ref().is_some_and(|output| output.contains("MARKER"))
        )));
        assert_eq!(before.turns[1].usage.as_ref().unwrap().input_tokens, 10);
        let continued = acp_transcript::TranscriptHeader::new("zcode", "new", "/workspace", 2000)
            .continuing("old");
        acp_transcript::record_header_in(root, agent, &continued)
            .await
            .unwrap();
        acp_transcript::record_entry_in(
            root,
            agent,
            "new",
            EntryKind::Prompt,
            serde_json::json!([{"type":"text","text":"Continue"}]),
        )
        .await
        .unwrap();
        let parser = AcpNativeParser::new_in(AgentType::ZCode, root.to_path_buf());
        assert_eq!(parser.get_conversation("new").unwrap().turns.len(), 3);
        let summaries = parser.list_conversations().unwrap();
        assert_eq!(summaries.len(), 1, "continuation history should list once");
        assert_eq!(summaries[0].id, "new");
    }
}

#[cfg(test)]
mod zcode_legacy_history_tests {
    use super::*;

    #[tokio::test]
    async fn zcode_legacy_histories_and_builtin_history_stay_separate_for_identical_session_ids() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let cases = [
            (AgentType::custom("zcode").unwrap(), "zcode", "LEGACY_ZCODE"),
            (
                AgentType::custom("zcode-acp").unwrap(),
                "zcode-acp",
                "LEGACY_ACP",
            ),
            (
                AgentType::ZCode,
                crate::acp::registry::registry_id_for(AgentType::ZCode),
                "BUILTIN_ZCODE",
            ),
        ];
        for (agent, dir, marker) in cases {
            for (sid, previous) in [("previous", None), ("same-id", Some("previous"))] {
                let mut header = acp_transcript::TranscriptHeader::new(
                    &agent.as_wire(),
                    sid,
                    "/workspace",
                    1000,
                );
                if let Some(previous) = previous {
                    header = header.continuing(previous);
                }
                acp_transcript::record_header_in(root, dir, &header)
                    .await
                    .unwrap();
                acp_transcript::record_entry_in(
                    root,
                    dir,
                    sid,
                    EntryKind::Prompt,
                    serde_json::json!([{"type":"text","text":format!("{marker}:{sid}")}]),
                )
                .await
                .unwrap();
                acp_transcript::record_entry_in(
                    root,
                    dir,
                    sid,
                    EntryKind::TurnEnd,
                    serde_json::json!({"stopReason":"end_turn"}),
                )
                .await
                .unwrap();
            }
        }
        for (agent, _, marker) in cases {
            let parser = AcpNativeParser::new_in(agent, root.to_path_buf());
            let listed = parser.list_conversations().unwrap();
            assert_eq!(listed.len(), 1, "only the continuation head is listed");
            assert_eq!(listed[0].id, "same-id");
            assert_eq!(listed[0].agent_type, agent);
            let detail = parser.get_conversation("same-id").unwrap();
            let turns = serde_json::to_string(&detail.turns).unwrap();
            assert!(turns.contains(&format!("{marker}:previous")));
            assert!(turns.contains(&format!("{marker}:same-id")));
            for (_, _, other) in cases {
                if other != marker {
                    assert!(
                        !turns.contains(other),
                        "{agent} must not read {other}'s history"
                    );
                }
            }
            let old = parser.get_conversation("previous").unwrap();
            assert_eq!(old.summary.agent_type, agent);
            assert_eq!(old.turns.len(), 1, "old external IDs remain readable");
        }
    }
}
