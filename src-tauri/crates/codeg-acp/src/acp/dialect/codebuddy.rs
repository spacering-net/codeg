//! ACP dialect for CodeBuddy (`codebuddy --acp`).
//!
//! What is CodeBuddy's here: its native sub-agent (the Agent card it is
//! classified into, and the window in which the sub-agent's interleaved chunks
//! are dropped), its `DeferExecuteTool` wrapper around MCP calls (the real tool
//! name as the title, the wrapped result peeled), the Read result's line-range
//! hint, the `cancelled` answer for a run that finished, and the hold on the
//! prompt after a Stop.
//!
//! Its compaction (the divider pair that becomes the compaction card, the rest
//! of the compaction's frames dropped) is read here too, as
//! [`update_is_compact_internal`], [`frame_is_compact_internal`] and
//! [`compaction_divider`]. It is keyed on CodeBuddy's own `_meta` marker, not
//! on the agent, so the connection reads it on every connection (an extension
//! agent running CodeBuddy sends it as well) rather than through hooks only
//! this dialect would answer.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value};

use super::{
    AcpDialect, BoxFuture, ChunkEdit, ChunkFrame, DialectState, RawFrame, SharedState, StopContext,
    ToolEdit, ToolFrame, TurnFlag,
};
use crate::acp::connection::{
    air_task_str, compaction_summary_text, json_value_to_text, CONTEXT_COMPACTION_TITLE,
};
use crate::acp::types::AcpEvent;
use crate::parsers::COMPACTION_SUMMARY_META_KEY;

pub struct CodeBuddy;

/// The `_meta` flag CodeBuddy sets on every `session/update` it sends while a
/// session is compacting (its `AcpBroadcastService` / `AcpTeamBridge`), except
/// the continuation that resumes the turn afterwards.
const COMPACT_INTERNAL_META_KEY: &str = "codebuddy.ai/isCompactInternal";
/// `_meta` key naming which compaction it was: `user-command` (`/compact`),
/// `pre-message-auto`, `emergency-auto` or `model-request`.
const COMPACT_TYPE_META_KEY: &str = "codebuddy.ai/compactType";
const COMPACT_DIVIDER_OPEN: &str = "<conversation_history_summary><summary>";
const COMPACT_DIVIDER_CLOSE: &str = "</summary></conversation_history_summary>";

/// What the CodeBuddy dialect remembers for one connection.
#[derive(Default)]
struct CodeBuddyMemory {
    /// tool_call_id → whether this connection classified the call as a native
    /// sub-agent (`true`) or as a `DeferExecuteTool` MCP call (`false`). The
    /// title the classification recorded is re-asserted on every later frame
    /// (the shared title overrides), so a frame that lost the marker still
    /// reads as the Agent card; this is the same fact, for the window below.
    classified: HashMap<String, bool>,
    /// Sub-agent tool calls currently OPEN (classified, not yet
    /// completed/failed). While non-empty, interleaved thought/message chunks
    /// belong to a sub-agent and are dropped from the top-level stream.
    open_subagents: HashSet<String>,
    /// Sub-agent tool calls that already reached a final status — guards
    /// against a stray late non-final frame re-opening a finished sub-agent.
    closed_subagents: HashSet<String>,
}

impl AcpDialect for CodeBuddy {
    /// Drop a sub-agent's interleaved message text and reasoning — it belongs
    /// to the Agent card, not the main thread — while a foreground sub-agent's
    /// window is open, or when the chunk's own `_meta` marks it.
    ///
    /// The window's safety rests on a structural invariant: it only ever holds
    /// FOREGROUND (blocking) sub-agents — a synchronous `Agent` tool call
    /// suspends the parent model until the tool returns its result, so between
    /// that call's open frame and its terminal frame the main session carries
    /// ONLY the sub-agent's chunks, never main-agent output. BACKGROUND
    /// sub-agents (which run concurrently and could interleave main-agent
    /// output) are kept out of the window ([`track_subagent_window`]), so an
    /// open window can never drop a main-agent chunk.
    fn chunk_frame<'a>(
        &'a self,
        chunk: ChunkFrame<'a>,
        _state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ChunkEdit>> {
        let window_open = memory
            .get::<CodeBuddyMemory>()
            .is_some_and(|memory| !memory.open_subagents.is_empty());
        if !window_open && !chunk_marks_subagent(chunk.meta) {
            return None;
        }
        let edit = ChunkEdit {
            drop: true,
            ..ChunkEdit::default()
        };
        Some(Box::pin(std::future::ready(edit)))
    }

    /// Classify the call — a `DeferExecuteTool` MCP call is titled with the
    /// real tool it wraps, a native sub-agent becomes the Agent card from the
    /// first frame its `_meta` marks it — and keep the sub-agent window.
    fn tool_frame<'a>(
        &'a self,
        frame: ToolFrame<'a>,
        _state: &'a SharedState,
        memory: &'a mut DialectState,
    ) -> Option<BoxFuture<'a, ToolEdit>> {
        let memory = memory.get_or_default::<CodeBuddyMemory>();
        let id = frame.tool_call_id;
        let input = json_value_to_text(&*frame.raw_input).filter(|text| !text.trim().is_empty());
        let meta = frame.meta.as_ref();
        let mut edit = ToolEdit::default();
        // In the order the shared title resolution reads them: the deferred
        // wrapper first, then this frame's sub-agent markers, then what an
        // earlier frame classified, then the frame's own title.
        let is_agent = if let Some(inner) = deferred_tool_name(input.as_deref()) {
            tracing::info!(target: "codeg_lib::acp::dialect::codebuddy",
                "[ACP][CodeBuddy] unwrapped DeferExecuteTool to its real MCP tool \
                 (tool_call_id={id}, opening={})",
                frame.opening
            );
            memory.classified.insert(id.to_string(), false);
            edit.title = Some(inner);
            false
        } else if meta_marks_subagent(meta) {
            memory.classified.insert(id.to_string(), true);
            edit.marks_subagent = true;
            true
        } else if input_names_subagent(input.as_deref()) {
            // The shared resolution reads the same input through
            // [`AcpDialect::is_subagent_tool`] and records the Agent title.
            memory.classified.insert(id.to_string(), true);
            true
        } else {
            memory
                .classified
                .get(id)
                .copied()
                .unwrap_or(frame.title == Some("agent"))
        };
        track_subagent_window(memory, is_agent, meta_marks_background(meta), frame.status, id);
        if edit.title.is_none() && !edit.marks_subagent {
            return None;
        }
        Some(Box::pin(std::future::ready(edit)))
    }

    /// A tool result's live text as the cards read it: a deferred MCP result
    /// peeled to its inner text ([`unwrap_deferred_output`]), and a Read
    /// result without the line-range hint 2.184.0 appends for the model
    /// ([`crate::parsers::codebuddy::strip_read_range_hint`], which history
    /// applies to the same results).
    fn tool_text(&self, text: String) -> String {
        let text = unwrap_deferred_output(&text).unwrap_or(text);
        let kept = crate::parsers::codebuddy::strip_read_range_hint(&text);
        if kept.len() == text.len() {
            text
        } else {
            kept.to_string()
        }
    }

    /// Mirrors `parsers/codebuddy.rs`'s `subagent_type → "Agent"` rewrite: a
    /// non-empty `subagent_type` in the input is a sub-agent launch.
    fn is_subagent_tool(&self, raw_input: Option<&str>) -> bool {
        input_names_subagent(raw_input)
    }

    /// A native sub-agent's full lifecycle (Agent tool call open → completed)
    /// happens within one turn, so the window is reset at each turn start.
    /// This bounds the tracking sets and guarantees a sub-agent that ended
    /// without a terminal frame (cancel/abort) can never drop the NEXT turn's
    /// main-agent output. What a call was classified as persists (a card's
    /// identity is session-stable).
    fn turn_started(&self, memory: &mut DialectState) {
        let memory = memory.get_or_default::<CodeBuddyMemory>();
        memory.open_subagents.clear();
        memory.closed_subagents.clear();
    }

    /// After a Stop that caught a permission request, CodeBuddy (2.171.0
    /// through 2.191.6) answers the next prompt it runs `cancelled` even though
    /// that prompt ran to the end: its forwarding keeps the session's aborted
    /// signal from the Stop. Such an answer carries
    /// `_meta["codebuddy.ai/finishReason"]: "stop"`, which a cancelled run never
    /// has. A prompt codeg cancelled is not judged here (`finished` is false).
    fn stop_reason(&self, reason: &'static str, stop: &StopContext<'_>) -> Option<&'static str> {
        let ran_to_the_end = stop
            .meta
            .and_then(|meta| meta.get("codebuddy.ai/finishReason"))
            .and_then(Value::as_str)
            == Some("stop");
        (reason == "cancelled" && stop.finished && ran_to_the_end).then_some("end_turn")
    }

    /// CodeBuddy (2.171.0 through 2.191.6) answers a `session/prompt` that
    /// starts within 500 ms of a `session/cancel` it took mid-turn with
    /// `cancelled`, and does not run the prompt or keep it in its history
    /// (`isCancelBarrierActive` in its ACP view), so the next prompt waits
    /// for the cancelled one's answer and the barrier.
    fn turn_flag(&self, flag: TurnFlag) -> bool {
        flag == TurnFlag::HoldsCancel
    }
}

/// Whether a `session/update` payload is part of a CodeBuddy compaction.
///
/// The key is CodeBuddy's own namespace, so no other agent sends it; the
/// connection reads it for every agent.
pub(crate) fn update_is_compact_internal(update: &Value) -> bool {
    update
        .get("_meta")
        .and_then(|meta| meta.get(COMPACT_INTERNAL_META_KEY))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Whether a frame is a `session/update` that is part of a CodeBuddy
/// compaction (see [`update_is_compact_internal`]). Everything so flagged
/// other than its divider (the summarizer's own stream) is the compaction's
/// work, not the conversation's, live or replayed; the connection reads the
/// divider first.
pub(crate) fn frame_is_compact_internal(frame: &RawFrame<'_>) -> bool {
    frame.method == "session/update"
        && frame
            .params
            .get("update")
            .is_some_and(update_is_compact_internal)
}

/// The compaction card for CodeBuddy's compaction divider, or `None` for any
/// other frame of the compaction, which codeg drops.
///
/// CodeBuddy marks a compaction with a pair of `agent_message_chunk`s that
/// share a `messageId` (`compact-maxtoken-<session>-<ms>`):
/// `broadcastCompactStarted` sends the bare
/// `<conversation_history_summary><summary>`, and `broadcastCompactCompleted`
/// sends the same tags around the summary (for an engineering-only `/compact`,
/// a one-line "Engineering compact: N items → M estimated tokens"). Its own
/// clients draw them as a divider. Up to 2.185.0 their `content` was an array,
/// which the ACP schema rejects, so they never reached the chat; 2.186.0 sends
/// a single text block, and without this the raw tags and summary would read
/// as the agent's reply. A failed compaction sends no completed frame; its card
/// stops running when the turn ends. Everything else flagged
/// [`COMPACT_INTERNAL_META_KEY`] (the summarizer's own stream) is the
/// compaction's work, not the conversation's, and is dropped by the callers.
pub(crate) fn compaction_divider(update: &Value) -> Option<AcpEvent> {
    if update.get("sessionUpdate").and_then(|v| v.as_str()) != Some("agent_message_chunk") {
        return None;
    }
    let meta = update.get("_meta")?;
    let id = air_task_str(update.get("messageId"))
        .or_else(|| air_task_str(meta.get("codebuddy.ai").and_then(|m| m.get("messageId"))))?;
    let text = compaction_summary_text(update.get("content"))?;
    let rest = text.trim().strip_prefix(COMPACT_DIVIDER_OPEN)?;
    let (status, summary) = match rest.strip_suffix(COMPACT_DIVIDER_CLOSE) {
        Some(summary) => ("completed", Some(summary.trim()).filter(|s| !s.is_empty())),
        None if rest.trim().is_empty() => ("in_progress", None),
        None => return None,
    };
    let mut payload = Map::new();
    payload.insert("version".to_string(), 1.into());
    let trigger = match meta.get(COMPACT_TYPE_META_KEY).and_then(|v| v.as_str()) {
        Some("user-command") => Some("manual"),
        Some("pre-message-auto" | "emergency-auto" | "model-request") => Some("auto"),
        _ => None,
    };
    if let Some(trigger) = trigger {
        payload.insert("trigger".to_string(), trigger.into());
    }
    let mut card_meta = Map::new();
    card_meta.insert("contextCompaction".to_string(), Value::Object(payload));
    if summary.is_some() {
        card_meta.insert(COMPACTION_SUMMARY_META_KEY.to_string(), Value::Bool(true));
    }
    Some(AcpEvent::ToolCallUpdate {
        tool_call_id: id,
        title: Some(CONTEXT_COMPACTION_TITLE.to_string()),
        status: Some(status.to_string()),
        content: None,
        raw_input: None,
        raw_output: summary.map(str::to_string),
        raw_output_append: None,
        locations: None,
        meta: Some(Value::Object(card_meta)),
        images: None,
    })
}

/// CodeBuddy routes MCP tools through its `DeferExecuteTool` virtualization
/// layer, which surfaces over ACP as a tool call whose `raw_input` wraps the real
/// call as `{ "toolName": "mcp__…", "params": { … } }`. Return that inner
/// `toolName` so the card is titled with it — making the frontend resolve the
/// dedicated card (delegation / question / …), mirroring the historical unwrap
/// in `parsers/codebuddy.rs`. `raw_input` is left untouched (the cards peel
/// `params` themselves, and that keeps `inferFromInput` from misclassifying
/// `cancel_delegation`'s `{task_id}` as a generic task).
fn deferred_tool_name(raw_input: Option<&str>) -> Option<String> {
    let text = raw_input?;
    // Cheap substring guard before parsing a potentially large payload.
    if !text.contains("toolName") {
        return None;
    }
    let value = serde_json::from_str::<Value>(text).ok()?;
    crate::parsers::codebuddy::deferred_tool_name(&value).map(|s| s.to_string())
}

/// CodeBuddy ships a deferred MCP tool's RESULT as a single re-serialized
/// `{ "type": "text", "text": <inner> }` content part (the OpenAI-Agents content
/// shape), where `<inner>` is the MCP `CallToolResult` content text — for the
/// delegation companion, the compact report / `{ "tasks": [...] }` JSON. The
/// dedicated cards (`parseStatusReport` / `parseToolOutput`) expect that bare
/// inner payload (the content-only host shape they already handle for Claude
/// Code), NOT this wrapper, so a live `get_delegation_status` / `cancel_delegation`
/// poll otherwise renders as raw JSON text. Peel the wrapper to its inner `text`,
/// mirroring the historical `deferred_result_envelope` normalization in
/// `parsers/codebuddy.rs`.
///
/// Gated on the exact wrapper shape (`type == "text"` with a string `text`): a
/// non-deferred result (Bash/Read/ToolSearch/…) is never a lone `{type,text}`
/// object, and no delegation report carries a top-level `type`, so those pass
/// through untouched. Unlike the title, this needs no `raw_input`, so it also
/// normalizes a result-only `ToolCallUpdate` that omits it.
fn unwrap_deferred_output(text: &str) -> Option<String> {
    // Cheap substring guard before parsing a potentially large payload.
    if !text.contains("\"type\"") {
        return None;
    }
    let value = serde_json::from_str::<Value>(text).ok()?;
    let obj = value.as_object()?;
    if obj.get("type").and_then(|t| t.as_str()) != Some("text") {
        return None;
    }
    obj.get("text").and_then(|t| t.as_str()).map(str::to_string)
}

/// A non-empty top-level `subagent_type` string in the call's input.
fn input_names_subagent(raw_input: Option<&str>) -> bool {
    let Some(text) = raw_input else {
        return false;
    };
    // Cheap substring guard avoids parsing large `raw_input` payloads
    // (e.g. prompts with many KB of context) when the field is absent.
    if !text.contains("subagent_type") {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    value
        .get("subagent_type")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
}

/// True when a tool call's ACP `_meta` identifies it as a native sub-agent
/// (`Agent`) invocation. CodeBuddy tags this in `_meta` from the FIRST frame
/// (`codebuddy.ai/toolName == "Agent"`) and later adds `codebuddy.ai/isSubagent`
/// / `subagentType` — whereas the `subagent_type` field in `raw_input` only
/// streams in dozens of frames later. Reading the meta lets the Agent title
/// fire on frame 1, so the card never spends an opening window classified as a
/// generic tool (and its child tool calls, which carry
/// `codebuddy.ai/parentToolCallId` every frame, nest from the start).
fn meta_marks_subagent(meta: Option<&Map<String, Value>>) -> bool {
    let Some(meta) = meta else {
        return false;
    };
    if meta.get("codebuddy.ai/toolName").and_then(|v| v.as_str()) == Some("Agent") {
        return true;
    }
    if meta.get("codebuddy.ai/isSubagent").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    meta.get("codebuddy.ai/subagentType")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
}

/// True when a sub-agent tool call's `_meta` marks it as a BACKGROUND sub-agent
/// (`codebuddy.ai/isBackground == true`). A background sub-agent runs
/// concurrently with the main agent, so the window invariant (parent blocked →
/// only sub-agent chunks in the window) does NOT hold for it — see
/// [`track_subagent_window`], which keeps it out of the window.
fn meta_marks_background(meta: Option<&Map<String, Value>>) -> bool {
    meta.and_then(|m| m.get("codebuddy.ai/isBackground"))
        .and_then(|v| v.as_bool())
        == Some(true)
}

/// True when a thought/message chunk's own `_meta` marks it as sub-agent output
/// (`codebuddy.ai/isSubagent`, or a `codebuddy.ai/parentToolCallId` link to the
/// Agent call). This is a precision supplement to the open-sub-agent window —
/// CodeBuddy is not confirmed to populate chunk `_meta`, so dropping never
/// relies on it alone.
fn chunk_marks_subagent(meta: Option<&Map<String, Value>>) -> bool {
    let Some(meta) = meta else {
        return false;
    };
    if meta.get("codebuddy.ai/isSubagent").and_then(|v| v.as_bool()) == Some(true) {
        return true;
    }
    meta.get("codebuddy.ai/parentToolCallId")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
}

/// Maintain the set of OPEN sub-agent tool calls. `is_agent` is whether the
/// call is classified as a native sub-agent. A non-final status opens the
/// window; a final status (`completed` / `failed`) closes it and records the id
/// as closed, so a stray late non-final frame can't re-open an already-finished
/// sub-agent.
///
/// `is_background` ([`meta_marks_background`]) EXCLUDES a sub-agent from the
/// window: a background marker is treated exactly like a terminal frame (removed
/// and recorded closed) so it can never drop interleaved main-agent output.
/// (`isBackground` can stream in a frame or two after the call opens, so a
/// background sub-agent's earliest chunks may be briefly dropped before the
/// marker arrives — an accepted, rare imperfection; the user-reported case is
/// foreground, where the marker is `false`.)
fn track_subagent_window(
    memory: &mut CodeBuddyMemory,
    is_agent: bool,
    is_background: bool,
    status: Option<&str>,
    tool_call_id: &str,
) {
    if !is_agent {
        return;
    }
    let is_final = matches!(status, Some("completed") | Some("failed"));
    if is_final || is_background {
        memory.open_subagents.remove(tool_call_id);
        memory.closed_subagents.insert(tool_call_id.to_string());
    } else if !memory.closed_subagents.contains(tool_call_id) {
        memory.open_subagents.insert(tool_call_id.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::dialect::{dialect_for, ChunkStream};
    use crate::acp::session_state::SessionState;
    use crate::models::agent::AgentType;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[test]
    fn the_built_in_codebuddy_speaks_this_dialect() {
        assert_eq!(
            dialect_for(AgentType::CodeBuddy).name(),
            std::any::type_name::<CodeBuddy>()
        );
    }

    fn update_params(update: Value) -> Value {
        serde_json::json!({"sessionId": "s1", "update": update})
    }

    fn session_update(params: &Value) -> RawFrame<'_> {
        RawFrame {
            method: "session/update",
            params,
        }
    }

    /// CodeBuddy's compaction divider frames, as 2.186.0 sends them on
    /// `/compact` (`user-command`) and on the emergency compaction after a
    /// prompt-too-long reply (`emergency-auto`).
    fn compact_chunk(text: &str, compact_type: &str) -> Value {
        let id = "compact-maxtoken-01a20eaa-46c5-7b65-b1dc-0994e3e388c4-1795542379487";
        update_params(serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": id,
            "content": {"type": "text", "text": text},
            "_meta": {
                "codebuddy.ai/isCompactInternal": true,
                "codebuddy.ai": {"messageId": id},
                "codebuddy.ai/compactType": compact_type,
                "timestamp": "2026-11-24T17:46:19.487Z",
            },
        }))
    }

    /// CodeBuddy 2.186.0's compaction divider is a pair of
    /// `agent_message_chunk`s wrapping the summary in
    /// `<conversation_history_summary><summary>`; they become the shared
    /// compaction card instead of reply text.
    #[test]
    fn a_compaction_divider_becomes_the_compaction_card() {
        let card = |params: &Value| {
            let Some(AcpEvent::ToolCallUpdate {
                tool_call_id,
                title,
                status,
                raw_output,
                meta,
                ..
            }) = compaction_divider(&params["update"])
            else {
                panic!("expected the compaction card");
            };
            (tool_call_id, title, status, raw_output, meta.unwrap())
        };

        let (id, title, status, raw_output, meta) = card(&compact_chunk(
            "<conversation_history_summary><summary>",
            "user-command",
        ));
        assert_eq!(
            id,
            "compact-maxtoken-01a20eaa-46c5-7b65-b1dc-0994e3e388c4-1795542379487"
        );
        assert_eq!(title.as_deref(), Some(CONTEXT_COMPACTION_TITLE));
        assert_eq!(status.as_deref(), Some("in_progress"));
        assert_eq!(raw_output, None);
        assert_eq!(
            meta["contextCompaction"],
            serde_json::json!({"version": 1, "trigger": "manual"})
        );
        assert!(meta.get(COMPACTION_SUMMARY_META_KEY).is_none());

        let (id_done, _, status, raw_output, meta) = card(&compact_chunk(
            "<conversation_history_summary><summary>Engineering compact: 10 items \u{2192} 2672 estimated tokens</summary></conversation_history_summary>",
            "user-command",
        ));
        assert_eq!(id_done, id, "both frames share one card");
        assert_eq!(status.as_deref(), Some("completed"));
        assert_eq!(
            raw_output.as_deref(),
            Some("Engineering compact: 10 items \u{2192} 2672 estimated tokens")
        );
        assert_eq!(meta[COMPACTION_SUMMARY_META_KEY], true);

        let (_, _, status, raw_output, meta) = card(&compact_chunk(
            "<conversation_history_summary><summary>hello from fake model</summary></conversation_history_summary>",
            "emergency-auto",
        ));
        assert_eq!(status.as_deref(), Some("completed"));
        assert_eq!(raw_output.as_deref(), Some("hello from fake model"));
        assert_eq!(meta["contextCompaction"]["trigger"], "auto");

        // Up to 2.185.0 the same frames carried `content` as an array.
        let mut array = compact_chunk("", "emergency-auto");
        array["update"]["content"] = serde_json::json!([{
            "type": "text",
            "text": "<conversation_history_summary><summary>older</summary></conversation_history_summary>",
        }]);
        let (_, _, status, raw_output, _) = card(&array);
        assert_eq!(status.as_deref(), Some("completed"));
        assert_eq!(raw_output.as_deref(), Some("older"));
    }

    /// Anything else CodeBuddy flags as part of a compaction (the summarizer's
    /// own stream) is no card but internal; the same text without the flag,
    /// or on another method, is neither.
    #[test]
    fn the_rest_of_a_compaction_is_internal() {
        let streamed = compact_chunk("The user asked to refactor", "pre-message-auto");
        assert!(update_is_compact_internal(&streamed["update"]));
        assert!(compaction_divider(&streamed["update"]).is_none());
        assert!(frame_is_compact_internal(&session_update(&streamed)));
        // The divider is internal too: the card is read first.
        let divider = compact_chunk("<conversation_history_summary><summary>", "user-command");
        assert!(frame_is_compact_internal(&session_update(&divider)));

        let reply = update_params(serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "<conversation_history_summary><summary>"},
            "_meta": {"codebuddy.ai/isCompactInternal": false},
        }));
        assert!(!update_is_compact_internal(&reply["update"]));
        assert!(!frame_is_compact_internal(&session_update(&reply)));
        let elsewhere = RawFrame {
            method: "_codebuddy.ai/notice",
            params: &streamed,
        };
        assert!(!frame_is_compact_internal(&elsewhere));
    }

    #[test]
    fn deferred_unwraps_codebuddy_mcp_tool_name() {
        // CodeBuddy wraps MCP calls as `{toolName, params}` via DeferExecuteTool.
        let input = r#"{"params":{"agent_type":"codex","task":"build"},"toolName":"mcp__codeg-mcp__delegate_to_agent"}"#;
        assert_eq!(
            deferred_tool_name(Some(input)).as_deref(),
            Some("mcp__codeg-mcp__delegate_to_agent")
        );
    }

    #[test]
    fn deferred_gates_on_the_wrapper_shape() {
        // Missing `params`, missing/blank `toolName`, or non-wrapper shapes → None.
        for raw in [
            r#"{"toolName":"mcp__codeg-mcp__delegate_to_agent"}"#, // no params
            r#"{"params":{"x":1},"toolName":""}"#,                 // blank toolName
            r#"{"params":{"x":1}}"#,                               // no toolName
            r#"{"command":"ls"}"#,                                 // plain tool
            "not json",
        ] {
            assert!(
                deferred_tool_name(Some(raw)).is_none(),
                "expected None for raw_input={raw}"
            );
        }
        assert!(deferred_tool_name(None).is_none());
    }

    #[test]
    fn deferred_output_peels_codebuddy_content_wrapper() {
        // The exact live shape from the bug report: a `get_delegation_status`
        // batch result double-wrapped as a `{text,type}` content part, whose
        // inner `text` is the compact `{tasks:[...]}` JSON. Peeling it yields the
        // bare report JSON the frontend `parseStatusReports` already understands.
        let inner = r#"{"tasks":[{"status":"completed","task_id":"666da381","child_conversation_id":18,"text":"ok"}]}"#;
        let wrapped = serde_json::json!({ "text": inner, "type": "text" }).to_string();
        assert_eq!(unwrap_deferred_output(&wrapped).as_deref(), Some(inner));
        assert_eq!(CodeBuddy.tool_text(wrapped), inner);
    }

    #[test]
    fn deferred_output_gates_on_the_wrapper_shape() {
        for raw in [
            // Plain (non-deferred) tool output passes through untouched.
            "build succeeded",
            // A delegation report has no top-level `type` discriminator.
            r#"{"status":"completed","task_id":"x","text":"done"}"#,
            // A batch envelope is already in the bare shape — no `type` either.
            r#"{"tasks":[{"status":"completed","task_id":"x"}]}"#,
            // Wrong discriminator value.
            r#"{"type":"image","text":"x"}"#,
            // Missing inner `text`.
            r#"{"type":"text"}"#,
            "not json",
        ] {
            assert!(
                unwrap_deferred_output(raw).is_none(),
                "expected pass-through (None) for output={raw}"
            );
            assert_eq!(CodeBuddy.tool_text(raw.to_string()), raw);
        }
    }

    /// CodeBuddy 2.184.0 ends a Read result with a line-range hint for the
    /// model; the card gets the file lines alone.
    #[test]
    fn a_read_result_loses_its_range_hint() {
        let lines = "   1→outside one\n   2→outside two";
        let sent = format!(
            "{lines}\n<system-reminder data-role=\"tool-hint\">Read lines 1-2 of 2.</system-reminder>"
        );
        assert_eq!(CodeBuddy.tool_text(sent), lines);
    }

    #[test]
    fn a_subagent_type_in_the_input_is_a_subagent_launch() {
        assert!(CodeBuddy.is_subagent_tool(Some(r#"{"subagent_type":"explore"}"#)));
        for raw in [
            r#"{"subagent_type":""}"#,
            r#"{"subagent_type":null}"#,
            r#"{"description":"use subagent_type=foo"}"#,
            "not json",
        ] {
            assert!(!CodeBuddy.is_subagent_tool(Some(raw)), "{raw}");
        }
        assert!(!CodeBuddy.is_subagent_tool(None));
    }

    #[test]
    fn meta_marks_subagent_reads_codebuddy_keys() {
        // Any one of the three CodeBuddy sub-agent markers is sufficient.
        let tool_name = serde_json::json!({ "codebuddy.ai/toolName": "Agent" });
        let is_sub = serde_json::json!({ "codebuddy.ai/isSubagent": true });
        let sub_type = serde_json::json!({ "codebuddy.ai/subagentType": "general-purpose" });
        for meta in [&tool_name, &is_sub, &sub_type] {
            assert!(meta_marks_subagent(meta.as_object()));
        }
        // Negative shapes: non-Agent toolName, empty subagentType, absent meta.
        let other = serde_json::json!({
            "codebuddy.ai/toolName": "Bash",
            "codebuddy.ai/subagentType": "",
            "codebuddy.ai/isSubagent": false,
        });
        assert!(!meta_marks_subagent(other.as_object()));
        assert!(!meta_marks_subagent(None));
    }

    #[test]
    fn meta_marks_background_reads_codebuddy_flag() {
        let bg = serde_json::json!({ "codebuddy.ai/isBackground": true });
        let fg = serde_json::json!({ "codebuddy.ai/isBackground": false });
        assert!(meta_marks_background(bg.as_object()));
        // Foreground (the user-reported case) and an absent flag → false.
        assert!(!meta_marks_background(fg.as_object()));
        assert!(!meta_marks_background(None));
    }

    #[test]
    fn subagent_window_opens_and_closes_by_status() {
        let mut memory = CodeBuddyMemory::default();
        // A non-final foreground agent frame opens the window.
        track_subagent_window(&mut memory, true, false, Some("inprogress"), "a");
        assert!(memory.open_subagents.contains("a"));
        // A final frame closes it.
        track_subagent_window(&mut memory, true, false, Some("completed"), "a");
        assert!(!memory.open_subagents.contains("a"));
        // A stray late non-final frame must NOT re-open a finished sub-agent.
        track_subagent_window(&mut memory, true, false, Some("inprogress"), "a");
        assert!(
            !memory.open_subagents.contains("a"),
            "completed sub-agent must not re-open"
        );
        // Non-agent tool calls never enter the window.
        track_subagent_window(&mut memory, false, false, Some("inprogress"), "b");
        assert!(!memory.open_subagents.contains("b"));
    }

    #[test]
    fn subagent_window_excludes_background_subagents() {
        // A BACKGROUND sub-agent runs concurrently with the main agent, so it
        // must never open the window — otherwise interleaved MAIN-agent chunks
        // would be wrongly dropped.
        let mut memory = CodeBuddyMemory::default();
        track_subagent_window(&mut memory, true, true, Some("inprogress"), "bg");
        assert!(!memory.open_subagents.contains("bg"));
        // And once known-background, a later (still non-final, no-longer-marked)
        // frame must not re-open it either.
        track_subagent_window(&mut memory, true, false, Some("inprogress"), "bg");
        assert!(!memory.open_subagents.contains("bg"));
    }

    fn shared_state() -> SharedState {
        Arc::new(RwLock::new(SessionState::new(
            "conn-codebuddy".to_string(),
            AgentType::CodeBuddy,
            None,
            "main".to_string(),
            None,
        )))
    }

    /// One tool-call frame through the hook: the edit it made (default when
    /// it made none).
    async fn tool_edit(
        memory: &mut DialectState,
        tool_call_id: &str,
        title: Option<&str>,
        status: &str,
        raw_input: Option<Value>,
        meta: Option<Value>,
    ) -> ToolEdit {
        let state = shared_state();
        let mut raw_input = raw_input;
        let mut raw_output = None;
        let mut meta = meta.and_then(|meta| meta.as_object().cloned());
        let frame = ToolFrame {
            agent: AgentType::CodeBuddy,
            tool_call_id,
            opening: title.is_some(),
            name: None,
            title,
            kind: Some("other"),
            status: Some(status),
            content: None,
            locations: None,
            raw_input: &mut raw_input,
            raw_output: &mut raw_output,
            meta: &mut meta,
        };
        let pending = CodeBuddy.tool_frame(frame, &state, memory);
        match pending {
            Some(edit) => edit.await,
            None => ToolEdit::default(),
        }
    }

    /// Whether the hook drops a reply chunk carrying `meta`.
    async fn drops_chunk(memory: &mut DialectState, meta: Option<&Map<String, Value>>) -> bool {
        let state = shared_state();
        let chunk = ChunkFrame {
            agent: AgentType::CodeBuddy,
            stream: ChunkStream::Message,
            text: "sub-agent words",
            message_id: None,
            meta,
        };
        let pending = CodeBuddy.chunk_frame(chunk, &state, memory);
        match pending {
            Some(edit) => edit.await.drop,
            None => false,
        }
    }

    /// The deferred wrapper titles the call with its real tool; it wins over
    /// the sub-agent markers, and never opens the window.
    #[tokio::test]
    async fn a_deferred_mcp_call_is_titled_with_its_real_tool() {
        let mut memory = DialectState::default();
        let edit = tool_edit(
            &mut memory,
            "call_mcp",
            Some("DeferExecuteTool"),
            "pending",
            Some(serde_json::json!({
                "params": {"agent_type": "codex", "task": "x"},
                "toolName": "mcp__codeg-mcp__delegate_to_agent",
            })),
            Some(serde_json::json!({"codebuddy.ai/toolName": "Agent"})),
        )
        .await;
        assert_eq!(edit.title.as_deref(), Some("mcp__codeg-mcp__delegate_to_agent"));
        assert!(!edit.marks_subagent);
        assert!(!drops_chunk(&mut memory, None).await);
        // A plain call is left to the shared handling.
        let edit = tool_edit(
            &mut memory,
            "call_ls",
            Some("Bash"),
            "pending",
            Some(serde_json::json!({"command": "ls"})),
            None,
        )
        .await;
        assert!(edit.title.is_none() && !edit.marks_subagent);
    }

    /// A foreground sub-agent's window drops the main stream's chunks from
    /// the frame its `_meta` marks it until it settles — also across frames
    /// that lost the marker — and a new turn closes a window left open.
    #[tokio::test]
    async fn a_foreground_subagent_drops_the_chunks_while_it_runs() {
        let mut memory = DialectState::default();
        assert!(!drops_chunk(&mut memory, None).await);
        let edit = tool_edit(
            &mut memory,
            "call_agent",
            Some("Explore the repo"),
            "pending",
            None,
            Some(serde_json::json!({"codebuddy.ai/toolName": "Agent"})),
        )
        .await;
        assert!(edit.marks_subagent);
        assert!(drops_chunk(&mut memory, None).await);
        // A status-only update keeps it open; the settling one closes it.
        tool_edit(&mut memory, "call_agent", None, "inprogress", None, None).await;
        assert!(drops_chunk(&mut memory, None).await);
        tool_edit(&mut memory, "call_agent", None, "completed", None, None).await;
        assert!(!drops_chunk(&mut memory, None).await);

        // An input naming the sub-agent opens it too.
        tool_edit(
            &mut memory,
            "call_input",
            Some("Explore"),
            "pending",
            Some(serde_json::json!({"subagent_type": "explore"})),
            None,
        )
        .await;
        assert!(drops_chunk(&mut memory, None).await);
        // A turn that ends without the terminal frame does not leak it.
        CodeBuddy.turn_started(&mut memory);
        assert!(!drops_chunk(&mut memory, None).await);

        // A background sub-agent never opens it.
        tool_edit(
            &mut memory,
            "call_bg",
            Some("Watch"),
            "pending",
            None,
            Some(serde_json::json!({
                "codebuddy.ai/toolName": "Agent",
                "codebuddy.ai/isBackground": true,
            })),
        )
        .await;
        assert!(!drops_chunk(&mut memory, None).await);

        // The chunk's own marker drops it with no window open.
        let marked = serde_json::json!({ "codebuddy.ai/parentToolCallId": "call_x" });
        assert!(drops_chunk(&mut memory, marked.as_object()).await);
    }

    #[test]
    fn a_cancelled_answer_for_a_finished_run_ends_the_turn() {
        fn stop(meta: Option<&Map<String, Value>>, finished: bool) -> StopContext<'_> {
            StopContext {
                meta,
                last_reply_chunk: None,
                earlier_reply: false,
                finished,
            }
        }
        let meta = |value: Value| value.as_object().cloned();
        // The first prompt CodeBuddy runs after a Stop that caught a permission
        // request, as 2.177.1 answers it.
        let finished = meta(serde_json::json!({
            "codebuddy.ai/finishReason": "stop",
            "codebuddy.ai/outcome": "CANCELLED",
        }));
        assert_eq!(
            CodeBuddy.stop_reason("cancelled", &stop(finished.as_ref(), true)),
            Some("end_turn")
        );
        // A real cancel, and a prompt the cancel barrier dropped, carry no
        // finish reason; a run cut short carries another one.
        for meta in [
            None,
            meta(serde_json::json!({"codebuddy.ai/outcome": "CANCELLED"})),
            meta(serde_json::json!({"codebuddy.ai/finishReason": null})),
            meta(serde_json::json!({"codebuddy.ai/finishReason": "length"})),
        ] {
            assert_eq!(CodeBuddy.stop_reason("cancelled", &stop(meta.as_ref(), true)), None);
        }
        // Other stop reasons, and a turn codeg cancelled, are left alone.
        assert_eq!(
            CodeBuddy.stop_reason("max_tokens", &stop(finished.as_ref(), true)),
            None
        );
        assert_eq!(
            CodeBuddy.stop_reason("cancelled", &stop(finished.as_ref(), false)),
            None
        );
    }

    #[test]
    fn a_stop_holds_the_next_prompt() {
        assert!(CodeBuddy.turn_flag(TurnFlag::HoldsCancel));
        assert!(!CodeBuddy.turn_flag(TurnFlag::JournalsTurnTimings));
    }
}
