//! `notify/*` (`notify`): desktop notifications, toasts in the Codeg windows,
//! and messages to the user's IM channels.
//!
//! The gateway (stream M3) posts system notifications through
//! `codeg-core/commands/notification.rs` on the desktop; a server backend has
//! no desktop, so its clients decide how to show it. Toasts, and system
//! notifications on a server, reach the frontend as the
//! [`crate::contrib::NOTIFY_EVENT`] event. Channel messages go through the IM
//! channel manager and fail with `unavailable` when no channel is configured.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Longest notification or toast title, in characters.
pub const MAX_TITLE_CHARS: usize = 200;

/// Longest notification body, toast message or channel text, in characters.
pub const MAX_BODY_CHARS: usize = 4000;

/// Params of `notify/system`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SystemNotificationParams {
    /// The title, at most 200 characters.
    #[schemars(length(max = 200))]
    pub title: String,
    /// The body, at most 4000 characters.
    #[schemars(length(max = 4000))]
    pub body: String,
    /// What clicking it opens, where the platform reports clicks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<NotifyTarget>,
}

/// Params of `notify/toast`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToastParams {
    /// The message, at most 4000 characters.
    #[schemars(length(max = 4000))]
    pub message: String,
    /// A title above it, at most 200 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 200))]
    pub title: Option<String>,
    /// Its tone; omitted = `info`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<ToastTone>,
    /// What its action button opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<NotifyTarget>,
}

/// The tone of a toast.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ToastTone {
    /// Neutral information.
    #[default]
    Info,
    /// Something worked.
    Success,
    /// Something needs attention.
    Warning,
    /// Something failed.
    Error,
}

/// Params of `notify/channel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChannelMessageParams {
    /// The message, at most 4000 characters.
    #[schemars(length(max = 4000))]
    pub text: String,
    /// The channel to send to; omitted = every channel the user enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
}

/// Something a notification or toast opens in Codeg.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum NotifyTarget {
    /// A conversation.
    Conversation {
        /// The conversation's id.
        conversation_id: String,
    },
    /// A board task.
    Task {
        /// The task's id.
        task_id: String,
    },
    /// One of this extension's panels.
    Panel {
        /// The panel's `id` in the manifest.
        panel: String,
    },
    /// A web page, in the system browser.
    Url {
        /// An `http` or `https` URL.
        url: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn notify_target_and_toast_wire_forms() {
        let toast = ToastParams {
            message: "3 new errors".to_owned(),
            title: None,
            tone: Some(ToastTone::Warning),
            open: Some(NotifyTarget::Panel {
                panel: "errors".to_owned(),
            }),
        };
        let wire = serde_json::to_value(&toast).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "message": "3 new errors",
                "tone": "warning",
                "open": { "kind": "panel", "panel": "errors" }
            })
        );
        let back: ToastParams = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, toast);

        let target: NotifyTarget =
            serde_json::from_value(json!({ "kind": "conversation", "conversationId": "8" }))
                .expect("deserialize");
        assert_eq!(
            target,
            NotifyTarget::Conversation {
                conversation_id: "8".to_owned()
            }
        );
        assert_eq!(ToastTone::default(), ToastTone::Info);
    }
}
