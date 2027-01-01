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
//!    - frame → host requests answered by the Codeg window itself, never by
//!      the gateway ([`WINDOW_METHODS`]: `ui/openUrl`, `ui/open`,
//!      `ui/launchPanel`, `ui/setPageAction`): they act on that window only;
//!    - frame → host notifications: `frame/resize` ([`FrameResizeParams`])
//!      and `frame/watchFileDrag` ([`FrameWatchFileDragParams`], API 1.8);
//!    - host → frame notifications: `frame/context` ([`FrameContext`]) when
//!      the theme, language, workspace or conversation changes (the iframe is
//!      never rebuilt for that), `frame/action` ([`FrameActionParams`], API
//!      1.3) when the user clicks one of the page's header actions that has
//!      no `command`, `frame/fileDrag` ([`FrameFileDragParams`], API 1.8)
//!      while files are dragged over a frame that asked for it, and
//!      `frame/revoked` ([`FrameRevokedParams`]) right before the port is
//!      closed.
//!
//! A port is bound to (backend, extension instance, activation, frame
//! instance); rebuilding the iframe, or updating or disabling the extension,
//! revokes it.

use std::collections::BTreeMap;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{ApiVersion, CallSurface, EmptyResult, SchemaFn, METHODS};
use crate::ids::{ActivationId, InstanceId};
use crate::manifest::PanelPlacement;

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

/// `frame/action` (host → frame, notification, API 1.3): the user clicked
/// one of the page's header actions that has no `command`.
pub const FRAME_ACTION: &str = "frame/action";

/// `frame/fileDrag` (host → frame, notification, API 1.8): files dragged
/// from the system are over the frame, left it or were dropped on it. Only in
/// the desktop app, and only to a frame that asked with
/// [`FRAME_WATCH_FILE_DRAG`].
pub const FRAME_FILE_DRAG: &str = "frame/fileDrag";

/// `frame/watchFileDrag` (frame → host, notification, API 1.8): whether the
/// frame wants `frame/fileDrag`.
pub const FRAME_WATCH_FILE_DRAG: &str = "frame/watchFileDrag";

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

/// `ui/openUrl` (frame → window, request): opens a web, `mailto:` or `tel:`
/// address outside Codeg, after the user agreed.
pub const UI_OPEN_URL: &str = "ui/openUrl";

/// `ui/open` (frame → window, request): shows a conversation, task or folder
/// in the window.
pub const UI_OPEN: &str = "ui/open";

/// `ui/launchPanel` (frame → window, request): opens one of the extension's
/// own panels in the window, optionally handing it a `launch` value.
pub const UI_LAUNCH_PANEL: &str = "ui/launchPanel";

/// `ui/setPageAction` (frame → window, request, API 1.3): sets the badge,
/// disabled and busy state of one of the page's header actions.
pub const UI_SET_PAGE_ACTION: &str = "ui/setPageAction";

/// The largest `launch` value of `ui/launchPanel` (and `codeg.launchPanel`),
/// as compact JSON, in bytes.
pub const MAX_FRAME_LAUNCH_BYTES: usize = 4096;

fn schema_of<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<T>()
}

/// One method a frame calls on the Codeg window that shows it.
#[derive(Debug, Clone, Copy)]
pub struct WindowMethodSpec {
    /// The method name on the wire.
    pub name: &'static str,
    /// One line for the SDK's doc comment and the method reference.
    pub summary: &'static str,
    /// The API minor version (of [`crate::api::API_MAJOR`]) that added it.
    pub since: u32,
    /// The params' schema.
    pub params_schema: SchemaFn,
    /// The result's schema.
    pub result_schema: SchemaFn,
}

/// The methods a frame calls on the window that shows it. They are not host
/// API methods ([`METHODS`]): the window answers them itself (a backend
/// event would reach every window), the gateway refuses them, and they need
/// no capability. `frame/ready` lists them for every frame; the window
/// refuses `ui/setPageAction` from a frame that is not the extension page's.
pub static WINDOW_METHODS: &[WindowMethodSpec] = &[
    WindowMethodSpec {
        name: UI_OPEN_URL,
        summary: "Opens an http(s), mailto or tel URL outside Codeg once the user agrees (they may always allow a web site).",
        since: 2,
        params_schema: schema_of::<OpenUrlParams>,
        result_schema: schema_of::<OpenUrlResult>,
    },
    WindowMethodSpec {
        name: UI_OPEN,
        summary: "Shows a conversation, task or folder in the Codeg window.",
        since: 2,
        params_schema: schema_of::<OpenTargetParams>,
        result_schema: schema_of::<EmptyResult>,
    },
    WindowMethodSpec {
        name: UI_LAUNCH_PANEL,
        summary: "Opens one of the extension's own panels in the Codeg window, handing an iframe panel `launch` (FrameContext.launch).",
        since: 2,
        params_schema: schema_of::<LaunchPanelParams>,
        result_schema: schema_of::<EmptyResult>,
    },
    WindowMethodSpec {
        name: UI_SET_PAGE_ACTION,
        summary: "Sets the badge, disabled and busy state of one of the page's header actions (contributes.panels[].actions); only the frame shown as that panel's page may call it.",
        since: 3,
        params_schema: schema_of::<SetPageActionParams>,
        result_schema: schema_of::<EmptyResult>,
    },
];

/// The window method named `name`, if any.
pub fn window_method(name: &str) -> Option<&'static WindowMethodSpec> {
    WINDOW_METHODS.iter().find(|spec| spec.name == name)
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
    /// The methods this frame may call: the frame-callable host API methods
    /// the extension holds the capabilities for, and the window methods
    /// (`ui/openUrl`, `ui/open`, `ui/launchPanel`).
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
    /// The workspace folder the window shows, if any (none in chat mode: a
    /// conversation without a workspace folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<FrameWorkspace>,
    /// The conversation the window shows, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<FrameConversation>,
    /// What the panel was last launched with (`ui/launchPanel`,
    /// `codeg.launchPanel`), if it was. Each launch has a new `id`: act on
    /// an `id` once, however often it comes again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<FrameLaunch>,
}

/// A launch of the panel: the `launch` value of `ui/launchPanel` or
/// `codeg.launchPanel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameLaunch {
    /// This launch's id, new for every launch.
    pub id: String,
    /// The `launch` value, as the caller sent it.
    pub data: Value,
}

/// Codeg's theme, for the panel to match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameTheme {
    /// Light or dark.
    pub mode: ThemeMode,
    /// Codeg's CSS custom properties and their current values, e.g.
    /// `{"--background": "oklch(1 0 0)"}`. Includes `--font-sans` (the
    /// interface font) and, only while Codeg shows a workspace background,
    /// `--ws-surface-alpha` (the panels' opacity, 0–1).
    pub variables: BTreeMap<String, String>,
    /// Codeg's zoom, in percent (80–300; 100 is the default): set the
    /// document's root font size to `16px * zoom / 100`. Absent from older
    /// Codeg versions: treat as 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 80, max = 300))]
    pub zoom: Option<u16>,
    /// The interface font's file, when it is one of Codeg's built-in fonts
    /// (the panel cannot load Codeg's copy itself). Register it under its
    /// `family` with `FontFace` (the SDK's `applyTheme` does), and
    /// `--font-sans` uses it. Absent when the interface font is a system or
    /// user-installed one (the panel has it already), and from older Codeg
    /// versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<FrameFont>,
    /// The looks the chosen extension theme gives components (its `decor`),
    /// for the current mode: a style sheet (API 1.7). Put it in a `<style>`
    /// and set `data-theme-decor` on the document's root, which every rule
    /// is under (the SDK's `applyTheme` does both). Its selectors find the
    /// components of the SDK's UI kit, and what the panel itself marks with
    /// `data-decor-part`: `button`, `field`, `menu`, `menuItem`, `card` or
    /// `notice`. Images in it are `data:` URLs. Absent when the theme has
    /// none, and from older Codeg versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decor: Option<String>,
}

/// One of Codeg's built-in interface fonts, for the panel to register.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameFont {
    /// The CSS family name Codeg uses for it, the first family of
    /// `--font-sans`, e.g. `Inter Variable`.
    pub family: String,
    /// The font's Latin subset (variable weight) as a
    /// `data:font/woff2;base64,…` URL.
    pub data: String,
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

/// Params of `frame/action` (API 1.3): the user clicked the page header
/// action `id` (one without `command`) of the panel this frame shows as a
/// page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameActionParams {
    /// The action's `id` in the manifest.
    pub id: String,
}

/// Params of `frame/watchFileDrag` (API 1.8): whether the frame wants
/// `frame/fileDrag`. A frame gets none until it asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FrameWatchFileDragParams {
    /// Whether to send them from now on.
    pub watch: bool,
}

/// Params of `frame/fileDrag` (API 1.8): files dragged from the system over
/// this frame, in the desktop app (in a browser the page gets the DOM's own
/// drag events instead). `x` and `y` are in the iframe's CSS pixels, from its
/// top left corner, as `clientX` and `clientY` are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FrameFileDragParams {
    /// The files came over the frame.
    Enter {
        /// From the left edge.
        x: u32,
        /// From the top edge.
        y: u32,
    },
    /// They moved over the frame.
    Over {
        /// From the left edge.
        x: u32,
        /// From the top edge.
        y: u32,
    },
    /// They left the frame, or the drag was given up.
    Leave,
    /// They were dropped on the frame, which ends the drag without a
    /// `leave`. In a window of a remote workspace the files are uploaded
    /// first: the frame gets `leave` at once and `drop` when they are there.
    Drop {
        /// From the left edge.
        x: u32,
        /// From the top edge.
        y: u32,
        /// The absolute paths of the files on the machine Codeg's backend
        /// runs on. A folder may be among them, except in a remote
        /// workspace, where files that could not be uploaded are left out.
        paths: Vec<String>,
    },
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

/// Params of `ui/openUrl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpenUrlParams {
    /// The address: `http:`, `https:`, `mailto:` or `tel:`. Codeg shows it in
    /// full and asks the user first, unless they always allow its web site
    /// for this extension (`mailto:` and `tel:` are asked every time). Other
    /// schemes are refused.
    pub url: String,
}

/// Result of `ui/openUrl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpenUrlResult {
    /// `true` when it was opened; `false` when the user said no, or a newer
    /// `ui/openUrl` from the same frame took the question's place.
    pub opened: bool,
}

/// What `ui/open` shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum OpenTargetKind {
    /// A conversation, in its folder's tab.
    Conversation,
    /// A board task, with its detail open.
    Task,
    /// A workspace folder, with a new conversation in it.
    Folder,
}

/// Params of `ui/open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpenTargetParams {
    /// What to show.
    pub kind: OpenTargetKind,
    /// Its id (`conversationId`, `taskId` or `folderId`).
    pub id: String,
}

/// Params of `ui/launchPanel` (and of the declarative action
/// `codeg.launchPanel`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LaunchPanelParams {
    /// The panel's `id` in this extension's manifest (only the extension's
    /// own panels).
    pub panel: String,
    /// Where to open it (one of its placements); omitted = its first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<PanelPlacement>,
    /// Handed to an iframe panel as `FrameContext.launch.data` (at most
    /// 4096 bytes as JSON): in `frame/ready` when the panel opens, in a
    /// `frame/context` when it is open already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<Value>,
}

/// Params of `ui/setPageAction` (API 1.3): the state of one of the page's
/// header actions. A field left out keeps its value; every action starts
/// with no badge, enabled and not busy, and starts so again when the frame
/// is rebuilt or closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SetPageActionParams {
    /// The action's `id` in the panel's `actions`.
    pub id: String,
    /// The count shown on the button (more than 99 shows `99+`); `0` or
    /// `null` removes it.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<u32>")]
    pub badge: Option<Option<u32>>,
    /// Whether the button is disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    /// Whether the button shows a spinner in place of its icon (and cannot
    /// be clicked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy: Option<bool>,
}

/// A field that is there, `null` included (`Some(None)`); with
/// `#[serde(default)]`, one that is left out is `None`.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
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
            FRAME_ACTION,
            FRAME_FILE_DRAG,
            FRAME_WATCH_FILE_DRAG,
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
                zoom: Some(110),
                font: Some(FrameFont {
                    family: "Inter Variable".to_owned(),
                    data: "data:font/woff2;base64,d09GMg==".to_owned(),
                }),
                decor: Some(":root[data-theme-decor] button{}".to_owned()),
            },
            locale: "en".to_owned(),
            workspace: Some(FrameWorkspace {
                folder_id: "3".to_owned(),
                name: "codeg".to_owned(),
                path: "/work/codeg".to_owned(),
            }),
            conversation: None,
            launch: Some(FrameLaunch {
                id: "l1".to_owned(),
                data: json!({ "key": "WEB-142" }),
            }),
        };
        let wire = serde_json::to_value(&context).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "theme": {
                    "mode": "dark",
                    "variables": { "--background": "oklch(0.2 0 0)" },
                    "zoom": 110,
                    "font": {
                        "family": "Inter Variable",
                        "data": "data:font/woff2;base64,d09GMg=="
                    },
                    "decor": ":root[data-theme-decor] button{}"
                },
                "locale": "en",
                "workspace": { "folderId": "3", "name": "codeg", "path": "/work/codeg" },
                "launch": { "id": "l1", "data": { "key": "WEB-142" } }
            })
        );
        let back: FrameContext = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, context);

        // What an older Codeg sent (no zoom, no font, no launch) still reads.
        let old: FrameContext = serde_json::from_value(json!({
            "theme": { "mode": "light", "variables": {} },
            "locale": "en"
        }))
        .expect("deserialize");
        assert_eq!(old.theme.zoom, None);
        assert_eq!(old.theme.font, None);
        assert_eq!(old.launch, None);
    }

    #[test]
    fn frame_window_methods_are_not_host_methods() {
        let names: Vec<&str> = WINDOW_METHODS.iter().map(|spec| spec.name).collect();
        assert_eq!(
            names,
            [UI_OPEN_URL, UI_OPEN, UI_LAUNCH_PANEL, UI_SET_PAGE_ACTION]
        );
        assert_eq!(
            names,
            [
                "ui/openUrl",
                "ui/open",
                "ui/launchPanel",
                "ui/setPageAction"
            ]
        );
        assert_eq!(
            window_method(UI_SET_PAGE_ACTION).map(|spec| spec.since),
            Some(3)
        );
        let frame_callable = frame_methods();
        for spec in WINDOW_METHODS {
            // Never dispatched by the gateway, never offered as a host call.
            assert!(
                crate::api::Method::from_name(spec.name).is_none(),
                "{}",
                spec.name
            );
            assert!(
                crate::api::HostCall::parse(spec.name, None).is_err(),
                "{}",
                spec.name
            );
            assert!(!frame_callable.contains(&spec.name), "{}", spec.name);
            assert!(
                crate::protocol::protocol_method(spec.name).is_none(),
                "{}",
                spec.name
            );
            assert_eq!(
                window_method(spec.name).map(|found| found.name),
                Some(spec.name)
            );
            assert!(spec.since <= crate::api::API_MINOR, "{}", spec.name);
        }
        assert!(window_method("ui/openPanel").is_none());
    }

    #[test]
    fn frame_window_method_params_wire_form() {
        let open: OpenTargetParams =
            serde_json::from_value(json!({ "kind": "task", "id": "9" })).expect("deserialize");
        assert_eq!(open.kind, OpenTargetKind::Task);
        assert!(
            serde_json::from_value::<OpenTargetParams>(json!({ "kind": "file", "id": "9" }))
                .is_err()
        );
        let launch: LaunchPanelParams = serde_json::from_value(json!({
            "panel": "page",
            "placement": "page",
            "launch": { "key": "WEB-1" }
        }))
        .expect("deserialize");
        assert_eq!(launch.placement, Some(PanelPlacement::Page));
        assert_eq!(launch.launch, Some(json!({ "key": "WEB-1" })));
        let bare: LaunchPanelParams =
            serde_json::from_value(json!({ "panel": "page" })).expect("deserialize");
        assert_eq!(
            serde_json::to_value(&bare).expect("serialize"),
            json!({ "panel": "page" })
        );
        assert_eq!(
            serde_json::to_value(OpenUrlResult { opened: true }).expect("serialize"),
            json!({ "opened": true })
        );
    }

    #[test]
    fn frame_file_drag_wire_form() {
        for (params, wire) in [
            (
                FrameFileDragParams::Enter { x: 4, y: 0 },
                json!({ "kind": "enter", "x": 4, "y": 0 }),
            ),
            (
                FrameFileDragParams::Over { x: 5, y: 9 },
                json!({ "kind": "over", "x": 5, "y": 9 }),
            ),
            (FrameFileDragParams::Leave, json!({ "kind": "leave" })),
            (
                FrameFileDragParams::Drop {
                    x: 5,
                    y: 9,
                    paths: vec!["/tmp/a.txt".to_owned()],
                },
                json!({ "kind": "drop", "x": 5, "y": 9, "paths": ["/tmp/a.txt"] }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&params).expect("serialize"), wire);
            let back: FrameFileDragParams = serde_json::from_value(wire).expect("deserialize");
            assert_eq!(back, params);
        }
        assert!(serde_json::from_value::<FrameFileDragParams>(
            json!({ "kind": "drop", "x": 1, "y": 1 })
        )
        .is_err());
        assert!(serde_json::from_value::<FrameWatchFileDragParams>(json!({})).is_err());
    }

    #[test]
    fn frame_page_action_wire_form() {
        let action: FrameActionParams =
            serde_json::from_value(json!({ "id": "refresh" })).expect("deserialize");
        assert_eq!(action.id, "refresh");

        // Left out, `null` and a count are three different things.
        let read = |value: serde_json::Value| -> SetPageActionParams {
            serde_json::from_value(value).expect("deserialize")
        };
        let bare = read(json!({ "id": "a" }));
        assert_eq!((bare.badge, bare.disabled, bare.busy), (None, None, None));
        assert_eq!(read(json!({ "id": "a", "badge": null })).badge, Some(None));
        assert_eq!(
            read(json!({ "id": "a", "badge": 120 })).badge,
            Some(Some(120))
        );
        for value in [
            json!({ "id": "a" }),
            json!({ "id": "a", "badge": null }),
            json!({ "id": "a", "badge": 3, "disabled": true, "busy": false }),
        ] {
            assert_eq!(
                serde_json::to_value(read(value.clone())).expect("serialize"),
                value
            );
        }
        for wrong in [
            json!({}),
            json!({ "id": "a", "badge": -1 }),
            json!({ "id": "a", "badge": 1.5 }),
            json!({ "id": "a", "busy": "yes" }),
        ] {
            assert!(
                serde_json::from_value::<SetPageActionParams>(wrong.clone()).is_err(),
                "{wrong}"
            );
        }

        // The schema: only `id` is required; the badge is a non-negative
        // integer or null.
        let mut generator = schemars::SchemaGenerator::default();
        let schema = (window_method(UI_SET_PAGE_ACTION)
            .expect("listed")
            .params_schema)(&mut generator);
        let definitions = generator.definitions().clone();
        let reference = schema.to_value();
        let name = reference["$ref"]
            .as_str()
            .and_then(|path| path.rsplit('/').next())
            .expect("a named type");
        let params = &definitions[name];
        assert_eq!(params["required"], json!(["id"]));
        let badge = &params["properties"]["badge"];
        assert_eq!(badge["type"], json!(["integer", "null"]));
        assert_eq!(badge["minimum"], json!(0));
    }
}
