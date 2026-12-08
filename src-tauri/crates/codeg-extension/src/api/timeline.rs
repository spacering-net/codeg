//! `conversations/appendTimelineItem` and `conversations/removeTimelineItem`
//! (`timeline:write`, phase two, plan §6.2 and §8.5): an extension's own items
//! in a conversation's timeline, kept by Codeg.
//!
//! An item is identified by `(conversation, extension, kind, id)`: appending
//! an existing one replaces its `data` and keeps its place. `kind` names one
//! of the extension's `contributes.timelineItems`, whose renderer draws it.
//! Each extension may keep at most [`MAX_TIMELINE_ITEMS_PER_CONVERSATION`]
//! items per conversation; `data` is at most [`MAX_TIMELINE_ITEM_DATA_BYTES`]
//! of JSON text. The gateway (stream B2) stores them; uninstalling the
//! extension or deleting the conversation removes them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How many items one extension may keep in one conversation. Appending a
/// new one past this fails with `rate_limited`; replacing an existing one
/// always works.
pub const MAX_TIMELINE_ITEMS_PER_CONVERSATION: usize = 64;

/// The longest `data` of one item, in bytes of its JSON text.
pub const MAX_TIMELINE_ITEM_DATA_BYTES: usize = 64 * 1024;

/// The longest item `id`, in bytes.
pub const MAX_TIMELINE_ITEM_ID_BYTES: usize = 128;

/// Params of `conversations/appendTimelineItem`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AppendTimelineItemParams {
    /// The conversation.
    pub conversation_id: String,
    /// Which of the extension's `contributes.timelineItems` draws it.
    pub kind: String,
    /// The item's id, chosen by the extension (1–128 bytes). Appending an
    /// id that exists replaces that item's data.
    pub id: String,
    /// What the renderer shows: the declarative spec's state, or the frame
    /// panel's input. At most 64 KiB of JSON.
    pub data: Value,
}

/// Result of `conversations/appendTimelineItem`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AppendTimelineItemResult {
    /// `true` when the item is new, `false` when an existing one was
    /// replaced.
    pub created: bool,
}

/// Params of `conversations/removeTimelineItem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoveTimelineItemParams {
    /// The conversation.
    pub conversation_id: String,
    /// The item's kind.
    pub kind: String,
    /// The item's id.
    pub id: String,
}

/// One extension item of a conversation's timeline, as the frontend gets it
/// (`extensions_timeline_items`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TimelineItem {
    /// The conversation.
    pub conversation_id: String,
    /// The extension that keeps it (`dev:` prefixed for a linked development
    /// folder).
    pub instance: crate::ids::InstanceId,
    /// Which of the extension's `contributes.timelineItems` draws it.
    pub kind: String,
    /// The extension's id for it.
    pub id: String,
    /// What the renderer shows.
    pub data: Value,
    /// When it was first appended (Unix epoch milliseconds): where it sits in
    /// the timeline.
    pub created_at: i64,
    /// When its data last changed (Unix epoch milliseconds).
    pub updated_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn timeline_params_wire_form() {
        let params: AppendTimelineItemParams = serde_json::from_value(json!({
            "conversationId": "12",
            "kind": "testReport",
            "id": "run-1",
            "data": { "passed": 3 }
        }))
        .expect("deserialize");
        assert_eq!(params.kind, "testReport");
        assert_eq!(params.data["passed"], json!(3));
        assert_eq!(
            serde_json::to_value(AppendTimelineItemResult { created: true }).expect("serialize"),
            json!({ "created": true })
        );
        let remove: RemoveTimelineItemParams = serde_json::from_value(json!({
            "conversationId": "12", "kind": "testReport", "id": "run-1"
        }))
        .expect("deserialize");
        assert_eq!(remove.id, "run-1");
    }
}
