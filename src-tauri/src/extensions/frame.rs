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
//!
//! Resource step P7b (owner: FR2): opened with a resource base
//! ([`FrameRegistry::open_with_resources`]), a frame also gets a capability
//! for its revision's `ui/` files, a `<base href>` at that capability's URL
//! and a CSP that allows it ([`resources`]). The desktop serves them from a
//! loopback listener whose addresses no webview may navigate to
//! ([`listener`]); codeg-server from its public resource route.

pub mod resources;

#[cfg(feature = "tauri-runtime")]
pub mod listener;

use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use codeg_extension::api::{method_spec, parse_params, CallSurface};
use codeg_extension::cli_wire::CallOutcome;
use codeg_extension::frame::{
    frame_methods, FrameBootstrap, FrameDocument, FrameRequestParams, FRAME_BOOTSTRAP_ELEMENT_ID,
    FRAME_PROTOCOL_VERSION, FRAME_REQUEST,
};
use codeg_extension::gate::{InFlightKind, RevocationGate};
use codeg_extension::ids::{ActivationRef, PanelKey};
use codeg_extension::manifest::{PackagePath, PanelUi};
use codeg_extension::protocol::{
    PanelContext, PanelRequestParams, PANEL_REQUEST, PANEL_REQUEST_TIMEOUT,
};
use codeg_extension::runtime::{
    ActivationSource, ActiveExtension, CallContext, ExtensionLifecycle, InboundDispatcher,
    LifecycleError, RequestOptions, RunMode,
};
use codeg_extension::{ExtError, ExtResult};
use serde_json::Value;

/// The Content-Security-Policy injected into every panel document:
/// inline scripts and styles only (the document is self-contained, P7a), no
/// network, no frames, no form targets.
pub const FRAME_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; \
     style-src 'unsafe-inline'; img-src data: blob:; font-src data:; \
     media-src data: blob:; connect-src 'none'; frame-src 'none'; \
     form-action 'none'; base-uri 'none'";

/// The directory of a package that frame entries (and P7b resources) must
/// stay inside.
const FRAME_UI_DIR: &str = "ui";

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
///
/// The registry is the only source of a frame's identity: a call names its
/// frame id, and the panel and activation it acts for are read from here,
/// never from the call. The one-time credential is not kept: the frontend
/// that asked for the document checks the hello message against it (plan
/// §8.4 "桥接"), and the backend never sees the port.
pub struct FrameRegistry {
    deps: FrameDeps,
    frames: Mutex<Frames>,
    /// The desktop's resource listener, started the first time a window asks
    /// for the resource base (`listener`).
    #[cfg(feature = "tauri-runtime")]
    listener: tokio::sync::OnceCell<Arc<listener::FrameResourceListener>>,
}

/// The registrations, under one lock so a capability never outlives its
/// frame.
#[derive(Default)]
struct Frames {
    /// Frame id → the frame.
    entries: HashMap<String, FrameEntry>,
    /// Capability → its grant (P7b).
    grants: HashMap<String, resources::ResourceGrant>,
}

impl FrameRegistry {
    /// An empty registry.
    pub fn new(deps: FrameDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            frames: Mutex::new(Frames::default()),
            #[cfg(feature = "tauri-runtime")]
            listener: tokio::sync::OnceCell::new(),
        })
    }

    /// `extensions_frame_open`: the panel's document with the CSP and the
    /// bootstrap injected, and the frame registered. `methods` lists the
    /// host methods the frame may call (frame-callable and granted).
    ///
    /// Errors: `not_found` (no such active `frame` panel), `invalid_state`
    /// (entry missing or outside `ui/`), `internal` (read failed),
    /// `unavailable` (the activation moved on while the document was read).
    pub async fn open(&self, key: &PanelKey) -> ExtResult<FrameDocument> {
        self.open_with_resources(key, None).await
    }

    /// [`FrameRegistry::open`], and with `resource_base` (P7b) the frame
    /// also gets a capability for its revision's `ui/` files under that URL
    /// prefix: the document's `<base href>` points at it and its CSP allows
    /// it (see [`resources`]). `resource_base` is the client's: codeg-server's
    /// `…/api/extensions/frame/` for a browser, the desktop's loopback
    /// listener for a desktop window.
    ///
    /// Errors: those of `open`, and `invalid_params` for a `resource_base`
    /// that is not an `http(s)` URL ending in `/` without credentials, query
    /// or fragment.
    pub async fn open_with_resources(
        &self,
        key: &PanelKey,
        resource_base: Option<&str>,
    ) -> ExtResult<FrameDocument> {
        let resource_base = resource_base
            .map(resources::ResourceBase::parse)
            .transpose()?;
        let active = {
            let set = self.deps.activations.current();
            set.get(&key.instance).cloned().ok_or_else(|| {
                ExtError::not_found(format!("extension {} is not active", key.instance))
            })?
        };
        let entry = frame_entry(&active, key)?;
        let (ui_root, entry_path) = checked_entry_path(&active.package_dir, entry).await?;
        let bytes = tokio::fs::read(&entry_path).await.map_err(|error| {
            ExtError::internal(format!(
                "could not read the panel document {}: {error}",
                entry_path.display()
            ))
        })?;
        let decoded = String::from_utf8_lossy(&bytes);
        let text = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);

        let credential = uuid::Uuid::new_v4().simple().to_string();
        let bootstrap = FrameBootstrap {
            version: FRAME_PROTOCOL_VERSION,
            credential: credential.clone(),
        };
        let bootstrap_json = serde_json::to_string(&bootstrap)
            .map_err(|error| ExtError::internal(format!("frame bootstrap: {error}")))?;
        let capability = resource_base.as_ref().map(|_| resources::new_capability());
        let html = match resource_base.as_ref().zip(capability.as_deref()) {
            Some((base, capability)) => {
                let frame_resources = base.for_frame(capability, entry);
                inject(
                    text,
                    &frame_resources.csp(),
                    &bootstrap_json,
                    Some(&frame_resources.base_href),
                )
            }
            None => inject_into_document(text, FRAME_CSP, &bootstrap_json),
        };
        let methods = granted_frame_methods(&active);

        // The read above awaited: register only if the activation is still
        // the published one, so a frame never outlives the activation it was
        // opened for by more than one call.
        if !self.is_current(&active.activation) {
            return Err(ExtError::unavailable(format!(
                "extension {} was disabled or updated while its panel {:?} was opening",
                key.instance, key.panel
            )));
        }
        let frame_id = uuid::Uuid::new_v4().to_string();
        let registered = FrameEntry {
            key: key.clone(),
            activation: active.activation.clone(),
        };
        {
            let mut guard = self.lock_frames();
            let frames = &mut *guard;
            // Forget frames whose activation is gone: a window that closed
            // without `extensions_frame_close` must not leave its entry
            // behind for good. The set is read under the registry lock, so
            // it is at least as new as the one any registered frame was
            // checked against: a concurrent open for a newer activation is
            // never pruned by an older snapshot. Their capabilities go with
            // them.
            let set = self.deps.activations.current();
            frames
                .entries
                .retain(|_, frame| set.is_current(&frame.activation));
            let entries = &frames.entries;
            frames
                .grants
                .retain(|_, grant| entries.contains_key(&grant.frame_id));
            frames.entries.insert(frame_id.clone(), registered);
            if let Some(capability) = capability {
                frames.grants.insert(
                    capability,
                    resources::ResourceGrant::new(
                        frame_id.clone(),
                        active.activation.clone(),
                        ui_root,
                    ),
                );
            }
        }
        tracing::debug!(
            target: "codeg_lib::extensions::frame",
            "[extensions] opened frame {frame_id} for panel {key} ({})",
            active.activation
        );
        Ok(FrameDocument {
            frame_id,
            instance: key.instance.clone(),
            panel: key.panel.clone(),
            activation: active.activation.activation.clone(),
            html,
            credential,
            methods,
        })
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
        let Some(entry) = self.get(frame_id) else {
            return Ok(unavailable(format!(
                "no open iframe panel has the id {frame_id:?}"
            )));
        };
        if !self.is_current(&entry.activation) {
            self.close(frame_id);
            return Ok(revoked(&entry));
        }
        // A frame in use keeps its resource capability alive (P7b).
        self.touch_grants(frame_id);
        if method == FRAME_REQUEST {
            return Ok(self.panel_request(frame_id, &entry, params, context).await);
        }
        if !frame_methods().contains(&method) {
            return Ok(CallOutcome::Error {
                error: ExtError::method_not_found(format!(
                    "`{method}` cannot be called from an iframe panel"
                )),
            });
        }
        Ok(self.host_call(frame_id, &entry, method, params).await)
    }

    /// `extensions_frame_close`: forgets the frame and its resource
    /// capability; unknown ids are fine.
    pub fn close(&self, frame_id: &str) {
        let removed = {
            let mut frames = self.lock_frames();
            let removed = frames.entries.remove(frame_id);
            frames.grants.retain(|_, grant| grant.frame_id != frame_id);
            removed
        };
        if removed.is_some() {
            tracing::debug!(
                target: "codeg_lib::extensions::frame",
                "[extensions] closed frame {frame_id}"
            );
        }
    }

    /// The registered frame, if any.
    pub fn get(&self, frame_id: &str) -> Option<FrameEntry> {
        self.lock_frames().entries.get(frame_id).cloned()
    }

    /// Stops what the registry runs (the desktop's resource listener) and
    /// waits for it, briefly. Called once by `ExtensionHost::shutdown`.
    pub async fn shutdown(&self) {
        self.stop_resource_listener().await;
    }

    /// Nothing to stop: only the desktop has a resource listener.
    #[cfg(not(feature = "tauri-runtime"))]
    async fn stop_resource_listener(&self) {}

    fn lock_frames(&self) -> MutexGuard<'_, Frames> {
        // The maps stay consistent under a panic in another holder (every
        // critical section is a few inserts, removes or retains that leave
        // no half-done state behind).
        self.frames.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `activation` is still the published activation: in the
    /// activation set and in the gate (the gate revokes first).
    fn is_current(&self, activation: &ActivationRef) -> bool {
        self.deps.activations.current().is_current(activation)
            && self.deps.gate.is_valid(activation)
    }

    /// `frame/request` → the process's `panel/request` for the frame's own
    /// panel.
    async fn panel_request(
        &self,
        frame_id: &str,
        entry: &FrameEntry,
        params: Option<Value>,
        context: Option<PanelContext>,
    ) -> CallOutcome {
        let request: FrameRequestParams = match parse_params(FRAME_REQUEST, params) {
            Ok(request) => request,
            Err(error) => return CallOutcome::Error { error },
        };
        let handle = match self.deps.lifecycle.ensure_running(&entry.activation).await {
            Ok(handle) => handle,
            Err(error) => {
                if matches!(error, LifecycleError::NotActive { .. }) {
                    self.close(frame_id);
                }
                return CallOutcome::Error {
                    error: error.into(),
                };
            }
        };
        let params = PanelRequestParams {
            panel: entry.key.panel.clone(),
            name: request.name,
            input: request.input,
            context,
        };
        let params = match serde_json::to_value(&params) {
            Ok(params) => params,
            Err(error) => {
                return CallOutcome::Error {
                    error: ExtError::internal(format!("panel/request params: {error}")),
                }
            }
        };
        let result = handle
            .request(
                PANEL_REQUEST,
                params,
                RequestOptions::with_timeout(PANEL_REQUEST_TIMEOUT),
            )
            .await;
        self.settle(frame_id, entry, result)
    }

    /// A frame-callable host method, through the gateway, as the frame's
    /// activation.
    async fn host_call(
        &self,
        frame_id: &str,
        entry: &FrameEntry,
        method: &str,
        params: Option<Value>,
    ) -> CallOutcome {
        // Registered as in flight under the activation: its revocation
        // cancels the call (the context's token) and waits for it to end.
        let committed = self.deps.gate.commit(
            std::slice::from_ref(&entry.activation),
            InFlightKind::Other("frame-call"),
            |ticket| Ok::<_, Infallible>(ticket.cancellation().clone()),
        );
        let (cancel, guard) = match committed {
            Ok(committed) => committed.into_parts(),
            Err(_) => {
                self.close(frame_id);
                return revoked(entry);
            }
        };
        let ctx = CallContext {
            activation: entry.activation.clone(),
            surface: CallSurface::Frame,
            frame: Some(frame_id.to_owned()),
            in_hook: false,
            mode: RunMode::Normal,
            cancel,
        };
        let result = self
            .deps
            .dispatcher
            .dispatch(ctx, method, params.unwrap_or(Value::Null))
            .await;
        drop(guard);
        self.settle(frame_id, entry, result)
    }

    /// The answer to a call that was admitted while the activation was
    /// current: once the activation has moved on, the port is revoked, so
    /// even an answer that was already on its way is `unavailable` (and the
    /// frame is forgotten).
    fn settle(
        &self,
        frame_id: &str,
        entry: &FrameEntry,
        result: Result<Value, ExtError>,
    ) -> CallOutcome {
        if self.is_current(&entry.activation) {
            CallOutcome::from(result)
        } else {
            self.close(frame_id);
            revoked(entry)
        }
    }
}

/// `CallOutcome::Error` with `unavailable`.
fn unavailable(message: String) -> CallOutcome {
    CallOutcome::Error {
        error: ExtError::unavailable(message),
    }
}

/// The answer for a frame whose activation is no longer current.
fn revoked(entry: &FrameEntry) -> CallOutcome {
    unavailable(format!(
        "extension {} was disabled or updated: its iframe panel {:?} is closed",
        entry.key.instance, entry.key.panel
    ))
}

/// The frame panel `key` names in `active`'s manifest, and its entry.
fn frame_entry<'a>(active: &'a ActiveExtension, key: &PanelKey) -> ExtResult<&'a PackagePath> {
    let panel = active
        .manifest
        .contributes
        .panels
        .iter()
        .find(|panel| panel.id.as_str() == key.panel)
        .filter(|panel| panel.ui == PanelUi::Frame)
        .ok_or_else(|| {
            ExtError::not_found(format!(
                "extension {} has no iframe panel {:?}",
                key.instance, key.panel
            ))
        })?;
    let entry = panel.entry.as_ref().ok_or_else(|| {
        ExtError::invalid_state(format!(
            "the iframe panel {:?} of extension {} has no entry file",
            key.panel, key.instance
        ))
    })?;
    let lexically_inside = entry.is_inside(FRAME_UI_DIR)
        && entry
            .as_str()
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
    if !lexically_inside {
        return Err(ExtError::invalid_state(format!(
            "the iframe panel {:?} of extension {}: its entry {} is not under ui/",
            key.panel, key.instance, entry
        )));
    }
    Ok(entry)
}

/// The real paths of the package's `ui/` directory and of the entry, after
/// checking that the entry is a file that stays inside `package_dir/ui/`
/// once every symbolic link (or junction) along it is resolved.
async fn checked_entry_path(
    package_dir: &Path,
    entry: &PackagePath,
) -> ExtResult<(PathBuf, PathBuf)> {
    let not_inside = || {
        ExtError::invalid_state(format!(
            "the panel entry {entry} leaves the package's ui/ directory"
        ))
    };
    let package_root = canonical(package_dir, entry).await?;
    let ui_root = canonical(&package_dir.join(FRAME_UI_DIR), entry).await?;
    let entry_path = canonical(&entry.to_path(package_dir), entry).await?;
    if !ui_root.starts_with(&package_root) || ui_root == package_root {
        return Err(not_inside());
    }
    let inside_ui = entry_path.starts_with(&ui_root)
        && entry_path != ui_root
        && !entry_path
            .components()
            .any(|component| matches!(component, Component::ParentDir));
    if !inside_ui {
        return Err(not_inside());
    }
    let metadata = tokio::fs::metadata(&entry_path)
        .await
        .map_err(|error| read_error(&entry_path, entry, error))?;
    if !metadata.is_file() {
        return Err(ExtError::invalid_state(format!(
            "the panel entry {entry} is not a file"
        )));
    }
    Ok((ui_root, entry_path))
}

/// `path`, canonicalized; a missing file is the package's fault
/// (`invalid_state`), anything else an `internal` error.
async fn canonical(path: &Path, entry: &PackagePath) -> ExtResult<PathBuf> {
    tokio::fs::canonicalize(path)
        .await
        .map_err(|error| read_error(path, entry, error))
}

fn read_error(path: &Path, entry: &PackagePath, error: io::Error) -> ExtError {
    if error.kind() == io::ErrorKind::NotFound {
        ExtError::invalid_state(format!(
            "the panel entry {entry} is missing ({} does not exist)",
            path.display()
        ))
    } else {
        ExtError::internal(format!(
            "could not resolve the panel entry {entry} ({}): {error}",
            path.display()
        ))
    }
}

/// The frame-callable host methods `active` holds the capability for, in
/// method table order.
fn granted_frame_methods(active: &ActiveExtension) -> Vec<String> {
    frame_methods()
        .into_iter()
        .filter(
            |name| match method_spec(name).and_then(|spec| spec.capability) {
                None => true,
                Some(capability) => active.has_capability(capability),
            },
        )
        .map(str::to_owned)
        .collect()
}

/// Injects `csp` and the bootstrap JSON into `html` as the first markup the
/// HTML parser meets: right after a doctype that opens the document (only
/// whitespace before it), else at the very start. The bootstrap's JSON is
/// escaped so `</script>` cannot end the element.
///
/// Nothing the extension wrote is interpreted to find the spot: its
/// comments, `<html>`, `<head>` and any malformed markup all come after the
/// injection, so the parser always puts the CSP `<meta>` into the document's
/// head before it sees a single tag of the extension's. Skipping the doctype
/// keeps the document out of quirks mode; a doctype token always ends at its
/// first `>`.
///
/// The head the injection opens is the document's head, so the parser
/// ignores the extension's own `<head>` start tag that follows, attributes
/// and all (attributes of its `<html>` are still merged onto the root). To
/// keep them, the injection opens with an explicit `<head>` carrying the
/// attributes of the extension's `<head>` start tag when the parser would
/// have used that tag (see [`authored_head_attributes`]). That lookup only
/// decides which attributes to copy, never where the CSP goes: the injection
/// point above does not depend on it.
pub fn inject_into_document(html: &str, csp: &str, bootstrap_json: &str) -> String {
    inject(html, csp, bootstrap_json, None)
}

/// [`inject_into_document`], and with `base_href` (P7b) a
/// `<meta name="referrer" content="no-referrer">` and a `<base href>` right
/// after the CSP `<meta>`: before any element of the extension's that holds
/// a URL, and after the policy whose `base-uri` checks it. The parser uses
/// the first `<base href>`, so the extension's own cannot move it.
fn inject(html: &str, csp: &str, bootstrap_json: &str, base_href: Option<&str>) -> String {
    let head_attributes = authored_head_attributes(html);
    let head = if head_attributes.is_empty() {
        String::new()
    } else {
        format!("<head{head_attributes}>")
    };
    let base = match base_href {
        Some(href) => format!(
            "<meta name=\"referrer\" content=\"no-referrer\"><base href=\"{}\">",
            escape_attribute(href)
        ),
        None => String::new(),
    };
    let injection = format!(
        "{head}<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">{base}\
         <script type=\"application/json\" id=\"{FRAME_BOOTSTRAP_ELEMENT_ID}\">{}</script>",
        escape_attribute(csp),
        escape_script_json(bootstrap_json),
    );
    let at = injection_point(html);
    let mut out = String::with_capacity(html.len() + injection.len());
    out.push_str(&html[..at]);
    out.push_str(&injection);
    out.push_str(&html[at..]);
    out
}

/// Escapes a value for a double-quoted attribute.
fn escape_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Escapes JSON for the inside of a `<script>` element. `<`, `>` and `&`
/// can only occur inside JSON strings, where their `\u` escapes mean the
/// same, so neither `</script>` nor `<!--` can appear in the element.
fn escape_script_json(json: &str) -> String {
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

/// Where [`inject_into_document`] inserts: the byte offset right after a
/// doctype that opens the document, else 0. The offset is right after an
/// ASCII `>`, so it is a char boundary.
fn injection_point(html: &str) -> usize {
    let trimmed = html.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let start = html.len() - trimmed.len();
    let bytes = trimmed.as_bytes();
    let doctype = b"<!doctype";
    if bytes.len() < doctype.len() || !bytes[..doctype.len()].eq_ignore_ascii_case(doctype) {
        return 0;
    }
    match bytes.iter().position(|&byte| byte == b'>') {
        Some(end) => start + end + 1,
        None => 0,
    }
}

/// HTML whitespace as the tokenizer sees it (CR is folded into LF before
/// tokenizing; counted here so raw text needs no preprocessing).
const HTML_WHITESPACE: [u8; 5] = [b'\t', b'\n', 0x0c, b'\r', b' '];

/// The attributes of the extension's `<head>` start tag, serialized as
/// ` name="value"…`, when the HTML parser would have used that tag for the
/// document's head; empty otherwise (no `<head>` tag, no attributes, or the
/// head would already be implied by the time the tag comes).
///
/// Follows the tokenizer and the "before html"/"before head" insertion modes
/// of the HTML standard: only whitespace (also written as a character
/// reference, see [`whitespace_reference`]), comments (including the abrupt
/// `<!-->`/`<!--->` and the `--!>` ending), doctypes, bogus comments, an
/// `<html>` start tag and ignored end tags may come before `<head>`;
/// anything else implies the head and the tag is then ignored by the parser.
/// Every attribute name the parser accepts without turning it into
/// something else is copied (non-ASCII names included); names holding
/// characters that cannot be written back inside a tag unchanged (`"`, `'`,
/// `<`, a leading `=`, controls) are dropped. The first of duplicates wins
/// (as in the parser), and values keep their character references (decoded
/// the same way inside the double quotes they are written in) with `"`
/// escaped.
fn authored_head_attributes(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut at = 0;
    loop {
        loop {
            if bytes
                .get(at)
                .is_some_and(|byte| HTML_WHITESPACE.contains(byte))
            {
                at += 1;
            } else if let Some(len) = whitespace_reference(&bytes[at..]) {
                at += len;
            } else {
                break;
            }
        }
        let rest = &bytes[at..];
        if rest.first() != Some(&b'<') {
            return String::new();
        }
        let next = if rest.starts_with(b"<!--") {
            comment_end(&rest[4..]).map(|len| at + 4 + len)
        } else if rest.starts_with(b"<!") || rest.starts_with(b"<?") {
            // A doctype or a bogus comment: both end at the first `>`.
            position_after(rest, 2, b'>').map(|end| at + end)
        } else if rest.starts_with(b"</") {
            match rest.get(2) {
                Some(b'>') => Some(at + 3),
                Some(byte) if byte.is_ascii_alphabetic() => match parse_tag(html, at + 2) {
                    // `</head>`, `</body>`, `</html>` and `</br>` imply the
                    // head; other end tags are ignored before it.
                    Some(tag) if matches!(tag.name.as_str(), "head" | "body" | "html" | "br") => {
                        None
                    }
                    Some(tag) => Some(tag.end),
                    None => None,
                },
                Some(_) => position_after(rest, 2, b'>').map(|end| at + end),
                None => None,
            }
        } else if rest.get(1).is_some_and(u8::is_ascii_alphabetic) {
            match parse_tag(html, at + 1) {
                Some(tag) if tag.name == "html" => Some(tag.end),
                Some(tag) if tag.name == "head" => return serialize_attributes(&tag.attributes),
                _ => None,
            }
        } else {
            None
        };
        match next {
            Some(next) => at = next,
            None => return String::new(),
        }
    }
}

/// The length of a character reference at the start of `bytes` that the
/// tokenizer decodes to HTML whitespace (`&Tab;`, `&NewLine;`, or a numeric
/// reference to U+0009, U+000A, U+000C, U+000D or U+0020, with or without
/// its `;`); such a character is ignored before the head like a literal one.
fn whitespace_reference(bytes: &[u8]) -> Option<usize> {
    for named in [&b"&Tab;"[..], &b"&NewLine;"[..]] {
        if bytes.starts_with(named) {
            return Some(named.len());
        }
    }
    let rest = bytes.strip_prefix(b"&#")?;
    let (radix, digits_from) = match rest.first() {
        Some(b'x' | b'X') => (16, 1),
        _ => (10, 0),
    };
    let digits = &rest[digits_from..];
    let count = digits
        .iter()
        .take_while(|byte| char::from(**byte).is_digit(radix))
        .count();
    if count == 0 {
        return None;
    }
    let mut value: u32 = 0;
    for &digit in &digits[..count] {
        let digit = char::from(digit).to_digit(radix)?;
        value = value.saturating_mul(radix).saturating_add(digit);
    }
    if !matches!(value, 0x09 | 0x0a | 0x0c | 0x0d | 0x20) {
        return None;
    }
    let semicolon = usize::from(digits.get(count) == Some(&b';'));
    Some(2 + digits_from + count + semicolon)
}

/// The offset just past the first `byte` in `bytes[from..]`, if any.
fn position_after(bytes: &[u8], from: usize, byte: u8) -> Option<usize> {
    bytes
        .get(from..)?
        .iter()
        .position(|&b| b == byte)
        .map(|index| from + index + 1)
}

/// How many bytes after `<!--` the comment takes, through its end; `None`
/// when it never ends. A comment ends at `>` or `->` right after the `<!--`
/// (abrupt closing), else at the first `-->` or `--!>`.
fn comment_end(after_open: &[u8]) -> Option<usize> {
    if after_open.starts_with(b">") {
        return Some(1);
    }
    if after_open.starts_with(b"->") {
        return Some(2);
    }
    (0..after_open.len()).find_map(|index| {
        let tail = &after_open[index..];
        if tail.starts_with(b"-->") {
            Some(index + 3)
        } else if tail.starts_with(b"--!>") {
            Some(index + 4)
        } else {
            None
        }
    })
}

/// A tag as the HTML tokenizer reads it.
struct ParsedTag<'a> {
    /// ASCII-lowercased.
    name: String,
    /// Names ASCII-lowercased; values as written (quotes removed, character
    /// references not decoded). Duplicates kept, in order.
    attributes: Vec<(String, &'a str)>,
    /// The offset just past the tag's `>`.
    end: usize,
}

/// Tokenizes the tag whose name starts at `name_start` (just after `<` or
/// `</`); `None` when the document ends inside it (the parser drops it).
fn parse_tag(html: &str, name_start: usize) -> Option<ParsedTag<'_>> {
    let bytes = html.as_bytes();
    let is_space = |byte: u8| HTML_WHITESPACE.contains(&byte);
    let mut at = name_start;
    while !is_space(*bytes.get(at)?) && !matches!(bytes[at], b'/' | b'>') {
        at += 1;
    }
    let name = html[name_start..at].to_ascii_lowercase();
    let mut attributes = Vec::new();
    loop {
        // Before attribute name (a `/` not followed by `>` only separates).
        loop {
            let byte = *bytes.get(at)?;
            if is_space(byte) || byte == b'/' {
                at += 1;
            } else {
                break;
            }
        }
        if bytes[at] == b'>' {
            return Some(ParsedTag {
                name,
                attributes,
                end: at + 1,
            });
        }
        // Attribute name: a leading `=` is part of it.
        let name_from = at;
        at += 1;
        while !is_space(*bytes.get(at)?) && !matches!(bytes[at], b'/' | b'>' | b'=') {
            at += 1;
        }
        let attribute = html[name_from..at].to_ascii_lowercase();
        // After attribute name.
        while is_space(*bytes.get(at)?) {
            at += 1;
        }
        if bytes[at] != b'=' {
            attributes.push((attribute, ""));
            continue;
        }
        at += 1;
        // Before attribute value.
        while is_space(*bytes.get(at)?) {
            at += 1;
        }
        let value = match bytes[at] {
            quote @ (b'"' | b'\'') => {
                let from = at + 1;
                let close = from + bytes.get(from..)?.iter().position(|&b| b == quote)?;
                at = close + 1;
                &html[from..close]
            }
            // A missing value: the tag ends here.
            b'>' => "",
            _ => {
                let from = at;
                while !is_space(*bytes.get(at)?) && bytes[at] != b'>' {
                    at += 1;
                }
                &html[from..at]
            }
        };
        attributes.push((attribute, value));
    }
}

/// ` name="value"` for each attribute worth copying (see
/// [`authored_head_attributes`]).
fn serialize_attributes(attributes: &[(String, &str)]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = String::new();
    for (name, value) in attributes {
        if seen.contains(&name.as_str()) {
            continue;
        }
        seen.push(name);
        let writable = !name.is_empty()
            && !name.starts_with('=')
            && !name.chars().any(|c| {
                c.is_control()
                    || HTML_WHITESPACE.iter().any(|&space| c == char::from(space))
                    || matches!(c, '"' | '\'' | '<' | '>' | '/')
            });
        if !writable {
            continue;
        }
        out.push(' ');
        out.push_str(name);
        out.push_str("=\"");
        out.push_str(&value.replace('"', "&quot;"));
        out.push('"');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::BTreeSet;

    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::testing::install::{minimal_manifest_json, write_package};
    use codeg_extension::testing::{
        activation, active_extension, instance, FakeActivationSource, FakeDispatcher,
        FakeLifecycle, Reply,
    };
    use std::time::Duration;

    use axum::http::{header, StatusCode};
    use codeg_extension::{Capability, ExtErrorCode};
    use serde_json::json;
    use tempfile::TempDir;

    use super::resources::{resource_response, RESOURCE_GRANT_IDLE_TTL, RESOURCE_RESPONSE_CSP};

    const PAGE: &str = "<!doctype html><html><head><title>Board</title></head>\
                        <body><div id=\"app\"></div></body></html>";

    struct Fixture {
        _package: TempDir,
        package_dir: PathBuf,
        registry: Arc<FrameRegistry>,
        gate: Arc<RevocationGate>,
        source: Arc<FakeActivationSource>,
        lifecycle: Arc<FakeLifecycle>,
        dispatcher: Arc<FakeDispatcher>,
        activation: ActivationRef,
    }

    impl Fixture {
        fn key(&self, panel: &str) -> PanelKey {
            PanelKey::new(self.activation.instance.clone(), panel)
        }
    }

    fn panel(id: &str, ui: &str, entry: &str) -> Value {
        json!({
            "id": id,
            "title": { "en": id },
            "placements": ["page"],
            "ui": ui,
            "entry": entry
        })
    }

    /// An active `acme.board` with the frame panel `board` (`ui/index.html`)
    /// and the declarative panel `summary`, plus `extra_panels`, granted
    /// `conversations:read`, published in the gate and the source.
    fn fixture(extra_panels: &[Value], extra_files: &[(&str, &[u8])]) -> Fixture {
        let package = TempDir::new().expect("temp dir");
        let package_dir = package.path().to_path_buf();
        let mut panels = vec![
            panel("board", "frame", "ui/index.html"),
            panel("summary", "declarative", "ui/summary.json"),
        ];
        panels.extend(extra_panels.iter().cloned());
        let mut manifest = minimal_manifest_json("acme.board");
        manifest["capabilities"] = json!(["conversations:read"]);
        manifest["contributes"] = json!({ "panels": panels });
        let mut files: Vec<(&str, &[u8])> = vec![
            ("ui/index.html", PAGE.as_bytes()),
            ("ui/summary.json", b"{}".as_slice()),
        ];
        files.extend_from_slice(extra_files);
        let manifest = write_package(&package_dir, &manifest, &files).expect("write package");

        let activation = activation("acme.board", "a1");
        let mut active = active_extension(activation.clone(), Arc::new(manifest));
        active.package_dir = package_dir.clone();
        active.granted = BTreeSet::from([Capability::ConversationsRead]);

        let gate = Arc::new(RevocationGate::new());
        gate.publish(activation.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
        let source = FakeActivationSource::new();
        source.activate(active);
        let lifecycle = FakeLifecycle::new();
        let dispatcher = FakeDispatcher::new();
        let registry = FrameRegistry::new(FrameDeps {
            gate: gate.clone(),
            activations: source.clone(),
            lifecycle: lifecycle.clone(),
            dispatcher: dispatcher.clone(),
        });
        Fixture {
            _package: package,
            package_dir,
            registry,
            gate,
            source,
            lifecycle,
            dispatcher,
            activation,
        }
    }

    /// The JSON inside the bootstrap element of `html`.
    fn bootstrap_of(html: &str) -> FrameBootstrap {
        let open =
            format!("<script type=\"application/json\" id=\"{FRAME_BOOTSTRAP_ELEMENT_ID}\">");
        let start = html.find(&open).expect("bootstrap element") + open.len();
        let end = start + html[start..].find("</script>").expect("bootstrap end");
        serde_json::from_str(&html[start..end]).expect("bootstrap json")
    }

    fn error_of(outcome: CallOutcome) -> ExtError {
        match outcome {
            CallOutcome::Error { error } => error,
            CallOutcome::Ok { value } => panic!("expected an error, got {value}"),
        }
    }

    #[tokio::test]
    async fn frame_open_injects_csp_and_bootstrap_and_registers() {
        let fx = fixture(&[], &[]);
        let key = fx.key("board");
        let document = fx.registry.open(&key).await.expect("open");

        assert_eq!(document.instance, fx.activation.instance);
        assert_eq!(document.panel, "board");
        assert_eq!(document.activation, fx.activation.activation);
        assert!(!document.credential.is_empty());
        let csp_meta = format!(
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"{FRAME_CSP}\">"
        );
        assert!(document.html.starts_with(&csp_meta), "{}", document.html);
        assert!(document.html.contains("<title>Board</title>"));
        let bootstrap = bootstrap_of(&document.html);
        assert_eq!(bootstrap.version, FRAME_PROTOCOL_VERSION);
        assert_eq!(bootstrap.credential, document.credential);

        // Frame-callable and granted only: conversations:read is granted,
        // conversations:write is not; storage needs no capability; methods
        // a frame may not call are never listed.
        assert!(document.methods.iter().any(|m| m == "conversations/list"));
        assert!(document.methods.iter().any(|m| m == "storage/get"));
        assert!(!document.methods.iter().any(|m| m == "conversations/create"));
        assert!(!document.methods.iter().any(|m| m == "secrets/get"));

        assert_eq!(
            fx.registry.get(&document.frame_id),
            Some(FrameEntry {
                key: key.clone(),
                activation: fx.activation.clone(),
            })
        );

        // Every open is a new frame with a new credential.
        let again = fx.registry.open(&key).await.expect("open again");
        assert_ne!(again.frame_id, document.frame_id);
        assert_ne!(again.credential, document.credential);
        assert!(fx.registry.get(&document.frame_id).is_some());
    }

    #[tokio::test]
    async fn frame_open_rejects_declarative_unknown_or_escaping_entries() {
        let outside = TempDir::new().expect("outside dir");
        std::fs::write(outside.path().join("secret.html"), PAGE).expect("outside file");
        let fx = fixture(
            &[
                panel("outside", "frame", "dist/page.html"),
                panel("missing", "frame", "ui/missing.html"),
                panel("linked", "frame", "ui/linked.html"),
                panel("folder", "frame", "ui/folder"),
            ],
            &[
                ("dist/page.html", PAGE.as_bytes()),
                ("ui/folder/index.html", PAGE.as_bytes()),
            ],
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside.path().join("secret.html"),
            fx.package_dir.join("ui").join("linked.html"),
        )
        .expect("symlink");
        assert!(fx.package_dir.join("dist").join("page.html").is_file());

        let refused = |panel: &str| {
            let key = fx.key(panel);
            let registry = Arc::clone(&fx.registry);
            async move { registry.open(&key).await.expect_err("refused") }
        };
        // Not a frame panel, no such panel, no such active extension.
        assert!(refused("summary").await.is(ExtErrorCode::NotFound));
        assert!(refused("nope").await.is(ExtErrorCode::NotFound));
        let other = PanelKey::new(instance("acme.other"), "board");
        assert!(fx
            .registry
            .open(&other)
            .await
            .expect_err("not active")
            .is(ExtErrorCode::NotFound));
        // Outside ui/, missing, a directory, a link out of the package.
        assert!(refused("outside").await.is(ExtErrorCode::InvalidState));
        assert!(refused("missing").await.is(ExtErrorCode::InvalidState));
        assert!(refused("folder").await.is(ExtErrorCode::InvalidState));
        #[cfg(unix)]
        assert!(refused("linked").await.is(ExtErrorCode::InvalidState));
        // `..` cannot even be written: a manifest path with it does not
        // parse, and the lexical check refuses it before any file is read.
        assert!(PackagePath::new("ui/../secret.html").is_err());
        // The good panel still opens.
        assert!(fx.registry.open(&fx.key("board")).await.is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn frame_open_rejects_a_ui_directory_linked_out_of_the_package() {
        let outside = TempDir::new().expect("outside dir");
        std::fs::write(outside.path().join("index.html"), PAGE).expect("outside file");
        let fx = fixture(&[], &[]);
        std::fs::remove_dir_all(fx.package_dir.join("ui")).expect("remove ui");
        std::os::unix::fs::symlink(outside.path(), fx.package_dir.join("ui")).expect("symlink");
        let error = fx
            .registry
            .open(&fx.key("board"))
            .await
            .expect_err("refused");
        assert!(error.is(ExtErrorCode::InvalidState), "{error}");
    }

    #[test]
    fn frame_inject_escapes_script_end_and_handles_missing_head() {
        let bootstrap = r#"{"version":1,"credential":"</script><script>alert(1)</script><!--"}"#;
        let meta = "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'\">";

        // Right after the doctype (any case, leading whitespace), before the
        // extension's own <html> and <head>.
        let page = "<!DOCTYPE html><HTML lang=\"en\"><HEAD><title>t</title></HEAD>\
                    <body>x</body></HTML>";
        let with_head =
            inject_into_document(&format!("\n {page}"), "default-src 'none'", bootstrap);
        let (before, after) = with_head.split_once(meta).expect("meta injected");
        assert_eq!(before, "\n <!DOCTYPE html>");
        assert!(after.ends_with(
            "</script><HTML lang=\"en\"><HEAD><title>t</title></HEAD><body>x</body></HTML>"
        ));
        // Exactly one `</script>`: the one closing the bootstrap element.
        assert_eq!(with_head.matches("</script>").count(), 1);
        assert!(!with_head.contains("<!--"));
        let parsed = bootstrap_of(&with_head);
        assert_eq!(parsed.credential, "</script><script>alert(1)</script><!--");

        // No head (and no doctype): the injection comes first.
        let bare = inject_into_document("<p>hello</p>", FRAME_CSP, bootstrap);
        assert!(bare.starts_with("<meta http-equiv=\"Content-Security-Policy\""));
        assert!(bare.ends_with("</script><p>hello</p>"));

        // Nothing before the injection is the extension's markup: comments
        // (well-formed or not) and `<head>` text never move it.
        for tricky in [
            "<!-- <head> --><body><script>var s = '<head>';</script></body>",
            "<!--><script>leak()</script><!-- --><head></head>",
            "<!--!><script>leak()</script>--><head></head>",
            "<html><script>leak()</script><head></head>",
        ] {
            let injected = inject_into_document(tricky, FRAME_CSP, bootstrap);
            assert!(injected.starts_with("<meta http-equiv="), "{tricky}");
            assert!(injected.ends_with(tricky), "{tricky}");
            assert_eq!(injected.matches("http-equiv=").count(), 1);
        }
        let doctype = inject_into_document(
            "<!doctype html><!--><script>leak()</script>",
            FRAME_CSP,
            bootstrap,
        );
        assert!(doctype.starts_with("<!doctype html><meta http-equiv="));

        // The CSP is attribute-escaped.
        let quoted = inject_into_document("<head>", "a\"b&c", "{}");
        assert!(quoted.contains("content=\"a&quot;b&amp;c\""));
    }

    #[test]
    fn frame_inject_keeps_the_authored_head_attributes() {
        let meta = "<meta http-equiv=\"Content-Security-Policy\"";
        let inject = |html: &str| inject_into_document(html, FRAME_CSP, "{}");

        // Copied onto an explicit <head> that opens the injection, before
        // the CSP; quoting is normalized, references kept, `"` escaped.
        let page = "<!DOCTYPE html>\n<!-- c --><html lang=\"en\">\
                    <HEAD Data-Config='{\"a\":1}' class=dark id=\"h&amp;1\" hidden>\
                    <title>t</title></HEAD><body></body></html>";
        let injected = inject(page);
        let (before, after) = injected.split_once(meta).expect("meta injected");
        assert_eq!(
            before,
            "<!DOCTYPE html><head data-config=\"{&quot;a&quot;:1}\" class=\"dark\" \
             id=\"h&amp;1\" hidden=\"\">"
        );
        assert!(after.ends_with(&page["<!DOCTYPE html>".len()..]));
        assert_eq!(injected.matches("http-equiv=").count(), 1);

        // Reached past comments (malformed ones too), bogus comments and
        // ignored end tags; the first of duplicate names wins; names that
        // are not plain are dropped.
        assert!(
            inject("<!--><!---><?x><!x></p><head id=a ID=b on\"x=1 =y=2 />")
                .starts_with(&format!("<head id=\"a\">{meta}"))
        );
        assert!(inject("<!-- a --!><html><head data-x=\"1\">")
            .starts_with(&format!("<head data-x=\"1\">{meta}")));
        // Non-ASCII names are valid and kept (`dataset.café`).
        assert!(inject("<head data-café=\"compact\">")
            .starts_with(&format!("<head data-café=\"compact\">{meta}")));
        // Whitespace written as character references is ignored like
        // literal whitespace before the head.
        assert!(inject("&#10;&Tab;&#x20<html>&NewLine;&#0013;<head id=x>")
            .starts_with(&format!("<head id=\"x\">{meta}")));

        // Nothing to copy: the head is implied before the tag comes, the tag
        // sits in a comment or never ends, or it has no attributes.
        for implied in [
            "text<head id=x>",
            "&amp;<head id=x>",
            "&#65;<head id=x>",
            "&#x;<head id=x>",
            "<title>t</title><head id=x>",
            "</head><head id=x>",
            "<!-- <head id=x> -->",
            "<head id=x",
            "<head id='x>",
            "<head>",
            "< head id=x>",
        ] {
            assert!(inject(implied).starts_with(meta), "{implied}");
            assert!(inject(implied).ends_with(implied), "{implied}");
        }
    }

    #[tokio::test]
    async fn frame_request_becomes_panel_request_for_its_panel() {
        let fx = fixture(&[], &[]);
        let document = fx.registry.open(&fx.key("board")).await.expect("open");
        let runtime = fx.lifecycle.runtime_for(&fx.activation);
        runtime.reply(PANEL_REQUEST, json!({ "moved": true }));

        let outcome = fx
            .registry
            .call(
                &document.frame_id,
                FRAME_REQUEST,
                // A `panel` in the params cannot redirect the request.
                Some(json!({ "name": "moveIssue", "input": { "key": "P-1" }, "panel": "other" })),
                Some(PanelContext {
                    folder_id: Some("3".to_owned()),
                    conversation_id: None,
                }),
            )
            .await
            .expect("never a command error");
        assert_eq!(
            outcome,
            CallOutcome::Ok {
                value: json!({ "moved": true })
            }
        );
        assert_eq!(
            runtime.requests_for(PANEL_REQUEST),
            vec![json!({
                "panel": "board",
                "name": "moveIssue",
                "input": { "key": "P-1" },
                "context": { "folderId": "3" }
            })]
        );

        // The extension's own failure is an outcome, not a command error.
        runtime.fail(PANEL_REQUEST, ExtError::internal("boom"));
        let failed = fx
            .registry
            .call(
                &document.frame_id,
                FRAME_REQUEST,
                Some(json!({ "name": "x" })),
                None,
            )
            .await
            .expect("never a command error");
        assert!(error_of(failed).is(ExtErrorCode::InternalError));

        // Malformed params never reach the process.
        let malformed = fx
            .registry
            .call(&document.frame_id, FRAME_REQUEST, None, None)
            .await
            .expect("never a command error");
        assert!(error_of(malformed).is(ExtErrorCode::InvalidParams));
        assert_eq!(runtime.requests_for(PANEL_REQUEST).len(), 2);
        assert!(fx.dispatcher.calls().is_empty());
    }

    #[tokio::test]
    async fn frame_host_calls_go_through_the_gateway_as_frame_surface() {
        let fx = fixture(&[], &[]);
        let document = fx.registry.open(&fx.key("board")).await.expect("open");
        fx.dispatcher
            .reply("conversations/list", json!({ "conversations": [] }));

        let outcome = fx
            .registry
            .call(
                &document.frame_id,
                "conversations/list",
                Some(json!({ "limit": 5 })),
                None,
            )
            .await
            .expect("never a command error");
        assert_eq!(
            outcome,
            CallOutcome::Ok {
                value: json!({ "conversations": [] })
            }
        );
        let calls = fx.dispatcher.calls();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.method, "conversations/list");
        assert_eq!(call.params, json!({ "limit": 5 }));
        assert_eq!(call.context.surface, CallSurface::Frame);
        assert_eq!(
            call.context.frame.as_deref(),
            Some(document.frame_id.as_str())
        );
        assert_eq!(call.context.activation, fx.activation);
        assert!(!call.context.in_hook);
        assert_eq!(call.context.mode, RunMode::Normal);
        assert!(!call.context.cancel.is_cancelled());
        // The in-flight item ended with the call.
        assert_eq!(fx.gate.in_flight(&fx.activation), 0);

        // The gateway's own refusal comes back as an outcome too.
        let refused = fx
            .registry
            .call(&document.frame_id, "conversations/create", None, None)
            .await
            .expect("never a command error");
        assert!(error_of(refused).is(ExtErrorCode::MethodNotFound));
        assert_eq!(fx.dispatcher.calls().len(), 2);
        assert!(fx.lifecycle.calls().is_empty());
    }

    #[tokio::test]
    async fn frame_methods_outside_the_frame_list_never_reach_the_gateway() {
        let fx = fixture(&[], &[]);
        let document = fx.registry.open(&fx.key("board")).await.expect("open");
        // The window methods (`ui/openUrl`, …) are the window's to answer:
        // sent here they are refused like any other.
        let window_methods = codeg_extension::frame::WINDOW_METHODS
            .iter()
            .map(|spec| spec.name);
        for method in [
            "secrets/get",
            "settings/get",
            "ui/panelPost",
            "log",
            "nope/nope",
        ]
        .into_iter()
        .chain(window_methods)
        {
            let outcome = fx
                .registry
                .call(&document.frame_id, method, Some(json!({})), None)
                .await
                .expect("never a command error");
            assert!(
                error_of(outcome).is(ExtErrorCode::MethodNotFound),
                "{method}"
            );
        }
        assert!(fx.dispatcher.calls().is_empty());
        assert!(fx.lifecycle.calls().is_empty());
        // The frame stays usable.
        assert!(fx.registry.get(&document.frame_id).is_some());
    }

    #[tokio::test]
    async fn frame_unknown_or_revoked_frame_is_unavailable() {
        let fx = fixture(&[], &[]);
        let unknown = fx
            .registry
            .call("no-such-frame", "conversations/list", None, None)
            .await
            .expect("never a command error");
        assert!(error_of(unknown).is(ExtErrorCode::Unavailable));

        let document = fx.registry.open(&fx.key("board")).await.expect("open");
        let second = fx.registry.open(&fx.key("board")).await.expect("open");
        // The activation is revoked: first in the gate, then in the set.
        drop(
            fx.gate
                .revoke(&fx.activation.instance, &ExpectedActivation::Current)
                .expect("revoke"),
        );
        fx.source.deactivate(&fx.activation.instance);

        let host = fx
            .registry
            .call(&document.frame_id, "conversations/list", None, None)
            .await
            .expect("never a command error");
        assert!(error_of(host).is(ExtErrorCode::Unavailable));
        let request = fx
            .registry
            .call(
                &second.frame_id,
                FRAME_REQUEST,
                Some(json!({ "name": "x" })),
                None,
            )
            .await
            .expect("never a command error");
        assert!(error_of(request).is(ExtErrorCode::Unavailable));

        // Nothing was sent, and both frames are forgotten.
        assert!(fx.dispatcher.calls().is_empty());
        assert!(fx.lifecycle.calls().is_empty());
        assert!(fx.registry.get(&document.frame_id).is_none());
        assert!(fx.registry.get(&second.frame_id).is_none());
        // The panel cannot be opened while the extension is off.
        assert!(fx.registry.open(&fx.key("board")).await.is_err());
    }

    #[tokio::test]
    async fn frame_answer_after_revocation_is_unavailable() {
        let fx = fixture(&[], &[]);
        let document = fx.registry.open(&fx.key("board")).await.expect("open");
        // The handler finishes with a result just as the activation is
        // revoked under it.
        let gate = Arc::clone(&fx.gate);
        let source = Arc::clone(&fx.source);
        let revoked_instance = fx.activation.instance.clone();
        fx.dispatcher.set_reply(
            "conversations/list",
            Reply::With(Arc::new(move |_params: &Value| {
                drop(
                    gate.revoke(&revoked_instance, &ExpectedActivation::Current)
                        .expect("revoke"),
                );
                source.deactivate(&revoked_instance);
                Ok(json!({ "conversations": [] }))
            })),
        );
        let outcome = fx
            .registry
            .call(&document.frame_id, "conversations/list", None, None)
            .await
            .expect("never a command error");
        assert!(error_of(outcome).is(ExtErrorCode::Unavailable));
        assert_eq!(fx.dispatcher.calls().len(), 1);
        assert!(fx.registry.get(&document.frame_id).is_none());
    }

    #[tokio::test]
    async fn frame_close_forgets_and_tolerates_unknown_ids() {
        let fx = fixture(&[], &[]);
        let document = fx.registry.open(&fx.key("board")).await.expect("open");
        assert!(fx.registry.get(&document.frame_id).is_some());
        fx.registry.close(&document.frame_id);
        assert!(fx.registry.get(&document.frame_id).is_none());
        fx.registry.close(&document.frame_id);
        fx.registry.close("nope");
        let after = fx
            .registry
            .call(&document.frame_id, "conversations/list", None, None)
            .await
            .expect("never a command error");
        assert!(error_of(after).is(ExtErrorCode::Unavailable));
        assert!(fx.dispatcher.calls().is_empty());
    }

    // -- P7b: resources --------------------------------------------------------

    /// A desktop-style resource base (nothing has to listen there).
    const BASE: &str = "http://127.0.0.1:4555/frame/";

    /// The capability in a P7b document: the path segment right after
    /// `base` in its `<base href>`.
    fn capability_of(html: &str, base: &str) -> String {
        let open = format!("<base href=\"{base}");
        let start = html.find(&open).expect("base element") + open.len();
        html[start..start + 32].to_owned()
    }

    async fn open_with_base(fx: &Fixture) -> (FrameDocument, String) {
        let document = fx
            .registry
            .open_with_resources(&fx.key("board"), Some(BASE))
            .await
            .expect("open with resources");
        let capability = capability_of(&document.html, BASE);
        (document, capability)
    }

    #[tokio::test]
    async fn frame_open_with_resources_injects_base_and_scoped_csp() {
        let fx = fixture(
            &[panel("nested", "frame", "ui/my pages/board.html")],
            &[("ui/my pages/board.html", PAGE.as_bytes())],
        );
        let (document, capability) = open_with_base(&fx).await;
        assert!(resources::is_capability(&capability), "{capability}");

        // The CSP first (its base-uri checks the <base>), then the referrer
        // policy and the <base> at the capability's URL, then the bootstrap;
        // all before any of the extension's markup.
        let source = format!("{BASE}{capability}/");
        let csp = format!(
            "default-src 'none'; script-src 'unsafe-inline' {source}; \
             style-src 'unsafe-inline' {source}; img-src data: blob: {source}; \
             font-src data: {source}; media-src data: blob: {source}; \
             connect-src {source}; frame-src 'none'; form-action 'none'; \
             base-uri {source}"
        );
        let expected = format!(
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\
             <meta name=\"referrer\" content=\"no-referrer\"><base href=\"{source}\">\
             <script type=\"application/json\" id=\"{FRAME_BOOTSTRAP_ELEMENT_ID}\">"
        );
        assert!(document.html.starts_with(&expected), "{}", document.html);
        assert_eq!(document.html.matches("<base ").count(), 1);
        assert_eq!(bootstrap_of(&document.html).credential, document.credential);
        assert!(document
            .html
            .ends_with("<body><div id=\"app\"></div></body></html>"));

        // An entry in a subdirectory: the <base> is that directory, its
        // segments percent-encoded; every frame has its own capability.
        let nested = fx
            .registry
            .open_with_resources(&fx.key("nested"), Some(BASE))
            .await
            .expect("open nested");
        let nested_capability = capability_of(&nested.html, BASE);
        assert_ne!(nested_capability, capability);
        assert!(nested.html.contains(&format!(
            "<base href=\"{BASE}{nested_capability}/my%20pages/\">"
        )));

        // A browser's base: codeg-server's route.
        let web_base = "https://codeg.example.com/api/extensions/frame/";
        let web = fx
            .registry
            .open_with_resources(&fx.key("board"), Some(web_base))
            .await
            .expect("open for the web");
        let web_capability = capability_of(&web.html, web_base);
        assert!(web.html.contains(&format!(
            "script-src 'unsafe-inline' {web_base}{web_capability}/;"
        )));

        // Without a base: P7a exactly, and no capability.
        let grants = fx.registry.lock_frames().grants.len();
        let single = fx.registry.open(&fx.key("board")).await.expect("open");
        assert!(single.html.starts_with(&format!(
            "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"{FRAME_CSP}\">\
             <script type=\"application/json\""
        )));
        assert!(!single.html.contains("<base "));
        assert_eq!(fx.registry.lock_frames().grants.len(), grants);
    }

    #[tokio::test]
    async fn frame_open_rejects_a_malformed_resource_base() {
        let fx = fixture(&[], &[]);
        for base in [
            "ftp://127.0.0.1/frame/",
            "http://127.0.0.1:4555/frame",
            "http://127.0.0.1:4555/frame/?a=1",
            "http://127.0.0.1:4555/frame/#top",
            "http://user:secret@127.0.0.1:4555/frame/",
            "http://127.0.0.1:4555/a;b/",
            "http://127.0.0.1:4555/a,b/",
            "http://127.0.0.1:4555/a'b/",
            "/api/extensions/frame/",
            "not a url",
            // CSP cannot name an IPv6 literal host.
            "http://[::1]:3080/api/extensions/frame/",
        ] {
            let error = fx
                .registry
                .open_with_resources(&fx.key("board"), Some(base))
                .await
                .expect_err(base);
            assert!(error.is(ExtErrorCode::InvalidParams), "{base}: {error}");
        }
        // Refused before anything was read or registered.
        assert!(fx.registry.lock_frames().entries.is_empty());
        assert!(fx.registry.lock_frames().grants.is_empty());
    }

    #[tokio::test]
    async fn frame_resource_serves_only_ui_files_of_its_frame() {
        let outside = TempDir::new().expect("outside dir");
        std::fs::write(outside.path().join("secret.js"), "secret").expect("outside file");
        let fx = fixture(
            &[],
            &[
                ("ui/app.js", b"console.log(1)".as_slice()),
                ("ui/css/site.css", b"body{}".as_slice()),
                ("ui/sub dir/a b.svg", b"<svg/>".as_slice()),
                ("dist/secret.js", b"secret".as_slice()),
            ],
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside.path().join("secret.js"),
            fx.package_dir.join("ui").join("linked.js"),
        )
        .expect("symlink");
        let (_document, capability) = open_with_base(&fx).await;

        let served = fx
            .registry
            .resolve_resource(&capability, "app.js")
            .await
            .expect("app.js");
        assert_eq!(served.content_type, "text/javascript; charset=utf-8");
        assert_eq!(served.len, 14);
        assert!(served.path.ends_with("app.js"));
        for allowed in ["css/site.css", "sub dir/a b.svg", "index.html", "/app.js"] {
            assert!(
                fx.registry
                    .resolve_resource(&capability, allowed)
                    .await
                    .is_some(),
                "{allowed}"
            );
        }
        // Outside ui/ (lexically or through a link), not a package path, a
        // directory, missing: all the same answer.
        for refused in [
            "",
            "../dist/secret.js",
            "/../dist/secret.js",
            "css/../app.js",
            "./app.js",
            "css\\site.css",
            "C:/app.js",
            "css",
            "missing.js",
            "linked.js",
        ] {
            assert!(
                fx.registry
                    .resolve_resource(&capability, refused)
                    .await
                    .is_none(),
                "{refused}"
            );
        }
        // Not this frame's capability, or not a capability at all.
        assert!(fx
            .registry
            .resolve_resource(&"0".repeat(32), "app.js")
            .await
            .is_none());
        assert!(fx
            .registry
            .resolve_resource("not-a-capability", "app.js")
            .await
            .is_none());
        // A frame opened without a base has no capability.
        fx.registry.open(&fx.key("board")).await.expect("open");
        assert_eq!(fx.registry.lock_frames().grants.len(), 1);
    }

    #[tokio::test]
    async fn frame_resource_capability_dies_with_its_frame_and_activation() {
        let fx = fixture(&[], &[("ui/app.js", b"1".as_slice())]);
        let (first, first_capability) = open_with_base(&fx).await;
        assert!(fx
            .registry
            .resolve_resource(&first_capability, "app.js")
            .await
            .is_some());
        fx.registry.close(&first.frame_id);
        assert!(fx
            .registry
            .resolve_resource(&first_capability, "app.js")
            .await
            .is_none());
        assert!(fx.registry.lock_frames().grants.is_empty());

        let (second, second_capability) = open_with_base(&fx).await;
        assert!(fx
            .registry
            .resolve_resource(&second_capability, "app.js")
            .await
            .is_some());
        // Revoked in the gate first: refused at once, before the set moves.
        drop(
            fx.gate
                .revoke(&fx.activation.instance, &ExpectedActivation::Current)
                .expect("revoke"),
        );
        assert!(fx
            .registry
            .resolve_resource(&second_capability, "app.js")
            .await
            .is_none());
        fx.source.deactivate(&fx.activation.instance);
        assert!(fx
            .registry
            .resolve_resource(&second_capability, "app.js")
            .await
            .is_none());
        // The call path forgets the frame, and its capability with it.
        let outcome = fx
            .registry
            .call(&second.frame_id, "conversations/list", None, None)
            .await
            .expect("never a command error");
        assert!(error_of(outcome).is(ExtErrorCode::Unavailable));
        assert!(fx.registry.lock_frames().grants.is_empty());
    }

    #[tokio::test]
    async fn frame_resource_capability_expires_when_idle() {
        let fx = fixture(&[], &[("ui/app.js", b"1".as_slice())]);
        let (document, capability) = open_with_base(&fx).await;
        let almost = RESOURCE_GRANT_IDLE_TTL - Duration::from_secs(60);
        tokio::time::pause();

        // Every use starts the idle time again.
        tokio::time::advance(almost).await;
        assert!(fx
            .registry
            .resolve_resource(&capability, "app.js")
            .await
            .is_some());
        tokio::time::advance(almost).await;
        assert!(fx
            .registry
            .resolve_resource(&capability, "app.js")
            .await
            .is_some());
        // So does a call of its frame.
        fx.dispatcher
            .reply("conversations/list", json!({ "conversations": [] }));
        tokio::time::advance(almost).await;
        let outcome = fx
            .registry
            .call(&document.frame_id, "conversations/list", None, None)
            .await
            .expect("never a command error");
        assert!(matches!(outcome, CallOutcome::Ok { .. }));
        tokio::time::advance(almost).await;
        assert!(fx
            .registry
            .resolve_resource(&capability, "app.js")
            .await
            .is_some());

        // Idle for longer: gone for good, the frame itself still open. A
        // call of the frame after that does not bring it back.
        tokio::time::advance(RESOURCE_GRANT_IDLE_TTL + Duration::from_secs(1)).await;
        let outcome = fx
            .registry
            .call(&document.frame_id, "conversations/list", None, None)
            .await
            .expect("never a command error");
        assert!(matches!(outcome, CallOutcome::Ok { .. }));
        assert!(fx.registry.lock_frames().grants.is_empty());
        assert!(fx
            .registry
            .resolve_resource(&capability, "app.js")
            .await
            .is_none());
        assert!(fx.registry.get(&document.frame_id).is_some());
    }

    #[test]
    fn frame_resource_paths_are_redacted_in_logs() {
        let capability = "0123456789abcdef0123456789abcdef";
        for path in [
            format!("/api/extensions/frame/{capability}/app.js"),
            format!("/extensions/frame/{capability}/js/app.js"),
        ] {
            let redacted = resources::redact_resource_path(&path);
            assert!(!redacted.contains(capability), "{redacted}");
            assert!(redacted.contains("{capability}"), "{redacted}");
        }
        assert_eq!(
            resources::redact_resource_path("/extensions_frame_open"),
            "/extensions_frame_open"
        );
    }

    #[tokio::test]
    async fn frame_resource_response_carries_sandbox_csp_and_nosniff() {
        let fx = fixture(&[], &[("ui/app.js", b"console.log(1)".as_slice())]);
        let (_document, capability) = open_with_base(&fx).await;

        let response = resource_response(&fx.registry, &capability, "app.js").await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(
            headers[header::CONTENT_TYPE],
            "text/javascript; charset=utf-8"
        );
        assert_eq!(headers[header::CONTENT_LENGTH], "14");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            RESOURCE_RESPONSE_CSP
        );
        assert!(RESOURCE_RESPONSE_CSP.starts_with("sandbox;"));
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        assert_eq!(&body[..], b"console.log(1)");

        // A refusal says nothing, and is just as inert.
        let missing = resource_response(&fx.registry, &capability, "nope.js").await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(missing.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            missing.headers()[header::CONTENT_SECURITY_POLICY],
            RESOURCE_RESPONSE_CSP
        );
        let empty = axum::body::to_bytes(missing.into_body(), usize::MAX)
            .await
            .expect("body");
        assert!(empty.is_empty());
    }

    #[test]
    fn frame_resource_content_types() {
        for (name, expected) in [
            ("index.html", "text/html; charset=utf-8"),
            ("APP.JS", "text/javascript; charset=utf-8"),
            ("chunk.mjs", "text/javascript; charset=utf-8"),
            ("site.css", "text/css; charset=utf-8"),
            ("data.json", "application/json"),
            ("logo.svg", "image/svg+xml"),
            ("logo.png", "image/png"),
            ("font.woff2", "font/woff2"),
            ("engine.wasm", "application/wasm"),
            ("LICENSE", "application/octet-stream"),
            ("tool.exe", "application/octet-stream"),
        ] {
            assert_eq!(
                resources::content_type_for(Path::new(name)),
                expected,
                "{name}"
            );
        }
    }

    // -- P7b: the desktop's listener and navigation guard ----------------------

    #[cfg(feature = "tauri-runtime")]
    fn loopback_client() -> reqwest::Client {
        // Loopback only: never through a proxy from the environment.
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client")
    }

    #[cfg(feature = "tauri-runtime")]
    #[test]
    fn frame_navigation_guard_rejects_loopback_resource_addresses() {
        let refused =
            |raw: &str| listener::is_frame_resource_url(&url::Url::parse(raw).expect("url"), 4555);
        for raw in [
            "http://127.0.0.1:4555/frame/0123/app.js",
            "https://127.0.0.1:4555/",
            "http://localhost:4555/",
            "http://LOCALHOST.:4555/",
            "http://app.localhost:4555/",
            "http://127.0.0.2:4555/",
            "http://0.0.0.0:4555/",
            "http://[::1]:4555/",
            "http://[::]:4555/",
            "http://[::ffff:127.0.0.1]:4555/",
        ] {
            assert!(refused(raw), "{raw}");
        }
        for raw in [
            "about:srcdoc",
            "tauri://localhost/",
            "http://tauri.localhost/",
            "http://127.0.0.1:4556/",
            "http://127.0.0.1/",
            "http://192.168.1.2:4555/",
            "https://example.com:4555/",
            "ws://127.0.0.1:4555/",
        ] {
            assert!(!refused(raw), "{raw}");
        }
    }

    #[cfg(feature = "tauri-runtime")]
    #[test]
    fn frame_remote_resource_url_stays_under_the_resource_route() {
        let capability = "0123456789abcdef0123456789abcdef";
        let url = |base: &str, path: &str| {
            listener::remote_resource_url(base, capability, path).map(|url| url.to_string())
        };
        assert_eq!(
            url("http://box:3080", "js/app.js").as_deref(),
            Some(format!("http://box:3080/api/extensions/frame/{capability}/js/app.js").as_str())
        );
        // Under the connection's own base path; segments encoded one by one.
        assert_eq!(
            url("https://box.example/codeg/", "sub dir/a#b.js").as_deref(),
            Some(
                format!(
                    "https://box.example/codeg/api/extensions/frame/{capability}/sub%20dir/a%23b.js"
                )
                .as_str()
            )
        );
        // A query or fragment would swallow the route; not http(s).
        assert_eq!(url("http://box:3080/?x=1", "app.js"), None);
        assert_eq!(url("http://box:3080/#x", "app.js"), None);
        assert_eq!(url("file:///srv/codeg", "app.js"), None);
    }

    #[cfg(feature = "tauri-runtime")]
    #[tokio::test]
    async fn frame_loopback_listener_serves_local_resources_and_checks_host() {
        let fx = fixture(&[], &[("ui/app.js", b"console.log(1)".as_slice())]);
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        assert_eq!(fx.registry.resource_port(), None);
        let base = fx
            .registry
            .resource_base(&db.conn, None)
            .await
            .expect("resource base");
        let port = fx.registry.resource_port().expect("listening");
        assert_eq!(base, format!("http://127.0.0.1:{port}/frame/"));
        // One listener for every window of the process.
        assert_eq!(
            fx.registry
                .resource_base(&db.conn, None)
                .await
                .expect("again"),
            base
        );
        assert_eq!(
            fx.registry
                .resource_base(&db.conn, Some(7))
                .await
                .expect("remote"),
            format!("http://127.0.0.1:{port}/remote/7/")
        );

        let document = fx
            .registry
            .open_with_resources(&fx.key("board"), Some(&base))
            .await
            .expect("open");
        let capability = capability_of(&document.html, &base);
        let url = format!("{base}{capability}/app.js");
        let served = loopback_client().get(&url).send().await.expect("get");
        assert_eq!(served.status(), 200);
        assert_eq!(served.headers()["x-content-type-options"], "nosniff");
        assert_eq!(
            served.headers()["content-security-policy"],
            RESOURCE_RESPONSE_CSP
        );
        assert_eq!(served.text().await.expect("body"), "console.log(1)");

        // A page that rebinds its own name to 127.0.0.1 still sends its name.
        let rebound = loopback_client()
            .get(&url)
            .header(reqwest::header::HOST, format!("evil.example:{port}"))
            .send()
            .await
            .expect("get");
        assert_eq!(rebound.status(), 421);
        // Another capability, any other route: nothing.
        let other = loopback_client()
            .get(format!("{base}{}/app.js", "0".repeat(32)))
            .send()
            .await
            .expect("get");
        assert_eq!(other.status(), 404);
        let elsewhere = loopback_client()
            .get(format!("http://127.0.0.1:{port}/api/health"))
            .send()
            .await
            .expect("get");
        assert_eq!(elsewhere.status(), 404);
        // The frame closed: its capability is gone.
        fx.registry.close(&document.frame_id);
        let closed = loopback_client().get(&url).send().await.expect("get");
        assert_eq!(closed.status(), 404);

        fx.registry.shutdown().await;
        assert!(
            loopback_client().get(&url).send().await.is_err(),
            "nothing listens any more"
        );
    }

    #[cfg(feature = "tauri-runtime")]
    #[tokio::test]
    async fn frame_loopback_listener_proxies_remote_resources_with_the_connection_credentials() {
        use axum::response::IntoResponse;

        type Seen = Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>>;
        // The remote codeg-server's resource route, recording what reached it.
        let seen: Seen = Arc::default();
        let remote = {
            let seen = Arc::clone(&seen);
            axum::Router::new().route(
                "/api/extensions/frame/{capability}/{*path}",
                axum::routing::get(
                    move |axum::extract::Path((capability, path)): axum::extract::Path<(
                        String,
                        String,
                    )>,
                          headers: header::HeaderMap| {
                        let seen = Arc::clone(&seen);
                        async move {
                            let header_of = |name: &str| {
                                headers
                                    .get(name)
                                    .and_then(|value| value.to_str().ok())
                                    .map(str::to_owned)
                            };
                            seen.lock().expect("seen").push((
                                format!("{capability}/{path}"),
                                header_of("authorization"),
                                header_of("cf-access-client-id"),
                            ));
                            match path.as_str() {
                                "js/app.js" => (
                                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                                    "remote()",
                                )
                                    .into_response(),
                                "broken.js" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                                "moved.js" => (
                                    StatusCode::FOUND,
                                    [(header::LOCATION, "/api/extensions_list")],
                                )
                                    .into_response(),
                                _ => StatusCode::NOT_FOUND.into_response(),
                            }
                        }
                    },
                ),
            )
        };
        let remote_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the remote");
        let remote_port = remote_listener.local_addr().expect("remote address").port();
        let remote_task = tokio::spawn(async move {
            let _ = axum::serve(remote_listener, remote).await;
        });

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let connection = crate::db::service::remote_workspace_connection_service::create(
            &db.conn,
            "box",
            &format!("http://127.0.0.1:{remote_port}"),
            "remote-token",
            &[crate::models::RemoteWorkspaceHeader {
                name: "CF-Access-Client-Id".to_owned(),
                value: "abc".to_owned(),
            }],
        )
        .await
        .expect("remote connection");
        let fx = fixture(&[], &[]);
        let base = fx
            .registry
            .resource_base(&db.conn, Some(connection.id))
            .await
            .expect("resource base");
        let port = fx.registry.resource_port().expect("listening");
        let capability = "0123456789abcdef0123456789abcdef";
        let fetch = |path: &str| {
            loopback_client()
                .get(format!("{base}{capability}/{path}"))
                .send()
        };

        let served = fetch("js/app.js").await.expect("get");
        assert_eq!(served.status(), 200);
        assert_eq!(
            served.headers()["content-type"],
            "text/javascript; charset=utf-8"
        );
        assert_eq!(served.headers()["x-content-type-options"], "nosniff");
        assert_eq!(
            served.headers()["content-security-policy"],
            RESOURCE_RESPONSE_CSP
        );
        assert_eq!(served.text().await.expect("body"), "remote()");
        assert_eq!(
            seen.lock().expect("seen").clone(),
            vec![(
                format!("{capability}/js/app.js"),
                Some("Bearer remote-token".to_owned()),
                Some("abc".to_owned()),
            )]
        );
        assert_eq!(fetch("missing.js").await.expect("get").status(), 404);
        assert_eq!(fetch("broken.js").await.expect("get").status(), 502);
        // A redirect is never followed with the connection's credentials.
        assert_eq!(fetch("moved.js").await.expect("get").status(), 502);
        assert_eq!(seen.lock().expect("seen").len(), 4);

        // Not a capability, not a package path, no such connection: answered
        // here, nothing sent.
        let sent = seen.lock().expect("seen").len();
        let not_capability = loopback_client()
            .get(format!("{base}not-a-capability/js/app.js"))
            .send()
            .await
            .expect("get");
        assert_eq!(not_capability.status(), 404);
        assert_eq!(fetch("a%2F..%2Fb.js").await.expect("get").status(), 404);
        let no_connection = loopback_client()
            .get(format!(
                "http://127.0.0.1:{port}/remote/999/{capability}/js/app.js"
            ))
            .send()
            .await
            .expect("get");
        assert_eq!(no_connection.status(), 404);
        assert_eq!(seen.lock().expect("seen").len(), sent);

        fx.registry.shutdown().await;
        remote_task.abort();
    }
}
