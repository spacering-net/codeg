//! iframe panels (`ui: "frame"`, plan §8.4): how a sandboxed panel and the
//! Codeg window that shows it find each other and talk.
//!
//! 1. The host fetches the panel's HTML through its authenticated transport
//!    and shows it with `srcdoc` in a sandboxed iframe
//!    (`allow-scripts allow-forms`, no `allow-same-origin`). Into the
//!    document it injects a one-time [`FrameBootstrap`] as
//!    `<script type="application/json" id="codeg-frame-bootstrap">…</script>`
//!    ([`FRAME_BOOTSTRAP_ELEMENT_ID`]).
//! 2. The document creates a `MessageChannel` and posts
//!    [`FrameWindowMessage::Hello`] (with the bootstrap's credential) to
//!    `window.parent`, transferring one port.
//! 3. The host accepts the port only if the credential is the one it issued
//!    for that iframe, unused, and `event.source` is that iframe's window.
//!    It then sends `frame/ready` ([`FrameReadyParams`]) on the port.
//! 4. From then on the port carries JSON-RPC 2.0 messages
//!    ([`crate::protocol::Message`], as structured-clone objects, not text):
//!    - frame → host requests: `frame/request` ([`FrameRequestParams`],
//!      forwarded to the extension process as `panel/request`), and the host
//!      API methods callable from a frame ([`frame_methods`]), all through
//!      the gateway;
//!    - frame → host notification: `frame/resize` ([`FrameResizeParams`]);
//!    - host → frame notifications: `frame/context` ([`FrameContext`]) when
//!      the theme, language, workspace or conversation changes (the iframe is
//!      never rebuilt for that), and `frame/revoked` ([`FrameRevokedParams`])
//!      right before the port is closed.
//!
//! A port is bound to (backend, extension instance, activation, frame
//! instance); rebuilding the iframe, or updating or disabling the extension,
//! revokes it.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{ApiVersion, CallSurface, METHODS};
use crate::ids::{ActivationId, InstanceId};

/// The version of the frame bridge described here.
pub const FRAME_PROTOCOL_VERSION: u32 = 1;

/// The `id` of the JSON script element holding the [`FrameBootstrap`].
pub const FRAME_BOOTSTRAP_ELEMENT_ID: &str = "codeg-frame-bootstrap";

/// The `type` of the hello message posted to the parent window.
pub const FRAME_HELLO_TYPE: &str = "codeg-frame-hello";

/// `frame/ready` (host → frame, notification): the port is accepted.
pub const FRAME_READY: &str = "frame/ready";

/// `frame/context` (host → frame, notification): the context changed.
pub const FRAME_CONTEXT: &str = "frame/context";

/// `frame/revoked` (host → frame, notification): the port is about to close.
pub const FRAME_REVOKED: &str = "frame/revoked";

/// `frame/request` (frame → host, request): forwarded to the process as
/// `panel/request`.
pub const FRAME_REQUEST: &str = "frame/request";

/// `frame/resize` (frame → host, notification): the content's height.
pub const FRAME_RESIZE: &str = "frame/resize";

/// The tallest height a frame may ask for, in CSS pixels; the host clamps
/// further to what the panel allows.
pub const MAX_FRAME_HEIGHT: u32 = 10_000;

/// The host API methods a frame may call: those whose surfaces include
/// [`CallSurface::Frame`], in table order. The gateway still checks the
/// extension's capabilities.
pub fn frame_methods() -> Vec<&'static str> {
    METHODS
        .iter()
        .filter(|spec| spec.allows_surface(CallSurface::Frame))
        .map(|spec| spec.name)
        .collect()
}

// Doc comments on wire types become the descriptions of the published JSON
// Schema, so they are written for extension authors.

/// What `extensions_frame_open` answers (CCR K0b-rt-1): the panel's
/// document, ready for `srcdoc`, and what the host needs to accept the
/// frame's port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameDocument {
    /// This iframe's id; the port and every `extensions_frame_call` use it.
    pub frame_id: String,
    /// The extension the panel belongs to.
    pub instance: InstanceId,
    /// The panel's `id` in the manifest.
    pub panel: String,
    /// The activation the frame is bound to: when the contributions'
    /// activation table moves on, the frame is revoked.
    pub activation: ActivationId,
    /// The entry HTML with the host's CSP `<meta>` and the bootstrap
    /// `<script id="codeg-frame-bootstrap">` already injected.
    pub html: String,
    /// The one-time credential injected into the document; the hello message
    /// must carry it.
    pub credential: String,
    /// The host API methods this frame may call (frame-callable and granted),
    /// for `frame/ready`.
    pub methods: Vec<String>,
}

/// What the host injects into the panel's document, as JSON in
/// `<script type="application/json" id="codeg-frame-bootstrap">`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameBootstrap {
    /// The bridge version (1).
    pub version: u32,
    /// A one-time credential: send it in the hello message. It works once,
    /// for this iframe only.
    pub credential: String,
}

/// A message the frame posts to its parent window (not on the port).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum FrameWindowMessage {
    /// Hands the host one end of a `MessageChannel` (transferred with the
    /// message) and proves which iframe it comes from.
    #[serde(rename = "codeg-frame-hello")]
    Hello {
        /// The bridge version the frame speaks (1).
        version: u32,
        /// The bootstrap's credential.
        credential: String,
    },
}

/// Params of `frame/ready`: the port is accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameReadyParams {
    /// The host API version.
    pub api: ApiVersion,
    /// The extension the panel belongs to.
    pub instance: InstanceId,
    /// The panel's `id` in the manifest.
    pub panel: String,
    /// This iframe's id (changes when the iframe is rebuilt).
    pub frame_id: String,
    /// The host API methods this frame may call (the frame-callable methods
    /// the extension holds the capabilities for).
    pub methods: Vec<String>,
    /// The panel's context.
    pub context: FrameContext,
}

/// What the panel is shown in: the params of `frame/context`, and part of
/// `frame/ready`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameContext {
    /// Codeg's theme.
    pub theme: FrameTheme,
    /// Codeg's interface language, e.g. `zh-CN`.
    pub locale: String,
    /// The workspace folder the window shows, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<FrameWorkspace>,
    /// The conversation the window shows, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<FrameConversation>,
}

/// Codeg's theme, for the panel to match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameTheme {
    /// Light or dark.
    pub mode: ThemeMode,
    /// Codeg's CSS custom properties and their current values, e.g.
    /// `{"--background": "oklch(1 0 0)"}`.
    pub variables: BTreeMap<String, String>,
}

/// Light or dark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ThemeMode {
    /// Light.
    Light,
    /// Dark.
    Dark,
}

/// A workspace folder, as a frame sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameWorkspace {
    /// The folder's id.
    pub folder_id: String,
    /// Its display name.
    pub name: String,
    /// Its absolute path on the backend's machine.
    pub path: String,
}

/// A conversation, as a frame sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameConversation {
    /// The conversation's id.
    pub conversation_id: String,
    /// Its title, once it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Params of `frame/request`: `codeg.request(name, input)` in the frame.
/// The host forwards it to the extension's process as `panel/request` for
/// this panel; the process's result (or error) is the response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameRequestParams {
    /// The request's name, chosen by the extension.
    pub name: String,
    /// The request's input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
}

/// Params of `frame/resize`: the height the frame's content needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameResizeParams {
    /// The content's height in CSS pixels (at most 10000); the host clamps
    /// it to what the panel allows.
    #[schemars(range(max = 10000))]
    pub height: u32,
}

/// Params of `frame/revoked`: the port is about to close; calls on it fail
/// from now on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameRevokedParams {
    /// Why.
    pub reason: FrameRevokeReason,
}

/// Why a frame's port was revoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum FrameRevokeReason {
    /// The extension was disabled, updated, reloaded or removed.
    Deactivated,
    /// The iframe is being rebuilt; a new one gets a new port.
    Replaced,
    /// The panel was closed.
    Closed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frame_hello_wire_form() {
        let hello = FrameWindowMessage::Hello {
            version: FRAME_PROTOCOL_VERSION,
            credential: "c0ffee".to_owned(),
        };
        let wire = serde_json::to_value(&hello).expect("serialize");
        assert_eq!(
            wire,
            json!({ "type": FRAME_HELLO_TYPE, "version": 1, "credential": "c0ffee" })
        );
        let back: FrameWindowMessage = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, hello);
        assert!(serde_json::from_value::<FrameWindowMessage>(json!({
            "type": "other",
            "version": 1,
            "credential": "x"
        }))
        .is_err());
    }

    #[test]
    fn frame_document_wire_form() {
        let document = FrameDocument {
            frame_id: "f1".to_owned(),
            instance: "acme.board".parse().expect("valid instance"),
            panel: "board".to_owned(),
            activation: ActivationId::new("a1").expect("valid activation"),
            html: "<!doctype html>".to_owned(),
            credential: "c0ffee".to_owned(),
            methods: vec!["storage/get".to_owned()],
        };
        let wire = serde_json::to_value(&document).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "frameId": "f1",
                "instance": "acme.board",
                "panel": "board",
                "activation": "a1",
                "html": "<!doctype html>",
                "credential": "c0ffee",
                "methods": ["storage/get"]
            })
        );
        let back: FrameDocument = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, document);
    }

    #[test]
    fn frame_methods_are_the_frame_callable_host_methods() {
        let methods = frame_methods();
        assert!(methods.contains(&"conversations/list"));
        assert!(methods.contains(&"storage/set"));
        assert!(!methods.contains(&"secrets/get"));
        assert!(!methods.contains(&"settings/get"));
        assert!(!methods.contains(&"ui/panelPost"));
        assert!(!methods.contains(&"log"));
        for name in [
            FRAME_READY,
            FRAME_CONTEXT,
            FRAME_REVOKED,
            FRAME_REQUEST,
            FRAME_RESIZE,
        ] {
            assert!(crate::api::Method::from_name(name).is_none(), "{name}");
            assert!(crate::protocol::protocol_method(name).is_none(), "{name}");
        }
    }

    #[test]
    fn frame_context_wire_form() {
        let context = FrameContext {
            theme: FrameTheme {
                mode: ThemeMode::Dark,
                variables: BTreeMap::from([(
                    "--background".to_owned(),
                    "oklch(0.2 0 0)".to_owned(),
                )]),
            },
            locale: "en".to_owned(),
            workspace: Some(FrameWorkspace {
                folder_id: "3".to_owned(),
                name: "codeg".to_owned(),
                path: "/work/codeg".to_owned(),
            }),
            conversation: None,
        };
        let wire = serde_json::to_value(&context).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "theme": { "mode": "dark", "variables": { "--background": "oklch(0.2 0 0)" } },
                "locale": "en",
                "workspace": { "folderId": "3", "name": "codeg", "path": "/work/codeg" }
            })
        );
        let back: FrameContext = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, context);
    }
}
