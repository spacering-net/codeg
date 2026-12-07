//! `conversations/*`: reading conversations and their messages
//! (`conversations:read`), creating them, sending prompts and cancelling turns
//! (`conversations:write`).
//!
//! The gateway (stream M1) fills these from the conversation service's
//! read-only queries and the parsers (plan §6.2), never through the frontend
//! command wrappers, which have side effects (title sync, IM edits).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::api::TokenUsage;
use crate::ids::InstanceId;

/// Longest tool input or output preview in a message, in bytes; longer ones
/// are cut (at a character boundary).
pub const MAX_MESSAGE_PREVIEW_BYTES: usize = 16 * 1024;

// ---------------------------------------------------------------------------
// Conversations
// ---------------------------------------------------------------------------

/// Params of `conversations/list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListConversationsParams {
    /// Only conversations of this workspace folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Page size, 1 to 200 (default 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<u32>,
    /// The `nextCursor` of the previous page; omit for the first page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// One page of `conversations/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationList {
    /// The conversations, most recently updated first.
    pub conversations: Vec<Conversation>,
    /// Pass it as `cursor` for the next page; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Params of `conversations/get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GetConversationParams {
    /// The conversation's id.
    pub id: String,
}

/// A conversation: one session with one agent, in one workspace folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    /// The conversation's id.
    pub id: String,
    /// The workspace folder it belongs to.
    pub folder_id: String,
    /// Its title, once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The agent's id: `claude_code`, `codex`, … or `custom:<id>` for custom
    /// and extension agents.
    pub agent: String,
    /// Where it stands.
    pub status: ConversationStatus,
    /// What kind of conversation it is.
    pub kind: ConversationKind,
    /// The model it last ran with, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The git branch it started on, when the folder is a repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// How many messages it has.
    pub message_count: u32,
    /// The conversation it is nested under (a delegated sub-session, or a
    /// question asked about another conversation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// When it was created (Unix epoch milliseconds).
    pub created_at: i64,
    /// When it last changed (Unix epoch milliseconds).
    pub updated_at: i64,
}

/// Where a conversation stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ConversationStatus {
    /// The agent is working on a turn.
    InProgress,
    /// The agent finished; the user has not looked at the result yet.
    PendingReview,
    /// Done.
    Completed,
    /// Cancelled.
    Cancelled,
}

impl ConversationStatus {
    /// The status for Codeg's stored value (`in_progress`, `pending_review`,
    /// `completed`, `cancelled`); `None` for anything else.
    pub fn from_internal(value: &str) -> Option<Self> {
        match value {
            "in_progress" => Some(Self::InProgress),
            "pending_review" => Some(Self::PendingReview),
            "completed" => Some(Self::Completed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// What kind of conversation it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ConversationKind {
    /// An ordinary conversation in a workspace folder.
    Regular,
    /// A conversation outside any project (the sidebar's chat section).
    Chat,
    /// A sub-session another agent delegated work to.
    Delegate,
    /// A session of the personal assistant.
    Personal,
    /// A question asked about a selection of another conversation.
    Ask,
    /// The personal assistant checking a message of another conversation.
    Check,
    /// A loop-engineering session.
    Loop,
}

impl ConversationKind {
    /// The kind for Codeg's stored value (`regular`, `chat`, `delegate`,
    /// `personal`, `ask`, `check`, `loop`); `None` for anything else.
    pub fn from_internal(value: &str) -> Option<Self> {
        match value {
            "regular" => Some(Self::Regular),
            "chat" => Some(Self::Chat),
            "delegate" => Some(Self::Delegate),
            "personal" => Some(Self::Personal),
            "ask" => Some(Self::Ask),
            "check" => Some(Self::Check),
            "loop" => Some(Self::Loop),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/// Params of `conversations/messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListMessagesParams {
    /// The conversation's id.
    pub id: String,
    /// Page size, 1 to 200 (default 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<u32>,
    /// The `nextCursor` of the previous page; omit for the newest page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// One page of `conversations/messages`.
///
/// Without a cursor the page holds the newest messages; each `nextCursor`
/// reaches further back. Within a page the messages are oldest first. The host
/// may return fewer than `limit` messages to keep the response under the
/// protocol's 4 MB message limit; follow `nextCursor` for the rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MessageList {
    /// The messages, oldest first.
    pub messages: Vec<ConversationMessage>,
    /// Pass it as `cursor` for the older messages; absent when there are no
    /// older ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// One message (a turn) of a conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMessage {
    /// The message's id within the conversation.
    pub id: String,
    /// Who it is from.
    pub role: MessageRole,
    /// When it started (Unix epoch milliseconds).
    pub timestamp: i64,
    /// When it finished, when known (Unix epoch milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    /// The model that wrote it (assistant messages).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Its token usage, when the agent reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// How long it took to generate, in milliseconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Its text blocks joined with a blank line: the quickest way to read
    /// what was said.
    pub text: String,
    /// Its content, block by block.
    pub blocks: Vec<MessageBlock>,
    /// Whether the host cut this message's text to fit the protocol's message
    /// limit: its text, thinking and error blocks and tool previews share
    /// 1 MB, and `text` is cut to 1 MB on its own (both on character
    /// boundaries). The 16 KB cut of each tool preview alone does not set it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Who a message is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum MessageRole {
    /// The user (or whoever sent the prompt on their behalf).
    User,
    /// The agent.
    Assistant,
    /// Codeg or the agent reporting something about the session, e.g. a
    /// failed turn.
    System,
}

/// One block of a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum MessageBlock {
    /// Text.
    Text {
        /// The text.
        text: String,
    },
    /// The agent's reasoning.
    Thinking {
        /// The reasoning text.
        text: String,
    },
    /// An image. Its bytes are not included.
    Image {
        /// The image's MIME type.
        mime_type: String,
        /// Where it came from, when it has a URI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
    },
    /// A tool call the agent made.
    ToolUse {
        /// The agent's id for the call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        /// The tool's name.
        tool_name: String,
        /// The call's input, as text, cut to 16 KB.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_preview: Option<String>,
        /// The call's status as the agent recorded it (`pending`,
        /// `in_progress`, `completed`, `failed`); absent when unknown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
    },
    /// The result of a tool call.
    ToolResult {
        /// The id of the call it answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        /// The output, as text, cut to 16 KB.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_preview: Option<String>,
        /// Whether the tool failed.
        is_error: bool,
        /// The exit code of the command it ran, when recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i64>,
    },
    /// The turn failed; the agent's own words.
    Error {
        /// The error message.
        message: String,
    },
}

// ---------------------------------------------------------------------------
// Creating, prompting, cancelling
// ---------------------------------------------------------------------------

/// Params of `conversations/create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateConversationParams {
    /// The workspace folder to create it in.
    pub folder_id: String,
    /// The agent's id: `claude_code`, `codex`, … or `custom:<id>` (see
    /// `agents/list`).
    pub agent: String,
    /// The model to run, as the agent names it; omitted = the agent's
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The agent mode to run in (e.g. `plan`); omitted = the agent's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// A title; omitted = Codeg titles it from the first prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Result of `conversations/create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateConversationResult {
    /// The new conversation's id.
    pub id: String,
}

/// Params of `conversations/sendPrompt`.
///
/// The prompt goes through every extension's `prompt.before` hook (the
/// sender's own included) like any other prompt. It fails with
/// `invalid_state` while a turn is running: wait for `turn.completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SendPromptParams {
    /// The conversation's id.
    pub id: String,
    /// The prompt's text.
    pub text: String,
    /// Attachments, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<SendPromptAttachment>,
}

/// An attachment sent with a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SendPromptAttachment {
    /// An image.
    Image {
        /// Its MIME type, e.g. `image/png`.
        mime_type: String,
        /// Its bytes, base64-encoded.
        data: String,
    },
    /// A file on the machine Codeg's backend runs on, sent as a link the
    /// agent reads itself.
    File {
        /// Absolute, or relative to the conversation's folder.
        path: String,
    },
    /// Text sent along as a named resource.
    Text {
        /// A name for it, e.g. `issue-123.md`.
        name: String,
        /// The text.
        text: String,
    },
}

/// Result of `conversations/sendPrompt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SendPromptResult {
    /// The prompt went to the agent; `turn.completed` reports the end of the
    /// turn.
    Sent {
        /// The id of the user message it became, when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    /// An extension's `prompt.before` hook refused it. Nothing was sent.
    Denied {
        /// The reason the hook gave.
        reason: String,
        /// The extension that refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extension: Option<InstanceId>,
    },
}

/// Params of `conversations/cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CancelConversationParams {
    /// The conversation's id.
    pub id: String,
}

/// Result of `conversations/cancel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CancelConversationResult {
    /// `true` when a running turn was cancelled; `false` when none was
    /// running.
    pub cancelled: bool,
}

/// `text` cut to at most `max_bytes` bytes at a character boundary, and
/// whether it was cut: how message previews (and event raw inputs) are
/// shortened.
pub fn truncate_utf8(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn conversations_message_block_wire_forms() {
        let blocks = vec![
            MessageBlock::Text {
                text: "hi".to_owned(),
            },
            MessageBlock::ToolUse {
                tool_use_id: Some("t1".to_owned()),
                tool_name: "Bash".to_owned(),
                input_preview: None,
                status: Some("completed".to_owned()),
            },
            MessageBlock::ToolResult {
                tool_use_id: Some("t1".to_owned()),
                output_preview: Some("ok".to_owned()),
                is_error: false,
                exit_code: Some(0),
            },
            MessageBlock::Image {
                mime_type: "image/png".to_owned(),
                uri: None,
            },
        ];
        let wire = serde_json::to_value(&blocks).expect("serialize");
        assert_eq!(
            wire,
            json!([
                { "kind": "text", "text": "hi" },
                { "kind": "toolUse", "toolUseId": "t1", "toolName": "Bash", "status": "completed" },
                { "kind": "toolResult", "toolUseId": "t1", "outputPreview": "ok", "isError": false, "exitCode": 0 },
                { "kind": "image", "mimeType": "image/png" }
            ])
        );
        let back: Vec<MessageBlock> = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, blocks);
    }

    #[test]
    fn conversations_send_prompt_result_wire_forms() {
        let sent = SendPromptResult::Sent {
            message_id: Some("m1".to_owned()),
        };
        assert_eq!(
            serde_json::to_value(&sent).expect("serialize"),
            json!({ "kind": "sent", "messageId": "m1" })
        );
        let denied: SendPromptResult = serde_json::from_value(json!({
            "kind": "denied",
            "reason": "no secrets in prompts",
            "extension": "acme.guard"
        }))
        .expect("deserialize");
        assert_eq!(
            denied,
            SendPromptResult::Denied {
                reason: "no secrets in prompts".to_owned(),
                extension: Some("acme.guard".parse().expect("valid instance")),
            }
        );
    }

    #[test]
    fn conversations_send_prompt_params_read_attachments() {
        let params: SendPromptParams = serde_json::from_value(json!({
            "id": "4",
            "text": "look",
            "attachments": [
                { "kind": "image", "mimeType": "image/png", "data": "AAAA" },
                { "kind": "file", "path": "src/main.rs" },
                { "kind": "text", "name": "issue.md", "text": "body" }
            ]
        }))
        .expect("deserialize");
        assert_eq!(params.attachments.len(), 3);
        assert_eq!(
            params.attachments[1],
            SendPromptAttachment::File {
                path: "src/main.rs".to_owned()
            }
        );
        let plain: SendPromptParams =
            serde_json::from_value(json!({ "id": "4", "text": "x" })).expect("deserialize");
        assert!(plain.attachments.is_empty());
        assert_eq!(
            serde_json::to_value(&plain).expect("serialize"),
            json!({ "id": "4", "text": "x" })
        );
    }

    #[test]
    fn conversations_status_and_kind_map_internal_values() {
        assert_eq!(
            ConversationStatus::from_internal("pending_review"),
            Some(ConversationStatus::PendingReview)
        );
        assert_eq!(ConversationStatus::from_internal("archived"), None);
        assert_eq!(
            serde_json::to_value(ConversationStatus::InProgress).expect("serialize"),
            json!("inProgress")
        );
        for (internal, kind) in [
            ("regular", ConversationKind::Regular),
            ("chat", ConversationKind::Chat),
            ("delegate", ConversationKind::Delegate),
            ("personal", ConversationKind::Personal),
            ("ask", ConversationKind::Ask),
            ("check", ConversationKind::Check),
            ("loop", ConversationKind::Loop),
        ] {
            assert_eq!(ConversationKind::from_internal(internal), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).expect("serialize"),
                json!(internal)
            );
        }
    }

    #[test]
    fn conversations_truncate_utf8_cuts_at_a_char_boundary() {
        assert_eq!(truncate_utf8("hello", 10), ("hello", false));
        assert_eq!(truncate_utf8("hello", 3), ("hel", true));
        // "é" is two bytes: cutting inside it backs off to the boundary.
        assert_eq!(truncate_utf8("aé", 2), ("a", true));
        assert_eq!(truncate_utf8("看板", 4), ("看", true));
        assert_eq!(truncate_utf8("", 0), ("", false));
    }
}
