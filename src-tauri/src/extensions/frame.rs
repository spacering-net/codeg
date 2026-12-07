//! iframe panels, single-file step P7a (extensions plan §8.4): the backend of
//! `extensions_frame_open`, `extensions_frame_call` and
//! `extensions_frame_close`.
//!
//! Owner after wave 0: FR.
//!
//! - **Open**: reads the panel's entry HTML from the activation's package
//!   (`ui/…`, inside the package root only), injects the host's CSP
//!   `<meta http-equiv="Content-Security-Policy">` and the bootstrap
//!   `<script type="application/json" id="codeg-frame-bootstrap">` with a
//!   one-time credential, and registers the frame (frame id → instance,
//!   activation, panel, credential). The document is set as `srcdoc` by the
//!   frontend; nothing ever navigates to extension content.
//! - **Call**: `frame/request` becomes the process's `panel/request` (the
//!   panel is the frame's); any other method is a host API call through the
//!   gateway with `CallSurface::Frame` and the frame's activation — never an
//!   identity taken from the call. An unknown frame, or one whose activation
//!   is no longer current, answers `CallOutcome::Error` with `unavailable`.
//! - **Close**: forgets the frame. Frames of a revoked activation are
//!   forgotten when the call path notices the activation moved on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use codeg_extension::cli_wire::CallOutcome;
use codeg_extension::frame::FrameDocument;
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::{ActivationRef, PanelKey};
use codeg_extension::protocol::PanelContext;
use codeg_extension::runtime::{ActivationSource, ExtensionLifecycle, InboundDispatcher};
use codeg_extension::{ExtError, ExtResult};
use serde_json::Value;

/// The Content-Security-Policy injected into every panel document:
/// inline scripts and styles only (the document is self-contained, P7a), no
/// network, no frames, no form targets.
pub const FRAME_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; \
     style-src 'unsafe-inline'; img-src data: blob:; font-src data:; \
     media-src data: blob:; connect-src 'none'; frame-src 'none'; \
     form-action 'none'; base-uri 'none'";

/// What [`FrameRegistry`] needs.
pub struct FrameDeps {
    /// The host's revocation gate.
    pub gate: Arc<RevocationGate>,
    /// The current activations (the panel's package and manifest).
    pub activations: Arc<dyn ActivationSource>,
    /// Starts the process for `frame/request`.
    pub lifecycle: Arc<dyn ExtensionLifecycle>,
    /// The gateway: host API calls from frames.
    pub dispatcher: Arc<dyn InboundDispatcher>,
}

/// One open iframe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameEntry {
    /// The panel.
    pub key: PanelKey,
    /// The activation the frame is bound to.
    pub activation: ActivationRef,
}

/// The open iframe panels. One per host.
pub struct FrameRegistry {
    // Skeleton (FR): read once the registry is implemented.
    #[allow(dead_code)]
    deps: FrameDeps,
    #[allow(dead_code)]
    frames: Mutex<HashMap<String, FrameEntry>>,
}

impl FrameRegistry {
    /// An empty registry.
    pub fn new(deps: FrameDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            frames: Mutex::new(HashMap::new()),
        })
    }

    /// `extensions_frame_open`: the panel's document with the CSP and the
    /// bootstrap injected, and the frame registered. `methods` lists the
    /// host methods the frame may call (frame-callable and granted).
    ///
    /// Errors: `not_found` (no such active `frame` panel), `invalid_state`
    /// (entry missing or outside `ui/`), `internal` (read failed).
    pub async fn open(&self, key: &PanelKey) -> ExtResult<FrameDocument> {
        // NOT_IMPLEMENTED(FR)
        let _ = key;
        Err(ExtError::not_implemented("FR"))
    }

    /// `extensions_frame_call`: see the module docs. Never an `Err` for the
    /// extension's own failure or an unknown frame (both are
    /// `CallOutcome::Error`).
    pub async fn call(
        &self,
        frame_id: &str,
        method: &str,
        params: Option<Value>,
        context: Option<PanelContext>,
    ) -> ExtResult<CallOutcome> {
        // NOT_IMPLEMENTED(FR)
        let _ = (frame_id, method, params, context);
        Err(ExtError::not_implemented("FR"))
    }

    /// `extensions_frame_close`: forgets the frame; unknown ids are fine.
    pub fn close(&self, frame_id: &str) {
        // NOT_IMPLEMENTED(FR)
        let _ = frame_id;
    }

    /// The registered frame, if any.
    pub fn get(&self, frame_id: &str) -> Option<FrameEntry> {
        // NOT_IMPLEMENTED(FR)
        let _ = frame_id;
        None
    }
}

/// Injects `csp` and the bootstrap JSON into `html`: right after `<head>`
/// (case-insensitive), or at the start when the document has none. The
/// bootstrap's JSON is escaped so `</script>` cannot end the element.
pub fn inject_into_document(html: &str, csp: &str, bootstrap_json: &str) -> String {
    // NOT_IMPLEMENTED(FR)
    let _ = (csp, bootstrap_json);
    html.to_owned()
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "FR: pending"]
    async fn frame_open_injects_csp_and_bootstrap_and_registers() {
        // An active extension with a frame panel entry ui/index.html: the
        // document has the CSP meta and the bootstrap script with a fresh
        // credential; get(frame_id) returns the panel and activation.
    }

    #[tokio::test]
    #[ignore = "FR: pending"]
    async fn frame_open_rejects_declarative_unknown_or_escaping_entries() {
        // A declarative panel, an unknown panel: not_found; an entry with
        // `..` or a symlink out of the package: invalid_state.
    }

    #[test]
    #[ignore = "FR: pending"]
    fn frame_inject_escapes_script_end_and_handles_missing_head() {
        // A bootstrap containing "</script>" is escaped; a document without
        // <head> gets the injection at the start.
    }

    #[tokio::test]
    #[ignore = "FR: pending"]
    async fn frame_request_becomes_panel_request_for_its_panel() {
        // call(frame/request {name, input}) sends panel/request with the
        // frame's panel and the given context; the result is CallOutcome::Ok.
    }

    #[tokio::test]
    #[ignore = "FR: pending"]
    async fn frame_host_calls_go_through_the_gateway_as_frame_surface() {
        // call("conversations/list"): the FakeDispatcher sees a CallContext
        // with surface Frame, frame = frame id, the frame's activation.
    }

    #[tokio::test]
    #[ignore = "FR: pending"]
    async fn frame_unknown_or_revoked_frame_is_unavailable() {
        // An unknown frame id, or one whose activation was revoked:
        // CallOutcome::Error unavailable, nothing sent (plan §11.10 "端口作废
        // 后调不通").
    }

    #[tokio::test]
    #[ignore = "FR: pending"]
    async fn frame_close_forgets_and_tolerates_unknown_ids() {
        // close(id) then get(id) is None; close("nope") does nothing.
    }
}
