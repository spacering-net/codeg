//! Grok's turns: its own `turn_completed`, and the prompt ids its frames and
//! responses carry (the connection keeps them in [`super::AgentTurns`] and uses them
//! to open, end and ignore the turns Grok runs on its own).

use serde_json::{Map, Value};

use super::{is_grok_ext_frame, trimmed_str};
use crate::acp::dialect::{RawFrame, TurnFrame};

/// What the prompt id of a turn starts with that Grok runs because a message
/// sent into a turn ([`super::session::interject`]) came too late for it.
const LATE_MESSAGE_PROMPT: &str = "interject-fallback-";

/// What a frame says about Grok's turns:
///
/// * a `turn_completed` on its private channel —
///   `{prompt_id, stop_reason, usage?, elapsed_ms}` — is the end of a turn as
///   Grok itself reports it;
/// * a `session/update` stamped with a prompt id names the prompt whose turn
///   produced it ([`grok_frame_prompt_id`]). Only a main-thread chunk may open
///   a turn Grok runs on its own (message or thought — that is the first thing
///   a follow-up streams). In the turn of a message that came too late any
///   frame may: it can begin with a tool call, and its announcement may have
///   been read while the turn before was still on screen;
/// * the queue, when it runs such a message, announces that turn. What else it
///   runs is a prompt of codeg's or a turn that opens as above.
pub(crate) fn grok_turn_frame(frame: &RawFrame<'_>) -> Option<TurnFrame> {
    if is_grok_ext_frame(frame) {
        let update = frame.params.get("update")?;
        if update.get("sessionUpdate").and_then(|v| v.as_str())? != "turn_completed" {
            return None;
        }
        return Some(TurnFrame::Completed {
            prompt_id: trimmed_str(update.get("prompt_id")),
            stop_reason: grok_stop_reason(
                update.get("stop_reason").and_then(|v| v.as_str()).unwrap_or(""),
            ),
        });
    }
    if frame.method == "_x.ai/queue/changed" {
        let prompt_id = trimmed_str(frame.params.get("runningPromptId"))?;
        if !prompt_id.starts_with(LATE_MESSAGE_PROMPT) {
            return None;
        }
        let waiting = frame.params.get("entries").and_then(Value::as_array);
        return Some(TurnFrame::Announced {
            prompt_id,
            message: trimmed_str(frame.params.get("runningText")).unwrap_or_default(),
            alone: waiting.is_none_or(Vec::is_empty),
        });
    }
    let prompt_id = grok_frame_prompt_id(frame)?;
    Some(TurnFrame::PromptId {
        prompt_id: prompt_id.to_string(),
        opens: prompt_id.starts_with(LATE_MESSAGE_PROMPT)
            || matches!(
                frame.session_update_kind(),
                Some("agent_message_chunk" | "agent_thought_chunk")
            ),
    })
}

/// Grok's `stop_reason` mapped the way `stop_reason_to_str` maps a typed one:
/// ACP's five as themselves, anything else — Grok's own `error` included — as
/// `unknown`.
pub(crate) fn grok_stop_reason(raw: &str) -> &'static str {
    match raw {
        "end_turn" => "end_turn",
        "cancelled" => "cancelled",
        "refusal" => "refusal",
        "max_tokens" => "max_tokens",
        "max_turn_requests" => "max_turn_requests",
        _ => "unknown",
    }
}

/// The prompt id Grok stamps on a `session/update`'s OUTER `_meta` — the
/// prompt whose turn produced the frame, whether a client sent it or Grok
/// queued it itself (`workflow-completed-<run>-<revision>`).
pub(crate) fn grok_frame_prompt_id<'a>(frame: &RawFrame<'a>) -> Option<&'a str> {
    if frame.method != "session/update" {
        return None;
    }
    frame
        .params
        .get("_meta")?
        .get("promptId")?
        .as_str()
        .filter(|id| !id.is_empty())
}

/// The prompt id a Grok prompt response names in its `_meta`.
pub(crate) fn grok_response_prompt_id(meta: Option<&Map<String, Value>>) -> Option<String> {
    trimmed_str(meta?.get("promptId"))
}
