//! `prompt.before` (plan §7.3): asked before anything goes to the agent as
//! the user's turn: a prompt from any source (including one the user typed),
//! a steer typed during a running turn, or feedback the agent pulls.
//!
//! An extension can replace the text, remove attachments (never add any),
//! append text (visible, or hidden in an extension context frame), or deny.
//!
//! # Chain semantics
//!
//! Handlers run in extension id order. Each one sees `text` as left by the
//! previous handlers' `replace`, and the attachments the previous handlers
//! kept; appends are collected, not folded into `text`. The first `deny`
//! stops the chain.
//!
//! # How the seam applies a result
//!
//! - `replace_text`: the prompt's text blocks become one text block with this
//!   text, placed where the first text block was (first, when there was
//!   none). Extension-produced visible text goes through
//!   `strip_route_separator` again.
//! - `removed_attachments`: those attachment blocks are dropped; the rest
//!   keep their order.
//! - `visible_appends`: appended as ordinary text blocks, in order.
//! - `hidden_appends`: each extension's texts, joined, go into one
//!   `extension-context v1` frame (at most [`MAX_EXTENSION_CONTEXT_BYTES`]),
//!   attached together with the internal suffix when the prompt goes on the
//!   wire.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::hooks::{Deny, ExtensionText, HookDenial, HookDeps, HookTraceEntry, Origin};

/// Most bytes of hidden text one extension adds to one prompt (the body of its
/// `extension-context v1` frame). Hidden appends past the budget are dropped.
pub const MAX_EXTENSION_CONTEXT_BYTES: usize = 32 * 1024;

/// What is being sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum PromptKind {
    /// A prompt that starts a turn.
    Prompt,
    /// Text typed while a turn is running, steering it.
    Steer,
    /// Feedback the agent pulls through Codeg's MCP tools.
    Feedback,
}

/// The kind of an attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum PromptAttachmentKind {
    /// An image.
    Image,
    /// An embedded resource (file content sent along).
    Resource,
    /// A link to a resource (a file mention).
    ResourceLink,
}

/// An attachment of the prompt. Its content is not included.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromptAttachment {
    /// Identifies the attachment within this call; use it in
    /// `removeAttachments`.
    pub id: String,
    /// What kind of attachment.
    pub kind: PromptAttachmentKind,
    /// Its name, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its MIME type, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Its URI, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
}

/// The input of `prompt.before`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromptBeforeInput {
    /// The conversation, when it already exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The workspace folder, when the conversation belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The agent's id, e.g. `claude_code`.
    pub agent: String,
    /// A prompt, a steer or feedback.
    pub kind: PromptKind,
    /// Who is sending it.
    pub origin: Origin,
    /// The text: the prompt's text blocks in order, joined with a blank line
    /// (usually there is exactly one).
    pub text: String,
    /// The attachments, in order.
    #[serde(default)]
    pub attachments: Vec<PromptAttachment>,
}

/// Text to add after the prompt.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromptAppend {
    /// The text.
    pub text: String,
    /// `true` (the default): appended as ordinary text the user sees.
    /// `false`: sent to the agent in a hidden extension context frame (at most
    /// 32 KB per extension).
    #[serde(default = "visible_by_default")]
    pub visible: bool,
}

fn visible_by_default() -> bool {
    true
}

/// One extension's answer to `prompt.before`. Every field is optional; `{}`
/// changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PromptBeforeOutput {
    /// New text for the prompt, replacing `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    /// Ids of attachments to remove. Attachments cannot be added.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_attachments: Vec<String>,
    /// Text to add after the prompt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub append: Vec<PromptAppend>,
    /// Refuse to send. The user keeps their text and sees the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Deny>,
}

/// The merged result of `prompt.before` for one send.
///
/// `Default` is the neutral result: send the prompt unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PromptHookResult {
    /// The text that replaces the prompt's text blocks; `None` = unchanged.
    pub replace_text: Option<String>,
    /// Ids ([`PromptAttachment::id`]) of the attachments to drop, in input
    /// order, without duplicates.
    pub removed_attachments: Vec<String>,
    /// Visible text to append, in chain order.
    pub visible_appends: Vec<ExtensionText>,
    /// Hidden text for extension context frames, in chain order, already
    /// within [`MAX_EXTENSION_CONTEXT_BYTES`] per extension.
    pub hidden_appends: Vec<ExtensionText>,
    /// Set when an extension denied the send. Nothing else applies then.
    pub deny: Option<HookDenial>,
    /// The activations the result depends on.
    pub deps: HookDeps,
    /// What each extension did.
    pub trace: Vec<HookTraceEntry>,
}

impl PromptHookResult {
    /// Whether the prompt goes out exactly as it came in.
    pub fn is_unchanged(&self) -> bool {
        self.replace_text.is_none()
            && self.removed_attachments.is_empty()
            && self.visible_appends.is_empty()
            && self.hidden_appends.is_empty()
            && self.deny.is_none()
    }

    /// Whether what the user sees differs from what they wrote: a replaced
    /// text, a removed attachment or a visible append. (Hidden appends alone
    /// do not change the display copy.)
    pub fn changes_visible_prompt(&self) -> bool {
        self.replace_text.is_some()
            || !self.removed_attachments.is_empty()
            || !self.visible_appends.is_empty()
    }

    /// Whether an extension denied the send.
    pub fn is_denied(&self) -> bool {
        self.deny.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prompt_input_wire_form() {
        let input = PromptBeforeInput {
            conversation_id: Some("9".to_owned()),
            folder_id: None,
            agent: "codex".to_owned(),
            kind: PromptKind::Steer,
            origin: Origin::User,
            text: "fix PROJ-1".to_owned(),
            attachments: vec![PromptAttachment {
                id: "1".to_owned(),
                kind: PromptAttachmentKind::ResourceLink,
                name: Some("main.rs".to_owned()),
                mime_type: None,
                uri: Some("file:///repo/main.rs".to_owned()),
            }],
        };
        let wire = serde_json::to_value(&input).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "conversationId": "9",
                "agent": "codex",
                "kind": "steer",
                "origin": { "kind": "user" },
                "text": "fix PROJ-1",
                "attachments": [{
                    "id": "1",
                    "kind": "resourceLink",
                    "name": "main.rs",
                    "uri": "file:///repo/main.rs"
                }]
            })
        );
        let back: PromptBeforeInput = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, input);
    }

    #[test]
    fn prompt_output_defaults_appends_to_visible() {
        let output: PromptBeforeOutput = serde_json::from_value(json!({
            "replace": "fix PROJ-1 (Login fails)",
            "removeAttachments": ["2"],
            "append": [{ "text": "shown" }, { "text": "hidden", "visible": false }]
        }))
        .expect("deserialize");
        assert_eq!(output.replace.as_deref(), Some("fix PROJ-1 (Login fails)"));
        assert_eq!(output.remove_attachments, ["2"]);
        assert!(output.append[0].visible);
        assert!(!output.append[1].visible);
        assert_eq!(output.deny, None);

        let empty: PromptBeforeOutput = serde_json::from_value(json!({})).expect("deserialize");
        assert_eq!(empty, PromptBeforeOutput::default());
        assert_eq!(serde_json::to_value(&empty).expect("serialize"), json!({}));
    }

    #[test]
    fn prompt_result_change_predicates() {
        let mut result = PromptHookResult::default();
        assert!(result.is_unchanged());
        assert!(!result.changes_visible_prompt());

        result.hidden_appends.push(ExtensionText {
            instance: "acme.jira".parse().expect("valid instance"),
            text: "PROJ-1: Login fails".to_owned(),
        });
        assert!(!result.is_unchanged());
        assert!(!result.changes_visible_prompt());

        result.replace_text = Some("x".to_owned());
        assert!(result.changes_visible_prompt());
        assert!(!result.is_denied());
    }
}
