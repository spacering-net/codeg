//! Grok's tool-call frames: the ask-user stream it duplicates, the `use_tool`
//! envelope around every MCP call, the `spawn_subagent` lifecycle, and the
//! output text its structured `rawOutput` hides.

use serde_json::Value;

use super::memory::{
    grok_background_accounting, grok_meta_marks_ask_user, grok_meta_marks_spawn_subagent,
    track_grok_spawn_call, GrokMemory,
};
use crate::acp::connection::json_value_to_text;
use crate::acp::dialect::{BoxFuture, SharedState, ToolEdit, ToolFrame};

/// The Grok dialect's edit of a tool-call frame:
///
/// * Grok emits a redundant `tool_call` for its native ask_user_question
///   alongside the blocking `_x.ai/ask_user_question` ext request codeg
///   answers with the interactive card; the stream is dropped (remembering the
///   id so later status-only updates that lost the meta are dropped too).
/// * Grok wraps every MCP call in a `use_tool` envelope; it is peeled so the
///   call is correlated/classified/parsed as a direct MCP call — its real
///   `tool_input` becomes the card's input, its `tool_name` the title
///   (see [`unwrap_grok_use_tool`]). The name is recorded as the call's own
///   title so later sparse `use_tool` updates (which carry the generic wrapper
///   title and no raw_input) re-assert it instead of reverting the delegation
///   card to a generic tool. A rare update that re-sends the envelope is
///   peeled the same way (most updates carry no raw_input, so the card keeps
///   the prior unwrapped input).
/// * A `spawn_subagent` call's lifecycle is tracked for the
///   subagent-notification pairing (progress meta + finished settle). An
///   update may carry the terminal status (and usually re-carries the
///   `x.ai/tool` meta). Ordering variant: `subagent_spawned` can pair BEFORE
///   the launch call's terminal frame arrives. The pairing site skipped its
///   outstanding emission then (call not yet settled), so the count is
///   surfaced here — a completed launch with a paired, still-running child is
///   a background subagent codeg must not idle-sweep. The common ordering
///   (completed first) emits from the pairing site, and `subagent_finished`
///   always re-emits the corrected count.
pub(super) fn grok_tool_frame<'a>(
    frame: ToolFrame<'a>,
    state: &'a SharedState,
    memory: &'a mut GrokMemory,
) -> BoxFuture<'a, ToolEdit> {
    Box::pin(async move {
        let mut edit = ToolEdit::default();
        let asks = grok_meta_marks_ask_user(frame.meta.as_ref());
        if frame.opening {
            if asks {
                memory.ask_tool_ids.insert(frame.tool_call_id.to_string());
                edit.drop = true;
                return edit;
            }
        } else if asks || memory.ask_tool_ids.contains(frame.tool_call_id) {
            edit.drop = true;
            return edit;
        }

        let input_text = match unwrap_grok_use_tool(frame.raw_input.as_ref()) {
            Some((name, inner)) => {
                edit.title = Some(name);
                let text = json_value_to_text(&Some(inner)).unwrap_or_default();
                edit.input_text = Some(text.clone());
                Some(text)
            }
            None => json_value_to_text(&*frame.raw_input),
        }
        .filter(|text| !text.trim().is_empty());

        let is_spawn = grok_meta_marks_spawn_subagent(frame.meta.as_ref());
        track_grok_spawn_call(
            memory,
            is_spawn,
            frame.status,
            frame.tool_call_id,
            &input_text,
        );
        if !frame.opening
            && frame.status == Some("completed")
            && memory
                .subagent_to_call
                .values()
                .any(|call| call == frame.tool_call_id)
        {
            let session_id = state.read().await.external_id.clone();
            if let Some(session_id) = session_id {
                edit.events
                    .push(grok_background_accounting(session_id, memory, Vec::new()));
            }
        }
        edit
    })
}

/// Resolve the live `raw_output` string for a Grok tool call.
///
/// Grok reports terminal output in the standard `content[]` channel (clean,
/// human-readable text) AND in a structured `rawOutput` object whose readable
/// text lives only in the string `output_for_prompt` (its `output` field is a
/// raw byte array, and the remaining keys — `command`, `exit_code`, … — are
/// metadata). Feeding that object through `json_value_to_text` stringifies the
/// whole thing into a JSON blob that (a) shadows the clean `content` — the live
/// renderer's `raw_output_chunks` win over `content`
/// (`conversation-runtime-store.ts`) — and (b) is then dropped by the terminal
/// renderer as a metadata-only "command envelope"
/// (`commandOutputFromJsonString` returns `""`), so a finished command shows no
/// result during live streaming even though the history parser renders it fine.
///
/// Mirror the history parser (`parsers/grok.rs::update_tool_output`): prefer the
/// already-serialized `content`, and only fall back — when `content` is empty —
/// to the object's string `output_for_prompt` (Bash/terminal), a background-task
/// `TaskOutput` envelope (see `parsers::grok::grok_task_output_envelope`, the
/// one exception to "never emit the object blob": the frontend parses it into a
/// background-task card), or, for an MCP `rawOutput`, the text under `output`
/// (see grok_mcp_output_text). Returning `None` lets the frontend render
/// `content`. Non-object / absent / unrecognized `rawOutput` → `None`.
///
/// Note: `content` here is `serialize_tool_call_content`, which for a Grok
/// terminal call is the plain text block (verified against real `~/.grok`
/// data). It could in principle also serialize `Diff`/`Terminal` blocks, in
/// which case a Grok tool carrying ONLY such a block plus `output_for_prompt`
/// would render the serialized block instead of the prompt text — but Grok's
/// `run_terminal_command` emits `content:text`, so this stays parity with
/// history for the shapes Grok actually produces.
pub(crate) fn grok_live_tool_output(
    content: &Option<String>,
    raw_output: &Option<Value>,
) -> Option<String> {
    if content.as_deref().is_some_and(|c| !c.trim().is_empty()) {
        return None;
    }
    let raw = raw_output.as_ref()?;
    // Bash / terminal calls: the readable text lives only in `output_for_prompt`.
    if let Some(text) = raw
        .get("output_for_prompt")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(text.to_string());
    }
    // Background-task polls (`get_command_or_subagent_output`): the command,
    // exit code and shell text all live under the `TaskOutput` envelope, which
    // matches none of the paths around it — without this the card streams empty.
    // Shared with the history parser so both hand the frontend the same string.
    if let Some(envelope) = crate::parsers::grok::grok_task_output_envelope(raw) {
        return Some(envelope);
    }
    // MCP calls (Grok's `use_tool` envelope): the result text lives under
    // `output.<*Output>` instead (see grok_mcp_output_text). Without this a
    // finished MCP call — e.g. the `delegate_to_agent` ack carrying
    // `task_id=…` — would surface no output at all.
    grok_mcp_output_text(raw)
}

/// Grok wraps every MCP tool invocation in a generic `use_tool` envelope whose
/// `raw_input` is `{"tool_name": "<server>__<tool>", "tool_input": {..real args..}}`.
/// Peel it so the call is correlated (delegation `lifecycle.rs`), classified, and
/// parsed as a direct MCP call — identical to how hosts like Claude Code surface
/// MCP tools. Without this, Grok's `delegate_to_agent` (and the other codeg-mcp
/// companion tools) never resolve to their dedicated cards, and the delegation
/// broker can't correlate the parent tool call to bind the sub-session.
///
/// Returns `(inner_tool_name, inner_tool_input)` only for the envelope shape —
/// a non-empty string `tool_name` plus a `tool_input` value — so Grok's native
/// tools (`run_terminal_command`, `search_tool`, `spawn_subagent`, …), which
/// carry their args directly, pass through untouched.
pub(crate) fn unwrap_grok_use_tool(raw_input: Option<&Value>) -> Option<(String, Value)> {
    let obj = raw_input?.as_object()?;
    let tool_name = obj
        .get("tool_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let tool_input = obj.get("tool_input")?;
    Some((tool_name.to_string(), tool_input.clone()))
}

/// Extract the human-readable text from a Grok MCP `rawOutput`
/// (`{"type":"MCP","output":{"OkayOutput":"…"}}`, or an `*Output` error variant).
/// The MCP result is the first string value under `output` (`output` may itself
/// be a bare string on some tools). Returns `None` for a non-MCP `rawOutput` so
/// the caller can fall through to the Bash/`output_for_prompt` path.
pub(crate) fn grok_mcp_output_text(raw_output: &Value) -> Option<String> {
    if raw_output.get("type").and_then(Value::as_str) != Some("MCP") {
        return None;
    }
    let output = raw_output.get("output")?;
    if let Some(text) = output.as_str() {
        return (!text.is_empty()).then(|| text.to_string());
    }
    // First NON-EMPTY string value (the singleton `*Output` variant). Filtering
    // inside `find_map` — not after — so an earlier empty-string sibling can't
    // shadow a later populated one.
    output
        .as_object()?
        .values()
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
        .map(str::to_string)
}
