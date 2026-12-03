use std::sync::Arc;

use serde_json::{json, Value};

use super::{Event, HostPlugins};
use crate::acp::session_state::{SessionState, ToolCallOutput, ToolCallStatus};
use crate::acp::types::AcpEvent;
use crate::web::event_bridge::EventEmitter;

pub(super) const TOOL_PREVIEW_BYTES: usize = 4 * 1024;

pub(super) fn tool_preview(text: &str) -> &str {
    let mut end = text.len().min(TOOL_PREVIEW_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) fn pending_tool_result<'a>(
    emitter: &EventEmitter,
    session: &SessionState,
    payload: &'a AcpEvent,
) -> Option<(Arc<HostPlugins>, &'a str)> {
    let (tool_call_id, status) = match payload {
        AcpEvent::ToolCall {
            tool_call_id,
            status,
            ..
        } => (tool_call_id, status.as_str()),
        AcpEvent::ToolCallUpdate {
            tool_call_id,
            status: Some(status),
            ..
        } => (tool_call_id, status.as_str()),
        _ => return None,
    };
    if !matches!(status, "completed" | "failed")
        || tool_call_id.len() > 256
        || session.conversation_id.is_none()
        || session
            .active_tool_calls
            .get(tool_call_id)
            .is_some_and(|tool| {
                matches!(
                    tool.status,
                    ToolCallStatus::Completed | ToolCallStatus::Failed
                )
            })
    {
        return None;
    }
    let host = emitter.host_plugins()?;
    // The caller holds the ACP session write lock. Only consult the published hooks.
    host.has_lifecycle_observer(Event::ToolCompleted)
        .then_some((host, tool_call_id.as_str()))
}

pub(crate) fn tool_result_input(session: &SessionState, tool_call_id: &str) -> Option<Value> {
    let tool = session.active_tool_calls.get(tool_call_id)?;
    let (output_kind, text) = match &tool.output {
        Some(ToolCallOutput::Text { content }) => ("text", Some(content.as_str())),
        Some(ToolCallOutput::Error { message }) => ("error", Some(message.as_str())),
        Some(ToolCallOutput::Json { .. }) => ("structured", None),
        None => (
            if tool.content.is_some() {
                "text"
            } else {
                "none"
            },
            tool.content.as_deref(),
        ),
    };
    let preview = text.map(tool_preview);
    Some(json!({
        "folderId": session.folder_id,
        "conversationId": session.conversation_id,
        "connectionId": session.connection_id,
        "agentType": session.agent_type,
        "detail": {
            "toolCallId": tool_call_id,
            "kind": tool.kind,
            "status": tool.status,
            "outputKind": output_kind,
            "outputPreview": preview,
            "previewTruncated": text.zip(preview).is_some_and(|(text, preview)| text.len() != preview.len()),
        },
    }))
}
